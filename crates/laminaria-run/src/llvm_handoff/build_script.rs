//! Execute host build scripts and project their outputs onto the owning crates.

use super::*;
use laminaria_ir::rust_frontend::{
    lower_rust_crates_configured, RustConfiguration, RustCrateSource, RustDeriveCrate,
};
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::process::Command;

const SCRIPT_UNIT: &str = "[build-script]";

#[derive(Default, Serialize, Deserialize)]
struct Directives {
    cfg: Vec<String>,
    check_cfg: Vec<String>,
    env: BTreeMap<String, String>,
    paths: BTreeSet<PathBuf>,
    variables: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    link: Vec<String>,
}

impl Directives {
    fn read(stdout: &str) -> io::Result<Self> {
        let mut result = Self::default();
        for line in stdout.lines() {
            let Some((name, value)) = line
                .strip_prefix("cargo::")
                .or_else(|| line.strip_prefix("cargo:"))
                .and_then(|line| line.split_once('='))
            else {
                continue;
            };
            match name {
                "rustc-cfg" => result.cfg.push(value.to_owned()),
                "rustc-check-cfg" => result.check_cfg.push(value.to_owned()),
                "rustc-env" => {
                    let (key, value) = value.split_once('=').ok_or_else(|| {
                        llvm_invalid(format!("expected rustc-env=KEY=VALUE, found '{line}'"))
                    })?;
                    validate_env_key(key, line)?;
                    result.env.insert(key.to_owned(), value.to_owned());
                }
                "rerun-if-changed" => {
                    if value.is_empty() || value.contains('\0') {
                        return Err(llvm_invalid(format!("invalid path in '{line}'")));
                    }
                    result.paths.insert(PathBuf::from(value));
                }
                "rerun-if-env-changed" => {
                    validate_env_key(value, line)?;
                    result.variables.insert(value.to_owned());
                }
                _ if name.starts_with("rustc-link-") || name == "rustc-flags" => {
                    result.link.push(line.into());
                }
                _ => (),
            }
        }
        Ok(result)
    }
}

fn validate_env_key(key: &str, line: &str) -> io::Result<()> {
    if key.is_empty() || key.contains(['\0', '=']) {
        return Err(llvm_invalid(format!("invalid environment key in '{line}'")));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct ScriptReceipt {
    /// The compiled closure and its fixed build environment.
    input: Fingerprint,
    watched: Fingerprint,
    output: Fingerprint,
    directives: Directives,
}

impl ScriptReceipt {
    fn load(path: &Path) -> Option<Self> {
        let envelope = serde_json::from_slice::<StateEnvelope>(&fs::read(path).ok()?).ok()?;
        let checksum = Sha256::digest(serde_json::to_vec(&envelope.payload).ok()?);
        if Fingerprint::from(checksum) != envelope.checksum {
            return None;
        }
        serde_json::from_value(envelope.payload).ok()
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        let payload = serde_json::to_value(self)?;
        let envelope = StateEnvelope {
            checksum: Sha256::digest(serde_json::to_vec(&payload)?).into(),
            payload,
        };
        atomic_write(
            path.parent().unwrap(),
            path,
            &serde_json::to_vec(&envelope)?,
            false,
        )
    }
}

struct ScriptOutput {
    out_dir: PathBuf,
    receipt: ScriptReceipt,
}

impl ScriptOutput {
    fn apply(&self, configuration: &mut RustConfiguration) {
        configuration.environment.insert(
            "OUT_DIR".into(),
            self.out_dir.to_string_lossy().into_owned(),
        );
        configuration
            .environment
            .extend(self.receipt.directives.env.clone());
        configuration
            .custom_cfg
            .clone_from(&self.receipt.directives.cfg);
        configuration
            .check_cfg
            .clone_from(&self.receipt.directives.check_cfg);
    }
}

#[derive(Default)]
struct ScriptWork {
    executions: usize,
    compilations: usize,
}

pub(super) struct PreparedWorkspace<'a> {
    sources: Vec<Source<'a>>,
    pub(super) graph: LoweredRustGraph,
    work: ScriptWork,
}

struct Source<'a> {
    name: &'a str,
    path: &'a Path,
    aliases: BTreeMap<String, String>,
    entry_point: bool,
    config: RustConfiguration,
    generated: Option<Fingerprint>,
}

impl<'a> Source<'a> {
    fn new(
        unit: &'a RustWorkspaceCrate,
        output: Option<&ScriptOutput>,
        target: &str,
        native: &BTreeMap<&str, Option<RustDeriveCrate>>,
    ) -> Self {
        let mut config = RustConfiguration::for_target(target);
        config.edition.clone_from(&unit.edition);
        config.features.clone_from(&unit.features);
        config.environment = package_environment(unit);
        config.derive_dependencies = derive_dependencies(&unit.dependencies, native);
        if let Some(output) = output {
            output.apply(&mut config);
        }
        Self {
            name: &unit.name,
            path: &unit.root,
            aliases: unit
                .dependencies
                .iter()
                .filter(|(_, owner)| !native.contains_key(owner.as_str()))
                .map(|(alias, owner)| (alias.clone(), owner.clone()))
                .collect(),
            entry_point: unit.entry_point,
            config,
            generated: output.map(|output| output.receipt.output),
        }
    }
}

fn derive_dependencies(
    dependencies: &BTreeMap<String, String>,
    native: &BTreeMap<&str, Option<RustDeriveCrate>>,
) -> BTreeMap<String, (String, RustDeriveCrate)> {
    dependencies
        .iter()
        .filter_map(|(alias, owner)| {
            let kind = native.get(owner.as_str()).copied().flatten()?;
            Some((alias.clone(), (owner.clone(), kind)))
        })
        .collect()
}

fn lower(sources: &[Source<'_>], target: &str) -> io::Result<LoweredRustGraph> {
    let aliases = sources
        .iter()
        .map(|source| {
            source
                .aliases
                .iter()
                .map(|(alias, owner)| (alias.as_str(), owner.as_str()))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let sources = sources
        .iter()
        .zip(&aliases)
        .map(|(source, dependencies)| {
            (
                RustCrateSource {
                    name: source.name,
                    root: source.path,
                    dependencies,
                    entry_point: source.entry_point,
                },
                source.config.clone(),
            )
        })
        .collect::<Vec<_>>();
    lower_rust_crates_configured(&sources, target).map_err(llvm_diagnostics)
}

fn compile(
    handoff: &mut LlvmHandoff<LlvmIrBackend>,
    sources: &[Source<'_>],
    graph: LoweredRustGraph,
    is_script: bool,
) -> io::Result<BuildResult> {
    let dependencies = sources
        .iter()
        .map(|source| {
            source
                .aliases
                .values()
                .map(String::as_str)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let active = sources
        .iter()
        .map(|source| (source.name, &source.config.features))
        .collect();
    let inputs = sources
        .iter()
        .zip(&graph.units)
        .filter_map(|(source, (_, module))| {
            if is_script {
                let mut digest = Sha256::new();
                for (path, hash) in &module.source_files {
                    add_field(&mut digest, path.as_os_str().as_encoded_bytes());
                    add_field(&mut digest, hash);
                }
                if let Some(output) = source.generated {
                    add_field(&mut digest, &output);
                }
                Some((source.name, digest.finalize().into()))
            } else {
                source.generated.map(|output| (source.name, output))
            }
        })
        .collect();
    handoff.build_lowered_graph(
        graph,
        sources
            .iter()
            .zip(&dependencies)
            .map(|(source, deps)| (source.name, deps.as_slice())),
        &active,
        &inputs,
    )
}

/// Select units in dependency order. Native expansions terminate executable
/// dependencies, so their helper crates do not enter the build closure.
fn closure<'a>(
    crates: &'a [RustWorkspaceCrate],
    roots: impl Iterator<Item = &'a String>,
    include_build: bool,
) -> impl Iterator<Item = &'a RustWorkspaceCrate> {
    let mut wanted: BTreeSet<_> = roots.map(String::as_str).collect();
    let mut selected = Vec::new();
    for unit in crates.iter().rev() {
        if wanted.contains(unit.name.as_str())
            && unit.proc_macro_boundary != RustProcMacroBoundary::Native
        {
            wanted.extend(unit.dependencies.values().map(String::as_str));
            if include_build && unit.build_script.is_some() {
                wanted.extend(unit.build_dependencies.values().map(String::as_str));
            }
            selected.push(unit);
        }
    }
    selected.into_iter().rev()
}

impl LlvmHandoff<LlvmIrBackend> {
    pub(super) fn build_resolved_workspace(
        &mut self,
        crates: &[RustWorkspaceCrate],
    ) -> io::Result<BuildResult> {
        let PreparedWorkspace {
            sources,
            graph,
            work,
        } = self.prepare_workspace(crates, None)?;
        let mut result = compile(self, &sources, graph, false)?;
        result.build_script_executions = work.executions;
        result.build_script_compilations = work.compilations;
        Ok(result)
    }

    pub(super) fn prepare_workspace<'a>(
        &self,
        crates: &'a [RustWorkspaceCrate],
        item_path: Option<&items::ItemHandoff>,
    ) -> io::Result<PreparedWorkspace<'a>> {
        for unit in crates {
            if unit.proc_macro_boundary == RustProcMacroBoundary::Unsupported {
                let reason = RustDeriveCrate::for_package_name(&unit.package_name)
                    .filter(|provider| provider.version() != unit.package_version)
                    .map_or_else(
                        || "proc-macro target is unsupported".into(),
                        |provider| {
                            format!(
                                "proc-macro version mismatch for {}: resolved {}, supported {}",
                                unit.package_name,
                                unit.package_version,
                                provider.version(),
                            )
                        },
                    );
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!(
                        "{}: crate '{}': {reason}",
                        unit.manifest.display(),
                        unit.name
                    ),
                ));
            }
        }
        let target = format!("{}-unknown-linux-gnu", std::env::consts::ARCH);
        let native = crates
            .iter()
            .filter(|unit| unit.proc_macro_boundary == RustProcMacroBoundary::Native)
            .map(|unit| (unit.name.as_str(), unit.derive_provider()))
            .collect();
        let mut outputs = BTreeMap::new();
        let mut work = ScriptWork::default();
        let entry_point = crates
            .last()
            .expect("resolver supplies the selected binary");
        for unit in closure(crates, std::iter::once(&entry_point.name), true) {
            if let Some(script) = &unit.build_script {
                if !outputs.contains_key(&unit.manifest) {
                    let libs = closure(crates, unit.build_dependencies.values(), false)
                        .map(|lib| Source::new(lib, outputs.get(&lib.manifest), &target, &native))
                        .collect();
                    let output = self.run_build_script(
                        unit, script, libs, &target, &native, &mut work, item_path,
                    )?;
                    if item_path.is_some() && !output.receipt.directives.link.is_empty() {
                        return Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            format!(
                                "{}: unsupported item link input: {}",
                                unit.package_name,
                                output.receipt.directives.link.join(", ")
                            ),
                        ));
                    }
                    outputs.insert(unit.manifest.clone(), output);
                }
            }
        }
        let sources = closure(crates, std::iter::once(&entry_point.name), false)
            .map(|unit| Source::new(unit, outputs.get(&unit.manifest), &target, &native))
            .collect::<Vec<_>>();
        let graph = lower(&sources, &target)?;
        Ok(PreparedWorkspace {
            sources,
            graph,
            work,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn run_build_script<'a>(
        &self,
        unit: &'a RustWorkspaceCrate,
        script: &'a Path,
        mut sources: Vec<Source<'a>>,
        target: &str,
        native: &BTreeMap<&str, Option<RustDeriveCrate>>,
        work: &mut ScriptWork,
        item_path: Option<&items::ItemHandoff>,
    ) -> io::Result<ScriptOutput> {
        let manifest_dir = unit.manifest.parent().unwrap();
        fs::create_dir_all(&self.cas)?;
        let cas = self.cas.canonicalize()?;
        let package_key = Sha256::digest(unit.manifest.as_os_str().as_encoded_bytes());
        let cache = cas.join("build-scripts").join(format!("{package_key:x}"));
        let out_dir = cache.join("out");
        let receipt_path = cache.join("receipt.json");

        let fixed = script_environment(unit, &out_dir, target);
        let mut config = RustConfiguration::for_target(target);
        config.features.clone_from(&unit.features);
        config.environment.clone_from(&fixed);
        config.derive_dependencies = derive_dependencies(&unit.build_dependencies, native);
        sources.push(Source {
            name: SCRIPT_UNIT,
            path: script,
            aliases: unit
                .build_dependencies
                .iter()
                .filter(|(_, owner)| sources.iter().any(|source| source.name == *owner))
                .map(|(alias, owner)| (alias.clone(), owner.clone()))
                .collect(),
            entry_point: true,
            config,
            generated: None,
        });
        let diagnostic = |error: io::Error| {
            io::Error::new(
                error.kind(),
                format!(
                    "{}: build script {}: {error}",
                    unit.package_name,
                    script.display()
                ),
            )
        };
        let graph = lower(&sources, target).map_err(diagnostic)?;

        let mut environment: BTreeMap<OsString, OsString> = std::env::vars_os()
            .filter(|(key, _)| {
                !["CARGO_FEATURE_", "CARGO_PKG_", "CARGO_CFG_"]
                    .iter()
                    .any(|prefix| key.as_encoded_bytes().starts_with(prefix.as_bytes()))
            })
            .collect();
        environment.extend(fixed.iter().map(|(key, value)| (key.into(), value.into())));
        let mut input = Sha256::new();
        add_field(
            &mut input,
            self.fingerprint.as_deref().unwrap_or_default().as_bytes(),
        );
        for (source, (_, module)) in sources.iter().zip(&graph.units) {
            add_field(&mut input, source.name.as_bytes());
            add_field(&mut input, &serde_json::to_vec(&source.aliases)?);
            for (alias, (owner, _)) in &source.config.derive_dependencies {
                add_field(&mut input, alias.as_bytes());
                add_field(&mut input, owner.as_bytes());
            }
            add_field(&mut input, &serde_json::to_vec(&source.config.features)?);
            add_field(&mut input, &serde_json::to_vec(&source.config.environment)?);
            add_field(&mut input, &serde_json::to_vec(&source.generated)?);
            for files in [&module.source_files, &module.included_files] {
                add_field(&mut input, &serde_json::to_vec(files)?);
            }
        }
        let input = input.finalize().into();
        fs::create_dir_all(&self.backend.scratch)?;
        let scratch = self.backend.scratch.canonicalize()?;
        let exclude = |path: &Path| path == cas || path == scratch;
        let watched =
            |directives: &Directives| watch(directives, manifest_dir, &environment, &exclude);

        if let Some(receipt) = ScriptReceipt::load(&receipt_path) {
            if receipt.input == input
                && receipt.watched == watched(&receipt.directives)?
                && out_dir.is_dir()
                && generated_input(&out_dir, &receipt.directives).ok() == Some(receipt.output)
            {
                return Ok(ScriptOutput { out_dir, receipt });
            }
        }

        let executable = if let Some(items) = item_path {
            let native = items.with_cas(&cache.join("native"));
            let build = native.build(&graph.into_items()?).map_err(diagnostic)?;
            work.compilations += usize::from(build.rebuilt.contains_key("main"));
            native.evict_stale()?;
            build.executable
        } else {
            let mut native = LlvmHandoff::new(self.backend.clone(), cache.join("native"));
            let build = compile(&mut native, &sources, graph, true).map_err(diagnostic)?;
            work.compilations += build
                .rebuilt
                .iter()
                .filter(|(name, _)| name == SCRIPT_UNIT)
                .count();
            native.evict_stale_cas()?;
            build.executable
        };

        remove_cache_entry(&receipt_path)?;
        remove_cache_entry(&out_dir)?;
        fs::create_dir_all(&out_dir)?;
        let result = Command::new(executable)
            .current_dir(manifest_dir)
            .env_clear()
            .envs(&environment)
            .output()
            .map_err(diagnostic)?;
        work.executions += 1;
        if !result.status.success() {
            return Err(diagnostic(llvm_invalid(format!(
                "exited with {}\nstdout:\n{}\nstderr:\n{}",
                result.status,
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr),
            ))));
        }
        let stdout = std::str::from_utf8(&result.stdout)
            .map_err(|error| diagnostic(llvm_invalid(format!("stdout is not UTF-8: {error}"))))?;
        let directives = Directives::read(stdout).map_err(diagnostic)?;
        let receipt = ScriptReceipt {
            input,
            watched: watched(&directives)?,
            output: generated_input(&out_dir, &directives)?,
            directives,
        };
        receipt.save(&receipt_path)?;
        Ok(ScriptOutput { out_dir, receipt })
    }
}

fn package_environment(unit: &RustWorkspaceCrate) -> BTreeMap<String, String> {
    let version = semver::Version::parse(&unit.package_version).ok();
    let mut variables = BTreeMap::from([
        (
            "CARGO_MANIFEST_DIR".into(),
            unit.manifest
                .parent()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        ),
        (
            "CARGO_MANIFEST_PATH".into(),
            unit.manifest.to_string_lossy().into_owned(),
        ),
        ("CARGO_PKG_NAME".into(), unit.package_name.clone()),
        ("CARGO_PKG_VERSION".into(), unit.package_version.clone()),
    ]);
    if let Some(version) = version {
        variables.extend([
            ("CARGO_PKG_VERSION_MAJOR".into(), version.major.to_string()),
            ("CARGO_PKG_VERSION_MINOR".into(), version.minor.to_string()),
            ("CARGO_PKG_VERSION_PATCH".into(), version.patch.to_string()),
            ("CARGO_PKG_VERSION_PRE".into(), version.pre.to_string()),
        ]);
    }
    variables
}

fn script_environment(
    unit: &RustWorkspaceCrate,
    out: &Path,
    target: &str,
) -> BTreeMap<String, String> {
    let mut environment = package_environment(unit);
    environment.extend(unit.features.iter().map(|feature| {
        (
            format!("CARGO_FEATURE_{}", feature.to_uppercase().replace('-', "_")),
            "1".to_owned(),
        )
    }));
    environment.extend(
        [
            ("OUT_DIR", out.to_string_lossy().as_ref()),
            ("TARGET", target),
            ("HOST", target),
            ("OPT_LEVEL", "2"),
            ("PROFILE", "release"),
            ("DEBUG", "false"),
            ("NUM_JOBS", "1"),
            (
                "CARGO_CFG_FEATURE",
                unit.features
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(",")
                    .as_str(),
            ),
            ("CARGO_CFG_TARGET_ARCH", std::env::consts::ARCH),
            ("CARGO_CFG_TARGET_OS", "linux"),
            ("CARGO_CFG_TARGET_FAMILY", "unix"),
            ("CARGO_CFG_TARGET_ENV", "gnu"),
            ("CARGO_CFG_TARGET_VENDOR", "unknown"),
            ("CARGO_CFG_TARGET_POINTER_WIDTH", &usize::BITS.to_string()),
            (
                "CARGO_CFG_TARGET_ENDIAN",
                if cfg!(target_endian = "little") {
                    "little"
                } else {
                    "big"
                },
            ),
            ("CARGO_CFG_UNIX", ""),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned())),
    );
    environment
}

fn remove_cache_entry(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn watch(
    directives: &Directives,
    manifest_dir: &Path,
    environment: &BTreeMap<OsString, OsString>,
    exclude: &dyn Fn(&Path) -> bool,
) -> io::Result<Fingerprint> {
    let mut digest = Sha256::new();
    if directives.paths.is_empty() {
        hash_path(manifest_dir, &mut digest, &mut BTreeSet::new(), &|path| {
            exclude(path)
                || path != manifest_dir
                    && ["target", ".git"]
                        .iter()
                        .any(|name| path.file_name() == Some(OsStr::new(name)))
        })?;
    } else {
        for path in &directives.paths {
            hash_path(
                &manifest_dir.join(path),
                &mut digest,
                &mut BTreeSet::new(),
                exclude,
            )?;
        }
    }
    for key in &directives.variables {
        add_field(&mut digest, key.as_bytes());
        match environment.get(OsStr::new(key)) {
            Some(value) => {
                add_field(&mut digest, b"set");
                add_field(&mut digest, value.as_encoded_bytes());
            }
            None => add_field(&mut digest, b"unset"),
        }
    }
    Ok(digest.finalize().into())
}

fn generated_input(path: &Path, directives: &Directives) -> io::Result<Fingerprint> {
    let mut digest = Sha256::new();
    for bytes in [
        serde_json::to_vec(&directives.cfg)?,
        serde_json::to_vec(&directives.check_cfg)?,
        serde_json::to_vec(&directives.env)?,
    ] {
        add_field(&mut digest, &bytes);
    }
    hash_path(path, &mut digest, &mut BTreeSet::new(), &|_| false)?;
    Ok(digest.finalize().into())
}

fn hash_path(
    path: &Path,
    digest: &mut Sha256,
    parents: &mut BTreeSet<PathBuf>,
    exclude: &dyn Fn(&Path) -> bool,
) -> io::Result<()> {
    if exclude(path) {
        return Ok(());
    }
    add_field(digest, path.as_os_str().as_encoded_bytes());
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            add_field(digest, b"missing");
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    if metadata.is_symlink() {
        add_field(digest, b"symlink");
        let link = fs::read_link(path)?;
        add_field(digest, link.as_os_str().as_encoded_bytes());
        let target = fs::metadata(path);
        if target.is_err_and(|error| error.kind() == io::ErrorKind::NotFound) {
            return Ok(());
        }
        return hash_path(&path.canonicalize()?, digest, parents, exclude);
    }
    if metadata.is_dir() {
        add_field(digest, b"directory");
        let canonical = path.canonicalize()?;
        if !parents.insert(canonical.clone()) {
            return Err(llvm_invalid(format!(
                "cyclic build script input at {}",
                path.display()
            )));
        }
        let mut children = fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<io::Result<Vec<_>>>()?;
        children.sort();
        for child in children {
            hash_path(&child, digest, parents, exclude)?;
        }
        parents.remove(&canonical);
        add_field(digest, b"end directory");
    } else if metadata.is_file() {
        add_field(digest, b"file");
        let mut contents = Sha256::new();
        io::copy(&mut fs::File::open(path)?, &mut contents)?;
        add_field(digest, &contents.finalize());
    } else {
        return Err(llvm_invalid(format!(
            "unsupported build script file {}",
            path.display()
        )));
    }
    Ok(())
}
