//! Type schemes and A7 collection for the owned Rust source graph.

use std::cell::RefCell;

use super::*;
use crate::monomorphization::{InstantiationKey, InstantiationRequest, MonomorphizationWorklist};
use crate::types::{GenericFunctionSignature, GenericStructSignature, TypeLayouts, TypePattern};

type LoweringResult<T> = Result<T, Vec<LoweringError>>;
type ExprList = syn::punctuated::Punctuated<SynExpr, syn::Token![,]>;

pub struct RustGraphUnit<'a> {
    pub name: &'a str,
    pub source_file: &'a Path,
    pub source: &'a str,
    pub dependencies: &'a [&'a str],
}

/// A crate rooted in an actual file, with lexical dependency aliases.
pub struct RustCrateSource<'a> {
    pub name: &'a str,
    pub root: &'a Path,
    pub dependencies: &'a [(&'a str, &'a str)],
    pub entry_point: bool,
}

pub struct RustGraphModule {
    pub program: Program,
    pub imports: BTreeMap<String, FnSignature>,
    /// Files read by compile-time includes in the owning source unit.
    pub included_files: BTreeMap<std::path::PathBuf, [u8; 32]>,
    /// Rust module sources read while lowering a disk crate.
    pub source_files: BTreeMap<std::path::PathBuf, [u8; 32]>,
}

pub struct LoweredRustGraph {
    /// In the same dependency-first order as the source units.
    pub units: Vec<(PublicInterface, RustGraphModule)>,
    pub requests: Vec<InstantiationRequest>,
    pub instances: BTreeMap<InstantiationKey, RustGraphModule>,
}

pub(super) type DefinitionScopes<'a> =
    std::rc::Weak<std::cell::RefCell<BTreeMap<String, Names<'a>>>>;

pub(super) struct Owner<'a> {
    pub names: Names<'a>,
    pub(super) locations: BTreeMap<String, Location>,
    pub signatures: BTreeMap<String, FnSignature>,
    pub templates: BTreeMap<String, ItemFn>,
}

#[derive(Default)]
pub(super) struct GenericGraph {
    pub(super) traits: traits::Traits,
    pub(super) conversions: conversions::Conversions,
    functions: RefCell<BTreeMap<String, GenericFunctionSignature>>,
    structs: RefCell<BTreeMap<String, GenericStructSignature>>,
    layouts: RefCell<TypeLayouts>,
    applications: RefCell<BTreeMap<String, (String, Vec<ValueType>)>>,
    instantiations: RefCell<Instantiations>,
    target: String,
}

#[derive(Default)]
struct Instantiations {
    worklist: MonomorphizationWorklist,
    types: BTreeMap<InstantiationKey, Vec<ValueType>>,
    current: Option<InstantiationKey>,
    parents: BTreeMap<InstantiationKey, InstantiationKey>,
}

fn diagnostics(errors: Vec<LoweringError>) -> Vec<Diagnostic> {
    errors
        .into_iter()
        .map(|error| Diagnostic::from_lowering_error(error, SourceLanguage::Rust))
        .collect()
}

/// Resolve source declarations and concrete uses before LLVM sees any module.
/// Every concrete function body is lowered at its defining unit, once per key.
pub fn lower_rust_graph(
    units: &[RustGraphUnit<'_>],
    target: &str,
) -> Result<LoweredRustGraph, Vec<Diagnostic>> {
    let configuration = RustConfiguration::for_target(target);
    let units = units.iter().map(|unit| GraphInput {
        name: unit.name,
        aliases: unit
            .dependencies
            .iter()
            .map(|dependency| (*dependency, *dependency))
            .collect(),
        configuration: &configuration,
        path: unit.source_file,
        source: Some(unit.source),
        entry_point: true,
    });
    lower_graph(units, target).map_err(diagnostics)
}

pub fn lower_rust_crates(
    units: &[RustCrateSource<'_>],
    target: &str,
) -> Result<LoweredRustGraph, Vec<Diagnostic>> {
    lower_crates(units.iter().map(|unit| (unit, None)), target)
}

/// Lower a disk crate graph using its resolved feature sets and target cfg.
pub fn lower_rust_crates_configured(
    units: &[(RustCrateSource<'_>, RustConfiguration)],
    target: &str,
) -> Result<LoweredRustGraph, Vec<Diagnostic>> {
    lower_crates(units.iter().map(|(unit, cfg)| (unit, Some(cfg))), target)
}

fn lower_crates<'a>(
    units: impl Iterator<Item = (&'a RustCrateSource<'a>, Option<&'a RustConfiguration>)>,
    target: &str,
) -> Result<LoweredRustGraph, Vec<Diagnostic>> {
    let configuration = RustConfiguration::for_target(target);
    let units = units.map(|(unit, config)| GraphInput {
        name: unit.name,
        aliases: unit.dependencies.to_vec(),
        configuration: config.unwrap_or(&configuration),
        path: unit.root,
        source: None,
        entry_point: unit.entry_point,
    });
    lower_graph(units, target).map_err(diagnostics)
}

struct GraphInput<'a> {
    name: &'a str,
    aliases: Vec<(&'a str, &'a str)>,
    configuration: &'a RustConfiguration,
    path: &'a Path,
    source: Option<&'a str>,
    entry_point: bool,
}

fn lower_graph<'a>(
    units: impl Iterator<Item = GraphInput<'a>>,
    target: &str,
) -> LoweringResult<LoweredRustGraph> {
    let graph = &GenericGraph {
        target: target.into(),
        ..GenericGraph::default()
    };
    let mut modules: Vec<(PublicInterface, RustGraphModule)> = Vec::new();
    let mut owners = BTreeMap::new();
    let definition_scopes = std::rc::Rc::new(RefCell::new(BTreeMap::new()));
    let mut positions = BTreeMap::new();
    let mut exported_macros = BTreeMap::new();
    for unit in units {
        let name = unit.name;
        let dependencies = unit.aliases.iter().map(|(_, owner)| *owner);
        if name.is_empty() || name.contains("::") || positions.contains_key(name) {
            return Err(vec![unsupported_shape(
                format!("invalid or duplicate unit '{name}'"),
                Span::call_site(),
            )]);
        }
        let mut imports = PublicInterface::default();
        let mut names = RustDependencyNames::default();
        for dependency in dependencies.into_iter().collect::<BTreeSet<_>>() {
            let &index = positions.get(dependency).ok_or_else(|| {
                vec![unsupported_shape(
                    format!("dependency '{dependency}' must precede '{name}'"),
                    Span::call_site(),
                )]
            })?;
            let (interface, _): &(PublicInterface, _) = &modules[index];
            names.add_dependency(dependency, interface);
            imports.functions.extend(interface.functions.clone());
            imports.methods.extend(interface.methods.clone());
            imports.exports.extend(interface.exports.clone());
            imports
                .exported_modules
                .extend(interface.exported_modules.clone());
            imports.constructors.extend(interface.constructors.clone());
            imports.constants.extend(interface.constants.clone());
            imports.statics.extend(interface.statics.clone());
            imports.aliases.extend(interface.aliases.clone());
            imports.traits.extend(interface.traits.clone());
            imports
                .generic_functions
                .extend(interface.generic_functions.clone());
            imports
                .generic_structs
                .extend(interface.generic_structs.clone());
            for ty in interface.layouts.types() {
                imports
                    .layouts
                    .include(&ty, &interface.layouts)
                    .map_err(|error| vec![unsupported_shape(error, Span::call_site())])?;
            }
        }
        let mut preprocess = preprocess::Preprocessor::new(
            unit.configuration,
            target,
            &unit.aliases,
            &exported_macros,
        );
        let source = match unit.source {
            Some(text) => {
                let file = syn::parse_file(text).map_err(|error| {
                    vec![LoweringError::ParseError {
                        detail: error.to_string(),
                        span: to_provenance(unit.path, error.span()).span,
                    }]
                })?;
                SourceTree::flat(unit.path, file, &mut preprocess)?
            }
            None => SourceTree::read(unit.path, &unit.aliases, unit.entry_point, &mut preprocess)?,
        };
        let included_files = preprocess.included_files();
        let macros = preprocess.exports;
        exported_macros.insert(name.to_owned(), macros);
        let (lowered, owner) = lower_file(
            name,
            &source,
            None,
            &imports,
            Some(&names),
            Some(graph),
            std::rc::Rc::downgrade(&definition_scopes),
        )?;
        definition_scopes
            .borrow_mut()
            .insert(name.to_owned(), owner.names.clone());
        let mut module = project_module(lowered.program, &owner.signatures)?;
        module.included_files = included_files;
        module.source_files = source.source_files;
        positions.insert(name, modules.len());
        owners.insert(name, owner);
        modules.push((lowered.interface, module));
    }

    let mut instances = BTreeMap::new();
    loop {
        let Some(request) = graph.instantiations.borrow_mut().worklist.pop_pending() else {
            break;
        };
        let key = request.key;
        let (unit, name) = key.declaration_id.split_once("::").unwrap();
        let owner = &owners[unit];
        let mut names = owner.names.clone();
        let location = &owner.locations[name];
        names.module.clone_from(&location.module);
        let mut function = owner.templates[name].clone();
        let arguments = {
            let mut state = graph.instantiations.borrow_mut();
            state.current = Some(key.clone());
            state.types[&key].clone()
        };
        let parameters = self::parameters(&function.sig.generics)?;
        let schemes = graph.functions.borrow();
        let bounds = &schemes[&key.declaration_id].bounds;
        names.type_bounds = parameters
            .iter()
            .map(|(name, index)| {
                (
                    name.clone(),
                    bounds.get(*index).cloned().unwrap_or_default(),
                )
            })
            .collect();
        names.type_args = parameters
            .into_iter()
            .map(|(name, index)| (name, arguments[index].clone()))
            .collect();
        drop(schemes);
        function.sig.generics = syn::Generics::default();
        let (params, signature) = lower_fn_signature(&function, &names)?;
        let symbol = instance_symbol(&key);
        let mut signatures = owner.signatures.clone();
        signatures.insert(symbol.clone(), signature.clone());
        let mut layouts = TypeLayouts::default();
        for ty in signature.types() {
            graph.include(ty, &mut layouts, function.span())?;
        }
        let lowered = lower_fact(
            &function,
            &location.file,
            &names,
            &symbol,
            params,
            &signatures,
            &layouts,
        )?;
        signatures.extend(lowered.extra_signatures);
        let mut program = Program {
            layouts: lowered.layouts.unwrap_or(layouts),
            ..Program::default()
        };
        program.insert(lowered.function);
        let module = project_module(program, &signatures)?;
        instances.insert(key.clone(), module);
        let mut state = graph.instantiations.borrow_mut();
        state.worklist.mark_visited(&key);
        state.current = None;
    }
    let state = graph.instantiations.borrow();
    let requests = instances
        .keys()
        .flat_map(|key| {
            state
                .worklist
                .requesters_of(key)
                .into_iter()
                .flatten()
                .map(move |caller| InstantiationRequest {
                    key: key.clone(),
                    requesting_declaration: caller.clone(),
                })
        })
        .collect();
    Ok(LoweredRustGraph {
        units: modules,
        requests,
        instances,
    })
}

/// A native module depends on the ABI it actually consumes. Provenance stays
/// on its IR, and the concrete owner carries only its own function body.
fn project_module(
    mut program: Program,
    signatures: &BTreeMap<String, FnSignature>,
) -> LoweringResult<RustGraphModule> {
    let mut imports = BTreeMap::new();
    let mut types = Vec::new();
    for fact in program.functions.values() {
        types.extend(fact.signature().types().cloned());
        fact.body.walk_exprs(&mut |expr| match expr {
            Expr::Call(FnId(id), _, _) | Expr::Try(_, Some(FnId(id)), _)
                if !program.functions.contains_key(id) =>
            {
                imports.insert(id.clone(), signatures[id].clone());
            }
            Expr::Struct(id, ..) => types.push(ValueType::Struct(id.clone())),
            Expr::Variant(id, ..) => types.push(ValueType::Enum(id.clone())),
            Expr::PreludeVariant(ty, ..) | Expr::Loop { result: ty, .. } => types.push(ty.clone()),
            Expr::Collection(
                CollectionOp::Library(crate::types::LibraryOp::DynUpcast { methods, .. }),
                _,
                _,
            ) => {
                for FnId(id) in methods {
                    if !program.functions.contains_key(id) {
                        imports.insert(id.clone(), signatures[id].clone());
                    }
                }
            }
            Expr::Collection(
                CollectionOp::Library(crate::types::LibraryOp::DynCall { signature, .. }),
                _,
                _,
            ) => {
                types.extend(signature.types().cloned());
            }
            _ => {}
        });
    }
    types.extend(imports.values().flat_map(FnSignature::types).cloned());
    let mut layouts = TypeLayouts::default();
    for ty in types {
        layouts
            .include(&ty, &program.layouts)
            .map_err(|error| vec![unsupported_shape(error, Span::call_site())])?;
    }
    program.layouts = layouts;
    crate::validate::validate_module(&program, &imports)
        .map_err(|error| vec![unsupported_shape(error.to_string(), Span::call_site())])?;
    Ok(RustGraphModule {
        program,
        imports,
        included_files: BTreeMap::new(),
        source_files: BTreeMap::new(),
    })
}

/// Canonical qualified names plus unqualified names of the current unit.
pub(super) fn visible_names<'a>(
    unit: &str,
    own: impl Iterator<Item = &'a String>,
    dependencies: impl Iterator<Item = &'a String>,
) -> BTreeMap<String, String> {
    let mut names = BTreeMap::new();
    for name in own {
        let id = owned_name(unit, name);
        names.insert(name.clone(), id.clone());
        names.insert(id.clone(), id);
    }
    names.extend(dependencies.map(|id| (id.clone(), id.clone())));
    names
}

pub(super) fn resolve<'a>(
    names: &'a BTreeMap<String, String>,
    path: &str,
    span: Span,
) -> LoweringResult<Option<&'a String>> {
    if let Some(id) = names.get(path) {
        Ok(Some(id))
    } else if path.contains("::") {
        Ok(None)
    } else {
        unique_import(names.keys().filter(|key| **key == names[*key]), path, span)
    }
}

pub(super) fn parameters(generics: &syn::Generics) -> LoweringResult<BTreeMap<String, usize>> {
    let mut params = BTreeMap::new();
    for (index, param) in generics.params.iter().enumerate() {
        let syn::GenericParam::Type(param) = param else {
            return Err(vec![unsupported(
                "generic lifetime or const parameter",
                param.span(),
            )]);
        };
        let mut errors = Vec::new();
        reject_unsupported_attrs(&param.attrs, &mut errors);
        if !errors.is_empty() {
            return Err(errors);
        }
        if param.default.is_some() {
            return Err(vec![unsupported(
                "generic default type arguments",
                param.span(),
            )]);
        }
        if params.insert(param.ident.to_string(), index).is_some() {
            return Err(vec![unsupported_shape(
                "duplicate generic parameter",
                param.span(),
            )]);
        }
    }
    Ok(params)
}

/// Inspect a path without discarding arguments on qualifiers. Only the final
/// segment can carry arguments in the supported generic function/struct syntax.
pub(super) fn split_path(path: &syn::Path) -> LoweringResult<(String, Option<Vec<&Type>>)> {
    let mut base = path.clone();
    let last = base.segments.last_mut().unwrap();
    let arguments = std::mem::take(&mut last.arguments);
    let args = match &arguments {
        syn::PathArguments::None => None,
        _ => Some(type_arguments(&path.segments.last().unwrap().arguments)?),
    };
    Ok((path_name(&base)?, args))
}

pub(super) fn type_arguments(arguments: &syn::PathArguments) -> LoweringResult<Vec<&Type>> {
    let syn::PathArguments::AngleBracketed(args) = arguments else {
        return Err(vec![unsupported(
            "expected angle-bracketed type arguments",
            arguments.span(),
        )]);
    };
    args.args
        .iter()
        .map(|arg| match arg {
            syn::GenericArgument::Type(ty) => Ok(ty),
            _ => Err(vec![unsupported("non-type generic argument", arg.span())]),
        })
        .collect()
}

pub(super) fn pattern(
    ty: &Type,
    names: &Names,
    params: &BTreeMap<String, usize>,
) -> LoweringResult<TypePattern> {
    if let Some(ty) = io::type_shape(
        ty,
        names,
        |ty| pattern(ty, names, params),
        TypePattern::Concrete,
        |ok| {
            TypePattern::Result(
                Box::new(ok),
                Box::new(TypePattern::Concrete(ValueType::IoError)),
            )
        },
    )? {
        return Ok(ty);
    }
    if let Some(ty) = objects::type_of(ty, names)? {
        return Ok(TypePattern::Concrete(ty));
    }
    if let Some(shape) = collections::type_pattern(ty, names, |ty| pattern(ty, names, params))? {
        return Ok(shape.pattern());
    }
    if let Type::Tuple(tuple) = ty {
        if tuple.elems.len() >= 2 {
            return tuple
                .elems
                .iter()
                .map(|ty| pattern(ty, names, params))
                .collect::<Result<_, _>>()
                .map(TypePattern::Tuple);
        }
    }
    if let Type::Reference(reference) = ty {
        if reference.lifetime.is_none() {
            return Ok(TypePattern::Ref(
                Box::new(pattern(&reference.elem, names, params)?),
                reference.mutability.is_some(),
            ));
        }
    }
    if let Type::Path(path) = ty {
        if let Some(projection) = traits::symbolic_projection(path, names, params)? {
            return Ok(projection);
        }
        if path.qself.is_none() {
            let (base, args) = split_path(&path.path)?;
            if let Some(index) = params.get(&base).filter(|_| args.is_none()) {
                return Ok(TypePattern::Parameter(*index));
            }
            if let Some(alias) = declarations::alias_pattern(&path.path, names, params)? {
                return Ok(alias);
            }
            if let Some((kind, args)) = super::values::prelude_type(&path.path, names)? {
                let args = args
                    .into_iter()
                    .map(|ty| pattern(ty, names, params))
                    .collect::<Result<_, _>>()?;
                return Ok(kind.pattern(args));
            }
            if args.is_none() && (IntWidth::from_name(&base).is_some() || base == "bool") {
                return lower_type(ty, names).map(TypePattern::Concrete);
            }
            let base = names.scoped_path(&base, ty.span())?;
            if let Some(id) = names.resolve(&names.generic_types, &base, ty.span())? {
                let args = args
                    .ok_or_else(|| vec![unsupported_shape("missing type arguments", ty.span())])?;
                let args = args
                    .into_iter()
                    .map(|arg| pattern(arg, names, params))
                    .collect::<Result<_, _>>()?;
                return Ok(TypePattern::Struct(id.clone(), args));
            }
        }
    }
    lower_type(ty, names).map(TypePattern::Concrete)
}

impl GenericGraph {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn declare(
        &self,
        names: &Names,
        structs: &BTreeMap<String, &syn::ItemStruct>,
        functions: &BTreeMap<String, ItemFn>,
        ordinary_types: &BTreeMap<String, Vec<TypeItem>>,
        ordinary_functions: &BTreeMap<String, ItemFn>,
        locations: &BTreeMap<String, Location>,
        interface: &mut PublicInterface,
    ) -> LoweringResult<()> {
        let mut names = names.clone();
        for (name, item) in structs {
            names.module.clone_from(&locations[name].module);
            if item.generics.where_clause.is_some()
                || item
                    .generics
                    .type_params()
                    .any(|param| !param.bounds.is_empty())
            {
                return Err(vec![unsupported("generic struct bounds", item.span())]);
            }
            if ordinary_types.contains_key(name) {
                return Err(vec![unsupported_shape(
                    format!("duplicate type '{name}'"),
                    item.span(),
                )]);
            }
            let params = parameters(&item.generics)?;
            let derives = derives::generic_declarations(item)?;
            let syn::Fields::Named(fields) = &item.fields else {
                return Err(vec![unsupported(
                    "generic struct without named fields",
                    item.span(),
                )]);
            };
            let fields = fields
                .named
                .iter()
                .map(|field| {
                    let mut errors = Vec::new();
                    reject_unsupported_attrs(&field.attrs, &mut errors);
                    if !errors.is_empty() {
                        return Err(errors);
                    }
                    Ok((
                        field.ident.as_ref().unwrap().to_string(),
                        pattern(&field.ty, &names, &params)?,
                        is_public(&field.vis),
                    ))
                })
                .collect::<Result<_, _>>()?;
            let id = names.generic_types[name].clone();
            let signature = GenericStructSignature {
                parameters: params.len(),
                public: names.published(name, &item.vis),
                fields,
                derives,
            };
            if signature.public {
                interface
                    .generic_structs
                    .insert(id.clone(), signature.clone());
            }
            self.structs.borrow_mut().insert(id, signature);
        }
        for (name, item) in functions {
            names.module.clone_from(&locations[name].module);
            let params = parameters(&item.sig.generics)?;
            if name == "main" || ordinary_functions.contains_key(name) {
                return Err(vec![unsupported_shape(
                    format!("invalid generic declaration '{name}'"),
                    item.span(),
                )]);
            }
            check_fn_shape(item)?;
            let (bounds, associated_bounds) =
                traits::bounds(&item.sig.generics, &mut names, &params)?;
            let inputs = item
                .sig
                .inputs
                .iter()
                .map(|arg| match arg {
                    FnArg::Typed(arg) => {
                        binding_name(&arg.pat)?;
                        pattern(&arg.ty, &names, &params)
                    }
                    _ => Err(vec![unsupported("generic receiver", arg.span())]),
                })
                .collect::<Result<_, _>>()?;
            let result = match &item.sig.output {
                ReturnType::Default => TypePattern::Concrete(ValueType::Unit),
                ReturnType::Type(_, ty) => pattern(ty, &names, &params)?,
            };
            let signature = GenericFunctionSignature {
                parameters: params.len(),
                bounds,
                associated_bounds,
                inputs,
                result,
            };
            let id = names.generic_functions[name].clone();
            if names.published(name, &item.vis) {
                interface
                    .generic_functions
                    .insert(id.clone(), signature.clone());
            }
            self.functions.borrow_mut().insert(id, signature);
        }
        Ok(())
    }

    pub(super) fn include_public_schemes(
        &self,
        interface: &mut PublicInterface,
        layouts: &TypeLayouts,
        span: Span,
    ) -> LoweringResult<()> {
        fn visit(
            pattern: &TypePattern,
            available: &BTreeMap<String, GenericStructSignature>,
            schemes: &mut BTreeMap<String, GenericStructSignature>,
            layouts: &mut TypeLayouts,
            all_layouts: &TypeLayouts,
            span: Span,
        ) -> LoweringResult<()> {
            match pattern {
                TypePattern::Concrete(ty) => layouts
                    .include(ty, all_layouts)
                    .map_err(|error| vec![unsupported_shape(error, span)])?,
                TypePattern::Projection {
                    receiver: inner, ..
                }
                | TypePattern::Ref(inner, _)
                | TypePattern::Array(inner, _)
                | TypePattern::Slice(inner, _)
                | TypePattern::Boxed(inner)
                | TypePattern::Vec(inner)
                | TypePattern::Shared(_, inner)
                | TypePattern::Option(inner) => {
                    visit(inner, available, schemes, layouts, all_layouts, span)?
                }
                TypePattern::Result(ok, err) | TypePattern::Table(_, ok, err) => {
                    visit(ok, available, schemes, layouts, all_layouts, span)?;
                    visit(err, available, schemes, layouts, all_layouts, span)?;
                }
                TypePattern::Tuple(fields) => {
                    for field in fields {
                        visit(field, available, schemes, layouts, all_layouts, span)?;
                    }
                }
                TypePattern::Struct(id, args) => {
                    let scheme = &available[id];
                    check_arity(id, args.len(), scheme.parameters, span)?;
                    if !schemes.contains_key(id) {
                        schemes.insert(id.clone(), scheme.clone());
                        for (_, field, _) in &scheme.fields {
                            visit(field, available, schemes, layouts, all_layouts, span)?;
                        }
                    }
                    for arg in args {
                        visit(arg, available, schemes, layouts, all_layouts, span)?;
                    }
                }
                TypePattern::Parameter(_) => {}
            }
            Ok(())
        }

        self.traits.include_public_schemes(interface);
        let available = self.structs.borrow();
        let roots = interface
            .generic_functions
            .values()
            .flat_map(|scheme| {
                scheme
                    .inputs
                    .iter()
                    .chain(std::iter::once(&scheme.result))
                    .chain(scheme.associated_bounds.iter().map(|bound| &bound.expected))
            })
            .chain(interface.aliases.values().map(|alias| &alias.target))
            .chain(
                interface
                    .traits
                    .values()
                    .flat_map(|declaration| &declaration.methods)
                    .flat_map(|(_, scheme)| {
                        scheme.inputs.iter().chain(std::iter::once(&scheme.result))
                    }),
            )
            .chain(
                interface
                    .traits
                    .values()
                    .flat_map(|declaration| declaration.constants.values().map(|item| &item.ty)),
            )
            .chain(
                interface
                    .generic_structs
                    .values()
                    .flat_map(|scheme| scheme.fields.iter().map(|(_, ty, _)| ty)),
            )
            .cloned()
            .collect::<Vec<_>>();
        for pattern in roots {
            visit(
                &pattern,
                &available,
                &mut interface.generic_structs,
                &mut interface.layouts,
                layouts,
                span,
            )?;
        }
        for ty in interface
            .trait_impl_items
            .values()
            .flat_map(|implementations| implementations.values())
            .flat_map(|items| items.types.values())
        {
            interface
                .layouts
                .include(ty, layouts)
                .map_err(|error| vec![unsupported_shape(error, span)])?;
        }
        Ok(())
    }

    pub(super) fn include(
        &self,
        ty: &ValueType,
        into: &mut TypeLayouts,
        span: Span,
    ) -> LoweringResult<()> {
        into.include(ty, &self.layouts.borrow())
            .map_err(|error| vec![unsupported_shape(error, span)])
    }

    pub(super) fn record_layouts(&self, layouts: &TypeLayouts) {
        let mut available = self.layouts.borrow_mut();
        for (name, fields) in &layouts.structs {
            if !available.structs.contains_key(name) {
                available.structs.insert(name.clone(), fields.clone());
            }
        }
        for (name, variants) in &layouts.enums {
            if !available.enums.contains_key(name) {
                available.enums.insert(name.clone(), variants.clone());
            }
        }
        available.private.extend(layouts.private.iter().cloned());
        available.derives.extend(layouts.derives.clone());
    }

    pub(super) fn apply(
        &self,
        pattern: &TypePattern,
        params: &[Option<ValueType>],
        span: Span,
        expanding: &mut Vec<String>,
    ) -> LoweringResult<Option<ValueType>> {
        match pattern {
            TypePattern::Parameter(index) => Ok(params[*index].clone()),
            TypePattern::Projection {
                receiver,
                trait_id,
                item,
            } => self
                .apply(receiver, params, span, expanding)?
                .map(|ty| self.traits.project(&ty, trait_id, item, span))
                .transpose(),

            TypePattern::Concrete(ty) => Ok(Some(ty.clone())),
            TypePattern::Ref(inner, mutable) => Ok(self
                .apply(inner, params, span, expanding)?
                .map(|ty| ValueType::reference(ty, *mutable))),
            TypePattern::Array(inner, _)
            | TypePattern::Slice(inner, _)
            | TypePattern::Boxed(inner)
            | TypePattern::Shared(_, inner)
            | TypePattern::Vec(inner) => {
                Ok(self.apply(inner, params, span, expanding)?.map(|ty| {
                    let ty = Box::new(ty);
                    match pattern {
                        TypePattern::Array(_, n) => ValueType::Array(ty, *n),
                        TypePattern::Slice(_, mutable) => ValueType::Slice(ty, *mutable),
                        TypePattern::Boxed(_) => ValueType::Boxed(ty),
                        TypePattern::Shared(kind, _) => ValueType::Shared(*kind, ty),
                        _ => ValueType::Vec(ty),
                    }
                }))
            }
            TypePattern::Option(inner) => Ok(self
                .apply(inner, params, span, expanding)?
                .map(|ty| ValueType::Option(Box::new(ty)))),
            TypePattern::Result(ok, err) | TypePattern::Table(_, ok, err) => {
                let ok = self.apply(ok, params, span, expanding)?;
                let err = self.apply(err, params, span, expanding)?;
                Ok(ok.zip(err).map(|(ok, err)| match pattern {
                    TypePattern::Table(kind, ..) => {
                        ValueType::Table(*kind, Box::new(ok), Box::new(err))
                    }
                    _ => ValueType::Result(Box::new(ok), Box::new(err)),
                }))
            }
            TypePattern::Struct(_, args) | TypePattern::Tuple(args) => {
                let types = args
                    .iter()
                    .map(|arg| self.apply(arg, params, span, expanding))
                    .collect::<Result<Option<Vec<_>>, _>>()?;
                match (pattern, types) {
                    (_, None) => Ok(None),
                    (TypePattern::Struct(id, _), Some(types)) => {
                        self.structure(id, &types, span, expanding).map(Some)
                    }
                    (_, Some(types)) => Ok(Some(ValueType::Tuple(types))),
                }
            }
        }
    }

    fn structure(
        &self,
        id: &str,
        args: &[ValueType],
        span: Span,
        expanding: &mut Vec<String>,
    ) -> LoweringResult<ValueType> {
        let signature = self.structs.borrow().get(id).cloned().ok_or_else(|| {
            vec![unsupported_shape(
                format!("unknown generic struct '{id}'"),
                span,
            )]
        })?;
        check_arity(id, args.len(), signature.parameters, span)?;
        let name = format!(
            "{id}<{}>",
            args.iter().map(type_id).collect::<Vec<_>>().join(",")
        );
        if !self.layouts.borrow().structs.contains_key(&name) {
            if expanding.iter().any(|parent| parent == id) {
                return Err(vec![unsupported_shape(
                    format!("recursive generic struct '{id}'"),
                    span,
                )]);
            }
            expanding.push(id.into());
            let params = args.iter().cloned().map(Some).collect::<Vec<_>>();
            let fields = signature
                .fields
                .iter()
                .map(|(name, pattern, public)| {
                    Ok::<_, Vec<LoweringError>>(StructField {
                        name: name.clone(),
                        ty: self.apply(pattern, &params, span, expanding)?.unwrap(),
                        public: *public,
                    })
                })
                .collect::<Result<_, _>>()?;
            expanding.pop();
            let mut layouts = self.layouts.borrow_mut();
            layouts.structs.insert(name.clone(), fields);
            if !signature.derives.is_empty() {
                layouts.derives.insert(name.clone(), signature.derives);
            }
            if !signature.public {
                layouts.private.insert(name.clone());
            }
            self.applications
                .borrow_mut()
                .insert(name.clone(), (id.into(), args.to_vec()));
        }
        Ok(ValueType::Struct(name))
    }

    fn infer(
        &self,
        pattern: &TypePattern,
        actual: &ValueType,
        params: &mut [Option<ValueType>],
        span: Span,
    ) -> LoweringResult<()> {
        match (pattern, actual) {
            (TypePattern::Parameter(index), actual) => match &mut params[*index] {
                slot @ None => {
                    *slot = Some(actual.clone());
                }
                Some(known) if known == actual => {}
                Some(known) => {
                    return Err(vec![unsupported_shape(
                        format!("conflicting generic argument types: {known:?} and {actual:?}"),
                        span,
                    )])
                }
            },
            (TypePattern::Concrete(expected), actual) if expected == actual => {}
            (TypePattern::Projection { .. }, actual) => {
                if self
                    .apply(pattern, params, span, &mut Vec::new())?
                    .is_some_and(|ty| ty != *actual)
                {
                    return Err(type_mismatch(pattern, actual, span));
                }
            }
            (
                TypePattern::Ref(pattern, mutable),
                ValueType::Ref {
                    target,
                    mutable: actual_mutable,
                },
            ) if mutable == actual_mutable => self.infer(pattern, target, params, span)?,
            (TypePattern::Array(inner, len), ValueType::Array(actual, n)) if len == n => {
                self.infer(inner, actual, params, span)?
            }
            (TypePattern::Slice(inner, mutable), ValueType::Slice(actual, writable))
                if mutable == writable =>
            {
                self.infer(inner, actual, params, span)?
            }
            (TypePattern::Boxed(inner), ValueType::Boxed(actual))
            | (TypePattern::Vec(inner), ValueType::Vec(actual)) => {
                self.infer(inner, actual, params, span)?
            }
            (TypePattern::Option(inner), ValueType::Option(actual)) => {
                self.infer(inner, actual, params, span)?
            }
            (TypePattern::Shared(kind, inner), ValueType::Shared(actual_kind, actual))
                if kind == actual_kind =>
            {
                self.infer(inner, actual, params, span)?
            }
            (
                TypePattern::Table(kind, key, value),
                ValueType::Table(actual_kind, actual_key, actual_value),
            ) if kind == actual_kind => {
                self.infer(key, actual_key, params, span)?;
                self.infer(value, actual_value, params, span)?;
            }
            (TypePattern::Result(ok, err), ValueType::Result(actual_ok, actual_err)) => {
                self.infer(ok, actual_ok, params, span)?;
                self.infer(err, actual_err, params, span)?;
            }
            (TypePattern::Tuple(patterns), ValueType::Tuple(types))
                if patterns.len() == types.len() =>
            {
                for (pattern, actual) in patterns.iter().zip(types) {
                    self.infer(pattern, actual, params, span)?;
                }
            }
            (TypePattern::Struct(id, patterns), ValueType::Struct(name)) => {
                let applications = self.applications.borrow();
                let Some((owner, types)) = applications.get(name) else {
                    return Err(type_mismatch(pattern, actual, span));
                };
                if owner != id || patterns.len() != types.len() {
                    return Err(type_mismatch(pattern, actual, span));
                }
                for (pattern, actual) in patterns.iter().zip(types) {
                    self.infer(pattern, actual, params, span)?;
                }
            }
            _ => return Err(type_mismatch(pattern, actual, span)),
        }
        Ok(())
    }

    fn request(
        &self,
        id: &str,
        types: Vec<ValueType>,
        caller: &str,
        span: Span,
    ) -> LoweringResult<String> {
        let schemes = self.functions.borrow();
        let signature = &schemes[id];
        for (ty, bounds) in types.iter().zip(&signature.bounds) {
            let mut user_bounds = BTreeSet::new();
            for bound in bounds {
                if let Some(capability) = library::bound(bound) {
                    if !self.layouts.borrow().supports(ty, capability) {
                        return Err(vec![unsupported_shape(
                            format!("type {ty:?} does not implement {capability:?}"),
                            span,
                        )]);
                    }
                } else {
                    user_bounds.insert(bound.clone());
                }
            }
            self.traits.check_bounds(ty, &user_bounds, span)?;
        }
        for bound in &signature.associated_bounds {
            let actual =
                self.traits
                    .project(&types[bound.parameter], &bound.trait_id, &bound.item, span)?;
            let arguments = types.iter().cloned().map(Some).collect::<Vec<_>>();
            let expected = self
                .apply(&bound.expected, &arguments, span, &mut Vec::new())?
                .unwrap();
            if actual != expected {
                return Err(vec![unsupported_shape(
                    format!("associated type mismatch for '{}::{}': expected {expected:?}, found {actual:?}", bound.trait_id, bound.item), span,
                )]);
            }
        }
        let key = InstantiationKey {
            declaration_id: id.into(),
            type_arguments: types.iter().map(type_id).collect(),
            const_generic_values: Vec::new(),
            abi_target: self.target.clone(),
            enabled_features: Vec::new(),
        };
        let mut state = self.instantiations.borrow_mut();
        let mut ancestor = state.current.as_ref();
        while let Some(parent) = ancestor {
            if parent.declaration_id == key.declaration_id && *parent != key {
                return Err(vec![unsupported_shape(
                    format!("polymorphic recursion in '{id}'"),
                    span,
                )]);
            }
            ancestor = state.parents.get(parent);
        }
        if !state.types.contains_key(&key) {
            if let Some(parent) = state.current.clone() {
                state.parents.insert(key.clone(), parent);
            }
            state.types.insert(key.clone(), types);
        }
        let request = InstantiationRequest {
            key: key.clone(),
            requesting_declaration: caller.into(),
        };
        state.worklist.admit(request);
        Ok(instance_symbol(&key))
    }
}

fn type_mismatch(pattern: &TypePattern, actual: &ValueType, span: Span) -> Vec<LoweringError> {
    vec![unsupported_shape(
        format!("generic type mismatch: expected {pattern:?}, got {actual:?}"),
        span,
    )]
}

pub(super) fn type_id(ty: &ValueType) -> String {
    if let Some(width) = ty.integer() {
        return width.name().into();
    }
    match ty {
        ValueType::Unit => "()".into(),
        ValueType::Bool => "bool".into(),
        ValueType::Char => "char".into(),
        ValueType::F32 => "f32".into(),
        ValueType::F64 => "f64".into(),
        ValueType::Struct(id) | ValueType::Enum(id) => id.clone(),
        ValueType::Ref { target, mutable } => {
            format!("&{}{}", if *mutable { "mut " } else { "" }, type_id(target))
        }
        ValueType::Tuple(fields) => format!(
            "({})",
            fields.iter().map(type_id).collect::<Vec<_>>().join(",")
        ),
        ValueType::Array(inner, n) => format!("[{};{n}]", type_id(inner)),
        ValueType::Slice(inner, mutable) => format!(
            "&{}[{}]",
            if *mutable { "mut " } else { "" },
            type_id(inner)
        ),
        ValueType::Str => "&str".into(),
        ValueType::Boxed(inner) => format!("Box<{}>", type_id(inner)),
        ValueType::Vec(inner) => format!("Vec<{}>", type_id(inner)),
        ValueType::String => "String".into(),
        ValueType::Ordering => "std::cmp::Ordering".into(),
        ValueType::Dyn(kind, id) => format!("{kind:?}<dyn {id}>"),
        ValueType::Path => "&std::path::Path".into(),
        ValueType::PathBuf => "std::path::PathBuf".into(),
        ValueType::File => "std::fs::File".into(),
        ValueType::IoError => "std::io::Error".into(),
        ValueType::IoErrorKind => "std::io::ErrorKind".into(),
        ValueType::Shared(kind, inner) => format!("std::sync::{kind:?}<{}>", type_id(inner)),
        ValueType::Table(crate::types::TableKind::HashSet, key, _) => {
            format!("std::collections::HashSet<{}>", type_id(key))
        }
        ValueType::Table(kind, key, value) => {
            format!(
                "std::collections::{kind:?}<{},{}>",
                type_id(key),
                type_id(value)
            )
        }
        ValueType::Option(inner) => format!("Option<{}>", type_id(inner)),
        ValueType::Result(ok, err) => format!("Result<{},{}>", type_id(ok), type_id(err)),
        _ => unreachable!("integer type"),
    }
}

fn instance_symbol(key: &InstantiationKey) -> String {
    format!("{}::<{}>", key.declaration_id, key.type_arguments.join(","))
}

pub(super) fn check_arity(
    name: &str,
    actual: usize,
    expected: usize,
    span: Span,
) -> LoweringResult<()> {
    if actual == expected {
        return Ok(());
    }
    Err(vec![unsupported_shape(
        format!("'{name}' expects {expected} arguments, got {actual}"),
        span,
    )])
}

pub(super) fn concrete_type_path(
    path: &syn::Path,
    names: &Names,
) -> LoweringResult<Option<ValueType>> {
    let Some(graph) = names.graph else {
        return Ok(None);
    };
    let (base, args) = split_path(path)?;
    if names.type_args.contains_key(&base)
        || (args.is_none() && names.local_types.contains_key(&base))
    {
        return Ok(None);
    }
    let base = names.scoped_path(&base, path.span())?;
    let Some(id) = names.resolve(&names.generic_types, &base, path.span())? else {
        return Ok(None);
    };
    let args = args.ok_or_else(|| {
        vec![unsupported_shape(
            "missing generic struct type arguments",
            path.span(),
        )]
    })?;
    let args = args
        .iter()
        .map(|arg| lower_type(arg, names))
        .collect::<Result<Vec<_>, _>>()?;
    graph
        .structure(id, &args, path.span(), &mut Vec::new())
        .map(Some)
}

fn initial_args(
    args: Option<Vec<&Type>>,
    arity: usize,
    name: &str,
    ctx: &Ctx,
    span: Span,
) -> LoweringResult<Vec<Option<ValueType>>> {
    if let Some(args) = args {
        check_arity(name, args.len(), arity, span)?;
        args.into_iter()
            .map(|arg| lower_type(arg, ctx.names).map(Some))
            .collect()
    } else {
        Ok(vec![None; arity])
    }
}

fn finish_args(
    args: Vec<Option<ValueType>>,
    id: &str,
    span: Span,
) -> LoweringResult<Vec<ValueType>> {
    args.into_iter().collect::<Option<Vec<_>>>().ok_or_else(|| {
        vec![unsupported_shape(
            format!("cannot infer all type arguments for '{id}'"),
            span,
        )]
    })
}

pub(super) fn unsuffixed_number(expr: &SynExpr) -> bool {
    match expr {
        SynExpr::Paren(expr) => unsuffixed_number(&expr.expr),
        SynExpr::Group(expr) => unsuffixed_number(&expr.expr),
        SynExpr::Unary(expr) if matches!(expr.op, syn::UnOp::Neg(_)) => {
            unsuffixed_number(&expr.expr)
        }
        SynExpr::Lit(expr) if matches!(&expr.lit, Lit::Float(lit) if lit.suffix().is_empty()) => {
            true
        }
        _ => unsuffixed_integer(expr),
    }
}

pub(super) fn unsuffixed_integer(expr: &SynExpr) -> bool {
    match expr {
        SynExpr::Lit(expr) => matches!(&expr.lit, Lit::Int(value) if value.suffix().is_empty()),
        SynExpr::Paren(expr) => unsuffixed_integer(&expr.expr),
        SynExpr::Group(expr) => unsuffixed_integer(&expr.expr),
        SynExpr::Unary(expr) if matches!(expr.op, syn::UnOp::Neg(_)) => {
            unsuffixed_integer(&expr.expr)
        }
        _ => false,
    }
}

/// Lower argument syntax in type-discovery order, while retaining its source
/// order in the IR. Unsuffixed literals default only after typed operands.
fn infer_operands<'e>(
    graph: &GenericGraph,
    operands: impl Iterator<Item = (&'e SynExpr, &'e TypePattern)>,
    params: &mut [Option<ValueType>],
    ctx: &mut Ctx,
) -> LoweringResult<Vec<Expr>> {
    let mut operands = operands.enumerate().collect::<Vec<_>>();
    operands.sort_by_key(|(_, (expr, _))| unsuffixed_number(expr));
    let mut lowered = Vec::new();
    for (index, (expr, pattern)) in operands {
        let known = graph.apply(pattern, params, expr.span(), &mut Vec::new())?;
        if let Some(ty) = &known {
            ctx.load_layout(ty, expr.span())?;
        }
        let value = lower_expr(expr, ctx, known.as_ref())?;
        let value = match pattern {
            TypePattern::Slice(_, mutable) if known.is_none() => {
                collections::coerce_slice(value, None, *mutable, ctx, expr.span())?
            }
            _ => value,
        };
        let ty = ctx.type_of(&value, expr.span())?;
        graph.infer(pattern, &ty, params, expr.span())?;
        lowered.push((index, value));
    }
    lowered.sort_by_key(|(index, _)| *index);
    Ok(lowered.into_iter().map(|(_, expr)| expr).collect())
}

pub(super) fn call(
    path: &syn::Path,
    operands: &ExprList,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
    provenance: &Provenance,
    span: Span,
) -> LoweringResult<Option<Expr>> {
    let Some(graph) = ctx.names.graph else {
        return Ok(None);
    };
    let (base, explicit) = split_path(path)?;
    if explicit.is_none()
        && (ctx.locals.contains_key(&base)
            || ctx.params.contains_key(&base)
            || ctx.names.local_functions.contains_key(&base)
            || ctx.names.function_uses.contains_key(&base))
    {
        return Ok(None);
    }
    let base = ctx.names.scoped_path(&base, span)?;
    let Some(id) = ctx
        .names
        .resolve(&ctx.names.generic_functions, &base, span)?
    else {
        return Ok(None);
    };
    let signature = graph.functions.borrow()[id].clone();
    check_arity(id, operands.len(), signature.inputs.len(), span)?;
    let mut args = initial_args(explicit, signature.parameters, id, ctx, span)?;
    if let Some(expected) = expected {
        graph.infer(&signature.result, expected, &mut args, span)?;
    }
    let inputs = infer_operands(
        graph,
        operands.iter().zip(&signature.inputs),
        &mut args,
        ctx,
    )?;
    let types = finish_args(args.clone(), id, span)?;
    let mut concrete = |pattern| {
        let ty = graph.apply(pattern, &args, span, &mut Vec::new())?.unwrap();
        ctx.load_layout(&ty, span)?;
        Ok::<_, Vec<LoweringError>>(ty)
    };
    let signature = FnSignature {
        params: signature
            .inputs
            .iter()
            .map(&mut concrete)
            .collect::<Result<_, _>>()?,
        result: concrete(&signature.result)?,
    };
    let symbol = graph.request(id, types, ctx.types.function, span)?;
    ctx.types
        .signatures
        .to_mut()
        .insert(symbol.clone(), signature);
    Ok(Some(Expr::Call(FnId(symbol), inputs, provenance.clone())))
}

pub(super) fn structure_literal(
    literal: &syn::ExprStruct,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
    provenance: &Provenance,
) -> LoweringResult<Option<Expr>> {
    let Some(graph) = ctx.names.graph else {
        return Ok(None);
    };
    let span = literal.span();
    let (base, explicit) = split_path(&literal.path)?;
    if explicit.is_none()
        && (ctx.names.local_types.contains_key(&base) || ctx.names.type_uses.contains_key(&base))
    {
        return Ok(None);
    }
    let base = ctx.names.scoped_path(&base, span)?;
    let Some(id) = ctx.names.resolve(&ctx.names.generic_types, &base, span)? else {
        return Ok(None);
    };
    let signature = graph.structs.borrow()[id].clone();
    let mut args = initial_args(explicit, signature.parameters, id, ctx, span)?;
    if let Some(ValueType::Struct(name)) = expected {
        if let Some((owner, types)) = graph.applications.borrow().get(name) {
            if owner == id {
                let scheme = TypePattern::Struct(
                    id.clone(),
                    (0..types.len()).map(TypePattern::Parameter).collect(),
                );
                graph.infer(&scheme, expected.unwrap(), &mut args, span)?;
            }
        }
    }
    let mut names = Vec::new();
    let mut operands = Vec::new();
    let local = id
        .split_once("::")
        .is_some_and(|(owner, _)| owner == ctx.names.unit);
    for field in &literal.fields {
        let syn::Member::Named(ident) = &field.member else {
            return Err(vec![unsupported("unnamed struct field", field.span())]);
        };
        let name = ident.to_string();
        let (_, pattern, _) = signature
            .fields
            .iter()
            .find(|(field, _, public)| *field == name && (*public || local))
            .ok_or_else(|| {
                vec![unsupported_shape(
                    format!("unknown or private field '{id}.{name}'"),
                    field.span(),
                )]
            })?;
        names.push(name);
        operands.push((&field.expr, pattern));
    }
    let values = infer_operands(graph, operands.into_iter(), &mut args, ctx)?;
    let types = finish_args(args, id, span)?;
    let ty = graph.structure(id, &types, span, &mut Vec::new())?;
    ctx.load_layout(&ty, span)?;
    Ok(Some(Expr::Struct(
        ty.named().unwrap().into(),
        names.into_iter().zip(values).collect(),
        provenance.clone(),
    )))
}
