//! Deterministic SCC condensation followed by sink-first reachability packing.
use super::*;
use laminaria_ir::ra_frontend::typed::ArtifactRoots;

const LIMIT: usize = 8;

pub(super) struct SharedRegion<'a> {
    pub members: Vec<&'a str>,
    pub exports: BTreeSet<&'a str>,
}

/// Connected parts of the graph with an identical set of demanding
/// artifacts. An object's inclusion therefore adds no unrelated region to
/// an artifact. Private definitions are visible to optimization inside it.
pub(super) fn shared_regions<'a, 'b>(
    graph: &'a RustItemGraph,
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
        for callee in &graph.items()[caller].callees {
            callers.entry(callee.as_str()).or_default().push(caller);
        }
    }
    let mut pending = users
        .iter()
        .filter(|(_, artifacts)| artifacts.len() > 1)
        .map(|(&name, _)| name)
        .collect::<BTreeSet<_>>();
    let terminals = if bind_terminals {
        let terminals = pending
            .iter()
            .copied()
            .filter(|name| {
                let item = &graph.items()[*name];
                !roots.contains(name)
                    && item.instance.is_none()
                    && item.callees.is_empty()
                    && item.statics.is_empty()
                    && name.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':' | b'.')
                    })
                    && callers.get(name).is_some_and(|callers| {
                        callers.iter().any(|caller| users[caller] == users[name])
                    })
                    && !references_owned_function(&item.body.body)
            })
            .collect::<BTreeSet<_>>();
        pending.retain(|name| !terminals.contains(name));
        terminals
    } else {
        BTreeSet::new()
    };
    let mut regions = Vec::new();
    while let Some(first) = pending.pop_first() {
        let mut members = BTreeSet::from([first]);
        let mut queue = vec![first];
        while let Some(member) = queue.pop() {
            let neighbors = graph.items()[member]
                .callees
                .iter()
                .map(String::as_str)
                .chain(callers.get(member).into_iter().flatten().copied());
            for neighbor in neighbors {
                if users[neighbor] == users[first] && pending.remove(neighbor) {
                    members.insert(neighbor);
                    queue.push(neighbor);
                }
            }
        }
        let exports = members
            .iter()
            .copied()
            .filter(|name| {
                roots.contains(name)
                    || callers
                        .get(name)
                        .into_iter()
                        .flatten()
                        .any(|caller| !members.contains(caller))
            })
            .collect::<BTreeSet<_>>();
        if exports.len() < members.len() {
            regions.push(SharedRegion {
                members: members.into_iter().collect(),
                exports,
            });
        }
    }
    (regions, terminals)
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

pub(super) fn groups<'a>(graph: &'a RustItemGraph, nodes: &BTreeSet<&'a str>) -> Vec<Vec<&'a str>> {
    let edges = |name: &str| graph.items()[name].callees.iter().map(String::as_str);
    let mut reverse = BTreeMap::<_, Vec<_>>::new();
    for &node in nodes {
        for callee in edges(node) {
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
                work.extend(edges(node).rev().map(|callee| (callee, false)));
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

    // Kosaraju yields source-to-sink order. Each SCC can join a group
    // already reachable by a direct edge. Tie breaks use stable symbols,
    // independent of content digests, crate IDs and worker completion.
    let mut owner = BTreeMap::<&str, &str>::new();
    let mut groups = BTreeMap::<&str, Vec<&str>>::new();
    for members in components.into_iter().rev() {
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
