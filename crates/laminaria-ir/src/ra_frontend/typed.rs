//! Demand-driven A6 projection from one immutable, caller-resolved Rust view.
//! Only owned values can cross the publication boundary.

mod artifacts;
mod declarations;
mod effective;
mod identity;
mod incremental;
mod literals;
mod lowering;
mod reads;
mod revalidate;
mod selection;
pub mod sources;

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ra_ap_cfg::CfgOptions;
use ra_ap_hir::{Semantics, Symbol};

use super::{database, CrateInput};
use crate::rust_frontend::{RustConfiguration, RustItemGraph};

pub use artifacts::{Artifact, ArtifactKind, ArtifactRoots, LibraryRoots};
pub use incremental::{
    Cache, CallEdgeDelta, ChangeReport, CopyReaders, ImpactReport, ItemPayloads, NativePlacement,
    ObjectPartition, TestSelection,
};
pub use reads::{Dependency, DependencySet, RejectedDemand, SelectedDeclaration};

pub const TARGET: &str = "x86_64-unknown-linux-gnu";
pub const DATA_LAYOUT: &str =
    "e-m:e-p270:32:32-p271:32:32-p272:64:64-i64:64-f80:128-n8:16:32:64-S128";

#[derive(Clone)]
pub struct OwnedCrate {
    key: String,
    name: String,
    root: String,
    files: BTreeMap<String, String>,
    dependencies: BTreeMap<String, String>,
    configuration: RustConfiguration,
    sysroot: bool,
}

impl OwnedCrate {
    pub fn from_input(input: CrateInput<'_>, configuration: RustConfiguration) -> Self {
        Self {
            key: input.key.into(),
            name: input.name.into(),
            root: input.root.into(),
            files: input
                .files
                .into_iter()
                .map(|(path, text)| (path.into(), text.into()))
                .collect(),
            dependencies: input
                .dependencies
                .into_iter()
                .map(|(alias, key)| (alias.into(), key.into()))
                .collect(),
            configuration: RustConfiguration {
                edition: input.edition.into(),
                ..configuration
            },
            sysroot: false,
        }
    }

    /// Supply source for a crate in the selected Rust sysroot.
    pub fn from_sysroot_input(input: CrateInput<'_>, configuration: RustConfiguration) -> Self {
        Self {
            sysroot: true,
            ..Self::from_input(input, configuration)
        }
    }

    fn input(&self) -> CrateInput<'_> {
        CrateInput {
            key: &self.key,
            name: &self.name,
            edition: &self.configuration.edition,
            root: &self.root,
            files: self
                .files
                .iter()
                .map(|(path, text)| (path.as_str(), text.as_str()))
                .collect(),
            dependencies: self
                .dependencies
                .iter()
                .map(|(alias, key)| (alias.as_str(), key.as_str()))
                .collect(),
        }
    }

    fn cfg_atoms(&self) -> io::Result<BTreeSet<(String, Option<String>)>> {
        let mut cfg = BTreeSet::new();
        for (key, value) in RustConfiguration::target_cfg_environment(TARGET) {
            let key = key["CARGO_CFG_".len()..].to_ascii_lowercase();
            if value.is_empty() && matches!(key.as_str(), "unix" | "windows") {
                cfg.insert((key, None));
            } else {
                cfg.extend(
                    value
                        .split(',')
                        .map(|value| (key.clone(), Some(value.into()))),
                );
            }
        }
        cfg.extend(
            self.configuration
                .features
                .iter()
                .map(|feature| ("feature".into(), Some(feature.clone()))),
        );
        for cfg_arg in &self.configuration.custom_cfg {
            let atom = match cfg_arg.split_once('=') {
                Some((key, value)) => (
                    key.trim().to_owned(),
                    Some(
                        serde_json::from_str(value.trim())
                            .map_err(|_| invalid("invalid cfg value"))?,
                    ),
                ),
                None => (cfg_arg.trim().to_owned(), None),
            };
            cfg.insert(atom);
        }
        if self.configuration.test {
            cfg.insert(("test".into(), None));
        }
        Ok(cfg)
    }

    fn settings(&self) -> io::Result<database::CrateSettings> {
        if self.configuration.target_os != "linux" {
            return Err(invalid("typed frontend only supports the Linux GNU view"));
        }
        let mut cfg = CfgOptions::default();
        for (key, value) in self.cfg_atoms()? {
            match value {
                Some(value) => cfg.insert_key_value(Symbol::intern(&key), Symbol::intern(&value)),
                None => cfg.insert_atom(Symbol::intern(&key)),
            }
        }
        let mut env = ra_ap_base_db::Env::default();
        for (key, value) in &self.configuration.environment {
            env.set(key, value.clone());
        }
        Ok(database::CrateSettings {
            cfg,
            env,
            sysroot: self.sysroot,
            generated: self.files.keys().any(|path| path.starts_with("$out/")),
        })
    }
}

/// Artifact demands over an immutable, already resolved dependency closure.
/// Crate entries supply language scopes within this view.
#[derive(Clone)]
pub struct Snapshot(Arc<Revision>);

struct Revision {
    artifacts: BTreeMap<String, Artifact>,
    crates: Box<[OwnedCrate]>,
    analyzed: Mutex<Option<Arc<Analysis>>>,
}

pub struct Analysis {
    pub graph: RustItemGraph,
    pub artifacts: BTreeMap<String, ArtifactRoots>,
    pub diagnostics: Vec<Diagnostic>,
    origins: BTreeMap<String, incremental::Origin>,
    effective: effective::EffectiveScopes,
}

impl Analysis {
    /// Lexical module recorded before monomorphization or native aliases.
    pub fn declaration_scope(&self, item: &str) -> Option<&str> {
        let declaration = &self.origins.get(item)?.declaration.id;
        declaration
            .split_once("::impl<")
            .or_else(|| declaration.rsplit_once("::"))
            .map(|(module, _)| module)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Diagnostic {
    pub owner: String,
    pub kind: DiagnosticKind,
    pub text: String,
    pub location: Option<crate::types::Provenance>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DiagnosticKind {
    UnresolvedExternCrate,
    UnresolvedImport,
}

pub struct Pending {
    input: Snapshot,
    analysis: Arc<Analysis>,
    pub metrics: Metrics,
}

#[derive(Debug, Default)]
pub struct Metrics {
    pub cache_loaded: bool,
    pub restamped_files: Vec<RestampedFile>,
    /// Entire owners invalidated before item reads are compared.
    pub invalidated_scopes: BTreeSet<String>,
    /// Bodies proved reusable with the current HIR without requesting inference.
    pub verified_bodies: BTreeSet<String>,
    pub database_built: bool,
    pub name_tables: Duration,
    pub name_scopes: usize,
    pub resolved_roots: usize,
    pub reused_roots: usize,
    /// Declared bodies prepared from RA inference in this analysis.
    pub prepared_bodies: Vec<String>,
    /// Concrete bodies projected by the shared demand queue and A7 worklist.
    pub projected_bodies: Vec<String>,
    /// Concrete generic instances lowered by A7, excluding replay.
    pub monomorphized_bodies: Vec<String>,
    /// Concrete owned bodies replayed without requesting RA body inference.
    pub reused_bodies: Vec<String>,
}

#[derive(Debug)]
pub struct RestampedFile {
    pub owner: String,
    pub path: String,
    /// The stamp cannot be used to prove item-local effects.
    pub opaque: bool,
}

impl Snapshot {
    pub fn new(entry_crate: &str, crates: Vec<OwnedCrate>) -> Self {
        Self::for_artifacts(
            crates,
            [(
                entry_crate.into(),
                Artifact::Bin(format!("{entry_crate}::main")),
            )]
            .into(),
        )
    }

    pub fn for_artifacts(
        mut crates: Vec<OwnedCrate>,
        artifacts: BTreeMap<String, Artifact>,
    ) -> Self {
        crates.sort_by(|left, right| left.key.cmp(&right.key));
        Self(Arc::new(Revision {
            artifacts,
            crates: crates.into(),
            analyzed: Mutex::new(None),
        }))
    }

    pub fn cache_scope(&self) -> io::Result<[u8; 32]> {
        let dependencies = self
            .0
            .crates
            .iter()
            .flat_map(|krate| krate.dependencies.values().map(String::as_str))
            .collect::<BTreeSet<_>>();
        let owners = self
            .0
            .crates
            .iter()
            .map(|krate| krate.key.as_str())
            .collect::<BTreeSet<_>>();
        let roots = &owners - &dependencies;
        let roots = if roots.is_empty() { &owners } else { &roots };
        Ok(incremental::hash(serde_json::to_vec(&(
            "typed-owner-roots-v1",
            TARGET,
            roots,
        ))?))
    }

    pub fn analyze_for_cache(
        &self,
        budget_bytes: u64,
        previous: Option<&Cache>,
        check_revision: impl FnOnce([u8; 32]) -> io::Result<()>,
    ) -> io::Result<(Pending, Cache)> {
        let mut restamped_files = Vec::new();
        let inputs = incremental::Inputs::capture(
            &self.0.crates,
            previous.map(Cache::inputs),
            &mut restamped_files,
        )?;
        check_revision(inputs.digest()?)?;
        let mut replay = previous.map(|cache| cache.replay(&inputs));
        let mut pending = self.analyze_with(budget_bytes, replay.as_mut(), Some(&inputs))?;
        pending.metrics.cache_loaded = previous.is_some();
        pending.metrics.restamped_files = restamped_files;
        if let Some(replay) = &replay {
            pending.metrics.invalidated_scopes = replay.invalidated_scopes.clone();
        }
        let mut cache = Cache::new(inputs, self.0.artifacts.clone(), &pending.analysis);
        if let Some(replay) = &replay {
            cache.preserve_requests(replay)?;
        }
        Ok((pending, cache))
    }

    /// Only demanded definitions and their transitive callees request body
    /// inference. DefMap creation and signature queries may read other items.
    pub fn analyze(&self, budget_bytes: u64) -> io::Result<Pending> {
        self.analyze_with(budget_bytes, None, None)
    }

    fn analyze_with(
        &self,
        budget_bytes: u64,
        replay: Option<&mut incremental::Replay<'_>>,
        source_stamps: Option<&incremental::Inputs>,
    ) -> io::Result<Pending> {
        // A second caller requesting the same closure joins the result of the
        // first analysis, even before either caller publishes it.
        let mut analyzed = self.0.analyzed.lock().map_err(invalid)?;
        if let Some(analysis) = analyzed.as_ref() {
            return Ok(Pending {
                input: self.clone(),
                analysis: analysis.clone(),
                metrics: Metrics::default(),
            });
        }
        let (analysis, metrics) = self.compute_analysis(budget_bytes, replay, source_stamps)?;
        let analysis = Arc::new(analysis);
        *analyzed = Some(analysis.clone());
        Ok(Pending {
            input: self.clone(),
            analysis,
            metrics,
        })
    }

    /// Evaluate a candidate graph without publishing it into this snapshot.
    pub fn analyze_proposed(&self, budget_bytes: u64, previous: &Cache) -> io::Result<Analysis> {
        let inputs =
            incremental::Inputs::capture(&self.0.crates, Some(previous.inputs()), &mut Vec::new())?;
        let mut replay = previous.replay(&inputs);
        self.compute_analysis(budget_bytes, Some(&mut replay), Some(&inputs))
            .map(|(analysis, _)| analysis)
    }

    fn compute_analysis(
        &self,
        budget_bytes: u64,
        mut replay: Option<&mut incremental::Replay<'_>>,
        source_stamps: Option<&incremental::Inputs>,
    ) -> io::Result<(Analysis, Metrics)> {
        if let Some(replay) = replay.as_deref() {
            if let Some(analysis) = replay.restore(&self.0.artifacts)? {
                let mut metrics = Metrics {
                    reused_roots: analysis
                        .artifacts
                        .values()
                        .map(|root| root.exports.len())
                        .sum(),
                    ..Metrics::default()
                };
                for symbol in analysis.graph.items().keys() {
                    if replay.projected(symbol) {
                        metrics.projected_bodies.push(symbol.clone());
                    } else {
                        metrics.reused_bodies.push(symbol.clone());
                    }
                }
                return Ok((analysis, metrics));
            }
        }
        require_memory_limit(budget_bytes)?;
        let inputs: Vec<_> = self.0.crates.iter().map(OwnedCrate::input).collect();
        let configs = self
            .0
            .crates
            .iter()
            .map(|source| Ok((source.key.as_str(), source.settings()?)))
            .collect::<io::Result<BTreeMap<_, _>>>()?;
        let started = Instant::now();
        let closure =
            database::build_configured(&inputs, &BTreeMap::new(), &configs, Some(DATA_LAYOUT))
                .map_err(invalid)?;
        let db = &closure.db;
        let mut metrics = Metrics {
            database_built: true,
            ..Metrics::default()
        };
        let source_by_key = self
            .0
            .crates
            .iter()
            .map(|item| (item.key.as_str(), item))
            .collect();
        let sem = Semantics::new(db);
        let effective = source_stamps.map_or_else(BTreeMap::new, |inputs| {
            effective::capture(
                inputs,
                &closure,
                &sem,
                &source_by_key,
                replay.as_deref().map(incremental::Replay::effective_scopes),
            )
        });
        if let Some(replay) = replay.as_deref_mut() {
            if let Some(verified) =
                source_stamps.and_then(|inputs| replay.refine(inputs, &effective))
            {
                metrics.verified_bodies = verified;
            }
            let checked = revalidate::closed_bodies(&closure, &sem, &source_by_key, replay);
            metrics.verified_bodies.extend(checked.keys().cloned());
            replay.verified(checked);
        }
        let replay = replay.as_deref();
        let demands = artifacts::resolve(&closure, &self.0.artifacts, replay)?;
        metrics.name_tables = started.elapsed();
        let mut analysis = lowering::lower(
            &sem,
            &closure,
            &source_by_key,
            demands,
            replay,
            &mut metrics,
        )?;
        analysis.effective = effective;
        Ok((analysis, metrics))
    }

    /// Called with the current snapshot under the owner's publication claim.
    /// Untracked RA queries make any intervening snapshot edit a retry.
    pub fn publish(&self, pending: Pending) -> io::Result<Arc<Analysis>> {
        if !Arc::ptr_eq(&self.0, &pending.input.0) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "typed analysis snapshot changed",
            ));
        }
        Ok(pending.analysis)
    }
}

fn require_memory_limit(budget_bytes: u64) -> io::Result<()> {
    let limits = std::fs::read_to_string("/proc/self/limits")?;
    let hard_limit = limits.lines().find_map(|line| {
        line.strip_prefix("Max address space")?
            .split_whitespace()
            .nth(1)?
            .parse::<u64>()
            .ok()
    });
    if hard_limit.is_some_and(|limit| limit <= budget_bytes) {
        return Ok(());
    }
    Err(invalid(format!(
        "typed analysis requires a hard RLIMIT_AS of at most {budget_bytes} bytes"
    )))
}

fn invalid(message: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}
