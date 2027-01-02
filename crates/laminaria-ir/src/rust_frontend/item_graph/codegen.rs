//! A9 reads the surviving codegen dependencies of a typed item.
use super::{invalid, project_inputs, reachable_items, LoweredModule, RustItem, RustItemGraph};
use crate::types::{Expr, FnFact, FnSignature, LocalId, Stmt, ValueType};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::ops::Deref;

mod calls;
mod producers;

pub(crate) use producers::visit_used_call_results;

pub struct CodegenItems<'a> {
    typed: &'a RustItemGraph,
    projected: BTreeMap<&'a str, RustItem>,
    signatures: BTreeMap<&'a str, FnSignature>,
    shared_producers: BTreeSet<&'a str>,
    body_aliases: BTreeMap<&'a str, &'a str>,
    forwarded_bodies: BTreeMap<&'a str, &'a str>,
    discarded_returns: BTreeSet<&'a str>,
    producer_peers: BTreeSet<&'a str>,
}

impl<'a> Deref for CodegenItems<'a> {
    type Target = RustItemGraph;

    fn deref(&self) -> &Self::Target {
        self.typed
    }
}

impl<'graph> CodegenItems<'graph> {
    fn get(&self, name: &str) -> Option<&RustItem> {
        self.projected
            .get(name)
            .or_else(|| self.typed.items.get(name))
    }

    pub fn item(&self, name: &str) -> &RustItem {
        self.get(name).expect("item in the shared graph")
    }

    pub fn signature(&self, name: &str) -> &FnSignature {
        self.signatures
            .get(name)
            .unwrap_or_else(|| self.typed.signature(name))
    }

    pub fn reachable_from<'a>(
        &'a self,
        roots: impl IntoIterator<Item = &'a str>,
    ) -> io::Result<BTreeSet<&'a str>> {
        reachable_items(roots, |name| self.get(name))
    }

    pub fn module_for(&self, symbols: &[&str]) -> io::Result<LoweredModule> {
        self.typed
            .module_from_items(symbols, |name| self.get(name), |name| self.signature(name))
    }

    pub fn has_projections(&self) -> bool {
        !self.projected.is_empty()
    }

    pub fn selected_body_is_projected(&self, name: &str) -> bool {
        self.projected.contains_key(name)
    }

    pub fn shares_bodies(&self) -> bool {
        !self.shared_producers.is_empty()
    }

    pub fn is_shared_producer(&self, name: &str) -> bool {
        self.shared_producers.contains(name)
    }

    pub fn body_aliases(&self) -> impl Iterator<Item = (&'graph str, &'graph str)> + '_ {
        self.body_aliases
            .iter()
            .map(|(&name, &producer)| (name, producer))
    }

    pub fn forwarded_bodies(&self) -> impl Iterator<Item = (&'graph str, &'graph str)> + '_ {
        self.forwarded_bodies
            .iter()
            .map(|(&name, &provider)| (name, provider))
    }

    /// A verified change to an existing returned integer cannot move this
    /// definition across object boundaries when its result is retained and
    /// no producer with the same body dependencies can join its class.
    pub fn stable_literal_return(&self, name: &str) -> bool {
        if self.discarded_returns.contains(name)
            || self.producer_peers.contains(name)
            || self.signature(name).result != ValueType::I32
        {
            return false;
        }
        let mut returns_literal = false;
        self.item(name)
            .body
            .body
            .walk_all(&mut |_| {}, &mut |stmt| {
                returns_literal |= matches!(stmt, Stmt::Return(Expr::IntLit(..), _));
            });
        returns_literal
    }

    /// A body-only edit with the same uses cannot change the producer class.
    pub fn stable_body_provider(&self, name: &str) -> bool {
        self.shares_bodies()
            && !self.discarded_returns.contains(name)
            && !self.producer_peers.contains(name)
            && !self.forwarded_bodies.contains_key(name)
    }

    pub fn stable_terminal_arguments(&self, name: &str) -> bool {
        !self.discarded_returns.contains(name)
            && !self.producer_peers.contains(name)
            && self.forwards_external_result(name)
            && !self
                .forwarded_bodies
                .values()
                .any(|provider| *provider == name)
    }

    fn store_projection(&mut self, name: &'graph str, body: FnFact) -> io::Result<()> {
        let original = self.item(name);
        if body == original.body {
            return Ok(());
        }
        // Private ABI projections remove only scalar parameters or results.
        // Collect named layouts from the typed signature table and use the
        // projected signatures for imports.
        let (imports, layouts) = project_inputs(
            std::iter::once(&body),
            |callee| callee == name,
            &self.typed.signatures,
            &self.typed.layouts,
        )
        .map_err(invalid)?;
        self.projected.insert(
            name,
            RustItem {
                body,
                callees: imports.into_keys().collect(),
                layouts: layouts.types().collect(),
                instance: original.instance.clone(),
                statics: original.statics.clone(),
            },
        );
        Ok(())
    }
}

impl RustItemGraph {
    pub fn codegen_items(&self, optimize: bool) -> io::Result<CodegenItems<'_>> {
        let mut codegen = CodegenItems {
            typed: self,
            projected: BTreeMap::new(),
            signatures: BTreeMap::new(),
            shared_producers: BTreeSet::new(),
            body_aliases: BTreeMap::new(),
            forwarded_bodies: BTreeMap::new(),
            discarded_returns: BTreeSet::new(),
            producer_peers: BTreeSet::new(),
        };
        if optimize {
            let mut inert_calls = BTreeSet::new();
            let mut empty_values = BTreeMap::new();
            for (name, item) in &self.items {
                if inert_scalar_function(&item.body) {
                    inert_calls.insert(name.as_str());
                }
                if let Some(value) = empty_value(self, &item.body) {
                    empty_values.insert(name.as_str(), value);
                }
            }
            for (name, item) in &self.items {
                if let Some(body) = project(item, &inert_calls, &empty_values) {
                    codegen.store_projection(name, body)?;
                }
            }
        }
        Ok(codegen)
    }
}

fn scalar(ty: &ValueType) -> bool {
    ty.is_integer()
        || matches!(
            ty,
            ValueType::Bool | ValueType::Char | ValueType::F32 | ValueType::F64 | ValueType::Unit
        )
}

fn scalar_literal(value: &Expr) -> bool {
    matches!(
        value,
        Expr::IntLit(..)
            | Expr::WideIntLit(..)
            | Expr::BoolLit(..)
            | Expr::Unit(..)
            | Expr::CharLit(..)
            | Expr::FloatLit(..)
    )
}

// No calls, storage operations, traps, loops or drop-capable values enter this
// proof. The callers still have to establish that evaluating their arguments
// is inert.
pub(crate) fn inert_scalar_function(function: &FnFact) -> bool {
    scalar(&function.return_type)
        && function.params.iter().all(|(_, ty)| scalar(ty))
        && match &function.body {
            Stmt::Return(value, _) => scalar_literal(value) || matches!(value, Expr::Param(..)),
            Stmt::ReturnUnit(_) => true,
            _ => false,
        }
}

fn empty_value<'a>(graph: &RustItemGraph, function: &'a FnFact) -> Option<&'a str> {
    let (ValueType::Struct(ty), Stmt::Return(Expr::Struct(name, fields, _), _)) =
        (&function.return_type, &function.body)
    else {
        return None;
    };
    (function.params.is_empty()
        && ty == name
        && fields.is_empty()
        && graph.layouts.structs.get(ty).is_some_and(Vec::is_empty)
        && !graph.layouts.needs_drop(&function.return_type))
    .then_some(name)
}

fn inert_initializer(value: &Expr, calls: &BTreeSet<&str>) -> bool {
    scalar_literal(value)
        || matches!(value, Expr::Call(name, args, _) if calls.contains(name.0.as_str())
            && args.iter().all(|arg| scalar_literal(arg) || matches!(arg, Expr::Local(..) | Expr::Param(..))))
}

fn project(
    item: &RustItem,
    inert_calls: &BTreeSet<&str>,
    empty_values: &BTreeMap<&str, &str>,
) -> Option<FnFact> {
    let mut prunable = false;
    item.body.body.walk_all(&mut |_| {}, &mut |stmt| {
        prunable |=
            matches!(stmt, Stmt::Let { value, .. } if inert_initializer(value, inert_calls));
    });
    if !prunable
        && !item
            .callees
            .iter()
            .any(|callee| empty_values.contains_key(callee.as_str()))
    {
        return None;
    }
    let mut body = item.body.clone();
    let mut used = BTreeMap::<LocalId, usize>::new();
    if prunable {
        body.body.walk_exprs(&mut |expr| {
            if let Expr::Local(id, _) = expr {
                *used.entry(*id).or_default() += 1;
            }
        });
    }
    body.body.walk_all_mut(
        &mut |expr| {
            if let Expr::Call(name, args, _) = expr {
                if args.is_empty() {
                    if let Some(&ty) = empty_values.get(name.0.as_str()) {
                        *expr = Expr::Struct(ty.to_owned(), Vec::new(), expr.provenance().clone());
                    }
                }
            }
        },
        &mut |stmt| {
            let Stmt::Let {
                local,
                value,
                body,
                provenance,
            } = stmt
            else {
                return;
            };
            if prunable
                && used.get(local).copied().unwrap_or_default() == 0
                && inert_initializer(value, inert_calls)
            {
                value.walk(&mut |expr| {
                    if let Expr::Local(id, _) = expr {
                        *used.get_mut(id).expect("counted local use") -= 1;
                    }
                });
                *stmt = std::mem::replace(body.as_mut(), Stmt::Fallthrough(provenance.clone()));
            }
        },
    );
    (body != item.body).then_some(body)
}
