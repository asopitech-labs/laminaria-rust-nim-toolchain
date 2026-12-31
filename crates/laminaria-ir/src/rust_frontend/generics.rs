//! Type schemes and A7 collection for the owned Rust source graph.

use std::cell::RefCell;

use super::*;
use crate::monomorphization::{InstantiationKey, InstantiationRequest, MonomorphizationWorklist};
use crate::types::{
    ConstScalar, GenericFunctionSignature, GenericStructSignature, TypeLayouts, TypePattern,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Argument {
    Type(ValueType),
    Const(ConstScalar),
}

impl Argument {
    fn identity(&self) -> String {
        match self {
            Self::Type(ty) => type_id(ty),
            Self::Const(value) => value.identity(),
        }
    }
}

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
    pub absent_modules: BTreeSet<std::path::PathBuf>,
    pub source_paths: BTreeMap<std::path::PathBuf, std::path::PathBuf>,
}

pub struct LoweredRustGraph {
    /// In the same dependency-first order as the source units.
    pub units: Vec<(PublicInterface, RustGraphModule)>,
    pub requests: Vec<InstantiationRequest>,
    pub instances: BTreeMap<InstantiationKey, RustGraphModule>,
    pub(super) expansions: crate::ra_frontend::DeriveOutputs,
    pub(super) templates: BTreeMap<String, String>,
    pub(super) declared_layouts: TypeLayouts,
    pub(super) trait_facts: Vec<RustItemFact>,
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
    applications: RefCell<BTreeMap<String, (String, Vec<Argument>)>>,
    struct_const_parameters: RefCell<BTreeMap<String, Vec<(usize, ValueType)>>>,
    active_struct_bounds: RefCell<BTreeSet<String>>,
    methods: RefCell<BTreeMap<String, GenericMethod>>,
    instantiations: RefCell<Instantiations>,
    target: String,
    features: RefCell<BTreeMap<String, Vec<String>>>,
}

#[derive(Clone)]
struct GenericMethod {
    owner: String,
    receiver: Type,
    access: modules::Access,
    has_self: bool,
    impl_parameters: usize,
    pattern: Option<TypePattern>,
    trait_id: Option<String>,
}

#[derive(Default)]
struct Instantiations {
    worklist: MonomorphizationWorklist,
    arguments: BTreeMap<InstantiationKey, Vec<Argument>>,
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
    lower_rust_graph_configured(units, &BTreeMap::new(), target)
}

/// Lower in-memory sources using resolved provider aliases and target cfg.
pub fn lower_rust_graph_configured(
    units: &[RustGraphUnit<'_>],
    configurations: &BTreeMap<&str, RustConfiguration>,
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
        configuration: configurations.get(unit.name).unwrap_or(&configuration),
        path: unit.source_file,
        source: Some(unit.source),
        entry_point: true,
    });
    lower_graph(units, target).map_err(diagnostics)
}

/// Module and import resolution for a disk crate, before type or body lowering.
pub struct RustCrateInspection {
    /// Resolved module names relative to the crate root. The empty name is the root.
    pub modules: BTreeMap<String, PathBuf>,
    /// Distinct physical Rust module files read, including the root.
    pub files: BTreeSet<PathBuf>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Inspect active module declarations and imports with the same reader as the
/// build. Continue through independent declarations after errors. The supplied
/// dependency interfaces determine which external names can be resolved.
pub fn inspect_rust_crate(
    unit: &RustCrateSource<'_>,
    configuration: &RustConfiguration,
    target: &str,
    imports: &PublicInterface,
) -> RustCrateInspection {
    let macros = BTreeMap::new();
    let mut preprocess =
        preprocess::Preprocessor::new(configuration, target, unit.dependencies, &macros);
    let (tree, mut errors) = SourceTree::read_disk(
        unit.root,
        unit.dependencies,
        unit.entry_point,
        &mut preprocess,
        true,
    )
    .expect("module inspection records discovery errors");
    inspect_tree(unit, tree, &ExternalNames::from(imports), &mut errors, None)
}

/// Inspect the final crate in a dependency-first, configured source closure.
/// Uses the same local macro inputs as `inspect_rust_crate` so diagnostics
/// can be compared when only the name resolver's dependency inputs change.
pub fn inspect_rust_crate_closure(
    units: &[(RustCrateSource<'_>, RustConfiguration)],
    target: &str,
) -> Result<RustCrateInspection, Vec<Diagnostic>> {
    let Some((root, _)) = units.last() else {
        return Err(diagnostics(vec![unsupported_shape(
            "empty Rust closure",
            Span::call_site(),
        )]));
    };
    let macros = BTreeMap::new();
    let mut prepared = Vec::new();
    for (unit, configuration) in units {
        let mut preprocess =
            preprocess::Preprocessor::new(configuration, target, unit.dependencies, &macros);
        let (source, errors) = SourceTree::read_disk(
            unit.root,
            unit.dependencies,
            unit.entry_point,
            &mut preprocess,
            true,
        )
        .map_err(diagnostics)?;
        prepared.push((source, errors));
    }
    let resolution = resolve_source_trees(
        units
            .iter()
            .zip(&prepared)
            .map(|((unit, config), (source, _))| (unit.name, config, unit.dependencies, source)),
    )
    .map_err(diagnostics)?;
    let (tree, mut errors) = prepared.pop().unwrap();
    errors.extend(resolution.import_errors(root.name));
    Ok(inspect_tree(
        root,
        tree,
        &ExternalNames::default(),
        &mut errors,
        Some(&resolution),
    ))
}

fn inspect_tree(
    unit: &RustCrateSource<'_>,
    tree: SourceTree,
    imports: &ExternalNames,
    errors: &mut Vec<LoweringError>,
    resolution: Option<&modules::ResolvedCrates>,
) -> RustCrateInspection {
    let uses = tree.files.iter().flat_map(|module| {
        module.file.items.iter().filter_map(|item| match item {
            Item::Use(item) => Some((module.name.as_str(), item)),
            _ => None,
        })
    });
    let mut scopes = tree.scopes.as_deref().unwrap().clone();
    errors.extend(scopes.add_uses(unit.name, imports, uses.collect(), resolution));
    RustCrateInspection {
        modules: tree
            .files
            .into_iter()
            .map(|module| (module.name, module.path))
            .collect(),
        files: tree
            .source_files
            .keys()
            .filter_map(|path| path.canonicalize().ok())
            .collect(),
        diagnostics: diagnostics(std::mem::take(errors)),
    }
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

fn resolve_source_trees<'a>(
    sources: impl Iterator<
        Item = (
            &'a str,
            &'a RustConfiguration,
            &'a [(&'a str, &'a str)],
            &'a SourceTree,
        ),
    >,
) -> LoweringResult<modules::ResolvedCrates> {
    let sources: Vec<_> = sources.collect();
    let mut derives = BTreeMap::new();
    for (_, config, _, _) in &sources {
        for (key, kind) in config.derive_dependencies.values() {
            if derives
                .insert(key.as_str(), *kind)
                .is_some_and(|prev| prev != *kind)
            {
                return Err(vec![unsupported_shape(
                    format!("conflicting native derive providers for '{key}'"),
                    Span::call_site(),
                )]);
            }
        }
    }
    let texts: Vec<_> = sources
        .iter()
        .map(|(_, _, _, source)| source.resolver_source())
        .collect();
    let inputs: Vec<_> = sources
        .iter()
        .zip(&texts)
        .map(
            |((name, config, aliases, _), text)| crate::ra_frontend::CrateInput {
                key: name,
                name,
                edition: &config.edition,
                root: "lib.rs",
                files: BTreeMap::from([("lib.rs", text.as_str())]),
                dependencies: aliases
                    .iter()
                    .copied()
                    .chain(
                        config
                            .derive_dependencies
                            .iter()
                            .map(|(alias, (key, _))| (alias.as_str(), key.as_str())),
                    )
                    .collect(),
            },
        )
        .chain(derives.iter().map(|(&key, &kind)| kind.source(key)))
        .collect();
    modules::ResolvedCrates::new(&inputs, &derives)
}

fn lower_graph<'a>(
    units: impl Iterator<Item = GraphInput<'a>>,
    target: &str,
) -> LoweringResult<LoweredRustGraph> {
    let graph = &GenericGraph::for_target(target);
    let mut modules: Vec<(PublicInterface, RustGraphModule)> = Vec::new();
    let mut templates = BTreeMap::new();
    let definition_scopes = std::rc::Rc::new(RefCell::new(BTreeMap::new()));
    let mut positions = BTreeMap::new();
    let mut exported_macros = BTreeMap::new();
    let mut prepared = Vec::new();
    for unit in units {
        let name = unit.name;
        if name.is_empty() || name.contains("::") || positions.contains_key(name) {
            return Err(vec![unsupported_shape(
                format!("invalid or duplicate unit '{name}'"),
                Span::call_site(),
            )]);
        }
        for (_, dependency) in &unit.aliases {
            if !positions.contains_key(dependency) {
                return Err(vec![unsupported_shape(
                    format!("dependency '{dependency}' must precede '{name}'"),
                    Span::call_site(),
                )]);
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
                if file
                    .items
                    .iter()
                    .any(|item| matches!(item, Item::Mod(module) if module.content.is_some()))
                {
                    let mut tree =
                        SourceTree::flat_inline(unit.path, file, &unit.aliases, &mut preprocess)?;
                    // In-memory units have no manifest target. Give a declared
                    // root main its existing entry symbol without requiring one.
                    tree.entry_point = tree.files.iter().any(|module| {
                        module.name.is_empty() && module.file.items.iter().any(
                            |item| matches!(item, Item::Fn(function) if function.sig.ident == "main"),
                        )
                    });
                    tree
                } else {
                    SourceTree::flat(unit.path, file, &mut preprocess)?
                }
            }
            None => SourceTree::read(unit.path, &unit.aliases, unit.entry_point, &mut preprocess)?,
        };
        let included_files = preprocess.included_files();
        let include_paths = preprocess.include_paths().clone();
        graph.features.borrow_mut().insert(
            name.into(),
            unit.configuration.features.iter().cloned().collect(),
        );
        let macros = preprocess.exports;
        exported_macros.insert(name.to_owned(), macros);
        positions.insert(name, prepared.len());
        prepared.push((unit, source, included_files, include_paths));
    }
    if prepared.is_empty() {
        return Ok(LoweredRustGraph {
            units: modules,
            requests: Vec::new(),
            instances: BTreeMap::new(),
            expansions: BTreeMap::new(),
            templates: BTreeMap::new(),
            declared_layouts: TypeLayouts::default(),
            trait_facts: Vec::new(),
        });
    }
    let (resolution, expansions) =
        resolve_source_trees(prepared.iter().map(|(unit, source, ..)| {
            (
                unit.name,
                unit.configuration,
                unit.aliases.as_slice(),
                source,
            )
        }))?
        .into_lowering();
    for (unit, mut source, included_files, include_paths) in prepared {
        let name = unit.name;
        if let Some(error) = resolution.import_errors(name).next() {
            return Err(vec![error]);
        }
        let outputs = expansions.get(name).map(Vec::as_slice).unwrap_or_default();
        derives::apply_native_expansions(name, &mut source, &resolution, outputs)?;
        source.resolution = Some(resolution.clone());
        let dependencies = unit.aliases.iter().map(|(_, owner)| *owner);
        let mut imports = PublicInterface::default();
        let mut names = RustDependencyNames::default();
        for dependency in dependencies.into_iter().collect::<BTreeSet<_>>() {
            let index = positions[dependency];
            let (interface, _): &(PublicInterface, _) = &modules[index];
            names.add_dependency(dependency, interface);
            imports.functions.extend(interface.functions.clone());
            imports
                .unsafe_functions
                .extend(interface.unsafe_functions.clone());
            imports
                .foreign_functions
                .extend(interface.foreign_functions.clone());
            imports.methods.extend(interface.methods.clone());
            imports.exports.extend(interface.exports.clone());
            imports
                .value_exports
                .extend(interface.value_exports.clone());
            imports
                .ambiguous_type_exports
                .extend(interface.ambiguous_type_exports.clone());
            imports
                .ambiguous_value_exports
                .extend(interface.ambiguous_value_exports.clone());
            imports
                .exported_modules
                .extend(interface.exported_modules.clone());
            imports.constructors.extend(interface.constructors.clone());
            imports.constants.extend(interface.constants.clone());
            imports.statics.extend(interface.statics.clone());
            imports.aliases.extend(interface.aliases.clone());
            imports.traits.extend(interface.traits.clone());
            for (id, impls) in &interface.generic_trait_impls {
                imports
                    .generic_trait_impls
                    .entry(id.clone())
                    .or_default()
                    .extend(impls.clone());
            }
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
        module.absent_modules = source.absent_modules;
        module.source_paths = source.source_paths;
        module.source_paths.extend(include_paths);
        for (id, template) in owner.templates {
            let location = owner.locations[&id].clone();
            templates.insert(owned_name(name, &id), (name, location, template));
        }
        modules.push((lowered.interface, module));
    }

    let mut instances = BTreeMap::new();
    loop {
        let Some(request) = graph.instantiations.borrow_mut().worklist.pop_pending() else {
            break;
        };
        let key = request.key;
        let (scope, location, template) = &templates[&key.declaration_id];
        let mut names = definition_scopes.borrow()[*scope].clone();
        names.module.clone_from(&location.module);
        let mut function = template.clone();
        let arguments = {
            let mut state = graph.instantiations.borrow_mut();
            state.current = Some(key.clone());
            state.arguments[&key].clone()
        };
        let parameters = self::parameters(&function.sig.generics)?;
        let schemes = graph.functions.borrow();
        let bounds = &schemes[&key.declaration_id].bounds;
        for (name, index) in parameters {
            match &arguments[index] {
                Argument::Type(ty) => {
                    names
                        .type_bounds
                        .insert(name.clone(), bounds.get(index).cloned().unwrap_or_default());
                    names.type_args.insert(name, ty.clone());
                }
                Argument::Const(value) => {
                    names.const_args.insert(name, value.constant());
                }
            }
        }
        drop(schemes);
        if let Some(method) = graph.methods.borrow().get(&key.declaration_id).cloned() {
            let receiver = lower_type(&method.receiver, &names)?;
            names = names.with_receiver(receiver, method.trait_id.as_deref());
        }
        function.sig.generics = syn::Generics::default();
        let (params, signature) = lower_fn_signature(&function, &names)?;
        let symbol = instance_symbol(&key);
        let mut signatures = (*names.defined_signatures).clone();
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
    let declared_layouts = std::mem::take(&mut *graph.layouts.borrow_mut());
    Ok(LoweredRustGraph {
        units: modules,
        requests,
        instances,
        expansions,
        templates: templates
            .into_iter()
            .map(|(id, (_, _, template))| {
                (id, quote::ToTokens::into_token_stream(template).to_string())
            })
            .collect(),
        declared_layouts,
        trait_facts: graph
            .traits
            .item_facts()
            .map_err(|error| vec![unsupported_shape(error.to_string(), Span::call_site())])?,
    })
}

/// A native module depends on the ABI it actually consumes. Provenance stays
/// on its IR, and the concrete owner carries only its own function body.
fn project_module(
    mut program: Program,
    signatures: &BTreeMap<String, FnSignature>,
) -> LoweringResult<RustGraphModule> {
    let (imports, layouts) = project_inputs(
        program.functions.values(),
        |id| program.functions.contains_key(id),
        signatures,
        &program.layouts,
    )
    .map_err(|error| vec![unsupported_shape(error, Span::call_site())])?;
    program.layouts = layouts;
    crate::validate::validate_module(&program, &imports)
        .map_err(|error| vec![unsupported_shape(error.to_string(), Span::call_site())])?;
    Ok(RustGraphModule {
        program,
        imports,
        included_files: BTreeMap::new(),
        source_files: BTreeMap::new(),
        absent_modules: BTreeSet::new(),
        source_paths: BTreeMap::new(),
    })
}

pub(super) fn project_inputs<'a>(
    functions: impl Iterator<Item = &'a FnFact>,
    owns: impl Fn(&str) -> bool,
    signatures: &BTreeMap<String, FnSignature>,
    available: &TypeLayouts,
) -> Result<(BTreeMap<String, FnSignature>, TypeLayouts), String> {
    let mut callees = BTreeSet::new();
    let mut types = Vec::new();
    for fact in functions {
        types.extend(fact.signature().types().cloned());
        fact.body.walk_exprs(&mut |expr| match expr {
            Expr::Call(FnId(id), _, _) | Expr::Try(_, Some(FnId(id)), _) if !owns(id) => {
                callees.insert(id.clone());
            }
            Expr::Struct(id, ..) => types.push(ValueType::Struct(id.clone())),
            Expr::Variant(id, ..) => types.push(ValueType::Enum(id.clone())),
            Expr::PreludeVariant(ty, ..) | Expr::Loop { result: ty, .. } | Expr::Cast(_, ty, _) => {
                types.push(ty.clone())
            }
            Expr::Collection(CollectionOp::Array(ty) | CollectionOp::VecNew(ty), ..) => {
                types.push(ty.clone());
            }
            Expr::Collection(CollectionOp::StaticRef(_, value), ..) => types.push(value.ty()),
            Expr::Collection(CollectionOp::Library(crate::types::LibraryOp::Io(op)), ..) => {
                types.extend(op.layout_type());
            }
            Expr::Collection(
                CollectionOp::Library(crate::types::LibraryOp::ForeignCall(function)),
                _,
                _,
            ) => {
                types.extend(function.signature.types().cloned());
            }
            Expr::Collection(
                CollectionOp::Library(
                    crate::types::LibraryOp::Pointer(
                        crate::types::PointerOp::Null(ty)
                        | crate::types::PointerOp::Data { element: ty, .. },
                    )
                    | crate::types::LibraryOp::TableNew(ty)
                    | crate::types::LibraryOp::Lock(_, ty)
                    | crate::types::LibraryOp::Cell(crate::types::CellOp::AsPtr(ty))
                    | crate::types::LibraryOp::Trap(ty),
                ),
                _,
                _,
            ) => {
                types.push(ty.clone());
            }
            Expr::Collection(
                CollectionOp::Library(crate::types::LibraryOp::DynUpcast { methods, .. }),
                _,
                _,
            ) => {
                for FnId(id) in methods {
                    if !owns(id) {
                        callees.insert(id.clone());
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
    let imports = callees
        .into_iter()
        .map(|id| {
            let signature = signatures
                .get(&id)
                .ok_or_else(|| format!("unresolved ABI for '{id}'"))?;
            Ok((id, signature.clone()))
        })
        .collect::<Result<BTreeMap<_, _>, String>>()?;
    types.extend(imports.values().flat_map(FnSignature::types).cloned());
    let mut layouts = TypeLayouts::default();
    for ty in types {
        layouts.include(&ty, available)?;
    }
    Ok((imports, layouts))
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
        let (ident, attrs, has_default) = match param {
            syn::GenericParam::Type(param) => (&param.ident, &param.attrs, param.default.is_some()),
            syn::GenericParam::Const(param) => {
                (&param.ident, &param.attrs, param.default.is_some())
            }
            syn::GenericParam::Lifetime(_) => {
                return Err(vec![unsupported(
                    "generic lifetime parameter",
                    param.span(),
                )])
            }
        };
        let mut errors = Vec::new();
        reject_unsupported_attrs(attrs, &mut errors);
        if !errors.is_empty() {
            return Err(errors);
        }
        if has_default {
            return Err(vec![unsupported("generic default arguments", param.span())]);
        }
        if params.insert(ident.to_string(), index).is_some() {
            return Err(vec![unsupported_shape(
                "duplicate generic parameter",
                param.span(),
            )]);
        }
    }
    Ok(params)
}

pub(super) fn const_parameters(
    generics: &syn::Generics,
    names: &Names,
) -> LoweringResult<BTreeMap<String, (usize, ValueType)>> {
    generics
        .params
        .iter()
        .enumerate()
        .filter_map(|(index, param)| {
            let syn::GenericParam::Const(param) = param else {
                return None;
            };
            Some((|| {
                let ty = lower_type(&param.ty, names)?;
                if !ty.is_integer() && !matches!(ty, ValueType::Bool | ValueType::Char) {
                    return Err(vec![unsupported(
                        "const generic parameter type",
                        param.ty.span(),
                    )]);
                }
                Ok((param.ident.to_string(), (index, ty)))
            })())
        })
        .collect()
}

pub(super) fn by_index(params: &BTreeMap<String, (usize, ValueType)>) -> Vec<(usize, ValueType)> {
    let mut parameters = params.values().cloned().collect::<Vec<_>>();
    parameters.sort_by_key(|(index, _)| *index);
    parameters
}

fn parameter_type(parameters: &[(usize, ValueType)], index: usize) -> Option<&ValueType> {
    parameters
        .iter()
        .find_map(|(position, ty)| (*position == index).then_some(ty))
}

/// Only the final segment carries an application for a free function or type.
pub(super) fn split_path(
    path: &syn::Path,
) -> LoweringResult<(String, Option<Vec<&syn::GenericArgument>>)> {
    let mut base = path.clone();
    base.segments.last_mut().unwrap().arguments = syn::PathArguments::None;
    let args = match &path.segments.last().unwrap().arguments {
        syn::PathArguments::None => None,
        syn::PathArguments::AngleBracketed(args) => Some(args.args.iter().collect()),
        other => {
            return Err(vec![unsupported(
                "expected angle-bracketed generic arguments",
                other.span(),
            )])
        }
    };
    Ok((path_name(&base)?, args))
}

fn const_syntax(arg: &syn::GenericArgument) -> LoweringResult<Cow<'_, SynExpr>> {
    match arg {
        syn::GenericArgument::Const(expr) => Ok(Cow::Borrowed(expr)),
        // syn follows Rust's ambiguous grammar for an unbraced identifier.
        syn::GenericArgument::Type(Type::Path(path)) if path.qself.is_none() => {
            Ok(Cow::Owned(SynExpr::Path(syn::ExprPath {
                attrs: vec![],
                qself: None,
                path: path.path.clone(),
            })))
        }
        _ => Err(vec![unsupported(
            "expected a const generic argument",
            arg.span(),
        )]),
    }
}

fn scalar(expr: &SynExpr, names: &Names, ty: &ValueType) -> LoweringResult<ConstScalar> {
    let value = declarations::evaluate(expr, names, Some(ty))?;
    declarations::require_type(&value, ty, expr.span())?;
    ConstScalar::from_constant(value)
        .ok_or_else(|| vec![unsupported("const generic value", expr.span())])
}

fn const_pattern(expr: &SynExpr, names: &Names, ty: &ValueType) -> LoweringResult<TypePattern> {
    let direct = match expr {
        SynExpr::Block(block) if block.label.is_none() => match block.block.stmts.as_slice() {
            [SynStmt::Expr(expr, None)] => expr,
            _ => expr,
        },
        SynExpr::Paren(paren) => &*paren.expr,
        _ => expr,
    };
    if let SynExpr::Path(path) = direct {
        if let Some((index, parameter_ty)) = path
            .path
            .get_ident()
            .and_then(|name| names.const_parameters.get(&name.to_string()))
        {
            if parameter_ty != ty {
                return Err(vec![unsupported_shape(
                    format!("const parameter has type {parameter_ty:?}, expected {ty:?}"),
                    expr.span(),
                )]);
            }
            return Ok(TypePattern::Parameter(*index));
        }
    }
    scalar(expr, names, ty).map(TypePattern::Const)
}

fn type_syntax(arg: &syn::GenericArgument) -> LoweringResult<&Type> {
    match arg {
        syn::GenericArgument::Type(ty) => Ok(ty),
        _ => Err(vec![unsupported("expected a type argument", arg.span())]),
    }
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
    if let Some(segment) = lexical_type_segment(ty) {
        let name = segment.ident.to_string();
        if let Some(index) = params.get(&name) {
            if !segment.arguments.is_empty() {
                return Err(vec![unsupported(
                    "arguments on a generic type parameter",
                    segment.span(),
                )]);
            }
            if names.const_parameters.contains_key(&name) {
                return Err(vec![unsupported(
                    "const parameter in type position",
                    ty.span(),
                )]);
            }
            return Ok(TypePattern::Parameter(*index));
        }
        if name == "Self" && segment.arguments.is_empty() {
            if let Some(receiver) = &names.symbolic_self {
                return Ok(receiver.clone());
            }
        }
    }
    if let Type::Reference(reference) = ty {
        if reference.lifetime.is_none()
            && lexical_type_segment(&reference.elem)
                .is_some_and(|segment| params.contains_key(&segment.ident.to_string()))
        {
            return Ok(TypePattern::Ref(
                Box::new(pattern(&reference.elem, names, params)?),
                reference.mutability.is_some(),
            ));
        }
    }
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
    if let Type::Array(array) = ty {
        let inner = Box::new(pattern(&array.elem, names, params)?);
        let length = const_pattern(&array.len, names, &ValueType::Usize)?;
        return match length {
            TypePattern::Const(value) => Ok(TypePattern::Array(
                inner,
                value.length().ok_or_else(|| {
                    vec![unsupported_shape(
                        "array length exceeds host size",
                        array.len.span(),
                    )]
                })?,
            )),
            pattern => Ok(TypePattern::ConstArray(inner, Box::new(pattern))),
        };
    }
    if let Type::Ptr(pointer) = ty {
        return Ok(TypePattern::RawPtr(
            Box::new(pattern(&pointer.elem, names, params)?),
            pointer.mutability.is_some(),
        ));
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
                    .enumerate()
                    .map(|(index, arg)| {
                        let ty = names.graph.and_then(|graph| {
                            parameter_type(graph.struct_const_parameters.borrow().get(id)?, index)
                                .cloned()
                        });
                        if let Some(ty) = ty {
                            const_pattern(const_syntax(arg)?.as_ref(), names, &ty)
                        } else {
                            pattern(type_syntax(arg)?, names, params)
                        }
                    })
                    .collect::<Result<_, _>>()?;
                return Ok(TypePattern::Struct(id.clone(), args));
            }
        }
    }
    lower_type(ty, names).map(TypePattern::Concrete)
}

impl GenericGraph {
    pub(super) fn for_target(target: &str) -> Self {
        Self {
            target: target.into(),
            ..Self::default()
        }
    }

    pub(super) fn has_pending_instance(&self) -> bool {
        !self.instantiations.borrow().arguments.is_empty()
    }
    pub(super) fn collect_impl(
        &self,
        names: &Names,
        item: &syn::ItemImpl,
        location: &Location,
        functions: &mut BTreeMap<String, ItemFn>,
        locations: &mut BTreeMap<String, Location>,
        interface: &mut PublicInterface,
    ) -> LoweringResult<()> {
        let mut errors = Vec::new();
        reject_unsupported_attrs(&item.attrs, &mut errors);
        if !errors.is_empty() {
            return Err(errors);
        }
        if item.unsafety.is_some() || item.defaultness.is_some() {
            return Err(vec![unsupported(
                "unsafe or specialized generic impl",
                item.span(),
            )]);
        }
        let trait_default = derives::explicit_default(names, item)?;
        if let Some((negation, path, _)) = &item.trait_ {
            if negation.is_some() {
                return Err(vec![unsupported(
                    "negative generic trait impl",
                    item.span(),
                )]);
            }
            if trait_default.is_none() {
                let (trait_id, scheme, members) = self
                    .traits
                    .declare_generic_impl(names, path, item, interface)?;
                for (member, function) in members {
                    let id = &scheme.methods[&member];
                    let key = names.local_key(id).to_owned();
                    let has_self = function.sig.receiver().is_some();
                    functions.insert(key.clone(), function);
                    locations.insert(key, location.clone());
                    self.methods.borrow_mut().insert(
                        id.clone(),
                        GenericMethod {
                            owner: names.unit.clone(),
                            receiver: (*item.self_ty).clone(),
                            access: modules::Access::Public,
                            has_self,
                            impl_parameters: scheme.parameters,
                            pattern: Some(scheme.receiver.clone()),
                            trait_id: Some(trait_id.clone()),
                        },
                    );
                }
                return Ok(());
            }
        }
        let Type::Path(receiver) = item.self_ty.as_ref() else {
            return Err(vec![unsupported(
                "generic impl receiver",
                item.self_ty.span(),
            )]);
        };
        let (base, _) = split_path(&receiver.path)?;
        let resolved = names.scoped_path(&base, receiver.span())?;
        let owner = names
            .resolve(&names.generic_types, &resolved, receiver.span())?
            .filter(|id| names.generic_types.get(names.local_key(id)) == Some(*id))
            .ok_or_else(|| {
                vec![unsupported(
                    "generic impl requires a local generic struct",
                    receiver.span(),
                )]
            })?;
        for member in &item.items {
            let syn::ImplItem::Fn(method) = member else {
                return Err(vec![unsupported(
                    "non-method member of a generic impl",
                    member.span(),
                )]);
            };
            if method.defaultness.is_some() {
                return Err(vec![unsupported(
                    "default method of a generic impl",
                    member.span(),
                )]);
            }
            let mut function = trait_default
                .clone()
                .unwrap_or_else(|| traits::impl_function(method));
            let member_generics = std::mem::take(&mut function.sig.generics);
            function.sig.generics = item.generics.clone();
            function.sig.generics.params.extend(member_generics.params);
            if let Some(clause) = member_generics.where_clause {
                function
                    .sig
                    .generics
                    .make_where_clause()
                    .predicates
                    .extend(clause.predicates);
            }
            let id = format!("{owner}::{}", function.sig.ident);
            let key = names.local_key(&id).to_owned();
            let access = modules::access(&function.vis, &location.module)?;
            if functions.insert(key.clone(), function).is_some() {
                return Err(vec![unsupported_shape(
                    format!("duplicate generic method '{id}'"),
                    method.span(),
                )]);
            }
            locations.insert(key, location.clone());
            self.methods.borrow_mut().insert(
                id,
                GenericMethod {
                    owner: owner.clone(),
                    receiver: (*item.self_ty).clone(),
                    access,
                    has_self: method.sig.receiver().is_some(),
                    impl_parameters: item.generics.params.len(),
                    pattern: None,
                    trait_id: None,
                },
            );
        }
        Ok(())
    }

    pub(super) fn declare_structs(
        &self,
        names: &Names,
        structs: &BTreeMap<String, &syn::ItemStruct>,
        ordinary_types: &BTreeMap<String, Vec<TypeItem>>,
        locations: &BTreeMap<String, Location>,
        interface: &mut PublicInterface,
    ) -> LoweringResult<()> {
        let mut names = names.clone();
        for (name, item) in structs {
            names.module.clone_from(&locations[name].module);
            let consts = const_parameters(&item.generics, &names)?;
            self.struct_const_parameters
                .borrow_mut()
                .insert(names.generic_types[name].clone(), by_index(&consts));
        }
        for (name, item) in structs {
            names.module.clone_from(&locations[name].module);
            if ordinary_types.contains_key(name) {
                return Err(vec![unsupported_shape(
                    format!("duplicate type '{name}'"),
                    item.span(),
                )]);
            }
            let params = parameters(&item.generics)?;
            names.const_parameters = const_parameters(&item.generics, &names)?;
            let (bounds, associated_bounds) = traits::bounds(&item.generics, &mut names, &params)?;
            let derives = derives::declarations(&item.attrs)?;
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
                const_parameters: by_index(&names.const_parameters),
                public: names.published(name, &item.vis),
                bounds,
                associated_bounds,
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
        Ok(())
    }

    pub(super) fn declare_functions(
        &self,
        names: &Names,
        functions: &BTreeMap<String, ItemFn>,
        ordinary_functions: &BTreeMap<String, ItemFn>,
        locations: &BTreeMap<String, Location>,
        interface: &mut PublicInterface,
    ) -> LoweringResult<()> {
        let mut names = names.clone();
        for (name, item) in functions {
            names.module.clone_from(&locations[name].module);
            let params = parameters(&item.sig.generics)?;
            names.const_parameters = const_parameters(&item.sig.generics, &names)?;
            let id = names.generic_functions[name].clone();
            names.type_bounds.clear();
            names.symbolic_self = None;
            let trait_id = self
                .methods
                .borrow()
                .get(&id)
                .and_then(|method| method.trait_id.clone());
            names.symbolic_self = if let Some(method) = self.methods.borrow_mut().get_mut(&id) {
                if method.pattern.is_none() {
                    method.pattern = Some(pattern(&method.receiver, &names, &params)?);
                }
                method.pattern.clone()
            } else {
                None
            };
            let (bounds, associated_bounds) =
                traits::bounds(&item.sig.generics, &mut names, &params)?;
            if let Some(trait_id) = &trait_id {
                names
                    .type_bounds
                    .insert("Self".into(), BTreeSet::from([trait_id.clone()]));
            }
            if name == "main" || ordinary_functions.contains_key(name) {
                return Err(vec![unsupported_shape(
                    format!("invalid generic declaration '{name}'"),
                    item.span(),
                )]);
            }
            check_fn_shape(item)?;
            let inputs = item
                .sig
                .inputs
                .iter()
                .map(|arg| match arg {
                    FnArg::Typed(arg) => {
                        binding_name(&arg.pat)?;
                        pattern(&arg.ty, &names, &params)
                    }
                    FnArg::Receiver(arg)
                        if names.symbolic_self.is_some() && arg.colon_token.is_none() =>
                    {
                        pattern(&arg.ty, &names, &params)
                    }
                    _ => Err(vec![unsupported("generic receiver", arg.span())]),
                })
                .collect::<Result<_, _>>()?;
            let result = match &item.sig.output {
                ReturnType::Default => TypePattern::Concrete(ValueType::Unit),
                ReturnType::Type(_, ty) => pattern(ty, &names, &params)?,
            };
            if item.sig.ident == derives::DEFAULT_METHOD
                && names
                    .symbolic_self
                    .as_ref()
                    .is_some_and(|receiver| receiver != &result)
            {
                return Err(vec![unsupported_shape(
                    "Default implementation returns a different type",
                    item.sig.output.span(),
                )]);
            }
            let mut signature = GenericFunctionSignature {
                parameters: params.len(),
                unsafe_call: item.sig.unsafety.is_some(),
                const_parameters: by_index(&names.const_parameters),
                bounds,
                associated_bounds,
                inputs,
                result,
            };
            if let Some(trait_id) = trait_id {
                self.traits.verify_generic_method(
                    &trait_id,
                    &id,
                    &item.sig.ident.to_string(),
                    &mut signature,
                    item.span(),
                )?;
            }
            let methods = self.methods.borrow();
            let public = if let Some(method) = methods.get(&id) {
                if let Some(trait_id) = &method.trait_id {
                    interface
                        .generic_trait_impls
                        .get(trait_id)
                        .is_some_and(|impls| {
                            impls
                                .values()
                                .any(|scheme| scheme.methods.values().any(|symbol| symbol == &id))
                        })
                } else {
                    item.sig.ident == derives::DEFAULT_METHOD
                        && names.exposed.contains(&method.owner)
                }
            } else {
                names.published(name, &item.vis)
            };
            if public {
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
                | TypePattern::ConstArray(inner, _)
                | TypePattern::RawPtr(inner, _)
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
                TypePattern::Parameter(_) | TypePattern::Const(_) => {}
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
            .chain(interface.generic_trait_impls.values().flat_map(|impls| {
                impls.values().flat_map(|scheme| {
                    std::iter::once(&scheme.receiver)
                        .chain(scheme.associated_types.values())
                        .chain(scheme.associated_bounds.iter().map(|bound| &bound.expected))
                })
            }))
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
            .chain(interface.generic_structs.values().flat_map(|scheme| {
                scheme
                    .fields
                    .iter()
                    .map(|(_, ty, _)| ty)
                    .chain(scheme.associated_bounds.iter().map(|bound| &bound.expected))
            }))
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
        params: &[Option<Argument>],
        span: Span,
        expanding: &mut Vec<String>,
    ) -> LoweringResult<Option<ValueType>> {
        match pattern {
            TypePattern::Parameter(index) => match params.get(*index).cloned().flatten() {
                Some(Argument::Type(ty)) => Ok(Some(ty)),
                None => Ok(None),
                Some(Argument::Const(_)) => {
                    Err(vec![unsupported("const argument in type position", span)])
                }
            },
            TypePattern::Const(_) => {
                Err(vec![unsupported("const argument in type position", span)])
            }
            TypePattern::ConstArray(inner, length) => {
                let Some(Argument::Const(length)) =
                    self.apply_argument(length, params, span, expanding)?
                else {
                    return Ok(None);
                };
                let length = length
                    .length()
                    .ok_or_else(|| vec![unsupported_shape("array length must fit usize", span)])?;
                Ok(self
                    .apply(inner, params, span, expanding)?
                    .map(|ty| ValueType::Array(Box::new(ty), length)))
            }
            TypePattern::RawPtr(inner, mutable) => Ok(self
                .apply(inner, params, span, expanding)?
                .map(|ty| ValueType::RawPtr(Box::new(ty), *mutable))),
            TypePattern::Projection {
                receiver,
                trait_id,
                item,
            } => self
                .apply(receiver, params, span, expanding)?
                .map(|ty| self.traits.project(self, &ty, trait_id, item, span))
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
            TypePattern::Struct(id, args) => {
                let args = args
                    .iter()
                    .map(|arg| self.apply_argument(arg, params, span, expanding))
                    .collect::<Result<Option<Vec<_>>, _>>()?;
                args.map(|args| self.structure(id, &args, span, expanding))
                    .transpose()
            }
            TypePattern::Tuple(args) => {
                let types = args
                    .iter()
                    .map(|arg| self.apply(arg, params, span, expanding))
                    .collect::<Result<Option<Vec<_>>, _>>()?;
                Ok(types.map(ValueType::Tuple))
            }
        }
    }

    fn array_element_hint(
        &self,
        pattern: &TypePattern,
        params: &[Option<Argument>],
        span: Span,
    ) -> LoweringResult<Option<ValueType>> {
        match pattern {
            TypePattern::Ref(inner, mutable) => Ok(self
                .array_element_hint(inner, params, span)?
                .map(|ty| ValueType::reference(ty, *mutable))),
            TypePattern::ConstArray(inner, _) => Ok(self
                .apply(inner, params, span, &mut Vec::new())?
                .map(|ty| ValueType::Array(Box::new(ty), 0))),
            _ => Ok(None),
        }
    }

    fn apply_argument(
        &self,
        pattern: &TypePattern,
        params: &[Option<Argument>],
        span: Span,
        expanding: &mut Vec<String>,
    ) -> LoweringResult<Option<Argument>> {
        match pattern {
            TypePattern::Parameter(index) => Ok(params[*index].clone()),
            TypePattern::Const(value) => Ok(Some(Argument::Const(value.clone()))),
            _ => Ok(self
                .apply(pattern, params, span, expanding)?
                .map(Argument::Type)),
        }
    }

    fn structure(
        &self,
        id: &str,
        args: &[Argument],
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
            args.iter()
                .map(Argument::identity)
                .collect::<Vec<_>>()
                .join(",")
        );
        if !self.layouts.borrow().structs.contains_key(&name) {
            if expanding.iter().any(|parent| parent == id) {
                return Err(vec![unsupported_shape(
                    format!("recursive generic struct '{id}'"),
                    span,
                )]);
            }
            expanding.push(id.into());
            {
                let mut active = self.active_struct_bounds.borrow_mut();
                if active.len() >= 64 || !active.insert(name.clone()) {
                    return Err(vec![unsupported_shape(
                        format!("recursive generic struct bounds for '{name}'"),
                        span,
                    )]);
                }
            }
            let obligations = self.check_parameter_bounds(
                &signature.const_parameters,
                &signature.bounds,
                &signature.associated_bounds,
                args,
                span,
            );
            self.active_struct_bounds.borrow_mut().remove(&name);
            obligations?;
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

    pub(super) fn infer(
        &self,
        pattern: &TypePattern,
        actual: &ValueType,
        params: &mut [Option<Argument>],
        span: Span,
    ) -> LoweringResult<()> {
        match (pattern, actual) {
            (TypePattern::Parameter(index), actual) => {
                infer_argument(&mut params[*index], Argument::Type(actual.clone()), span)?;
            }
            (TypePattern::ConstArray(inner, length), ValueType::Array(actual, n)) => {
                let value = ConstScalar::Integer(IntWidth::Usize, *n as u64, 0);
                self.infer_const(length, &value, params, span)?;
                self.infer(inner, actual, params, span)?;
            }
            (TypePattern::RawPtr(inner, mutable), ValueType::RawPtr(actual, writable))
                if mutable == writable =>
            {
                self.infer(inner, actual, params, span)?;
            }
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
                let types = types.clone();
                drop(applications);
                for (pattern, actual) in patterns.iter().zip(types) {
                    match actual {
                        Argument::Type(ty) => self.infer(pattern, &ty, params, span)?,
                        Argument::Const(value) => {
                            self.infer_const(pattern, &value, params, span)?
                        }
                    }
                }
            }
            _ => return Err(type_mismatch(pattern, actual, span)),
        }
        Ok(())
    }

    fn infer_const(
        &self,
        pattern: &TypePattern,
        value: &ConstScalar,
        params: &mut [Option<Argument>],
        span: Span,
    ) -> LoweringResult<()> {
        match pattern {
            TypePattern::Parameter(index) => {
                infer_argument(&mut params[*index], Argument::Const(value.clone()), span)
            }
            TypePattern::Const(expected) if expected == value => Ok(()),
            _ => Err(vec![unsupported_shape(
                format!(
                    "const argument {} does not match the declared value",
                    value.identity()
                ),
                span,
            )]),
        }
    }

    fn check_arguments(
        &self,
        signature: &GenericFunctionSignature,
        arguments: &[Argument],
        span: Span,
    ) -> LoweringResult<()> {
        self.check_parameter_bounds(
            &signature.const_parameters,
            &signature.bounds,
            &signature.associated_bounds,
            arguments,
            span,
        )
    }

    pub(super) fn check_parameter_bounds(
        &self,
        const_parameters: &[(usize, ValueType)],
        bounds: &[BTreeSet<String>],
        associated_bounds: &[crate::types::AssociatedTypeBound],
        arguments: &[Argument],
        span: Span,
    ) -> LoweringResult<()> {
        for (index, argument) in arguments.iter().enumerate() {
            if let Argument::Const(value) = argument {
                if parameter_type(const_parameters, index) == Some(&value.constant().ty()) {
                    continue;
                }
                return Err(vec![unsupported_shape(
                    "inferred const argument has the wrong type",
                    span,
                )]);
            }
            let Argument::Type(ty) = argument else {
                unreachable!()
            };
            if parameter_type(const_parameters, index).is_some() {
                return Err(vec![unsupported_shape(
                    "expected an inferred const argument",
                    span,
                )]);
            }
            let mut user_bounds = BTreeSet::new();
            for bound in bounds.get(index).into_iter().flatten() {
                if let Some(capability) = library::bound(bound) {
                    if !self.supports(ty, capability, span) {
                        return Err(vec![unsupported_shape(
                            format!("type {ty:?} does not implement {capability:?}"),
                            span,
                        )]);
                    }
                } else {
                    user_bounds.insert(bound.clone());
                }
            }
            self.traits.check_bounds(self, ty, &user_bounds, span)?;
        }
        for bound in associated_bounds {
            let Argument::Type(ty) = &arguments[bound.parameter] else {
                return Err(vec![unsupported("trait bound on a const parameter", span)]);
            };
            let actual = self
                .traits
                .project(self, ty, &bound.trait_id, &bound.item, span)?;
            let known = arguments.iter().cloned().map(Some).collect::<Vec<_>>();
            let expected = self
                .apply(&bound.expected, &known, span, &mut Vec::new())?
                .unwrap();
            if actual != expected {
                return Err(vec![unsupported_shape(
                    format!("associated type mismatch for '{}::{}': expected {expected:?}, found {actual:?}", bound.trait_id, bound.item), span,
                )]);
            }
        }
        Ok(())
    }

    pub(super) fn supports(
        &self,
        ty: &ValueType,
        capability: crate::types::BuiltinTrait,
        span: Span,
    ) -> bool {
        use crate::types::BuiltinTrait::Default;
        if capability != Default {
            return self.layouts.borrow().supports(ty, capability);
        }
        match ty {
            ValueType::Array(inner, _) | ValueType::Boxed(inner) => {
                self.supports(inner, Default, span)
            }
            ValueType::Tuple(fields) => fields.iter().all(|ty| self.supports(ty, Default, span)),
            _ => {
                let Some((owner, _)) = ty
                    .named()
                    .and_then(|id| self.applications.borrow().get(id).cloned())
                else {
                    return self.layouts.borrow().supports(ty, Default);
                };
                let id = format!("{owner}::{}", derives::DEFAULT_METHOD);
                let Some(method) = self.methods.borrow().get(&id).cloned() else {
                    return false;
                };
                let signature = self.functions.borrow()[&id].clone();
                let mut args = vec![None; signature.parameters];
                self.infer(method.pattern.as_ref().unwrap(), ty, &mut args, span)
                    .is_ok()
                    && finish_args(args, &id, span)
                        .is_ok_and(|args| self.check_arguments(&signature, &args, span).is_ok())
            }
        }
    }

    pub(super) fn request(
        &self,
        id: &str,
        arguments: Vec<Argument>,
        caller: &str,
        span: Span,
    ) -> LoweringResult<String> {
        let signature = self.functions.borrow()[id].clone();
        self.check_arguments(&signature, &arguments, span)?;
        let key = InstantiationKey {
            declaration_id: id.into(),
            type_arguments: arguments
                .iter()
                .filter_map(|arg| match arg {
                    Argument::Type(ty) => Some(type_id(ty)),
                    Argument::Const(_) => None,
                })
                .collect(),
            const_generic_values: arguments
                .iter()
                .filter_map(|arg| match arg {
                    Argument::Const(value) => Some(value.identity()),
                    Argument::Type(_) => None,
                })
                .collect(),
            abi_target: self.target.clone(),
            enabled_features: id
                .split_once("::")
                .and_then(|(owner, _)| self.features.borrow().get(owner).cloned())
                .unwrap_or_default(),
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
        if !state.arguments.contains_key(&key) {
            if let Some(parent) = state.current.clone() {
                state.parents.insert(key.clone(), parent);
            }
            state.arguments.insert(key.clone(), arguments);
        }
        let request = InstantiationRequest {
            key: key.clone(),
            requesting_declaration: caller.into(),
        };
        state.worklist.admit(request);
        Ok(instance_symbol(&key))
    }
}

fn infer_argument(slot: &mut Option<Argument>, actual: Argument, span: Span) -> LoweringResult<()> {
    match slot {
        None => *slot = Some(actual),
        Some(known) if *known == actual => {}
        Some(known) => {
            return Err(vec![unsupported_shape(
                format!(
                    "conflicting generic arguments: {} and {}",
                    known.identity(),
                    actual.identity()
                ),
                span,
            )])
        }
    }
    Ok(())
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
        ValueType::RawPtr(inner, mutable) => format!(
            "*{} {}",
            if *mutable { "mut" } else { "const" },
            type_id(inner)
        ),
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
        ValueType::OsStr => "&std::ffi::OsStr".into(),
        ValueType::OsString => "std::ffi::OsString".into(),
        ValueType::FormatArgs => "core::fmt::Arguments".into(),
        ValueType::File => "std::fs::File".into(),
        ValueType::IoError => "std::io::Error".into(),
        ValueType::IoErrorKind => "std::io::ErrorKind".into(),
        ValueType::Shared(kind, inner) => {
            use crate::types::SharedKind;
            let name = match kind {
                SharedKind::Cell => "core::cell::Cell",
                SharedKind::UnsafeCell => "core::cell::UnsafeCell",
                SharedKind::RefCell => "core::cell::RefCell",
                SharedKind::CellRef => "core::cell::Ref",
                SharedKind::CellRefMut => "core::cell::RefMut",
                _ => return format!("std::sync::{kind:?}<{}>", type_id(inner)),
            };
            format!("{name}<{}>", type_id(inner))
        }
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

pub(crate) fn instance_symbol(key: &InstantiationKey) -> String {
    let arguments = key
        .type_arguments
        .iter()
        .chain(&key.const_generic_values)
        .cloned()
        .collect::<Vec<_>>();
    format!("{}::<{}>", key.declaration_id, arguments.join(","))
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
    let scheme = graph.structs.borrow().get(id).cloned();
    let Some(scheme) = scheme else {
        return Err(vec![unsupported_shape(
            format!("generic struct '{id}' is not ready for concrete application"),
            path.span(),
        )]);
    };
    let args = finish_args(
        initial_args(
            Some(args),
            scheme.parameters,
            &scheme.const_parameters,
            id,
            names,
            path.span(),
        )?,
        id,
        path.span(),
    )?;
    graph
        .structure(id, &args, path.span(), &mut Vec::new())
        .map(Some)
}

fn initial_args(
    args: Option<Vec<&syn::GenericArgument>>,
    arity: usize,
    const_parameters: &[(usize, ValueType)],
    name: &str,
    names: &Names,
    span: Span,
) -> LoweringResult<Vec<Option<Argument>>> {
    if let Some(args) = args {
        check_arity(name, args.len(), arity, span)?;
        args.into_iter()
            .enumerate()
            .map(|(index, arg)| {
                if matches!(arg, syn::GenericArgument::Type(Type::Infer(_))) {
                    return Ok(None);
                }
                if let Some(ty) = parameter_type(const_parameters, index) {
                    scalar(const_syntax(arg)?.as_ref(), names, ty)
                        .map(|value| Some(Argument::Const(value)))
                } else {
                    lower_type(type_syntax(arg)?, names).map(|ty| Some(Argument::Type(ty)))
                }
            })
            .collect()
    } else {
        Ok(vec![None; arity])
    }
}

fn finish_args(args: Vec<Option<Argument>>, id: &str, span: Span) -> LoweringResult<Vec<Argument>> {
    args.into_iter().collect::<Option<Vec<_>>>().ok_or_else(|| {
        vec![unsupported_shape(
            format!("cannot infer all generic arguments for '{id}'"),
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
    params: &mut [Option<Argument>],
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
        let hint = if known.is_none() {
            graph.array_element_hint(pattern, params, expr.span())?
        } else {
            None
        };
        let value = lower_expr(expr, ctx, known.as_ref().or(hint.as_ref()))?;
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
    let base = ctx.names.scoped_value_path(&base, span)?;
    let Some(id) = ctx
        .names
        .resolve(&ctx.names.generic_functions, &base, span)?
    else {
        return Ok(None);
    };
    let signature = graph.functions.borrow()[id].clone();
    if signature.unsafe_call {
        ctx.require_unsafe(&format!("call to unsafe function '{id}'"), span)?;
    }
    check_arity(id, operands.len(), signature.inputs.len(), span)?;
    let mut args = initial_args(
        explicit,
        signature.parameters,
        &signature.const_parameters,
        id,
        ctx.names,
        span,
    )?;
    if let Some(expected) = expected {
        graph.infer(&signature.result, expected, &mut args, span)?;
    }
    let inputs = infer_operands(
        graph,
        operands.iter().zip(&signature.inputs),
        &mut args,
        ctx,
    )?;
    let call = finish_call(graph, id, &signature, args, inputs, ctx, provenance, span)?;
    Ok(Some(call))
}

#[allow(clippy::too_many_arguments)]
fn finish_call(
    graph: &GenericGraph,
    id: &str,
    signature: &GenericFunctionSignature,
    args: Vec<Option<Argument>>,
    inputs: Vec<Expr>,
    ctx: &mut Ctx,
    provenance: &Provenance,
    span: Span,
) -> LoweringResult<Expr> {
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
    Ok(Expr::Call(FnId(symbol), inputs, provenance.clone()))
}

enum MethodReceiver {
    Value(Expr, ValueType),
    Type(Option<ValueType>),
}

#[allow(clippy::too_many_arguments)]
fn method_call(
    graph: &GenericGraph,
    id: &str,
    method: &GenericMethod,
    receiver: MethodReceiver,
    explicit: Option<Vec<&syn::GenericArgument>>,
    operands: &ExprList,
    expected: Option<&ValueType>,
    ctx: &mut Ctx,
    span: Span,
) -> LoweringResult<Expr> {
    let owner = method.owner.split_once("::").map_or("", |(owner, _)| owner);
    let accessible = if owner == ctx.names.unit {
        method.access.allows(&ctx.names.module)
    } else {
        matches!(method.access, modules::Access::Public)
    };
    if !accessible {
        return Err(vec![unsupported_shape(
            format!("private generic method '{id}'"),
            span,
        )]);
    }
    let signature = graph.functions.borrow()[id].clone();
    if signature.unsafe_call {
        ctx.require_unsafe(&format!("call to unsafe function '{id}'"), span)?;
    }
    let mut args = vec![None; signature.parameters];
    let receiver_ty = match &receiver {
        MethodReceiver::Value(_, ty) => Some(ty.referent()),
        MethodReceiver::Type(ty) => ty.as_ref(),
    };
    if let Some(ty) = receiver_ty {
        graph.infer(method.pattern.as_ref().unwrap(), ty, &mut args, span)?;
    }
    if let Some(explicit) = explicit {
        let consts = signature
            .const_parameters
            .iter()
            .filter_map(|(i, ty)| {
                i.checked_sub(method.impl_parameters)
                    .map(|index| (index, ty.clone()))
            })
            .collect::<Vec<_>>();
        let types = initial_args(
            Some(explicit),
            signature.parameters - method.impl_parameters,
            &consts,
            id,
            ctx.names,
            span,
        )?;
        args[method.impl_parameters..].clone_from_slice(&types);
    }
    if let Some(expected) = expected {
        graph.infer(&signature.result, expected, &mut args, span)?;
    }
    let provenance = ctx.prov(span);
    let (first, temporary) = if let MethodReceiver::Value(value, ty) = receiver {
        let scheme = &signature.inputs[0];
        let mut temporary = None;
        let value = match (scheme, &ty) {
            (
                TypePattern::Ref(_, mutable),
                ValueType::Ref {
                    mutable: actual, ..
                },
            ) if mutable != actual => {
                let place = Expr::Deref(Box::new(value), provenance.clone());
                ctx.place(&place, *mutable, span)?;
                Expr::Borrow(Box::new(place), *mutable, provenance.clone())
            }
            (TypePattern::Ref(_, mutable), _) if !matches!(ty, ValueType::Ref { .. }) => {
                let place = if !mutable && ctx.place(&value, false, span).is_err() {
                    let id = ctx.fresh_local();
                    ctx.types.locals.insert(id, ty.clone());
                    temporary = Some((id, value));
                    Expr::Local(id, provenance.clone())
                } else {
                    ctx.place(&value, *mutable, span)?;
                    value
                };
                Expr::Borrow(Box::new(place), *mutable, provenance.clone())
            }
            (_, ValueType::Ref { .. }) if !matches!(scheme, TypePattern::Ref(..)) => {
                Expr::Deref(Box::new(value), provenance.clone())
            }
            _ => value,
        };
        (Some(value), temporary)
    } else {
        (None, None)
    };
    let inputs = &signature.inputs[usize::from(first.is_some())..];
    check_arity(id, operands.len(), inputs.len(), span)?;
    let arguments = infer_operands(graph, operands.iter().zip(inputs), &mut args, ctx)?;
    let inputs = first.into_iter().chain(arguments).collect();
    let call = finish_call(graph, id, &signature, args, inputs, ctx, &provenance, span)?;
    if let Some((local, value)) = temporary {
        ctx.types.locals.remove(&local);
        Ok(Expr::Let {
            local,
            value: Box::new(value),
            body: Box::new(call),
            provenance,
        })
    } else {
        Ok(call)
    }
}

pub(super) fn default_call(
    ty: &ValueType,
    ctx: &mut Ctx,
    span: Span,
) -> LoweringResult<Option<Expr>> {
    let Some(graph) = ctx.names.graph else {
        return Ok(None);
    };
    let Some(owner) = ty.named().and_then(|name| {
        graph
            .applications
            .borrow()
            .get(name)
            .map(|(owner, _)| owner.clone())
    }) else {
        return Ok(None);
    };
    let id = format!("{owner}::{}", derives::DEFAULT_METHOD);
    let Some(method) = graph.methods.borrow().get(&id).cloned() else {
        return Ok(None);
    };
    method_call(
        graph,
        &id,
        &method,
        MethodReceiver::Type(Some(ty.clone())),
        None,
        &ExprList::new(),
        Some(ty),
        ctx,
        span,
    )
    .map(Some)
}

pub(super) fn method(
    call: &syn::ExprMethodCall,
    receiver: &Expr,
    ty: &ValueType,
    expected: Option<&ValueType>,
    ctx: &mut Ctx,
) -> LoweringResult<Option<Expr>> {
    let Some(graph) = ctx.names.graph else {
        return Ok(None);
    };
    let Some(name) = ty.referent().named() else {
        return Ok(None);
    };
    let Some((owner, _)) = graph.applications.borrow().get(name).cloned() else {
        return Ok(None);
    };
    let id = format!("{owner}::{}", call.method);
    let Some(method) = graph
        .methods
        .borrow()
        .get(&id)
        .filter(|m| m.has_self)
        .cloned()
    else {
        return Ok(None);
    };
    method_call(
        graph,
        &id,
        &method,
        MethodReceiver::Value(receiver.clone(), ty.clone()),
        call.turbofish
            .as_ref()
            .map(|args| args.args.iter().collect()),
        &call.args,
        expected,
        ctx,
        call.span(),
    )
    .map(Some)
}

pub(super) fn associated_call(
    path: &syn::Path,
    operands: &ExprList,
    expected: Option<&ValueType>,
    ctx: &mut Ctx,
    span: Span,
) -> LoweringResult<Option<Expr>> {
    let Some(graph) = ctx.names.graph else {
        return Ok(None);
    };
    if path.segments.len() < 2 {
        return Ok(None);
    }
    let mut receiver = path.clone();
    let member = receiver.segments.pop().unwrap().into_value();
    receiver.segments.pop_punct();
    let (base, applied) = split_path(&receiver)?;
    let (owner, concrete) = if base == "Self" {
        let Some(ty) = &ctx.names.self_type else {
            return Ok(None);
        };
        let Some((owner, _)) = ty
            .named()
            .and_then(|name| graph.applications.borrow().get(name).cloned())
        else {
            return Ok(None);
        };
        (owner, Some(ty.clone()))
    } else {
        let Ok(resolved) = ctx.names.scoped_path(&base, span) else {
            return Ok(None);
        };
        let Some(owner) = ctx
            .names
            .resolve(&ctx.names.generic_types, &resolved, span)?
        else {
            return Ok(None);
        };
        let concrete = if applied.is_some() {
            concrete_type_path(&receiver, ctx.names)?
        } else {
            None
        };
        (owner.clone(), concrete)
    };
    let id = format!("{owner}::{}", member.ident);
    let Some(method) = graph.methods.borrow().get(&id).cloned() else {
        return Ok(None);
    };
    let explicit = match &member.arguments {
        syn::PathArguments::None => None,
        syn::PathArguments::AngleBracketed(args) => Some(args.args.iter().collect()),
        _ => return Err(vec![unsupported("generic method arguments", span)]),
    };
    method_call(
        graph,
        &id,
        &method,
        MethodReceiver::Type(concrete),
        explicit,
        operands,
        expected,
        ctx,
        span,
    )
    .map(Some)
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
    let mut args = initial_args(
        explicit,
        signature.parameters,
        &signature.const_parameters,
        id,
        ctx.names,
        span,
    )?;
    if let Some(ValueType::Struct(name)) = expected {
        let application = graph.applications.borrow().get(name).cloned();
        if let Some((owner, types)) = application {
            if &owner == id {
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
