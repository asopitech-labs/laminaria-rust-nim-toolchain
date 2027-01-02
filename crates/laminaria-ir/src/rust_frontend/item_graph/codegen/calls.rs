//! Select the native ABI and implementation of closed direct calls.
use super::{scalar, scalar_literal, CodegenItems};
use crate::types::{CollectionOp, Expr, FnFact, LibraryOp, Stmt};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

enum Parameter {
    Retained(usize),
    Constant(Expr),
    Unread,
}

#[derive(Clone)]
enum Argument {
    Unseen,
    Constant(Expr),
    Varies,
    Evaluate,
}

impl Argument {
    fn observe(&mut self, value: &Expr) {
        if !scalar_literal(value) {
            *self = Self::Evaluate;
        } else {
            match self {
                Self::Unseen => *self = Self::Constant(value.clone()),
                Self::Constant(previous) if !same_literal(previous, value) => *self = Self::Varies,
                _ => {}
            }
        }
    }
}

impl<'graph> CodegenItems<'graph> {
    pub(super) fn project_arguments(
        &mut self,
        members: &BTreeMap<&'graph str, usize>,
        candidates: &BTreeSet<&'graph str>,
    ) -> io::Result<()> {
        let mut calls = candidates
            .iter()
            .copied()
            .filter(|name| self.signature(name).params.iter().any(scalar))
            .map(|name| {
                (
                    name,
                    vec![Argument::Unseen; self.signature(name).params.len()],
                )
            })
            .collect::<BTreeMap<_, _>>();
        if calls.is_empty() {
            return Ok(());
        }
        for name in members.keys() {
            self.item(name).body.body.walk_exprs(&mut |expr| {
                if let Expr::Call(callee, args, _) = expr {
                    if let Some(readers) = calls.get_mut(callee.0.as_str()) {
                        for (reader, arg) in readers.iter_mut().zip(args) {
                            reader.observe(arg);
                        }
                    }
                }
            });
        }
        let mut projections = BTreeMap::new();
        for (name, arguments) in calls {
            let function = &self.item(name).body;
            let mut read = BTreeSet::new();
            let mut has_places = false;
            function.body.walk_exprs(&mut |expr| match expr {
                Expr::Param(index, _) => {
                    read.insert(*index);
                }
                Expr::Borrow(..) | Expr::Assign(..) | Expr::Deref(..) => has_places = true,
                _ => {}
            });
            let mut slots = Vec::with_capacity(function.params.len());
            let mut retained = 0;
            for (index, (argument, (_, ty))) in
                arguments.into_iter().zip(&function.params).enumerate()
            {
                let slot = match argument {
                    Argument::Constant(_) | Argument::Varies
                        if scalar(ty) && !read.contains(&index) =>
                    {
                        Some(Parameter::Unread)
                    }
                    Argument::Constant(value) if scalar(ty) && !has_places => {
                        Some(Parameter::Constant(value))
                    }
                    _ => None,
                };
                slots.push(slot.unwrap_or_else(|| {
                    let slot = Parameter::Retained(retained);
                    retained += 1;
                    slot
                }));
            }
            if retained != slots.len() {
                projections.insert(name, slots);
            }
        }
        if projections.is_empty() {
            return Ok(());
        }
        for &name in members.keys() {
            let item = self.item(name);
            let own = projections.get(name);
            if own.is_none()
                && !item
                    .callees
                    .iter()
                    .any(|callee| projections.contains_key(callee.as_str()))
            {
                continue;
            }
            let mut body = item.body.clone();
            body.body.walk_exprs_mut(&mut |expr| match expr {
                Expr::Param(index, _) => {
                    if let Some(own) = own {
                        match &own[*index] {
                            Parameter::Retained(index_after) => *index = *index_after,
                            Parameter::Constant(value) => *expr = value.clone(),
                            Parameter::Unread => unreachable!("parameter has a reader"),
                        }
                    }
                }
                Expr::Call(callee, args, _) => {
                    if let Some(slots) = projections.get(callee.0.as_str()) {
                        retain_parameters(args, slots);
                    }
                }
                _ => {}
            });
            if let Some(own) = own {
                retain_parameters(&mut body.params, own);
                self.signatures.insert(name, body.signature());
            }
            self.store_projection(name, body)?;
        }
        Ok(())
    }

    pub(super) fn normalize_forwarders(
        &mut self,
        members: &BTreeMap<&'graph str, usize>,
        candidates: &BTreeSet<&'graph str>,
    ) -> io::Result<()> {
        let mut callers = BTreeMap::<_, usize>::new();
        for name in members.keys() {
            for callee in &self.item(name).callees {
                *callers.entry(callee.as_str()).or_default() += 1;
            }
        }
        let mut forwarders = BTreeMap::<_, Vec<_>>::new();
        for &name in candidates {
            let body = &self.item(name).body;
            let Stmt::Return(Expr::Call(target, args, _), _) = &body.body else {
                continue;
            };
            let Some(&callee) = candidates.get(target.0.as_str()) else {
                continue;
            };
            if callers.get(callee).is_some_and(|&count| count > 1)
                && self.signature(name) == self.signature(callee)
                && args.iter().enumerate().all(|(position, value)| {
                    matches!(value, Expr::Param(index, _) if *index == position)
                })
                && body.params.iter().all(|(_, ty)| scalar(ty))
            {
                forwarders.entry(callee).or_default().push(name);
            }
        }
        let mut pending = forwarders
            .keys()
            .copied()
            .filter(|&name| external_forwarder(&self.item(name).body))
            .collect::<Vec<_>>();
        while let Some(provider) = pending.pop() {
            for &name in forwarders.get(provider).into_iter().flatten() {
                let mut body = self.item(name).body.clone();
                body.body = self.item(provider).body.body.clone();
                self.store_projection(name, body)?;
                // Like rustc's UsageMap, record the immediate user and
                // provider. The terminal source alone loses edits to the
                // intermediate body selected for a private copy.
                self.forwarded_bodies.insert(name, provider);
                pending.push(name);
            }
        }
        Ok(())
    }

    pub fn forwards_external_result(&self, name: &str) -> bool {
        external_forwarder(&self.item(name).body)
    }
}

fn same_literal(left: &Expr, right: &Expr) -> bool {
    match (left, right) {
        (Expr::IntLit(a, x, _), Expr::IntLit(b, y, _)) => a == b && x == y,
        (Expr::WideIntLit(a, x, _), Expr::WideIntLit(b, y, _)) => a == b && x == y,
        (Expr::FloatLit(a, _), Expr::FloatLit(b, _)) => a == b,
        (Expr::BoolLit(a, _), Expr::BoolLit(b, _)) => a == b,
        (Expr::CharLit(a, _), Expr::CharLit(b, _)) => a == b,
        (Expr::Unit(..), Expr::Unit(..)) => true,
        _ => false,
    }
}

fn retain_parameters<T>(values: &mut Vec<T>, slots: &[Parameter]) {
    debug_assert_eq!(values.len(), slots.len());
    let mut slots = slots.iter();
    values.retain(|_| matches!(slots.next(), Some(Parameter::Retained(_))));
}

fn external_forwarder(function: &FnFact) -> bool {
    matches!(&function.body,
        Stmt::Return(Expr::Collection(CollectionOp::Library(LibraryOp::ForeignCall(_)), args, _), _)
        if args.iter().all(|arg| matches!(arg, Expr::Param(..)) || scalar_literal(arg)))
}
