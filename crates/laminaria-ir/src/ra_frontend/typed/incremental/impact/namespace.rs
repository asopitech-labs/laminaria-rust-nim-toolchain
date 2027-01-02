//! Proposed namespace edges and the reuse of previously recorded call targets.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;

use ra_ap_hir::{HirFileId, ModPath, ModuleDef, Name, PathKind, Semantics};
use ra_ap_syntax::{
    ast::{self, HasArgList, HasGenericParams, HasName},
    AstNode, WalkEvent,
};

use super::super::{Cache, CachedItem};
use crate::ra_frontend::resolution::DemandLookup;
use crate::ra_frontend::typed::{
    artifacts::{self, ArtifactRoots, Root},
    database, invalid, reads, revalidate, Dependency, DependencySet, Snapshot, DATA_LAYOUT,
};
use crate::ra_frontend::Namespace;
use crate::types::{CollectionOp, Expr, IntWidth, LibraryOp, LocalId, Stmt, ValueType};

mod candidates;

#[derive(Default)]
pub(super) struct Projection {
    pub(super) roots: BTreeMap<String, ArtifactRoots>,
    pub(super) items: BTreeMap<String, Item>,
    pub(super) unresolved: BTreeSet<String>,
    pub(super) unresolved_names: BTreeMap<String, BTreeSet<String>>,
    pub(super) unresolved_artifacts: BTreeSet<String>,
    pub(super) candidate_items: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Default)]
pub(super) struct Item {
    pub(super) callees: BTreeSet<String>,
    pub(super) reads: DependencySet,
    pub(super) complete: bool,
    pub(super) tokens_changed: Option<bool>,
    pub(super) namespace_independent: bool,
    pub(super) terminal_argument_edit: bool,
    pub(super) stable_scalar_abi: bool,
    pub(super) stable_closed_body: bool,
    pub(super) unresolved_instances: BTreeSet<String>,
}

impl Projection {
    pub(super) fn for_snapshot(
        snapshot: &Snapshot,
        previous: &Cache,
        changed_scopes: &BTreeSet<String>,
    ) -> io::Result<Self> {
        let inputs = snapshot
            .0
            .crates
            .iter()
            .map(|source| source.input())
            .collect::<Vec<_>>();
        let configs = snapshot
            .0
            .crates
            .iter()
            .map(|source| Ok((source.key.as_str(), source.settings()?)))
            .collect::<io::Result<BTreeMap<_, _>>>()?;
        let closure =
            database::build_configured(&inputs, &BTreeMap::new(), &configs, Some(DATA_LAYOUT))
                .map_err(invalid)?;
        let db = &closure.db;
        let sem = Semantics::new(db);
        let lookups = DemandLookup::new(db);
        let source_names = candidates::SourceNames::new(&closure, &lookups);
        let mut instances = BTreeMap::<&str, BTreeSet<&str>>::new();
        for (symbol, item) in &previous.items {
            instances
                .entry(&item.evidence.origin.declaration.id)
                .or_default()
                .insert(symbol);
        }
        let mut projection = Self::default();
        let mut queue = VecDeque::new();
        let mut seen = BTreeSet::new();
        let mut substitutions = candidates::Substitutions::new();
        let mut literal_tail_readers = Vec::new();
        for (artifact, request) in &snapshot.0.artifacts {
            let requests = [(artifact.clone(), request.clone())].into();
            let Ok(demands) = artifacts::resolve(&closure, &requests, None) else {
                projection.unresolved_artifacts.insert(artifact.clone());
                continue;
            };
            for (name, (kind, bindings)) in demands {
                let mut exports = BTreeMap::new();
                for (export, root) in bindings {
                    let Root::Fresh(function) = root else {
                        return Err(invalid("proposed roots must come from source"));
                    };
                    let symbol =
                        artifacts::canonical_path(&closure, ModuleDef::Function(function))?;
                    queue.push_back((symbol.clone(), function));
                    exports.insert(export, symbol);
                }
                projection
                    .roots
                    .insert(name, ArtifactRoots { kind, exports });
            }
        }

        while let Some((symbol, function)) = queue.pop_front() {
            if !seen.insert(symbol.clone()) {
                continue;
            }
            let old = previous.items.get(&symbol);
            let mut item = Item {
                complete: true,
                ..Item::default()
            };
            let Some(source) = sem.source(function) else {
                projection.unresolved.insert(symbol.clone());
                item.complete = false;
                if let Some(old) = old {
                    item.callees.clone_from(&old.evidence.callees);
                }
                projection.items.insert(symbol, item);
                continue;
            };
            if let Some(old) = old.filter(|old| !old.evidence.origin.direct) {
                let key = Dependency::Tokens(old.evidence.origin.declaration.id.clone());
                if let Some(previous) = DependencySet::decode(&old.observations) {
                    let current = super::hash(reads::source_tokens(source.value.syntax())?);
                    item.tokens_changed = previous.rows().into_iter().find_map(|(read, value)| {
                        (read == &key).then(|| value.is_none_or(|value| value != current))
                    });
                }
            }
            let mut unknown = BTreeSet::new();
            if let Some(old) = old {
                item.stable_scalar_abi =
                    scalar_signature(old, &source, &lookups, db, function.module(db).into());
                item.stable_closed_body =
                    same_closed_body(&closure, &sem, &lookups, function, &source, old)
                        || (item.stable_scalar_abi
                            && old.body.params.is_empty()
                            && same_literal_block(
                                &lookups,
                                function.module(db).into(),
                                &source,
                                old,
                            )
                            .is_some());
            }
            if let Some(block) = source.value.body() {
                if previous
                    .object_partition
                    .native
                    .as_ref()
                    .is_some_and(|placement| placement.stable_terminals.contains(&symbol))
                {
                    item.terminal_argument_edit =
                        old.is_some_and(|old| terminal_argument_edit(old, &source.value, &block));
                }
                let local_names: BTreeSet<_> = source
                    .value
                    .syntax()
                    .descendants()
                    .filter_map(ast::IdentPat::cast)
                    .filter_map(|pat| pat.name().map(|name| name.text().to_string()))
                    .collect();
                if let Some(old) = old.filter(|old| {
                    old.evidence.origin.direct
                        && changed_scopes.contains(&old.evidence.origin.declaration.owner)
                        && unchanged_tokens(old, &source.value)
                }) {
                    item.namespace_independent = independent_body(
                        old,
                        &source,
                        &block,
                        &local_names,
                        &lookups,
                        db,
                        function.module(db).into(),
                    );
                }
                // Block-local imports can shadow a module binding. The
                // namespace proof here is deliberately limited to the
                // module/expansion namespace rather than expression scopes.
                let has_local_imports = block
                    .syntax()
                    .descendants()
                    .any(|node| ast::Use::can_cast(node.kind()));
                let mut walk = block.syntax().preorder();
                while let Some(event) = walk.next() {
                    let WalkEvent::Enter(node) = event else {
                        continue;
                    };
                    if ast::Item::can_cast(node.kind()) {
                        walk.skip_subtree();
                        continue;
                    }
                    // Only namespace paths can establish a fresh target.
                    // For type-dependent calls the old targets remain
                    // candidates unless declared input types establish the
                    // complete substitution at this use.
                    if let Some(call) = ast::CallExpr::cast(node.clone()) {
                        let syntax_path = call.expr().and_then(|expression| match expression {
                            ast::Expr::PathExpr(path) => path.path(),
                            _ => None,
                        });
                        let spelling = syntax_path
                            .as_ref()
                            .and_then(|path| path.segment()?.name_ref())
                            .map(|name| name.text().to_string());
                        let caller_module = function.module(db);
                        let path = syntax_path.filter(|path| {
                            !has_local_imports
                                && path
                                    .segments()
                                    .next()
                                    .and_then(|segment| segment.name_ref())
                                    .is_none_or(|name| !local_names.contains(name.text()))
                        });
                        let target = path.clone().and_then(|path| {
                            let spans = source.file_id.span_map(db);
                            let path = ModPath::from_src(db, path, &mut |range| {
                                spans.span_for_range(range).ctx
                            })?;
                            lookups
                                .observed_definition(
                                    caller_module.into(),
                                    &path,
                                    Namespace::Value,
                                    &mut |read| {
                                        if let Ok(module) = artifacts::canonical_path(
                                            &closure,
                                            ModuleDef::Module(read.module.into()),
                                        ) {
                                            let value = read.definition.and_then(|def| {
                                                artifacts::canonical_path(&closure, def.into()).ok()
                                            });
                                            item.reads.record(
                                                reads::lookup_key(module, &read),
                                                value.as_deref().map(str::as_bytes),
                                            );
                                        }
                                    },
                                )
                                .ok()
                                .flatten()
                        });
                        if let Some(ModuleDef::Function(target)) = target.map(ModuleDef::from) {
                            if let Some(declaration) = sem.source(target) {
                                if declaration
                                    .value
                                    .syntax()
                                    .ancestors()
                                    .any(|node| ast::ExternBlock::can_cast(node.kind()))
                                {
                                    continue;
                                }
                                if let Ok(name) =
                                    artifacts::canonical_path(&closure, ModuleDef::Function(target))
                                {
                                    if declaration.value.generic_param_list().is_some_and(
                                        |params| {
                                            params.generic_params().any(|param| {
                                                !matches!(
                                                    param,
                                                    ast::GenericParam::LifetimeParam(_)
                                                )
                                            })
                                        },
                                    ) {
                                        if let Some(instance) = source_names.call_instance(
                                            &name,
                                            &declaration,
                                            &source,
                                            function.module(db),
                                            &call,
                                            &local_names,
                                        ) {
                                            item.callees.insert(instance.clone());
                                            queue.push_back((instance, target));
                                            continue;
                                        }
                                        item.unresolved_instances.insert(name.clone());
                                        if let Some(recorded) = instances.get(name.as_str()) {
                                            for &instance in recorded {
                                                item.callees.insert(instance.to_owned());
                                                queue.push_back((instance.to_owned(), target));
                                            }
                                        }
                                        item.complete = false;
                                        unknown.extend(spelling);
                                    } else {
                                        item.callees.insert(name.clone());
                                        queue.push_back((name, target));
                                    }
                                    continue;
                                }
                            }
                        }
                        if let Some((target, name)) = path.as_ref().and_then(|path| {
                            source_names.inherent_call(caller_module, source.file_id, path)
                        }) {
                            item.callees.insert(name.clone());
                            queue.push_back((name, target));
                            continue;
                        }
                        item.complete = false;
                        unknown.extend(spelling);
                    } else if let Some(method) = ast::MethodCallExpr::cast(node.clone()) {
                        item.complete = false;
                        unknown.extend(method.name_ref().map(|name| name.text().to_string()));
                    } else if ast::MacroExpr::can_cast(node.kind()) {
                        item.complete = false;
                    }
                }
            } else {
                item.complete = false;
            }
            if !item.complete || !item.reads.reusable() {
                item.complete = false;
                projection.unresolved.insert(symbol.clone());
                if let Some(old) = old {
                    item.callees.extend(old.evidence.callees.iter().cloned());
                }
            }
            if item.complete && item.stable_scalar_abi && item.callees.len() == 1 {
                if let Some(callee) = old.and_then(|old| literal_tail_call(&source.value, old)) {
                    if item.callees.contains(callee) {
                        literal_tail_readers.push((symbol.clone(), callee.to_owned()));
                    }
                }
            }
            if !unknown.is_empty() {
                candidates::explicit_arguments(
                    &closure,
                    &lookups,
                    function.module(db),
                    &source,
                    &mut substitutions,
                );
                projection.unresolved_names.insert(symbol.clone(), unknown);
            }
            projection.items.insert(symbol, item);
        }
        for (reader, target) in literal_tail_readers {
            if projection
                .items
                .get(&target)
                .is_some_and(|item| item.stable_scalar_abi)
            {
                projection
                    .items
                    .get_mut(&reader)
                    .unwrap()
                    .stable_closed_body = true;
            }
        }
        let names = projection
            .unresolved_names
            .values()
            .flatten()
            .cloned()
            .collect();
        projection.candidate_items =
            candidates::dependencies(&closure, &sem, &lookups, previous, names, substitutions);
        Ok(projection)
    }
}

fn terminal_argument_edit(old: &CachedItem, function: &ast::Fn, block: &ast::BlockExpr) -> bool {
    if !old.evidence.origin.direct || old.instance.is_some() {
        return false;
    }
    let Stmt::Return(
        Expr::Collection(CollectionOp::Library(LibraryOp::ForeignCall(_)), values, _),
        _,
    ) = &old.body.body
    else {
        return false;
    };
    let Some(list) = block.stmt_list() else {
        return false;
    };
    let Some(ast::Expr::CallExpr(call)) = list.tail_expr() else {
        return false;
    };
    let Some(args) = call.arg_list() else {
        return false;
    };
    if list.statements().next().is_some() || args.args().count() != values.len() {
        return false;
    }
    let mut replaced = BTreeMap::new();
    let mut changed = false;
    for (value, argument) in values.iter().zip(args.args()) {
        let Expr::IntLit(old, IntWidth::I32, _) = value else {
            return false;
        };
        let ast::Expr::Literal(literal) = argument else {
            return false;
        };
        let token = literal.token();
        let Ok(new) = token.text().parse::<i32>() else {
            return false;
        };
        changed |= i64::from(new) != *old;
        replaced.insert(token.text_range().start(), old.to_string());
    }
    if !changed {
        return false;
    }
    let tokens = function
        .syntax()
        .descendants_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| !token.kind().is_trivia())
        .map(|token| {
            replaced
                .remove(&token.text_range().start())
                .unwrap_or_else(|| token.text().to_owned())
        })
        .collect::<Vec<_>>();
    let digest = super::hash(serde_json::to_vec(&tokens).expect("source tokens are serializable"));
    DependencySet::decode(&old.observations).is_some_and(|reads| {
        reads.rows().into_iter().any(|(key, value)| {
            matches!(key, Dependency::Tokens(id) if id == &old.evidence.origin.declaration.id)
                && *value == Some(digest)
        })
    })
}

fn unchanged_tokens(old: &CachedItem, syntax: &ast::Fn) -> bool {
    let Ok(tokens) = reads::source_tokens(syntax.syntax()) else {
        return false;
    };
    let digest = super::hash(tokens);
    DependencySet::decode(&old.observations).is_some_and(|reads| {
        reads.rows().into_iter().any(|(key, value)| {
            matches!(key, Dependency::Tokens(id) if id == &old.evidence.origin.declaration.id)
                && *value == Some(digest)
        })
    })
}

fn same_closed_body(
    closure: &database::Closure<'_>,
    sem: &Semantics<'_, database::Database>,
    lookups: &DemandLookup<'_>,
    function: ra_ap_hir::Function,
    source: &ra_ap_hir::InFile<ast::Fn>,
    old: &CachedItem,
) -> bool {
    if old.instance.is_some()
        || !old.body.params.is_empty()
        || !revalidate::simple_signature(&source.value)
        || revalidate::scalar_result(&closure.db, function).as_ref() != Some(&old.body.return_type)
    {
        return false;
    }
    let Some(block) = source.value.body().and_then(|body| body.stmt_list()) else {
        return false;
    };
    let same_expression = |value: &Expr, expression| {
        revalidate::closed_expression(
            closure,
            sem,
            lookups,
            function,
            source.file_id,
            &source.value,
            expression,
        )
        .is_some_and(|closed| same_closed_expression(value, closed))
    };
    let mut old = &old.body.body;
    for declaration in block.statements() {
        let (ast::Stmt::LetStmt(binding), Stmt::Let { value, body, .. }) = (declaration, old)
        else {
            return false;
        };
        let Some(ast::Pat::IdentPat(pat)) = binding.pat() else {
            return false;
        };
        let Some(name) = pat.name() else { return false };
        if binding.ty().is_some()
            || pat.ref_token().is_some()
            || pat.mut_token().is_some()
            || pat.pat().is_some()
            || block
                .syntax()
                .descendants()
                .filter_map(ast::NameRef::cast)
                .any(|read| read.text() == name.text())
            || !binding
                .initializer()
                .is_some_and(|init| same_expression(value, init))
        {
            return false;
        }
        old = body;
    }
    let Stmt::Return(value, _) = old else {
        return false;
    };
    block
        .tail_expr()
        .is_some_and(|tail| same_expression(value, tail))
}

fn same_closed_expression(value: &Expr, closed: revalidate::ClosedSyntax) -> bool {
    match (value, closed.expression) {
        (Expr::Call(target, args, _), _) => {
            args.is_empty() && closed.target.as_ref() == Some(&target.0)
        }
        (value, ast::Expr::Literal(literal)) => same_literal(value, &literal),
        _ => false,
    }
}

fn same_literal(value: &Expr, literal: &ast::Literal) -> bool {
    match value {
        Expr::IntLit(old, ty, _) => {
            let ast::LiteralKind::IntNumber(number) = literal.kind() else {
                return false;
            };
            number
                .suffix()
                .is_none_or(|suffix| IntWidth::from_name(suffix) == Some(*ty))
                && number
                    .value()
                    .ok()
                    .and_then(|value| i64::try_from(value).ok())
                    == Some(*old)
        }
        Expr::BoolLit(old, _) => {
            matches!(literal.kind(), ast::LiteralKind::Bool(value) if value == *old)
        }
        _ => false,
    }
}

fn literal_tail_call<'a>(source: &ast::Fn, old: &'a CachedItem) -> Option<&'a str> {
    if !old.body.params.is_empty() {
        return None;
    }
    let Stmt::Return(Expr::Call(callee, args, _), _) = &old.body.body else {
        return None;
    };
    let body = source.body()?.stmt_list()?;
    if body.statements().next().is_some() {
        return None;
    }
    let ast::Expr::CallExpr(call) = body.tail_expr()? else {
        return None;
    };
    let proposed = call.arg_list()?;
    (proposed.args().count() == args.len() && proposed.args().zip(args).all(|(syntax, old)| {
        matches!(syntax, ast::Expr::Literal(literal) if same_literal(old, &literal))
    }))
    .then_some(callee.0.as_str())
}

/// Compare the A9 input of a closed block of scalar bindings and its result.
/// The prior A6 slots and the proposed lexical slots use the same declaration
/// order. A9 drops unused literal initializers before exporting the body.
fn same_literal_block(
    lookups: &DemandLookup<'_>,
    module: ra_ap_hir_def::ModuleId,
    source: &ra_ap_hir::InFile<ast::Fn>,
    old: &CachedItem,
) -> Option<()> {
    // This lexical check uses the root context for binding names. Macro
    // bindings can carry distinct syntax contexts at the same spelling.
    if !matches!(source.file_id, HirFileId::FileId(_)) {
        return None;
    }
    let block = source.value.body()?.stmt_list()?;
    let mut old_bindings = BTreeMap::new();
    let mut body = &old.body.body;
    while let Stmt::Let {
        local,
        value,
        body: next,
        ..
    } = body
    {
        if !matches!(value, Expr::IntLit(..) | Expr::BoolLit(..)) {
            return None;
        }
        old_bindings.insert(*local, value);
        body = next;
    }
    let Stmt::Return(old_tail, _) = body else {
        return None;
    };
    if block
        .syntax()
        .descendants()
        .any(|node| ast::Attr::can_cast(node.kind()))
    {
        return None;
    }
    let mut new_bindings = BTreeMap::new();
    for (slot, stmt) in block.statements().enumerate() {
        let ast::Stmt::LetStmt(binding) = stmt else {
            return None;
        };
        let ast::Pat::IdentPat(pattern) = binding.pat()? else {
            return None;
        };
        let name = pattern.name()?.text().to_string();
        if pattern.ref_token().is_some() || pattern.mut_token().is_some() || pattern.pat().is_some()
        {
            return None;
        }
        let path = ModPath::from_segments(
            PathKind::Plain,
            [Name::new_root(crate::ra_frontend::canonical_identifier(
                &name,
            ))],
        );
        // A name that resolves in the value namespace may be a constant
        // pattern. Only proven local binders receive a lexical slot.
        if lookups
            .observed_definition(module, &path, Namespace::Value, &mut |_| {})
            .ok()?
            .is_some()
        {
            return None;
        }
        let ast::Expr::Literal(value) = binding.initializer()? else {
            return None;
        };
        let annotated = if let Some(ty) = binding.ty() {
            Some(primitive_type(lookups, module, ty)?)
        } else {
            None
        };
        let literal_type = match value.kind() {
            ast::LiteralKind::Bool(_) => Some(ValueType::Bool),
            ast::LiteralKind::IntNumber(number) => {
                let suffix = if let Some(suffix) = number.suffix() {
                    Some(ValueType::primitive(suffix)?)
                } else {
                    None
                };
                if let Some(ty) = suffix.as_ref().or(annotated.as_ref()) {
                    if number.value().ok()? > ty.integer()?.max() {
                        return None;
                    }
                }
                suffix
            }
            _ => return None,
        };
        if annotated
            .as_ref()
            .zip(literal_type.as_ref())
            .is_some_and(|(a, b)| a != b)
        {
            return None;
        }
        new_bindings.insert(
            crate::ra_frontend::canonical_identifier(&name).to_owned(),
            (
                LocalId(u32::try_from(slot).ok()?),
                value,
                annotated.or(literal_type),
            ),
        );
    }
    let same = match (old_tail, block.tail_expr()?) {
        (Expr::Local(old_slot, _), ast::Expr::PathExpr(path)) => {
            let path = path.path()?;
            if path.qualifier().is_some() {
                return None;
            }
            let name = path.segment()?.name_ref()?;
            let (slot, value, ty) =
                new_bindings.get(crate::ra_frontend::canonical_identifier(name.text()))?;
            *old_slot == *slot
                && ty.as_ref().is_none_or(|ty| ty == &old.body.return_type)
                && same_literal(old_bindings.get(old_slot)?, value)
        }
        (value, ast::Expr::Literal(literal)) => same_literal(value, &literal),
        _ => false,
    };
    same.then_some(())
}

fn primitive_type(
    lookups: &DemandLookup<'_>,
    module: ra_ap_hir_def::ModuleId,
    syntax: ast::Type,
) -> Option<ValueType> {
    let ast::Type::PathType(ty) = syntax else {
        return None;
    };
    let path = ty.path()?;
    let spelling = path.segment()?.name_ref()?.text().to_string();
    if path.qualifier().is_some() {
        return None;
    }
    let ty = ValueType::primitive(&spelling)?;
    let path = ModPath::from_segments(PathKind::Plain, [Name::new_root(&spelling)]);
    match lookups
        .observed_definition(module, &path, Namespace::Type, &mut |_| {})
        .ok()?
    {
        None => Some(ty),
        Some(def) if matches!(ModuleDef::from(def), ModuleDef::BuiltinType(builtin) if builtin.name().as_str() == spelling) => {
            Some(ty)
        }
        _ => None,
    }
}

fn independent_body(
    old: &CachedItem,
    source: &ra_ap_hir::InFile<ast::Fn>,
    body: &ast::BlockExpr,
    locals: &BTreeSet<String>,
    lookups: &DemandLookup<'_>,
    db: &database::Database,
    module: ra_ap_hir_def::ModuleId,
) -> bool {
    if !matches!(source.file_id, HirFileId::FileId(_))
        || !old.evidence.callees.is_empty()
        || !old.evidence.layouts.is_empty()
        || old.instance.is_some()
        || !DependencySet::decode(&old.observations).is_some_and(|reads| {
            reads
                .rows()
                .iter()
                .all(|(key, _)| matches!(key, Dependency::Tokens(_)))
        })
        || !scalar_signature(old, source, lookups, db, module)
    {
        return false;
    }
    if locals.iter().any(|name| {
        let path = ModPath::from_segments(
            PathKind::Plain,
            [Name::new_root(crate::ra_frontend::canonical_identifier(
                name,
            ))],
        );
        // An unqualified identifier pattern can start denoting a constant
        // when a binding appears in the value namespace.
        !matches!(
            lookups.observed_definition(module, &path, Namespace::Value, &mut |_| {}),
            Ok(None)
        )
    }) {
        return false;
    }
    // Every name read in the body must be a lexical binding. Types in
    // the body and implicit method lookup can introduce additional reads.
    body.syntax().descendants().skip(1).all(|node| {
        if let Some(path) = ast::PathExpr::cast(node.clone()) {
            return path.path().is_some_and(|path| {
                path.qualifier().is_none()
                    && path
                        .segment()
                        .and_then(|segment| segment.name_ref())
                        .is_some_and(|name| locals.contains(name.text()))
            });
        }
        !ast::Item::can_cast(node.kind())
            && !ast::MacroExpr::can_cast(node.kind())
            && !ast::Type::can_cast(node.kind())
            && !ast::Attr::can_cast(node.kind())
            && !ast::MethodCallExpr::can_cast(node.kind())
            && (!ast::Path::can_cast(node.kind())
                || node
                    .parent()
                    .is_some_and(|parent| ast::PathExpr::can_cast(parent.kind())))
    })
}

// Name resolution certifies a concrete ABI without asking for inferred types.
fn scalar_signature(
    old: &CachedItem,
    source: &ra_ap_hir::InFile<ast::Fn>,
    lookups: &DemandLookup<'_>,
    db: &database::Database,
    module: ra_ap_hir_def::ModuleId,
) -> bool {
    if old.instance.is_some() || !super::super::super::declarations::plain_func(&source.value) {
        return false;
    }
    let spans = source.file_id.span_map(db);
    let matches_builtin = |syntax: ast::Type, expected: &ValueType| {
        if let ast::Type::TupleType(tuple) = &syntax {
            return tuple.fields().next().is_none() && *expected == ValueType::Unit;
        }
        let ast::Type::PathType(ty) = syntax else {
            return false;
        };
        let Some(path) = ty.path() else { return false };
        let name = path.syntax().text().to_string();
        if ValueType::primitive(&name).as_ref() != Some(expected) {
            return false;
        }
        let Some(path) = ModPath::from_src(db, path, &mut |range| spans.span_for_range(range).ctx)
        else {
            return false;
        };
        match lookups.observed_definition(module, &path, Namespace::Type, &mut |_| {}) {
            Ok(None) => true,
            Ok(Some(def)) => {
                matches!(ModuleDef::from(def), ModuleDef::BuiltinType(builtin) if builtin.name().as_str() == name)
            }
            Err(_) => false,
        }
    };
    let Some(params) = source.value.param_list() else {
        return false;
    };
    params.self_param().is_none()
        && params.params().count() == old.body.params.len()
        && params
            .params()
            .zip(&old.body.params)
            .all(|(param, (_, ty))| param.ty().is_some_and(|syntax| matches_builtin(syntax, ty)))
        && source
            .value
            .ret_type()
            .map_or(old.body.return_type == ValueType::Unit, |ret| {
                ret.ty()
                    .is_some_and(|syntax| matches_builtin(syntax, &old.body.return_type))
            })
}
