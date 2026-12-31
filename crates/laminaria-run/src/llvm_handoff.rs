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
mod build_script;
#[cfg(target_os = "linux")]
pub use build_script::{project_rust_build_script_inputs, BuildScriptProjection};
#[cfg(target_os = "linux")]
pub mod cargo;
#[cfg(target_os = "linux")]
pub mod items;
#[cfg(target_os = "linux")]
mod projection;
#[cfg(target_os = "linux")]
mod workspace;
#[cfg(target_os = "linux")]
pub use workspace::{
    inspect_rust_workspace, inspect_rust_workspace_closure, RustProcMacroBoundary,
    RustWorkspaceCrate, RustWorkspaceFeatures,
};

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use laminaria_ir::invalidation::DirtyReason;
use laminaria_ir::monomorphization::{
    InstantiationKey, InstantiationRequest, MonomorphizationWorklist,
};
#[cfg(target_os = "linux")]
use laminaria_ir::{
    llvm_ir_target::LoweredModule,
    rust_frontend::{
        lower_rust_graph_configured, LoweredRustGraph, RustConfiguration, RustDependencyNames,
        RustGraphModule, RustGraphUnit,
    },
    types::{FnSignature, PublicInterface, TypeLayouts},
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

    fn link_with_native_args(
        &mut self,
        objects: &[PathBuf],
        args: &[String],
    ) -> io::Result<Vec<u8>> {
        if args.is_empty() {
            self.link(objects)
        } else {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "backend does not accept native link inputs",
            ))
        }
    }

    fn persistent_cache(&self) -> bool {
        true
    }

    fn cache_fingerprint(&self) -> String {
        std::any::type_name::<Self>().to_owned()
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

#[derive(Debug, Default, PartialEq, Eq, serde::Serialize)]
struct NativeLinkInputs {
    args: Vec<String>,
    files: Vec<(PathBuf, Fingerprint)>,
}

impl NativeLinkInputs {
    fn verify(&self) -> io::Result<()> {
        for (path, expected) in &self.files {
            if !matches_digest(path, expected) {
                return Err(io::Error::other(format!(
                    "native link input changed during linking: {}",
                    path.display()
                )));
            }
        }
        Ok(())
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
    /// Workspace build-script executions, including scripts on build dependencies.
    pub build_script_executions: usize,
    /// Build-script entry units compiled by LLVM. Library and A7 work is separate.
    pub build_script_compilations: usize,
    pub instantiations: BTreeMap<InstantiationKey, InstantiationArtifacts>,
}

const STATE_FILE: &str = "handoff-state.v1.json";
const STATE_VERSION: u32 = 2;

#[derive(serde::Serialize, serde::Deserialize)]
struct StateEnvelope {
    checksum: Fingerprint,
    payload: serde_json::Value,
}

#[derive(Clone, Default)]
struct GraphState {
    units: BTreeMap<String, UnitState>,
    linked: Option<(Vec<PathBuf>, PathBuf)>,
    native_link: Option<Fingerprint>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_link: Option<Fingerprint>,
    cas_entries: BTreeMap<PathBuf, Fingerprint>,
    instantiations: Vec<(InstantiationVersion, InstantiationArtifacts)>,
    live_instantiations: Vec<(InstantiationKey, InstantiationArtifacts)>,
}

impl DiskState {
    fn restore(self, cas: &Path, backend: &str) -> GraphState {
        if self.version != STATE_VERSION
            || !self.cas_entries.keys().all(|path| is_blob_path(cas, path))
        {
            return GraphState::default();
        }

        let known = |path: &Path| self.cas_entries.contains_key(path);
        let instances_known = self
            .instantiations
            .iter()
            .all(|(_, artifacts)| known(&artifacts.bitcode) && known(&artifacts.object));
        let instance_paths = self
            .instantiations
            .iter()
            .map(|((key, _), artifacts)| (key, &artifacts.bitcode, &artifacts.object))
            .collect::<BTreeSet<_>>();
        let live_known = self
            .live_instantiations
            .iter()
            .all(|(key, live)| instance_paths.contains(&(key, &live.bitcode, &live.object)));
        let mut expected = self
            .units
            .values()
            .map(|unit| &unit.object)
            .chain(
                self.live_instantiations
                    .iter()
                    .map(|(_, artifacts)| &artifacts.object),
            )
            .collect::<Vec<_>>();
        expected.sort_unstable();
        let link_known = match &self.linked {
            Some((objects, output)) => {
                let mut actual = objects.iter().collect::<Vec<_>>();
                actual.sort_unstable();
                expected == actual
                    && self
                        .cas_entries
                        .get(output)
                        .is_some_and(|digest| *output == executable_path(cas, objects, digest))
            }
            None => self.units.is_empty() && self.live_instantiations.is_empty(),
        };
        if self.backend != backend
            || !self.units.values().all(|unit| known(&unit.object))
            || !instances_known
            || !live_known
            || !link_known
        {
            // The ledger still tracks published blobs for eviction.
            return GraphState {
                cas_entries: self.cas_entries,
                ..GraphState::default()
            };
        }
        GraphState {
            units: self.units,
            linked: self.linked,
            native_link: self.native_link,
            cas_entries: self.cas_entries,
            instantiations: self.instantiations.into_iter().collect(),
            live_instantiations: self.live_instantiations.into_iter().collect(),
        }
    }
}

#[derive(Clone)]
pub struct LlvmHandoff<B> {
    backend: B,
    fingerprint: Option<String>,
    cas: PathBuf,
    state: GraphState,
}

impl<B: NativeBackend> LlvmHandoff<B> {
    /// Use one active graph owner per CAS directory, with a fixed toolchain
    /// and compilation configuration across sessions.
    pub fn new(backend: B, cas: PathBuf) -> Self {
        let fingerprint = backend
            .persistent_cache()
            .then(|| backend.cache_fingerprint());
        let state = fingerprint
            .as_ref()
            .and_then(|fingerprint| {
                let bytes = fs::read(cas.join(STATE_FILE)).ok()?;
                let envelope: StateEnvelope = serde_json::from_slice(&bytes).ok()?;
                let checksum = Sha256::digest(serde_json::to_vec(&envelope.payload).ok()?);
                if Fingerprint::from(checksum) != envelope.checksum {
                    return None;
                }
                let disk: DiskState = serde_json::from_value(envelope.payload).ok()?;
                Some(disk.restore(&cas, fingerprint))
            })
            .unwrap_or_default();
        Self {
            backend,
            fingerprint,
            cas,
            state,
        }
    }

    fn save(&self, state: &GraphState) -> io::Result<()> {
        let Some(fingerprint) = &self.fingerprint else {
            return Ok(());
        };
        let payload = serde_json::to_value(DiskState {
            version: STATE_VERSION,
            backend: fingerprint.clone(),
            units: state.units.clone(),
            linked: state.linked.clone(),
            native_link: state.native_link,
            cas_entries: state.cas_entries.clone(),
            instantiations: state.instantiations.clone().into_iter().collect(),
            live_instantiations: state.live_instantiations.clone().into_iter().collect(),
        })?;
        let envelope = StateEnvelope {
            checksum: Sha256::digest(serde_json::to_vec(&payload)?).into(),
            payload,
        };
        fs::create_dir_all(&self.cas)?;
        atomic_write(
            &self.cas,
            &self.cas.join(STATE_FILE),
            &serde_json::to_vec(&envelope)?,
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

    fn publish(
        &mut self,
        path: PathBuf,
        bytes: &[u8],
        digest: Fingerprint,
        executable: bool,
    ) -> io::Result<PathBuf> {
        publish(&self.cas, &path, bytes, &digest, executable)?;
        self.state.cas_entries.insert(path.clone(), digest);
        Ok(path)
    }

    fn publish_blob(&mut self, bytes: &[u8]) -> io::Result<PathBuf> {
        self.publish(
            blob_path(&self.cas, bytes),
            bytes,
            Sha256::digest(bytes).into(),
            false,
        )
    }

    fn publish_unit(&mut self, unit: &mut CompiledUnit) -> io::Result<()> {
        if let Some(bytes) = unit.pending_object.take() {
            self.publish(unit.state.object.clone(), &bytes, unit.digest, false)?;
        }
        Ok(())
    }

    fn preserve_failed_build(
        &self,
        result: io::Result<BuildResult>,
        known_entries: usize,
    ) -> io::Result<BuildResult> {
        if known_entries != self.state.cas_entries.len() {
            if let Err(error) = &result {
                self.save(&self.state).map_err(|save_error| {
                    io::Error::other(format!("{error}; could not save CAS ledger: {save_error}"))
                })?;
            }
        }
        result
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
        let known_entries = self.state.cas_entries.len();
        let result = self.build_graph(units, requests, definitions, &NativeLinkInputs::default());
        self.preserve_failed_build(result, known_entries)
    }

    fn build_graph(
        &mut self,
        units: &[RustUnit<'_>],
        requests: &[InstantiationRequest],
        definitions: &[PreparedInstantiation<'_>],
        native: &NativeLinkInputs,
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
                        bitcode: self.publish_blob(&bitcode)?,
                        object: self.publish_blob(&object)?,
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
            let mut unit = compile_unit(
                &mut self.backend,
                &self.cas,
                &self.state,
                unit,
                dependencies,
                abi.units.get(unit.name).map(Vec::as_slice),
            )?;
            self.publish_unit(&mut unit)?;
            compiled.push(unit);
        }
        self.finish(
            compiled,
            live_instantiations,
            llvm_invocations,
            repaired_object,
            native,
        )
    }

    fn finish(
        &mut self,
        compiled: Vec<CompiledUnit>,
        live_instantiations: BTreeMap<InstantiationKey, InstantiationArtifacts>,
        llvm_invocations: usize,
        mut repaired_object: bool,
        native: &NativeLinkInputs,
    ) -> io::Result<BuildResult> {
        let mut next = self.state.clone();
        next.units.clear();
        let mut rebuilt = Vec::new();
        let mut objects = Vec::new();
        for mut unit in compiled {
            self.publish_unit(&mut unit)?;
            objects.push(unit.state.object.clone());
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

        let native_key = (!native.args.is_empty())
            .then(|| {
                serde_json::to_vec(native).map(|bytes| Fingerprint::from(Sha256::digest(bytes)))
            })
            .transpose()?;
        let (executable, relinked) = match &self.state.linked {
            Some((previous, output))
                if *previous == objects
                    && is_executable(output)
                    && self.valid_blob(output)
                    && !repaired_object
                    && self.state.native_link == native_key
                    && !self.backend.link_inputs_changed() =>
            {
                (output.clone(), false)
            }
            _ => {
                let bytes = self.backend.link_with_native_args(&objects, &native.args)?;
                native.verify()?;
                let digest = Sha256::digest(&bytes).into();
                let path = executable_path(&self.cas, &objects, &digest);
                let path = self.publish(path, &bytes, digest, true)?;
                (path, true)
            }
        };
        if !relinked {
            native.verify()?;
        }
        next.cas_entries.clone_from(&self.state.cas_entries);
        next.linked = Some((objects, executable.clone()));
        next.native_link = native_key;
        next.live_instantiations = live_instantiations.clone();
        self.save(&next)?;
        self.state = next;
        Ok(BuildResult {
            rebuilt,
            executable,
            relinked,
            llvm_invocations,
            build_script_executions: 0,
            build_script_compilations: 0,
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
    // Planned units can be cloned by parallel dependents before the link
    // action publishes their objects through the owning CAS ledger.
    pending_object: Option<std::sync::Arc<[u8]>>,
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
            // A dependency's compilation inputs are private to that step.
            // Its published bytes already include the layouts its API exposes.
            add_field(&mut interface, &dependency.interface);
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
    let (object, digest, pending_object) = if let Some(reason) = &reason {
        let bytes = backend.compile_dirty(unit, &interfaces, reason)?;
        let digest = Sha256::digest(&bytes).into();
        (blob_path(cas, &bytes), digest, Some(bytes.into()))
    } else {
        let path = &previous.expect("cache hit has a previous unit").object;
        (path.clone(), state.cas_entries[path], None)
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
        pending_object,
        reason,
    })
}

#[cfg(target_os = "linux")]
impl LlvmHandoff<LlvmIrBackend> {
    pub(crate) fn compile_planned_unit(
        &self,
        name: &str,
        interface: &[u8],
        body: &[u8],
        dependencies: &[CompiledUnit],
    ) -> io::Result<CompiledUnit> {
        let names = dependencies
            .iter()
            .map(|unit| unit.name.as_str())
            .collect::<Vec<_>>();
        let unit = RustUnit {
            name,
            interface,
            body,
            dependencies: &names,
        };
        compile_unit(
            &mut self.backend.clone(),
            &self.cas,
            &self.state,
            &unit,
            dependencies.iter(),
            None,
        )
    }

    pub(crate) fn link_planned_units(
        &mut self,
        units: Vec<CompiledUnit>,
    ) -> io::Result<BuildResult> {
        let mut exports = PublicInterface::default();
        for unit in &units {
            extend_llvm_interface(&mut exports, decode_llvm_interface(&unit.interface)?)?;
        }
        let known_entries = self.state.cas_entries.len();
        let result = self.finish(
            units,
            BTreeMap::new(),
            0,
            false,
            &NativeLinkInputs::default(),
        );
        self.preserve_failed_build(result, known_entries)
    }
}

fn add_field(digest: &mut Sha256, bytes: &[u8]) {
    digest.update((bytes.len() as u64).to_le_bytes());
    digest.update(bytes);
}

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

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::symlink_metadata(path).is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        true
    }
}

fn blob_path(cas: &Path, bytes: &[u8]) -> PathBuf {
    let mut identity = Sha256::new();
    identity.update([0]);
    identity.update(bytes);
    cas.join(format!("{:x}", identity.finalize()))
}

// Include the ordered inputs in the output address so a valid older executable
// cannot be substituted by editing the graph's link record.
fn executable_path(cas: &Path, objects: &[PathBuf], digest: &Fingerprint) -> PathBuf {
    let mut identity = Sha256::new();
    identity.update([1]);
    for object in objects {
        add_field(&mut identity, object.as_os_str().as_encoded_bytes());
    }
    add_field(&mut identity, digest);
    cas.join(format!("{:x}", identity.finalize()))
}

/// Stage a complete blob and publish it atomically. A simultaneous publisher
/// of the same identity wins the same path.
fn publish(
    cas: &Path,
    path: &Path,
    bytes: &[u8],
    digest: &Fingerprint,
    executable: bool,
) -> io::Result<()> {
    if (!executable || is_executable(path)) && matches_digest(path, digest) {
        return Ok(());
    }
    fs::create_dir_all(cas)?;
    #[cfg(target_os = "linux")]
    if executable {
        return publish_linux_executable(cas, path, bytes);
    }

    atomic_write(cas, path, bytes, executable)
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
/// unit body. The frontend derives the public projection for ordinary Rust
/// units. Prepared instances and the legacy subset select definitions explicitly.
#[cfg(target_os = "linux")]
#[derive(serde::Serialize, serde::Deserialize)]
pub struct LlvmSource {
    pub language: LlvmSourceLanguage,
    pub source: String,
    /// An empty selection lets the Rust frontend discover all definitions.
    pub definitions: Vec<String>,
    /// Separately owned A7 symbols (or upstream exports for an A7 owner).
    #[serde(default, deserialize_with = "deserialize_llvm_interface")]
    pub instantiation_imports: PublicInterface,
}

#[cfg(target_os = "linux")]
#[derive(serde::Serialize, serde::Deserialize)]
pub enum LlvmSourceLanguage {
    Rust,
    Nim,
}

#[cfg(target_os = "linux")]
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum LlvmBody {
    Owned {
        owned_ir: Box<LoweredModule>,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        features: BTreeSet<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        included_files: BTreeMap<PathBuf, [u8; 32]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_input: Option<Fingerprint>,
    },
    Source(Box<LlvmSource>),
}

#[cfg(target_os = "linux")]
fn encode_graph_module(
    module: RustGraphModule,
    features: BTreeSet<String>,
    workspace_input: Option<Fingerprint>,
) -> io::Result<Vec<u8>> {
    // The graph can call an ordinary private helper from an A7 owner without
    // making the helper visible in the unit's Rust interface. All symbols
    // except main are qualified and reserved to this link closure.
    let exports = module.program.functions.keys().cloned().collect();
    Ok(serde_json::to_vec(&LlvmBody::Owned {
        features,
        included_files: module.included_files,
        workspace_input,
        owned_ir: Box::new(LoweredModule {
            program: module.program,
            exports,
            imports: module.imports,
        }),
    })?)
}

#[cfg(target_os = "linux")]
impl LlvmHandoff<LlvmIrBackend> {
    /// Compile a dependency-first Rust source graph. Both A6 interface rows
    /// and A7 definitions/requests come from the same frontend resolution.
    pub fn build_rust_graph(&mut self, sources: &[RustGraphUnit<'_>]) -> io::Result<BuildResult> {
        self.build_rust_graph_configured(sources, &BTreeMap::new())
    }

    /// Build a source-text graph with resolved provider aliases and target cfg.
    pub fn build_rust_graph_configured(
        &mut self,
        sources: &[RustGraphUnit<'_>],
        configurations: &BTreeMap<&str, RustConfiguration>,
    ) -> io::Result<BuildResult> {
        let graph = lower_rust_graph_configured(
            sources,
            configurations,
            &format!("{}-linux", std::env::consts::ARCH),
        )
        .map_err(llvm_diagnostics)?;
        self.build_lowered_graph(
            graph,
            sources.iter().map(|unit| (unit.name, unit.dependencies)),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &NativeLinkInputs::default(),
        )
    }

    /// Select a binary from a workspace manifest and compile its source closure.
    pub fn build_rust_workspace(
        &mut self,
        manifest: &Path,
        binary: &str,
    ) -> io::Result<BuildResult> {
        self.build_rust_workspace_with_features(manifest, binary, &RustWorkspaceFeatures::default())
    }

    /// Compile with an explicit feature request for the selected package.
    pub fn build_rust_workspace_with_features(
        &mut self,
        manifest: &Path,
        binary: &str,
        features: &RustWorkspaceFeatures,
    ) -> io::Result<BuildResult> {
        self.build_rust_workspace_with_source_roots(manifest, binary, features, &[])
    }

    /// Resolve registry dependencies from Cargo.lock and the given local roots.
    /// Each root can contain versioned registry directories or vendor directories.
    pub fn build_rust_workspace_with_source_roots(
        &mut self,
        manifest: &Path,
        binary: &str,
        features: &RustWorkspaceFeatures,
        source_roots: &[PathBuf],
    ) -> io::Result<BuildResult> {
        let crates = inspect_rust_workspace(manifest, binary, features, source_roots)?;
        self.build_resolved_workspace(&crates)
    }

    fn build_lowered_graph<'a>(
        &mut self,
        graph: LoweredRustGraph,
        units: impl Iterator<Item = (&'a str, &'a [&'a str])>,
        active: &BTreeMap<&str, &BTreeSet<String>>,
        inputs: &BTreeMap<&str, Fingerprint>,
        native: &NativeLinkInputs,
    ) -> io::Result<BuildResult> {
        let features = |owner: &str| {
            active
                .get(owner)
                .map(|set| (*set).clone())
                .unwrap_or_default()
        };
        let prepared = graph
            .units
            .into_iter()
            .zip(units)
            .map(|((interface, module), (name, dependencies))| {
                Ok((
                    name,
                    dependencies,
                    serde_json::to_vec(&interface)?,
                    encode_graph_module(module, features(name), inputs.get(name).copied())?,
                ))
            })
            .collect::<io::Result<Vec<_>>>()?;
        let units = prepared
            .iter()
            .map(|(name, dependencies, interface, body)| RustUnit {
                name,
                dependencies,
                interface,
                body,
            })
            .collect::<Vec<_>>();
        let prepared_instances = graph
            .instances
            .into_iter()
            .map(|(key, module)| {
                let (owner, _) = key.declaration_id.split_once("::").unwrap();
                let body =
                    encode_graph_module(module, features(owner), inputs.get(owner).copied())?;
                Ok((key, body))
            })
            .collect::<io::Result<Vec<_>>>()?;
        let instances = prepared_instances
            .iter()
            .map(|(key, body)| PreparedInstantiation { key, body })
            .collect::<Vec<_>>();
        let known_entries = self.state.cas_entries.len();
        let result = self.build_graph(&units, &graph.requests, &instances, native);
        self.preserve_failed_build(result, known_entries)
    }
}

/// Source-derived inputs ready for the A6/A9 graph. The source is retained
/// so an invalidated body can be lowered against the new dependency interfaces.
#[cfg(target_os = "linux")]
pub struct PreparedRustUnit {
    name: String,
    interface: PublicInterface,
    interface_bytes: Vec<u8>,
    body: Vec<u8>,
}

#[cfg(target_os = "linux")]
impl PreparedRustUnit {
    pub fn new(
        name: &str,
        source: &str,
        dependencies: &[(&str, &PublicInterface)],
    ) -> io::Result<Self> {
        let mut imports = PublicInterface::default();
        let mut names = RustDependencyNames::default();
        for (owner, interface) in dependencies {
            names.add_dependency(owner, interface);
            extend_llvm_interface(&mut imports, (*interface).clone())?;
        }
        let unit = lower_llvm_auto_rust(name, source, &imports, &names)?;
        let interface_bytes = serde_json::to_vec(&unit.interface)?;
        let body = serde_json::to_vec(&LlvmSource {
            language: LlvmSourceLanguage::Rust,
            source: source.into(),
            definitions: Vec::new(),
            instantiation_imports: PublicInterface::default(),
        })?;
        Ok(Self {
            name: name.into(),
            interface: unit.interface,
            interface_bytes,
            body,
        })
    }

    pub fn interface(&self) -> &PublicInterface {
        &self.interface
    }

    pub fn as_unit<'a>(&'a self, dependencies: &'a [&'a str]) -> RustUnit<'a> {
        RustUnit {
            name: &self.name,
            dependencies,
            interface: &self.interface_bytes,
            body: &self.body,
        }
    }
}

#[cfg(target_os = "linux")]
fn llvm_diagnostics(diagnostics: Vec<laminaria_ir::diagnostics::Diagnostic>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{diagnostics:?}"))
}

#[cfg(target_os = "linux")]
fn lower_llvm_auto_rust(
    name: &str,
    source: &str,
    imports: &PublicInterface,
    names: &RustDependencyNames,
) -> io::Result<laminaria_ir::rust_frontend::LoweredRustUnit> {
    laminaria_ir::rust_frontend::lower_named_rust_unit(
        name,
        Path::new("unit.rs"),
        source,
        imports,
        names,
    )
    .map_err(llvm_diagnostics)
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
const IR_OUTPUT_VERSION: &[u8] = b"35";

#[cfg(target_os = "linux")]
impl LlvmIrBackend {
    fn lower<'a>(
        owner: &str,
        body: &[u8],
        published: Option<PublicInterface>,
        interfaces: impl Iterator<Item = (&'a str, &'a [u8])>,
    ) -> io::Result<laminaria_ir::llvm_ir_target::LoweredModule> {
        use laminaria_ir::{nim_frontend, rust_frontend};

        let source = match serde_json::from_slice(body)? {
            LlvmBody::Owned { owned_ir, .. } => {
                if let Some(interface) = published {
                    let mut exports = module_exports(&owned_ir)?;
                    if interface
                        .functions
                        .keys()
                        .any(|name| !exports.functions.contains_key(name))
                    {
                        for (_, bytes) in interfaces {
                            let dependency = decode_llvm_interface(bytes)?;
                            for (name, signature) in dependency.functions {
                                if interface.functions.contains_key(&name)
                                    && !exports.functions.contains_key(&name)
                                {
                                    for ty in signature.types() {
                                        exports
                                            .layouts
                                            .include(ty, &dependency.layouts)
                                            .map_err(llvm_invalid)?;
                                    }
                                    exports.functions.insert(name, signature);
                                }
                            }
                        }
                    }
                    checked_llvm_imports(&interface, &exports)?;
                }
                return Ok(*owned_ir);
            }
            LlvmBody::Source(source) => *source,
        };
        let mut imports = source.instantiation_imports;
        let mut names = RustDependencyNames::default();
        names.add_explicit_layouts(&imports);
        for (dependency, interface) in interfaces {
            let interface = decode_llvm_interface(interface)?;
            names.add_dependency(dependency, &interface);
            extend_llvm_interface(&mut imports, interface)?;
        }
        if matches!(source.language, LlvmSourceLanguage::Rust) && source.definitions.is_empty() {
            let unit = lower_llvm_auto_rust(owner, &source.source, &imports, &names)?;
            if published
                .as_ref()
                .is_some_and(|expected| *expected != unit.interface)
            {
                return Err(llvm_invalid(
                    "source does not match its published Rust interface",
                ));
            }
            let mut exports: BTreeSet<_> = unit.interface.functions.into_keys().collect();
            if unit.program.functions.contains_key("main") {
                exports.insert("main".into());
            }
            return Ok(LoweredModule {
                program: unit.program,
                exports,
                imports: imports.functions,
            });
        }

        let definitions = source
            .definitions
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let program = match source.language {
            LlvmSourceLanguage::Rust => rust_frontend::lower_rust_source_scoped(
                owner,
                Path::new("unit.rs"),
                &source.source,
                &definitions,
                &imports,
                &names,
            )
            .map_err(llvm_diagnostics)?,
            LlvmSourceLanguage::Nim => {
                let scalar_imports = imports
                    .functions
                    .iter()
                    .map(|(name, signature)| {
                        let arity = signature.params.len();
                        if *signature == FnSignature::i32(arity) {
                            Ok((name.clone(), arity))
                        } else {
                            Err(llvm_invalid(format!(
                                "Nim i32 subset cannot import {name} with signature {signature:?}"
                            )))
                        }
                    })
                    .collect::<io::Result<_>>()?;
                nim_frontend::lower_nim_source_with_externals(
                    Path::new("unit.nim"),
                    &source.source,
                    &definitions,
                    &scalar_imports,
                )
                .map_err(llvm_diagnostics)?
            }
        };
        let exports = match published {
            Some(exports) => {
                for (name, signature) in &exports.functions {
                    let actual = program.functions.get(name).map(|fact| fact.signature());
                    if actual.as_ref() != Some(signature) {
                        return Err(llvm_invalid(format!(
                            "definition of {name} does not match its published signature"
                        )));
                    }
                    if symbol_layouts(signature, &exports.layouts)?
                        != symbol_layouts(signature, &program.layouts)?
                    {
                        return Err(llvm_invalid(format!(
                            "definition of {name} does not match its published layouts"
                        )));
                    }
                }
                exports.functions.into_keys().collect()
            }
            None => program.functions.keys().cloned().collect(),
        };
        Ok(LoweredModule {
            program,
            exports,
            imports: imports.functions,
        })
    }

    fn codegen(&self, module: laminaria_ir::llvm_ir_target::LoweredModule) -> io::Result<Scratch> {
        self.codegen_ir(&module.emit_llvm_ir()?)
    }

    fn codegen_ir(&self, ir: &str) -> io::Result<Scratch> {
        let scratch = Scratch::new(&self.scratch)?;
        fs::write(scratch.0.join("unit.ll"), ir)?;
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
    fn cache_fingerprint(&self) -> String {
        // Bump when frontend lowering, IR emission, or native tool arguments
        // change the artifacts produced from the same handoff inputs.
        let mut identity = Sha256::new();
        add_field(&mut identity, std::any::type_name::<Self>().as_bytes());
        add_field(&mut identity, IR_OUTPUT_VERSION);
        add_field(&mut identity, self.llvm_bin.as_os_str().as_encoded_bytes());
        for tool in ["llvm-as", "opt", "llc", "clang", "ld.lld"] {
            let mut tool_digest = Sha256::new();
            match fs::File::open(self.llvm_bin.join(tool)).and_then(|mut file| {
                use std::os::unix::fs::PermissionsExt;
                if file.metadata()?.permissions().mode() & 0o111 == 0 {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                io::copy(&mut file, &mut tool_digest)
            }) {
                Ok(_) => add_field(&mut identity, &tool_digest.finalize()),
                Err(error) => add_field(&mut identity, error.kind().to_string().as_bytes()),
            }
        }
        format!("{:x}", identity.finalize())
    }

    fn abi_inputs(
        &self,
        units: &[RustUnit<'_>],
        instances: &BTreeMap<&InstantiationKey, &[u8]>,
    ) -> io::Result<AbiInputs> {
        let mut instance_exports = PublicInterface::default();
        let mut instance_imports = BTreeMap::new();
        for (&key, &body) in instances {
            let module = Self::lower("", body, None, std::iter::empty())?;
            extend_llvm_interface(&mut instance_exports, module_exports(&module)?)?;
            instance_imports.insert(key, module_imports(&module));
        }

        let mut all_exports = instance_exports.clone();
        let mut inputs = AbiInputs::default();
        let mut graph_imports = BTreeMap::new();
        let mut graph_interfaces = Vec::new();
        for unit in units {
            let interface = decode_llvm_interface(unit.interface)?;
            match serde_json::from_slice(unit.body)? {
                LlvmBody::Owned { owned_ir, .. } => {
                    let exports = module_exports(&owned_ir)?;
                    graph_interfaces.push(interface);
                    extend_llvm_interface(&mut all_exports, exports)?;
                    graph_imports.insert(unit.name, module_imports(&owned_ir));
                }
                LlvmBody::Source(source) => {
                    extend_llvm_interface(&mut all_exports, interface)?;
                    if !source.instantiation_imports.functions.is_empty() {
                        inputs.units.insert(
                            unit.name.to_owned(),
                            checked_llvm_imports(&source.instantiation_imports, &instance_exports)?,
                        );
                    }
                }
            }
        }
        for interface in graph_interfaces {
            checked_llvm_imports(&interface, &all_exports)?;
        }
        for (name, imports) in graph_imports {
            inputs
                .units
                .insert(name.into(), checked_llvm_imports(&imports, &all_exports)?);
        }
        for (key, imports) in instance_imports {
            inputs
                .instances
                .insert(key.clone(), checked_llvm_imports(&imports, &all_exports)?);
        }
        Ok(inputs)
    }

    fn compile(&mut self, unit: &RustUnit<'_>, interfaces: &[&[u8]]) -> io::Result<Vec<u8>> {
        let exports = decode_llvm_interface(unit.interface)?;
        let scratch = self.codegen(Self::lower(
            unit.name,
            unit.body,
            Some(exports),
            unit.dependencies
                .iter()
                .copied()
                .zip(interfaces.iter().copied()),
        )?)?;
        fs::read(scratch.0.join("unit.o"))
    }

    fn compile_instantiation(
        &mut self,
        _key: &InstantiationKey,
        body: &[u8],
    ) -> io::Result<(Vec<u8>, Vec<u8>)> {
        let scratch = self.codegen(Self::lower("", body, None, std::iter::empty())?)?;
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

    fn link_with_native_args(
        &mut self,
        objects: &[PathBuf],
        args: &[String],
    ) -> io::Result<Vec<u8>> {
        if args.is_empty() {
            self.link(objects)
        } else {
            items::link_native(self, objects, args)
        }
    }
}

#[cfg(target_os = "linux")]
fn llvm_invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(target_os = "linux")]
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub(crate) enum LlvmInterfaceWire {
    Typed(Box<PublicInterface>),
    LegacyI32(BTreeMap<String, usize>),
}

#[cfg(target_os = "linux")]
impl From<LlvmInterfaceWire> for PublicInterface {
    fn from(wire: LlvmInterfaceWire) -> Self {
        match wire {
            LlvmInterfaceWire::Typed(interface) => *interface,
            LlvmInterfaceWire::LegacyI32(arities) => Self::legacy_i32(&arities),
        }
    }
}

#[cfg(target_os = "linux")]
fn deserialize_llvm_interface<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<PublicInterface, D::Error> {
    use serde::Deserialize;
    LlvmInterfaceWire::deserialize(de).map(Into::into)
}

#[cfg(target_os = "linux")]
fn decode_llvm_interface(bytes: &[u8]) -> io::Result<PublicInterface> {
    Ok(serde_json::from_slice::<LlvmInterfaceWire>(bytes)?.into())
}

#[cfg(target_os = "linux")]
fn extend_llvm_interface(into: &mut PublicInterface, interface: PublicInterface) -> io::Result<()> {
    into.methods.extend(interface.methods);
    into.unsafe_functions.extend(interface.unsafe_functions);
    into.foreign_functions.extend(interface.foreign_functions);
    into.exports.extend(interface.exports);
    into.value_exports.extend(interface.value_exports);
    into.ambiguous_type_exports
        .extend(interface.ambiguous_type_exports);
    into.ambiguous_value_exports
        .extend(interface.ambiguous_value_exports);
    into.exported_modules.extend(interface.exported_modules);
    into.aliases.extend(interface.aliases);
    into.constants.extend(interface.constants);
    into.statics.extend(interface.statics);
    into.constructors.extend(interface.constructors);
    into.generic_functions.extend(interface.generic_functions);
    into.generic_structs.extend(interface.generic_structs);
    for (id, impls) in interface.generic_trait_impls {
        into.generic_trait_impls
            .entry(id)
            .or_default()
            .extend(impls);
    }
    for (name, signature) in interface.functions {
        if into.functions.contains_key(&name) {
            return Err(llvm_invalid(format!("multiple owners for symbol {name}")));
        }
        into.functions.insert(name, signature);
    }
    let layouts = &interface.layouts;
    for ty in layouts.types() {
        let name = ty.named().unwrap();
        let known =
            into.layouts.structs.contains_key(name) || into.layouts.enums.contains_key(name);
        if known
            && (into.layouts.structs.get(name) != layouts.structs.get(name)
                || into.layouts.enums.get(name) != layouts.enums.get(name)
                || into.layouts.private.contains(name) != layouts.private.contains(name)
                || into.layouts.derives.get(name) != layouts.derives.get(name))
        {
            return Err(llvm_invalid(format!("conflicting layouts for type {name}")));
        }
    }
    into.layouts.structs.extend(interface.layouts.structs);
    into.layouts.enums.extend(interface.layouts.enums);
    into.layouts.private.extend(interface.layouts.private);
    into.layouts.derives.extend(interface.layouts.derives);
    Ok(())
}

#[cfg(target_os = "linux")]
fn module_exports(module: &LoweredModule) -> io::Result<PublicInterface> {
    let mut exports = PublicInterface::default();
    for name in &module.exports {
        let signature = module
            .program
            .functions
            .get(name)
            .ok_or_else(|| llvm_invalid(format!("missing exported definition of {name}")))?
            .signature();
        for ty in signature.types() {
            exports
                .layouts
                .include(ty, &module.program.layouts)
                .map_err(llvm_invalid)?;
        }
        exports.functions.insert(name.clone(), signature);
    }
    Ok(exports)
}

#[cfg(target_os = "linux")]
fn module_imports(module: &LoweredModule) -> PublicInterface {
    PublicInterface {
        functions: module.imports.clone(),
        layouts: module.program.layouts.clone(),
        ..PublicInterface::default()
    }
}

#[cfg(target_os = "linux")]
fn symbol_layouts(signature: &FnSignature, available: &TypeLayouts) -> io::Result<TypeLayouts> {
    let mut needed = TypeLayouts::default();
    for ty in signature.types() {
        needed.include(ty, available).map_err(llvm_invalid)?;
    }
    Ok(needed)
}

#[cfg(target_os = "linux")]
fn checked_llvm_imports(
    imports: &PublicInterface,
    exports: &PublicInterface,
) -> io::Result<Vec<u8>> {
    let mut checked = PublicInterface::default();
    for (name, declared) in &imports.functions {
        let actual = exports
            .functions
            .get(name)
            .ok_or_else(|| llvm_invalid(format!("no definition for imported symbol {name}")))?;
        if declared != actual
            || symbol_layouts(declared, &imports.layouts)?
                != symbol_layouts(actual, &exports.layouts)?
        {
            return Err(llvm_invalid(format!("signature mismatch for {name}: declared {declared:?}, defined {actual:?} (including type layouts)")));
        }
        checked.functions.insert(name.clone(), actual.clone());
        for ty in actual.types() {
            checked
                .layouts
                .include(ty, &exports.layouts)
                .map_err(llvm_invalid)?;
        }
    }
    Ok(serde_json::to_vec(&checked)?)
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
