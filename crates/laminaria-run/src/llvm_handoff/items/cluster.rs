//! Deterministic SCC condensation followed by sink-first reachability packing.
use super::*;
use laminaria_ir::ra_frontend::typed::ArtifactRoots;
use laminaria_ir::types::ValueType;

const LIMIT: usize = 8;
const SHARED_REGION_LIMIT: usize = 128;
const INLINE_CHAIN_LIMIT: usize = 4;
// Each separate definition pays for a symbol and an unwind row in every
// executable. Leave room for the entry, CRT and shared effect regions.
const VALUE_PRODUCER_LIMIT: usize = 12;

pub(super) struct SharedRegion<'a> {
    pub members: Vec<&'a str>,
    pub exports: BTreeSet<&'a str>,
}

pub(super) struct SharedPlacement<'a> {
    pub regions: Vec<SharedRegion<'a>>,
    pub terminals: BTreeSet<&'a str>,
    pub externally_used: Vec<Vec<&'a str>>,
}

/// Pack the shared SCCs from the callee side. Keep each region within one
/// artifact demand set so linking it adds no unrelated definitions.
pub(super) fn shared_regions<'a, 'b>(
    graph: &'a CodegenItems<'_>,
    demands: impl IntoIterator<Item = (&'b BTreeSet<&'a str>, &'a ArtifactRoots)>,
    bind_terminals: bool,
    declaration_scope: impl Fn(&str) -> Option<&'a str>,
) -> SharedPlacement<'a>
where
    'a: 'b,
{
    let mut users = BTreeMap::<_, Vec<_>>::new();
    let mut roots = BTreeSet::new();
    for (artifact, (members, view)) in demands.into_iter().enumerate() {
        for &member in members {
            users.entry(member).or_default().push(artifact);
        }
        roots.extend(view.exports.values().map(String::as_str));
    }
    let mut callers = BTreeMap::<_, Vec<_>>::new();
    for &caller in users.keys() {
        for callee in &graph.item(caller).callees {
            callers.entry(callee.as_str()).or_default().push(caller);
        }
    }
    let mut shared = users
        .iter()
        .filter(|(_, artifacts)| artifacts.len() > 1)
        .map(|(&name, _)| name)
        .collect::<BTreeSet<_>>();
    let terminal_candidates = if bind_terminals {
        shared
            .iter()
            .copied()
            .filter(|name| {
                let item = graph.item(name);
                !roots.contains(name)
                    && item.instance.is_none()
                    && item.callees.is_empty()
                    && item.statics.is_empty()
                    && name.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':' | b'.')
                    })
                    && !references_owned_function(&item.body.body)
            })
            .collect::<BTreeSet<_>>()
    } else {
        BTreeSet::new()
    };
    // A forwarding call has no local result to propagate into the caller.
    // Leave other leaf computations available to the region optimizer.
    let mut terminals = terminal_candidates
        .iter()
        .copied()
        .filter(|name| graph.forwards_external_result(name))
        .collect::<BTreeSet<_>>();
    for terminal in &terminals {
        shared.remove(terminal);
    }
    let produces_value = |name: &str| graph.signature(name).result != ValueType::Unit;
    let mut views = BTreeMap::<&[usize], (usize, bool)>::new();
    if graph.shares_bodies() {
        for &name in &shared {
            let (values, reduced) = views.entry(&users[name]).or_default();
            *values += usize::from(produces_value(name));
            *reduced |= graph.is_shared_producer(name);
        }
    }
    let compact = |name: &str| {
        !views.is_empty()
            && views
                .get(users[name].as_slice())
                .is_some_and(|&(values, reduced)| reduced && values <= VALUE_PRODUCER_LIMIT)
    };
    // Give compact definitions a home determined by their declaration
    // context, link demand and ABI. Locally computed results remain
    // independent; short chains that read owned results can share codegen.
    let mut compact_homes = BTreeMap::<_, Vec<_>>::new();
    for &name in &shared {
        let value = produces_value(name);
        if compact(name) && (!value || graph.reads_owned_result(name)) {
            let owner = declaration_scope(name).unwrap_or(name);
            compact_homes
                .entry((owner, users[name].as_slice(), value))
                .or_default()
                .push(name);
        }
    }
    shared.retain(|name| !compact(name));
    let mut owner = BTreeMap::<&str, &str>::new();
    let mut packed = BTreeMap::<&str, Vec<&str>>::new();
    for mut members in components(graph, &shared).into_iter().rev() {
        let anchor = members[0];
        let callees = members
            .iter()
            .flat_map(|name| &graph.item(name).callees)
            .filter_map(|callee| owner.get(callee.as_str()).copied())
            .filter(|callee| users[callee] == users[anchor])
            .collect::<BTreeSet<_>>();
        // Merge a complete set of adjacent regions when it fits. Splitting an
        // SCC, or merging across artifact demand sets, changes the link view.
        let size = members.len() + callees.iter().map(|name| packed[name].len()).sum::<usize>();
        if size <= SHARED_REGION_LIMIT {
            for callee in callees {
                members.extend(packed.remove(callee).expect("callee region"));
            }
        }
        members.sort_unstable();
        owner.extend(members.iter().map(|&member| (member, anchor)));
        packed.insert(anchor, members);
    }
    for members in compact_homes.into_values() {
        place_compact_home(
            graph,
            &callers,
            &members.into_iter().collect(),
            &mut owner,
            &mut packed,
        );
    }
    let mut regions = Vec::new();
    let mut externally_used = Vec::new();
    for (anchor, members) in packed {
        let exports = members
            .iter()
            .copied()
            .filter(|name| {
                roots.contains(name)
                    || callers
                        .get(name)
                        .into_iter()
                        .flatten()
                        .any(|caller| owner.get(caller) != Some(&anchor))
            })
            .collect::<BTreeSet<_>>();
        if exports.len() < members.len() {
            regions.push(SharedRegion { members, exports });
        } else {
            if members.len() > 1 && compact(anchor) {
                externally_used.push(members.clone());
            }
            terminals.extend(
                members
                    .into_iter()
                    .filter(|name| terminal_candidates.contains(name)),
            );
        }
    }
    SharedPlacement {
        regions,
        terminals,
        externally_used,
    }
}

/// Keep shared providers at an ownership boundary. Import a component only
/// into its sole reader inside the lexical home; consumers of other ABIs do
/// not participate in this decision. They only affect the export boundary.
fn place_compact_home<'a>(
    graph: &'a CodegenItems<'_>,
    callers: &BTreeMap<&str, Vec<&'a str>>,
    home: &BTreeSet<&'a str>,
    owners: &mut BTreeMap<&'a str, &'a str>,
    units: &mut BTreeMap<&'a str, Vec<&'a str>>,
) {
    let components = components(graph, home);
    let mut readers = BTreeMap::new();
    let mut depth = BTreeMap::new();
    for component in components.iter().rev() {
        let mut internal_readers = component
            .iter()
            .flat_map(|name| callers.get(name).into_iter().flatten().copied())
            .filter(|name| home.contains(name) && component.binary_search(name).is_err());
        let reader = internal_readers
            .next()
            .filter(|_| internal_readers.next().is_none());
        let height = component
            .iter()
            .flat_map(|name| &graph.item(name).callees)
            .filter_map(|callee| depth.get(callee.as_str()))
            .max()
            .copied()
            .unwrap_or(0)
            + 1;
        for &name in component {
            // Depth stops at shared boundaries. A change to an upstream
            // reader cannot move a cut in the unchanged suffix.
            depth.insert(name, if reader.is_some() { height } else { 0 });
        }
        readers.insert(component[0], (reader, height));
    }
    for component in components {
        let (reader, height) = readers[component[0]];
        let anchor = reader
            .filter(|_| height % INLINE_CHAIN_LIMIT != 0)
            .and_then(|reader| owners.get(reader).copied())
            .filter(|anchor| units[anchor].len() + component.len() <= LIMIT)
            .unwrap_or(component[0]);
        owners.extend(component.iter().map(|&member| (member, anchor)));
        units.entry(anchor).or_default().extend(component);
    }
    for anchor in home.iter().filter(|name| owners[*name] == **name) {
        units.get_mut(anchor).expect("home anchor").sort_unstable();
    }
}

fn references_owned_function(body: &laminaria_ir::types::Stmt) -> bool {
    use laminaria_ir::types::Expr;

    // The graph omits self edges. A terminal implementation can be renamed
    // only when its owned IR has no reference to a logical function symbol.
    let mut referenced = false;
    body.walk_exprs(&mut |expr| {
        referenced |= matches!(expr, Expr::Call(..) | Expr::Try(_, Some(_), _));
    });
    referenced
}

fn components<'a>(graph: &'a CodegenItems<'_>, nodes: &BTreeSet<&'a str>) -> Vec<Vec<&'a str>> {
    let edges = |name: &str| graph.item(name).callees.iter().map(String::as_str);
    let mut reverse = BTreeMap::<_, Vec<_>>::new();
    for &node in nodes {
        for callee in edges(node).filter(|callee| nodes.contains(callee)) {
            reverse.entry(callee).or_default().push(node);
        }
    }

    // Iterative Kosaraju avoids using the host stack for a long call chain.
    let mut visited = BTreeSet::new();
    let mut finished = Vec::new();
    for &node in nodes {
        let mut work = vec![(node, false)];
        while let Some((node, exit)) = work.pop() {
            if exit {
                finished.push(node);
            } else if visited.insert(node) {
                work.push((node, true));
                work.extend(
                    edges(node)
                        .rev()
                        .filter(|callee| nodes.contains(callee))
                        .map(|callee| (callee, false)),
                );
            }
        }
    }
    let mut assigned = BTreeSet::new();
    let mut components = Vec::new();
    for node in finished.into_iter().rev() {
        if assigned.contains(node) {
            continue;
        }
        let mut members = Vec::new();
        let mut work = vec![node];
        while let Some(member) = work.pop() {
            if assigned.insert(member) {
                members.push(member);
                work.extend(reverse.get(member).into_iter().flatten().copied());
            }
        }
        members.sort_unstable();
        components.push(members);
    }
    components
}

pub(super) fn groups<'a>(
    graph: &'a CodegenItems<'_>,
    nodes: &BTreeSet<&'a str>,
) -> Vec<Vec<&'a str>> {
    let edges = |name: &str| graph.item(name).callees.iter().map(String::as_str);
    // Kosaraju yields source-to-sink order. Each SCC can join a group
    // already reachable by a direct edge. Tie breaks use stable symbols,
    // independent of content digests, crate IDs and worker completion.
    let mut owner = BTreeMap::<&str, &str>::new();
    let mut groups = BTreeMap::<&str, Vec<&str>>::new();
    for members in components(graph, nodes).into_iter().rev() {
        let name = members[0];
        // Stable cut points bound how far a new call can shift the greedy
        // packing of an existing chain. Bodies and layouts never enter here.
        let anchor =
            usize::from(address(b"cluster-anchor", &[name.as_bytes()])[0]).is_multiple_of(LIMIT);
        let target = if anchor {
            name
        } else {
            members
                .iter()
                .flat_map(|name| edges(name))
                .filter_map(|callee| owner.get(callee).copied())
                .filter(|key| groups[key].len() + members.len() <= LIMIT)
                .min()
                .unwrap_or(name)
        };
        for &member in &members {
            owner.insert(member, target);
        }
        groups.entry(target).or_default().extend(members);
    }
    groups
        .into_values()
        .map(|mut members| {
            members.sort_unstable();
            members
        })
        .collect()
}
