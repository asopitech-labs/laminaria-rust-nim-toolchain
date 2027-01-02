//! Native projections for functions observed only by a closed set of executables.
use super::{invalid, scalar, scalar_literal, CodegenItems, RustItem};
use crate::types::{CollectionOp, Expr, FnFact, LibraryOp, LocalId, Stmt, ValueType};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

impl<'graph> CodegenItems<'graph> {
    pub fn project_shared_executables<'view, Exports: IntoIterator<Item = &'view str>>(
        &mut self,
        executables: impl IntoIterator<Item = Exports>,
    ) -> io::Result<()> {
        let typed = self.typed;
        let mut counts = BTreeMap::new();
        let mut roots = BTreeSet::new();
        for exports in executables {
            let exports = exports
                .into_iter()
                .map(|name| {
                    typed
                        .items
                        .get_key_value(name)
                        .map(|(key, _)| key.as_str())
                        .ok_or_else(|| invalid(format!("unknown artifact export {name}")))
                })
                .collect::<io::Result<Vec<_>>>()?;
            for name in self.reachable_from(exports.iter().copied())? {
                let name = typed
                    .items
                    .get_key_value(name)
                    .expect("reachable item")
                    .0
                    .as_str();
                *counts.entry(name).or_insert(0usize) += 1;
            }
            roots.extend(exports);
        }
        let mut candidates = counts
            .iter()
            .filter(|&(name, &users)| {
                let item = self.item(name);
                users > 1
                    && !roots.contains(name)
                    && item.instance.is_none()
                    && item.statics.is_empty()
            })
            .map(|(&name, _)| name)
            .collect::<BTreeSet<_>>();
        if candidates.is_empty() {
            return Ok(());
        }
        // These uses do not admit changing the definition's ABI or identity.
        for &name in counts.keys() {
            self.item(name)
                .body
                .body
                .walk_exprs(&mut |expr| match expr {
                    Expr::Try(_, Some(function), _) => {
                        candidates.remove(function.0.as_str());
                    }
                    Expr::Collection(
                        CollectionOp::Library(LibraryOp::DynUpcast { methods, .. }),
                        _,
                        _,
                    ) => {
                        for function in methods {
                            candidates.remove(function.0.as_str());
                        }
                    }
                    Expr::Collection(
                        CollectionOp::Library(LibraryOp::ForeignCall(function)),
                        _,
                        _,
                    ) => {
                        if let Some(name) = function.symbol.strip_prefix("laminaria.") {
                            candidates.remove(name);
                        }
                    }
                    _ => {}
                });
        }
        self.project_arguments(&counts, &candidates)?;
        self.normalize_forwarders(&counts, &candidates)?;
        let may_discard = candidates
            .iter()
            .copied()
            .filter(|name| {
                scalar(&self.signature(name).result)
                    && self.signature(name).result != ValueType::Unit
            })
            .collect::<BTreeSet<_>>();
        let live = self.result_users(counts.keys().copied(), &may_discard);
        let discarded = may_discard
            .difference(&live)
            .copied()
            .collect::<BTreeSet<_>>();
        let projections = counts
            .keys()
            .filter_map(|&name| {
                self.project_result(name, &discarded)
                    .map(|body| (name, body))
            })
            .collect::<Vec<_>>();

        // Giving the same implementation two ABIs costs more when its
        // readers could already share it. Require formerly distinct inputs
        // to become equivalent after projecting the unused results.
        let mut projected_keys = BTreeMap::new();
        let mut shareable = false;
        for (name, body) in &projections {
            if discarded.contains(name) {
                let original = &self.item(name).body;
                if let Some(previous) = projected_keys.insert(producer_input(body)?, original) {
                    if producer_input(previous)? != producer_input(original)? {
                        shareable = true;
                        break;
                    }
                }
            }
        }
        self.discarded_returns = discarded;
        if !shareable {
            return Ok(());
        }
        for &name in &self.discarded_returns {
            let mut signature = self.signature(name).clone();
            signature.result = ValueType::Unit;
            self.signatures.insert(name, signature);
        }
        for (name, body) in projections {
            self.store_projection(name, body)?;
        }
        self.share_equal_bodies(counts.into_keys(), &candidates)
    }

    pub fn reads_owned_result(&self, name: &str) -> bool {
        self.reads_result(name, |_| true)
    }

    pub fn reads_result_of(&self, name: &str, callee: &str) -> bool {
        self.reads_result(name, |target| target == callee)
    }

    fn reads_result(&self, name: &str, includes: impl Fn(&str) -> bool) -> bool {
        let mut reads = false;
        visit_used_call_results(&self.item(name).body.body, |callee| {
            reads |= includes(callee)
        });
        reads
    }

    fn result_users(
        &self,
        members: impl Iterator<Item = &'graph str>,
        candidates: &BTreeSet<&str>,
    ) -> BTreeSet<&'graph str> {
        let mut demanded = BTreeSet::new();
        let mut forwarded = BTreeMap::new();
        for name in members {
            let body = &self.item(name).body.body;
            let mut ignored = discarded_values(body);
            body.walk_all(&mut |_| {}, &mut |stmt| match stmt {
                Stmt::Return(expr @ Expr::Call(target, _, _), _) if candidates.contains(name) => {
                    let target = self
                        .typed
                        .items
                        .get_key_value(&target.0)
                        .expect("owned call")
                        .0
                        .as_str();
                    forwarded.entry(name).or_insert_with(Vec::new).push(target);
                    ignored.insert(std::ptr::from_ref(expr));
                }
                _ => {}
            });
            body.walk_exprs(&mut |expr| {
                if let Expr::Call(target, _, _) = expr {
                    if candidates.contains(target.0.as_str())
                        && !ignored.contains(&std::ptr::from_ref(expr))
                    {
                        demanded.insert(
                            self.typed
                                .items
                                .get_key_value(&target.0)
                                .expect("owned call")
                                .0
                                .as_str(),
                        );
                    }
                }
            });
        }
        let mut pending = demanded.iter().copied().collect::<Vec<_>>();
        while let Some(name) = pending.pop() {
            for &callee in forwarded.get(name).into_iter().flatten() {
                if candidates.contains(callee) && demanded.insert(callee) {
                    pending.push(callee);
                }
            }
        }
        demanded
    }

    fn project_result(&self, name: &str, discarded: &BTreeSet<&str>) -> Option<FnFact> {
        let original = self.item(name);
        let returns_unit = discarded.contains(name);
        if !returns_unit
            && original
                .callees
                .iter()
                .all(|callee| !discarded.contains(callee.as_str()))
        {
            return None;
        }
        let mut function = original.body.clone();
        let used = used_locals(&function.body);
        if returns_unit {
            function.return_type = ValueType::Unit;
        }
        function
            .body
            .walk_all_mut(&mut |_| {}, &mut |stmt| match stmt {
                Stmt::Return(value, provenance) if returns_unit => {
                    let end = Stmt::ReturnUnit(provenance.clone());
                    *stmt = if scalar_literal(value)
                        || matches!(value, Expr::Param(..) | Expr::Local(..))
                    {
                        end
                    } else {
                        evaluate(value, Box::new(end), provenance.clone())
                    };
                }
                Stmt::Let {
                    local,
                    value,
                    body,
                    provenance,
                } if !used.contains(local) && self.scalar_call(value) => {
                    let end =
                        std::mem::replace(body, Box::new(Stmt::Fallthrough(provenance.clone())));
                    *stmt = evaluate(value, end, provenance.clone());
                }
                _ => {}
            });
        (function != original.body).then_some(function)
    }

    fn scalar_call(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Call(callee, _, _) => scalar(&self.signature(&callee.0).result),
            Expr::Collection(CollectionOp::Library(LibraryOp::ForeignCall(function)), _, _) => {
                scalar(&function.signature.result)
            }
            _ => false,
        }
    }

    fn share_equal_bodies(
        &mut self,
        members: impl Iterator<Item = &'graph str>,
        candidates: &BTreeSet<&'graph str>,
    ) -> io::Result<()> {
        let mut callers = BTreeMap::<_, Vec<_>>::new();
        let mut remaining = BTreeMap::new();
        let mut ready = BTreeSet::new();
        for name in members {
            let item = self.item(name);
            if item.callees.is_empty() {
                ready.insert(name);
            }
            remaining.insert(name, item.callees.len());
            for callee in &item.callees {
                callers
                    .entry(
                        self.typed
                            .items
                            .get_key_value(callee)
                            .expect("owned call")
                            .0
                            .as_str(),
                    )
                    .or_default()
                    .push(name);
            }
        }
        let mut classes = BTreeMap::new();
        let mut representatives = BTreeMap::new();
        let mut processed = BTreeSet::new();
        while let Some(name) = ready.pop_first() {
            processed.insert(name);
            self.bind_calls(name, &representatives)?;
            let item = self.item(name);
            if candidates.contains(name) && !references_excluded(item) {
                // The owned IR refers to arguments by index. Parameter spelling
                // and the identity of this private definition are immaterial.
                let template = producer_input(&item.body)?;
                let representative = *classes.entry(template).or_insert(name);
                if representative != name {
                    representatives.insert(name, representative);
                }
            }
            for &caller in callers.get(name).into_iter().flatten() {
                let count = remaining
                    .get_mut(caller)
                    .expect("caller in the same closure");
                *count -= 1;
                if *count == 0 {
                    ready.insert(caller);
                }
            }
        }
        // Recursion remains independently owned. Its calls to proved classes
        // in the acyclic portion can still name the shared implementation.
        for name in remaining
            .into_keys()
            .filter(|name| !processed.contains(name))
        {
            self.bind_calls(name, &representatives)?;
        }
        // Changing a returned literal preserves the references in the
        // template or its signature. Producers with different bound
        // references, result types, or arities cannot become equal.
        let mut by_inputs = BTreeMap::new();
        let mut peers = BTreeSet::new();
        for &name in candidates {
            let item = self.item(name);
            let inputs = (
                &item.callees,
                &item.body.return_type,
                item.body.params.len(),
            );
            if let Some(previous) = by_inputs.insert(inputs, name) {
                peers.extend([previous, name]);
            }
        }
        self.producer_peers = peers;
        self.shared_producers = representatives.values().copied().collect();
        self.body_aliases = representatives;
        Ok(())
    }

    fn bind_calls(
        &mut self,
        name: &'graph str,
        representatives: &BTreeMap<&str, &str>,
    ) -> io::Result<()> {
        let item = self.item(name);
        if item
            .callees
            .iter()
            .all(|callee| !representatives.contains_key(callee.as_str()))
        {
            return Ok(());
        }
        let mut function = item.body.clone();
        function.body.walk_exprs_mut(&mut |expr| {
            if let Expr::Call(callee, _, _) = expr {
                if let Some(representative) = representatives.get(callee.0.as_str()) {
                    callee.0 = (*representative).to_owned();
                }
            }
        });
        self.store_projection(name, function)
    }
}

fn producer_input(function: &FnFact) -> io::Result<Vec<u8>> {
    Ok(serde_json::to_vec(&(function.signature(), &function.body))?)
}

/// Visit the calls whose result is observed somewhere in this body.
pub(crate) fn visit_used_call_results(body: &Stmt, mut visit: impl FnMut(&str)) {
    let discarded = discarded_values(body);
    body.walk_exprs(&mut |expr| {
        if let Expr::Call(callee, ..) = expr {
            if !discarded.contains(&std::ptr::from_ref(expr)) {
                visit(&callee.0);
            }
        }
    });
}

fn discarded_values(body: &Stmt) -> BTreeSet<*const Expr> {
    let used = used_locals(body);
    let mut discarded = BTreeSet::new();
    body.walk_all(&mut |_| {}, &mut |stmt| match stmt {
        Stmt::Eval { expr, .. } => {
            discarded.insert(std::ptr::from_ref(expr));
        }
        Stmt::Let { local, value, .. } if !used.contains(local) => {
            discarded.insert(std::ptr::from_ref(value));
        }
        _ => {}
    });
    discarded
}

fn used_locals(body: &Stmt) -> BTreeSet<LocalId> {
    let mut used = BTreeSet::new();
    body.walk_exprs(&mut |expr| {
        if let Expr::Local(local, _) = expr {
            used.insert(*local);
        }
    });
    used
}

fn evaluate(expr: &mut Expr, body: Box<Stmt>, provenance: crate::types::Provenance) -> Stmt {
    Stmt::Eval {
        expr: std::mem::replace(expr, Expr::Unit(provenance.clone())),
        body,
        provenance,
    }
}

fn references_excluded(item: &RustItem) -> bool {
    let mut excluded = false;
    item.body.body.walk_exprs(&mut |expr| {
        excluded |= match expr {
            Expr::Call(callee, _, _) => callee.0 == item.body.name,
            Expr::Try(_, Some(_), _)
            | Expr::Collection(CollectionOp::Library(LibraryOp::DynUpcast { .. }), _, _) => true,
            _ => false,
        };
    });
    excluded
}
