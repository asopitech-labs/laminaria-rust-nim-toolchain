//! Verify a closed scalar body against the current module resolver.
use std::{collections::BTreeMap, path::Path};

use ast::{HasArgList, HasAttrs, HasGenericParams};
use ra_ap_hir::{BuiltinType, Function, ModPath, ModuleDef, Semantics, Type};
use ra_ap_hir_expand::HirFileId;
use ra_ap_syntax::{ast, AstNode};

use super::super::{canonical_identifier, database, resolution::DemandLookup, Namespace};
use super::{
    artifacts::{canonical_path, function},
    incremental::{position, Replay, ReusableItem},
    reads::source_tokens,
    Dependency, DependencySet, OwnedCrate, SelectedDeclaration,
};
use crate::types::{Expr, IntWidth, Stmt, ValueType};

pub(super) fn closed_bodies(
    closure: &database::Closure<'_>,
    sem: &Semantics<'_, database::Database>,
    crates: &std::collections::BTreeMap<&str, &OwnedCrate>,
    replay: &Replay<'_>,
) -> BTreeMap<String, Option<Vec<u8>>> {
    let lookups = DemandLookup::new(&closure.db);
    replay
        .rechecks()
        .filter_map(|(name, item)| {
            let reads = validate(closure, sem, &lookups, crates, name, &item)?;
            Some((name.to_owned(), reads))
        })
        .collect()
}

fn validate(
    closure: &database::Closure<'_>,
    sem: &Semantics<'_, database::Database>,
    lookups: &DemandLookup<'_>,
    crates: &std::collections::BTreeMap<&str, &OwnedCrate>,
    name: &str,
    item: &ReusableItem,
) -> Option<Option<Vec<u8>>> {
    let db = &closure.db;
    let old = &item.body;
    let current = function(closure, name).ok()?;
    if !old.params.is_empty() || scalar_result(db, current)? != old.return_type {
        return None;
    }
    let source = sem.source(current)?;
    if source.file_id.is_macro() {
        return None;
    }
    let syntax = source.value;
    if !simple_signature(&syntax) {
        return None;
    }
    let range = sem.original_range_opt(syntax.syntax())?;
    let file = closure
        .files
        .iter()
        .find(|file| file.id.file_id(db) == range.file_id.file_id(db))?;
    let source_text = &crates[file.crate_key].files[file.path];
    if Path::new(file.crate_key).join(file.path) != old.provenance.source_file
        || position(source_text, usize::from(range.range.start())).ok()?
            != old.provenance.span.start
        || position(source_text, usize::from(range.range.end())).ok()? != old.provenance.span.end
    {
        return None;
    }
    let closed = closed_syntax(closure, sem, lookups, current, source.file_id, &syntax)?;
    match (&closed.target, &old.body) {
        (None, Stmt::Return(Expr::IntLit(..) | Expr::BoolLit(..), _)) => {}
        (Some(selected), Stmt::Return(Expr::Call(target, args, _), _))
            if selected == &target.0 && args.is_empty() => {}
        _ => return None,
    }
    let previous = DependencySet::decode(&item.observations)?;
    if previous.accepts(&closed.reads) {
        return Some(None);
    }
    // The evaluator above proved the exact typed call and ABI. If only its
    // search path moved, keep the body and publish the current path.
    if previous.verify_closed_resolution(&closed.reads)? {
        return Some(Some(closed.reads.encode().ok()?));
    }
    None
}

pub(super) struct ClosedSyntax {
    pub body: ast::BlockExpr,
    pub expression: ast::Expr,
    pub reads: DependencySet,
    pub(super) target: Option<String>,
}

/// Project the syntax and actual resolver reads of a closed scalar body.
/// Macro callers supply the expansion file so path lookup uses its hygiene.
pub(super) fn closed_syntax(
    closure: &database::Closure<'_>,
    sem: &Semantics<'_, database::Database>,
    lookups: &DemandLookup<'_>,
    current: Function,
    file: HirFileId,
    syntax: &ast::Fn,
) -> Option<ClosedSyntax> {
    let body = syntax.body()?;
    let list = body.stmt_list()?;
    if list.statements().next().is_some() {
        return None;
    }
    closed_expression(
        closure,
        sem,
        lookups,
        current,
        file,
        syntax,
        list.tail_expr()?,
    )
}

pub(super) fn closed_expression(
    closure: &database::Closure<'_>,
    sem: &Semantics<'_, database::Database>,
    lookups: &DemandLookup<'_>,
    current: Function,
    file: HirFileId,
    syntax: &ast::Fn,
    mut expression: ast::Expr,
) -> Option<ClosedSyntax> {
    let db = &closure.db;
    let result = scalar_result(db, current)?;
    while let ast::Expr::ParenExpr(paren) = expression {
        expression = paren.expr()?;
    }
    let mut reads = DependencySet::default();
    reads.record(
        Dependency::Tokens(canonical_path(closure, ModuleDef::Function(current)).ok()?),
        Some(&source_tokens(syntax.syntax()).ok()?),
    );
    let target = match &expression {
        ast::Expr::Literal(_) => None,
        ast::Expr::CallExpr(call) if call.arg_list()?.args().next().is_none() => {
            let ast::Expr::PathExpr(callee) = call.expr()? else {
                return None;
            };
            let path = callee.path()?;
            let module = current.module(db).into();
            let spans = file.span_map(db);
            let mod_path =
                |path| ModPath::from_src(db, path, &mut |range| spans.span_for_range(range).ctx);
            let mut unowned_lookup = false;
            let found = lookups
                .observed_definition(
                    module,
                    &mod_path(path.clone())?,
                    Namespace::Value,
                    &mut |read| {
                        let lookup = || {
                            let module =
                                canonical_path(closure, ModuleDef::Module(read.module.into()))
                                    .ok()?;
                            let value = match read.definition {
                                Some(definition) => {
                                    Some(canonical_path(closure, definition.into()).ok()?)
                                }
                                None => None,
                            };
                            Some((module, value))
                        };
                        if let Some((module, value)) = lookup() {
                            reads.record(
                                super::reads::lookup_key(module, &read),
                                value.as_deref().map(str::as_bytes),
                            );
                        } else {
                            unowned_lookup = true;
                        }
                    },
                )
                .ok()
                .flatten()?;
            let ModuleDef::Function(found) = found.into() else {
                return None;
            };
            let selected = canonical_path(closure, ModuleDef::Function(found)).ok()?;
            if unowned_lookup
                || scalar_result(db, found)? != result
                || !simple_signature(&sem.source(found)?.value)
            {
                return None;
            }
            let scope = match path.qualifier() {
                Some(prefix) => {
                    let definition = lookups
                        .observed_definition(
                            module,
                            &mod_path(prefix)?,
                            Namespace::Type,
                            &mut |_| {},
                        )
                        .ok()
                        .flatten()?;
                    let ModuleDef::Module(scope) = definition.into() else {
                        return None;
                    };
                    scope
                }
                None => current.module(db),
            };
            reads.record(
                Dependency::Name {
                    module: canonical_path(closure, ModuleDef::Module(scope)).ok()?,
                    namespace: Namespace::Value,
                    name: canonical_identifier(path.segment()?.name_ref()?.text()).into(),
                },
                Some(selected.as_bytes()),
            );
            let krate = ra_ap_base_db::Crate::from(found.module(db).krate(db));
            reads.record(
                Dependency::Selected(SelectedDeclaration {
                    id: selected.clone(),
                    owner: closure.keys[&krate].into(),
                    implementation_owner: None,
                }),
                Some(b"selected"),
            );
            Some(selected)
        }
        _ => return None,
    };
    Some(ClosedSyntax {
        body: syntax.body()?,
        expression,
        reads,
        target,
    })
}

pub(super) fn simple_signature(function: &ast::Fn) -> bool {
    function.generic_param_list().is_none()
        && function.where_clause().is_none()
        && function.abi().is_none()
        && function.const_token().is_none()
        && function
            .attrs()
            .all(|attr| attr.simple_name().is_some_and(|name| name == "cfg"))
}

pub(super) fn builtin_argument(name: &str) -> Option<BuiltinType> {
    match name {
        "i32" => Some(BuiltinType::i32()),
        "bool" => Some(BuiltinType::bool()),
        _ => None,
    }
}

pub(super) fn scalar_result(db: &database::Database, function: Function) -> Option<ValueType> {
    if !function.has_body(db)
        || function.is_async(db)
        || function.is_unsafe(db)
        || !function.params_without_self(db).is_empty()
    {
        return None;
    }
    scalar_type(&function.ret_type(db))
}

pub(super) fn scalar_type(ty: &Type<'_>) -> Option<ValueType> {
    if ty.is_unit() {
        return Some(ValueType::Unit);
    }
    let name = ty.as_builtin()?.name();
    match name.as_str() {
        "bool" => Some(ValueType::Bool),
        name => IntWidth::from_name(name).map(ValueType::from),
    }
}
