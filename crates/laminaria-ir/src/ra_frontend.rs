//! Name resolution and diagnostics for a LAMINARIA-owned Rust closure.
//! Each analysis builds a fresh database and returns only LAMINARIA-owned values.

mod database;
pub(crate) mod derives;
mod resolution;

fn canonical_identifier(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}
pub mod typed;

pub(crate) use resolution::{DeriveItem, DeriveOutput, DeriveOutputs, Resolution};

use std::collections::BTreeMap;

use ra_ap_base_db::Crate;
use ra_ap_hir::{Adt, AnyDiagnostic, AssocItem, Module, ModuleDef};
use ra_ap_syntax::AstNode;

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

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AmbiguousExport {
    pub module: DefinitionPath,
    pub name: String,
    pub namespace: Namespace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Analysis {
    /// All crate roots and modules reachable through their public exports.
    /// Module aliases point at these canonical rows, so alias cycles are finite.
    /// This is an export and trait-member projection for the A6 experiment.
    pub exports: BTreeMap<DefinitionPath, Vec<Export>>,
    pub ambiguous_exports: Vec<AmbiguousExport>,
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
    let database::Closure { db, keys, files } = database::build(crates, &BTreeMap::new())?;
    let resolution = Resolution::new(db, keys, &BTreeMap::new());
    let db = resolution.database();
    let (reported, mut diagnostics): (std::collections::HashSet<_>, Vec<_>) = resolution
        .diagnosed_imports()
        .map(|(id, error)| (resolution.import_site(id), error))
        .unzip();
    for file in &files {
        for error in file.id.parse(db).errors() {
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

    for (path, id) in resolution.modules() {
        let mut found = Vec::new();
        Module::from(id).diagnostics(db, &mut found, false);
        diagnostics.extend(found.into_iter().filter_map(|item| {
            if let AnyDiagnostic::UnresolvedImport(import) = &item {
                if reported.contains(&(import.decl.file_id, import.decl.value.text_range())) {
                    return None;
                }
            }
            Some(diagnostic(db, path, item))
        }));
    }
    diagnostics.extend(resolution.ambiguity_diagnostics(&files));
    diagnostics.sort();
    let (exports, ambiguous_exports) = resolution.exports();
    Ok(Analysis {
        exports,
        ambiguous_exports,
        diagnostics,
    })
}

impl Resolution {
    pub(crate) fn for_sources(
        crates: &[CrateInput<'_>],
        derives: &BTreeMap<&str, derives::RustDeriveCrate>,
    ) -> Result<Self, String> {
        let database::Closure { db, keys, .. } = database::build(crates, derives)?;
        Ok(Self::new(db, keys, derives))
    }
}

fn module_path(
    db: &database::Database,
    keys: &BTreeMap<Crate, String>,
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

fn export(
    db: &database::Database,
    keys: &BTreeMap<Crate, String>,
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
    Export {
        name: name.to_owned(),
        namespace,
        target: definition_path(db, keys, def),
        kind,
        trait_items,
    }
}

fn definition_path(
    db: &database::Database,
    keys: &BTreeMap<Crate, String>,
    def: ModuleDef,
) -> DefinitionPath {
    if let ModuleDef::Module(module) = def {
        return module_path(db, keys, module);
    }
    let mut target = def.module(db).map_or_else(
        || DefinitionPath {
            crate_key: None,
            segments: Vec::new(),
        },
        |module| module_path(db, keys, module),
    );
    if let ModuleDef::EnumVariant(variant) = def {
        target
            .segments
            .push(variant.parent_enum(db).name(db).as_str().to_owned());
    }
    if let Some(name) = def.name(db) {
        target.segments.push(name.as_str().to_owned());
    }
    target
}

fn diagnostic(
    db: &database::Database,
    path: &DefinitionPath,
    item: AnyDiagnostic<'_>,
) -> FrontendDiagnostic {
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
        UnresolvedImport(import) => {
            let root = import.decl.file_id.parse_or_expand(db);
            let leaf = import.decl.value.to_node(&root);
            (
                "unresolved-import",
                format!("unresolved import `{}`", leaf.syntax().text()),
                true,
            )
        }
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
