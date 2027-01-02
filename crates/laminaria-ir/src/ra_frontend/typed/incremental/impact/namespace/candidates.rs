use std::collections::{BTreeMap, BTreeSet, HashSet};

use ra_ap_hir::{AssocItem, Function, HirFileId, Impl, ModPath, Module, ModuleDef, Semantics};
use ra_ap_syntax::{
    ast::{self, HasArgList, HasGenericArgs, HasGenericParams},
    AstNode,
};

use crate::monomorphization::InstantiationKey;
use crate::ra_frontend::typed::{identity::Identity, Cache, TARGET};
use crate::ra_frontend::{canonical_identifier, database, resolution::DemandLookup, Namespace};
use crate::rust_frontend::generics::instance_symbol;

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

struct SourceNames<'a, 'db> {
    identity: Identity<'a, 'db>,
    lookup: &'a DemandLookup<'db>,
}

impl SourceNames<'_, '_> {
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
        let format = |args: Vec<String>| {
            instance_symbol(&InstantiationKey {
                declaration_id: declaration.id.clone(),
                type_arguments: args,
                const_generic_values: Vec::new(),
                abi_target: TARGET.into(),
                enabled_features: Vec::new(),
            })
        };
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
    let source = SourceNames {
        identity: Identity { closure, db },
        lookup,
    };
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
    let source_names = SourceNames {
        identity: Identity {
            closure,
            db: &closure.db,
        },
        lookup,
    };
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
