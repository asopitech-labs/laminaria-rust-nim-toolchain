//! A6/A7 projections for an immutable native build snapshot.
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use super::{generics::project_inputs, LoweredRustGraph, RustGraphModule};
use crate::llvm_ir_target::LoweredModule;
use crate::monomorphization::{InstantiationKey, InstantiationRequest};
use crate::types::{
    CollectionOp, ConstantValue, Expr, FnFact, FnSignature, LibraryOp, Program, PublicInterface,
    TypeLayouts, ValueType,
};

mod codegen;
pub use codegen::CodegenItems;
pub(crate) use codegen::{inert_scalar_function, visit_used_call_results};

pub struct RustItemGraph {
    items: BTreeMap<String, RustItem>,
    signatures: BTreeMap<String, FnSignature>,
    layouts: TypeLayouts,
    statics: BTreeMap<String, ConstantValue>,
    foreign_abi: BTreeMap<String, FnSignature>,
    pub facts: Vec<RustItemFact>,
    pub requests: Vec<InstantiationRequest>,
}

pub struct RustItemFact {
    pub kind: &'static str,
    pub declaration: String,
    pub payload: Vec<u8>,
}

pub struct RustItem {
    pub body: FnFact,
    pub callees: BTreeSet<String>,
    /// Includes the transitive layout projections used by A9. Layout rows
    /// themselves name child types logically, including inside a cycle.
    pub layouts: Vec<ValueType>,
    pub instance: Option<InstantiationKey>,
    pub statics: BTreeSet<String>,
}

impl RustItemGraph {
    pub(crate) fn from_typed_bodies(
        program: Program,
        instances: BTreeMap<String, InstantiationKey>,
        requests: Vec<InstantiationRequest>,
        facts: Vec<RustItemFact>,
    ) -> io::Result<Self> {
        let mut graph = Self {
            items: BTreeMap::new(),
            signatures: BTreeMap::new(),
            layouts: TypeLayouts::default(),
            statics: BTreeMap::new(),
            foreign_abi: BTreeMap::new(),
            facts,
            requests,
        };
        let signatures: BTreeMap<_, _> = program
            .functions
            .iter()
            .map(|(symbol, body)| (symbol.clone(), body.signature()))
            .collect();
        for (symbol, body) in program.functions {
            let (imports, layouts) = project_inputs(
                std::iter::once(&body),
                |callee| callee == symbol,
                &signatures,
                &program.layouts,
            )
            .map_err(invalid)?;
            graph.items.insert(
                symbol.clone(),
                RustItem {
                    body,
                    callees: imports.into_keys().collect(),
                    layouts: layouts.types().collect(),
                    instance: instances.get(&symbol).cloned(),
                    statics: BTreeSet::new(),
                },
            );
        }
        graph.signatures = signatures;
        graph.layouts = program.layouts;
        Ok(graph)
    }

    pub(crate) fn typed_layouts(&self) -> &TypeLayouts {
        &self.layouts
    }

    pub fn items(&self) -> &BTreeMap<String, RustItem> {
        &self.items
    }

    pub fn signature(&self, symbol: &str) -> &FnSignature {
        &self.signatures[symbol]
    }

    pub fn static_value(&self, name: &str) -> &ConstantValue {
        &self.statics[name]
    }

    pub fn static_type(&self, name: &str) -> ValueType {
        self.static_value(name).ty()
    }

    pub fn reachable(&self) -> BTreeSet<&str> {
        self.reachable_from(self.items.contains_key("main").then_some("main"))
            .expect("published item graph has all its callees")
    }

    pub fn reachable_from<'a>(
        &'a self,
        roots: impl IntoIterator<Item = &'a str>,
    ) -> io::Result<BTreeSet<&'a str>> {
        reachable_items(roots, |name| self.items.get(name))
    }

    pub fn layout_payload(&self, ty: &ValueType) -> io::Result<Vec<u8>> {
        layout_row(&self.layouts, ty)
    }

    pub fn layout_types(&self) -> impl Iterator<Item = ValueType> + '_ {
        self.layouts.types()
    }

    /// The A9 input is independent of the order in which functions were
    /// lowered. A call to another member of an SCC only needs its ABI.
    pub fn module(&self, symbol: &str) -> io::Result<LoweredModule> {
        self.module_for(&[symbol])
    }

    /// A10 may fuse functions across scope boundaries without changing the
    /// A9 projections or the externally visible linkage of any member.
    pub fn module_for(&self, symbols: &[&str]) -> io::Result<LoweredModule> {
        self.module_from_items(
            symbols,
            |name| self.items.get(name),
            |name| self.signature(name),
        )
    }

    fn module_from_items<'a>(
        &'a self,
        symbols: &[&str],
        item: impl Fn(&str) -> Option<&'a RustItem>,
        signature: impl Fn(&str) -> &'a FnSignature,
    ) -> io::Result<LoweredModule> {
        let exports = symbols
            .iter()
            .map(|symbol| (*symbol).into())
            .collect::<BTreeSet<_>>();
        let mut program = Program::default();
        let mut imports = BTreeMap::new();
        for symbol in symbols {
            let item = item(symbol).ok_or_else(|| invalid(format!("unknown item {symbol}")))?;
            for ty in &item.layouts {
                program
                    .layouts
                    .include(ty, &self.layouts)
                    .map_err(invalid)?;
            }
            program.insert(item.body.clone());
            for callee in item.callees.iter().filter(|name| !exports.contains(*name)) {
                imports.insert(callee.clone(), signature(callee).clone());
            }
        }
        Ok(LoweredModule {
            program,
            exports,
            imports,
        })
    }
}

fn reachable_items<'a>(
    roots: impl IntoIterator<Item = &'a str>,
    item: impl Fn(&str) -> Option<&'a RustItem>,
) -> io::Result<BTreeSet<&'a str>> {
    let mut available = BTreeSet::new();
    let mut pending: Vec<_> = roots.into_iter().collect();
    while let Some(name) = pending.pop() {
        if available.insert(name) {
            let item = item(name).ok_or_else(|| invalid(format!("unknown item {name}")))?;
            pending.extend(item.callees.iter().map(String::as_str));
        }
    }
    Ok(available)
}

impl LoweredRustGraph {
    pub fn into_items(self) -> io::Result<RustItemGraph> {
        let mut graph = RustItemGraph {
            items: BTreeMap::new(),
            signatures: BTreeMap::new(),
            layouts: self.declared_layouts,
            statics: BTreeMap::new(),
            foreign_abi: BTreeMap::new(),
            facts: self.trait_facts,
            requests: self.requests,
        };
        for (unit, outputs) in self.expansions {
            for (scope, output) in outputs {
                graph.facts.push(RustItemFact {
                    kind: "derive",
                    declaration: format!(
                        "{unit}::{scope}::{}#{}:{}",
                        output.owner, output.attribute, output.index
                    ),
                    payload: serde_json::to_vec(&(output.provider.version(), output))?,
                });
            }
        }
        for (declaration, template) in self.templates {
            graph.facts.push(RustItemFact {
                kind: "generic-body",
                declaration,
                payload: template.into_bytes(),
            });
        }
        for (interface, module) in self.units {
            publish_interface(&mut graph, interface)?;
            graph.insert_module(module, None)?;
        }
        for (key, module) in self.instances {
            graph.insert_module(module, Some(&key))?;
        }
        for (name, item) in &graph.items {
            for callee in &item.callees {
                if !graph.items.contains_key(callee) {
                    return Err(invalid(format!("{name} requires missing symbol {callee}")));
                }
            }
        }
        for symbol in graph.foreign_abi.keys() {
            let defined = symbol == "main"
                || symbol
                    .strip_prefix("laminaria.")
                    .is_some_and(|id| graph.items.contains_key(id))
                || symbol
                    .strip_prefix("laminaria.static.")
                    .is_some_and(|id| graph.statics.contains_key(id));
            if defined {
                return Err(invalid(format!(
                    "foreign declaration conflicts with {symbol}"
                )));
            }
        }
        Ok(graph)
    }
}

impl RustItemGraph {
    fn insert_module(
        &mut self,
        module: RustGraphModule,
        instance: Option<&InstantiationKey>,
    ) -> io::Result<()> {
        let mut signatures = module.imports;
        for (name, function) in &module.program.functions {
            if signatures
                .insert(name.clone(), function.signature())
                .is_some()
            {
                return Err(invalid(format!("definition and import of {name}")));
            }
        }
        self.merge_layouts(&module.program.layouts)?;
        for (symbol, mut body) in module.program.functions {
            let (imports, layouts) = project_inputs(
                std::iter::once(&body),
                |callee| callee == symbol,
                &signatures,
                &module.program.layouts,
            )
            .map_err(invalid)?;
            for (id, abi) in imports
                .iter()
                .chain(std::iter::once((&symbol, &signatures[&symbol])))
            {
                if self
                    .signatures
                    .get(id)
                    .is_some_and(|previous| previous != abi)
                {
                    return Err(invalid(format!("conflicting ABI for {id}")));
                }
                self.signatures
                    .entry(id.clone())
                    .or_insert_with(|| abi.clone());
            }
            let mut statics = BTreeMap::new();
            let mut conflict = None;
            body.body.walk_exprs_mut(&mut |expr| match expr {
                Expr::Collection(op, ..) if matches!(op, CollectionOp::StaticRef(..)) => {
                    let CollectionOp::StaticRef(id, value) = op else {
                        unreachable!()
                    };
                    if statics
                        .insert(id.clone(), value.clone())
                        .is_some_and(|previous| previous != *value)
                    {
                        conflict = Some(format!("conflicting initializer for static {id}"));
                    }
                    *op = CollectionOp::StaticAddress(id.clone(), value.ty());
                }
                Expr::Collection(CollectionOp::Library(LibraryOp::ForeignCall(function)), ..) => {
                    if self
                        .foreign_abi
                        .get(&function.symbol)
                        .is_some_and(|abi| abi != &function.signature)
                    {
                        conflict = Some(format!(
                            "conflicting extern C declarations for {}",
                            function.symbol
                        ));
                    }
                    self.foreign_abi
                        .entry(function.symbol.clone())
                        .or_insert_with(|| function.signature.clone());
                }
                _ => {}
            });
            if let Some(message) = conflict {
                return Err(invalid(message));
            }
            for (id, value) in &statics {
                if self
                    .statics
                    .get(id)
                    .is_some_and(|previous| previous != value)
                {
                    return Err(invalid(format!("conflicting initializer for static {id}")));
                }
                self.statics
                    .entry(id.clone())
                    .or_insert_with(|| value.clone());
            }
            let item = RustItem {
                body,
                callees: imports.into_keys().collect(),
                layouts: layouts.types().collect(),
                instance: instance.cloned(),
                statics: statics.into_keys().collect(),
            };
            if self.items.insert(symbol.clone(), item).is_some() {
                return Err(invalid(format!("multiple producers of symbol {symbol}")));
            }
        }
        Ok(())
    }

    fn merge_layouts(&mut self, available: &TypeLayouts) -> io::Result<()> {
        for ty in available.types() {
            let id = ty.named().expect("named layout");
            if self.layouts.structs.contains_key(id) || self.layouts.enums.contains_key(id) {
                if layout_row(&self.layouts, &ty)? != layout_row(available, &ty)? {
                    return Err(invalid(format!("conflicting layout for {id}")));
                }
            } else {
                // Include only this row here so every duplicate child is
                // compared independently on its own iteration.
                if let Some(fields) = available.structs.get(id) {
                    self.layouts.structs.insert(id.into(), fields.clone());
                }
                if let Some(variants) = available.enums.get(id) {
                    self.layouts.enums.insert(id.into(), variants.clone());
                }
                if let Some(derives) = available.derives.get(id) {
                    self.layouts.derives.insert(id.into(), derives.clone());
                }
                if available.private.contains(id) {
                    self.layouts.private.insert(id.into());
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn layout_row(layouts: &TypeLayouts, ty: &ValueType) -> io::Result<Vec<u8>> {
    let id = ty.named().expect("named layout");
    Ok(serde_json::to_vec(&(
        ty,
        layouts.structs.get(id),
        layouts.enums.get(id),
        layouts.private.contains(id),
        layouts.derives.get(id),
    ))?)
}

fn publish_interface(graph: &mut RustItemGraph, interface: PublicInterface) -> io::Result<()> {
    // Keep namespace/visibility and coherence projections separate from
    // codegen. Each row has its own logical name and semantic payload.
    macro_rules! publish {
        ($kind:literal, $rows:expr) => {
            for (declaration, fact) in $rows {
                graph.facts.push(RustItemFact {
                    kind: $kind,
                    declaration,
                    payload: serde_json::to_vec(&fact)?,
                });
            }
        };
    }
    publish!("type-binding", interface.exports);
    publish!("value-binding", interface.value_exports);
    publish!(
        "ambiguous-type",
        interface
            .ambiguous_type_exports
            .into_iter()
            .map(|id| (id, ()))
    );
    publish!(
        "ambiguous-value",
        interface
            .ambiguous_value_exports
            .into_iter()
            .map(|id| (id, ()))
    );
    publish!(
        "module",
        interface.exported_modules.into_iter().map(|id| (id, ()))
    );
    publish!("constructor", interface.constructors);
    publish!("const", interface.constants);
    publish!("static", interface.statics.into_iter().map(|id| (id, ())));
    publish!("alias", interface.aliases);
    publish!("fn-scheme", interface.generic_functions);
    publish!("type-scheme", interface.generic_structs);
    publish!("trait", interface.traits);
    publish!("foreign", interface.foreign_functions);
    publish!("method", interface.methods.into_iter().map(|id| (id, ())));
    publish!(
        "unsafe-fn",
        interface.unsafe_functions.into_iter().map(|id| (id, ()))
    );
    for (trait_id, implementations) in interface.trait_impls {
        publish!(
            "impl-membership",
            implementations
                .into_iter()
                .map(|id| (format!("{trait_id} for {id}"), ()))
        );
    }
    for (trait_id, implementations) in interface.trait_impl_items {
        publish!(
            "trait-impl",
            implementations
                .into_iter()
                .map(|(id, fact)| (format!("{trait_id} for {id}"), fact))
        );
    }
    for (trait_id, implementations) in interface.generic_trait_impls {
        publish!(
            "generic-impl",
            implementations
                .into_iter()
                .map(|(id, fact)| (format!("{trait_id} for {id}"), fact))
        );
    }
    graph.merge_layouts(&interface.layouts)
}

fn invalid(error: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.into())
}

#[cfg(test)]
mod tests {
    use crate::ra_frontend::derives::{RustDeriveCrate, EXPANSIONS};
    use crate::rust_frontend::{lower_rust_graph_configured, RustConfiguration, RustGraphUnit};
    use std::path::Path;

    #[test]
    fn step27b_lowering_runs_each_registered_derive_once() {
        EXPANSIONS.set(0);
        let target = "x86_64-unknown-linux-gnu";
        let sources = [
            RustGraphUnit {
                name: "std",
                source_file: Path::new("std.rs"),
                source: "pub mod error { pub trait Error {} }",
                dependencies: &[],
            },
            RustGraphUnit {
                name: "app",
                source_file: Path::new("app.rs"),
                source: r#"
                    #![no_std]
                    use error_macros::Error as Failure;
                    mod packet {
                        #[derive(super::Failure)]
                        pub struct Broken;
                    }
                    fn test<T: std::error::Error>(_value: &T) -> i32 { 42 }
                    fn main() -> i32 { let broken = packet::Broken; test(&broken) }
                "#,
                dependencies: &["std"],
            },
        ];
        let mut config = RustConfiguration::for_target(target);
        config.derive_dependencies.insert(
            "error_macros".into(),
            ("thiserror_impl_locked".into(), RustDeriveCrate::Thiserror),
        );
        let graph = lower_rust_graph_configured(&sources, &[("app", config)].into(), target)
            .unwrap()
            .into_items()
            .unwrap();
        assert_eq!(EXPANSIONS.get(), 1);
        assert_eq!(
            graph
                .facts
                .iter()
                .filter(|row| row.kind == "derive")
                .count(),
            1
        );
        assert_eq!(graph.requests.len(), 1);
    }
}
