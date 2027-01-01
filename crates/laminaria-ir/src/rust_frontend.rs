//! Lower the declared Rust subset from a syntax tree into owned, typed IR.
//! The frontend resolves types, bindings, and visibility for one source unit.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use proc_macro2::{LineColumn, Span};
use quote::ToTokens;
use syn::spanned::Spanned;
use syn::visit::Visit;
use syn::{
    BinOp, Block, Expr as SynExpr, ExprIf, FnArg, Item, ItemFn, Lit, Pat, ReturnType,
    Stmt as SynStmt, Type,
};

use crate::diagnostics::{Diagnostic, LoweringError};
use crate::types::{
    CollectionOp, ConstantValue, EnumVariant, Expr, FnFact, FnId, FnSignature, IntOp, IntWidth,
    LocalId, MatchArm, MatchPattern, Program, Provenance, PublicInterface, SourceLanguage,
    SourcePosition, SourceSpan, Stmt, StructConstructor, StructField, TypeAlias, ValueType,
};

mod collections;
mod control;
mod conversions;
mod declarations;
mod derives;
pub(crate) mod generics;
mod io;
pub(crate) mod item_graph;
mod iterators;
mod library;
mod logging;
mod macros;
mod modules;
mod numeric;
mod objects;
mod patterns;
mod pointers;
mod preprocess;
mod stringify;
mod traits;
mod values;

pub use crate::ra_frontend::derives::RustDeriveCrate;
pub use generics::{
    inspect_rust_crate, inspect_rust_crate_closure, lower_rust_crates,
    lower_rust_crates_configured, lower_rust_graph, lower_rust_graph_configured, LoweredRustGraph,
    RustCrateInspection, RustCrateSource, RustGraphModule, RustGraphUnit,
};
use generics::{GenericGraph, Owner};
pub use item_graph::{CodegenItems, RustItem, RustItemFact, RustItemGraph};
use modules::{ExternalNames, ModuleScopes, Namespace, SourceTree};
pub use preprocess::RustConfiguration;

pub(crate) fn to_source_position(lc: LineColumn) -> SourcePosition {
    // `LineColumn::column` is 0-indexed (per proc_macro2's own docs); this
    // crate reports 1-indexed positions to humans everywhere, matching
    // `line` (already 1-indexed).
    SourcePosition {
        line: lc.line as u32,
        column: lc.column as u32 + 1,
    }
}

fn to_provenance(source_file: &Path, span: Span) -> Provenance {
    Provenance {
        source_file: source_file.to_path_buf(),
        span: SourceSpan {
            start: to_source_position(span.start()),
            end: to_source_position(span.end()),
        },
        language: SourceLanguage::Rust,
    }
}

fn unsupported(construct: impl Into<String>, span: Span) -> LoweringError {
    LoweringError::UnsupportedConstruct {
        construct: construct.into(),
        span: SourceSpan {
            start: to_source_position(span.start()),
            end: to_source_position(span.end()),
        },
    }
}

fn unsupported_shape(detail: impl Into<String>, span: Span) -> LoweringError {
    LoweringError::UnsupportedShape {
        detail: detail.into(),
        span: SourceSpan {
            start: to_source_position(span.start()),
            end: to_source_position(span.end()),
        },
    }
}

/// Semantic attributes are consumed by their owning frontend phase.
fn reject_unsupported_attrs(attrs: &[syn::Attribute], errors: &mut Vec<LoweringError>) {
    for attr in attrs {
        if !preprocess::accepted_metadata(attr) {
            let name = attr
                .path()
                .segments
                .iter()
                .map(|part| part.ident.to_string())
                .collect::<Vec<_>>()
                .join("::");
            errors.push(unsupported(format!("attribute '{name}'"), attr.span()));
        }
    }
}

/// The body contains all selected definitions, including private helpers.
pub struct LoweredRustUnit {
    pub interface: PublicInterface,
    pub program: Program,
}

/// Names made available by graph edges, independently of carried ABI layouts.
#[derive(Clone, Default)]
pub struct RustDependencyNames {
    types: BTreeSet<String>,
    units: BTreeSet<String>,
    legacy_functions: BTreeMap<String, String>,
}

impl RustDependencyNames {
    pub fn add_dependency(&mut self, unit: &str, interface: &PublicInterface) {
        self.units.insert(unit.into());
        self.types
            .extend(interface.layouts.types().filter_map(|ty| {
                let id = ty.named().unwrap();
                (interface.exports.values().any(|target| target == id)
                    || id.split_once("::").is_none_or(|(owner, _)| owner == unit))
                .then(|| id.to_owned())
            }));
        self.types.extend(
            interface
                .generic_structs
                .iter()
                .filter_map(|(id, scheme)| {
                    (scheme.public
                        && (interface.exports.values().any(|target| target == id)
                            || id.split_once("::").is_some_and(|(owner, _)| owner == unit)))
                    .then_some(id)
                })
                .cloned(),
        );
        self.legacy_functions.extend(
            interface
                .functions
                .keys()
                .filter(|name| !name.contains("::"))
                .map(|name| (owned_name(unit, name), name.clone())),
        );
    }

    pub fn add_explicit_layouts(&mut self, interface: &PublicInterface) {
        self.types.extend(
            interface
                .layouts
                .types()
                .map(|ty| ty.named().unwrap().to_owned()),
        );
    }
}

pub fn lower_rust_unit(
    source_file: &Path,
    source: &str,
    imports: &PublicInterface,
) -> Result<LoweredRustUnit, Vec<Diagnostic>> {
    lower("", source_file, source, None, imports, None)
}

/// Lower an ordinary A9 unit with a stable owner for its types and symbols.
pub fn lower_named_rust_unit(
    unit: &str,
    source_file: &Path,
    source: &str,
    imports: &PublicInterface,
    dependency_names: &RustDependencyNames,
) -> Result<LoweredRustUnit, Vec<Diagnostic>> {
    lower(
        unit,
        source_file,
        source,
        None,
        imports,
        Some(dependency_names),
    )
}

pub fn lower_rust_source(
    source_file: &Path,
    source: &str,
    requested: &[&str],
) -> Result<Program, Vec<Diagnostic>> {
    lower_rust_source_typed(source_file, source, requested, &PublicInterface::default())
}

pub fn lower_rust_source_with_externals(
    source_file: &Path,
    source: &str,
    requested: &[&str],
    imports: &BTreeMap<String, usize>,
) -> Result<Program, Vec<Diagnostic>> {
    lower_rust_source_typed(
        source_file,
        source,
        requested,
        &PublicInterface::legacy_i32(imports),
    )
}

/// Explicit definition selection for existing callers and prepared A7 owners.
pub fn lower_rust_source_typed(
    source_file: &Path,
    source: &str,
    requested: &[&str],
    imports: &PublicInterface,
) -> Result<Program, Vec<Diagnostic>> {
    lower("", source_file, source, Some(requested), imports, None).map(|unit| unit.program)
}

/// Select definitions with their existing symbols in a named graph's scope.
pub fn lower_rust_source_scoped(
    unit: &str,
    source_file: &Path,
    source: &str,
    requested: &[&str],
    imports: &PublicInterface,
    dependency_names: &RustDependencyNames,
) -> Result<Program, Vec<Diagnostic>> {
    lower(
        unit,
        source_file,
        source,
        Some(requested),
        imports,
        Some(dependency_names),
    )
    .map(|unit| unit.program)
}

fn lower(
    unit: &str,
    source_file: &Path,
    source: &str,
    requested: Option<&[&str]>,
    imports: &PublicInterface,
    dependency_names: Option<&RustDependencyNames>,
) -> Result<LoweredRustUnit, Vec<Diagnostic>> {
    let diagnostics = |errors: Vec<_>| {
        errors
            .into_iter()
            .map(|error| Diagnostic::from_lowering_error(error, SourceLanguage::Rust))
            .collect::<Vec<_>>()
    };
    let file = syn::parse_file(source).map_err(|error| {
        diagnostics(vec![LoweringError::ParseError {
            detail: error.to_string(),
            span: to_provenance(source_file, error.span()).span,
        }])
    })?;
    let target = format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS);
    let configuration = RustConfiguration::for_target(&target);
    let dependencies = BTreeMap::new();
    let mut preprocess = preprocess::Preprocessor::new(&configuration, &target, &[], &dependencies);
    preprocess.select_functions(requested);
    let inline = requested.is_none()
        && dependency_names.is_none()
        && file
            .items
            .iter()
            .any(|item| matches!(item, Item::Mod(module) if module.content.is_some()));
    let source = if inline {
        SourceTree::flat_inline(source_file, file, &[], &mut preprocess)
    } else {
        SourceTree::flat(source_file, file, &mut preprocess)
    }
    .map_err(diagnostics)?;
    let graph = (requested.is_none()
        && source.files.iter().any(|module| {
            module
                .file
                .items
                .iter()
                .any(|item| matches!(item, Item::Trait(_)))
        }))
    .then(|| GenericGraph::for_target(&target));
    let (lowered, _) = lower_file(
        unit,
        &source,
        requested,
        imports,
        dependency_names,
        graph.as_ref(),
        Default::default(),
    )
    .map_err(diagnostics)?;
    if graph
        .as_ref()
        .is_some_and(GenericGraph::has_pending_instance)
    {
        return Err(diagnostics(vec![unsupported(
            "generic instantiation requires a Rust source graph",
            source.files.last().unwrap().file.span(),
        )]));
    }
    Ok(lowered)
}

fn lower_file<'g>(
    unit: &str,
    source: &SourceTree,
    requested: Option<&[&str]>,
    imports: &PublicInterface,
    dependency_names: Option<&RustDependencyNames>,
    graph: Option<&'g GenericGraph>,
    definition_scopes: generics::DefinitionScopes<'g>,
) -> Result<(LoweredRustUnit, Owner<'g>), Vec<LoweringError>> {
    let file_span = source.files.last().unwrap().file.span();
    let mut types: BTreeMap<String, Vec<TypeItem<'_>>> = BTreeMap::new();
    let mut definitions = BTreeMap::new();
    let mut generic_functions = BTreeMap::new();
    let mut generic_structs = BTreeMap::new();
    let mut foreign = BTreeMap::new();
    let mut const_functions = BTreeMap::new();
    let mut impls = Vec::new();
    let mut receiver_types = BTreeMap::new();
    let mut method_traits = BTreeMap::new();
    let mut default_owners = BTreeMap::new();
    let mut trait_checks = Vec::new();
    let mut explicit_defaults = BTreeSet::new();
    let mut method_access = BTreeMap::new();
    let mut uses = Vec::new();
    let mut trait_items = BTreeMap::new();
    let mut declarations = declarations::Declarations::new(imports);
    let mut field_access = BTreeMap::new();
    let mut constructors = imports.constructors.clone();
    let mut locations = BTreeMap::new();
    for module in &source.files {
        let mut errors = Vec::new();
        reject_unsupported_attrs(&module.file.attrs, &mut errors);
        if !errors.is_empty() {
            return Err(errors);
        }
        let location = Location {
            module: module.name.clone(),
            file: module.path.clone(),
        };
        let key = |ident: &syn::Ident| owned_name(&module.name, &ident.to_string());
        for item in &module.file.items {
            match item {
                Item::Fn(function) => {
                    let name = key(&function.sig.ident);
                    if function.sig.constness.is_some() {
                        const_functions.insert(name.clone(), (location.clone(), function.clone()));
                    }
                    if requested.is_some_and(|names| !names.contains(&name.as_str())) {
                        continue;
                    }
                    let declarations =
                        if graph.is_some() && !function.sig.generics.params.is_empty() {
                            &mut generic_functions
                        } else {
                            &mut definitions
                        };
                    locations.insert(name.clone(), location.clone());
                    if declarations
                        .insert(name.clone(), function.clone())
                        .is_some()
                    {
                        return Err(vec![unsupported_shape(
                            format!("duplicate declaration of '{name}'"),
                            function.span(),
                        )]);
                    }
                }
                Item::Struct(item) if graph.is_some() && !item.generics.params.is_empty() => {
                    let name = key(&item.ident);
                    field_access.insert(
                        owned_name(unit, &name),
                        struct_field_access(item, &module.name)?,
                    );
                    locations.insert(name.clone(), location.clone());
                    if generic_structs.insert(name.clone(), item).is_some() {
                        return Err(vec![unsupported_shape(
                            format!("duplicate declaration of '{name}'"),
                            item.span(),
                        )]);
                    }
                }
                Item::Struct(item) => {
                    let name = key(&item.ident);
                    locations.insert(name.clone(), location.clone());
                    let id = owned_name(unit, &name);
                    if let Some(constructor) = match item.fields {
                        syn::Fields::Unit => Some(StructConstructor::Unit),
                        syn::Fields::Unnamed(_) => Some(StructConstructor::Tuple),
                        syn::Fields::Named(_) => None,
                    } {
                        constructors.insert(id.clone(), constructor);
                    }
                    field_access.insert(id, struct_field_access(item, &module.name)?);
                    types.entry(name).or_default().push(TypeItem::Struct(item));
                }
                Item::Enum(item) => {
                    let name = key(&item.ident);
                    locations.insert(name.clone(), location.clone());
                    types.entry(name).or_default().push(TypeItem::Enum(item));
                }
                Item::Trait(item) if graph.is_some() => {
                    let name = key(&item.ident);
                    locations.insert(name.clone(), location.clone());
                    if trait_items.insert(name.clone(), item).is_some() {
                        return Err(vec![unsupported_shape(
                            format!("duplicate trait '{name}'"),
                            item.span(),
                        )]);
                    }
                }
                Item::Const(_) | Item::Static(_) if requested.is_none() => {
                    declarations.constant(unit, &location, item)?;
                }
                Item::Const(item) => {
                    declarations.selected_constant(&location, item);
                }
                Item::Type(item) if requested.is_none() => declarations.alias(&location, item)?,
                Item::ForeignMod(item) => {
                    pointers::collect_foreign(item, &location, &mut foreign)?;
                }
                Item::Use(item) => uses.push((module.name.as_str(), item)),
                Item::Impl(item) if requested.is_none() => impls.push((location.clone(), item)),
                Item::Mod(item) if requested.is_none() && item.content.is_none() => {
                    return Err(vec![unsupported_shape(
                        format!(
                            "external module '{}' requires a disk source graph",
                            item.ident
                        ),
                        item.span(),
                    )]);
                }
                other if requested.is_none() => {
                    return Err(vec![unsupported(
                        "unit item outside the owned subset",
                        other.span(),
                    )]);
                }
                _ => {}
            }
        }
    }
    if source.scopes.is_some() && source.entry_point && !definitions.contains_key("main") {
        return Err(vec![unsupported_shape(
            "binary has no root main function",
            file_span,
        )]);
    }
    if let Some(names) = requested {
        for name in names {
            if !definitions.contains_key(*name) {
                return Err(vec![unsupported_shape(
                    format!("requested function '{name}' is not declared in this file"),
                    file_span,
                )]);
            }
        }
    }

    let external = ExternalNames::from(imports);
    let mut interface = PublicInterface::default();
    let mut exposed = BTreeSet::new();
    let mut scopes = source.scopes.clone();
    if let Some(scopes) = &mut scopes {
        let scopes = std::rc::Rc::make_mut(scopes);
        if let Some(error) = scopes
            .add_uses(
                unit,
                &external,
                std::mem::take(&mut uses),
                source.resolution.as_deref(),
            )
            .into_iter()
            .next()
        {
            return Err(vec![error]);
        }
        let legacy = scopes.exported(unit, &external);
        let published = match &source.resolution {
            Some(resolution) => resolution.exported(unit, legacy),
            None => legacy,
        };
        exposed.extend(
            published
                .exports
                .values()
                .chain(published.value_exports.values())
                .cloned(),
        );
        interface.exports = published.exports;
        interface.value_exports = published.value_exports;
        interface.ambiguous_type_exports = published.ambiguous_type_exports;
        interface.ambiguous_value_exports = published.ambiguous_value_exports;
        interface.exported_modules = published.exported_modules;
    }
    declarations.const_functions = const_functions;
    let mut names = Names {
        unit: unit.into(),
        local_types: types
            .iter()
            .map(|(name, items)| {
                let id = owned_name(unit, name);
                let ty = match items[0] {
                    TypeItem::Struct(_) => ValueType::Struct(id),
                    TypeItem::Enum(_) => ValueType::Enum(id),
                };
                (name.clone(), ty)
            })
            .collect(),
        local_functions: definitions
            .keys()
            .map(|name| {
                let symbol = if (name == "main" && source.entry_point) || requested.is_some() {
                    name.clone()
                } else {
                    owned_name(unit, name)
                };
                (name.clone(), symbol)
            })
            .collect(),
        unsafe_functions: imports.unsafe_functions.clone(),
        foreign_functions: imports.foreign_functions.clone(),
        imported_types: imports
            .layouts
            .types()
            .filter_map(|ty| {
                let id = ty.named().unwrap().to_owned();
                ((!imports.layouts.private.contains(&id)
                    && dependency_names.is_none_or(|scope| scope.types.contains(&id)))
                    || imports.exports.values().any(|target| target == &id))
                .then_some((id, ty))
            })
            .collect(),
        imported_functions: imports
            .functions
            .iter()
            .map(|(id, signature)| (id.clone(), signature.clone()))
            .chain(
                imports
                    .foreign_functions
                    .iter()
                    .map(|(id, declaration)| (id.clone(), declaration.signature.clone())),
            )
            .collect(),
        defined_signatures: Default::default(),
        dependency_names: dependency_names.cloned(),
        type_uses: BTreeMap::new(),
        function_uses: BTreeMap::new(),
        library_uses: modules::flat_library_uses(&uses),
        self_type: None,
        methods: imports.methods.clone(),
        graph,
        definition_scopes,
        generic_types: generics::visible_names(
            unit,
            generic_structs.keys(),
            imports.generic_structs.iter().filter_map(|(id, scheme)| {
                (scheme.public && dependency_names.is_none_or(|scope| scope.types.contains(id)))
                    .then_some(id)
            }),
        ),
        generic_functions: generics::visible_names(
            unit,
            generic_functions.keys(),
            imports.generic_functions.keys(),
        ),
        type_args: BTreeMap::new(),
        const_args: BTreeMap::new(),
        const_parameters: BTreeMap::new(),
        const_depth: 0,
        symbolic_self: None,
        module: String::new(),
        scopes,
        resolution: source.resolution.clone(),
        external: std::sync::Arc::new(external),
        exposed: std::sync::Arc::new(exposed),
        constructors: std::sync::Arc::new(constructors),
        field_access: std::sync::Arc::new(field_access),
        method_access: std::sync::Arc::new(BTreeMap::new()),
        declarations: std::rc::Rc::new(declarations),
        resolving_alias: None,
        traits: generics::visible_names(
            unit,
            trait_items.keys(),
            imports.traits.iter().filter_map(|(id, declaration)| {
                (imports.exports.values().any(|target| target == id)
                    || (declaration.public
                        && id.split_once("::").is_some_and(|(owner, _)| {
                            dependency_names.is_some_and(|scope| scope.units.contains(owner))
                        })))
                .then_some(id)
            }),
        ),
        type_bounds: BTreeMap::new(),
    };
    for (name, (_, declaration)) in &foreign {
        let id = owned_name(unit, name);
        if names.local_functions.insert(name.clone(), id).is_some() {
            return Err(vec![unsupported_shape(
                format!("duplicate declaration of '{name}'"),
                declaration.span(),
            )]);
        }
    }
    for (module, item) in uses {
        names.module = module.into();
        names.add_use(item, requested.is_some(), &mut interface)?;
    }
    std::sync::Arc::make_mut(&mut names.exposed).extend(interface.exports.values().cloned());
    for id in names.exposed.iter() {
        if imports.unsafe_functions.contains(id) {
            interface.unsafe_functions.insert(id.clone());
        }
        if let Some(declaration) = imports.foreign_functions.get(id) {
            interface
                .foreign_functions
                .insert(id.clone(), declaration.clone());
        }
        if let Some(signature) = imports.functions.get(id) {
            interface.functions.insert(id.clone(), signature.clone());
        }
        if let Some(signature) = imports.generic_functions.get(id) {
            interface
                .generic_functions
                .insert(id.clone(), signature.clone());
        }
        if let Some(signature) = imports.generic_structs.get(id) {
            interface
                .generic_structs
                .insert(id.clone(), signature.clone());
        }
        let default = format!("{id}::{}", derives::DEFAULT_METHOD);
        if let Some(signature) = imports.generic_functions.get(&default) {
            interface
                .generic_functions
                .insert(default, signature.clone());
        }
        if let Some(signature) = imports.traits.get(id) {
            interface.traits.insert(id.clone(), signature.clone());
        }
        if let Some(ty) = names.imported_types.get(id) {
            interface
                .layouts
                .include(ty, &imports.layouts)
                .map_err(|error| vec![unsupported_shape(error, file_span)])?;
            for (symbol, signature) in &imports.functions {
                if symbol
                    .rsplit_once("::")
                    .is_some_and(|(receiver, _)| receiver == id)
                {
                    interface
                        .functions
                        .insert(symbol.clone(), signature.clone());
                    if imports.methods.contains(symbol) {
                        interface.methods.insert(symbol.clone());
                    }
                }
            }
        }
    }
    for (trait_id, implementations) in &imports.generic_trait_impls {
        for (impl_id, scheme) in implementations {
            let exposed_receiver = matches!(&scheme.receiver, crate::types::TypePattern::Struct(id, _)
                if names.exposed.contains(id));
            if names.exposed.contains(trait_id) || exposed_receiver {
                interface
                    .generic_trait_impls
                    .entry(trait_id.clone())
                    .or_default()
                    .insert(impl_id.clone(), scheme.clone());
                for id in scheme.methods.values() {
                    if let Some(signature) = imports.generic_functions.get(id) {
                        interface
                            .generic_functions
                            .insert(id.clone(), signature.clone());
                    }
                }
            }
        }
    }
    if let Some(graph) = graph {
        for (name, item) in &trait_items {
            names.module.clone_from(&locations[name].module);
            graph.traits.header(&names, name, item)?;
        }
        graph.declare_structs(&names, &generic_structs, &types, &locations, &mut interface)?;
        for (name, item) in &trait_items {
            names.module.clone_from(&locations[name].module);
            graph
                .traits
                .declare(&names, name, item, &locations[name], &mut interface)?;
        }
        let mut ordinary = Vec::new();
        for (location, item) in impls {
            names.module.clone_from(&location.module);
            if item.generics.params.is_empty() {
                ordinary.push((location, item));
            } else {
                graph.collect_impl(
                    &names,
                    item,
                    &location,
                    &mut generic_functions,
                    &mut locations,
                    &mut interface,
                )?;
            }
        }
        impls = ordinary;
        names.generic_functions.extend(
            generic_functions
                .keys()
                .map(|name| (name.clone(), owned_name(unit, name))),
        );
        graph.declare_functions(
            &names,
            &generic_functions,
            &definitions,
            &locations,
            &mut interface,
        )?;
    }
    let mut generated = Vec::new();
    if requested.is_none() {
        for (name, items) in &types {
            if let [item] = items.as_slice() {
                let location = &locations[name];
                generated.extend(
                    derives::expand_builtins(item)?
                        .into_iter()
                        .map(|item| (location.clone(), item)),
                );
            }
        }
    }
    impls.extend(
        generated
            .iter()
            .map(|(location, item)| (location.clone(), item)),
    );
    for (location, item) in impls {
        names.module.clone_from(&location.module);
        let mut errors = Vec::new();
        reject_unsupported_attrs(&item.attrs, &mut errors);
        if !errors.is_empty() {
            return Err(errors);
        }
        if item.unsafety.is_some()
            || item.defaultness.is_some()
            || !item.generics.params.is_empty()
            || item.generics.where_clause.is_some()
        {
            return Err(vec![unsupported(
                "generic, unsafe, or default impl",
                item.span(),
            )]);
        }
        let ty = lower_type(&item.self_ty, &names)?;
        let id = ty
            .named()
            .filter(|id| names.is_local_type(id))
            .ok_or_else(|| {
                vec![unsupported_shape(
                    "impl requires a local named type",
                    item.self_ty.span(),
                )]
            })?;
        let methods = if let Some((negation, path, _)) = &item.trait_ {
            if negation.is_none() {
                if let Some(methods) = io::formatting_impl(&names, path, item)? {
                    for method in methods {
                        let symbol = format!("{id}::{}", method.sig.ident);
                        if definitions.contains_key(&symbol) {
                            return Err(vec![unsupported_shape(
                                format!("duplicate formatting method '{symbol}'"),
                                method.span(),
                            )]);
                        }
                        names.local_functions.insert(symbol.clone(), symbol.clone());
                        names.methods.insert(symbol.clone());
                        method_access.insert(
                            symbol.clone(),
                            modules::access(&method.vis, &location.module)?,
                        );
                        locations.insert(symbol.clone(), location.clone());
                        receiver_types.insert(symbol.clone(), ty.clone());
                        definitions.insert(symbol, method);
                    }
                    continue;
                }
            }
            let graph = graph.filter(|_| negation.is_none()).ok_or_else(|| {
                vec![unsupported(
                    "trait impl outside the source graph subset",
                    item.span(),
                )]
            })?;
            if let Some(function) = derives::explicit_default(&names, item)? {
                let scope = names.clone().with_receiver(ty.clone(), None);
                let (_, signature) = lower_fn_signature(&function, &scope)?;
                if signature.result != ty {
                    return Err(vec![unsupported_shape(
                        "Default implementation returns a different type",
                        function.sig.output.span(),
                    )]);
                }
                explicit_defaults.insert(id.to_owned());
                vec![(
                    format!("{id}::{}", derives::DEFAULT_METHOD),
                    function,
                    location.clone(),
                )]
            } else if let Some(symbol) = conversions::implementation(&names, &ty, path, item)? {
                let syn::ImplItem::Fn(method) = &item.items[0] else {
                    unreachable!("checked From method");
                };
                names.local_functions.insert(symbol.clone(), symbol.clone());
                locations.insert(symbol.clone(), location);
                receiver_types.insert(symbol.clone(), ty);
                definitions.insert(symbol, traits::impl_function(method));
                continue;
            } else {
                let (declaration, methods) =
                    graph
                        .traits
                        .implementation(&names, &ty, path, item, &mut interface)?;
                let mut definitions = methods
                    .into_iter()
                    .map(|(name, function)| (name, (function, location.clone(), None)))
                    .collect::<BTreeMap<_, _>>();
                for (name, default) in graph.traits.defaults(&declaration) {
                    definitions.entry(name).or_insert_with(|| {
                        (default.function, default.location, Some(default.unit))
                    });
                }
                trait_checks.push((
                    declaration.clone(),
                    ty.clone(),
                    location.module.clone(),
                    item,
                ));
                definitions
                    .into_iter()
                    .map(|(name, (function, location, owner))| {
                        let symbol = traits::method_symbol(id, &declaration, &name);
                        method_traits.insert(symbol.clone(), declaration.clone());
                        if let Some(owner) = owner {
                            default_owners.insert(symbol.clone(), owner);
                        }
                        (symbol, function, location)
                    })
                    .collect::<Vec<_>>()
            }
        } else {
            let mut methods = Vec::new();
            for member in &item.items {
                match member {
                    syn::ImplItem::Fn(method) if method.defaultness.is_none() => {
                        let symbol = format!("{id}::{}", method.sig.ident);
                        method_access.insert(
                            symbol.clone(),
                            modules::access(&method.vis, &location.module)?,
                        );
                        if method.sig.receiver().is_some() {
                            names.methods.insert(symbol.clone());
                        }
                        methods.push((symbol, traits::impl_function(method), location.clone()));
                    }
                    syn::ImplItem::Const(item) => names.declarations.inherent(&ty, &names, item)?,
                    _ => {
                        return Err(vec![unsupported(
                            "inherent impl item outside the owned subset",
                            member.span(),
                        )])
                    }
                }
            }
            methods
        };
        for (symbol, function, location) in methods {
            if definitions.contains_key(&symbol) {
                return Err(vec![unsupported_shape(
                    format!("duplicate declaration of '{symbol}'"),
                    function.span(),
                )]);
            }
            definitions.insert(symbol.clone(), function);
            names.local_functions.insert(symbol.clone(), symbol.clone());
            locations.insert(symbol.clone(), location);
            receiver_types.insert(symbol, ty.clone());
        }
    }
    if let Some(graph) = graph {
        for (declaration, ty, module, item) in trait_checks {
            names.module = module;
            graph.traits.verify_impl(&declaration, &ty, item, &names)?;
        }
    }
    if requested.is_none() {
        names
            .declarations
            .publish(&names, &mut interface, file_span)?;
    }
    names.method_access = std::sync::Arc::new(method_access);
    let mut referenced = TypeReferences {
        unit,
        names: BTreeSet::new(),
        constructors: &names.constructors,
    };
    if requested.is_some() {
        for function in definitions.values() {
            referenced.visit_item_fn(function);
        }
    } else {
        referenced.names.extend(types.keys().cloned());
    }

    let mut layouts = imports.layouts.clone();
    let mut processed = BTreeSet::new();
    let mut public_types = Vec::new();
    while let Some(name) = referenced.names.pop_first() {
        let Some(items) = types.get(&name) else {
            continue;
        };
        if !processed.insert(name.clone()) {
            continue;
        }
        names.module.clone_from(&locations[&name].module);
        let ty = &names.local_types[&name];
        let id = ty.named().unwrap();
        let item = items[0];
        if items.len() != 1
            || imports.layouts.structs.contains_key(id)
            || imports.layouts.enums.contains_key(id)
        {
            return Err(vec![unsupported_shape(
                format!("duplicate type '{id}'"),
                item.span(),
            )]);
        }
        match item {
            TypeItem::Struct(item) => {
                layouts
                    .structs
                    .insert(id.to_owned(), lower_struct(item, &names)?);
                referenced.visit_item_struct(item);
            }
            TypeItem::Enum(item) => {
                layouts
                    .enums
                    .insert(id.to_owned(), lower_enum(item, &names)?);
                referenced.visit_item_enum(item);
            }
        }
        let attrs = match item {
            TypeItem::Struct(item) => &item.attrs,
            TypeItem::Enum(item) => &item.attrs,
        };
        let mut derived = derives::declarations(attrs)?;
        if explicit_defaults.contains(id) {
            derived.insert(crate::types::BuiltinTrait::Default);
        }
        if !derived.is_empty() {
            layouts.derives.insert(id.to_owned(), derived);
        }
        if names.published(&name, item.visibility()) {
            public_types.push(ty.clone());
        } else {
            layouts.private.insert(id.to_owned());
        }
    }

    let mut signatures = imports.functions.clone();
    for owner in default_owners
        .values()
        .filter(|owner| *owner != &names.unit)
        .collect::<BTreeSet<_>>()
    {
        let scope = names.in_definition(owner, "");
        signatures.extend(
            scope
                .defined_signatures
                .iter()
                .map(|(id, signature)| (id.clone(), signature.clone())),
        );
    }
    let method_names = |names: &Names<'g>, name: &str| {
        let owner = default_owners.get(name).unwrap_or(&names.unit);
        let scope = names.in_definition(owner, &locations[name].module);
        if let Some(ty) = receiver_types.get(name) {
            scope.with_receiver(ty.clone(), method_traits.get(name).map(String::as_str))
        } else {
            scope
        }
    };
    for (name, (location, declaration)) in foreign {
        names.module = location.module;
        let id = names.local_functions[&name].clone();
        let function = pointers::foreign_signature(&declaration, &names)?;
        if names.published(&name, &declaration.vis) {
            interface
                .foreign_functions
                .insert(id.clone(), function.clone());
            interface.unsafe_functions.insert(id.clone());
        }
        names.foreign_functions.insert(id.clone(), function);
        names.unsafe_functions.insert(id);
    }
    for (name, function) in &definitions {
        if function.sig.unsafety.is_some() {
            names
                .unsafe_functions
                .insert(names.local_functions[name].clone());
        }
    }
    let mut parameters = BTreeMap::new();
    for (name, function) in &definitions {
        let scope = method_names(&names, name);
        let (params, signature) = lower_fn_signature(function, &scope)?;
        let symbol = &names.local_functions[name];
        if signatures.insert(symbol.clone(), signature).is_some() {
            return Err(vec![unsupported_shape(
                format!("'{symbol}' is both imported and defined"),
                function.span(),
            )]);
        }
        parameters.insert(name.clone(), params);
    }

    if let Some(graph) = graph {
        let needed = layouts
            .structs
            .values()
            .flatten()
            .map(|field| &field.ty)
            .chain(
                layouts
                    .enums
                    .values()
                    .flatten()
                    .flat_map(|variant| &variant.payload),
            )
            .chain(signatures.values().flat_map(FnSignature::types))
            .cloned()
            .collect::<Vec<_>>();
        for ty in needed {
            graph.include(&ty, &mut layouts, file_span)?;
        }
        graph.record_layouts(&layouts);
    }
    for ty in names.local_types.values() {
        if let Some(derived) = layouts.derives.get(ty.named().unwrap()) {
            for capability in derived {
                if !layouts.supports(ty, *capability) {
                    return Err(vec![unsupported_shape(
                        format!("cannot derive {capability:?}: {ty:?} has an unsupported field or payload"),
                        file_span,
                    )]);
                }
            }
        }
    }
    let mut functions = BTreeMap::new();
    for (name, function) in definitions {
        let location = &locations[&name];
        names.module.clone_from(&location.module);
        let scope = method_names(&names, &name);
        let symbol = &names.local_functions[&name];
        let params = parameters.remove(&name).unwrap();
        let fact = lower_fact(
            &function,
            &location.file,
            &scope,
            symbol,
            params,
            &signatures,
            &layouts,
        )?;
        for (symbol, signature) in fact.extra_signatures {
            signatures.insert(symbol, signature);
        }
        layouts = fact.layouts.unwrap_or(layouts);
        let public = match receiver_types.get(&name).and_then(ValueType::named) {
            Some(id) if names.scopes.is_some() => {
                is_public(&function.vis) && names.exposed.contains(id)
            }
            _ => names.published(&name, &function.vis),
        };
        if public || conversions::is_symbol(symbol) {
            if function.sig.unsafety.is_some() {
                interface.unsafe_functions.insert(symbol.clone());
            }
            interface
                .functions
                .insert(symbol.clone(), fact.function.signature());
            if function.sig.receiver().is_some() {
                interface.methods.insert(symbol.clone());
            }
        }
        functions.insert(symbol.clone(), fact.function);
    }
    let mut external = signatures.clone();
    external.retain(|id, _| !functions.contains_key(id));
    let program = Program { functions, layouts };
    crate::validate::validate_module(&program, &external).map_err(|error| {
        vec![LoweringError::PostconditionViolated {
            detail: error.to_string(),
            span: to_provenance(&source.root, file_span).span,
        }]
    })?;
    interface.constructors.extend(
        names
            .constructors
            .iter()
            .filter(|(id, _)| {
                names.exposed.contains(*id) || public_types.iter().any(|ty| ty.named() == Some(*id))
            })
            .map(|(id, constructor)| (id.clone(), *constructor)),
    );

    for ty in public_types
        .iter()
        .chain(interface.functions.values().flat_map(FnSignature::types))
        .chain(
            interface
                .foreign_functions
                .values()
                .flat_map(|declaration| declaration.signature.types()),
        )
    {
        interface
            .layouts
            .include(ty, &program.layouts)
            .map_err(|error| vec![unsupported_shape(error, file_span)])?;
    }
    if let Some(graph) = graph {
        graph.include_public_schemes(&mut interface, &program.layouts, file_span)?;
    }
    names.self_type = None;
    names.defined_signatures = std::rc::Rc::new(signatures.clone());
    Ok((
        LoweredRustUnit { program, interface },
        Owner {
            names,
            locations,
            signatures,
            templates: generic_functions,
        },
    ))
}

struct LoweredFact {
    function: FnFact,
    extra_signatures: BTreeMap<String, FnSignature>,
    layouts: Option<crate::types::TypeLayouts>,
}

fn lower_fact(
    function: &ItemFn,
    source_file: &Path,
    names: &Names,
    symbol: &str,
    params: Vec<String>,
    signatures: &BTreeMap<String, FnSignature>,
    layouts: &crate::types::TypeLayouts,
) -> Result<LoweredFact, Vec<LoweringError>> {
    let signature = &signatures[symbol];
    let mut ctx = Ctx {
        source_file,
        params: params
            .iter()
            .enumerate()
            .map(|(i, name)| (name.clone(), i))
            .collect(),
        locals: BTreeMap::new(),
        param_origins: function
            .sig
            .inputs
            .iter()
            .enumerate()
            .filter_map(|(index, arg)| match arg {
                FnArg::Typed(arg) => Some((index, traits::type_parameter(&arg.ty, names)?)),
                FnArg::Receiver(_) if names.type_bounds.contains_key("Self") => {
                    Some((index, "Self".into()))
                }
                _ => None,
            })
            .collect(),
        param_element_origins: function
            .sig
            .inputs
            .iter()
            .enumerate()
            .filter_map(|(index, arg)| {
                let FnArg::Typed(arg) = arg else { return None };
                let ty = match arg.ty.as_ref() {
                    Type::Reference(reference) => reference.elem.as_ref(),
                    ty => ty,
                };
                let element = match ty {
                    Type::Array(array) => array.elem.as_ref(),
                    Type::Slice(slice) => slice.elem.as_ref(),
                    Type::Path(path)
                        if collections::builtin(&path.path, names).as_deref() == Some("Vec") =>
                    {
                        let args = &path.path.segments.last()?.arguments;
                        let syn::PathArguments::AngleBracketed(args) = args else {
                            return None;
                        };
                        let syn::GenericArgument::Type(ty) = args.args.first()? else {
                            return None;
                        };
                        ty
                    }
                    _ => return None,
                };
                Some((index, traits::type_parameter(element, names)?))
            })
            .collect(),
        local_origins: BTreeMap::new(),
        mutable_params: function
            .sig
            .inputs
            .iter()
            .enumerate()
            .filter_map(|(i, arg)| match arg {
                FnArg::Typed(arg) if mutable_binding(&arg.pat) => Some(i),
                FnArg::Receiver(arg) if arg.reference.is_none() && arg.mutability.is_some() => {
                    Some(i)
                }
                _ => None,
            })
            .collect(),
        mutable_locals: BTreeSet::new(),
        next_local: 0,
        unsafe_context: function.sig.unsafety.is_some(),
        function_return: true,
        loops: Vec::new(),
        names,
        types: crate::validate::TypeContext {
            function: symbol,
            signature,
            signatures: Cow::Borrowed(signatures),
            layouts: Cow::Borrowed(layouts),
            locals: BTreeMap::new(),
            returned_views: BTreeSet::new(),
            loops: Vec::new(),
        },
    };
    let body = lower_block(
        &function.block,
        &mut ctx,
        BlockEnd::Return(&signature.result),
    )?;
    let provenance = ctx.prov(function.span());
    let extra_signatures = match ctx.types.signatures {
        Cow::Borrowed(_) => BTreeMap::new(),
        Cow::Owned(mut all) => {
            all.retain(|id, _| !signatures.contains_key(id));
            all
        }
    };
    Ok(LoweredFact {
        function: FnFact {
            name: symbol.into(),
            params: params
                .into_iter()
                .zip(signature.params.iter().cloned())
                .collect(),
            return_type: signature.result.clone(),
            body,
            provenance,
        },
        extra_signatures,
        layouts: match ctx.types.layouts {
            Cow::Borrowed(_) => None,
            Cow::Owned(layouts) => Some(layouts),
        },
    })
}

#[derive(Clone, Copy)]
enum TypeItem<'a> {
    Struct(&'a syn::ItemStruct),
    Enum(&'a syn::ItemEnum),
}

impl<'a> TypeItem<'a> {
    fn span(self) -> Span {
        match self {
            Self::Struct(item) => item.span(),
            Self::Enum(item) => item.span(),
        }
    }

    fn visibility(self) -> &'a syn::Visibility {
        match self {
            Self::Struct(item) => &item.vis,
            Self::Enum(item) => &item.vis,
        }
    }
}

fn owned_name(unit: &str, name: &str) -> String {
    if unit.is_empty() {
        name.into()
    } else {
        format!("{unit}::{name}")
    }
}

fn short_name(id: &str) -> &str {
    id.rsplit("::").next().unwrap()
}

fn path_name(path: &syn::Path) -> Result<String, Vec<LoweringError>> {
    if path.segments.iter().any(|part| !part.arguments.is_empty()) {
        return Err(vec![unsupported("parameterized path", path.span())]);
    }
    let text = path
        .segments
        .iter()
        .map(|part| part.ident.to_string())
        .collect::<Vec<_>>()
        .join("::");
    Ok(if path.leading_colon.is_some() {
        format!("::{text}")
    } else {
        text
    })
}

#[derive(Clone)]
struct Location {
    module: String,
    file: PathBuf,
}

#[derive(Clone)]
struct Names<'a> {
    unit: String,
    local_types: BTreeMap<String, ValueType>,
    local_functions: BTreeMap<String, String>,
    unsafe_functions: BTreeSet<String>,
    foreign_functions: BTreeMap<String, crate::types::ForeignFunction>,
    imported_types: BTreeMap<String, ValueType>,
    imported_functions: BTreeMap<String, FnSignature>,
    defined_signatures: std::rc::Rc<BTreeMap<String, FnSignature>>,
    dependency_names: Option<RustDependencyNames>,
    type_uses: BTreeMap<String, ValueType>,
    function_uses: BTreeMap<String, String>,
    library_uses: BTreeMap<String, String>,
    self_type: Option<ValueType>,
    methods: BTreeSet<String>,
    graph: Option<&'a GenericGraph>,
    definition_scopes: generics::DefinitionScopes<'a>,
    generic_types: BTreeMap<String, String>,
    generic_functions: BTreeMap<String, String>,
    type_args: BTreeMap<String, ValueType>,
    const_args: BTreeMap<String, ConstantValue>,
    const_parameters: BTreeMap<String, (usize, ValueType)>,
    const_depth: usize,
    symbolic_self: Option<crate::types::TypePattern>,
    type_bounds: BTreeMap<String, BTreeSet<String>>,
    traits: BTreeMap<String, String>,
    module: String,
    scopes: Option<std::rc::Rc<ModuleScopes>>,
    resolution: Option<std::rc::Rc<modules::ResolvedCrates>>,
    external: std::sync::Arc<ExternalNames>,
    exposed: std::sync::Arc<BTreeSet<String>>,
    constructors: std::sync::Arc<BTreeMap<String, StructConstructor>>,
    field_access: std::sync::Arc<BTreeMap<String, BTreeMap<String, modules::Access>>>,
    method_access: std::sync::Arc<BTreeMap<String, modules::Access>>,
    declarations: std::rc::Rc<declarations::Declarations>,
    resolving_alias: Option<String>,
}

impl Names<'_> {
    fn in_definition(&self, unit: &str, module: &str) -> Self {
        let mut names = if unit == self.unit {
            self.clone()
        } else {
            self.definition_scopes.upgrade().unwrap().borrow()[unit].clone()
        };
        names.module = module.into();
        names.type_args.clear();
        names.const_args.clear();
        names.const_parameters.clear();
        names.symbolic_self = None;
        names.type_bounds.clear();
        names.self_type = None;
        names
    }

    fn with_receiver(mut self, ty: ValueType, declaration: Option<&str>) -> Self {
        self.self_type = Some(ty);
        self.type_bounds.remove("Self");
        if let Some(id) = declaration {
            self.type_bounds
                .insert("Self".into(), BTreeSet::from([id.into()]));
        }
        self
    }

    fn published(&self, name: &str, visibility: &syn::Visibility) -> bool {
        is_public(visibility)
            && self.scopes.as_ref().is_none_or(|scopes| {
                scopes.public(&self.module) || self.exposed.contains(&owned_name(&self.unit, name))
            })
    }

    fn scoped_path<'p>(
        &self,
        path: &'p str,
        span: Span,
    ) -> Result<Cow<'p, str>, Vec<LoweringError>> {
        self.resolve_path(path, span, Namespace::Type)
    }

    fn scoped_value_path<'p>(
        &self,
        path: &'p str,
        span: Span,
    ) -> Result<Cow<'p, str>, Vec<LoweringError>> {
        self.resolve_path(path, span, Namespace::Value)
    }

    fn resolve_path<'p>(
        &self,
        path: &'p str,
        span: Span,
        namespace: Namespace,
    ) -> Result<Cow<'p, str>, Vec<LoweringError>> {
        match &self.scopes {
            Some(scopes)
                if !matches!(path, "i32" | "i64" | "bool" | "Self")
                    && !path.starts_with("Self::")
                    && !self.type_args.contains_key(path) =>
            {
                let resolve = |name, namespace| {
                    if let Some(resolution) = &self.resolution {
                        if let Some(target) =
                            resolution.path(&self.unit, &self.module, name, span, namespace)?
                        {
                            return Ok(target);
                        }
                    }
                    scopes.path(
                        &self.unit,
                        &self.module,
                        &self.external,
                        name,
                        span,
                        namespace,
                    )
                };
                let resolved = resolve(path, namespace);
                resolved.map(Cow::Owned).map_err(|errors| {
                    let Some((owner, member)) = path.rsplit_once("::") else {
                        return errors;
                    };
                    let Ok(target) = resolve(owner, Namespace::Type) else {
                        return errors;
                    };
                    let Some(library_name) = target.strip_prefix("$lib::") else {
                        return errors;
                    };
                    if scopes.is_module(&self.unit, &self.external, &target) {
                        return errors;
                    }
                    vec![unsupported_shape(
                        format!(
                            "standard library associated item '{library_name}::{member}' is outside the owned subset"
                        ),
                        span,
                    )]
                })
            }
            None => Ok(modules::flat_library_path(&self.library_uses, path)
                .or_else(|| {
                    (namespace == Namespace::Value)
                        .then(|| self.external.value_exports.get(path))
                        .flatten()
                        .or_else(|| self.external.exports.get(path))
                        .cloned()
                })
                .map_or_else(|| Cow::Borrowed(path), Cow::Owned)),
            _ => Ok(Cow::Borrowed(path)),
        }
    }

    fn resolve<'n>(
        &self,
        keys: &'n BTreeMap<String, String>,
        path: &str,
        span: Span,
    ) -> Result<Option<&'n String>, Vec<LoweringError>> {
        if self.scopes.is_some() {
            Ok(keys.get(path))
        } else {
            generics::resolve(keys, path, span)
        }
    }

    fn visible_traits(&self) -> BTreeSet<String> {
        let local = self
            .traits
            .iter()
            .filter(|(key, id)| {
                if self.scopes.is_some() {
                    if self.unit.is_empty() {
                        return id.rsplit_once("::").map_or("", |(module, _)| module)
                            == self.module;
                    }
                    id.split_once("::").is_some_and(|(owner, item)| {
                        owner == self.unit
                            && item.rsplit_once("::").map_or("", |(parent, _)| parent)
                                == self.module
                    })
                } else {
                    *key != *id || (self.unit.is_empty() && !id.contains("::"))
                }
            })
            .map(|(_, id)| id);
        let imports = self
            .scopes
            .iter()
            .flat_map(|scopes| scopes.aliases(&self.module))
            .filter(|id| self.traits.contains_key(*id));
        local.chain(imports).cloned().collect()
    }

    fn local_key<'p>(&self, id: &'p str) -> &'p str {
        id.split_once("::")
            .filter(|(owner, _)| *owner == self.unit)
            .map_or(id, |(_, name)| name)
    }

    fn is_local_type(&self, id: &str) -> bool {
        if let Some((base, _)) = id.split_once('<') {
            return base
                .split_once("::")
                .is_some_and(|(owner, _)| owner == self.unit)
                && self
                    .generic_types
                    .get(base)
                    .is_some_and(|local| local == base);
        }
        self.local_types
            .get(self.local_key(id))
            .and_then(ValueType::named)
            == Some(id)
    }

    fn add_use(
        &mut self,
        item: &syn::ItemUse,
        selective: bool,
        interface: &mut PublicInterface,
    ) -> Result<(), Vec<LoweringError>> {
        let mut errors = Vec::new();
        reject_unsupported_attrs(&item.attrs, &mut errors);
        if !errors.is_empty() {
            return Err(errors);
        }
        let mut leaves = Vec::new();
        modules::use_leaves(item, &mut leaves);
        for (path, alias) in leaves {
            if let Some(target) = modules::flat_library_path(&self.library_uses, &path) {
                if let Some(alias) = alias.filter(|_| is_public(&item.vis)) {
                    interface
                        .exports
                        .insert(owned_name(&self.unit, &alias), target);
                }
                continue;
            }
            let normalized = path.strip_prefix("::").unwrap_or(&path);
            if let Some(alias) = alias {
                self.bind_flat_use(normalized, alias, item, selective, interface)?;
            } else {
                let children = self
                    .external
                    .exports
                    .keys()
                    .filter(|name| {
                        name.rsplit_once("::")
                            .is_some_and(|(parent, _)| parent == normalized)
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                if children.is_empty()
                    && !selective
                    && !self.external.exported_modules.contains(normalized)
                {
                    return Err(vec![unsupported_shape(
                        format!("unknown import module '{path}'"),
                        item.span(),
                    )]);
                }
                for child in children {
                    let alias = short_name(&child).to_owned();
                    self.bind_flat_use(&child, alias, item, selective, interface)?;
                }
            }
        }
        Ok(())
    }

    fn bind_flat_use(
        &mut self,
        path: &str,
        alias: String,
        item: &syn::ItemUse,
        selective: bool,
        interface: &mut PublicInterface,
    ) -> Result<(), Vec<LoweringError>> {
        let span = item.span();
        let local = path
            .strip_prefix("crate::")
            .or_else(|| path.strip_prefix("self::"));
        let canonical = local.map_or_else(|| path.to_owned(), |path| owned_name(&self.unit, path));
        let id = self
            .external
            .exports
            .get(&canonical)
            .cloned()
            .unwrap_or(canonical);
        let ty = self
            .imported_types
            .get(&id)
            .or_else(|| local.and_then(|path| self.local_types.get(path)));
        let function = self
            .external_function(&id)
            .or_else(|| local.and_then(|path| self.local_functions.get(path)))
            .cloned();
        let generic_ty = self.generic_types.get(&id).cloned();
        let generic_fn = self.generic_functions.get(&id).cloned();
        let trait_id = self.traits.get(&id).cloned();
        if ty.is_none()
            && function.is_none()
            && generic_ty.is_none()
            && generic_fn.is_none()
            && trait_id.is_none()
        {
            return if selective {
                Ok(())
            } else {
                Err(vec![unsupported_shape(
                    format!("unknown or private import '{path}'"),
                    span,
                )])
            };
        }
        for (found, aliases, local) in [
            (trait_id, &mut self.traits, false),
            (
                generic_ty,
                &mut self.generic_types,
                self.local_types.contains_key(&alias) || self.type_uses.contains_key(&alias),
            ),
            (
                generic_fn,
                &mut self.generic_functions,
                self.local_functions.contains_key(&alias)
                    || self.function_uses.contains_key(&alias),
            ),
        ] {
            if let Some(found) = found {
                if local || aliases.insert(alias.clone(), found).is_some() {
                    return Err(vec![unsupported_shape(
                        format!("duplicate name '{alias}'"),
                        span,
                    )]);
                }
            }
        }
        if let Some(ty) = ty {
            if self.local_types.contains_key(&alias)
                || self.type_uses.insert(alias.clone(), ty.clone()).is_some()
            {
                return Err(vec![unsupported_shape(
                    format!("duplicate type name '{alias}'"),
                    span,
                )]);
            }
        }
        if let Some(symbol) = function {
            if self.local_functions.contains_key(&alias)
                || self.function_uses.insert(alias.clone(), symbol).is_some()
            {
                return Err(vec![unsupported_shape(
                    format!("duplicate function name '{alias}'"),
                    span,
                )]);
            }
        }
        if is_public(&item.vis) {
            if local.is_some() {
                return Err(vec![unsupported(
                    "public local re-export requires a module scope",
                    span,
                )]);
            }
            interface.exports.insert(owned_name(&self.unit, &alias), id);
        }
        Ok(())
    }

    fn ty(&self, path: &str, span: Span) -> Result<ValueType, Vec<LoweringError>> {
        if path == "Self" {
            return self
                .self_type
                .clone()
                .ok_or_else(|| vec![unsupported_shape("Self is only available in an impl", span)]);
        }
        if let Some(ty) = self.type_args.get(path) {
            return Ok(ty.clone());
        }
        let path = self.scoped_path(path, span)?;
        let path = path.as_ref();
        let local = self.local_types.get(self.local_key(path));
        let found = if path.contains("::") {
            if local.and_then(ValueType::named) == Some(path) {
                local
            } else {
                self.imported_types.get(path)
            }
        } else if let Some(ty) = local.or_else(|| self.type_uses.get(path)) {
            Some(ty)
        } else if self.scopes.is_none() {
            unique_import(self.imported_types.keys(), path, span)?
                .map(|id| &self.imported_types[id])
        } else {
            None
        };
        found.cloned().ok_or_else(|| {
            let message = if let Some(name) = path.strip_prefix("$lib::") {
                format!("standard library type '{name}' is outside the owned subset")
            } else {
                format!("unknown or private type '{path}'")
            };
            vec![unsupported_shape(message, span)]
        })
    }

    fn external_function(&self, path: &str) -> Option<&String> {
        self.imported_functions
            .get_key_value(path)
            .map(|(name, _)| name)
            .or_else(|| self.dependency_names.as_ref()?.legacy_functions.get(path))
    }

    fn local_enum_prefix(&self, path: &str, span: Span) -> bool {
        let Some((prefix, _)) = path.rsplit_once("::") else {
            return false;
        };
        if self.scopes.is_none() && matches!(self.type_uses.get(prefix), Some(ValueType::Enum(_))) {
            return true;
        }
        self.ty(prefix, span)
            .is_ok_and(|ty| matches!(ty, ValueType::Enum(id) if self.is_local_type(&id)))
    }

    fn method_is_accessible(&self, symbol: &str) -> bool {
        self.scopes.is_none()
            || self
                .method_access
                .get(symbol)
                .is_none_or(|access| access.allows(&self.module))
    }

    fn local_const_function(&self, name: &str) -> Option<String> {
        self.declarations
            .const_functions
            .contains_key(name)
            .then(|| owned_name(&self.unit, name))
    }

    fn function(&self, path: &str, span: Span) -> Result<Option<String>, Vec<LoweringError>> {
        if let Some((prefix, member)) = path.rsplit_once("::") {
            if let Ok(ty) = self.ty(prefix, span) {
                if let Some(id) = ty.named() {
                    let symbol = format!("{id}::{member}");
                    if self.local_functions.contains_key(&symbol)
                        || self.imported_functions.contains_key(&symbol)
                    {
                        if !self.method_is_accessible(&symbol) {
                            return Err(vec![unsupported_shape(
                                format!("private associated function '{symbol}'"),
                                span,
                            )]);
                        }
                        return Ok(Some(symbol));
                    }
                }
            }
        }
        let normalized = self.scoped_value_path(path, span)?;
        let name = normalized.as_ref();
        let found = if name.contains("::") {
            self.local_functions
                .get(self.local_key(name))
                .filter(|_| owned_name(&self.unit, self.local_key(name)) == name)
                .or_else(|| self.external_function(name))
        } else if let Some(id) = self
            .local_functions
            .get(name)
            .or_else(|| self.function_uses.get(name))
        {
            Some(id)
        } else if self.scopes.is_none() {
            unique_import(
                self.imported_functions
                    .keys()
                    .filter(|id| id.matches("::").count() <= 1),
                name,
                span,
            )?
        } else {
            None
        };
        Ok(found.cloned())
    }
}

fn unique_import<'a>(
    ids: impl Iterator<Item = &'a String>,
    name: &str,
    span: Span,
) -> Result<Option<&'a String>, Vec<LoweringError>> {
    let mut candidates = ids.filter(|id| short_name(id) == name);
    let first = candidates.next();
    if let Some(second) = candidates.next() {
        return Err(vec![unsupported_shape(
            format!(
                "ambiguous name '{name}': '{}' and '{second}'",
                first.unwrap()
            ),
            span,
        )]);
    }
    Ok(first)
}

/// A selected definition pulls in only the local types it mentions and
/// their layout dependencies, allowing unrelated syntax elsewhere.
struct TypeReferences<'a> {
    unit: &'a str,
    names: BTreeSet<String>,
    constructors: &'a BTreeMap<String, StructConstructor>,
}

impl TypeReferences<'_> {
    fn add(&mut self, name: &str) {
        match name.split_once("::") {
            None => {
                self.names.insert(name.into());
            }
            Some((unit, name)) if unit == self.unit => {
                self.names.insert(name.into());
            }
            _ => {}
        }
    }
}

impl<'ast> Visit<'ast> for TypeReferences<'_> {
    fn visit_type_path(&mut self, path: &'ast syn::TypePath) {
        if let Ok(name) = path_name(&path.path) {
            self.add(&name);
        }
        syn::visit::visit_type_path(self, path);
    }

    fn visit_expr_struct(&mut self, expr: &'ast syn::ExprStruct) {
        if let Ok(name) = path_name(&expr.path) {
            self.add(&name);
        }
        syn::visit::visit_expr_struct(self, expr);
    }

    fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
        if let Ok(name) = path_name(&expr.path) {
            if self.constructors.contains_key(&name)
                || self
                    .constructors
                    .contains_key(&owned_name(self.unit, &name))
            {
                self.add(&name);
            } else if let Some((ty, _)) = name.rsplit_once("::") {
                self.add(ty);
            }
        }
        syn::visit::visit_expr_path(self, expr);
    }

    fn visit_pat_tuple_struct(&mut self, pat: &'ast syn::PatTupleStruct) {
        if let Ok(name) = path_name(&pat.path) {
            if let Some((ty, _)) = name.rsplit_once("::") {
                self.add(ty);
            }
        }
        syn::visit::visit_pat_tuple_struct(self, pat);
    }
}

fn is_public(vis: &syn::Visibility) -> bool {
    matches!(vis, syn::Visibility::Public(_))
}

fn struct_field_access(
    item: &syn::ItemStruct,
    module: &str,
) -> Result<BTreeMap<String, modules::Access>, Vec<LoweringError>> {
    item.fields
        .iter()
        .enumerate()
        .map(|(index, field)| {
            Ok((
                field_name(field, index),
                modules::access(&field.vis, module)?,
            ))
        })
        .collect()
}

fn field_name(field: &syn::Field, index: usize) -> String {
    field
        .ident
        .as_ref()
        .map_or_else(|| index.to_string(), ToString::to_string)
}

fn lower_struct(
    item: &syn::ItemStruct,
    names: &Names,
) -> Result<Vec<StructField>, Vec<LoweringError>> {
    if !item.generics.params.is_empty() || item.generics.where_clause.is_some() {
        return Err(vec![unsupported("generic struct", item.span())]);
    }
    item.fields
        .iter()
        .enumerate()
        .map(|(index, field)| {
            let mut errors = Vec::new();
            derives::reject_other_attrs(&field.attrs, &mut errors);
            if !errors.is_empty() {
                return Err(errors);
            }
            Ok(StructField {
                name: field_name(field, index),
                ty: lower_type(&field.ty, names)?,
                public: is_public(&field.vis),
            })
        })
        .collect()
}

fn lower_enum(item: &syn::ItemEnum, names: &Names) -> Result<Vec<EnumVariant>, Vec<LoweringError>> {
    struct Attributes(Vec<LoweringError>);
    impl<'ast> Visit<'ast> for Attributes {
        fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
            derives::reject_other_attrs(std::slice::from_ref(attr), &mut self.0);
        }
    }
    let mut attrs = Attributes(Vec::new());
    for variant in &item.variants {
        attrs.visit_variant(variant);
    }
    if !attrs.0.is_empty() {
        return Err(attrs.0);
    }
    if !item.generics.params.is_empty() || item.generics.where_clause.is_some() {
        return Err(vec![unsupported("generic enum", item.span())]);
    }
    item.variants
        .iter()
        .map(|variant| {
            if variant.discriminant.is_some() {
                return Err(vec![unsupported(
                    "explicit enum discriminant",
                    variant.span(),
                )]);
            }
            let field_names = match &variant.fields {
                syn::Fields::Named(fields) => Some(
                    fields
                        .named
                        .iter()
                        .map(|field| field.ident.as_ref().unwrap().to_string())
                        .collect(),
                ),
                _ => None,
            };
            let payload = match &variant.fields {
                syn::Fields::Unit => Vec::new(),
                fields => fields
                    .iter()
                    .map(|field| lower_type(&field.ty, names))
                    .collect::<Result<_, _>>()?,
            };
            Ok(EnumVariant {
                name: variant.ident.to_string(),
                payload,
                field_names,
            })
        })
        .collect()
}

/// Qualified paths bypass the local generic type namespace.
fn lexical_type_segment(ty: &Type) -> Option<&syn::PathSegment> {
    let Type::Path(path) = ty else { return None };
    (path.qself.is_none() && path.path.leading_colon.is_none() && path.path.segments.len() == 1)
        .then(|| path.path.segments.first().unwrap())
}

fn lower_type(ty: &Type, names: &Names) -> Result<ValueType, Vec<LoweringError>> {
    if let Some(segment) = lexical_type_segment(ty) {
        let name = segment.ident.to_string();
        if let Some(ty) = names.type_args.get(&name) {
            if !segment.arguments.is_empty() {
                return Err(vec![unsupported(
                    "arguments on a generic type parameter",
                    segment.span(),
                )]);
            }
            return Ok(ty.clone());
        }
    }
    if let Type::Reference(reference) = ty {
        if reference.lifetime.is_none()
            && lexical_type_segment(&reference.elem)
                .is_some_and(|segment| names.type_args.contains_key(&segment.ident.to_string()))
        {
            return Ok(ValueType::reference(
                lower_type(&reference.elem, names)?,
                reference.mutability.is_some(),
            ));
        }
    }
    if let Some(ty) = pointers::c_type(ty, names)? {
        return Ok(ty);
    }
    if let Some(ty) = io::type_shape(
        ty,
        names,
        |ty| lower_type(ty, names),
        |ty| ty,
        crate::types::IoOp::result,
    )? {
        return Ok(ty);
    }
    if let Some(ty) = objects::type_of(ty, names)? {
        return Ok(ty);
    }
    if let Some(ty) = collections::type_pattern(ty, names, |ty| lower_type(ty, names))? {
        return Ok(ty.concrete());
    }
    match ty {
        Type::Tuple(tuple) if tuple.elems.is_empty() => Ok(ValueType::Unit),
        Type::Tuple(tuple) if tuple.elems.len() >= 2 => tuple
            .elems
            .iter()
            .map(|ty| lower_type(ty, names))
            .collect::<Result<_, _>>()
            .map(ValueType::Tuple),
        Type::Ptr(pointer) => Ok(ValueType::RawPtr(
            Box::new(lower_type(&pointer.elem, names)?),
            pointer.mutability.is_some(),
        )),
        Type::Reference(reference) if reference.lifetime.is_none() => Ok(ValueType::reference(
            lower_type(&reference.elem, names)?,
            reference.mutability.is_some(),
        )),
        Type::Path(path) => {
            if let Some(ty) = traits::concrete_projection(path, names)? {
                return Ok(ty);
            }
            if path.qself.is_some() {
                return Err(vec![unsupported("qualified type path", path.span())]);
            }
            if let Some(ident) = path.path.get_ident() {
                if let Some(ty) = ValueType::primitive(&ident.to_string()) {
                    return Ok(ty);
                }
            }
            if let Some(ty) = declarations::concrete_alias(&path.path, names)? {
                return Ok(ty);
            }
            if let Some((kind, args)) = values::prelude_type(&path.path, names)? {
                let args = args
                    .into_iter()
                    .map(|ty| lower_type(ty, names))
                    .collect::<Result<_, _>>()?;
                return Ok(kind.concrete(args));
            }
            if let Some(ty) = generics::concrete_type_path(&path.path, names)? {
                return Ok(ty);
            }
            let (base, args) = generics::split_path(&path.path)?;
            if args.is_some() {
                if let Ok(resolved) = names.scoped_path(&base, ty.span()) {
                    if let Some(name) = resolved.strip_prefix("$lib::") {
                        return Err(vec![unsupported_shape(
                            format!("standard library type '{name}' is outside the owned subset"),
                            ty.span(),
                        )]);
                    }
                }
                return Err(vec![unsupported("parameterized path", path.span())]);
            }
            names.ty(&base, ty.span())
        }
        _ => Err(vec![unsupported(
            "type outside the owned value subset",
            ty.span(),
        )]),
    }
}

fn check_fn_shape(item: &ItemFn) -> Result<(), Vec<LoweringError>> {
    struct Attributes(Vec<LoweringError>);
    impl<'ast> Visit<'ast> for Attributes {
        fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
            reject_unsupported_attrs(std::slice::from_ref(attr), &mut self.0);
        }
    }
    let mut attrs = Attributes(Vec::new());
    attrs.visit_item_fn(item);
    if !attrs.0.is_empty() {
        return Err(attrs.0);
    }
    let sig = &item.sig;
    if sig.asyncness.is_some() || sig.abi.is_some() || sig.variadic.is_some() {
        return Err(vec![unsupported(
            "function signature outside the owned subset",
            sig.span(),
        )]);
    }
    Ok(())
}

fn lower_fn_signature(
    item: &ItemFn,
    scope: &Names,
) -> Result<(Vec<String>, FnSignature), Vec<LoweringError>> {
    check_fn_shape(item)?;
    let sig = &item.sig;
    if !sig.generics.params.is_empty() || sig.generics.where_clause.is_some() {
        return Err(vec![unsupported(
            "generic functions require source graph lowering",
            sig.span(),
        )]);
    }
    let mut names = Vec::new();
    let mut params = Vec::new();
    for arg in &sig.inputs {
        let (name, ty) = match arg {
            FnArg::Typed(arg) => (binding_name(&arg.pat)?, lower_type(&arg.ty, scope)?),
            FnArg::Receiver(receiver) if receiver.colon_token.is_none() => {
                let ty = scope.ty("Self", receiver.span())?;
                let ty = match &receiver.reference {
                    Some((_, None)) => ValueType::reference(ty, receiver.mutability.is_some()),
                    None => ty,
                    _ => {
                        return Err(vec![unsupported(
                            "receiver with an explicit lifetime",
                            receiver.span(),
                        )])
                    }
                };
                ("self".into(), ty)
            }
            _ => return Err(vec![unsupported("explicit receiver type", arg.span())]),
        };
        if names.contains(&name) {
            return Err(vec![unsupported_shape(
                format!("duplicate parameter '{name}'"),
                arg.span(),
            )]);
        }
        names.push(name);
        params.push(ty);
    }
    let result = match &sig.output {
        ReturnType::Type(_, ty) => lower_type(ty, scope)?,
        ReturnType::Default => ValueType::Unit,
    };
    Ok((names, FnSignature { params, result }))
}

fn binding_name(pat: &Pat) -> Result<String, Vec<LoweringError>> {
    if let Pat::Ident(ident) = pat {
        if ident.by_ref.is_none() && ident.subpat.is_none() {
            return Ok(ident.ident.to_string());
        }
    }
    Err(vec![unsupported(
        "non-identifier binding pattern",
        pat.span(),
    )])
}

fn mutable_binding(pat: &Pat) -> bool {
    matches!(pat, Pat::Ident(ident) if ident.mutability.is_some())
}

struct Ctx<'a, 'g> {
    source_file: &'a Path,
    params: BTreeMap<String, usize>,
    locals: BTreeMap<String, LocalId>,
    next_local: u32,
    param_origins: BTreeMap<usize, String>,
    param_element_origins: BTreeMap<usize, String>,
    local_origins: BTreeMap<LocalId, String>,
    mutable_params: BTreeSet<usize>,
    mutable_locals: BTreeSet<LocalId>,
    names: &'a Names<'g>,
    types: crate::validate::TypeContext<'a>,
    loops: Vec<LoopContext>,
    unsafe_context: bool,
    function_return: bool,
}

struct LoopContext {
    conditional: bool,
    result: Option<ValueType>,
}

impl Ctx<'_, '_> {
    fn require_unsafe(&self, operation: &str, span: Span) -> Result<(), Vec<LoweringError>> {
        if self.unsafe_context {
            Ok(())
        } else {
            Err(vec![unsupported_shape(
                format!("{operation} requires an unsafe context"),
                span,
            )])
        }
    }

    fn unsafe_block(
        &mut self,
        block: &Block,
        end: BlockEnd<'_>,
    ) -> Result<Stmt, Vec<LoweringError>> {
        let previous = std::mem::replace(&mut self.unsafe_context, true);
        let result = lower_block(block, self, end);
        self.unsafe_context = previous;
        result
    }

    fn check_call_safety(&self, symbol: &str, span: Span) -> Result<(), Vec<LoweringError>> {
        if self.names.unsafe_functions.contains(symbol) {
            self.require_unsafe(&format!("call to unsafe function '{symbol}'"), span)?;
        }
        Ok(())
    }

    fn prov(&self, span: Span) -> Provenance {
        to_provenance(self.source_file, span)
    }

    fn load_layout(&mut self, ty: &ValueType, span: Span) -> Result<(), Vec<LoweringError>> {
        for child in ty.referent().structural_children() {
            self.load_layout(child, span)?;
        }
        if let Some(id) = ty.referent().named() {
            if let Some(layout) = crate::types::IoOp::builtin_layout(id) {
                for field in &layout {
                    self.load_layout(&field.ty, span)?;
                }
                self.types
                    .layouts
                    .to_mut()
                    .structs
                    .entry(id.to_owned())
                    .or_insert(layout);
                return Ok(());
            }
        }
        if let (Some(graph), Some(id)) = (self.names.graph, ty.referent().named()) {
            if !self.types.layouts.structs.contains_key(id)
                && !self.types.layouts.enums.contains_key(id)
            {
                graph.include(ty, self.types.layouts.to_mut(), span)?;
            }
        }
        Ok(())
    }

    fn fresh_local(&mut self) -> LocalId {
        let id = LocalId(self.next_local);
        self.next_local += 1;
        id
    }

    fn signature(&mut self, symbol: &str, span: Span) -> Result<FnSignature, Vec<LoweringError>> {
        let signature = self.types.signatures.get(symbol).cloned().ok_or_else(|| {
            vec![unsupported_shape(
                format!("missing signature for '{symbol}'"),
                span,
            )]
        })?;
        for ty in signature.types() {
            self.load_layout(ty, span)?;
        }
        Ok(signature)
    }

    fn type_of(&mut self, expr: &Expr, span: Span) -> Result<ValueType, Vec<LoweringError>> {
        self.types
            .expr(expr)
            .map_err(|err| vec![unsupported_shape(err.to_string(), span)])
    }

    fn require_type(
        &mut self,
        expected: &ValueType,
        expr: &Expr,
        span: Span,
    ) -> Result<(), Vec<LoweringError>> {
        let actual = self.type_of(expr, span)?;
        self.types
            .require(expected, actual)
            .map_err(|err| vec![unsupported_shape(err.to_string(), span)])
    }

    fn type_parameter(&self, expr: &Expr) -> Option<&str> {
        match expr {
            Expr::Param(index, _) => self.param_origins.get(index).map(String::as_str),
            Expr::Local(index, _) => self.local_origins.get(index).map(String::as_str),
            Expr::Borrow(inner, ..) | Expr::Deref(inner, _) => self.type_parameter(inner),
            Expr::Collection(CollectionOp::Index, args, _) => self.type_parameter(&args[0]),
            _ => None,
        }
    }

    fn element_type_parameter(&self, expr: &Expr) -> Option<&str> {
        match expr {
            Expr::Param(index, _) => self.param_element_origins.get(index).map(String::as_str),
            Expr::Borrow(base, ..) | Expr::Deref(base, _) => self.element_type_parameter(base),
            Expr::Collection(CollectionOp::View { .. }, args, _) => {
                self.element_type_parameter(&args[0])
            }
            _ => None,
        }
    }

    fn restore_local(&mut self, name: String, id: LocalId, previous: Option<LocalId>) {
        self.local_origins.remove(&id);
        self.mutable_locals.remove(&id);
        self.types.locals.remove(&id);
        if let Some(previous) = previous {
            self.locals.insert(name, previous);
        } else {
            self.locals.remove(&name);
        }
    }

    fn field_is_accessible(&self, name: &str, field: &StructField) -> bool {
        if self.names.scopes.is_some() && self.names.is_local_type(name) {
            let definition = name.split_once('<').map_or(name, |(base, _)| base);
            return self
                .names
                .field_access
                .get(definition)
                .and_then(|fields| fields.get(&field.name))
                .is_some_and(|access| access.allows(&self.names.module));
        }
        self.names.is_local_type(name)
            || (field.public && !self.types.layouts.private.contains(name))
    }

    fn place(&mut self, expr: &Expr, mutable: bool, span: Span) -> Result<(), Vec<LoweringError>> {
        let allowed = match expr {
            Expr::Local(id, _) => !mutable || self.mutable_locals.contains(id),
            Expr::Param(index, _) => !mutable || self.mutable_params.contains(index),
            Expr::Field(base, ..) | Expr::TupleField(base, ..) => {
                return self.place(base, mutable, span)
            }
            Expr::Collection(CollectionOp::Index, args, _) => {
                match self.type_of(&args[0], span)? {
                    ValueType::Ref {
                        mutable: writable, ..
                    }
                    | ValueType::Slice(_, writable) => !mutable || writable,
                    _ => return self.place(&args[0], mutable, span),
                }
            }
            Expr::Deref(reference, _) => match self.type_of(reference, span)? {
                ValueType::Ref {
                    mutable: writable, ..
                } => !mutable || writable,
                ValueType::RawPtr(_, writable) => !mutable || writable,
                ValueType::Boxed(_) => return self.place(reference, mutable, span),
                ValueType::Shared(kind, _) => {
                    if mutable && kind.deref_mutability() == Some(true) {
                        return if self.place(reference, false, span).is_ok() {
                            self.place(reference, true, span)
                        } else {
                            Ok(())
                        };
                    }
                    !mutable && kind.deref_mutability().is_some()
                }
                _ => false,
            },
            _ => false,
        };
        if allowed {
            return Ok(());
        }
        Err(vec![unsupported_shape(
            if mutable {
                "expected a mutable place"
            } else {
                "expected an addressable place"
            },
            span,
        )])
    }
}

#[derive(Clone, Copy)]
enum BlockEnd<'a> {
    Return(&'a ValueType),
    Value(Option<&'a ValueType>),
    Branch,
}

impl<'a> BlockEnd<'a> {
    fn expected(self) -> Option<&'a ValueType> {
        match self {
            Self::Return(ty) => Some(ty),
            Self::Value(ty) => ty,
            Self::Branch => Some(&ValueType::Unit),
        }
    }

    fn finish(self, provenance: Provenance, span: Span) -> Result<Stmt, Vec<LoweringError>> {
        match self {
            Self::Return(ValueType::Unit) | Self::Value(_) => Ok(Stmt::ReturnUnit(provenance)),
            Self::Branch => Ok(Stmt::Fallthrough(provenance)),
            Self::Return(_) => Err(vec![unsupported_shape(
                "block has no value to return",
                span,
            )]),
        }
    }
}

enum Prefix {
    Let {
        binding: Option<(String, Option<LocalId>)>,
        id: LocalId,
        value: Expr,
        provenance: Provenance,
    },
    Eval(Expr, Provenance),
    If(Branches),
}

fn lower_binding(
    pat: &Pat,
    value: Expr,
    ty: ValueType,
    origin: Option<String>,
    prefixes: &mut Vec<Prefix>,
    seen: &mut BTreeSet<String>,
    ctx: &mut Ctx,
) -> Result<(), Vec<LoweringError>> {
    let provenance = ctx.prov(pat.span());
    match pat {
        Pat::Wild(_) => prefixes.push(Prefix::Eval(value, provenance)),
        Pat::Tuple(pattern) => {
            let ValueType::Tuple(fields) = ty else {
                return Err(vec![unsupported_shape(
                    "tuple pattern requires a tuple",
                    pat.span(),
                )]);
            };
            if pattern.elems.len() != fields.len() {
                return Err(vec![unsupported_shape(
                    "tuple pattern arity mismatch",
                    pat.span(),
                )]);
            }
            let id = ctx.fresh_local();
            let base = Expr::Local(id, provenance.clone());
            prefixes.push(Prefix::Let {
                binding: None,
                id,
                value,
                provenance,
            });
            for (index, (pat, ty)) in pattern.elems.iter().zip(fields).enumerate() {
                let field = Expr::TupleField(Box::new(base.clone()), index, ctx.prov(pat.span()));
                lower_binding(pat, field, ty, None, prefixes, seen, ctx)?;
            }
        }
        Pat::Struct(pattern) if pattern.qself.is_none() => {
            let (_, fields) = patterns::named_fields(pattern, &ty, ctx)?;
            let id = ctx.fresh_local();
            let base = Expr::Local(id, provenance.clone());
            prefixes.push(Prefix::Let {
                binding: None,
                id,
                value,
                provenance,
            });
            for (_, field, ty) in fields {
                let name = field.member.to_token_stream().to_string();
                let projected = Expr::Field(Box::new(base.clone()), name, ctx.prov(field.span()));
                lower_binding(&field.pat, projected, ty, None, prefixes, seen, ctx)?;
            }
        }
        Pat::TupleStruct(pattern) if pattern.qself.is_none() => {
            let path = path_name(&pattern.path)?;
            let fields =
                struct_pattern_fields(&path, &ty, StructConstructor::Tuple, ctx, pat.span())?;
            if pattern.elems.len() != fields.len() {
                return Err(vec![unsupported_shape(
                    "tuple struct pattern arity mismatch",
                    pat.span(),
                )]);
            }
            let id = ctx.fresh_local();
            let base = Expr::Local(id, provenance.clone());
            prefixes.push(Prefix::Let {
                binding: None,
                id,
                value,
                provenance,
            });
            for (pat, field) in pattern.elems.iter().zip(fields) {
                let projected =
                    Expr::Field(Box::new(base.clone()), field.name, ctx.prov(pat.span()));
                lower_binding(pat, projected, field.ty, None, prefixes, seen, ctx)?;
            }
        }
        Pat::Path(path) if path.qself.is_none() => {
            let path = path_name(&path.path)?;
            struct_pattern_fields(&path, &ty, StructConstructor::Unit, ctx, pat.span())?;
            prefixes.push(Prefix::Eval(value, provenance));
        }
        Pat::Ident(ident)
            if ident.by_ref.is_none()
                && ident.mutability.is_none()
                && ident.subpat.is_none()
                && ctx
                    .names
                    .ty(&ident.ident.to_string(), pat.span())
                    .is_ok_and(|ty| {
                        ty.named().is_some_and(|id| {
                            ctx.names.constructors.get(id) == Some(&StructConstructor::Unit)
                        })
                    }) =>
        {
            struct_pattern_fields(
                &ident.ident.to_string(),
                &ty,
                StructConstructor::Unit,
                ctx,
                pat.span(),
            )?;
            prefixes.push(Prefix::Eval(value, provenance));
        }
        _ => {
            let name = binding_name(pat)?;
            if !seen.insert(name.clone()) {
                return Err(vec![unsupported_shape(
                    format!("duplicate binding '{name}'"),
                    pat.span(),
                )]);
            }
            let id = ctx.fresh_local();
            if let Some(origin) = origin {
                ctx.local_origins.insert(id, origin);
            }
            let previous = ctx.locals.insert(name.clone(), id);
            ctx.types.locals.insert(id, ty);
            if mutable_binding(pat) {
                ctx.mutable_locals.insert(id);
            }
            prefixes.push(Prefix::Let {
                binding: Some((name, previous)),
                id,
                value,
                provenance,
            });
        }
    }
    Ok(())
}

fn struct_pattern_fields(
    path: &str,
    ty: &ValueType,
    constructor: StructConstructor,
    ctx: &mut Ctx,
    span: Span,
) -> Result<Vec<StructField>, Vec<LoweringError>> {
    let expected = ctx.names.ty(path, span)?;
    if *ty != expected
        || !ty
            .named()
            .is_some_and(|id| ctx.names.constructors.get(id) == Some(&constructor))
    {
        return Err(vec![unsupported_shape(
            format!("struct pattern '{path}' does not match {ty:?}"),
            span,
        )]);
    }
    ctx.load_layout(ty, span)?;
    let name = ty.named().unwrap();
    let fields = &ctx.types.layouts.structs[name];
    if fields
        .iter()
        .any(|field| !ctx.field_is_accessible(name, field))
    {
        return Err(vec![unsupported_shape(
            format!("private field in pattern '{path}'"),
            span,
        )]);
    }
    Ok(fields.clone())
}

fn lower_break(expr: &syn::ExprBreak, ctx: &mut Ctx) -> Result<Stmt, Vec<LoweringError>> {
    let span = expr.span();
    if expr.label.is_some() {
        return Err(vec![unsupported("labeled break", span)]);
    }
    let frame = ctx
        .loops
        .last()
        .ok_or_else(|| vec![unsupported_shape("break outside a loop", span)])?;
    if frame.conditional && expr.expr.is_some() {
        return Err(vec![unsupported_shape(
            "while cannot break with a value",
            span,
        )]);
    }
    let expected = frame.result.clone();
    let provenance = ctx.prov(span);
    let value = match &expr.expr {
        Some(value) => lower_expr(value, ctx, expected.as_ref())?,
        None => Expr::Unit(provenance.clone()),
    };
    let actual = ctx.type_of(&value, span)?;
    if expected.as_ref().is_some_and(|ty| *ty != actual) {
        return Err(vec![unsupported_shape(
            format!(
                "loop break value has type {actual:?}, expected {:?}",
                expected.unwrap()
            ),
            span,
        )]);
    }
    ctx.loops.last_mut().unwrap().result = Some(actual);
    Ok(Stmt::Break(value, provenance))
}

fn lower_loop(
    condition: Option<&SynExpr>,
    body: &Block,
    label: Option<&syn::Label>,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
    span: Span,
) -> Result<Expr, Vec<LoweringError>> {
    if label.is_some() {
        return Err(vec![unsupported("labeled loop", span)]);
    }
    let condition = condition
        .map(|expr| -> Result<_, Vec<LoweringError>> {
            let flag = lower_expr(expr, ctx, Some(&ValueType::Bool))?;
            ctx.require_type(&ValueType::Bool, &flag, expr.span())?;
            Ok(Box::new(flag))
        })
        .transpose()?;
    ctx.loops.push(LoopContext {
        conditional: condition.is_some(),
        result: if condition.is_some() {
            Some(ValueType::Unit)
        } else {
            expected.cloned()
        },
    });
    let body = lower_block(body, ctx, BlockEnd::Branch);
    let result = ctx.loops.pop().unwrap().result.unwrap_or(ValueType::Unit);
    Ok(Expr::Loop {
        condition,
        body: Box::new(body?),
        result,
        provenance: ctx.prov(span),
    })
}

fn lower_block(
    block: &Block,
    ctx: &mut Ctx,
    end: BlockEnd<'_>,
) -> Result<Stmt, Vec<LoweringError>> {
    let mut prefixes = Vec::new();
    let mut tail = None;
    let expected = end.expected();
    for (index, stmt) in block.stmts.iter().enumerate() {
        let last = index + 1 == block.stmts.len();
        match stmt {
            SynStmt::Local(local) => {
                let (pat, annotation) = match &local.pat {
                    Pat::Type(typed) => {
                        (typed.pat.as_ref(), Some(lower_type(&typed.ty, ctx.names)?))
                    }
                    pat => (pat, None),
                };
                if let Some(ty) = &annotation {
                    ctx.load_layout(ty, local.span())?;
                }
                let init = local.init.as_ref().ok_or_else(|| {
                    vec![unsupported_shape(
                        "let binding with no initializer",
                        local.span(),
                    )]
                })?;
                if init.diverge.is_some() {
                    return Err(vec![unsupported("let-else", local.span())]);
                }
                let rest = &block.stmts[index + 1..];
                let annotation = annotation
                    .or_else(|| {
                        collections::infer_vec_binding(pat, &init.expr, rest, expected, ctx)
                    })
                    .or_else(|| library::infer_binding(pat, &init.expr, rest, expected, ctx));
                let value = lower_expr(&init.expr, ctx, annotation.as_ref())?;
                let ty = ctx.type_of(&value, init.expr.span())?;
                if let Some(annotation) = annotation {
                    ctx.types
                        .require(&annotation, ty.clone())
                        .map_err(|error| {
                            vec![unsupported_shape(error.to_string(), local.span())]
                        })?;
                }
                let origin = match &local.pat {
                    Pat::Type(typed) => traits::type_parameter(&typed.ty, ctx.names),
                    _ => ctx.type_parameter(&value).map(str::to_owned),
                };
                lower_binding(
                    pat,
                    value,
                    ty,
                    origin,
                    &mut prefixes,
                    &mut BTreeSet::new(),
                    ctx,
                )?;
            }
            SynStmt::Expr(SynExpr::Break(expr), _) => {
                let stmt = lower_break(expr, ctx)?;
                if !last || matches!(end, BlockEnd::Value(_)) {
                    return Err(vec![unsupported(
                        "break followed by more code in the same block",
                        expr.span(),
                    )]);
                }
                tail = Some(stmt);
            }
            SynStmt::Expr(SynExpr::Continue(expr), _) => {
                if ctx.loops.is_empty() {
                    return Err(vec![unsupported_shape(
                        "continue outside a loop",
                        expr.span(),
                    )]);
                }
                if expr.label.is_some() || !last || matches!(end, BlockEnd::Value(_)) {
                    return Err(vec![unsupported(
                        "labeled continue or continue followed by more code in the same block",
                        expr.span(),
                    )]);
                }
                tail = Some(Stmt::Continue(ctx.prov(expr.span())));
            }
            SynStmt::Expr(SynExpr::Return(ret), _) => {
                if !ctx.function_return {
                    return Err(vec![unsupported("return inside a closure", ret.span())]);
                }
                if !last {
                    return Err(vec![unsupported_shape(
                        "statement after an unconditional return",
                        ret.span(),
                    )]);
                }
                if let BlockEnd::Value(expected) = end {
                    let span = ret.span();
                    let expr = lower_return_expr(ret, ctx, expected)?;
                    tail = Some(Stmt::Return(expr, ctx.prov(span)));
                    continue;
                }
                let return_type = ctx.types.signature.result.clone();
                let provenance = ctx.prov(ret.span());
                tail = Some(match &ret.expr {
                    Some(expr) => {
                        Stmt::Return(lower_expr(expr, ctx, Some(&return_type))?, provenance)
                    }
                    None => Stmt::ReturnUnit(provenance),
                });
            }
            SynStmt::Expr(SynExpr::If(expr), semi) if matches!(&*expr.cond, SynExpr::Let(_)) => {
                let tail_value = last && semi.is_none();
                let stmt_mode = !tail_value
                    || matches!(end, BlockEnd::Branch | BlockEnd::Return(ValueType::Unit));
                let value = patterns::if_let(
                    expr,
                    ctx,
                    if tail_value {
                        expected
                    } else {
                        Some(&ValueType::Unit)
                    },
                    stmt_mode,
                )?;
                let provenance = ctx.prov(expr.span());
                if tail_value && !matches!(end, BlockEnd::Branch) {
                    tail = Some(Stmt::Return(value, provenance));
                } else {
                    prefixes.push(Prefix::Eval(value, provenance));
                }
            }
            SynStmt::Expr(SynExpr::Unsafe(expr), None) if last => {
                tail = Some(ctx.unsafe_block(&expr.block, end)?);
            }
            SynStmt::Expr(SynExpr::Unsafe(expr), _) => {
                let body = ctx.unsafe_block(&expr.block, BlockEnd::Branch)?;
                prefixes.push(Prefix::Eval(
                    Expr::Branch(Box::new(body), ctx.prov(expr.span())),
                    ctx.prov(expr.span()),
                ));
            }
            SynStmt::Expr(SynExpr::If(expr), semi) if last && semi.is_none() => {
                tail = Some(lower_branches(expr, ctx, end)?.finish());
            }
            SynStmt::Expr(SynExpr::If(expr), _) => {
                prefixes.push(Prefix::If(lower_branches(expr, ctx, BlockEnd::Branch)?));
            }
            SynStmt::Expr(expr, semi)
                if last
                    && (semi.is_none()
                        || matches!(expr, SynExpr::Macro(mac) if io::is_panic(&mac.mac))) =>
            {
                let value = lower_expr(expr, ctx, expected)?;
                let provenance = ctx.prov(expr.span());
                tail = Some(match end {
                    BlockEnd::Return(_) | BlockEnd::Value(_) => Stmt::Return(value, provenance),
                    BlockEnd::Branch => {
                        ctx.require_type(&ValueType::Unit, &value, expr.span())?;
                        Stmt::Eval {
                            expr: value,
                            body: Box::new(Stmt::Fallthrough(provenance.clone())),
                            provenance,
                        }
                    }
                });
            }
            SynStmt::Expr(
                expr @ (SynExpr::Match(_)
                | SynExpr::Loop(_)
                | SynExpr::While(_)
                | SynExpr::ForLoop(_)
                | SynExpr::Block(_)),
                None,
            ) => {
                let expected = (!matches!(expr, SynExpr::Loop(_))).then_some(&ValueType::Unit);
                let value = lower_expr(expr, ctx, expected)?;
                if let Some(expected) = expected {
                    ctx.require_type(expected, &value, expr.span())?;
                }
                prefixes.push(Prefix::Eval(value, ctx.prov(expr.span())));
            }
            SynStmt::Expr(expr, Some(_)) => {
                prefixes.push(Prefix::Eval(
                    lower_expr(expr, ctx, None)?,
                    ctx.prov(expr.span()),
                ));
            }
            other => {
                return Err(vec![unsupported(
                    "statement outside the owned subset",
                    other.span(),
                )])
            }
        }
    }
    let body = match tail {
        Some(tail) => tail,
        None => end.finish(ctx.prov(block.span()), block.span())?,
    };
    Ok(finish_prefixes(body, prefixes, ctx))
}

fn finish_prefixes(mut body: Stmt, prefixes: Vec<Prefix>, ctx: &mut Ctx) -> Stmt {
    for prefix in prefixes.into_iter().rev() {
        body = match prefix {
            Prefix::Let {
                binding,
                id,
                value,
                provenance,
            } => {
                if let Some((name, previous)) = binding {
                    ctx.restore_local(name, id, previous);
                }
                Stmt::Let {
                    local: id,
                    value,
                    body: Box::new(body),
                    provenance,
                }
            }
            Prefix::Eval(expr, provenance) => Stmt::Eval {
                expr,
                body: Box::new(body),
                provenance,
            },
            Prefix::If(Branches {
                cond,
                then,
                els,
                provenance,
            }) => Stmt::IfThen {
                cond,
                then,
                els,
                next: Box::new(body),
                provenance,
            },
        };
    }
    body
}

struct Branches {
    cond: Expr,
    then: Box<Stmt>,
    els: Box<Stmt>,
    provenance: Provenance,
}

impl Branches {
    fn finish(self) -> Stmt {
        Stmt::If {
            cond: self.cond,
            then: self.then,
            els: self.els,
            provenance: self.provenance,
        }
    }
}

fn lower_branches(
    expr: &ExprIf,
    ctx: &mut Ctx,
    end: BlockEnd<'_>,
) -> Result<Branches, Vec<LoweringError>> {
    let cond = lower_expr(&expr.cond, ctx, Some(&ValueType::Bool))?;
    let then = lower_block(&expr.then_branch, ctx, end)?;
    let provenance = ctx.prov(expr.span());
    let els = match &expr.else_branch {
        None => end.finish(provenance.clone(), expr.span())?,
        Some((_, expr)) => match expr.as_ref() {
            SynExpr::Block(block) if block.label.is_none() => lower_block(&block.block, ctx, end)?,
            SynExpr::If(inner) => lower_block(&syn::parse_quote!({ #inner }), ctx, end)?,
            other => return Err(vec![unsupported("else-branch shape", other.span())]),
        },
    };
    let (cond, then, els) = match cond {
        Expr::BoolNot(inner, _) => (*inner, els, then),
        cond => (cond, then, els),
    };
    Ok(Branches {
        cond,
        then: Box::new(then),
        els: Box::new(els),
        provenance,
    })
}

fn integer_literal(
    lit: &syn::LitInt,
    negate: bool,
    expected: Option<&ValueType>,
    provenance: Provenance,
    span: Span,
) -> Result<Expr, Vec<LoweringError>> {
    let width = if lit.suffix().is_empty() {
        expected
            .and_then(ValueType::integer)
            .unwrap_or(IntWidth::I32)
    } else {
        IntWidth::from_name(lit.suffix()).ok_or_else(|| {
            vec![unsupported(
                "integer literal suffix outside the owned integer types",
                span,
            )]
        })?
    };
    let digits = lit.base10_digits();
    let (digits, negate) = digits
        .strip_prefix('-')
        .map_or((digits, negate), |digits| (digits, !negate));
    let magnitude = digits
        .parse::<u128>()
        .map_err(|error| vec![unsupported_shape(format!("integer literal: {error}"), span)])?;
    let max = if negate && width.signed() {
        width.min().unsigned_abs()
    } else {
        width.max()
    };
    if (negate && !width.signed()) || magnitude > max {
        return Err(vec![unsupported_shape(
            format!("integer literal does not fit in {width:?}"),
            span,
        )]);
    }
    let bits = if negate {
        magnitude.wrapping_neg()
    } else {
        magnitude
    };
    Ok(if width.bits() == 128 {
        Expr::WideIntLit(crate::types::WideInteger::new(bits), width, provenance)
    } else {
        Expr::IntLit(bits as i64, width, provenance)
    })
}

fn float_literal(
    lit: &syn::LitFloat,
    expected: Option<&ValueType>,
) -> Result<crate::types::FloatValue, Vec<LoweringError>> {
    use crate::types::FloatValue;
    let value = match lit.suffix() {
        "" if expected == Some(&ValueType::F32) => lit
            .base10_parse::<f32>()
            .map(|n| FloatValue::F32(n.to_bits())),
        "f32" => lit
            .base10_parse::<f32>()
            .map(|n| FloatValue::F32(n.to_bits())),
        "" | "f64" => lit
            .base10_parse::<f64>()
            .map(|n| FloatValue::F64(n.to_bits())),
        _ => {
            return Err(vec![unsupported(
                "floating-point literal suffix",
                lit.span(),
            )])
        }
    };
    value.map_err(|error| vec![unsupported_shape(error.to_string(), lit.span())])
}

fn lower_try(
    operand: &SynExpr,
    result_only: bool,
    ctx: &mut Ctx,
    provenance: Provenance,
    span: Span,
) -> Result<Expr, Vec<LoweringError>> {
    let value = lower_expr(operand, ctx, None)?;
    if result_only && !matches!(ctx.type_of(&value, span)?, ValueType::Result(..)) {
        return Err(vec![unsupported_shape(
            "try! requires a Result operand",
            span,
        )]);
    }
    let conversion = conversions::residual(&value, ctx, span)?;
    let result = Expr::Try(Box::new(value), conversion, provenance);
    ctx.type_of(&result, span)?;
    Ok(result)
}

fn lower_try_macro(
    mac: &syn::Macro,
    ctx: &mut Ctx,
    provenance: Provenance,
    span: Span,
) -> Result<Expr, Vec<LoweringError>> {
    let operand = mac
        .parse_body::<SynExpr>()
        .map_err(|error| vec![unsupported_shape(error.to_string(), error.span())])?;
    lower_try(&operand, true, ctx, provenance, span)
}

fn lower_expr(
    expr: &SynExpr,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
) -> Result<Expr, Vec<LoweringError>> {
    let value = lower_expr_inner(expr, ctx, expected)?;
    if io::diverges(&value) {
        return Ok(value);
    }
    if let Some(ValueType::Slice(element, mutable)) = expected {
        return collections::coerce_slice(value, Some(element), *mutable, ctx, expr.span());
    }
    if let Some(target @ ValueType::RawPtr(inner, false)) = expected {
        if matches!(ctx.type_of(&value, expr.span())?, ValueType::RawPtr(source, true) if source == *inner)
        {
            return Ok(Expr::Cast(
                Box::new(value),
                target.clone(),
                ctx.prov(expr.span()),
            ));
        }
    }
    if let Some(ValueType::Dyn(kind, id)) = expected {
        return objects::coerce(value, *kind, id, ctx, expr.span());
    }
    Ok(value)
}

fn lower_expr_inner(
    expr: &SynExpr,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
) -> Result<Expr, Vec<LoweringError>> {
    let span = expr.span();
    let provenance = ctx.prov(span);
    match expr {
        SynExpr::Paren(p) => lower_expr(&p.expr, ctx, expected),
        SynExpr::Group(g) => lower_expr(&g.expr, ctx, expected),
        SynExpr::Lit(lit) => match &lit.lit {
            Lit::Int(lit) => integer_literal(lit, false, expected, provenance, span),
            Lit::Bool(lit) => Ok(Expr::BoolLit(lit.value, provenance)),
            Lit::Float(lit) => Ok(Expr::FloatLit(float_literal(lit, expected)?, provenance)),
            Lit::Char(lit) => Ok(Expr::CharLit(lit.value(), provenance)),
            Lit::Byte(lit) => Ok(Expr::IntLit(
                i64::from(lit.value()),
                IntWidth::U8,
                provenance,
            )),
            Lit::Str(lit) => Ok(Expr::Collection(
                CollectionOp::Bytes(lit.value().into_bytes(), false),
                vec![],
                provenance,
            )),
            Lit::ByteStr(lit) => Ok(Expr::Collection(
                CollectionOp::Bytes(lit.value(), true),
                vec![],
                provenance,
            )),
            _ => Err(vec![unsupported(
                "literal outside the owned value subset",
                span,
            )]),
        },
        SynExpr::Tuple(tuple) if tuple.elems.is_empty() => Ok(Expr::Unit(provenance)),
        SynExpr::Tuple(tuple) if tuple.elems.len() >= 2 => {
            let types = match expected {
                Some(ValueType::Tuple(fields)) => fields.as_slice(),
                _ => &[],
            };
            let fields = tuple
                .elems
                .iter()
                .enumerate()
                .map(|(i, expr)| lower_expr(expr, ctx, types.get(i)))
                .collect::<Result<_, _>>()?;
            Ok(Expr::Tuple(fields, provenance))
        }
        SynExpr::Unary(unary) if matches!(unary.op, syn::UnOp::Neg(_)) => {
            if let SynExpr::Lit(lit) = unary.expr.as_ref() {
                if let Lit::Int(lit) = &lit.lit {
                    return integer_literal(lit, true, expected, provenance, span);
                }
            }
            let value = lower_expr(&unary.expr, ctx, expected)?;
            if let Some(name) = ctx.type_of(&value, span)?.named() {
                return Err(values::unsupported_operator(&unary.op, name, span));
            }
            Ok(Expr::Neg(Box::new(value), provenance))
        }
        SynExpr::Unary(unary) if matches!(unary.op, syn::UnOp::Not(_)) => {
            let value = lower_expr(&unary.expr, ctx, expected)?;
            match ctx.type_of(&value, span)? {
                ValueType::Bool => Ok(Expr::BoolNot(Box::new(value), provenance)),
                ty if ty.is_integer() => {
                    let width = ty.integer().unwrap();
                    let mask = if width.bits() == 128 {
                        Expr::WideIntLit(
                            crate::types::WideInteger::new(u128::MAX),
                            width,
                            provenance.clone(),
                        )
                    } else {
                        let mask = if width.signed() {
                            -1
                        } else {
                            width.max() as i64
                        };
                        Expr::IntLit(mask, width, provenance.clone())
                    };
                    Ok(Expr::IntBinary(
                        IntOp::Xor,
                        Box::new(value),
                        Box::new(mask),
                        provenance,
                    ))
                }
                ValueType::Struct(name) | ValueType::Enum(name) => {
                    Err(values::unsupported_operator(&unary.op, &name, span))
                }
                _ => Err(vec![unsupported(
                    "negation of a non-boolean or non-integer value",
                    span,
                )]),
            }
        }
        SynExpr::Unary(unary) if matches!(unary.op, syn::UnOp::Deref(_)) => {
            let pointer = lower_expr(&unary.expr, ctx, None)?;
            match ctx.type_of(&pointer, span)? {
                ValueType::RawPtr(..) => ctx.require_unsafe("raw pointer dereference", span)?,
                ValueType::Struct(name) | ValueType::Enum(name) => {
                    return Err(values::unsupported_operator(&unary.op, &name, span));
                }
                _ => {}
            }
            Ok(Expr::Deref(Box::new(pointer), provenance))
        }
        SynExpr::Array(array) => collections::array(array, ctx, expected),
        SynExpr::Repeat(repeat) => collections::repeat(repeat, ctx, expected),
        SynExpr::Index(index) => collections::index(index, ctx),
        SynExpr::RawAddr(address) => pointers::address(address, ctx),
        SynExpr::Reference(reference) => {
            if let Some(value) = objects::borrow(reference, ctx)? {
                return Ok(value);
            }
            if let Some(slice) = collections::range(reference, ctx)? {
                return Ok(slice);
            }
            let array_hint;
            let hint = match expected {
                Some(ValueType::Ref { target, .. }) => Some(target.as_ref()),
                Some(ValueType::Slice(inner, _))
                    if matches!(
                        reference.expr.as_ref(),
                        SynExpr::Array(_) | SynExpr::Repeat(_)
                    ) =>
                {
                    array_hint = ValueType::Array(inner.clone(), 0);
                    Some(&array_hint)
                }
                _ => None,
            };
            let place = lower_expr(&reference.expr, ctx, hint)?;
            let mutable = reference.mutability.is_some();
            if ctx.place(&place, false, span).is_err()
                && matches!(ctx.type_of(&place, span)?, ValueType::Array(..))
            {
                // Array temporaries live in the enclosing frame.
                return Ok(Expr::Collection(
                    CollectionOp::ArrayRef(mutable),
                    vec![place],
                    provenance,
                ));
            }
            ctx.place(&place, mutable, span)?;
            Ok(Expr::Borrow(Box::new(place), mutable, provenance))
        }
        SynExpr::Assign(assign) => {
            let place = lower_expr(&assign.left, ctx, None)?;
            ctx.place(&place, true, assign.left.span())?;
            let ty = ctx.type_of(&place, assign.left.span())?;
            let value = lower_expr(&assign.right, ctx, Some(&ty))?;
            Ok(Expr::Assign(Box::new(place), Box::new(value), provenance))
        }
        SynExpr::Binary(bin) => values::binary(bin, ctx, expected),
        SynExpr::Cast(cast) => {
            let ty = lower_type(&cast.ty, ctx.names)?;
            let value = lower_expr(&cast.expr, ctx, None)?;
            Ok(Expr::Cast(Box::new(value), ty, provenance))
        }
        SynExpr::Loop(expr) => {
            lower_loop(None, &expr.body, expr.label.as_ref(), ctx, expected, span)
        }
        SynExpr::While(expr) if matches!(&*expr.cond, SynExpr::Let(_)) => {
            patterns::while_let(expr, ctx)
        }
        SynExpr::While(expr) => lower_loop(
            Some(&expr.cond),
            &expr.body,
            expr.label.as_ref(),
            ctx,
            expected,
            span,
        ),
        SynExpr::ForLoop(expr) => control::for_loop(expr, ctx),
        SynExpr::Return(ret) => lower_return_expr(ret, ctx, expected),
        SynExpr::Try(expr) => lower_try(&expr.expr, false, ctx, provenance, span),
        SynExpr::Macro(mac) if mac.mac.path.is_ident("__laminaria_try") => {
            lower_try_macro(&mac.mac, ctx, provenance, span)
        }
        SynExpr::Path(path) if path.qself.is_some() => traits::constant(path, ctx.names)?
            .map(|value| declarations::constant_expr(value, provenance))
            .ok_or_else(|| vec![unsupported("qualified value path", path.span())]),
        SynExpr::Path(path) if path.qself.is_none() => {
            if let Some(index) = io::error_kind(&path.path, ctx.names) {
                return Ok(Expr::PreludeVariant(
                    ValueType::IoErrorKind,
                    index,
                    vec![],
                    provenance,
                ));
            }
            if let Some(value) = library::ordering_variant(&path.path, ctx.names) {
                return Ok(Expr::PreludeVariant(
                    ValueType::Ordering,
                    value,
                    vec![],
                    provenance,
                ));
            }
            if let Some(value) = values::constructor(&path.path, None, ctx, expected, &provenance)?
            {
                return Ok(value);
            }
            let name = path_name(&path.path)?;
            if let Some(local) = ctx.locals.get(&name) {
                Ok(Expr::Local(*local, provenance))
            } else if let Some(index) = ctx.params.get(&name) {
                Ok(Expr::Param(*index, provenance))
            } else if let Some(value) = traits::constant(path, ctx.names)? {
                Ok(declarations::constant_expr(value, provenance))
            } else if let Some(value) = declarations::expression(&name, ctx, span)? {
                Ok(value)
            } else if let Some(value) = struct_constructor(&name, None, ctx, &provenance, span)? {
                Ok(value)
            } else if name.contains("::") {
                lower_variant(&name, None, ctx, provenance, span)
            } else {
                Err(vec![unsupported_shape(
                    format!("reference to undeclared identifier '{name}'"),
                    span,
                )])
            }
        }
        SynExpr::Const(_) => declarations::evaluate(expr, ctx.names, expected)
            .map(|value| declarations::constant_expr(value, provenance)),
        SynExpr::Unsafe(block) => {
            let body = ctx.unsafe_block(&block.block, BlockEnd::Value(expected))?;
            value_block(body, ctx, span)
        }
        SynExpr::Block(block) if block.label.is_none() => {
            let stmts = lower_block(&block.block, ctx, BlockEnd::Value(expected))?;
            value_block(stmts, ctx, span)
        }
        SynExpr::Match(expr) => patterns::match_expr(expr, ctx, expected),
        SynExpr::If(expr) if matches!(&*expr.cond, SynExpr::Let(_)) => {
            patterns::if_let(expr, ctx, expected, false)
        }
        SynExpr::If(expr) => value_block(
            lower_branches(expr, ctx, BlockEnd::Value(expected))?.finish(),
            ctx,
            span,
        ),
        SynExpr::MethodCall(call) => lower_method_call(call, ctx, expected),
        SynExpr::Call(call) => {
            if let Some(value) = control::closure_call(call, expected, ctx)? {
                return Ok(value);
            }
            let SynExpr::Path(path) = call.func.as_ref() else {
                return Err(vec![unsupported("call to a non-identifier callee", span)]);
            };
            if path.qself.is_some() {
                return traits::qualified_call(path, &call.args, ctx);
            }
            if let Some(value) =
                generics::associated_call(&path.path, &call.args, expected, ctx, span)?
            {
                return Ok(value);
            }
            if let Some(value) = pointers::call(&path.path, &call.args, ctx, expected)? {
                return Ok(value);
            }
            if let Some(value) = numeric::call(&path.path, &call.args, ctx)? {
                return Ok(value);
            }
            if let Some(value) = io::call(&path.path, &call.args, ctx)? {
                return Ok(value);
            }
            if let Some(value) = library::call(&path.path, &call.args, ctx, expected)? {
                return Ok(value);
            }
            if let Some(value) =
                collections::constructor(&path.path, &call.args, ctx, expected, &provenance)?
            {
                return Ok(value);
            }
            if let Some(value) =
                values::constructor(&path.path, Some(&call.args), ctx, expected, &provenance)?
            {
                return Ok(value);
            }
            if let Some(value) = derives::associated_call(&path.path, &call.args, ctx, expected)? {
                return Ok(value);
            }
            if let Some(value) =
                conversions::associated_call(&path.path, &call.args, ctx, expected, span)?
            {
                return Ok(value);
            }
            if let Some(call) =
                generics::call(&path.path, &call.args, ctx, expected, &provenance, span)?
            {
                return Ok(call);
            }
            let name = path_name(&path.path)?;
            if ctx.locals.contains_key(&name) || ctx.params.contains_key(&name) {
                return Err(vec![unsupported_shape(
                    format!("'{name}' is a local/parameter, not a callable value"),
                    span,
                )]);
            }
            if let Some(value) =
                struct_constructor(&name, Some(&call.args), ctx, &provenance, span)?
            {
                return Ok(value);
            }
            // In the legacy flat scope a local enum or its alias can shadow
            // a function with the same qualified spelling.
            if ctx.names.local_enum_prefix(&name, span) && variant_path(&name, ctx, span).is_ok() {
                return lower_variant(&name, Some(&call.args), ctx, provenance, span);
            }
            let Some(symbol) = ctx.names.function(&name, span)? else {
                if name.contains("::") {
                    return lower_variant(&name, Some(&call.args), ctx, provenance, span);
                }
                return Err(vec![unsupported_shape(
                    format!("call to '{name}', which is not in this lowering request"),
                    span,
                )]);
            };
            if let Some(function) = ctx.names.foreign_functions.get(&symbol).cloned() {
                ctx.require_unsafe(&format!("call to extern \"C\" function '{symbol}'"), span)?;
                let args = lower_call_args(&call.args, &function.signature.params, ctx)?;
                return collections::op(
                    CollectionOp::Library(crate::types::LibraryOp::ForeignCall(function)),
                    args,
                    ctx,
                    span,
                );
            }
            ctx.check_call_safety(&symbol, span)?;
            let signature = ctx.signature(&symbol, span)?;
            let args = lower_call_args(&call.args, &signature.params, ctx)?;
            Ok(Expr::Call(FnId(symbol), args, provenance))
        }
        SynExpr::Struct(literal) if literal.rest.is_none() && literal.qself.is_none() => {
            if let Some(value) = generics::structure_literal(literal, ctx, expected, &provenance)? {
                return Ok(value);
            }
            let path = path_name(&literal.path)?;
            if ctx.names.local_enum_prefix(&path, span)
                || path.rsplit_once("::").is_some_and(|(owner, _)| {
                    matches!(ctx.names.ty(owner, span), Ok(ValueType::Enum(_)))
                })
            {
                let (owner, index, variant) = variant_path(&path, ctx, span)?;
                let names = variant
                    .field_names
                    .as_ref()
                    .ok_or_else(|| vec![unsupported_shape("expected a record variant", span)])?;
                let mut values = vec![None; names.len()];
                let mut bindings = Vec::new();
                for field in &literal.fields {
                    let name = field.member.to_token_stream().to_string();
                    let index = names
                        .iter()
                        .position(|field| *field == name)
                        .ok_or_else(|| {
                            vec![unsupported_shape("unknown enum field", field.span())]
                        })?;
                    if values[index].is_some() {
                        return Err(vec![unsupported_shape(
                            "duplicate enum field",
                            field.span(),
                        )]);
                    }
                    let id = ctx.fresh_local();
                    let value = lower_expr(&field.expr, ctx, Some(&variant.payload[index]))?;
                    bindings.push((id, value));
                    values[index] = Some(Expr::Local(id, provenance.clone()));
                }
                let args = values
                    .into_iter()
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| vec![unsupported_shape("missing enum field", span)])?;
                let variant = Expr::Variant(owner, index, args, provenance.clone());
                return Ok(bindings
                    .into_iter()
                    .rev()
                    .fold(variant, |body, (local, value)| Expr::Let {
                        local,
                        value: Box::new(value),
                        body: Box::new(body),
                        provenance: provenance.clone(),
                    }));
            }
            let ty = ctx.names.ty(&path, span)?;
            ctx.load_layout(&ty, span)?;
            let ValueType::Struct(name) = ty else {
                return Err(vec![unsupported_shape(
                    format!("'{path}' is not a struct"),
                    span,
                )]);
            };
            let layout = ctx
                .types
                .layouts
                .structs
                .get(&name)
                .cloned()
                .ok_or_else(|| vec![unsupported_shape(format!("unknown struct '{name}'"), span)])?;
            let mut fields = Vec::new();
            for field in &literal.fields {
                let field_name = match &field.member {
                    syn::Member::Named(ident) => ident.to_string(),
                    syn::Member::Unnamed(index) => index.index.to_string(),
                };
                let declared = layout
                    .iter()
                    .find(|field| field.name == field_name && ctx.field_is_accessible(&name, field))
                    .ok_or_else(|| {
                        vec![unsupported_shape(
                            format!("unknown or private field '{name}.{field_name}'"),
                            field.span(),
                        )]
                    })?;
                let value = lower_expr(&field.expr, ctx, Some(&declared.ty))?;
                fields.push((field_name, value));
            }
            Ok(Expr::Struct(name, fields, provenance))
        }
        SynExpr::Field(field) => {
            let mut base = lower_expr(&field.base, ctx, None)?;
            let mut ty = ctx.type_of(&base, field.base.span())?;
            while let Some((target, _)) = ty
                .deref_target()
                .filter(|_| !matches!(ty, ValueType::RawPtr(..)))
            {
                base = Expr::Deref(Box::new(base), provenance.clone());
                ty = target.clone();
            }
            let field_name = match &field.member {
                syn::Member::Unnamed(index) if matches!(ty, ValueType::Tuple(_)) => {
                    let expr = Expr::TupleField(Box::new(base), index.index as usize, provenance);
                    ctx.type_of(&expr, span)?;
                    return Ok(expr);
                }
                syn::Member::Named(ident) => ident.to_string(),
                syn::Member::Unnamed(index) => index.index.to_string(),
            };
            let ValueType::Struct(name) = &ty else {
                return Err(vec![unsupported_shape(
                    "field access requires a struct",
                    span,
                )]);
            };
            if !ctx.types.layouts.structs.get(name).is_some_and(|fields| {
                fields
                    .iter()
                    .any(|field| field.name == field_name && ctx.field_is_accessible(name, field))
            }) {
                return Err(vec![unsupported_shape(
                    format!("unknown or private field '{name}.{field_name}'"),
                    span,
                )]);
            }
            Ok(Expr::Field(Box::new(base), field_name, provenance))
        }
        SynExpr::Macro(mac)
            if mac
                .mac
                .path
                .segments
                .last()
                .is_some_and(|part| part.ident.to_string().starts_with("__laminaria_")) =>
        {
            derives::intrinsic(&mac.mac, ctx)?
                .ok_or_else(|| vec![unsupported("derive intrinsic", span)])
        }
        SynExpr::Macro(mac)
            if ["format", "format_args", "println", "eprintln"]
                .iter()
                .any(|name| mac.mac.path.is_ident(name)) =>
        {
            io::format(&mac.mac, ctx)
        }
        SynExpr::Macro(mac) if io::is_panic(&mac.mac) => io::panic(&mac.mac, ctx, expected),
        SynExpr::Macro(mac) if io::is_assert(&mac.mac) => io::assertion(&mac.mac, ctx),
        SynExpr::Macro(mac) if mac.mac.path.is_ident("is_x86_feature_detected") => {
            let feature = mac
                .mac
                .parse_body::<syn::LitStr>()
                .map_err(|error| vec![unsupported_shape(error.to_string(), error.span())])?;
            let feature =
                crate::x86_features::X86Feature::named(&feature.value()).ok_or_else(|| {
                    vec![unsupported_shape(
                        "unknown x86 target feature",
                        feature.span(),
                    )]
                })?;
            collections::op(
                CollectionOp::Library(crate::types::LibraryOp::X86Feature(feature)),
                Vec::new(),
                ctx,
                span,
            )
        }
        SynExpr::Macro(mac) if mac.mac.path.is_ident("concat") => {
            declarations::concat(&mac.mac, ctx.names)
                .map(|value| declarations::constant_expr(value, provenance))
        }
        SynExpr::Macro(mac)
            if mac.mac.path.is_ident("write") || mac.mac.path.is_ident("writeln") =>
        {
            io::write(&mac.mac, ctx)
        }
        SynExpr::Macro(mac) if mac.mac.path.is_ident("vec") => {
            collections::vec_literal(&mac.mac, ctx, expected)
        }
        other => Err(vec![unsupported(describe_expr_kind(other), span)]),
    }
}

fn struct_constructor(
    path: &str,
    args: Option<&syn::punctuated::Punctuated<SynExpr, syn::Token![,]>>,
    ctx: &mut Ctx,
    provenance: &Provenance,
    span: Span,
) -> Result<Option<Expr>, Vec<LoweringError>> {
    let Ok(ty @ ValueType::Struct(_)) = ctx.names.ty(path, span) else {
        return Ok(None);
    };
    let name = ty.named().unwrap();
    let Some(constructor) = ctx.names.constructors.get(name) else {
        return Ok(None);
    };
    if (*constructor == StructConstructor::Tuple) != args.is_some() {
        return Err(vec![unsupported_shape(
            format!("wrong constructor shape for '{path}'"),
            span,
        )]);
    }
    ctx.load_layout(&ty, span)?;
    let layout = ctx
        .types
        .layouts
        .structs
        .get(name)
        .cloned()
        .ok_or_else(|| {
            vec![unsupported_shape(
                format!("missing layout for '{name}'"),
                span,
            )]
        })?;
    if layout.len() != args.map_or(0, |args| args.len()) {
        return Err(vec![unsupported_shape(
            format!("wrong constructor arity for '{path}'"),
            span,
        )]);
    }
    let mut fields = Vec::new();
    for (field, expr) in layout.into_iter().zip(args.into_iter().flatten()) {
        if !ctx.field_is_accessible(name, &field) {
            return Err(vec![unsupported_shape(
                format!("private field '{path}.{}'", field.name),
                span,
            )]);
        }
        let value = lower_expr(expr, ctx, Some(&field.ty))?;
        ctx.require_type(&field.ty, &value, expr.span())?;
        fields.push((field.name, value));
    }
    Ok(Some(Expr::Struct(name.into(), fields, provenance.clone())))
}

fn lower_return_expr(
    ret: &syn::ExprReturn,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
) -> Result<Expr, Vec<LoweringError>> {
    let provenance = ctx.prov(ret.span());
    if !ctx.function_return {
        return Err(vec![unsupported("return inside a closure", ret.span())]);
    }
    let return_ty = ctx.types.signature.result.clone();
    let body = if let Some(expr) = &ret.expr {
        Stmt::Return(lower_expr(expr, ctx, Some(&return_ty))?, provenance.clone())
    } else {
        Stmt::ReturnUnit(provenance.clone())
    };
    // An expression-position return has no local exit. Its result
    // type is supplied by the expression that contains it.
    Ok(Expr::Loop {
        condition: None,
        body: Box::new(body),
        result: expected.cloned().unwrap_or(ValueType::Unit),
        provenance,
    })
}

fn lower_method_call(
    call: &syn::ExprMethodCall,
    ctx: &mut Ctx,
    expected: Option<&ValueType>,
) -> Result<Expr, Vec<LoweringError>> {
    let span = call.span();
    let provenance = ctx.prov(span);
    if let Some(value) = io::command_temporary(call, ctx)? {
        return Ok(value);
    }
    if let Some(value) = iterators::lower(call, expected, ctx)? {
        return Ok(value);
    }
    let method = call.method.to_string();
    let result_hint = match (method.as_str(), expected) {
        ("ok", Some(ValueType::Option(payload))) if payload.as_ref() == &ValueType::U32 => Some(
            crate::types::IoOp::text_result(ValueType::U32, crate::types::IoOp::PARSE_INT_ERROR),
        ),
        _ => None,
    };
    let receiver_hint = numeric::receiver_hint(&method, expected).or(result_hint.as_ref());
    let inferred_receiver = control::receiver_hint(call, expected, ctx)?;
    let mut receiver = lower_expr(
        &call.receiver,
        ctx,
        receiver_hint.or(inferred_receiver.as_ref()),
    )?;
    let mut ty = ctx.type_of(&receiver, call.receiver.span())?;
    if let Some(value) = pointers::method(call, &receiver, &ty, ctx)? {
        return Ok(value);
    }
    if let Some(value) = control::combinator(call, &receiver, &ty, expected, ctx)? {
        return Ok(value);
    }
    let into = (method == "into" && call.args.is_empty() && call.turbofish.is_none())
        .then(|| (receiver.clone(), ty.clone()));
    if method == "clone"
        && call.args.is_empty()
        && call.turbofish.is_none()
        && !ty
            .referent()
            .named()
            .is_some_and(|id| ctx.names.methods.contains(&format!("{id}::clone")))
    {
        if matches!(ty, ValueType::Ref { .. })
            && ctx
                .types
                .layouts
                .supports(ty.referent(), crate::types::BuiltinTrait::Clone)
        {
            receiver = Expr::Deref(Box::new(receiver), provenance.clone());
        }
        return derives::operation(CollectionOp::CloneValue, vec![receiver], ctx, span);
    }
    loop {
        if let Some(op) = io::command_method(call, &receiver, &ty, ctx)? {
            return Ok(op);
        }
        if let Some(op) = io::text_method(call, &receiver, &ty, expected, ctx)? {
            return Ok(op);
        }
        if let Some(op) = io::method(call, &receiver, &ty, ctx)? {
            return Ok(op);
        }
        if matches!(ty.referent(), ValueType::Dyn(..)) {
            if into.is_some() && !objects::has_method(&ty, &method, ctx.names) {
                break;
            }
            return objects::method(call, receiver, &ty, ctx);
        }
        if let Some(op) = library::method(call, &receiver, &ty, ctx)? {
            return Ok(op);
        }
        if let Some(op) = collections::method(call, &receiver, &ty, ctx)? {
            return Ok(op);
        }
        ty = match ty {
            ValueType::Boxed(inner) => *inner,
            ValueType::Shared(kind, inner) if kind.deref_mutability().is_some() => *inner,
            ValueType::Ref { ref target, .. }
                if matches!(**target, ValueType::Boxed(_) | ValueType::Shared(..)) =>
            {
                target.as_ref().clone()
            }
            _ => break,
        };
        receiver = Expr::Deref(Box::new(receiver), provenance.clone());
    }
    let type_parameter = ctx.type_parameter(&receiver).map(str::to_owned);
    if type_parameter.is_none() {
        if let Some(value) = generics::method(call, &receiver, &ty, expected, ctx)? {
            return Ok(value);
        }
    }
    let inherent = if type_parameter.is_none() {
        ty.referent()
            .named()
            .map(|id| format!("{id}::{method}"))
            .filter(|symbol| ctx.names.methods.contains(symbol))
    } else {
        None
    };
    if call.turbofish.is_none() {
        let resolved = if let Some(symbol) = inherent {
            if !ctx.names.method_is_accessible(&symbol) {
                return Err(vec![unsupported_shape(
                    format!("private method '{symbol}'"),
                    span,
                )]);
            }
            let signature = ctx.signature(&symbol, span)?;
            Some((symbol, signature, false))
        } else if let Some(graph) = ctx.names.graph {
            graph.traits.dispatch(
                ctx.names,
                type_parameter.as_deref(),
                ty.referent(),
                &method,
                ctx.types.function,
                span,
            )?
        } else {
            None
        };
        if let Some((symbol, signature, unsafe_call)) = resolved {
            if unsafe_call {
                ctx.require_unsafe(&format!("call to unsafe method '{symbol}'"), span)?;
            }
            ctx.check_call_safety(&symbol, span)?;
            for ty in signature.types() {
                ctx.load_layout(ty, span)?;
            }
            ctx.types
                .signatures
                .to_mut()
                .insert(symbol.clone(), signature.clone());
            let Some((receiver_type, params)) = signature.params.split_first() else {
                return Err(vec![unsupported_shape(
                    format!("missing receiver for '{symbol}'"),
                    span,
                )]);
            };
            let mut temporary = None;
            let receiver = match receiver_type {
                ValueType::Ref { mutable, .. } if *receiver_type != ty => {
                    let place = if matches!(ty, ValueType::Ref { .. }) {
                        let place = Expr::Deref(Box::new(receiver), provenance.clone());
                        ctx.place(&place, *mutable, span)?;
                        place
                    } else if !mutable && ctx.place(&receiver, false, span).is_err() {
                        let local = LocalId(ctx.next_local);
                        ctx.next_local += 1;
                        temporary = Some((local, receiver));
                        Expr::Local(local, provenance.clone())
                    } else {
                        ctx.place(&receiver, *mutable, span)?;
                        receiver
                    };
                    Expr::Borrow(Box::new(place), *mutable, provenance.clone())
                }
                _ => receiver,
            };
            let mut args = vec![receiver];
            args.extend(lower_call_args(&call.args, params, ctx)?);
            let call = Expr::Call(FnId(symbol), args, provenance.clone());
            return Ok(if let Some((local, value)) = temporary {
                Expr::Let {
                    local,
                    value: Box::new(value),
                    body: Box::new(call),
                    provenance,
                }
            } else {
                call
            });
        }
    }
    if let Some((receiver, ty)) = into {
        let target = expected.ok_or_else(|| {
            vec![unsupported_shape(
                "cannot infer Into target; specify the result type",
                span,
            )]
        })?;
        return conversions::convert(receiver, &ty, target, ctx, span);
    }
    if let Some(param) = type_parameter {
        return Err(vec![unsupported_shape(
            format!("no trait bound on '{param}' provides method '{method}'"),
            span,
        )]);
    }
    if method == "to_string" && call.args.is_empty() && call.turbofish.is_none() {
        if let Some(value) =
            derives::borrowed_call(receiver.clone(), "__laminaria_display", ctx, span)?
        {
            return Ok(value);
        }
    }
    if let Some(value) = numeric::method(call, &receiver, &ty, ctx)? {
        return Ok(value);
    }
    Err(vec![unsupported(format!("method call '{method}'"), span)])
}

fn lower_call_args(
    args: &syn::punctuated::Punctuated<SynExpr, syn::Token![,]>,
    params: &[ValueType],
    ctx: &mut Ctx,
) -> Result<Vec<Expr>, Vec<LoweringError>> {
    args.iter()
        .enumerate()
        .map(|(i, arg)| {
            let expected = params.get(i);
            let value = lower_expr(arg, ctx, expected)?;
            if let Some(ValueType::Ref {
                target,
                mutable: false,
            }) = expected
            {
                if ctx.type_of(&value, arg.span())?
                    == ValueType::reference((**target).clone(), true)
                {
                    let provenance = ctx.prov(arg.span());
                    return Ok(Expr::Borrow(
                        Box::new(Expr::Deref(Box::new(value), provenance.clone())),
                        false,
                        provenance,
                    ));
                }
            }
            Ok(value)
        })
        .collect()
}

/// Straight-line blocks in value position use the same bindings and
/// sequencing as function blocks. Function returns and branching statements
/// require the function-level control-flow context.
fn value_block(stmts: Stmt, ctx: &mut Ctx, span: Span) -> Result<Expr, Vec<LoweringError>> {
    match stmts {
        Stmt::Return(expr, _) => Ok(expr),
        Stmt::ReturnUnit(p) => Ok(Expr::Unit(p)),
        Stmt::Let {
            local,
            value,
            body,
            provenance,
        } => Ok(Expr::Let {
            local,
            value: Box::new(value),
            body: Box::new(value_block(*body, ctx, span)?),
            provenance,
        }),
        Stmt::Eval {
            expr,
            body,
            provenance,
        } => {
            let local = LocalId(ctx.next_local);
            ctx.next_local += 1;
            Ok(Expr::Let {
                local,
                value: Box::new(expr),
                body: Box::new(value_block(*body, ctx, span)?),
                provenance,
            })
        }
        Stmt::If {
            cond,
            then,
            els,
            provenance,
        } => {
            let mut yes = value_block(*then, ctx, span)?;
            let mut no = value_block(*els, ctx, span)?;
            if !io::diverges(&yes) {
                io::coerce_never(&mut no, &ctx.type_of(&yes, span)?);
            } else if !io::diverges(&no) {
                io::coerce_never(&mut yes, &ctx.type_of(&no, span)?);
            }
            Ok(patterns::choose(cond, yes, no, provenance))
        }
        Stmt::IfThen {
            cond,
            then,
            els,
            next,
            provenance,
        } => {
            let branch = Stmt::If {
                cond,
                then,
                els,
                provenance: provenance.clone(),
            };
            Ok(Expr::Let {
                local: ctx.fresh_local(),
                value: Box::new(Expr::Branch(Box::new(branch), provenance.clone())),
                body: Box::new(value_block(*next, ctx, span)?),
                provenance,
            })
        }
        _ => Err(vec![unsupported(
            "branching statement in a value block",
            span,
        )]),
    }
}

fn variant_path(
    path: &str,
    ctx: &mut Ctx<'_, '_>,
    span: Span,
) -> Result<(String, usize, EnumVariant), Vec<LoweringError>> {
    let (ty, variant_name) = path.rsplit_once("::").ok_or_else(|| {
        vec![unsupported_shape(
            "variant requires an enum-qualified path",
            span,
        )]
    })?;
    let resolved = ctx.names.ty(ty, span)?;
    ctx.load_layout(&resolved, span)?;
    let ValueType::Enum(name) = resolved else {
        return Err(vec![unsupported_shape(
            format!("'{ty}' is not an enum"),
            span,
        )]);
    };
    let (index, variant) = ctx
        .types
        .layouts
        .enums
        .get(&name)
        .into_iter()
        .flatten()
        .enumerate()
        .find(|(_, variant)| variant.name == variant_name)
        .ok_or_else(|| vec![unsupported_shape(format!("unknown variant '{path}'"), span)])?;
    Ok((name, index, variant.clone()))
}

fn lower_variant(
    path: &str,
    args: Option<&syn::punctuated::Punctuated<SynExpr, syn::Token![,]>>,
    ctx: &mut Ctx,
    provenance: Provenance,
    span: Span,
) -> Result<Expr, Vec<LoweringError>> {
    let (name, index, variant) = variant_path(path, ctx, span)?;
    if variant.field_names.is_some() {
        return Err(vec![unsupported_shape("expected named enum fields", span)]);
    }
    let values = match args {
        None if variant.payload.is_empty() => Vec::new(),
        Some(args) if !variant.payload.is_empty() && args.len() == variant.payload.len() => args
            .iter()
            .zip(&variant.payload)
            .map(|(arg, ty)| lower_expr(arg, ctx, Some(ty)))
            .collect::<Result<_, _>>()?,
        _ => {
            return Err(vec![unsupported_shape(
                format!("wrong constructor shape for '{path}'"),
                span,
            )])
        }
    };
    Ok(Expr::Variant(name, index, values, provenance))
}

fn describe_expr_kind(expr: &SynExpr) -> &'static str {
    match expr {
        SynExpr::Array(_) => "array expression",
        SynExpr::Assign(_) => "assignment",
        SynExpr::Async(_) => "async block",
        SynExpr::Await(_) => "await",
        SynExpr::Block(_) => "block expression",
        SynExpr::Break(_) => "break",
        SynExpr::Cast(_) => "cast",
        SynExpr::Closure(_) => "closure",
        SynExpr::Continue(_) => "continue",
        SynExpr::Field(_) => "field access",
        SynExpr::ForLoop(_) => "for loop",
        SynExpr::Index(_) => "indexing",
        SynExpr::Loop(_) => "loop",
        SynExpr::Macro(_) => "macro invocation",
        SynExpr::MethodCall(_) => "unsupported method call",
        SynExpr::Range(_) => "range",
        SynExpr::Reference(_) => "reference expression",
        SynExpr::Repeat(_) => "array repeat expression",
        SynExpr::Struct(_) => "struct literal",
        SynExpr::Try(_) => "try (?) operator",
        SynExpr::TryBlock(_) => "try block",
        SynExpr::Tuple(_) => "tuple expression",
        SynExpr::Unary(_) => "unary operator",
        SynExpr::Unsafe(_) => "unsafe block",
        SynExpr::While(_) => "while loop",
        _ => "unsupported expression",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::eval_function;
    use std::path::PathBuf;

    fn path() -> PathBuf {
        PathBuf::from("test.rs")
    }

    #[test]
    fn lowers_the_existing_workload_functions_and_matches_real_semantics() {
        let source = r#"
            fn double(x: i32) -> i32 {
                x.wrapping_add(x)
            }
            fn add_or_double(a: i32, b: i32, use_double: i32) -> i32 {
                if use_double != 0 {
                    double(a)
                } else {
                    a.wrapping_add(b)
                }
            }
        "#;
        let program = lower_rust_source(&path(), source, &["double", "add_or_double"]).unwrap();
        assert_eq!(program.functions.len(), 2);

        let cases: &[((i32, i32, i32), i32)] = &[
            ((3, 4, 0), 7),
            ((3, 4, 1), 6),
            ((i32::MAX, 1, 0), i32::MIN),
            ((-5, 10, 1), -10),
        ];
        for &((a, b, u), expected) in cases {
            let outcome =
                eval_function(&program, "add_or_double", &[a as i64, b as i64, u as i64]).unwrap();
            assert_eq!(outcome.value as i32, expected, "inputs ({a},{b},{u})");
        }
    }

    #[test]
    fn lowers_let_bindings_and_multiple_wrapping_ops() {
        let source = r#"
            fn combo(a: i32, b: i32, c: i32) -> i32 {
                let x = a.wrapping_add(b);
                let y = x.wrapping_sub(c);
                y.wrapping_mul(2)
            }
        "#;
        let program = lower_rust_source(&path(), source, &["combo"]).unwrap();
        let outcome = eval_function(&program, "combo", &[10, 3, 2]).unwrap();
        // (10+3)=13, 13-2=11, 11*2=22
        assert_eq!(outcome.value, 22);
    }

    #[test]
    fn explicit_return_and_return_only_body_are_supported() {
        let source = r#"
            fn f(a: i32) -> i32 {
                return a.wrapping_add(1);
            }
        "#;
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        let outcome = eval_function(&program, "f", &[41]).unwrap();
        assert_eq!(outcome.value, 42);
    }

    #[test]
    fn matches_integer_literals_and_uses_the_fallback() {
        let source = "fn f(a: i32) -> i32 { match a { -1 | 1 => 42, _ => a } }";
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        assert_eq!(eval_function(&program, "f", &[-1]).unwrap().value, 42);
        assert_eq!(eval_function(&program, "f", &[23]).unwrap().value, 23);
    }

    #[test]
    fn rejects_a_non_boolean_while_condition() {
        let source = r#"
            fn f(a: i32) -> i32 {
                while a {}
                a
            }
        "#;
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_err());
    }

    #[test]
    fn lowers_a_struct_definition_referenced_from_the_requested_function() {
        let source = r#"
            struct Point { x: i32 }
            fn f(a: i32) -> i32 {
                let p = Point { x: a };
                p.x
            }
        "#;
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        assert_eq!(eval_function(&program, "f", &[42]).unwrap().value, 42);
    }

    #[test]
    fn flat_units_resolve_grouped_imports_and_inline_trait_definitions() {
        let source = r#"
            mod nested {
                pub(super) trait Score { fn score(&self) -> i32; }
                struct Item(i32);
                impl Score for Item { fn score(&self) -> i32 { self.0 } }
                pub(super) fn run() -> i32 { Item(42).score() }
            }
            use crate::nested::{run as score};
            use core::{ops::{BitAnd, RangeInclusive}, panic::RefUnwindSafe};
            fn main() -> i32 { score() }
        "#;
        let lowered = lower_rust_unit(&path(), source, &PublicInterface::default()).unwrap();
        let result =
            crate::interpreter::eval_typed_function(&lowered.program, "main", &[]).unwrap();
        assert_eq!(result.value, crate::interpreter::Value::I32(42));

        let source = "use core::ops::{BitAnd, Typo}; fn main() -> i32 { 1 }";
        let Err(errors) = lower_rust_unit(&path(), source, &PublicInterface::default()) else {
            panic!("accepted nonexistent standard library import");
        };
        assert!(errors[0]
            .message
            .contains("unknown or private import 'core::ops::Typo'"));
    }

    #[test]
    fn x86_features_fold_to_false_on_a_non_x86_target() {
        let source = RustGraphUnit {
            name: "app",
            source_file: &path(),
            source: r#"
                const X86: bool = std::arch::is_x86_feature_detected!("sse2");
                fn main() -> i32 { X86 as i32 + is_x86_feature_detected!("avx2") as i32 }
            "#,
            dependencies: &[],
        };
        let graph = lower_rust_graph(&[source], "aarch64-unknown-linux-gnu").unwrap();
        assert_eq!(
            eval_function(&graph.units[0].1.program, "main", &[])
                .unwrap()
                .value,
            0
        );
    }

    #[test]
    fn rejects_a_generic_function() {
        let source = r#"
            struct Unrelated<T> { data: T }
            fn identity<T>(x: T) -> T { x }
            fn f(a: i32) -> i32 {
                a
            }
        "#;
        // `identity` itself is never requested, so this only proves the
        // *requested* function's own generic-parameter-free shape is what
        // matters -- a separate, direct generic-parameter rejection is
        // exercised by requesting `identity` itself:
        let result = lower_rust_source(&path(), source, &["identity"]);
        assert!(result.is_err());
        // and `f` alone still lowers fine, unaffected by an unrelated
        // unsupported item elsewhere in the file (matches this module's
        // "only inspect requested functions" contract).
        assert!(lower_rust_source(&path(), source, &["f"]).is_ok());
    }

    /// Regression test for the exact bug a review reproduced: a generic
    /// function whose parameters/return type *happen* to be `i32` used to
    /// slip through, because the previous test's own `identity<T>(x: T)`
    /// only got caught by the unrelated "parameter type other than i32"
    /// check (`T != i32`), not a genuine generic-parameter check.
    #[test]
    fn rejects_a_generic_function_even_when_its_types_are_all_i32() {
        let source = "fn identity<T>(x: i32) -> i32 { x }";
        let result = lower_rust_source(&path(), source, &["identity"]);
        assert!(
            result.is_err(),
            "a generic function must be rejected regardless of its types"
        );
    }

    #[test]
    fn rejects_an_async_function() {
        let source = "async fn f(x: i32) -> i32 { x }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_err());
    }

    #[test]
    fn accepts_an_unsafe_function() {
        let source = "unsafe fn f(x: i32) -> i32 { x }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_ok());
    }

    #[test]
    fn evaluates_a_cfg_attribute_on_a_requested_item() {
        let source = "#[cfg(all())]\nfn f(x: i32) -> i32 { x }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_ok());
    }

    #[test]
    fn filters_the_file_contents_using_an_inner_cfg_attribute() {
        let source = "#![cfg(any())]\nfn f(x: i32) -> i32 { x }";
        let diagnostics = lower_rust_source(&path(), source, &["f"]).unwrap_err();
        assert!(diagnostics[0].message.contains("f"));
    }

    /// A plain file-level doc comment (`//!`) carries no semantic effect
    /// and must still be accepted, mirroring `accepts_a_plain_doc_comment`
    /// at the item level.
    #[test]
    fn accepts_a_file_level_doc_comment() {
        let source = "//! A file doc comment.\nfn f(x: i32) -> i32 { x }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_ok(), "{result:?}");
    }

    /// A review caught a real gap: two functions in the same file sharing
    /// a *requested* function's name were silently collapsed to whichever
    /// one `BTreeMap::insert` saw last, with no diagnostic at all -- real
    /// Rust rejects a duplicate item definition outright as a hard
    /// compile error, so this lowering must not pick one arbitrarily
    /// either.
    #[test]
    fn rejects_a_duplicate_declaration_of_a_requested_function() {
        let source = "fn f(x: i32) -> i32 { x }\nfn f(x: i32) -> i32 { x.wrapping_add(1) }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(
            result.is_err(),
            "a function declared twice must be rejected, not silently resolved to one definition"
        );
    }

    /// The same duplicate must be caught even when it's a function another
    /// requested function calls, not only when requested directly.
    #[test]
    fn rejects_a_duplicate_declaration_of_a_function_called_by_another_requested_function() {
        let source =
            "fn f(x: i32) -> i32 { x }\nfn f(x: i32) -> i32 { x }\nfn g(x: i32) -> i32 { f(x) }";
        let result = lower_rust_source(&path(), source, &["f", "g"]);
        assert!(
            result.is_err(),
            "'f', requested (transitively, via 'g') for lowering, is still declared twice and \
             must be rejected"
        );
    }

    #[test]
    fn filters_cfg_on_a_let_statement() {
        let source = "fn f(x: i32) -> i32 { #[cfg(test)] let y = missing(); x }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_ok(), "{result:?}");
    }

    #[test]
    fn diagnoses_unavailable_value_after_filtering_a_cfg_tail() {
        let source = "fn f(x: i32) -> i32 { #[cfg(test)] if x != 0 { x } else { 0 } }";
        let diagnostics = lower_rust_source(&path(), source, &["f"]).unwrap_err();
        assert!(diagnostics[0].message.contains("block has no value"));
    }

    /// A plain doc comment carries no semantic effect and must still be
    /// accepted (it lowers to a harmless `#[doc = ...]` attribute).
    #[test]
    fn accepts_a_plain_doc_comment() {
        let source = "/// A doc comment.\nfn f(x: i32) -> i32 { x }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(result.is_ok(), "{result:?}");
    }

    /// Regression test for the exact type-consistency bug a review
    /// reproduced: `x != 0` has type `bool` in real Rust, not `i32`, and
    /// cannot be returned from a function declared to return `i32` --
    /// real `rustc` rejects this outright. `NotEqZero` must only be
    /// reachable through an `if` condition, never as a general value.
    #[test]
    fn rejects_a_bool_expression_used_as_an_i32_value() {
        let source = "fn f(x: i32) -> i32 { x != 0 }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(
            result.is_err(),
            "a bool-typed expression must not be accepted where an i32 value is expected"
        );
    }

    /// Regression test for the exact name-resolution bug a review
    /// reproduced: a local shadowing a declared function's name must not
    /// silently resolve a call to the *other-scope* function instead --
    /// real Rust would reject calling a plain `i32` local outright.
    #[test]
    fn rejects_calling_a_local_that_shadows_a_declared_functions_name() {
        let source = r#"
            fn double(x: i32) -> i32 { x.wrapping_add(x) }
            fn f(a: i32) -> i32 {
                let double = a;
                double(a)
            }
        "#;
        let result = lower_rust_source(&path(), source, &["double", "f"]);
        assert!(
            result.is_err(),
            "calling a name shadowed by a local must be rejected, not silently resolved to the \
             differently-scoped function"
        );
    }

    /// Regression test for the exact bug a review reproduced: the
    /// unary-negation path parsed only the literal's *digits*, never
    /// checking its suffix -- so `-1u64` (an unsigned 64-bit literal, a
    /// completely different type) silently became `IntLit(-1, I32)`.
    #[test]
    fn rejects_a_negative_literal_with_a_non_i32_suffix() {
        let source = "fn f() -> i32 { -1i64 }";
        let result = lower_rust_source(&path(), source, &["f"]);
        assert!(
            result.is_err(),
            "a non-i32-suffixed negative literal must be rejected"
        );
    }

    /// Regression test for the exact bug a review reproduced: Rust has no
    /// single "negative literal" token -- `-2147483648` is unary negation
    /// of the separately-tokenized positive digits `2147483648`, which do
    /// not themselves fit in `i32` (`i32::MAX` is `2147483647`), so
    /// parsing the pre-negation digits directly as `i32` rejected the
    /// literal even though the final, negated value is exactly `i32::MIN`
    /// and perfectly valid.
    #[test]
    fn accepts_i32_min_as_a_negative_literal() {
        let source = "fn f() -> i32 { -2147483648 }";
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        let outcome = eval_function(&program, "f", &[]).unwrap();
        assert_eq!(outcome.value as i32, i32::MIN);
    }

    #[test]
    fn every_node_in_a_lowered_program_carries_real_source_provenance() {
        let source = r#"
            fn f(a: i32) -> i32 {
                a.wrapping_add(1)
            }
        "#;
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        let fact = &program.functions["f"];
        assert_eq!(fact.provenance.language, SourceLanguage::Rust);
        assert!(fact.provenance.span.start.line >= 1);
    }

    // The following close named gaps in SUBSET.md's acceptance table
    // (issue #27 A1) -- each pairs a table row that previously had no
    // dedicated test with one.

    #[test]
    fn rejects_an_extern_fn() {
        let result = lower_rust_source(&path(), r#"extern "C" fn f(x: i32) -> i32 { x }"#, &["f"]);
        assert!(result.is_err());
    }

    #[test]
    fn rejects_a_where_clause() {
        let source = "fn f(x: i32) -> i32 where i32: Sized { x }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_self_parameter() {
        let source = "fn f(self, x: i32) -> i32 { x }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_non_identifier_parameter_pattern() {
        let source = "fn f((a, b): (i32, i32)) -> i32 { a }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn accepts_a_bool_return_type() {
        let source = "fn f(x: i32) -> bool { true }";
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        assert_eq!(eval_function(&program, "f", &[0]).unwrap().value, 1);
    }

    #[test]
    fn accepts_a_function_with_implicit_unit_return_type() {
        let source = "fn f(x: i32) { }";
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        assert_eq!(program.functions["f"].return_type, ValueType::Unit);
    }

    #[test]
    fn rejects_a_tuple_pattern_with_mismatched_arity() {
        let source = "fn f() -> i32 { let (a, b) = (1, 2, 3); a }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_let_with_no_initializer() {
        let source = "fn f() -> i32 { let x: i32; x }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_let_else() {
        let source = "fn f(x: i32) -> i32 { let y = x else { return 0; }; y }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_an_item_statement_inside_a_block() {
        let source = "fn f(x: i32) -> i32 { fn g() {} x }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_bare_return_with_no_value() {
        let source = "fn f(x: i32) -> i32 { return; }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_semicolon_terminated_non_return_tail() {
        let source = "fn f(x: i32) -> i32 { x.wrapping_add(1); }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_non_block_else_branch() {
        let source = "fn f(x: i32) -> i32 { if x != 0 { x } else if x == 0 { 0 } else { 1 } }";
        // A genuinely non-block, non-if else (e.g. a call) is what this
        // targets; an `else if` chain is itself supported (SUBSET.md's own
        // table), so this uses a shape neither block nor `if`.
        let bad = "fn f(x: i32) -> i32 { if x != 0 { x } else x.wrapping_add(1) }";
        assert!(lower_rust_source(&path(), bad, &["f"]).is_err());
        // The `else if` chain above must still lower fine, confirming the
        // rejection above is about the *shape*, not `else` in general.
        assert!(lower_rust_source(&path(), source, &["f"]).is_ok());
    }

    #[test]
    fn accepts_an_else_if_chain() {
        let source = "fn f(x: i32) -> i32 {\n  if x != 0 { 1 } else if x == 0 { 2 } else { 3 }\n}";
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        assert_eq!(eval_function(&program, "f", &[0]).unwrap().value, 2);
    }

    #[test]
    fn lowers_a_conditional_value_as_a_method_receiver() {
        let source = "fn f(x: i32) -> i32 { (if x != 0 { 1 } else { 2 }).wrapping_add(1) }";
        let program = lower_rust_source(&path(), source, &["f"]).unwrap();
        assert_eq!(eval_function(&program, "f", &[0]).unwrap().value, 3);
        assert_eq!(eval_function(&program, "f", &[1]).unwrap().value, 2);
    }

    #[test]
    fn rejects_a_block_with_no_tail_expression() {
        let source = "fn f(x: i32) -> i32 { let y = x; }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_reference_to_an_undeclared_identifier() {
        let source = "fn f(x: i32) -> i32 { y }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_call_to_a_function_not_in_the_lowering_request() {
        let source = "fn helper(x: i32) -> i32 { x }\nfn f(x: i32) -> i32 { helper(x) }";
        // Only "f" is requested -- "helper" is declared in the file but
        // not part of this lowering request, so calling it must fail
        // rather than reach into the file for a function never asked for.
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_call_through_an_unknown_qualified_path() {
        let source = "fn f(x: i32) -> i32 { std::convert::identity(x) }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_non_integer_literal() {
        let source = r#"fn f() -> i32 { "not an int" }"#;
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_unary_negation_of_unsigned_values() {
        let source = "fn f(x: u32) -> u32 { -x }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_an_unknown_numeric_method() {
        let source = "fn f(x: i32) -> i32 { x.checked_div(1).unwrap() }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_wrapping_call_with_the_wrong_argument_count() {
        let source = "fn f(x: i32) -> i32 { x.wrapping_add() }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_positive_literal_with_a_non_i32_suffix() {
        let source = "fn f() -> i32 { 5u64 }";
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }

    #[test]
    fn rejects_a_positive_literal_out_of_i32_range() {
        let source = "fn f() -> i32 { 2147483648 }"; // i32::MAX + 1
        assert!(lower_rust_source(&path(), source, &["f"]).is_err());
    }
}
