//! Prove stability of published native placement from the declared source edits.
use super::{namespace, BTreeMap, Cache, CallEdgeDelta};

pub(super) fn existing_effect_region<'a>(
    previous: &Cache,
    proposed: &namespace::Projection,
    roots: &[&'a str],
) -> Option<&'a str> {
    use crate::types::{CollectionOp, Expr, LibraryOp};

    let &root = roots.first()?;
    if roots.iter().any(|&other| other != root)
        || !proposed.items.get(root)?.additional_foreign_effect
    {
        return None;
    }
    // Adding a call into an already effectful region does not change which
    // entry points qualify for a call-free native proof.
    previous
        .reachable_from([root])
        .into_iter()
        .any(|name| {
            let mut external = false;
            previous.items[name]
                .body
                .body
                .walk_exprs(&mut |expression| {
                    external |= matches!(
                        expression,
                        Expr::Collection(CollectionOp::Library(LibraryOp::ForeignCall(_)), _, _)
                    );
                });
            external
        })
        .then_some(root)
}

/// Prove that the shared producer still has the same native ABI. A9 keeps
/// the edited signatures and call uses in the logical prediction.
pub(super) fn constant_argument_producer<'a>(
    previous: &Cache,
    proposed: &namespace::Projection,
    roots: &[&'a str],
) -> Option<&'a str> {
    use crate::types::{CollectionOp, Expr, LibraryOp};

    previous.object_partition.native.as_ref()?;
    let producer = roots.iter().copied().find(|name| {
        proposed
            .items
            .get(*name)
            .is_some_and(|item| item.lifted_literal.is_some())
    })?;
    let (width, _) = proposed.items[producer].lifted_literal?;
    if roots.iter().any(|&name| {
        name != producer
            && !proposed
                .items
                .get(name)
                .is_some_and(|item| item.caller_arguments.contains_key(producer))
    }) {
        return None;
    }
    let mut users = 0;
    for (artifact, binding) in &previous.roots {
        if previous.active_request(artifact).is_none() {
            continue;
        }
        let exports = binding.exports.values().map(String::as_str);
        if !binding.kind.is_executable() || exports.clone().any(|name| name == producer) {
            return None;
        }
        users += usize::from(previous.reachable_from(exports).contains(producer));
    }
    if users < 2 {
        return None;
    }
    let mut supply = None;
    for name in previous.active_items() {
        let caller = &previous.items.get(name)?.body;
        let mut calls = 0;
        let mut other_reference = false;
        caller.body.walk_exprs(&mut |expr| match expr {
            Expr::Call(target, parameters, _) if target.0 == producer => {
                calls += 1;
                other_reference |= !parameters.is_empty();
            }
            Expr::Try(_, Some(target), _) if target.0 == producer => other_reference = true,
            Expr::Collection(CollectionOp::Library(LibraryOp::DynUpcast { methods, .. }), _, _) => {
                other_reference |= methods.iter().any(|target| target.0 == producer);
            }
            Expr::Collection(CollectionOp::Library(LibraryOp::ForeignCall(target)), _, _) => {
                other_reference |= target.symbol.strip_prefix("laminaria.") == Some(producer);
            }
            _ => {}
        });
        if other_reference {
            return None;
        }
        if calls == 0 {
            continue;
        }
        let arguments = proposed.items.get(name)?.caller_arguments.get(producer)?;
        if arguments.len() != calls {
            return None;
        }
        for argument in arguments {
            if argument.width.is_some_and(|found| found != width)
                || argument.value > width.max()
                || supply.is_some_and(|previous| previous != argument.value)
            {
                return None;
            }
            supply = Some(argument.value);
        }
    }
    supply.map(|_| producer)
}

/// Check the inputs of the forwarder normalization against the previous
/// published work partition. The newly resolved call is still an A9 edge.
pub(super) fn unchanged_terminal_redirection(
    previous: &Cache,
    proposed: &namespace::Projection,
    roots: &[&str],
    edges: &BTreeMap<String, CallEdgeDelta>,
) -> Option<()> {
    use crate::types::{Expr, Stmt};

    let &root = roots.first()?;
    let native = previous.object_partition.native.as_ref()?;
    let item = proposed.items.get(root)?;
    if edges.len() != 1
        || roots.iter().any(|&name| name != root)
        || !native.stable_terminals.contains(root)
        || native.has_body_copies(root)
        || !item.complete
        || !item.stable_declared_abi
        || !item.tail_call_without_arguments
    {
        return None;
    }
    let delta = edges.get(root)?;
    if !delta.removed.is_empty() || delta.added.len() != 1 {
        return None;
    }
    let target = delta.added.first()?.as_str();
    let prior = &previous.items.get(root)?.body;
    let peer = &previous.items.get(target)?.body;
    if !prior.params.is_empty()
        || prior.signature() != peer.signature()
        || serde_json::to_vec(&prior.body).ok()? != serde_json::to_vec(&peer.body).ok()?
    {
        return None;
    }
    for (artifact, binding) in &previous.roots {
        if previous.active_request(artifact).is_none() {
            continue;
        }
        let exports = binding.exports.values().map(String::as_str);
        if exports.clone().any(|name| name == target) {
            return None;
        }
        let used = previous.reachable_from(exports);
        if used.contains(root) && !used.contains(target) {
            return None;
        }
    }
    // The additional call makes this a multi-reader provider. If another
    // reader could become a new forwarder at that threshold, keep the
    // conservative native prediction.
    let mut readers = previous
        .active_items()
        .into_iter()
        .filter_map(|name| previous.items.get(name))
        .filter(|old| old.evidence.callees.contains(target));
    let first = readers.next()?;
    if readers.next().is_none()
        && matches!(&first.body.body, Stmt::Return(Expr::Call(callee, _, _), _) if callee.0 == target)
    {
        return None;
    }
    Some(())
}
