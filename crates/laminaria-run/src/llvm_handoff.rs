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

type Fingerprint = [u8; 32];
type InstantiationVersion = (InstantiationKey, Fingerprint);

/// A9 input for one concrete instantiation. The source includes all codegen
/// inputs and exports the A11 symbol referenced by the prepared callers.
pub struct PreparedInstantiation<'a> {
    pub key: &'a InstantiationKey,
    pub body: &'a [u8],
}

#[derive(Clone, Debug)]
pub struct InstantiationArtifacts {
    pub bitcode: PathBuf,
    pub object: PathBuf,
}

#[derive(Clone)]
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
    pub llvm_invocations: usize,
    pub instantiations: BTreeMap<InstantiationKey, InstantiationArtifacts>,
}

pub struct LlvmHandoff<B> {
    backend: B,
    cas: PathBuf,
    units: BTreeMap<String, UnitState>,
    linked: Option<(Vec<PathBuf>, PathBuf)>,
    cas_entries: BTreeSet<PathBuf>,
    instantiations: BTreeMap<InstantiationVersion, InstantiationArtifacts>,
    live_instantiations: BTreeMap<InstantiationKey, InstantiationArtifacts>,
}

impl<B: NativeBackend> LlvmHandoff<B> {
    pub fn new(backend: B, cas: PathBuf) -> Self {
        Self {
            backend,
            cas,
            units: BTreeMap::new(),
            linked: None,
            cas_entries: BTreeSet::new(),
            instantiations: BTreeMap::new(),
            live_instantiations: BTreeMap::new(),
        }
    }

    /// Entries referenced by the last successfully linked graph.
    pub fn live_cas_entries(&self) -> BTreeSet<PathBuf> {
        self.units
            .values()
            .map(|unit| unit.object.clone())
            .chain(
                self.live_instantiations
                    .values()
                    .flat_map(|artifacts| [artifacts.bitcode.clone(), artifacts.object.clone()]),
            )
            .chain(self.linked.iter().map(|(_, executable)| executable.clone()))
            .collect()
    }

    /// Remove stale entries known to this session. The caller must reserve
    /// this CAS directory for this handoff while using eviction.
    pub fn evict_stale_cas(&mut self) -> io::Result<Vec<PathBuf>> {
        let live = self.live_cas_entries();
        let stale = self
            .cas_entries
            .difference(&live)
            .cloned()
            .collect::<Vec<_>>();
        let mut removed = Vec::new();
        for path in stale {
            match fs::remove_file(&path) {
                Ok(()) => removed.push(path.clone()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
            self.cas_entries.remove(&path);
            self.instantiations
                .retain(|_, artifacts| artifacts.bitcode != path && artifacts.object != path);
        }
        Ok(removed)
    }

    fn publish(&mut self, bytes: &[u8], executable: bool) -> io::Result<PathBuf> {
        let path = publish(&self.cas, bytes, executable)?;
        self.cas_entries.insert(path.clone());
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
        let mut llvm_invocations = 0;
        let mut live_instantiations = BTreeMap::new();
        while let Some(request) = worklist.pop_pending() {
            let body = sources[&request.key];
            let version = (request.key.clone(), Sha256::digest(body).into());
            let artifacts = match self.instantiations.get(&version) {
                Some(artifacts) if artifacts.bitcode.is_file() && artifacts.object.is_file() => {
                    artifacts.clone()
                }
                _ => {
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
                    self.instantiations.insert(version, artifacts.clone());
                    artifacts
                }
            };
            worklist.mark_visited(&request.key);
            live_instantiations.insert(request.key, artifacts);
        }

        // Commit the new graph state only after A12 succeeds.
        let mut next: BTreeMap<String, UnitState> = BTreeMap::new();
        let mut rebuilt = Vec::new();
        let mut objects = Vec::new();
        for unit in units {
            let body = Sha256::digest(unit.body).into();
            let mut interface = Sha256::new();
            add_field(&mut interface, unit.interface);
            for name in unit.dependencies {
                add_field(&mut interface, name.as_bytes());
                add_field(&mut interface, &next[*name].interface);
            }
            let interface = interface.finalize().into();
            let reason = match self.units.get(unit.name) {
                None => Some(DirtyReason::NewUnit),
                Some(previous) if previous.interface != interface => {
                    Some(DirtyReason::InterfaceChanged)
                }
                Some(previous) if previous.body != body => Some(DirtyReason::BodyOnly),
                Some(previous) if !previous.object.is_file() => Some(DirtyReason::ArtifactMissing),
                Some(_) => None,
            };
            let object = if let Some(reason) = reason {
                let dependencies = unit
                    .dependencies
                    .iter()
                    .map(|name| units[positions[name]].interface)
                    .collect::<Vec<_>>();
                let bytes = self.backend.compile_dirty(unit, &dependencies, &reason)?;
                rebuilt.push((unit.name.to_owned(), reason));
                self.publish(&bytes, false)?
            } else {
                self.units[unit.name].object.clone()
            };
            objects.push(object.clone());
            next.insert(
                unit.name.to_owned(),
                UnitState {
                    interface,
                    body,
                    object,
                },
            );
        }
        objects.extend(
            live_instantiations
                .values()
                .map(|artifacts| artifacts.object.clone()),
        );

        let (executable, relinked) = match &self.linked {
            Some((previous, output))
                if *previous == objects
                    && output.is_file()
                    && !self.backend.link_inputs_changed() =>
            {
                (output.clone(), false)
            }
            _ => {
                let bytes = self.backend.link(&objects)?;
                (self.publish(&bytes, true)?, true)
            }
        };
        self.linked = Some((objects, executable.clone()));
        self.units = next;
        self.live_instantiations = live_instantiations.clone();
        Ok(BuildResult {
            rebuilt,
            executable,
            relinked,
            llvm_invocations,
            instantiations: live_instantiations,
        })
    }
}

fn add_field(digest: &mut Sha256, bytes: &[u8]) {
    digest.update((bytes.len() as u64).to_le_bytes());
    digest.update(bytes);
}

/// Stage a complete blob and publish it atomically. A simultaneous publisher
/// of the same digest wins the same path.
fn publish(cas: &Path, bytes: &[u8], executable: bool) -> io::Result<PathBuf> {
    static NONCE: AtomicUsize = AtomicUsize::new(0);
    let mut identity = Sha256::new();
    identity.update([u8::from(executable)]);
    identity.update(bytes);
    let path = cas.join(format!("{:x}", identity.finalize()));
    if path.is_file() {
        return Ok(path);
    }
    fs::create_dir_all(cas)?;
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
        drop(file);
        match fs::hard_link(&staged, &path) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_file() => Ok(()),
            result => result,
        }
    })();
    let cleanup = fs::remove_file(staged);
    result.and(cleanup)?;
    Ok(path)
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
    /// Signatures selected by A7 for the concrete symbols used in this body.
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
