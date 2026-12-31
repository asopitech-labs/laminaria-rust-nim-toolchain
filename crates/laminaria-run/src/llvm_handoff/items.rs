//! A9–A12 for an immutable, owned Rust item snapshot.
use super::{
    atomic_write, matches_digest, publish, run_command, Fingerprint, LlvmIrBackend, Scratch,
    IR_OUTPUT_VERSION,
};
use laminaria_ir::invalidation::DirtyReason;
use laminaria_ir::rust_frontend::{
    lower_rust_graph_configured, RustConfiguration, RustGraphUnit, RustItemGraph,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const SCHEMA: &str = "item-handoff-v1";
const TARGET: &str = "x86_64-unknown-linux-gnu";
const DATA_LAYOUT: &str = "e-m:e-p270:32:32-p271:32:32-p272:64:64-i64:64-f80:128-n8:16:32:64-S128";

/// One owner of the active item snapshot. An OS lock covers claims,
/// publication, linking and eviction, and is released on process exit.
#[derive(Clone)]
pub struct ItemHandoff {
    backend: LlvmIrBackend,
    root: PathBuf,
    llvm: Fingerprint,
    runtime: LinuxRuntime,
}

#[derive(Default, Debug, serde::Serialize)]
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
    pub materialization: Duration,
    pub lld: Duration,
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
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Symbol {
    body: Fingerprint,
    abi_inputs: Fingerprint,
    template: Option<Fingerprint>,
    action: Fingerprint,
    object: Fingerprint,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
struct Snapshot {
    facts: Vec<(String, String, Fingerprint)>,
    symbols: BTreeMap<String, Symbol>,
    link: Fingerprint,
    executable: Fingerprint,
    llvm: Fingerprint,
}

impl ItemHandoff {
    pub fn new(backend: LlvmIrBackend, cas: &Path) -> io::Result<Self> {
        let backend = LlvmIrBackend {
            llvm_bin: std::path::absolute(backend.llvm_bin)?,
            scratch: std::path::absolute(backend.scratch)?,
        };
        let mut files = BTreeMap::new();
        let llvm = tool_inputs(
            &backend.llvm_bin,
            &["llvm-as", "opt", "llc"],
            &[
                IR_OUTPUT_VERSION,
                TARGET.as_bytes(),
                DATA_LAYOUT.as_bytes(),
                b"llvm-as;opt -O2;llc -filetype=obj -relocation-model=pic",
            ],
            &mut files,
        )?;
        let runtime = LinuxRuntime::resolve(&backend.llvm_bin, &mut files)?;
        Ok(Self {
            backend,
            root: std::path::absolute(cas)?.join(SCHEMA),
            llvm,
            runtime,
        })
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
        self.build_snapshot(&graph)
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
        let host = super::LlvmHandoff {
            backend: self.backend.clone(),
            fingerprint: Some(hex(&address(
                b"host",
                &[&self.llvm, &self.runtime.identity],
            ))),
            cas: self.root.join("host"),
            state: super::GraphState::default(),
        };
        self.build_snapshot(
            &host
                .prepare_workspace(&crates, Some(self))?
                .graph
                .into_items()?,
        )
    }

    pub(super) fn with_cas(&self, cas: &Path) -> Self {
        Self {
            root: cas.join(SCHEMA),
            ..self.clone()
        }
    }

    pub fn build(&self, graph: &RustItemGraph) -> io::Result<ItemBuild> {
        let _claim = self.lock()?;
        self.build_snapshot(graph)
    }

    fn build_snapshot(&self, graph: &RustItemGraph) -> io::Result<ItemBuild> {
        if !graph.items().contains_key("main") {
            return Err(invalid("native item graph has no main"));
        }
        self.build_in_order(graph, graph.reachable().into_iter())
    }

    fn build_in_order<'a>(
        &self,
        graph: &RustItemGraph,
        order: impl Iterator<Item = &'a str>,
    ) -> io::Result<ItemBuild> {
        let before = match self.snapshot() {
            Err(error) if error.kind() == io::ErrorKind::InvalidData => Snapshot::default(),
            result => result?,
        };
        let mut next = Snapshot {
            llvm: self.llvm,
            ..Snapshot::default()
        };
        let mut metrics = ItemMetrics::default();
        let mut facts = BTreeMap::new();
        for fact in &graph.facts {
            let blob = self.fact(fact.kind, &fact.payload, &mut metrics.facts)?;
            register_fact(&mut facts, fact.kind, &fact.declaration, blob)?;
        }
        let mut layouts = BTreeMap::new();
        for ty in graph.layout_types() {
            let id = ty.named().expect("named layout");
            let blob = self.fact("layout", &graph.layout_payload(&ty)?, &mut metrics.facts)?;
            register_fact(&mut facts, "layout", id, blob)?;
            layouts.insert(id.to_owned(), blob);
        }
        let mut signatures = BTreeMap::new();
        for symbol in graph.items().keys() {
            let blob = self.fact(
                "abi",
                &serde_json::to_vec(graph.signature(symbol))?,
                &mut metrics.facts,
            )?;
            register_fact(&mut facts, "abi", symbol, blob)?;
            signatures.insert(symbol.as_str(), blob);
        }

        let mut instances = BTreeMap::new();
        let mut rebuilt = BTreeMap::new();
        let mut statics = BTreeSet::new();
        for symbol in order {
            let item = &graph.items()[symbol];
            statics.extend(item.statics.iter());
            let body = self.fact(
                "body",
                &serde_json::to_vec(&(&item.body, &item.instance))?,
                &mut metrics.facts,
            )?;
            register_fact(&mut facts, "body", symbol, body)?;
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
                &[IR_OUTPUT_VERSION, &body, &abi_inputs, template_bytes],
            );
            let action = address(b"A10", &[&self.llvm, &a9]);
            let (object, emitted) = self.action(action, false, &mut metrics, |metrics| {
                self.codegen(graph.module(symbol)?.emit_item_llvm_ir()?, metrics)
            })?;
            if emitted {
                let reason = match before.symbols.get(symbol) {
                    Some(previous) if previous.action == action => DirtyReason::ArtifactMissing,
                    Some(_) if before.llvm != self.llvm => DirtyReason::ToolChanged,
                    Some(previous)
                        if previous.abi_inputs == abi_inputs
                            && (previous.body != body || previous.template != template) =>
                    {
                        DirtyReason::BodyOnly
                    }
                    Some(_) => DirtyReason::InterfaceChanged,
                    None => DirtyReason::NewUnit,
                };
                rebuilt.insert(symbol.into(), reason);
            }
            if let Some(key) = &item.instance {
                if instances
                    .insert(key.clone(), self.blob_path(&object))
                    .is_some()
                {
                    return Err(invalid("multiple producers of an InstantiationKey"));
                }
            }
            next.symbols.insert(
                symbol.into(),
                Symbol {
                    body,
                    abi_inputs,
                    template,
                    action,
                    object,
                },
            );
        }
        for name in statics {
            let value = graph.static_value(name);
            let body = self.fact(
                "static-value",
                &serde_json::to_vec(&(name, value))?,
                &mut metrics.facts,
            )?;
            register_fact(&mut facts, "static-value", name, body)?;
            let abi_inputs = address(
                b"static-abi",
                &[&serde_json::to_vec(&graph.static_type(name))?],
            );
            let a9 = address(b"static-A9", &[IR_OUTPUT_VERSION, &body, &abi_inputs]);
            let action = address(b"A10", &[&self.llvm, &a9]);
            let (object, emitted) = self.action(action, false, &mut metrics, |metrics| {
                self.codegen(
                    laminaria_ir::llvm_ir_target::emit_static_llvm_ir(name, value)?,
                    metrics,
                )
            })?;
            let symbol = format!("static {name}");
            if emitted {
                let reason = match before.symbols.get(&symbol) {
                    Some(previous) if previous.action == action => DirtyReason::ArtifactMissing,
                    Some(_) if before.llvm != self.llvm => DirtyReason::ToolChanged,
                    Some(previous) if previous.abi_inputs != abi_inputs => {
                        DirtyReason::InterfaceChanged
                    }
                    Some(_) => DirtyReason::BodyOnly,
                    None => DirtyReason::NewUnit,
                };
                rebuilt.insert(symbol.clone(), reason);
            }
            if next
                .symbols
                .insert(
                    symbol.clone(),
                    Symbol {
                        body,
                        abi_inputs,
                        template: None,
                        action,
                        object,
                    },
                )
                .is_some()
            {
                return Err(invalid(format!("multiple producers of {symbol}")));
            }
        }
        next.facts = facts
            .into_iter()
            .map(|((kind, name), blob)| (kind, name, blob))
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
        next.link = address(b"A12", &[&self.runtime.identity, &link_input]);
        let (executable, relinked) = self.action(next.link, true, &mut metrics, |metrics| {
            let start = Instant::now();
            let objects = next
                .symbols
                .values()
                .map(|row| self.blob_path(&row.object))
                .collect::<Vec<_>>();
            metrics.materialization = start.elapsed();
            self.runtime.link(&self.backend, &objects, metrics)
        })?;
        next.executable = executable;
        if next != before {
            let path = self.root.join("current.json");
            atomic_write(&self.root, &path, &serde_json::to_vec(&next)?, false)?;
            metrics.index.record(fs::metadata(&path)?);
        }
        Ok(ItemBuild {
            executable: self.blob_path(&executable),
            object_hits: next.symbols.len() - rebuilt.len(),
            rebuilt,
            relinked,
            metrics,
            instances,
            symbols: next
                .symbols
                .into_iter()
                .map(|(name, row)| (name, self.blob_path(&row.object)))
                .collect(),
        })
    }

    /// Remove only entries outside the published snapshot, holding the same
    /// lock used to pin pending actions and link inputs during a build.
    pub fn evict_stale(&self) -> io::Result<()> {
        let _claim = self.lock()?;
        let active = self.snapshot()?;
        let mut blobs = BTreeSet::from([active.executable]);
        let mut actions = BTreeSet::from([active.link]);
        blobs.extend(active.facts.into_iter().map(|(_, _, blob)| blob));
        for symbol in active.symbols.into_values() {
            blobs.insert(symbol.object);
            actions.insert(symbol.action);
        }
        for (dir, keep) in [("blobs", blobs), ("actions", actions)] {
            let hex = keep.iter().map(hex).collect::<BTreeSet<_>>();
            for entry in fs::read_dir(self.root.join(dir))? {
                let entry = entry?;
                if entry.file_type()?.is_file()
                    && !hex.contains(&entry.file_name().to_string_lossy().into_owned())
                {
                    fs::remove_file(entry.path())?;
                }
            }
        }
        Ok(())
    }

    fn lock(&self) -> io::Result<File> {
        fs::create_dir_all(self.root.join("blobs"))?;
        fs::create_dir_all(self.root.join("actions"))?;
        let claim = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join("lock"))?;
        claim.lock()?;
        Ok(claim)
    }

    fn snapshot(&self) -> io::Result<Snapshot> {
        match fs::read(self.root.join("current.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| invalid(error.to_string())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Snapshot::default()),
            Err(error) => Err(error),
        }
    }

    fn blob_path(&self, digest: &Fingerprint) -> PathBuf {
        self.root.join("blobs").join(hex(digest))
    }

    fn codegen(&self, fragment: String, metrics: &mut ItemMetrics) -> io::Result<Vec<u8>> {
        // source_filename precedes the target directives in LLVM IR.
        let (source, body) = fragment.split_once('\n').expect("LLVM source header");
        let ir = format!(
            "{source}\ntarget datalayout = \"{DATA_LAYOUT}\"\ntarget triple = \"{TARGET}\"\n{body}"
        );
        let output = self.backend.codegen_ir(&ir)?;
        for file in ["unit.ll", "unit.bc", "optimized.bc", "unit.o"] {
            metrics.transient.record(fs::metadata(output.0.join(file))?);
        }
        fs::read(output.0.join("unit.o"))
    }

    fn fact(
        &self,
        kind: &str,
        payload: &[u8],
        bytes: &mut GeneratedFiles,
    ) -> io::Result<Fingerprint> {
        let mut data = Vec::new();
        framed(&mut data, SCHEMA.as_bytes());
        framed(&mut data, IR_OUTPUT_VERSION);
        framed(&mut data, kind.as_bytes());
        framed(&mut data, payload);
        let digest = Sha256::digest(&data).into();
        self.publish_blob(&data, digest, false, bytes)?;
        Ok(digest)
    }

    fn publish_blob(
        &self,
        value: &[u8],
        digest: Fingerprint,
        executable: bool,
        bytes: &mut GeneratedFiles,
    ) -> io::Result<()> {
        let path = self.blob_path(&digest);
        if !matches_digest(&path, &digest) || (executable && !super::is_executable(&path)) {
            publish(&self.root, &path, value, &digest, executable)?;
            bytes.record(fs::metadata(path)?);
        }
        Ok(())
    }

    fn action(
        &self,
        key: Fingerprint,
        executable: bool,
        metrics: &mut ItemMetrics,
        execute: impl FnOnce(&mut ItemMetrics) -> io::Result<Vec<u8>>,
    ) -> io::Result<(Fingerprint, bool)> {
        let receipt = self.root.join("actions").join(hex(&key));
        let previous: Option<Fingerprint> = match fs::read(&receipt) {
            Ok(bytes) => Some(
                bytes
                    .try_into()
                    .map_err(|_| invalid(format!("invalid action receipt {}", hex(&key))))?,
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        if let Some(digest) = previous {
            let path = self.blob_path(&digest);
            if matches_digest(&path, &digest) && (!executable || super::is_executable(&path)) {
                return Ok((digest, false));
            }
        }
        let data = execute(metrics)?;
        let digest = Sha256::digest(&data).into();
        if let Some(expected) = previous {
            if digest != expected {
                return Err(invalid(format!(
                    "action {} produced digest {}, expected {}",
                    hex(&key),
                    hex(&digest),
                    hex(&expected)
                )));
            }
        }
        let bytes = if executable {
            &mut metrics.executable
        } else {
            &mut metrics.objects
        };
        self.publish_blob(&data, digest, executable, bytes)?;
        if !matches_digest(&self.blob_path(&digest), &digest) {
            return Err(invalid(format!("unverified CAS output {}", hex(&digest))));
        }
        if previous.is_none() {
            atomic_write(&self.root, &receipt, &digest, false)?;
            metrics.index.record(fs::metadata(&receipt)?);
        }
        Ok((digest, true))
    }
}

fn register_fact(
    facts: &mut BTreeMap<(String, String), Fingerprint>,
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

impl LinuxRuntime {
    const INTERPRETER: &str = "/lib64/ld-linux-x86-64.so.2";
    const FLAGS: &[&str] = &[
        "-pie",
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
        metrics: &mut ItemMetrics,
    ) -> io::Result<Vec<u8>> {
        let scratch = Scratch::new(&backend.scratch)?;
        let output = scratch.0.join("linked");
        let response = scratch.0.join("objects.rsp");
        let materialize = Instant::now();
        let mut input = Vec::new();
        for object in objects {
            input.push(b'"');
            for byte in object.as_os_str().as_encoded_bytes() {
                if matches!(byte, b'"' | b'\\') {
                    input.push(b'\\');
                }
                input.push(*byte);
            }
            input.extend_from_slice(b"\"\n");
        }
        fs::write(&response, &input)?;
        metrics.transient.record(fs::metadata(&response)?);
        metrics.materialization += materialize.elapsed();
        let start = Instant::now();
        let mut command = Command::new(backend.llvm_bin.join("ld.lld"));
        let mut response_arg = std::ffi::OsString::from("@");
        response_arg.push(response);
        command
            .args(Self::FLAGS)
            .args(&self.before)
            .arg(response_arg);
        command
            .arg("--as-needed")
            .args(&self.after[..2])
            .arg("--no-as-needed");
        command
            .args(&self.after[2..5])
            .arg("--as-needed")
            .arg(&self.after[5])
            .arg("--no-as-needed");
        command.args(&self.after[6..]).arg("-o").arg(&output);
        run_command(&mut command)?;
        metrics.lld = start.elapsed();
        metrics.transient.record(fs::metadata(&output)?);
        fs::read(output)
    }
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
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn invalid(detail: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, detail.into())
}

#[cfg(test)]
mod tests;
