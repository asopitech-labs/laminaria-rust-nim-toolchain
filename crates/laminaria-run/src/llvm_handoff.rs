//! Incremental execution over a dependency-ordered Rust graph with an explicit
//! A6 interface boundary. The producer of each unit supplies the complete
//! downstream-visible projection, including layout, inline and generic MIR,
//! and anything else the backend can consume across that boundary.
//!
//! Backends compile independent objects and link those objects directly. This
//! boundary requires an object ABI that survives body-only edits. The graph
//! accepts prepared units directly. The Linux Cargo adapter extracts projections
//! and maintains the compiler metadata view separately from native link inputs.
#[cfg(target_os = "linux")]
pub mod cargo;
#[cfg(target_os = "linux")]
mod projection;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use laminaria_ir::invalidation::DirtyReason;
use laminaria_ir::monomorphization::{
    InstantiationKey, InstantiationRequest, MonomorphizationWorklist,
};
use sha2::{Digest, Sha256};

/// One unit of the graph, with its direct dependencies named in input order.
pub struct RustUnit<'a> {
    pub name: &'a str,
    pub dependencies: &'a [&'a str],
    pub interface: &'a [u8],
    pub body: &'a [u8],
}

/// One fixed target, toolchain, and compilation configuration per session.
/// Code generation may observe dependency interfaces and must communicate all
/// other graph inputs through the unit. Linking consumes only native objects.
pub trait NativeBackend {
    fn compile(&mut self, unit: &RustUnit<'_>, interfaces: &[&[u8]]) -> io::Result<Vec<u8>>;
    fn link(&mut self, objects: &[PathBuf]) -> io::Result<Vec<u8>>;

    fn persistent_cache(&self) -> bool {
        true
    }

    fn link_inputs_changed(&self) -> bool {
        false
    }

    fn compile_dirty(
        &mut self,
        unit: &RustUnit<'_>,
        interfaces: &[&[u8]],
        _reason: &DirtyReason,
    ) -> io::Result<Vec<u8>> {
        self.compile(unit, interfaces)
    }

    /// Validate cross-unit signatures before any cached object is selected.
    /// Return additional interface inputs for units and instances respectively.
    fn abi_inputs(
        &self,
        _units: &[RustUnit<'_>],
        _instances: &BTreeMap<&InstantiationKey, &[u8]>,
    ) -> io::Result<AbiInputs> {
        Ok(AbiInputs::default())
    }

    fn compile_instantiation(
        &mut self,
        _key: &InstantiationKey,
        _body: &[u8],
    ) -> io::Result<(Vec<u8>, Vec<u8>)> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "backend does not emit instantiations",
        ))
    }
}

/// Backend-provided ABI projections folded into the handoff's cache keys.
#[derive(Default)]
pub struct AbiInputs {
    pub units: BTreeMap<String, Vec<u8>>,
    pub instances: BTreeMap<InstantiationKey, Vec<u8>>,
}

type Fingerprint = [u8; 32];
type InstantiationVersion = (InstantiationKey, Fingerprint);

/// A9 input for one concrete instantiation. The source includes all codegen
/// inputs and exports the A11 symbol referenced by the prepared callers.
pub struct PreparedInstantiation<'a> {
    pub key: &'a InstantiationKey,
    pub body: &'a [u8],
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct InstantiationArtifacts {
    pub bitcode: PathBuf,
    pub object: PathBuf,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct UnitState {
    interface: Fingerprint,
    body: Fingerprint,
    object: PathBuf,
}

/// A successful graph execution and the A6/A10 work it required.
#[derive(Debug)]
pub struct BuildResult {
    pub rebuilt: Vec<(String, DirtyReason)>,
    pub executable: PathBuf,
    pub relinked: bool,
    /// A7 instance code generation count. Unit work is recorded in `rebuilt`.
    pub llvm_invocations: usize,
    pub instantiations: BTreeMap<InstantiationKey, InstantiationArtifacts>,
}

const STATE_FILE: &str = "handoff-state.v1.json";

#[derive(Clone, Default)]
struct GraphState {
    units: BTreeMap<String, UnitState>,
    linked: Option<(Vec<PathBuf>, PathBuf)>,
    cas_entries: BTreeMap<PathBuf, Fingerprint>,
    instantiations: BTreeMap<InstantiationVersion, InstantiationArtifacts>,
    live_instantiations: BTreeMap<InstantiationKey, InstantiationArtifacts>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct DiskState {
    version: u32,
    backend: String,
    units: BTreeMap<String, UnitState>,
    linked: Option<(Vec<PathBuf>, PathBuf)>,
    cas_entries: BTreeMap<PathBuf, Fingerprint>,
    instantiations: Vec<(InstantiationVersion, InstantiationArtifacts)>,
    live_instantiations: Vec<(InstantiationKey, InstantiationArtifacts)>,
}

#[derive(Clone)]
pub struct LlvmHandoff<B> {
    backend: B,
    cas: PathBuf,
    state: GraphState,
}

impl<B: NativeBackend> LlvmHandoff<B> {
    /// Use one active graph owner per CAS directory, with a fixed toolchain
    /// and compilation configuration across sessions.
    pub fn new(backend: B, cas: PathBuf) -> Self {
        let state = if backend.persistent_cache() {
            fs::read(cas.join(STATE_FILE))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<DiskState>(&bytes).ok())
                .filter(|disk| {
                    disk.version == 1
                        && disk.backend == std::any::type_name::<B>()
                        && disk.cas_entries.keys().all(|path| is_blob_path(&cas, path))
                })
                .map(|disk| GraphState {
                    units: disk.units,
                    linked: disk.linked,
                    cas_entries: disk.cas_entries,
                    instantiations: disk.instantiations.into_iter().collect(),
                    live_instantiations: disk.live_instantiations.into_iter().collect(),
                })
                .unwrap_or_default()
        } else {
            GraphState::default()
        };
        Self {
            backend,
            cas,
            state,
        }
    }

    fn save(&self, state: &GraphState) -> io::Result<()> {
        if !self.backend.persistent_cache() {
            return Ok(());
        }
        let disk = DiskState {
            version: 1,
            backend: std::any::type_name::<B>().to_owned(),
            units: state.units.clone(),
            linked: state.linked.clone(),
            cas_entries: state.cas_entries.clone(),
            instantiations: state.instantiations.clone().into_iter().collect(),
            live_instantiations: state.live_instantiations.clone().into_iter().collect(),
        };
        fs::create_dir_all(&self.cas)?;
        atomic_write(
            &self.cas,
            &self.cas.join(STATE_FILE),
            &serde_json::to_vec(&disk)?,
            false,
        )
    }

    fn valid_blob(&self, path: &Path) -> bool {
        self.state
            .cas_entries
            .get(path)
            .is_some_and(|expected| matches_digest(path, expected))
    }

    /// Entries referenced by the last successfully linked graph.
    pub fn live_cas_entries(&self) -> BTreeSet<PathBuf> {
        self.state
            .units
            .values()
            .map(|unit| unit.object.clone())
            .chain(
                self.state
                    .live_instantiations
                    .values()
                    .flat_map(|artifacts| [artifacts.bitcode.clone(), artifacts.object.clone()]),
            )
            .chain(
                self.state
                    .linked
                    .iter()
                    .map(|(_, executable)| executable.clone()),
            )
            .collect()
    }

    /// Remove stale entries known to this session. The caller must reserve
    /// this CAS directory for this handoff while using eviction.
    pub fn evict_stale_cas(&mut self) -> io::Result<Vec<PathBuf>> {
        let live = self.live_cas_entries();
        let stale = self
            .state
            .cas_entries
            .keys()
            .filter(|path| !live.contains(*path))
            .cloned()
            .collect::<Vec<_>>();
        let mut removed = Vec::new();
        for path in stale {
            match fs::remove_file(&path) {
                Ok(()) => removed.push(path.clone()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
            self.state.cas_entries.remove(&path);
            self.state
                .instantiations
                .retain(|_, artifacts| artifacts.bitcode != path && artifacts.object != path);
        }
        self.save(&self.state)?;
        Ok(removed)
    }

    fn publish(&mut self, bytes: &[u8], executable: bool) -> io::Result<PathBuf> {
        let digest = Sha256::digest(bytes).into();
        let path = publish(&self.cas, bytes, &digest, executable)?;
        self.state.cas_entries.insert(path.clone(), digest);
        Ok(path)
    }

    /// Consumes the requested link closure in dependency order. All graph
    /// references are checked before the backend is invoked.
    pub fn build(&mut self, units: &[RustUnit<'_>]) -> io::Result<BuildResult> {
        self.build_with_instantiations(units, &[], &[])
    }

    pub fn build_with_instantiations(
        &mut self,
        units: &[RustUnit<'_>],
        requests: &[InstantiationRequest],
        definitions: &[PreparedInstantiation<'_>],
    ) -> io::Result<BuildResult> {
        let mut positions = BTreeMap::new();
        for (index, unit) in units.iter().enumerate() {
            if unit
                .dependencies
                .iter()
                .any(|name| !positions.contains_key(name))
                || positions.insert(unit.name, index).is_some()
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("duplicate unit or unavailable dependency: {}", unit.name),
                ));
            }
        }

        let mut sources = BTreeMap::new();
        for definition in definitions {
            if sources.insert(definition.key, definition.body).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "multiple owners of one instantiation",
                ));
            }
        }
        let mut worklist = MonomorphizationWorklist::new();
        for request in requests {
            if !sources.contains_key(&request.key) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "instantiation request has no prepared owner",
                ));
            }
            worklist.admit(request.clone());
        }
        let active_sources = requests
            .iter()
            .map(|request| (&request.key, sources[&request.key]))
            .collect();
        let abi = self.backend.abi_inputs(units, &active_sources)?;
        let mut llvm_invocations = 0;
        let mut repaired_object = false;
        let mut live_instantiations = BTreeMap::new();
        while let Some(request) = worklist.pop_pending() {
            let body = sources[&request.key];
            let mut digest = Sha256::new();
            add_field(&mut digest, body);
            if let Some(input) = abi.instances.get(&request.key) {
                add_field(&mut digest, input);
            }
            let version = (request.key.clone(), digest.finalize().into());
            let artifacts = match self.state.instantiations.get(&version) {
                Some(artifacts)
                    if self.valid_blob(&artifacts.bitcode)
                        && self.valid_blob(&artifacts.object) =>
                {
                    artifacts.clone()
                }
                _ => {
                    repaired_object |= self
                        .state
                        .instantiations
                        .get(&version)
                        .is_some_and(|artifacts| !self.valid_blob(&artifacts.object));
                    // Eviction drops the cached version. A later request for an
                    // evicted digest may generate it again.
                    let (bitcode, object) =
                        self.backend.compile_instantiation(&request.key, body)?;
                    llvm_invocations += 1;
                    if !bitcode.starts_with(b"BC\xc0\xde")
                        && !bitcode.starts_with(b"\xde\xc0\x17\x0b")
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "invalid LLVM bitcode magic",
                        ));
                    }
                    let artifacts = InstantiationArtifacts {
                        bitcode: self.publish(&bitcode, false)?,
                        object: self.publish(&object, false)?,
                    };
                    self.state.instantiations.insert(version, artifacts.clone());
                    artifacts
                }
            };
            worklist.mark_visited(&request.key);
            live_instantiations.insert(request.key, artifacts);
        }

        let mut compiled = Vec::<CompiledUnit>::new();
        for unit in units {
            let dependencies = unit
                .dependencies
                .iter()
                .map(|name| &compiled[positions[name]]);
            compiled.push(compile_unit(
                &mut self.backend,
                &self.cas,
                &self.state,
                unit,
                dependencies,
                abi.units.get(unit.name).map(Vec::as_slice),
            )?);
        }
        self.finish(
            compiled,
            live_instantiations,
            llvm_invocations,
            repaired_object,
        )
    }

    fn finish(
        &mut self,
        compiled: Vec<CompiledUnit>,
        live_instantiations: BTreeMap<InstantiationKey, InstantiationArtifacts>,
        llvm_invocations: usize,
        mut repaired_object: bool,
    ) -> io::Result<BuildResult> {
        let mut next = self.state.clone();
        next.units.clear();
        let mut rebuilt = Vec::new();
        let mut objects = Vec::new();
        for unit in compiled {
            let object = &unit.state.object;
            next.cas_entries.insert(object.clone(), unit.digest);
            objects.push(object.clone());
            if let Some(reason) = unit.reason {
                repaired_object |= reason == DirtyReason::ArtifactMissing;
                rebuilt.push((unit.name.clone(), reason));
            }
            next.units.insert(unit.name, unit.state);
        }
        objects.extend(
            live_instantiations
                .values()
                .map(|artifacts| artifacts.object.clone()),
        );

        let (executable, relinked) = match &self.state.linked {
            Some((previous, output))
                if *previous == objects
                    && self.valid_blob(output)
                    && !repaired_object
                    && !self.backend.link_inputs_changed() =>
            {
                (output.clone(), false)
            }
            _ => {
                let bytes = self.backend.link(&objects)?;
                let digest = Sha256::digest(&bytes).into();
                let path = publish(&self.cas, &bytes, &digest, true)?;
                next.cas_entries.insert(path.clone(), digest);
                (path, true)
            }
        };
        next.linked = Some((objects, executable.clone()));
        next.live_instantiations = live_instantiations.clone();
        self.save(&next)?;
        self.state = next;
        Ok(BuildResult {
            rebuilt,
            executable,
            relinked,
            llvm_invocations,
            instantiations: live_instantiations,
        })
    }
}

#[derive(Clone)]
pub(crate) struct CompiledUnit {
    name: String,
    interface: Vec<u8>,
    state: UnitState,
    digest: Fingerprint,
    reason: Option<DirtyReason>,
}

fn compile_unit<'a>(
    backend: &mut impl NativeBackend,
    cas: &Path,
    state: &GraphState,
    unit: &RustUnit<'_>,
    dependencies: impl Iterator<Item = &'a CompiledUnit>,
    abi: Option<&[u8]>,
) -> io::Result<CompiledUnit> {
    let mut body = Sha256::new();
    add_field(&mut body, unit.body);
    if let Some(input) = abi {
        add_field(&mut body, input);
    }
    let body = body.finalize().into();
    let mut interface = Sha256::new();
    add_field(&mut interface, unit.interface);
    let interfaces = dependencies
        .map(|dependency| {
            add_field(&mut interface, dependency.name.as_bytes());
            add_field(&mut interface, &dependency.state.interface);
            dependency.interface.as_slice()
        })
        .collect::<Vec<_>>();
    let interface = interface.finalize().into();

    let previous = state.units.get(unit.name);
    let reason = match previous {
        None => Some(DirtyReason::NewUnit),
        Some(previous) if previous.interface != interface => Some(DirtyReason::InterfaceChanged),
        Some(previous) if previous.body != body => Some(DirtyReason::BodyOnly),
        Some(previous)
            if !state
                .cas_entries
                .get(&previous.object)
                .is_some_and(|expected| matches_digest(&previous.object, expected)) =>
        {
            Some(DirtyReason::ArtifactMissing)
        }
        Some(_) => None,
    };
    let (object, digest) = if let Some(reason) = &reason {
        let bytes = backend.compile_dirty(unit, &interfaces, reason)?;
        let digest = Sha256::digest(&bytes).into();
        (publish(cas, &bytes, &digest, false)?, digest)
    } else {
        let path = &previous.expect("cache hit has a previous unit").object;
        (path.clone(), state.cas_entries[path])
    };
    Ok(CompiledUnit {
        name: unit.name.to_owned(),
        interface: unit.interface.to_vec(),
        state: UnitState {
            interface,
            body,
            object,
        },
        digest,
        reason,
    })
}

#[cfg(target_os = "linux")]
impl LlvmHandoff<LlvmIrBackend> {
    pub(crate) fn compile_planned_unit(
        &self,
        unit: &RustUnit<'_>,
        dependencies: &[CompiledUnit],
    ) -> io::Result<CompiledUnit> {
        compile_unit(
            &mut self.backend.clone(),
            &self.cas,
            &self.state,
            unit,
            dependencies.iter(),
            None,
        )
    }

    pub(crate) fn link_planned_units(
        &mut self,
        units: Vec<CompiledUnit>,
    ) -> io::Result<BuildResult> {
        let mut exports = BTreeMap::new();
        for unit in &units {
            for (name, arity) in serde_json::from_slice::<BTreeMap<String, usize>>(&unit.interface)?
            {
                insert_llvm_export(&mut exports, name, arity)?;
            }
        }
        self.finish(units, BTreeMap::new(), 0, false)
    }
}

fn add_field(digest: &mut Sha256, bytes: &[u8]) {
    digest.update((bytes.len() as u64).to_le_bytes());
    digest.update(bytes);
}

/// Stage a complete blob and publish it atomically. A simultaneous publisher
/// of the same digest wins the same path.
fn is_blob_path(cas: &Path, path: &Path) -> bool {
    path.parent() == Some(cas)
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
}

fn matches_digest(path: &Path, expected: &Fingerprint) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    let mut digest = Sha256::new();
    fs::File::open(path)
        .and_then(|mut file| io::copy(&mut file, &mut digest))
        .is_ok()
        && Fingerprint::from(digest.finalize()) == *expected
}

fn publish(
    cas: &Path,
    bytes: &[u8],
    digest: &Fingerprint,
    executable: bool,
) -> io::Result<PathBuf> {
    let mut identity = Sha256::new();
    identity.update([u8::from(executable)]);
    identity.update(bytes);
    let path = cas.join(format!("{:x}", identity.finalize()));
    if matches_digest(&path, digest) {
        return Ok(path);
    }
    fs::create_dir_all(cas)?;
    #[cfg(target_os = "linux")]
    if executable {
        publish_linux_executable(cas, &path, bytes)?;
        return Ok(path);
    }

    atomic_write(cas, &path, bytes, executable)?;
    Ok(path)
}

fn atomic_write(cas: &Path, path: &Path, bytes: &[u8], executable: bool) -> io::Result<()> {
    static NONCE: AtomicUsize = AtomicUsize::new(0);
    let temporary = loop {
        let path = cas.join(format!(
            ".stage-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
        {
            Ok(file) => break (path, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let (staged, mut file) = temporary;
    let result = (|| {
        file.write_all(bytes)?;
        #[cfg(unix)]
        if executable {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o755))?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&staged, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(staged);
    }
    result
}

/// Keep the writable executable descriptor in a dedicated child. Even a
/// close-on-exec descriptor in this process could survive in a sibling fork
/// until that child execs, making the published inode temporarily busy.
#[cfg(target_os = "linux")]
fn publish_linux_executable(cas: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};

    let scratch = Scratch::new(cas)?;
    let staged = scratch.0.join("executable");
    let mut writer = Command::new("/bin/sh")
        .args(["-c", "exec /bin/cat > \"$1\"", "laminaria-stage"])
        .arg(&staged)
        .stdin(Stdio::piped())
        .spawn()?;
    let written = writer.stdin.take().expect("piped stdin").write_all(bytes);
    let status = writer.wait()?;
    written?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "executable staging failed ({status})"
        )));
    }
    let file = fs::File::open(&staged)?;
    file.set_permissions(fs::Permissions::from_mode(0o755))?;
    file.sync_all()?;
    drop(file);
    fs::rename(staged, path)
}

/// Source and selected definitions for one A9 unit. Serialize this as the
/// unit body. The interface is serialized separately as a map from exported
/// names to their i32 parameter counts.
#[cfg(target_os = "linux")]
#[derive(serde::Serialize, serde::Deserialize)]
pub struct LlvmSource {
    pub language: LlvmSourceLanguage,
    pub source: String,
    pub definitions: Vec<String>,
    /// Separately owned signatures selected for this body. In normal units
    /// these name A7 instances. Instance bodies may also import unit exports.
    #[serde(default)]
    pub instantiation_imports: BTreeMap<String, usize>,
}

#[cfg(target_os = "linux")]
#[derive(serde::Serialize, serde::Deserialize)]
pub enum LlvmSourceLanguage {
    Rust,
    Nim,
}

/// A10 uses LLVM 14's native tools. A12 uses clang as the link driver for the
/// host CRT and libc, with the selected ld.lld as its linker.
#[cfg(target_os = "linux")]
#[derive(Clone)]
pub struct LlvmIrBackend {
    pub llvm_bin: PathBuf,
    pub scratch: PathBuf,
}

#[cfg(target_os = "linux")]
impl LlvmIrBackend {
    fn lower(
        body: &[u8],
        exports: Option<BTreeMap<String, usize>>,
        interfaces: &[&[u8]],
    ) -> io::Result<laminaria_ir::llvm_ir_target::LoweredModule> {
        use laminaria_ir::{llvm_ir_target::LoweredModule, nim_frontend, rust_frontend};

        let source: LlvmSource = serde_json::from_slice(body)?;
        let mut imports = source.instantiation_imports;
        for interface in interfaces {
            for (name, arity) in serde_json::from_slice::<BTreeMap<String, usize>>(interface)? {
                if imports.insert(name.clone(), arity).is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("multiple import owners for {name}"),
                    ));
                }
            }
        }
        let definitions = source
            .definitions
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let program = match source.language {
            LlvmSourceLanguage::Rust => rust_frontend::lower_rust_source_with_externals(
                Path::new("unit.rs"),
                &source.source,
                &definitions,
                &imports,
            ),
            LlvmSourceLanguage::Nim => nim_frontend::lower_nim_source_with_externals(
                Path::new("unit.nim"),
                &source.source,
                &definitions,
                &imports,
            ),
        }
        .map_err(|diagnostics| {
            io::Error::new(io::ErrorKind::InvalidData, format!("{diagnostics:?}"))
        })?;
        let exports = match exports {
            Some(exports) => {
                for (name, arity) in &exports {
                    if program.functions.get(name).map(|fact| fact.params.len()) != Some(*arity) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("definition of {name} does not match its published signature"),
                        ));
                    }
                }
                exports.into_keys().collect()
            }
            // A prepared instantiation names its A11 exports in its source.
            None => program.functions.keys().cloned().collect(),
        };
        Ok(LoweredModule {
            program,
            exports,
            imports,
        })
    }

    fn codegen(&self, module: laminaria_ir::llvm_ir_target::LoweredModule) -> io::Result<Scratch> {
        let scratch = Scratch::new(&self.scratch)?;
        fs::write(scratch.0.join("unit.ll"), module.emit_llvm_ir()?)?;
        for (tool, args) in [
            ("llvm-as", &["unit.ll", "-o", "unit.bc"][..]),
            ("opt", &["-O2", "unit.bc", "-o", "optimized.bc"]),
            (
                "llc",
                &[
                    "-filetype=obj",
                    "-relocation-model=pic",
                    "optimized.bc",
                    "-o",
                    "unit.o",
                ],
            ),
        ] {
            run_command(
                std::process::Command::new(self.llvm_bin.join(tool))
                    .current_dir(&scratch.0)
                    .args(args),
            )?;
        }
        Ok(scratch)
    }
}

#[cfg(target_os = "linux")]
impl NativeBackend for LlvmIrBackend {
    fn abi_inputs(
        &self,
        units: &[RustUnit<'_>],
        instances: &BTreeMap<&InstantiationKey, &[u8]>,
    ) -> io::Result<AbiInputs> {
        let mut instance_exports = BTreeMap::new();
        let mut instance_imports = BTreeMap::new();
        for (&key, &body) in instances {
            let module = Self::lower(body, None, &[])?;
            for name in &module.exports {
                insert_llvm_export(
                    &mut instance_exports,
                    name.clone(),
                    module.program.functions[name].params.len(),
                )?;
            }
            instance_imports.insert(key, module.imports);
        }

        let mut all_exports = instance_exports.clone();
        let mut inputs = AbiInputs::default();
        for unit in units {
            for (name, arity) in serde_json::from_slice::<BTreeMap<String, usize>>(unit.interface)?
            {
                insert_llvm_export(&mut all_exports, name, arity)?;
            }
            let source: LlvmSource = serde_json::from_slice(unit.body)?;
            if !source.instantiation_imports.is_empty() {
                inputs.units.insert(
                    unit.name.to_owned(),
                    checked_llvm_imports(&source.instantiation_imports, &instance_exports)?,
                );
            }
        }
        for (key, imports) in instance_imports {
            inputs
                .instances
                .insert(key.clone(), checked_llvm_imports(&imports, &all_exports)?);
        }
        Ok(inputs)
    }

    fn compile(&mut self, unit: &RustUnit<'_>, interfaces: &[&[u8]]) -> io::Result<Vec<u8>> {
        let exports = serde_json::from_slice(unit.interface)?;
        let scratch = self.codegen(Self::lower(unit.body, Some(exports), interfaces)?)?;
        fs::read(scratch.0.join("unit.o"))
    }

    fn compile_instantiation(
        &mut self,
        _key: &InstantiationKey,
        body: &[u8],
    ) -> io::Result<(Vec<u8>, Vec<u8>)> {
        let scratch = self.codegen(Self::lower(body, None, &[])?)?;
        Ok((
            fs::read(scratch.0.join("optimized.bc"))?,
            fs::read(scratch.0.join("unit.o"))?,
        ))
    }

    fn link(&mut self, objects: &[PathBuf]) -> io::Result<Vec<u8>> {
        let scratch = Scratch::new(&self.scratch)?;
        let output = scratch.0.join("linked");
        run_command(
            std::process::Command::new(self.llvm_bin.join("clang"))
                .arg(format!(
                    "--ld-path={}",
                    self.llvm_bin.join("ld.lld").display()
                ))
                .args(objects)
                .arg("-o")
                .arg(&output),
        )?;
        fs::read(output)
    }
}

#[cfg(target_os = "linux")]
fn insert_llvm_export(
    exports: &mut BTreeMap<String, usize>,
    name: String,
    arity: usize,
) -> io::Result<()> {
    if exports.contains_key(&name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("multiple export owners for {name}"),
        ));
    }
    exports.insert(name, arity);
    Ok(())
}

#[cfg(target_os = "linux")]
fn checked_llvm_imports(
    imports: &BTreeMap<String, usize>,
    exports: &BTreeMap<String, usize>,
) -> io::Result<Vec<u8>> {
    let mut signatures = BTreeMap::new();
    for (name, declared) in imports {
        let actual = exports.get(name).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("no definition for imported symbol {name}"),
            )
        })?;
        if declared != actual {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("signature mismatch for {name}: declared {declared}, defined {actual}"),
            ));
        }
        signatures.insert(name, actual);
    }
    Ok(serde_json::to_vec(&signatures)?)
}

/// Linux native adapter for prepared Rust source units with an explicit
/// object ABI. Each body is a Rust crate root. It may include `interface.rs`
/// and `dependency_N.rs` (zero-based direct dependencies) to consume the
/// supplied source-level interfaces. Units must be suitable for native
/// linking with the system C runtime, for example `#![no_std]` crates with
/// exported C-ABI symbols. Each invocation owns a fresh scratch directory.
#[cfg(target_os = "linux")]
pub struct RustcNativeBackend {
    pub rustc: PathBuf,
    pub linker_driver: PathBuf,
    pub scratch: PathBuf,
}

#[cfg(target_os = "linux")]
impl NativeBackend for RustcNativeBackend {
    fn persistent_cache(&self) -> bool {
        false
    }

    fn compile(&mut self, unit: &RustUnit<'_>, interfaces: &[&[u8]]) -> io::Result<Vec<u8>> {
        let scratch = Scratch::new(&self.scratch)?;
        fs::write(scratch.0.join("unit.rs"), unit.body)?;
        fs::write(scratch.0.join("interface.rs"), unit.interface)?;
        for (index, interface) in interfaces.iter().enumerate() {
            fs::write(scratch.0.join(format!("dependency_{index}.rs")), interface)?;
        }
        run_command(
            std::process::Command::new(&self.rustc)
                .current_dir(&scratch.0)
                .args([
                    "--crate-name",
                    unit.name,
                    "--crate-type=lib",
                    "--edition=2021",
                    "--emit=obj",
                    "-Cpanic=abort",
                    "unit.rs",
                    "-o",
                    "unit.o",
                ]),
        )?;
        fs::read(scratch.0.join("unit.o"))
    }

    fn link(&mut self, objects: &[PathBuf]) -> io::Result<Vec<u8>> {
        let scratch = Scratch::new(&self.scratch)?;
        let output = scratch.0.join("linked");
        run_command(
            std::process::Command::new(&self.linker_driver)
                .args(objects)
                .arg("-o")
                .arg(&output),
        )?;
        fs::read(output)
    }

    fn compile_instantiation(
        &mut self,
        key: &InstantiationKey,
        body: &[u8],
    ) -> io::Result<(Vec<u8>, Vec<u8>)> {
        let mut identity = Sha256::new();
        add_field(&mut identity, key.declaration_id.as_bytes());
        add_field(&mut identity, key.abi_target.as_bytes());
        for values in [
            &key.type_arguments,
            &key.const_generic_values,
            &key.enabled_features,
        ] {
            add_field(&mut identity, &(values.len() as u64).to_le_bytes());
            for value in values {
                add_field(&mut identity, value.as_bytes());
            }
        }
        let scratch = Scratch::new(&self.scratch)?;
        fs::write(scratch.0.join("instance.rs"), body)?;
        run_command(
            std::process::Command::new(&self.rustc)
                .current_dir(&scratch.0)
                .args([
                    "--crate-type=lib",
                    "--edition=2021",
                    "--emit=llvm-bc,obj",
                    "-Ccodegen-units=1",
                    "-Cpanic=abort",
                ])
                .arg(format!("-Cmetadata={:x}", identity.finalize()))
                .arg("instance.rs"),
        )?;
        Ok((
            fs::read(scratch.0.join("instance.bc"))?,
            fs::read(scratch.0.join("instance.o"))?,
        ))
    }
}

#[cfg(target_os = "linux")]
struct Scratch(PathBuf);

#[cfg(target_os = "linux")]
impl Scratch {
    fn new(root: &Path) -> io::Result<Self> {
        static NONCE: AtomicUsize = AtomicUsize::new(0);
        fs::create_dir_all(root)?;
        loop {
            let path = root.join(format!(
                "action-{}-{}",
                std::process::id(),
                NONCE.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(target_os = "linux")]
fn run_command(command: &mut std::process::Command) -> io::Result<()> {
    let output = command.output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "{command:?} failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    )))
}
