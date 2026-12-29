//! Host Rust library-and-binary graph from Cargo resolution. This adapter
//! performs Rust codegen at opt level zero and replays rustc's native link
//! recipe against current CAS artifacts. Build scripts and proc macros need
//! a Cargo execution boundary of their own and are rejected.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

use cargo_metadata::{DependencyKind, Metadata, MetadataCommand, Package, PackageId, Target};
use laminaria_ir::invalidation::DirtyReason;
use sha2::{Digest, Sha256};

use super::projection::project;
use super::{
    add_field, run_command, BuildResult, Fingerprint, LlvmHandoff, NativeBackend, RustUnit, Scratch,
};

/// A Linux Cargo handoff session with a single CAS and fixed host toolchain.
/// The selected binary and its normal Rust dependencies are resolved by Cargo.
pub struct CargoHandoff {
    graph: LlvmHandoff<CargoBackend>,
    host: String,
    cfg: BTreeSet<String>,
}

impl CargoHandoff {
    pub fn new(cas: PathBuf, scratch: PathBuf) -> io::Result<Self> {
        let scratch = fs::canonicalize({
            fs::create_dir_all(&scratch)?;
            scratch
        })?;
        fs::create_dir_all(&cas)?;
        let cas = cas.canonicalize()?;
        let version = rustc_stdout(&["-vV"])?;
        let host = version
            .lines()
            .find_map(|line| line.strip_prefix("host: "))
            .ok_or_else(|| invalid("rustc did not identify its host"))?
            .to_owned();
        let cfg = rustc_stdout(&["--print=cfg", "-Cpanic=abort"])?
            .lines()
            .map(|line| {
                let meta = syn::parse_str::<syn::Meta>(line)
                    .map_err(|error| invalid(error.to_string()))?;
                Ok(quote::ToTokens::to_token_stream(&meta).to_string())
            })
            .collect::<io::Result<BTreeSet<_>>>()?;
        Ok(Self {
            graph: LlvmHandoff::new(CargoBackend::new(scratch), cas),
            host,
            cfg,
        })
    }

    pub fn build(
        &mut self,
        manifest: &Path,
        package: &str,
        binary: &str,
    ) -> io::Result<BuildResult> {
        let manifest = manifest.canonicalize()?;
        let metadata = MetadataCommand::new()
            .manifest_path(&manifest)
            .current_dir(manifest.parent().unwrap())
            .other_options(vec!["--filter-platform".into(), self.host.clone()])
            .exec()
            .map_err(|error| invalid(error.to_string()))?;
        let targets = resolved_targets(&metadata, package, binary, &self.cfg)?;
        let dependency_names = targets
            .iter()
            .map(|target| {
                target
                    .dependencies
                    .iter()
                    .map(|(_, name)| name.as_str())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let units = targets
            .iter()
            .zip(&dependency_names)
            .map(|(target, dependencies)| RustUnit {
                name: &target.name,
                dependencies,
                interface: &target.interface,
                body: &target.body,
            })
            .collect::<Vec<_>>();

        let backend = &mut self.graph.backend;
        let old_libraries = backend.libraries.clone();
        let old_binary = backend.binary.clone();
        backend.targets = targets
            .iter()
            .map(|unit| (unit.name.clone(), unit.clone()))
            .collect();
        backend.order = targets.iter().map(|target| target.name.clone()).collect();
        backend.binary_rebuilt = false;
        let result = self.graph.build(&units);
        let backend = &mut self.graph.backend;
        if result.is_err() {
            backend.libraries = old_libraries;
            backend.binary = old_binary;
        } else {
            backend
                .libraries
                .retain(|name, _| backend.targets.contains_key(name));
        }
        result
    }

    pub fn evict_stale_cas(&mut self) -> io::Result<Vec<PathBuf>> {
        self.graph.evict_stale_cas()
    }

    /// Effective A6 interface digest, including direct dependency digests.
    pub fn interface_digest(&self, unit: &str) -> Option<[u8; 32]> {
        self.graph.units.get(unit).map(|state| state.interface)
    }
}

fn rustc_stdout(args: &[&str]) -> io::Result<String> {
    let output = Command::new("rustc").args(args).output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    String::from_utf8(output.stdout).map_err(|error| invalid(error.to_string()))
}

pub(super) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

#[derive(Clone)]
struct TargetInput {
    name: String,
    target: Target,
    identity: String,
    env: BTreeMap<String, String>,
    features: Vec<String>,
    dependencies: Vec<(String, String)>,
    interface: Fingerprint,
    body: Fingerprint,
    binary: bool,
}

struct Resolver<'a> {
    metadata: &'a Metadata,
    cfg: &'a BTreeSet<String>,
    root: &'a PackageId,
    ordered: Vec<TargetInput>,
    visited: BTreeMap<&'a PackageId, String>,
    active: BTreeSet<&'a PackageId>,
}

fn resolved_targets(
    metadata: &Metadata,
    package: &str,
    binary: &str,
    cfg: &BTreeSet<String>,
) -> io::Result<Vec<TargetInput>> {
    let root = metadata
        .workspace_packages()
        .into_iter()
        .find(|candidate| candidate.name == package)
        .ok_or_else(|| invalid(format!("workspace package {package} not found")))?;
    let bin = root
        .targets
        .iter()
        .find(|target| target.name == binary && target.kind.iter().any(|kind| kind == "bin"))
        .ok_or_else(|| invalid(format!("binary {binary} not found in {package}")))?;
    let mut resolver = Resolver {
        metadata,
        cfg,
        root: &root.id,
        ordered: Vec::new(),
        visited: BTreeMap::new(),
        active: BTreeSet::new(),
    };
    let mut dependencies = resolver.dependencies(&root.id)?;
    let library = root.targets.iter().find(|target| is_library(target));
    if let Some(library) = library {
        let name = resolver.library(&root.id)?;
        dependencies.push((crate_name(library), name));
    }
    let name = if library.is_some() {
        format!("{package} [bin {binary}]")
    } else {
        package.into()
    };
    let app = resolver.input(root, bin, name, dependencies, true)?;
    resolver.ordered.push(app);
    Ok(resolver.ordered)
}

fn is_library(target: &Target) -> bool {
    target
        .crate_types
        .iter()
        .any(|kind| kind == "lib" || kind == "rlib")
}

fn crate_name(target: &Target) -> String {
    target.name.replace('-', "_")
}

impl<'a> Resolver<'a> {
    fn dependencies(&mut self, package: &PackageId) -> io::Result<Vec<(String, String)>> {
        let node = self
            .metadata
            .resolve
            .as_ref()
            .and_then(|resolve| resolve.nodes.iter().find(|node| &node.id == package))
            .ok_or_else(|| invalid(format!("unresolved package {package}")))?;
        node.deps
            .iter()
            .filter(|dep| {
                dep.dep_kinds
                    .iter()
                    .any(|kind| kind.kind == DependencyKind::Normal)
            })
            .map(|dep| Ok((dep.name.replace('-', "_"), self.library(&dep.pkg)?)))
            .collect()
    }

    fn library(&mut self, id: &'a PackageId) -> io::Result<String> {
        if let Some(name) = self.visited.get(id) {
            return Ok(name.clone());
        }
        if !self.active.insert(id) {
            return Err(invalid(format!("cyclic Cargo library dependency at {id}")));
        }
        let package = &self.metadata[id];
        let lib = package
            .targets
            .iter()
            .find(|target| is_library(target))
            .ok_or_else(|| invalid(format!("{id} has no supported Rust library target")))?;
        let dependencies = self.dependencies(id)?;
        let name = if id != self.root
            && self
                .metadata
                .packages
                .iter()
                .filter(|candidate| candidate.name == package.name)
                .count()
                > 1
        {
            id.to_string()
        } else {
            package.name.clone()
        };
        self.ordered
            .push(self.input(package, lib, name.clone(), dependencies, false)?);
        self.active.remove(id);
        self.visited.insert(id, name.clone());
        Ok(name)
    }

    fn input(
        &self,
        package: &Package,
        target: &Target,
        name: String,
        dependencies: Vec<(String, String)>,
        binary: bool,
    ) -> io::Result<TargetInput> {
        if package.targets.iter().any(|target| {
            target
                .kind
                .iter()
                .any(|kind| kind == "custom-build" || kind == "proc-macro")
        }) {
            return Err(invalid(format!(
                "{} requires a build script or procedural macro",
                package.id
            )));
        }
        let node = self
            .metadata
            .resolve
            .as_ref()
            .and_then(|resolve| resolve.nodes.iter().find(|node| node.id == package.id))
            .ok_or_else(|| invalid(format!("unresolved package {}", package.id)))?;
        let features = node.features.clone();
        if target
            .required_features
            .iter()
            .any(|name| !features.contains(name))
        {
            return Err(invalid(format!(
                "{} requires additional Cargo features",
                target.name
            )));
        }
        let mut cfg = self.cfg.clone();
        cfg.extend(
            features
                .iter()
                .map(|feature| format!("feature = {feature:?}")),
        );
        let (projection, body) = project(target.src_path.as_std_path(), &cfg)?;
        let mut identity = Sha256::new();
        add_field(&mut identity, package.id.repr.as_bytes());
        add_field(&mut identity, target.name.as_bytes());
        add_field(&mut identity, if binary { b"bin" } else { b"lib" });
        let identity = format!("{:x}", identity.finalize());
        let env = package_env(package, target, binary);
        let mut interface = Sha256::new();
        add_field(&mut interface, &projection);
        add_field(&mut interface, identity.as_bytes());
        add_field(&mut interface, &fs::read(&package.manifest_path)?);
        for feature in &features {
            add_field(&mut interface, feature.as_bytes());
        }
        for (alias, dependency) in &dependencies {
            add_field(&mut interface, alias.as_bytes());
            add_field(&mut interface, dependency.as_bytes());
        }
        Ok(TargetInput {
            name,
            target: target.clone(),
            identity,
            env,
            features,
            dependencies,
            interface: interface.finalize().into(),
            body,
            binary,
        })
    }
}

fn package_env(package: &Package, target: &Target, binary: bool) -> BTreeMap<String, String> {
    let mut vars = [
        (
            "CARGO_MANIFEST_DIR",
            package.manifest_path.parent().unwrap().to_string(),
        ),
        ("CARGO_MANIFEST_PATH", package.manifest_path.to_string()),
        ("CARGO_PKG_NAME", package.name.clone()),
        ("CARGO_PKG_VERSION", package.version.to_string()),
        ("CARGO_PKG_VERSION_MAJOR", package.version.major.to_string()),
        ("CARGO_PKG_VERSION_MINOR", package.version.minor.to_string()),
        ("CARGO_PKG_VERSION_PATCH", package.version.patch.to_string()),
        ("CARGO_PKG_VERSION_PRE", package.version.pre.to_string()),
        ("CARGO_PKG_AUTHORS", package.authors.join(":")),
        (
            "CARGO_PKG_DESCRIPTION",
            package.description.clone().unwrap_or_default(),
        ),
        (
            "CARGO_PKG_HOMEPAGE",
            package.homepage.clone().unwrap_or_default(),
        ),
        (
            "CARGO_PKG_REPOSITORY",
            package.repository.clone().unwrap_or_default(),
        ),
        (
            "CARGO_PKG_LICENSE",
            package.license.clone().unwrap_or_default(),
        ),
        (
            "CARGO_PKG_LICENSE_FILE",
            package
                .license_file
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
        ),
        (
            "CARGO_PKG_README",
            package
                .readme
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
        ),
        (
            "CARGO_PKG_RUST_VERSION",
            package
                .rust_version
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
        ),
        ("CARGO_CRATE_NAME", crate_name(target)),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value))
    .collect::<BTreeMap<_, _>>();
    if binary {
        vars.insert("CARGO_BIN_NAME".into(), target.name.clone());
    }
    vars
}

struct Library {
    _scratch: Scratch,
    metadata: PathBuf,
}

struct Binary {
    scratch: Scratch,
    args: Vec<OsString>,
    main_object: usize,
    output: usize,
}

struct CargoBackend {
    scratch: PathBuf,
    targets: BTreeMap<String, TargetInput>,
    order: Vec<String>,
    libraries: BTreeMap<String, Rc<Library>>,
    binary: Option<Rc<Binary>>,
    binary_rebuilt: bool,
}

impl CargoBackend {
    fn new(scratch: PathBuf) -> Self {
        Self {
            scratch,
            targets: BTreeMap::new(),
            order: Vec::new(),
            libraries: BTreeMap::new(),
            binary: None,
            binary_rebuilt: false,
        }
    }

    fn compile_target(
        &mut self,
        unit: &RustUnit<'_>,
        preserve_metadata: bool,
    ) -> io::Result<Vec<u8>> {
        let target = &self.targets[unit.name];
        let scratch = Scratch::new(&self.scratch)?;
        let name = crate_name(&target.target);
        let mut command = Command::new("rustc");
        // Keep implicit cross-crate sharing and non-annotated cross-crate
        // inlining out of the native ABI. Explicit A7 handoffs are independent.
        command
            .current_dir(&scratch.0)
            .envs(&target.env)
            .env("RUSTC_BOOTSTRAP", &name)
            .args([
                "-Zshare-generics=no",
                "-Zcross-crate-inline-threshold=0",
                "-Copt-level=0",
                "-Ccodegen-units=1",
                "-Cpanic=abort",
                "-Csymbol-mangling-version=v0",
            ])
            .arg(format!("-Cmetadata={}", target.identity))
            .arg(format!("-Cextra-filename=-{}", target.identity))
            .arg(format!("--edition={}", target.target.edition))
            .args(["--crate-name", &name]);
        for feature in &target.features {
            command.arg("--cfg").arg(format!("feature={feature:?}"));
        }
        // rustc resolves indirect crate metadata by filename in -Ldependency.
        // Only libraries in this target's closure may be visible to rustc.
        let mut dependencies = BTreeSet::new();
        self.collect_dependencies(target, &mut dependencies);
        for dependency in dependencies {
            let directory = self.libraries[dependency].metadata.parent().unwrap();
            command.arg(format!("-Ldependency={}", directory.display()));
        }
        for (alias, dependency) in &target.dependencies {
            command.arg("--extern").arg(format!(
                "{alias}={}",
                self.libraries[dependency].metadata.display()
            ));
        }
        command.arg(&target.target.src_path);

        if target.binary {
            let (binary, object) = capture_binary(command, scratch)?;
            self.binary = Some(Rc::new(binary));
            self.binary_rebuilt = true;
            return Ok(object);
        }

        let metadata = scratch
            .0
            .join(format!("lib{name}-{}.rlib", target.identity));
        run_command(
            command
                .args(["--crate-type=rlib", "--emit=link"])
                .arg("-o")
                .arg(&metadata),
        )?;
        let archive = fs::read(&metadata)?;
        if !preserve_metadata || !self.libraries.contains_key(unit.name) {
            // The original metadata stays available for downstream rustc
            // invocations. Keep the native members only in the CAS.
            remove_native_members(&metadata)?;
            self.libraries.insert(
                unit.name.to_owned(),
                Rc::new(Library {
                    _scratch: scratch,
                    metadata,
                }),
            );
        }
        Ok(archive)
    }

    fn collect_dependencies<'a>(
        &'a self,
        target: &'a TargetInput,
        dependencies: &mut BTreeSet<&'a str>,
    ) {
        for (_, dependency) in &target.dependencies {
            if dependencies.insert(dependency) {
                self.collect_dependencies(&self.targets[dependency], dependencies);
            }
        }
    }
}

impl NativeBackend for CargoBackend {
    fn compile(&mut self, unit: &RustUnit<'_>, _: &[&[u8]]) -> io::Result<Vec<u8>> {
        self.compile_target(unit, false)
    }

    fn compile_dirty(
        &mut self,
        unit: &RustUnit<'_>,
        _: &[&[u8]],
        reason: &DirtyReason,
    ) -> io::Result<Vec<u8>> {
        self.compile_target(
            unit,
            matches!(reason, DirtyReason::BodyOnly | DirtyReason::ArtifactMissing),
        )
    }

    fn link_inputs_changed(&self) -> bool {
        self.binary_rebuilt
    }

    fn link(&mut self, objects: &[PathBuf]) -> io::Result<Vec<u8>> {
        let binary = self
            .binary
            .as_ref()
            .ok_or_else(|| invalid("missing rustc linker recipe"))?;
        let output = Scratch::new(&self.scratch)?;
        let executable = output.0.join("linked");
        let mut args = binary.args.clone();
        args[binary.main_object] = objects
            .last()
            .ok_or_else(|| invalid("missing binary object"))?
            .as_os_str()
            .to_owned();
        args[binary.output] = executable.as_os_str().to_owned();
        let replacements = self
            .order
            .iter()
            .zip(objects)
            .filter_map(|(name, archive)| {
                self.libraries
                    .get(name)
                    .map(|library| (library.metadata.as_os_str(), archive.as_os_str()))
            })
            .collect::<BTreeMap<_, _>>();
        for arg in &mut args {
            if let Some(current) = replacements.get(arg.as_os_str()) {
                *arg = (*current).to_owned();
            }
        }
        run_command(Command::new("cc").current_dir(&binary.scratch.0).args(args))?;
        fs::read(executable)
    }
}

fn remove_native_members(archive: &Path) -> io::Result<()> {
    let output = Command::new("ar").arg("t").arg(archive).output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    let members = output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>();
    if !members.contains(&b"lib.rmeta".as_slice()) {
        return Err(invalid("rustc archive has no lib.rmeta member"));
    }
    let native = members
        .into_iter()
        .filter(|name| *name != b"lib.rmeta")
        .map(OsStr::from_bytes);
    run_command(Command::new("ar").arg("d").arg(archive).args(native))
}

/// rustc is the authority for linker argument ordering, startup files, and
/// sysroot libraries. Copy transient objects while rustc still owns them.
const CAPTURE_LINKER: &str = r#"#!/bin/sh
set -eu
index=0
for arg do
    case "$arg" in
        @*) echo "response files are unsupported by the LAMINARIA link capture" >&2; exit 1 ;;
        *.o)
            if [ -f "$arg" ]; then
                cp -- "$arg" "input-$index.o"
            fi
            ;;
    esac
    printf '%s\000' "$arg"
    index=$((index + 1))
done > linker.args
"#;

fn capture_binary(mut command: Command, scratch: Scratch) -> io::Result<(Binary, Vec<u8>)> {
    let capture = scratch.0.join("capture-linker");
    fs::write(&capture, CAPTURE_LINKER)?;
    fs::set_permissions(&capture, fs::Permissions::from_mode(0o700))?;
    run_command(
        command
            .args(["--crate-type=bin", "--emit=link", "-Clinker-flavor=gcc"])
            .arg(format!("-Clinker={}", capture.display()))
            .arg("-o")
            .arg(scratch.0.join("unused")),
    )?;
    let capture = fs::read(scratch.0.join("linker.args"))?;
    let mut args = capture
        .strip_suffix(&[0])
        .ok_or_else(|| invalid("truncated rustc linker recipe"))?
        .split(|byte| *byte == 0)
        .map(OsStr::from_bytes)
        .map(OsStr::to_os_string)
        .collect::<Vec<_>>();
    let output = args
        .iter()
        .position(|arg| arg == "-o")
        .filter(|index| index + 1 < args.len())
        .ok_or_else(|| invalid("rustc linker recipe has no output"))?
        + 1;
    let mut main_object = None;
    for (index, arg) in args.iter_mut().enumerate() {
        let path = scratch.0.join(format!("input-{index}.o"));
        if path.is_file() {
            if arg.as_bytes().ends_with(b"-cgu.0.rcgu.o") {
                main_object = Some(index);
            }
            *arg = path.into_os_string();
        }
    }
    let main_object =
        main_object.ok_or_else(|| invalid("rustc linker recipe has no primary codegen object"))?;
    let object = fs::read(&args[main_object])?;
    fs::remove_file(&args[main_object])?;
    Ok((
        Binary {
            scratch,
            args,
            main_object,
            output,
        },
        object,
    ))
}
