//! Incremental execution over a dependency-ordered Rust graph with an explicit
//! A6 interface boundary. The producer of each unit supplies the complete
//! downstream-visible projection, including layout, inline and generic MIR,
//! and anything else the backend can consume across that boundary.
//!
//! Backends compile independent objects and link those objects directly. This
//! boundary requires an object ABI that survives body-only edits. The graph
//! does not extract projections from Rust source or reuse rustc crate metadata.
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use laminaria_ir::invalidation::DirtyReason;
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
}

type Fingerprint = [u8; 32];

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
}

pub struct LlvmHandoff<B> {
    backend: B,
    cas: PathBuf,
    units: BTreeMap<String, UnitState>,
    linked: Option<(Vec<PathBuf>, PathBuf)>,
}

impl<B: NativeBackend> LlvmHandoff<B> {
    pub fn new(backend: B, cas: PathBuf) -> Self {
        Self {
            backend,
            cas,
            units: BTreeMap::new(),
            linked: None,
        }
    }

    /// Consumes the requested link closure in dependency order. All graph
    /// references are checked before the backend is invoked.
    pub fn build(&mut self, units: &[RustUnit<'_>]) -> io::Result<BuildResult> {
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
                let bytes = self.backend.compile(unit, &dependencies)?;
                rebuilt.push((unit.name.to_owned(), reason));
                publish(&self.cas, &bytes, false)?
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

        let (executable, relinked) = match &self.linked {
            Some((previous, output)) if *previous == objects && output.is_file() => {
                (output.clone(), false)
            }
            _ => (
                publish(&self.cas, &self.backend.link(&objects)?, true)?,
                true,
            ),
        };
        self.linked = Some((objects, executable.clone()));
        self.units = next;
        Ok(BuildResult {
            rebuilt,
            executable,
            relinked,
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
