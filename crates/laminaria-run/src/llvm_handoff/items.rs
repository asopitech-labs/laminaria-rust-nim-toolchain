//! A9–A12 for an immutable, owned Rust item snapshot.
use super::{
    atomic_write, matches_digest, publish, run_command, Fingerprint, LlvmIrBackend, Scratch,
    IR_OUTPUT_VERSION,
};
use laminaria_ir::invalidation::DirtyReason;
use laminaria_ir::ra_frontend::typed::{DATA_LAYOUT, TARGET};
use laminaria_ir::rust_frontend::{
    lower_rust_graph_configured, CodegenItems, RustConfiguration, RustGraphUnit, RustItemGraph,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

mod artifact;
mod bindings;
mod cluster;
mod native_demand;
mod native_impact;
pub use native_impact::NativeImpact;
mod pack;
mod worker;

use super::{build_script::link, NativeLinkInputs};
use pack::{sync_directory, Packs};
use worker::Worker;

pub use artifact::{ArtifactBuild, ArtifactObjects, TypedItemBuild};

type FactIndex = BTreeMap<(String, String), Fingerprint>;

const SCHEMA: &str = "item-handoff-v3";

/// One owner of the active item snapshot. An OS lock covers claims,
/// publication, linking and eviction, and is released on process exit.
#[derive(Clone)]
pub struct ItemHandoff {
    backend: LlvmIrBackend,
    root: PathBuf,
    llvm: Fingerprint,
    objcopy: Option<Fingerprint>,
    runtime: LinuxRuntime,
    worker: Arc<Scratch>,
    worker_files: GeneratedFiles,
    execution: Option<ItemExecution>,
    typed_codegen: TypedCodegenProfile,
    strip_typed_executables: bool,
}

/// LLVM code generation policy for typed AOT item bodies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TypedCodegenProfile {
    Baseline,
    #[default]
    Optimized,
}

impl TypedCodegenProfile {
    fn worker_arg(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Optimized => "optimized",
        }
    }
}

/// Object boundaries and process scheduling are independent of item identity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ItemExecution {
    Whole,
    Items,
    Clusters,
    Workers,
    #[default]
    ClusterWorkers,
}

impl ItemExecution {
    fn parallel(self) -> bool {
        matches!(self, Self::Workers | Self::ClusterWorkers)
    }
}

#[derive(Clone, Copy, Default, Debug, serde::Serialize)]
pub struct GeneratedFiles {
    pub count: u64,
    pub logical: u64,
    pub allocated: u64,
}

impl GeneratedFiles {
    fn record(&mut self, metadata: Metadata) {
        self.count += 1;
        self.logical += metadata.len();
        self.allocated += metadata.blocks() * 512;
    }
}

#[derive(Default, Debug, serde::Serialize)]
pub struct ItemMetrics {
    pub transient: GeneratedFiles,
    pub facts: GeneratedFiles,
    pub objects: GeneratedFiles,
    pub index: GeneratedFiles,
    pub executable: GeneratedFiles,
    /// Blocks allocated by the complete item CAS after publication.
    pub cas_allocated: u64,
    pub materialization: Duration,
    pub lld: Duration,
    pub worker_launches: u64,
    pub group_misses: usize,
    pub group_splits: usize,
    pub llvm_items: usize,
    /// Definitions inspected by LLVM for shared return proofs without emitting objects.
    pub llvm_summary_items: usize,
    /// Generated object paths passed to the artifact linker on cache misses.
    pub link_object_inputs: usize,
    pub fsyncs: u64,
}

#[derive(Debug)]
pub struct ItemBuild {
    pub executable: PathBuf,
    pub rebuilt: BTreeMap<String, DirtyReason>,
    pub object_hits: usize,
    pub relinked: bool,
    pub metrics: ItemMetrics,
    pub instances: BTreeMap<laminaria_ir::monomorphization::InstantiationKey, PathBuf>,
    pub symbols: BTreeMap<String, PathBuf>,
    pub groups: Vec<Vec<String>>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Symbol {
    #[serde(with = "digest_text")]
    abi_inputs: Fingerprint,
    #[serde(with = "digest_text")]
    a9: Fingerprint,
    #[serde(with = "digest_text")]
    action: Fingerprint,
    #[serde(with = "digest_text")]
    object: Fingerprint,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct FactRow(String, String, #[serde(with = "digest_text")] Fingerprint);

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
struct Snapshot {
    facts: Vec<FactRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_scripts: Option<Vec<super::build_script::ScriptRoot>>,
    symbols: BTreeMap<String, Symbol>,
    #[serde(with = "digest_text")]
    link: Fingerprint,
    #[serde(with = "digest_text")]
    executable: Fingerprint,
    #[serde(with = "digest_text")]
    llvm: Fingerprint,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        with = "artifact::receipts"
    )]
    artifacts: BTreeMap<String, artifact::Receipt>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    typed: BTreeMap<String, artifact::FrontendReceipt>,
    #[serde(default, skip_serializing_if = "is_zero")]
    typed_generation: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    typed_epoch: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

mod digest_text {
    use super::*;

    pub(super) fn serialize<S: serde::Serializer>(
        digest: &Fingerprint,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex(digest))
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Fingerprint, D::Error> {
        use serde::de::Error as _;

        let digest = String::deserialize(deserializer)?;
        if digest.len() != 64 {
            return Err(D::Error::custom("invalid item digest length"));
        }
        let mut bytes = [0; 32];
        let (pairs, _) = digest.as_bytes().as_chunks::<2>();
        for (byte, pair) in bytes.iter_mut().zip(pairs) {
            let pair = std::str::from_utf8(pair).map_err(D::Error::custom)?;
            *byte = u8::from_str_radix(pair, 16).map_err(D::Error::custom)?;
        }
        Ok(bytes)
    }
}

impl ItemHandoff {
    pub fn new(backend: LlvmIrBackend, cas: &Path) -> io::Result<Self> {
        let backend = LlvmIrBackend {
            llvm_bin: std::path::absolute(backend.llvm_bin)?,
            scratch: std::path::absolute(backend.scratch)?,
        };
        let mut files = BTreeMap::new();
        let library = worker::llvm_library(&backend.llvm_bin)?;
        let llvm = tool_inputs(
            &backend.llvm_bin,
            &["llc", "clang"],
            &[
                IR_OUTPUT_VERSION,
                TARGET.as_bytes(),
                DATA_LAYOUT.as_bytes(),
                worker::SOURCE.as_bytes(),
                &file_digest(&library, &mut files)?,
            ],
            &mut files,
        )?;
        let runtime = LinuxRuntime::resolve(&backend.llvm_bin, &mut files)?;
        let objcopy = backend
            .llvm_bin
            .join("llvm-objcopy")
            .try_exists()?
            .then(|| tool_inputs(&backend.llvm_bin, &["llvm-objcopy"], &[], &mut files))
            .transpose()?;
        let (worker, worker_files) = worker::build(&backend, &library, &runtime)?;
        Ok(Self {
            backend,
            root: std::path::absolute(cas)?.join(SCHEMA),
            llvm,
            objcopy,
            runtime,
            worker: Arc::new(worker),
            worker_files,
            execution: None,
            typed_codegen: TypedCodegenProfile::default(),
            strip_typed_executables: false,
        })
    }

    /// Files written during construction, including the temporary worker object.
    pub fn initialization_files(&self) -> GeneratedFiles {
        self.worker_files
    }

    pub fn with_execution(mut self, execution: ItemExecution) -> Self {
        self.execution = Some(execution);
        self
    }

    pub fn with_typed_codegen(mut self, profile: TypedCodegenProfile) -> Self {
        self.typed_codegen = profile;
        self
    }

    /// Request removal of static symbols and debug sections from typed
    /// executable outputs, including explicit test drivers.
    pub fn with_stripped_typed_executables(mut self, strip: bool) -> Self {
        self.strip_typed_executables = strip;
        self
    }

    /// Small source graphs use the same A6 resolver and A7 worklist as the
    /// workspace path. The result is linked from one A11 manifest.
    pub fn build_sources(
        &self,
        sources: &[RustGraphUnit<'_>],
        configurations: &BTreeMap<&str, RustConfiguration>,
    ) -> io::Result<ItemBuild> {
        let _claim = self.lock()?;
        let graph = lower_rust_graph_configured(sources, configurations, TARGET)
            .map_err(super::llvm_diagnostics)?
            .into_items()?;
        self.build_snapshot(&graph, None, &[])
    }

    pub fn build_workspace(
        &self,
        manifest: &Path,
        binary: &str,
        features: &super::RustWorkspaceFeatures,
        source_roots: &[PathBuf],
    ) -> io::Result<ItemBuild> {
        let _claim = self.lock()?;
        let crates = super::inspect_rust_workspace(manifest, binary, features, source_roots)?;
        let (graph, roots, links) = self
            .host_handoff()
            .prepare_workspace(&crates, Some(self))?
            .into_items()?;
        self.build_snapshot(&graph, Some(roots), &links)
    }

    pub(super) fn host_handoff(&self) -> super::LlvmHandoff<LlvmIrBackend> {
        super::LlvmHandoff {
            backend: self.backend.clone(),
            fingerprint: hex(&address(b"host", &[&self.llvm, &self.runtime.identity])),
            cas: self.root.join("host"),
            state: super::GraphState::default(),
        }
    }

    pub(super) fn with_cas(&self, cas: &Path) -> Self {
        Self {
            root: cas.join(SCHEMA),
            ..self.clone()
        }
    }

    pub fn build(&self, graph: &RustItemGraph) -> io::Result<ItemBuild> {
        let _claim = self.lock()?;
        self.build_snapshot(graph, None, &[])
    }

    fn build_snapshot(
        &self,
        graph: &RustItemGraph,
        host_scripts: Option<Vec<super::build_script::ScriptRoot>>,
        links: &[link::Owner],
    ) -> io::Result<ItemBuild> {
        if !graph.items().contains_key("main") {
            return Err(invalid("native item graph has no main"));
        }
        let codegen = graph.codegen_items(false)?;
        let graph = &codegen;
        let nodes = graph.reachable();
        let before = self.snapshot()?;
        let mut next = Snapshot {
            llvm: self.llvm,
            host_scripts,
            artifacts: before.artifacts.clone(),
            typed: before.typed.clone(),
            typed_generation: before.typed_generation,
            typed_epoch: before.typed_epoch,
            ..Snapshot::default()
        };
        let mut metrics = ItemMetrics::default();
        let mut packs = Packs::open(&self.root)?;
        let (mut facts, static_symbols) = Self::describe_items(
            graph,
            &nodes,
            |kind, data| packs.fact(kind, data),
            &mut next,
        )?;
        let execution = self.execution.unwrap_or_default();
        let mut groups = match execution {
            ItemExecution::Whole => vec![nodes
                .iter()
                .copied()
                .chain(static_symbols.iter().map(String::as_str))
                .collect()],
            ItemExecution::Items | ItemExecution::Workers => {
                nodes.iter().map(|name| vec![*name]).collect()
            }
            ItemExecution::Clusters | ItemExecution::ClusterWorkers => {
                cluster::groups(graph, &nodes)
            }
        };
        // Keep static definitions independent so replacing an initializer
        // invalidates only its producer in all incremental configurations.
        if execution != ItemExecution::Whole {
            groups.extend(static_symbols.iter().map(|name| vec![name.as_str()]));
        }
        packs.flush_facts(&mut metrics)?;
        let jobs = groups
            .into_iter()
            .map(|members| Job::new(members, &next, &self.llvm, None))
            .collect();
        let results = self.compile(graph, &mut packs, &mut metrics, &next, jobs)?;
        let mut groups: Vec<Vec<String>> = Vec::with_capacity(results.len());
        let mut rebuilt = BTreeMap::new();
        for (job, object, emitted) in results {
            groups.push(job.members.iter().map(|member| (*member).into()).collect());
            for symbol in job.members {
                let row = next.symbols.get_mut(symbol).expect("planned item");
                row.action = job.key;
                row.object = object;
                if emitted {
                    let reason = match before.symbols.get(symbol) {
                        Some(previous) if previous.action == row.action => {
                            DirtyReason::ArtifactMissing
                        }
                        Some(_) if before.llvm != self.llvm => DirtyReason::ToolChanged,
                        Some(previous) if previous.a9 == row.a9 => DirtyReason::GroupChanged,
                        Some(previous) if previous.abi_inputs == row.abi_inputs => {
                            DirtyReason::BodyOnly
                        }
                        Some(_) => DirtyReason::InterfaceChanged,
                        None => DirtyReason::NewUnit,
                    };
                    rebuilt.insert(symbol.into(), reason);
                }
            }
        }
        groups.sort_unstable();
        let mut instances = BTreeMap::new();
        for symbol in nodes {
            if let Some(key) = &graph.items()[symbol].instance {
                if instances
                    .insert(key.clone(), self.blob_path(&next.symbols[symbol].object))
                    .is_some()
                {
                    return Err(invalid("multiple producers of an InstantiationKey"));
                }
            }
        }
        let native = NativeLinkInputs::resolve(links)?;
        let native_key = if native.args.is_empty() {
            None
        } else {
            let blob = packs.fact("native-link-inputs", &serde_json::to_vec(&native)?);
            register_fact(&mut facts, "native-link-inputs", "main", blob)?;
            Some(blob)
        };
        next.facts = facts
            .into_iter()
            .map(|((kind, name), blob)| FactRow(kind, name, blob))
            .collect();

        // BTreeMap gives one producer per symbol and a stable link order.
        // Existing object blobs can be memory-mapped by LLD directly.
        let link_input = serde_json::to_vec(
            &next
                .symbols
                .iter()
                .map(|(symbol, row)| (symbol, row.object))
                .collect::<Vec<_>>(),
        )?;
        next.link = match &native_key {
            Some(key) => address(b"A12", &[&self.runtime.identity, &link_input, key]),
            None => address(b"A12", &[&self.runtime.identity, &link_input]),
        };
        let (executable, relinked) = if let Some(executable) = packs.get(next.link, true) {
            (executable, false)
        } else {
            let start = Instant::now();
            let mut seen = BTreeSet::new();
            let objects = next
                .symbols
                .values()
                .filter(|row| seen.insert(row.object))
                .map(|row| self.blob_path(&row.object))
                .collect::<Vec<_>>();
            metrics.materialization = start.elapsed();
            let data = self
                .runtime
                .link(&self.backend, &objects, &native.args, &mut metrics)?;
            native.verify()?;
            (packs.put(next.link, &data, true, &mut metrics)?, true)
        };
        if !relinked {
            native.verify()?;
        }
        packs.flush_actions(&mut metrics)?;
        next.executable = executable;
        self.publish_snapshot(&before, &next, &mut metrics)?;
        Ok(ItemBuild {
            executable: self.blob_path(&executable),
            object_hits: next.symbols.len() - rebuilt.len(),
            rebuilt,
            relinked,
            metrics,
            instances,
            groups,
            symbols: next
                .symbols
                .into_iter()
                .map(|(name, row)| (name, self.blob_path(&row.object)))
                .collect(),
        })
    }

    fn describe_items(
        graph: &CodegenItems<'_>,
        nodes: &BTreeSet<&str>,
        mut store_fact: impl FnMut(&str, &[u8]) -> Fingerprint,
        next: &mut Snapshot,
    ) -> io::Result<(FactIndex, Vec<String>)> {
        let mut facts = BTreeMap::new();
        for fact in &graph.facts {
            let blob = store_fact(fact.kind, &fact.payload);
            register_fact(&mut facts, fact.kind, &fact.declaration, blob)?;
        }
        let mut layouts = BTreeMap::new();
        for ty in graph.layout_types() {
            let id = ty.named().expect("named layout");
            let blob = store_fact("layout", &graph.layout_payload(&ty)?);
            register_fact(&mut facts, "layout", id, blob)?;
            layouts.insert(id.to_owned(), blob);
        }
        let mut signatures = BTreeMap::new();
        for symbol in graph.items().keys() {
            let blob = store_fact("abi", &serde_json::to_vec(graph.signature(symbol))?);
            register_fact(&mut facts, "abi", symbol, blob)?;
            signatures.insert(symbol.as_str(), blob);
        }

        let mut statics = BTreeSet::new();
        for &symbol in nodes {
            let item = graph.item(symbol);
            statics.extend(item.statics.iter().map(String::as_str));
            let payload = serde_json::to_vec(&(&item.body, &item.instance))?;
            let body = if graph.selected_body_is_projected(symbol) {
                // A9 reads this projection as an action input. The typed
                // receipt already retains the body needed to recompute it.
                Packs::fact_address("body", &payload)
            } else {
                let body = store_fact("body", &payload);
                register_fact(&mut facts, "body", symbol, body)?;
                body
            };
            let mut abi = Sha256::new();
            hash_field(&mut abi, &signatures[symbol]);
            for callee in &item.callees {
                hash_field(&mut abi, callee.as_bytes());
                hash_field(&mut abi, &signatures[callee.as_str()]);
            }
            for ty in &item.layouts {
                let id = ty.named().expect("named layout");
                hash_field(&mut abi, id.as_bytes());
                hash_field(&mut abi, &layouts[id]);
            }
            let abi_inputs: Fingerprint = abi.finalize().into();
            let template = item.instance.as_ref().and_then(|key| {
                facts
                    .get(&("generic-body".into(), key.declaration_id.clone()))
                    .copied()
            });
            let template_bytes = template
                .as_ref()
                .map_or(&[][..], |digest| digest.as_slice());
            let a9 = address(
                b"A9",
                &[
                    IR_OUTPUT_VERSION,
                    symbol.as_bytes(),
                    &body,
                    &abi_inputs,
                    template_bytes,
                ],
            );
            next.symbols.insert(
                symbol.into(),
                Symbol {
                    abi_inputs,
                    a9,
                    action: [0; 32],
                    object: [0; 32],
                },
            );
        }
        let mut static_symbols = Vec::new();
        for name in statics {
            let value = graph.static_value(name);
            let body = store_fact("static-value", &serde_json::to_vec(&(name, value))?);
            register_fact(&mut facts, "static-value", name, body)?;
            let abi_inputs = address(
                b"static-abi",
                &[&serde_json::to_vec(&graph.static_type(name))?],
            );
            let a9 = address(b"static-A9", &[IR_OUTPUT_VERSION, &body, &abi_inputs]);
            let symbol = format!("static {name}");
            if next
                .symbols
                .insert(
                    symbol.clone(),
                    Symbol {
                        abi_inputs,
                        a9,
                        action: [0; 32],
                        object: [0; 32],
                    },
                )
                .is_some()
            {
                return Err(invalid(format!("multiple producers of {symbol}")));
            }
            static_symbols.push(symbol);
        }

        Ok((facts, static_symbols))
    }

    /// Remove only entries outside the published snapshot, holding the same
    /// lock used to pin pending actions and link inputs during a build.
    pub fn evict_stale(&self) -> io::Result<()> {
        let _claim = self.lock()?;
        let active = self.snapshot()?;
        let host = active.host_scripts.clone();
        pack::remove_stages(&self.root)?;
        Packs::open(&self.root)?.evict(&active, &mut ItemMetrics::default())?;
        self.host_handoff()
            .evict_workspace_build_scripts(host.as_deref())
    }

    fn lock(&self) -> io::Result<File> {
        fs::create_dir_all(self.root.join("blobs"))?;
        fs::create_dir_all(self.root.join("facts"))?;
        let claim = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join("lock"))?;
        claim.lock()?;
        Ok(claim)
    }

    fn snapshot(&self) -> io::Result<Snapshot> {
        let path = self.root.join("current.json");
        match fs::read(&path) {
            Ok(bytes) => {
                let decoded = pack::unpack(&bytes).and_then(|data| {
                    serde_json::from_slice(&data).map_err(|error| invalid(error.to_string()))
                });
                match decoded {
                    Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                        use std::io::Read;
                        let mut epoch = [0; 8];
                        File::open("/dev/urandom")?.read_exact(&mut epoch)?;
                        let next = Snapshot {
                            typed_epoch: u64::from_ne_bytes(epoch).max(1),
                            ..Snapshot::default()
                        };
                        self.publish_snapshot(
                            &Snapshot::default(),
                            &next,
                            &mut ItemMetrics::default(),
                        )?;
                        Ok(next)
                    }
                    result => result,
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Snapshot::default()),
            Err(error) => Err(error),
        }
    }

    fn publish_snapshot(
        &self,
        before: &Snapshot,
        next: &Snapshot,
        metrics: &mut ItemMetrics,
    ) -> io::Result<()> {
        if next != before {
            let path = self.root.join("current.json");
            let json = serde_json::to_vec(next)?;
            let bytes = if json.len() >= 128 * 1024 {
                pack::compact(&json)
            } else {
                std::borrow::Cow::Borrowed(json.as_slice())
            };
            atomic_write(&self.root, &path, &bytes, false)?;
            metrics.fsyncs += 1;
            metrics.index.record(fs::metadata(&path)?);
            sync_directory(&self.root, metrics)?;
        }
        Ok(())
    }

    fn blob_path(&self, digest: &Fingerprint) -> PathBuf {
        blob_path(&self.root, digest)
    }

    fn compile<'a>(
        &self,
        graph: &CodegenItems<'_>,
        packs: &mut Packs<'_>,
        metrics: &mut ItemMetrics,
        snapshot: &Snapshot,
        mut queue: Vec<Job<'a>>,
    ) -> io::Result<Vec<(Job<'a>, Fingerprint, bool)>> {
        let launches = AtomicU64::new(0);
        let mut completed = Vec::new();
        let mut errors = Vec::new();
        while !queue.is_empty() {
            let mut missing = Vec::new();
            for job in std::mem::take(&mut queue) {
                if let Some(object) = packs.get(job.key, false) {
                    completed.push((job, object, false));
                } else {
                    missing.push(job);
                }
            }
            metrics.group_misses += missing.len();
            metrics.llvm_items += missing.iter().map(|job| job.inputs().len()).sum::<usize>();
            self.compile_missing(graph, missing, &launches, |job, result| {
                match result {
                    Ok(bytes) => {
                        let object = packs.put_object(job.key, &bytes, metrics)?;
                        completed.push((job, object, true));
                    }
                    Err(error) if job.inputs().len() == 1 => {
                        errors.push(format!("{}: {error}", job.members[0]));
                    }
                    Err(_) => {
                        metrics.group_splits += 1;
                        // Retry independently even within a recursive SCC.
                        // Each singleton imports the other members' stable ABI.
                        queue.extend(job.members.into_iter().map(|member| {
                            Job::new(vec![member], snapshot, &self.llvm, job.profile)
                        }));
                    }
                }
                Ok(())
            })?;
            if !packs.batches_objects() || !errors.is_empty() {
                // Preserve successful actions on failure. Packed builds
                // otherwise commit the whole batch at A12.
                packs.flush_actions(metrics)?;
            }
        }
        metrics.worker_launches += launches.load(Ordering::Relaxed);
        if errors.is_empty() {
            Ok(completed)
        } else {
            errors.sort_unstable();
            Err(invalid(errors.join("\n")))
        }
    }

    fn compile_missing<'a>(
        &self,
        graph: &CodegenItems<'_>,
        jobs: Vec<Job<'a>>,
        launches: &AtomicU64,
        mut accept: impl FnMut(Job<'a>, io::Result<Vec<u8>>) -> io::Result<()>,
    ) -> io::Result<()> {
        // Typed regions already share their optimized object. Reuse one
        // worker per stage by default instead of loading LLVM for each CPU.
        let execution = self.execution.unwrap_or_else(|| {
            if jobs.first().is_some_and(|job| job.profile.is_some()) {
                ItemExecution::Items
            } else {
                ItemExecution::default()
            }
        });
        let parallel = execution.parallel();
        let count = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(jobs.len());
        if !parallel || count < 2 {
            let mut worker = None;
            for job in jobs {
                let typed = job.profile.is_some();
                let result = self.emit_job(graph, &job, &mut worker, launches);
                accept(job, result)?;
                if !parallel && !typed {
                    worker = None;
                }
            }
            return Ok(());
        }

        // Limit live object buffers to the worker budget and a bounded
        // publication queue, even when the graph has many ready actions.
        let pending = Mutex::new(VecDeque::from(jobs));
        std::thread::scope(|scope| {
            let (sender, receiver) = mpsc::sync_channel(count);
            for _ in 0..count {
                let sender = sender.clone();
                let pending = &pending;
                scope.spawn(move || {
                    let mut worker = None;
                    loop {
                        let job = pending.lock().expect("LLVM job queue").pop_front();
                        let Some(job) = job else { break };
                        let result = self.emit_job(graph, &job, &mut worker, launches);
                        if sender.send((job, result)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(sender);
            for (job, result) in receiver {
                accept(job, result)?;
            }
            Ok(())
        })
    }

    fn emit_job(
        &self,
        graph: &CodegenItems<'_>,
        job: &Job<'_>,
        worker: &mut Option<Worker>,
        launches: &AtomicU64,
    ) -> io::Result<Vec<u8>> {
        let (statics, functions): (Vec<_>, Vec<_>) = job
            .inputs()
            .iter()
            .copied()
            .partition(|member| member.starts_with("static "));
        let statics = statics
            .into_iter()
            .map(|symbol| {
                let name = symbol.strip_prefix("static ").expect("static prefix");
                (name, graph.static_value(name))
            })
            .collect::<Vec<_>>();
        let mut module = graph.module_for(&functions)?;
        if let Some(implementation) = &job.implementation {
            let mut body = module
                .program
                .functions
                .remove(functions[0])
                .expect("terminal body");
            body.name = terminal_name(implementation);
            module.exports = BTreeSet::from([body.name.clone()]);
            module.program.insert(body);
        }
        if let Some(exports) = &job.exports {
            module
                .exports
                .retain(|name| exports.contains(name.as_str()));
        }
        let fragment = if job.profile.is_some() {
            module.emit_typed_item_llvm_ir(&statics)?
        } else {
            module.emit_item_group_llvm_ir(&statics)?
        };
        self.emit_module(&fragment, job.profile.unwrap_or_default(), worker, launches)
    }

    fn emit_module(
        &self,
        fragment: &str,
        profile: TypedCodegenProfile,
        worker: &mut Option<Worker>,
        launches: &AtomicU64,
    ) -> io::Result<Vec<u8>> {
        let ir = target_ir(fragment);
        if worker.is_none() {
            *worker = Some(Worker::start(&self.worker, profile, launches)?);
        }
        match worker.as_mut().expect("started worker").emit(&ir) {
            Ok(reply) => reply,
            Err(error) => {
                *worker = None;
                Err(error)
            }
        }
    }
}

fn target_ir(fragment: &str) -> String {
    let (source, body) = fragment.split_once('\n').expect("LLVM source header");
    format!("{source}\ntarget datalayout = \"{DATA_LAYOUT}\"\ntarget triple = \"{TARGET}\"\n{body}")
}

struct Job<'a> {
    members: Vec<&'a str>,
    profile: Option<TypedCodegenProfile>,
    exports: Option<BTreeSet<&'a str>>,
    implementation: Option<Fingerprint>,
    key: Fingerprint,
}

fn terminal_name(implementation: &Fingerprint) -> String {
    const BASE64URL: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut name = String::from("body.");
    for chunk in implementation.chunks(3) {
        let mut bytes = [0; 4];
        bytes[1..1 + chunk.len()].copy_from_slice(chunk);
        let packed = u32::from_be_bytes(bytes);
        for shift in [18, 12, 6, 0].into_iter().take(chunk.len() + 1) {
            name.push(char::from(BASE64URL[((packed >> shift) & 63) as usize]));
        }
    }
    name
}

impl<'a> Job<'a> {
    fn new(
        members: Vec<&'a str>,
        snapshot: &Snapshot,
        llvm: &Fingerprint,
        profile: Option<TypedCodegenProfile>,
    ) -> Self {
        let inputs = members
            .iter()
            .map(|symbol| snapshot.symbols[*symbol].a9)
            .collect::<Vec<_>>();
        let mut fields = vec![llvm.as_slice()];
        if let Some(profile) = profile {
            fields.push(profile.worker_arg().as_bytes());
        }
        fields.extend(inputs.iter().map(Fingerprint::as_slice));
        Self {
            members,
            profile,
            exports: None,
            implementation: None,
            key: address(
                if profile.is_some() {
                    b"typed-A10-v2"
                } else {
                    b"A10"
                },
                &fields,
            ),
        }
    }

    fn inputs(&self) -> &[&'a str] {
        if self.implementation.is_some() {
            &self.members[..1]
        } else {
            &self.members
        }
    }

    fn terminal(members: Vec<&'a str>, key: Fingerprint) -> Self {
        Self {
            members,
            profile: Some(TypedCodegenProfile::Optimized),
            exports: None,
            implementation: Some(key),
            key,
        }
    }

    fn shared_region(
        region: cluster::SharedRegion<'a>,
        snapshot: &Snapshot,
        llvm: &Fingerprint,
    ) -> io::Result<Self> {
        let mut job = Self::new(
            region.members,
            snapshot,
            llvm,
            Some(TypedCodegenProfile::Optimized),
        );
        let boundary = serde_json::to_vec(&region.exports)?;
        job.key = address(b"typed-A10-shared-region-v1", &[&job.key, &boundary]);
        job.exports = Some(region.exports);
        Ok(job)
    }
}

fn blob_path(root: &Path, digest: &Fingerprint) -> PathBuf {
    root.join("blobs").join(hex(digest))
}

fn register_fact(
    facts: &mut FactIndex,
    kind: &str,
    name: &str,
    blob: Fingerprint,
) -> io::Result<()> {
    if facts
        .insert((kind.into(), name.into()), blob)
        .is_some_and(|previous| previous != blob)
    {
        return Err(invalid(format!("conflicting {kind} fact for {name}")));
    }
    Ok(())
}

#[derive(Clone)]
struct LinuxRuntime {
    before: Vec<PathBuf>,
    after: Vec<PathBuf>,
    identity: Fingerprint,
}

struct ElfOutput<'a> {
    path: &'a Path,
    soname: Option<&'a str>,
    strip_static_symbols: bool,
}

pub(super) fn link_native(
    backend: &LlvmIrBackend,
    objects: &[PathBuf],
    args: &[String],
) -> io::Result<Vec<u8>> {
    LinuxRuntime::resolve(&backend.llvm_bin, &mut BTreeMap::new())?.link(
        backend,
        objects,
        args,
        &mut ItemMetrics::default(),
    )
}

impl LinuxRuntime {
    const STRIP_STATIC_SYMBOLS: &str = "--strip-all";
    const INTERPRETER: &str = "/lib64/ld-linux-x86-64.so.2";
    const SHARED_FLAGS: &[&str] = &[
        "-shared",
        "--threads=1",
        "--no-undefined",
        "--build-id",
        "-m",
        "elf_x86_64",
    ];
    const FLAGS: &[&str] = &[
        "-pie",
        "--threads=1",
        "--hash-style=both",
        "--build-id",
        "--eh-frame-hdr",
        "-m",
        "elf_x86_64",
        "--dynamic-linker",
        Self::INTERPRETER,
    ];

    fn resolve(bin: &Path, files: &mut BTreeMap<PathBuf, Fingerprint>) -> io::Result<Self> {
        if std::env::consts::ARCH != "x86_64" {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "item linking requires Linux x86_64 GNU",
            ));
        }
        // Query the installed CRT/libgcc search paths. Clang never receives an
        // object or link request from the item executor.
        let resolve = |name: &str| -> io::Result<PathBuf> {
            let output = Command::new(bin.join("clang"))
                .arg(format!("--print-file-name={name}"))
                .output()?;
            let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
            if !output.status.success() || !path.is_absolute() || !path.is_file() {
                return Err(invalid(format!("cannot locate GNU link input {name}")));
            }
            path.canonicalize()
        };
        let before = ["Scrt1.o", "crti.o", "crtbeginS.o"]
            .map(resolve)
            .into_iter()
            .collect::<io::Result<Vec<_>>>()?;
        let gcc = resolve("libgcc.a")?;
        let gcc_shared = resolve("libgcc_s.so.1")?;
        let after = vec![
            gcc.clone(),
            gcc_shared.clone(),
            resolve("libc.so.6")?,
            resolve("libc_nonshared.a")?,
            gcc,
            gcc_shared,
            resolve("crtendS.o")?,
            resolve("crtn.o")?,
        ];
        let mut hash = Sha256::new();
        hash_field(
            &mut hash,
            &tool_inputs(bin, &["ld.lld"], &[IR_OUTPUT_VERSION], files)?,
        );
        for flag in Self::FLAGS {
            hash_field(&mut hash, flag.as_bytes());
        }
        for file in before.iter().chain(&after) {
            hash_field(&mut hash, &file_digest(file, files)?);
        }
        hash_field(
            &mut hash,
            &file_digest(Path::new(Self::INTERPRETER), files)?,
        );
        Ok(Self {
            before,
            after,
            identity: hash.finalize().into(),
        })
    }

    fn link(
        &self,
        backend: &LlvmIrBackend,
        objects: &[PathBuf],
        native: &[String],
        metrics: &mut ItemMetrics,
    ) -> io::Result<Vec<u8>> {
        let scratch = Scratch::new(&backend.scratch)?;
        let path = scratch.0.join("linked");
        self.link_elf(
            backend,
            objects,
            native,
            metrics,
            ElfOutput {
                path: &path,
                soname: None,
                strip_static_symbols: false,
            },
        )?;
        metrics.transient.record(fs::metadata(&path)?);
        fs::read(path)
    }

    fn link_elf(
        &self,
        backend: &LlvmIrBackend,
        objects: &[PathBuf],
        native: &[String],
        metrics: &mut ItemMetrics,
        output: ElfOutput<'_>,
    ) -> io::Result<()> {
        let mut command = Command::new(backend.llvm_bin.join("ld.lld"));
        if let Some(soname) = output.soname {
            command
                .args(Self::SHARED_FLAGS)
                .args(["-soname", soname])
                .args(&self.before[1..]);
        } else {
            command.args(Self::FLAGS).args(&self.before);
        }
        if output.strip_static_symbols {
            command.arg(Self::STRIP_STATIC_SYMBOLS);
        }
        command.args(objects).args(native);
        command
            .arg("--as-needed")
            .args(&self.after[..2])
            .arg("--no-as-needed");
        command
            .args(&self.after[2..5])
            .arg("--as-needed")
            .arg(&self.after[5])
            .arg("--no-as-needed");
        command.args(&self.after[6..]).arg("-o").arg(output.path);
        run_elf_linker(&mut command, output.path, metrics)
    }
}

fn run_elf_linker(
    command: &mut Command,
    output: &Path,
    metrics: &mut ItemMetrics,
) -> io::Result<()> {
    let start = Instant::now();
    let result = run_command(command);
    metrics.lld += start.elapsed();
    if !matches!(&result, Err(error) if error.kind() == io::ErrorKind::ArgumentListTooLong) {
        return result;
    }
    let materialize = Instant::now();
    let mut input = Vec::new();
    for arg in command.get_args() {
        input.push(b'"');
        for &byte in arg.as_encoded_bytes() {
            if matches!(byte, b'"' | b'\\') {
                input.push(b'\\');
            }
            input.push(byte);
        }
        input.extend_from_slice(b"\"\n");
    }
    let response = output.with_extension("rsp");
    fs::write(&response, &input)?;
    metrics.transient.record(fs::metadata(&response)?);
    metrics.materialization += materialize.elapsed();
    let mut response_arg = std::ffi::OsString::from("@");
    response_arg.push(response);
    let start = Instant::now();
    let result = run_command(Command::new(command.get_program()).arg(response_arg));
    metrics.lld += start.elapsed();
    result
}

fn tool_inputs(
    bin: &Path,
    names: &[&str],
    settings: &[&[u8]],
    files: &mut BTreeMap<PathBuf, Fingerprint>,
) -> io::Result<Fingerprint> {
    let mut identity = Sha256::new();
    for setting in settings {
        hash_field(&mut identity, setting);
    }
    for name in names {
        hash_field(&mut identity, name.as_bytes());
        let program = bin.join(name).canonicalize()?;
        hash_field(&mut identity, &file_digest(&program, files)?);
        // The Debian LLVM utilities and LLD load the compiler implementation
        // from DSOs. Bind the resolved loader inputs as well as the launcher.
        let libraries = Command::new("/usr/bin/ldd").arg(&program).output()?;
        let listing = String::from_utf8_lossy(&libraries.stdout);
        if !libraries.status.success()
            && !listing.contains("statically linked")
            && !String::from_utf8_lossy(&libraries.stderr).contains("not a dynamic executable")
        {
            return Err(invalid(format!(
                "cannot identify libraries of {}",
                program.display()
            )));
        }
        let mut inputs = BTreeMap::new();
        for line in listing.lines().map(str::trim) {
            let (name, location) = line.split_once(" => ").unwrap_or((line, line));
            if location.starts_with("not found") {
                return Err(invalid(format!("missing tool library {name}")));
            }
            if location.starts_with('/') {
                let file = location
                    .rsplit_once(" (")
                    .map_or(location, |(path, _)| path);
                inputs.insert(name, file_digest(Path::new(file), files)?);
            }
        }
        for (library, digest) in inputs {
            hash_field(
                &mut identity,
                library.split(" (").next().unwrap().as_bytes(),
            );
            hash_field(&mut identity, &digest);
        }
    }
    Ok(identity.finalize().into())
}

fn file_digest(path: &Path, files: &mut BTreeMap<PathBuf, Fingerprint>) -> io::Result<Fingerprint> {
    let path = path.canonicalize()?;
    if let Some(digest) = files.get(&path) {
        return Ok(*digest);
    }
    let mut digest = Sha256::new();
    io::copy(&mut File::open(&path)?, &mut digest)?;
    let digest = digest.finalize().into();
    files.insert(path, digest);
    Ok(digest)
}

fn hash_field(hash: &mut Sha256, bytes: &[u8]) {
    super::add_field(hash, bytes);
}

fn address(domain: &[u8], fields: &[&[u8]]) -> Fingerprint {
    let mut hash = Sha256::new();
    hash_field(&mut hash, SCHEMA.as_bytes());
    hash_field(&mut hash, domain);
    for field in fields {
        hash_field(&mut hash, field);
    }
    hash.finalize().into()
}

fn framed(buffer: &mut Vec<u8>, bytes: &[u8]) {
    buffer.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    buffer.extend_from_slice(bytes);
}

fn hex(bytes: &Fingerprint) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(64);
    for byte in bytes {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    output
}

fn invalid(detail: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, detail.into())
}

#[cfg(test)]
mod tests;
