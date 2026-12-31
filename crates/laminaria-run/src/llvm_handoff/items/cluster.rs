//! Deterministic SCC condensation followed by sink-first reachability packing.
use super::*;

const LIMIT: usize = 8;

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
