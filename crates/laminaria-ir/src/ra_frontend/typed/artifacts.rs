//! Resolve requested artifact roots against the one source closure.
use std::collections::BTreeMap;
use std::io;

use ra_ap_hir::{Function, ModuleDef, Visibility};
use ra_ap_hir_def::{nameres::crate_def_map, ModuleDefId, ModuleId};

use super::super::database;
use super::incremental::Replay;
use super::invalid;

#[derive(Clone, Debug, PartialEq, Eq, Ord, PartialOrd, serde::Serialize, serde::Deserialize)]
pub enum Artifact {
    Bin(String),
    /// An explicit test driver with the same native entry ABI as a binary.
    Test(String),
    Cdylib(LibraryRoots),
    Staticlib(LibraryRoots),
}

#[derive(Clone, Debug, PartialEq, Eq, Ord, PartialOrd, serde::Serialize, serde::Deserialize)]
pub enum LibraryRoots {
    /// Native export name -> owning Rust definition path.
    Exports(BTreeMap<String, String>),
    /// Request an archive/shared library rooted in one crate's public
    /// function surface. Module paths qualify native export names with dots.
    Crate(String),
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub enum ArtifactKind {
    Bin,
    Test,
    Cdylib,
    Staticlib,
}

impl ArtifactKind {
    pub fn is_executable(self) -> bool {
        matches!(self, Self::Bin | Self::Test)
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct ArtifactRoots {
    pub kind: ArtifactKind,
    /// Native export name -> shared graph symbol.
    pub exports: BTreeMap<String, String>,
}

pub(super) enum Root {
    Cached(String),
    Fresh(Function),
}

pub(super) type Demands = BTreeMap<String, (ArtifactKind, BTreeMap<String, Root>)>;

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-@".contains(&byte))
}

pub(super) fn resolve(
    closure: &database::Closure<'_>,
    requests: &BTreeMap<String, Artifact>,
    replay: Option<&Replay<'_>>,
) -> io::Result<Demands> {
    if requests.is_empty() {
        return Err(invalid("no requested artifacts"));
    }
    requests
        .iter()
        .map(|(name, request)| {
            if !valid_name(name) {
                return Err(invalid(format!("invalid artifact name {name}")));
            }
            if let Some(roots) = replay.and_then(|replay| replay.ready_bindings(name, request)) {
                let bindings = roots
                    .exports
                    .iter()
                    .map(|(export, symbol)| (export.clone(), Root::Cached(symbol.clone())))
                    .collect();
                return Ok((name.clone(), (roots.kind, bindings)));
            }
            let (kind, roots) = match request {
                Artifact::Bin(entry) | Artifact::Test(entry) => {
                    let kind = if matches!(request, Artifact::Bin(_)) {
                        ArtifactKind::Bin
                    } else {
                        ArtifactKind::Test
                    };
                    (kind, [("main".into(), function(closure, entry)?)].into())
                }
                Artifact::Cdylib(roots) | Artifact::Staticlib(roots) => {
                    let kind = if matches!(request, Artifact::Cdylib(_)) {
                        ArtifactKind::Cdylib
                    } else {
                        ArtifactKind::Staticlib
                    };
                    (kind, library(closure, roots)?)
                }
            };
            if roots.is_empty() {
                return Err(invalid(format!("artifact {name} has no function roots")));
            }
            Ok((
                name.clone(),
                (
                    kind,
                    roots
                        .into_iter()
                        .map(|(export, function)| (export, Root::Fresh(function)))
                        .collect(),
                ),
            ))
        })
        .collect()
}

fn root_crate(closure: &database::Closure<'_>, owner: &str) -> io::Result<ra_ap_base_db::Crate> {
    closure
        .keys
        .iter()
        .find_map(|(id, key)| (*key == owner).then_some(*id))
        .ok_or_else(|| invalid(format!("unknown artifact root crate {owner}")))
}

pub(super) fn canonical_path(
    closure: &database::Closure<'_>,
    def: ModuleDef,
) -> io::Result<String> {
    let db = &closure.db;
    if let ModuleDef::Module(module) = def {
        let owner = closure.keys[&ra_ap_base_db::Crate::from(module.krate(db))];
        return Ok(std::iter::once(owner.to_owned())
            .chain(
                module
                    .path_segments(db)
                    .map(|name| super::super::canonical_identifier(name.as_str()).to_owned()),
            )
            .collect::<Vec<_>>()
            .join("::"));
    }
    let module = def
        .module(db)
        .ok_or_else(|| invalid("definition has no owning module"))?;
    let owner = closure.keys[&ra_ap_base_db::Crate::from(module.krate(db))];
    let path = def
        .canonical_path(db, ra_ap_syntax::Edition::Edition2024)
        .ok_or_else(|| invalid("definition has no canonical path"))?;
    Ok(if path.is_empty() {
        owner.into()
    } else {
        let path = path
            .split("::")
            .map(super::super::canonical_identifier)
            .collect::<Vec<_>>()
            .join("::");
        format!("{owner}::{path}")
    })
}

pub(super) fn function(closure: &database::Closure<'_>, path: &str) -> io::Result<Function> {
    let (owner, path) = path
        .split_once("::")
        .ok_or_else(|| invalid("artifact root requires crate::function"))?;
    let db = &closure.db;
    let mut module = ra_ap_hir::Crate::from(root_crate(closure, owner)?).root_module(db);
    let mut segments = path.split("::").peekable();
    while let Some(segment) = segments.next() {
        let definition = module.declarations(db).into_iter().find(|definition| {
            definition
                .name(db)
                .is_some_and(|name| name.as_str() == super::super::canonical_identifier(segment))
        });
        match definition {
            Some(ModuleDef::Module(child)) if segments.peek().is_some() => module = child,
            Some(ModuleDef::Function(function)) if segments.peek().is_none() => {
                return Ok(function)
            }
            _ => break,
        }
    }
    Err(invalid(format!("unknown artifact root {owner}::{path}")))
}

fn library(
    closure: &database::Closure<'_>,
    roots: &LibraryRoots,
) -> io::Result<BTreeMap<String, Function>> {
    match roots {
        LibraryRoots::Exports(exports) => exports
            .iter()
            .map(|(name, path)| Ok((name.clone(), function(closure, path)?)))
            .collect(),
        LibraryRoots::Crate(owner) => {
            let map = crate_def_map(&closure.db, root_crate(closure, owner)?);
            let mut exports = BTreeMap::new();
            public_functions(
                closure,
                map.root_module_id(),
                "",
                &mut Vec::new(),
                &mut exports,
            );
            Ok(exports)
        }
    }
}

fn public_functions(
    closure: &database::Closure<'_>,
    module: ModuleId,
    prefix: &str,
    ancestors: &mut Vec<ModuleId>,
    exports: &mut BTreeMap<String, Function>,
) {
    ancestors.push(module);
    for (name, scope) in module.def_map(&closure.db)[module].scope.entries() {
        let public = scope.filter_visibility(|vis| vis == Visibility::Public);
        if let Some(ModuleDef::Function(function)) = public.take_values().map(ModuleDef::from) {
            exports.insert(format!("{prefix}{}", name.as_str()), function);
        }
        if let Some(ModuleDefId::ModuleId(child)) = public.take_types() {
            if !ancestors.contains(&child) {
                public_functions(
                    closure,
                    child,
                    &format!("{prefix}{}.", name.as_str()),
                    ancestors,
                    exports,
                );
            }
        }
    }
    ancestors.pop();
}
