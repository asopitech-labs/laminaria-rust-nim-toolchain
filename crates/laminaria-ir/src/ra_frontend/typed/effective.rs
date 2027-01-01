//! Stable item summaries from the active module tree, after cfg and expansion.
use std::collections::BTreeMap;

use ra_ap_hir::{Function, HasVisibility, Module, ModuleDef, Semantics, Visibility};
use ra_ap_hir_def::nameres::{crate_def_map, diagnostics::DefDiagnosticKind, ModuleSource};
use ra_ap_syntax::{
    ast::{self, HasAttrs, HasVisibility as _},
    AstNode,
};
use serde::{Deserialize, Serialize};

use super::super::{database, resolution::DemandLookup};
use super::artifacts::canonical_path;
use super::declarations::plain_func;
use super::incremental::{hash, Inputs};
use super::lowering::source_provenance;
use super::reads::{source_tokens, Fingerprint};
use super::{revalidate, OwnedCrate};
use crate::types::{Provenance, SourcePosition};

pub(super) type EffectiveScopes = BTreeMap<String, EffectiveScope>;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct EffectiveScope {
    pub revision: Fingerprint,
    context: Fingerprint,
    modules: BTreeMap<String, String>,
    pub functions: BTreeMap<String, EffectiveFunction>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct EffectiveFunction {
    body: Fingerprint,
    public: bool,
    pub tokens: Fingerprint,
    pub declaration: Provenance,
    pub anchor: SourcePosition,
    pub expansion: Option<ExpandedBody>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ExpandedBody {
    pub trace: [Provenance; 3],
    pub reads: Vec<u8>,
}

impl EffectiveScope {
    pub fn widens(&self, old: &Self) -> bool {
        let mut widened = false;
        self.context == old.context
            && self.modules == old.modules
            && self.functions.keys().eq(old.functions.keys())
            && self.functions.iter().all(|(name, current)| {
                let before = &old.functions[name];
                widened |= current.public && !before.public;
                current.body == before.body
                    && current.expansion.is_some() == before.expansion.is_some()
                    && (!before.public || current.public)
            })
            && widened
    }
}

pub(super) fn capture(
    inputs: &Inputs,
    closure: &database::Closure<'_>,
    sem: &Semantics<'_, database::Database>,
    crates: &BTreeMap<&str, &OwnedCrate>,
    previous: Option<&EffectiveScopes>,
) -> EffectiveScopes {
    let lookups = DemandLookup::new(&closure.db);
    closure
        .keys
        .iter()
        .filter_map(|(&krate, &owner)| {
            let revision = inputs.effective_revision(owner)?;
            if let Some(old) = previous
                .and_then(|items| items.get(owner))
                .filter(|old| old.revision == revision)
            {
                return Some((owner.to_owned(), old.clone()));
            }
            let source = crates[owner];
            if !source.configuration.derive_dependencies.is_empty()
                || source.files.keys().any(|path| path.starts_with("$out/"))
            {
                return None;
            }
            let context = hash(
                serde_json::to_vec(&(
                    &source.name,
                    &source.root,
                    &source.configuration.edition,
                    &source.configuration.target_os,
                    &source.configuration.environment,
                    &source.dependencies,
                    inputs.effective_dependencies(owner)?,
                ))
                .ok()?,
            );
            let db = &closure.db;
            let def_map = crate_def_map(db, krate);
            if def_map.diagnostics().iter().any(|diagnostic| {
                !matches!(diagnostic.kind, DefDiagnosticKind::UnconfiguredCode { .. })
            }) {
                return None;
            }
            let mut modules = BTreeMap::new();
            let mut functions = BTreeMap::new();
            for (id, data) in def_map.modules() {
                let scope = &data.scope;
                if scope.imports().next().is_some()
                    || scope.macros().next().is_some()
                    || scope.types().any(|(_, row)| row.import.is_some())
                    || scope.values().any(|(_, row)| row.import.is_some())
                    || scope.entries().any(|(_, row)| row.is_none())
                    || scope.impls().next().is_some()
                    || scope.builtin_derive_impls().next().is_some()
                {
                    return None;
                }
                let module = Module::from(id);
                match module.definition_source(db).value {
                    ModuleSource::SourceFile(file) if file.attrs().next().is_none() => (),
                    ModuleSource::Module(module)
                        if module
                            .attrs()
                            .all(|attr| attr.simple_name().is_some_and(|n| n == "cfg")) => {}
                    _ => return None,
                }
                let path = canonical_path(closure, ModuleDef::Module(module)).ok()?;
                let visibility = match module.visibility(db) {
                    Visibility::Public => "pub".into(),
                    Visibility::PubCrate(_) => "pub(crate)".into(),
                    Visibility::Module(module, _) => {
                        canonical_path(closure, ModuleDef::Module(module.into())).ok()?
                    }
                };
                if modules.insert(path, visibility).is_some() {
                    return None;
                }
                for declaration in module.declarations(db) {
                    match declaration {
                        ModuleDef::Module(_) => (),
                        ModuleDef::Function(function) => {
                            let name = canonical_path(closure, declaration).ok()?;
                            let row = function_row(closure, sem, crates, &lookups, function)?;
                            if !row.declaration.source_file.starts_with(owner)
                                || functions.insert(name, row).is_some()
                            {
                                return None;
                            }
                        }
                        _ => return None,
                    }
                }
            }
            Some((
                owner.to_owned(),
                EffectiveScope {
                    revision,
                    context,
                    modules,
                    functions,
                },
            ))
        })
        .collect()
}

fn function_row(
    closure: &database::Closure<'_>,
    sem: &Semantics<'_, database::Database>,
    crates: &BTreeMap<&str, &OwnedCrate>,
    lookups: &DemandLookup<'_>,
    function: Function,
) -> Option<EffectiveFunction> {
    let source = sem.source(function)?;
    let syntax = source.value;
    let node = syntax.syntax();
    if !plain_func(&syntax)
        || node.descendants().skip(1).any(|node| {
            ast::Attr::can_cast(node.kind())
                || ast::MacroCall::can_cast(node.kind())
                || ast::Item::can_cast(node.kind())
        })
    {
        return None;
    }
    let public = match syntax.visibility().map(|vis| vis.kind()) {
        None => false,
        Some(ast::VisibilityKind::Pub) => true,
        _ => return None,
    };
    let result = revalidate::scalar_result(&closure.db, function)?;
    let start = syntax.fn_token()?.text_range().start();
    let range = node.text_range();
    let suffix = node.text().slice(start - range.start()..).to_string();
    let declaration = source_provenance(closure, sem, crates, node).ok()?;
    let tokens = hash(source_tokens(node).ok()?);
    let (anchor, expansion) = if source.file_id.is_macro() {
        let closed =
            revalidate::closed_syntax(closure, sem, lookups, function, source.file_id, &syntax)?;
        let trace = [
            declaration.clone(),
            source_provenance(closure, sem, crates, closed.body.syntax()).ok()?,
            source_provenance(closure, sem, crates, closed.expression.syntax()).ok()?,
        ];
        (
            declaration.span.start,
            Some(ExpandedBody {
                trace,
                reads: closed.reads.encode().ok()?,
            }),
        )
    } else {
        let original = sem.original_range_opt(node)?;
        let file = closure
            .files
            .iter()
            .find(|file| file.id.file_id(&closure.db) == original.file_id.file_id(&closure.db))?;
        (
            super::incremental::position(
                &crates[file.crate_key].files[file.path],
                usize::from(start),
            )
            .ok()?,
            None,
        )
    };
    Some(EffectiveFunction {
        body: hash(serde_json::to_vec(&(suffix, result)).ok()?),
        public,
        tokens,
        declaration,
        anchor,
        expansion,
    })
}
