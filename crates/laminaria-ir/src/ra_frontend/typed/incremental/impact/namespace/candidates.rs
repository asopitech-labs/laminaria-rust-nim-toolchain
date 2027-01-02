use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, HashSet},
};

use ra_ap_hir::{AssocItem, Function, HirFileId, Impl, ModPath, Module, ModuleDef, Semantics};
use ra_ap_syntax::{
    ast::{self, HasArgList, HasGenericArgs, HasGenericParams, HasName, HasTypeBounds},
    AstNode,
};

use crate::monomorphization::InstantiationKey;
use crate::ra_frontend::typed::{identity::Identity, Cache, TARGET};
use crate::ra_frontend::{canonical_identifier, database, resolution::DemandLookup, Namespace};
use crate::rust_frontend::generics::instance_symbol;

mod declared;

pub(super) type Substitutions = BTreeMap<usize, BTreeSet<Vec<String>>>;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Candidate {
    function: Function,
    implementation: Option<Impl>,
}

impl Candidate {
    fn free(function: Function) -> Self {
        Self {
            function,
            implementation: None,
        }
    }
}

enum Demand {
    Name(String),
    Bound(Candidate),
}

pub(super) struct SourceNames<'a, 'db> {
    identity: Identity<'a, 'db>,
    lookup: &'a DemandLookup<'db>,
    earlier_trait_receivers: OnceCell<BTreeSet<String>>,
}

impl SourceNames<'_, '_> {
    pub(super) fn new<'a>(
        closure: &'a database::Closure<'a>,
        lookup: &'a DemandLookup<'a>,
    ) -> SourceNames<'a, 'a> {
        SourceNames {
            identity: Identity {
                closure,
                db: &closure.db,
            },
            lookup,
            earlier_trait_receivers: OnceCell::new(),
        }
    }

    /// Resolve an explicitly named inherent receiver by matching only its
    /// declared impl header. Bounded impls and trait lookup stay candidates.
    pub(super) fn inherent_call(
        &self,
        module: Module,
        file: HirFileId,
        path: &ast::Path,
    ) -> Option<(Function, String)> {
        use ra_ap_hir::{HasSource, HasVisibility};

        let db = self.identity.db;
        let method = path.segment()?;
        if method.generic_arg_list().is_some() {
            return None;
        }
        let name = method.name_ref()?;
        let qualifier = path.qualifier()?;
        let arguments = qualifier.segment()?.generic_arg_list();
        let (adt, concrete) = match self.resolve(module, file, qualifier, Namespace::Type)? {
            ModuleDef::Adt(adt) => {
                let concrete = match arguments {
                    Some(args) => self.arguments(module, file, args)?,
                    None => Vec::new(),
                };
                (adt, concrete)
            }
            ModuleDef::TypeAlias(alias) if arguments.is_none() => {
                let (adt, args) = alias.ty(db).as_adt_with_args()?;
                let concrete = args
                    .into_iter()
                    .map(|ty| self.identity.identity(&ty?).ok())
                    .collect::<Option<Vec<_>>>()?;
                (adt, concrete)
            }
            _ => return None,
        };
        let mut matches = adt.module(db).impl_defs(db).into_iter().filter_map(|implementation| {
            if implementation.trait_(db).is_some() {
                return None;
            }
            let header = implementation.source(db)?.value;
            if header.where_clause().is_some()
                || header.generic_param_list().is_some_and(|list| {
                    list.generic_params().any(|param| {
                        !matches!(param, ast::GenericParam::TypeParam(ty) if ty.type_bound_list().is_none())
                    })
                })
            {
                return None;
            }
            let (declared_adt, pattern) = implementation.self_ty(db).as_adt_with_args()?;
            if adt != declared_adt || pattern.len() != concrete.len() {
                return None;
            }
            let mut selected = BTreeMap::new();
            for (pattern, argument) in pattern.into_iter().zip(&concrete) {
                let ty = pattern?;
                if let Some(param) = ty.as_type_param(db) {
                    if selected.insert(param.name(db).as_str().to_owned(), argument.clone()).is_some_and(|old| old != *argument) {
                        return None;
                    }
                } else if self.identity.identity(&ty).ok().as_ref() != Some(argument) {
                    return None;
                }
            }
            let args = ra_ap_hir::GenericDef::Impl(implementation).params(db).into_iter()
                .map(|param| match param {
                    ra_ap_hir::GenericParam::TypeParam(param) => selected.remove(param.name(db).as_str()),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            let function = implementation.items(db).into_iter().find_map(|item| match item {
                AssocItem::Function(function)
                    if function.name(db).as_str() == canonical_identifier(name.text())
                        && function.is_visible_from(db, module) => Some(function),
                _ => None,
            })?;
            let method = function.source(db)?.value;
            if method.where_clause().is_some()
                || method.generic_param_list().is_some()
                || method.param_list()?.self_param().is_some()
            {
                return None;
            }
            let declaration = self.identity.declaration(function, Some(implementation)).ok()?.id;
            let symbol = if args.is_empty() {
                declaration
            } else {
                instance(&declaration, args)
            };
            Some((function, symbol))
        });
        matches.next().filter(|_| matches.next().is_none())
    }

    pub(super) fn call_instance(
        &self,
        declaration: &str,
        target: &ra_ap_hir::InFile<ast::Fn>,
        caller: &ra_ap_hir::InFile<ast::Fn>,
        caller_module: Module,
        call: &ast::CallExpr,
        locals: &BTreeSet<String>,
    ) -> Option<String> {
        let slots = target
            .value
            .generic_param_list()?
            .generic_params()
            .filter_map(|param| match param {
                ast::GenericParam::TypeParam(param) => {
                    Some(param.name().map(|name| name.text().to_string()))
                }
                ast::GenericParam::ConstParam(_) => Some(None),
                ast::GenericParam::LifetimeParam(_) => None,
            })
            .collect::<Option<Vec<_>>>()?;
        let ast::Expr::PathExpr(path) = call.expr()? else {
            return None;
        };
        let segment = path.path()?.segment()?;
        if let Some(explicit) = segment.generic_arg_list() {
            let arguments = self.arguments(caller_module, caller.file_id, explicit)?;
            return (arguments.len() == slots.len()).then(|| instance(declaration, arguments));
        }
        let params = target.value.param_list()?;
        if params.self_param().is_some() {
            return None;
        }
        let mut selected = BTreeMap::new();
        let binding_slot = |ty: ast::Type| {
            let ast::Type::PathType(ty) = ty else {
                return None;
            };
            let path = ty.path()?;
            if path.qualifier().is_some() {
                return None;
            }
            let name = path.segment()?.name_ref()?.text().to_string();
            slots.iter().position(|slot| slot == &name)
        };
        let args = call.arg_list()?;
        for (param, arg) in params.params().zip(args.args()) {
            if let Some(slot) = binding_slot(param.ty()?) {
                let projection = self.expression_type(caller, caller_module, &arg, locals);
                if let Some(projection) = projection {
                    if selected
                        .insert(slot, projection.clone())
                        .is_some_and(|previous| previous != projection)
                    {
                        return None;
                    }
                }
            }
        }
        if let Some(slot) = target
            .value
            .ret_type()
            .and_then(|ret| binding_slot(ret.ty()?))
        {
            let expected = call
                .syntax()
                .parent()
                .and_then(ast::LetStmt::cast)
                .and_then(|binding| binding.ty())
                .or_else(|| {
                    let body = caller.value.body()?.stmt_list()?;
                    let returns = body
                        .tail_expr()
                        .is_some_and(|tail| tail.syntax() == call.syntax())
                        || call.syntax().parent().is_some_and(|parent| {
                            ast::ReturnExpr::can_cast(parent.kind())
                                && call.syntax().ancestors().find_map(ast::StmtList::cast)
                                    == Some(body)
                        });
                    returns.then(|| caller.value.ret_type()?.ty()).flatten()
                });
            if let Some(projection) =
                expected.and_then(|ty| self.type_id(caller_module, caller.file_id, ty))
            {
                if selected
                    .insert(slot, projection.clone())
                    .is_some_and(|previous| previous != projection)
                {
                    return None;
                }
            }
        }
        // A type name outside a bare generic slot does not constrain that slot.
        // In particular, never borrow a same-named module type for a parameter.
        let args = (0..slots.len())
            .map(|slot| selected.remove(&slot))
            .collect::<Option<Vec<_>>>()?;
        Some(instance(declaration, args))
    }

    fn expression_type(
        &self,
        caller: &ra_ap_hir::InFile<ast::Fn>,
        module: Module,
        expr: &ast::Expr,
        locals: &BTreeSet<String>,
    ) -> Option<String> {
        match expr {
            ast::Expr::Literal(literal) => match literal.kind() {
                ast::LiteralKind::Bool(_) => Some("bool".into()),
                ast::LiteralKind::IntNumber(number) => number.suffix().map(str::to_owned),
                _ => None,
            },
            ast::Expr::CastExpr(cast) => self.type_id(module, caller.file_id, cast.ty()?),
            ast::Expr::ParenExpr(inner) => {
                self.expression_type(caller, module, &inner.expr()?, locals)
            }
            ast::Expr::CallExpr(call) => {
                let ast::Expr::PathExpr(path) = call.expr()? else {
                    return None;
                };
                let path = path.path()?;
                if path
                    .segments()
                    .next()?
                    .name_ref()
                    .is_some_and(|name| locals.contains(name.text()))
                {
                    return None;
                }
                let db = self.identity.db;
                let ModuleDef::Function(target) =
                    self.resolve(module, caller.file_id, path, Namespace::Value)?
                else {
                    return None;
                };
                use ra_ap_hir::HasSource;
                let declaration = target.source(db)?;
                if declaration.value.generic_param_list().is_some() {
                    return None;
                }
                self.type_id(
                    target.module(db),
                    declaration.file_id,
                    declaration.value.ret_type()?.ty()?,
                )
            }
            ast::Expr::PathExpr(path) => {
                let path = path.path()?;
                if path.qualifier().is_some() {
                    return None;
                }
                let name = path.segment()?.name_ref()?;
                if caller
                    .value
                    .syntax()
                    .descendants()
                    .filter_map(ast::IdentPat::cast)
                    .filter_map(|pat| pat.name())
                    .filter(|binding| binding.text() == name.text())
                    .take(2)
                    .count()
                    != 1
                {
                    return None;
                }
                let statements = caller.value.body()?.stmt_list()?;
                let scope = expr.syntax().ancestors().find_map(ast::StmtList::cast)?;
                if scope != statements {
                    return None;
                }
                let binding = statements
                    .statements()
                    .filter_map(|stmt| match stmt {
                        ast::Stmt::LetStmt(binding)
                            if binding.syntax().text_range().end()
                                <= expr.syntax().text_range().start() =>
                        {
                            Some(binding)
                        }
                        _ => None,
                    })
                    .filter_map(|binding| {
                        let ast::Pat::IdentPat(pat) = binding.pat()? else {
                            return None;
                        };
                        (pat.name()?.text() == name.text()).then_some((binding, pat))
                    })
                    .last()?;
                let (binding, pat) = binding;
                if pat.mut_token().is_some() || pat.ref_token().is_some() || pat.pat().is_some() {
                    return None;
                }
                if let Some(ty) = binding.ty() {
                    self.type_id(module, caller.file_id, ty)
                } else {
                    self.expression_type(caller, module, &binding.initializer()?, locals)
                }
            }
            _ => None,
        }
    }

    fn resolve(
        &self,
        module: Module,
        file: HirFileId,
        path: ast::Path,
        namespace: Namespace,
    ) -> Option<ModuleDef> {
        let db = self.identity.db;
        let spans = file.span_map(db);
        let path = ModPath::from_src(db, path, &mut |range| spans.span_for_range(range).ctx)?;
        self.lookup
            .observed_definition(module.into(), &path, namespace, &mut |_| {})
            .ok()?
            .map(ModuleDef::from)
    }

    fn type_id(&self, module: Module, file: HirFileId, ty: ast::Type) -> Option<String> {
        match ty {
            ast::Type::PathType(ty) => {
                let path = ty.path()?;
                let segment = path.segment()?;
                let spelling = segment.name_ref()?.text().to_string();
                match self.resolve(module, file, path.clone(), Namespace::Type) {
                    Some(ModuleDef::BuiltinType(builtin)) => Some(builtin.name().as_str().into()),
                    Some(ModuleDef::TypeAlias(alias)) => {
                        self.identity.identity(&alias.ty(self.identity.db)).ok()
                    }
                    Some(def @ ModuleDef::Adt(_)) => {
                        let head = self.identity.path(def).ok()?;
                        match segment.generic_arg_list() {
                            Some(args) => {
                                let values = self.arguments(module, file, args)?;
                                Some(format!("{head}<{}>", values.join(",")))
                            }
                            None => Some(head),
                        }
                    }
                    None if path.qualifier().is_none()
                        && crate::types::ValueType::primitive(&spelling).is_some() =>
                    {
                        Some(spelling)
                    }
                    _ => None,
                }
            }
            ast::Type::RefType(ty) => Some(format!(
                "&{}{}",
                if ty.mut_token().is_some() { "mut " } else { "" },
                self.type_id(module, file, ty.ty()?)?
            )),
            _ => None,
        }
    }

    fn arguments(
        &self,
        module: Module,
        file: HirFileId,
        args: ast::GenericArgList,
    ) -> Option<Vec<String>> {
        args.generic_args()
            .filter(|arg| !matches!(arg, ast::GenericArg::LifetimeArg(_)))
            .map(|arg| match arg {
                ast::GenericArg::TypeArg(arg) => self.type_id(module, file, arg.ty()?),
                _ => None,
            })
            .collect()
    }

    fn symbols(
        &self,
        candidate: Candidate,
        syntax: &ast::Fn,
        substitutions: &Substitutions,
    ) -> BTreeSet<String> {
        let db = self.identity.db;
        let Ok(declaration) = self
            .identity
            .declaration(candidate.function, candidate.implementation)
        else {
            return BTreeSet::new();
        };
        let arity = |params: Option<ast::GenericParamList>| {
            params
                .into_iter()
                .flat_map(|params| params.generic_params())
                .filter(|param| matches!(param, ast::GenericParam::TypeParam(_)))
                .count()
        };
        let impl_arity = candidate.implementation.map_or(0, |implementation| {
            ra_ap_hir::GenericDef::Impl(implementation)
                .params(db)
                .iter()
                .filter(|param| matches!(param, ra_ap_hir::GenericParam::TypeParam(_)))
                .count()
        });
        let arity = arity(syntax.generic_param_list()) + impl_arity;
        let format = |args: Vec<String>| instance(&declaration.id, args);
        if let Some(implementation) = candidate
            .implementation
            .filter(|implementation| implementation.trait_(db).is_some())
        {
            return self
                .identity
                .identity(&implementation.self_ty(db))
                .ok()
                .map(|receiver| format(vec![receiver]))
                .into_iter()
                .collect();
        }
        if arity == 0 {
            [declaration.id].into()
        } else {
            substitutions
                .get(&arity)
                .into_iter()
                .flatten()
                .cloned()
                .map(format)
                .collect()
        }
    }
}

fn instance(declaration: &str, args: Vec<String>) -> String {
    instance_symbol(&InstantiationKey {
        declaration_id: declaration.to_owned(),
        type_arguments: args,
        const_generic_values: Vec::new(),
        abi_target: TARGET.into(),
        enabled_features: Vec::new(),
    })
}

/// Enumerate owned identities from declaration signatures and explicit or
/// previously recorded substitutions without typing proposed bodies.
pub(super) fn dependencies(
    closure: &database::Closure<'_>,
    sem: &Semantics<'_, database::Database>,
    lookup: &DemandLookup<'_>,
    previous: &Cache,
    names: BTreeSet<String>,
    mut substitutions: Substitutions,
) -> BTreeMap<String, BTreeSet<String>> {
    if names.is_empty() {
        return BTreeMap::new();
    }
    let db = &closure.db;
    let source = SourceNames::new(closure, lookup);
    for item in previous.items.values() {
        if let Some(instance) = &item.instance {
            remember_arguments(&mut substitutions, instance.type_arguments.clone());
        }
    }
    let mut modules: Vec<_> = closure
        .keys
        .keys()
        .map(|&krate| ra_ap_hir::Crate::from(krate).root_module(db))
        .collect();
    let mut by_name = BTreeMap::<String, Vec<Candidate>>::new();
    let mut index = |candidate: Candidate| {
        let name = candidate.function.name(db);
        by_name
            .entry(canonical_identifier(name.as_str()).to_owned())
            .or_default()
            .push(candidate);
    };
    while let Some(module) = modules.pop() {
        for definition in module.declarations(db) {
            match definition {
                ModuleDef::Module(child) => modules.push(child),
                ModuleDef::Function(function) => index(Candidate::free(function)),
                _ => {}
            }
        }
        for implementation in module.impl_defs(db) {
            let mut provided = BTreeSet::new();
            for item in implementation.items(db) {
                if let AssocItem::Function(function) = item {
                    provided.insert(function.name(db));
                    index(Candidate {
                        function,
                        implementation: Some(implementation),
                    });
                }
            }
            if let Some(trait_) = implementation.trait_(db) {
                for item in trait_.items(db) {
                    if let AssocItem::Function(function) = item {
                        if !provided.contains(&function.name(db)) {
                            index(Candidate {
                                function,
                                implementation: Some(implementation),
                            });
                        }
                    }
                }
            }
        }
    }
    names
        .into_iter()
        .map(|name| {
            let mut visited = HashSet::new();
            let mut pending = vec![Demand::Name(canonical_identifier(&name).to_owned())];
            let mut ids = BTreeSet::new();
            while let Some(demand) = pending.pop() {
                let candidates = match demand {
                    Demand::Name(name) => by_name.get(&name).cloned().unwrap_or_default(),
                    Demand::Bound(candidate) => vec![candidate],
                };
                for candidate in candidates
                    .into_iter()
                    .filter(|candidate| visited.insert(*candidate))
                {
                    let Some(function) = sem.source(candidate.function) else {
                        continue;
                    };
                    let Some(body) = function.value.body() else {
                        continue;
                    };
                    ids.extend(source.symbols(candidate, &function.value, &substitutions));
                    let module = candidate.function.module(db);
                    pending.extend(body.syntax().descendants().filter_map(|node| {
                        if let Some(call) = ast::MethodCallExpr::cast(node.clone()) {
                            return Some(Demand::Name(
                                canonical_identifier(call.name_ref()?.text()).to_owned(),
                            ));
                        }
                        let ast::Expr::PathExpr(path) = ast::CallExpr::cast(node)?.expr()? else {
                            return None;
                        };
                        let path = path.path()?;
                        if let Some(ModuleDef::Function(target)) =
                            source.resolve(module, function.file_id, path.clone(), Namespace::Value)
                        {
                            return Some(Demand::Bound(Candidate::free(target)));
                        }
                        path.qualifier()?;
                        Some(Demand::Name(
                            canonical_identifier(path.segment()?.name_ref()?.text()).to_owned(),
                        ))
                    }));
                }
            }
            (name, ids)
        })
        .collect()
}

pub(super) fn explicit_arguments(
    closure: &database::Closure<'_>,
    lookup: &DemandLookup<'_>,
    module: Module,
    source: &ra_ap_hir::InFile<ast::Fn>,
    substitutions: &mut Substitutions,
) {
    let source_names = SourceNames::new(closure, lookup);
    for ty in source
        .value
        .syntax()
        .descendants()
        .filter_map(ast::Type::cast)
    {
        if let Some(name) = source_names.type_id(module, source.file_id, ty) {
            remember_arguments(substitutions, vec![name]);
        }
    }
    for args in source
        .value
        .syntax()
        .descendants()
        .filter_map(ast::GenericArgList::cast)
    {
        if let Some(values) = source_names.arguments(module, source.file_id, args) {
            remember_arguments(substitutions, values);
        }
    }
    for call in source
        .value
        .syntax()
        .descendants()
        .filter_map(ast::CallExpr::cast)
    {
        if let Some(arguments) = call.arg_list() {
            let hints: Option<Vec<_>> = arguments
                .args()
                .map(|argument| match argument {
                    ast::Expr::Literal(literal) => match literal.kind() {
                        ast::LiteralKind::Bool(_) => Some("bool".into()),
                        ast::LiteralKind::IntNumber(number) => number.suffix().map(str::to_owned),
                        _ => None,
                    },
                    ast::Expr::CastExpr(cast) => {
                        source_names.type_id(module, source.file_id, cast.ty()?)
                    }
                    _ => None,
                })
                .collect();
            if let Some(hints) = hints {
                remember_arguments(substitutions, hints);
            }
        }
        let Some(ast::Expr::PathExpr(target)) = call.expr() else {
            continue;
        };
        let Some(qualifier) = target.path().and_then(|path| path.qualifier()) else {
            continue;
        };
        if let Some(ModuleDef::TypeAlias(alias)) =
            source_names.resolve(module, source.file_id, qualifier, Namespace::Type)
        {
            if let Some((_, args)) = alias.ty(&closure.db).as_adt_with_args() {
                let args = args
                    .into_iter()
                    .map(|arg| source_names.identity.identity(&arg?).ok())
                    .collect::<Option<Vec<_>>>();
                if let Some(args) = args {
                    remember_arguments(substitutions, args);
                }
            }
        }
    }
}

fn remember_arguments(substitutions: &mut Substitutions, args: Vec<String>) {
    // A partially specialized receiver can bind one of its explicit arguments.
    if args.len() > 1 {
        substitutions
            .entry(1)
            .or_default()
            .extend(args.iter().cloned().map(|arg| vec![arg]));
    }
    if !args.is_empty() {
        substitutions.entry(args.len()).or_default().insert(args);
    }
}
