use std::collections::{BTreeMap, BTreeSet, VecDeque};

use ra_ap_hir::{AssocItem, Function, ModuleDef, Semantics};
use ra_ap_syntax::{ast, AstNode};

use crate::ra_frontend::{canonical_identifier, database};

/// Index declarations by name over the source closure. An unresolved call
/// may introduce demand for any matching body and for the names it calls.
pub(super) fn dependencies(
    closure: &database::Closure<'_>,
    sem: &Semantics<'_, database::Database>,
    mut pending: VecDeque<String>,
) -> BTreeMap<String, BTreeSet<String>> {
    if pending.is_empty() {
        return BTreeMap::new();
    }
    let db = &closure.db;
    let mut modules: Vec<_> = closure
        .keys
        .keys()
        .map(|&krate| ra_ap_hir::Crate::from(krate).root_module(db))
        .collect();
    let mut by_name = BTreeMap::<_, Vec<Function>>::new();
    let mut index = |function: Function| {
        let name = function.name(db);
        by_name
            .entry(canonical_identifier(name.as_str()).to_owned())
            .or_default()
            .push(function);
    };
    while let Some(module) = modules.pop() {
        for definition in module.declarations(db) {
            match definition {
                ModuleDef::Module(child) => modules.push(child),
                ModuleDef::Function(function) => index(function),
                ModuleDef::Trait(trait_) => {
                    for item in trait_.items(db) {
                        if let AssocItem::Function(function) = item {
                            index(function);
                        }
                    }
                }
                _ => {}
            }
        }
        // These items come from the module's collected namespace, including
        // active item expansions. No receiver or substitution is inferred.
        for implementation in module.impl_defs(db) {
            for item in implementation.items(db) {
                if let AssocItem::Function(function) = item {
                    index(function);
                }
            }
        }
    }
    let mut calls = BTreeMap::<String, BTreeSet<String>>::new();
    while let Some(spelling) = pending.pop_front() {
        let name = canonical_identifier(&spelling).to_owned();
        if calls.contains_key(&name) {
            continue;
        }
        let callees: BTreeSet<_> = by_name
            .get(&name)
            .into_iter()
            .flatten()
            .filter_map(|&function| sem.source(function)?.value.body())
            .flat_map(|body| body.syntax().descendants())
            .filter_map(call_name)
            .collect();
        pending.extend(callees.iter().cloned());
        calls.insert(name, callees);
    }
    calls
}

fn call_name(node: ra_ap_syntax::SyntaxNode) -> Option<String> {
    let name = if let Some(call) = ast::MethodCallExpr::cast(node.clone()) {
        call.name_ref()?
    } else {
        let ast::Expr::PathExpr(path) = ast::CallExpr::cast(node)?.expr()? else {
            return None;
        };
        path.path()?.segment()?.name_ref()?
    };
    Some(canonical_identifier(name.text()).to_owned())
}
