//! Experimental name-resolution and diagnostic boundary for an owned Rust closure.
//! Each analysis builds a fresh database and returns only LAMINARIA-owned values.

mod database;

use std::collections::{BTreeMap, HashSet};

use ra_ap_base_db::Crate;
use ra_ap_hir::{Adt, AnyDiagnostic, AssocItem, ItemInNs, Module, ModuleDef, Visibility};
use ra_ap_hir_def::{nameres::crate_def_map, ModuleId};

/// Paths are slash-separated and relative to this crate's source root. The
/// caller supplies the already-resolved crate keys and extern-prelude aliases.
pub struct CrateInput<'a> {
    pub key: &'a str,
    pub name: &'a str,
    pub edition: &'a str,
    pub root: &'a str,
    pub files: BTreeMap<&'a str, &'a str>,
    pub dependencies: BTreeMap<&'a str, &'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct DefinitionPath {
    /// `None` denotes a Rust primitive. Crate keys come from `CrateInput::key`.
    pub crate_key: Option<String>,
    pub segments: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Namespace {
    Type,
    Value,
    Macro,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ItemKind {
    Module,
    Function,
    Struct,
    Enum,
    Union,
    Variant,
    Const,
    Static,
    Trait,
    TypeAlias,
    Primitive,
    Macro,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Export {
    pub name: String,
    pub namespace: Namespace,
    pub target: DefinitionPath,
    pub kind: ItemKind,
    /// Directly declared associated items of a trait, sorted by name and kind.
    pub trait_items: Vec<(String, ItemKind)>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum DiagnosticSite {
    File {
        crate_key: String,
        path: String,
        start: u32,
        end: u32,
    },
    Module(DefinitionPath),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FrontendDiagnostic {
    pub site: DiagnosticSite,
    pub code: &'static str,
    pub message: String,
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Analysis {
    /// All crate roots and modules reachable through their public exports.
    /// Module aliases point at these canonical rows, so alias cycles are finite.
    /// This is an export and trait-member projection for the A6 experiment.
    pub exports: BTreeMap<DefinitionPath, Vec<Export>>,
    pub diagnostics: Vec<FrontendDiagnostic>,
}

impl Analysis {
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|diagnostic| diagnostic.is_error)
    }
}

/// Resolve a supplied closure in one Salsa database. This prototype takes
/// source text and edition as inputs and uses empty cfg/env and no sysroot.
pub fn analyze(crates: &[CrateInput<'_>]) -> Result<Analysis, String> {
    let database::Closure { db, keys, files } = database::build(crates)?;
    let mut diagnostics = Vec::new();
    for file in files {
        for error in file.id.parse(&db).errors() {
            diagnostics.push(FrontendDiagnostic {
                site: DiagnosticSite::File {
                    crate_key: file.crate_key.to_owned(),
                    path: file.path.to_owned(),
                    start: error.range().start().into(),
                    end: error.range().end().into(),
                },
                code: "syntax-error",
                message: error.to_string(),
                is_error: true,
            });
        }
    }

    let mut pending = Vec::new();
    for &krate in keys.keys() {
        let map = crate_def_map(&db, krate);
        pending.push(map.crate_root(&db));
        for (id, _) in map.modules() {
            let module = Module::from(id);
            let mut found = Vec::new();
            module.diagnostics(&db, &mut found, false);
            let path = module_path(&db, &keys, module);
            diagnostics.extend(found.into_iter().map(|item| diagnostic(&path, item)));
        }
    }
    diagnostics.sort();

    let mut exports = BTreeMap::new();
    let mut visited = HashSet::new();
    while let Some(id) = pending.pop() {
        if visited.insert(id) {
            let rows = module_exports(&db, &keys, id, &mut pending)?;
            exports.insert(module_path(&db, &keys, id.into()), rows);
        }
    }
    Ok(Analysis {
        exports,
        diagnostics,
    })
}

fn module_path(
    db: &database::Database,
    keys: &BTreeMap<Crate, &str>,
    module: Module,
) -> DefinitionPath {
    DefinitionPath {
        crate_key: Some(keys[&Crate::from(module.krate(db))].to_owned()),
        segments: module
            .path_segments(db)
            .map(|name| name.symbol().as_str().to_owned())
            .collect(),
    }
}

fn module_exports(
    db: &database::Database,
    keys: &BTreeMap<Crate, &str>,
    id: ModuleId,
    pending: &mut Vec<ModuleId>,
) -> Result<Vec<Export>, String> {
    let module = Module::from(id);
    let mut rows = Vec::new();
    for (name, scope) in id.def_map(db)[id].scope.entries() {
        let public = scope.filter_visibility(|vis| vis == Visibility::Public);
        if public.is_none() {
            continue;
        }
        // The scope supplies visibility; the module resolver supplies the
        // Rust lookup result, with aliases, glob precedence and namespaces.
        let resolved: Vec<_> = module
            .resolve_mod_path(db, [name.clone()])
            .into_iter()
            .flatten()
            .collect();
        for (entry, _) in public.iter_items() {
            let entry = ItemInNs::from(entry);
            if !resolved.contains(&entry) {
                return Err(format!(
                    "public name `{}` did not resolve in {:?}",
                    name.symbol(),
                    module_path(db, keys, module)
                ));
            }
            let namespace = match entry {
                ItemInNs::Types(_) => Namespace::Type,
                ItemInNs::Values(_) => Namespace::Value,
                ItemInNs::Macros(_) => Namespace::Macro,
            };
            let def = entry.into_module_def();
            if let ModuleDef::Module(child) = def {
                pending.push(child.into());
            }
            rows.push(export(db, keys, name.symbol().as_str(), namespace, def));
        }
    }
    rows.sort();
    Ok(rows)
}

fn export(
    db: &database::Database,
    keys: &BTreeMap<Crate, &str>,
    name: &str,
    namespace: Namespace,
    def: ModuleDef,
) -> Export {
    let mut trait_items = Vec::new();
    let kind = match def {
        ModuleDef::Module(_) => ItemKind::Module,
        ModuleDef::Function(_) => ItemKind::Function,
        ModuleDef::Adt(Adt::Struct(_)) => ItemKind::Struct,
        ModuleDef::Adt(Adt::Enum(_)) => ItemKind::Enum,
        ModuleDef::Adt(Adt::Union(_)) => ItemKind::Union,
        ModuleDef::EnumVariant(_) => ItemKind::Variant,
        ModuleDef::Const(_) => ItemKind::Const,
        ModuleDef::Static(_) => ItemKind::Static,
        ModuleDef::Trait(trait_) => {
            trait_items.extend(trait_.items(db).into_iter().filter_map(|item| {
                let kind = match item {
                    AssocItem::Function(_) => ItemKind::Function,
                    AssocItem::Const(_) => ItemKind::Const,
                    AssocItem::TypeAlias(_) => ItemKind::TypeAlias,
                };
                Some((item.name(db)?.symbol().as_str().to_owned(), kind))
            }));
            trait_items.sort();
            ItemKind::Trait
        }
        ModuleDef::TypeAlias(_) => ItemKind::TypeAlias,
        ModuleDef::BuiltinType(_) => ItemKind::Primitive,
        ModuleDef::Macro(_) => ItemKind::Macro,
    };
    let target = if let ModuleDef::Module(module) = def {
        module_path(db, keys, module)
    } else {
        let mut target = def.module(db).map_or_else(
            || DefinitionPath {
                crate_key: None,
                segments: Vec::new(),
            },
            |module| module_path(db, keys, module),
        );
        if let ModuleDef::EnumVariant(variant) = def {
            target.segments.push(
                variant
                    .parent_enum(db)
                    .name(db)
                    .symbol()
                    .as_str()
                    .to_owned(),
            );
        }
        if let Some(name) = def.name(db) {
            target.segments.push(name.symbol().as_str().to_owned());
        }
        target
    };
    Export {
        name: name.to_owned(),
        namespace,
        target,
        kind,
        trait_items,
    }
}

fn diagnostic(path: &DefinitionPath, item: AnyDiagnostic<'_>) -> FrontendDiagnostic {
    use AnyDiagnostic::*;
    let (code, message, is_error) = match item {
        UnresolvedField(field) => (
            "unresolved-field",
            format!("unknown field `{}`", field.name.symbol()),
            true,
        ),
        UnresolvedMethodCall(method) => (
            "unresolved-method",
            format!("unknown method `{}`", method.name.symbol()),
            true,
        ),
        UnresolvedImport(_) => ("unresolved-import", "unresolved import".into(), true),
        UnresolvedModule(_) => ("unresolved-module", "unresolved source module".into(), true),
        TypeMismatch(_) => (
            "type-mismatch",
            "expression type does not match its expected type".into(),
            true,
        ),
        InactiveCode(_) => ("inactive-code", "code disabled by cfg".into(), false),
        IncorrectCase(_)
        | ElidedLifetimesInPath(_)
        | RemoveTrailingReturn(_)
        | RemoveUnnecessaryElse(_)
        | UnusedMustUse(_)
        | ReplaceFilterMapNextWithFindMap(_) => {
            ("lint", "code triggered a Rust lint".into(), false)
        }
        _ => ("semantic-error", "Rust HIR reported an error".into(), true),
    };
    FrontendDiagnostic {
        site: DiagnosticSite::Module(path.clone()),
        code,
        message,
        is_error,
    }
}

#[cfg(test)]
mod tests;
