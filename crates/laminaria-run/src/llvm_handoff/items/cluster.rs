//! Deterministic SCC condensation followed by sink-first reachability packing.
use super::*;
use laminaria_ir::ra_frontend::typed::ArtifactRoots;
use laminaria_ir::types::ValueType;

const LIMIT: usize = 8;
const SHARED_REGION_LIMIT: usize = 128;
// Each separate definition pays for a symbol and an unwind row in every
// executable. Leave room for the entry, CRT and shared effect regions.
const VALUE_PRODUCER_LIMIT: usize = 12;

pub(super) struct SharedRegion<'a> {
    pub members: Vec<&'a str>,
    pub exports: BTreeSet<&'a str>,
}

/// Pack the shared SCCs from the callee side. Keep each region within one
/// artifact demand set so linking it adds no unrelated definitions.
pub(super) fn shared_regions<'a, 'b>(
    graph: &'a CodegenItems<'_>,
    demands: impl IntoIterator<Item = (&'b BTreeSet<&'a str>, &'a ArtifactRoots)>,
    bind_terminals: bool,
) -> (Vec<SharedRegion<'a>>, BTreeSet<&'a str>)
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
        .filter(|name| forwards_external_result(&graph.item(name).body.body))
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
    // A reader can internalize calls within a short chain. Keep a result
    // computed locally in its own work product so modifying it does not
    // regenerate the chain or its effect providers.
    shared.retain(|name| !compact(name) || !produces_value(name) || graph.reads_owned_result(name));
    let mut owner = BTreeMap::<&str, &str>::new();
    let mut packed = BTreeMap::<&str, Vec<&str>>::new();
    for mut members in components(graph, &shared).into_iter().rev() {
        let anchor = members[0];
        let compact = compact(anchor);
        let region_limit = if compact { LIMIT } else { SHARED_REGION_LIMIT };
        let callees = members
            .iter()
            .flat_map(|name| &graph.item(name).callees)
            .filter_map(|callee| owner.get(callee.as_str()).copied())
            .filter(|callee| users[callee] == users[anchor])
            .filter(|callee| !compact || produces_value(callee) == produces_value(anchor))
            .filter(|callee| {
                !compact
                    || packed[callee].iter().any(|member| {
                        if roots.contains(member) {
                            return false;
                        }
                        let mut outside = callers
                            .get(member)
                            .into_iter()
                            .flatten()
                            .filter(|caller| owner.get(**caller) != Some(callee))
                            .peekable();
                        outside.peek().is_some() && outside.all(|caller| members.contains(caller))
                    })
            })
            .collect::<BTreeSet<_>>();
        // Merge a complete set of adjacent regions when it fits. Splitting an
        // SCC, or merging across artifact demand sets, changes the link view.
        let size = members.len() + callees.iter().map(|name| packed[name].len()).sum::<usize>();
        if size <= region_limit {
            for callee in callees {
                members.extend(packed.remove(callee).expect("callee region"));
            }
        }
        members.sort_unstable();
        owner.extend(members.iter().map(|&member| (member, anchor)));
        packed.insert(anchor, members);
    }
    let mut regions = Vec::new();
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
            terminals.extend(
                members
                    .into_iter()
                    .filter(|name| terminal_candidates.contains(name)),
            );
        }
    }
    (regions, terminals)
}

fn forwards_external_result(body: &laminaria_ir::types::Stmt) -> bool {
    use laminaria_ir::types::{CollectionOp, Expr, LibraryOp, Stmt};

    let Stmt::Return(
        Expr::Collection(CollectionOp::Library(LibraryOp::ForeignCall(_)), args, _),
        _,
    ) = body
    else {
        return false;
    };
    args.iter().all(|arg| {
        matches!(
            arg,
            Expr::Param(..)
                | Expr::IntLit(..)
                | Expr::WideIntLit(..)
                | Expr::BoolLit(..)
                | Expr::FloatLit(..)
                | Expr::CharLit(..)
        )
    })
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
