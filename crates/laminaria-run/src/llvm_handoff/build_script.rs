//! Execute host build scripts and project their outputs onto the owning crates.

use super::*;
use laminaria_ir::rust_frontend::{
    lower_rust_crates_configured, RustConfiguration, RustCrateSource, RustDeriveCrate,
    RustItemFact, RustItemGraph,
};
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
mod cache;
mod sandbox;

use cache::{observe_execution, watch, Cache, CompilerInputs, Receipt};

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
    fn read(stdout: &str, exports_metadata: bool) -> io::Result<Self> {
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
                "error" => return Err(llvm_invalid(format!("cargo:error={value}"))),
                "metadata" => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "build script metadata requires DEP_* projection",
                    ))
                }
                _ if name.starts_with("rustc-link-") || name == "rustc-flags" => {
                    result.link.push(line.into());
                }
                "warning" => {}
                _ if exports_metadata => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        format!("build script metadata '{name}' requires DEP_* projection"),
                    ));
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ScriptRoot {
    view: PathBuf,
    action: PathBuf,
    tree: PathBuf,
}

struct ScriptOutput {
    root: ScriptRoot,
    receipt: Receipt,
}

impl ScriptOutput {
    fn apply(&self, configuration: &mut RustConfiguration) {
        configuration.environment.insert(
            "OUT_DIR".into(),
            self.root.tree.to_string_lossy().into_owned(),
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
    graph: LoweredRustGraph,
    work: ScriptWork,
    roots: Vec<ScriptRoot>,
}

impl PreparedWorkspace<'_> {
    pub(super) fn into_items(self) -> io::Result<(RustItemGraph, Vec<ScriptRoot>)> {
        Ok((into_items(self.graph, &self.sources)?, self.roots))
    }
}

fn into_items(graph: LoweredRustGraph, sources: &[Source<'_>]) -> io::Result<RustItemGraph> {
    let mut graph = graph.into_items()?;
    for source in sources {
        if let Some(output) = source.generated {
            graph.facts.push(RustItemFact {
                kind: "generated-input",
                declaration: source.name.to_owned(),
                payload: output.to_vec(),
            });
        }
    }
    Ok(graph)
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

fn derive_providers<'a>(
    crates: &[&'a RustWorkspaceCrate],
) -> BTreeMap<&'a str, Option<RustDeriveCrate>> {
    crates
        .iter()
        .filter(|unit| unit.proc_macro_boundary == RustProcMacroBoundary::Native)
        .map(|unit| (unit.name.as_str(), unit.derive_provider()))
        .collect()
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
    crates: &[&'a RustWorkspaceCrate],
    roots: impl Iterator<Item = &'a String>,
    include_build: bool,
) -> impl Iterator<Item = &'a RustWorkspaceCrate> {
    let mut wanted: BTreeSet<_> = roots.map(String::as_str).collect();
    let mut selected = Vec::new();
    for &unit in crates.iter().rev() {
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
    pub fn evict_build_script_cas(&self) -> io::Result<()> {
        Cache::evict(&self.cas, None)
    }

    pub(super) fn evict_workspace_build_scripts(
        &self,
        roots: Option<&[ScriptRoot]>,
    ) -> io::Result<()> {
        Cache::evict(&self.cas, roots)
    }

    pub(super) fn build_resolved_workspace(
        &mut self,
        crates: &[RustWorkspaceCrate],
    ) -> io::Result<BuildResult> {
        let PreparedWorkspace {
            sources,
            graph,
            work,
            ..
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
        let crates = crates.iter().collect::<Vec<_>>();
        let entry_point = crates
            .last()
            .expect("resolver supplies the selected binary");
        let mut work = ScriptWork::default();
        let outputs = self.prepare_scripts(
            &crates,
            std::iter::once(&entry_point.name),
            &target,
            item_path,
            &mut work,
            |_, error| Err(error),
        )?;
        let native = derive_providers(&crates);
        let sources = closure(&crates, std::iter::once(&entry_point.name), false)
            .map(|unit| Source::new(unit, outputs.get(&unit.manifest), &target, &native))
            .collect::<Vec<_>>();
        let graph = lower(&sources, &target)?;
        Ok(PreparedWorkspace {
            sources,
            graph,
            work,
            roots: outputs.into_values().map(|output| output.root).collect(),
        })
    }

    fn prepare_scripts<'a>(
        &self,
        crates: &[&'a RustWorkspaceCrate],
        roots: impl Iterator<Item = &'a String>,
        target: &str,
        item_path: Option<&items::ItemHandoff>,
        work: &mut ScriptWork,
        mut failed: impl FnMut(&RustWorkspaceCrate, io::Error) -> io::Result<()>,
    ) -> io::Result<BTreeMap<PathBuf, ScriptOutput>> {
        let native = derive_providers(crates);
        let mut outputs = BTreeMap::new();
        let mut blocked = BTreeSet::new();
        let mut cache = None;
        for unit in closure(crates, roots, true) {
            let Some(script) = &unit.build_script else {
                continue;
            };
            if outputs.contains_key(&unit.manifest) || blocked.contains(&unit.manifest) {
                continue;
            }
            let libraries =
                closure(crates, unit.build_dependencies.values(), false).collect::<Vec<_>>();
            let result = if let Some(dependency) = libraries
                .iter()
                .find(|dependency| blocked.contains(&dependency.manifest))
            {
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!(
                        "build dependency {} has unavailable build effects",
                        dependency.package_name,
                    ),
                ))
            } else {
                if cache.is_none() {
                    cache = Some(Cache::open(&self.cas)?);
                }
                let libs = libraries
                    .into_iter()
                    .map(|lib| {
                        let output = outputs.get(&lib.manifest);
                        let mut source = Source::new(lib, output, target, &native);
                        let mut roots = vec![lib.manifest.parent().unwrap().to_owned()];
                        roots.extend(output.map(|output| output.root.tree.clone()));
                        source.config.source_roots = Some(roots);
                        source
                    })
                    .collect();
                self.run_build_script(
                    cache.as_ref().unwrap(),
                    unit,
                    script,
                    libs,
                    target,
                    &native,
                    work,
                    item_path,
                )
            };
            match result {
                Ok(output) => {
                    outputs.insert(unit.manifest.clone(), output);
                }
                Err(error) => {
                    blocked.insert(unit.manifest.clone());
                    failed(unit, script_error(unit, script, error))?;
                }
            }
        }
        Ok(outputs)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_build_script<'a>(
        &self,
        cache: &Cache,
        unit: &'a RustWorkspaceCrate,
        script: &'a Path,
        mut sources: Vec<Source<'a>>,
        target: &str,
        native: &BTreeMap<&str, Option<RustDeriveCrate>>,
        work: &mut ScriptWork,
        item_path: Option<&items::ItemHandoff>,
    ) -> io::Result<ScriptOutput> {
        let source_bytes = fs::read(script)?;
        let out_dir = cache.view(unit, target)?;
        let mut fixed = script_environment(unit, &out_dir, target);
        fixed.insert("RUSTC".into(), laminaria_ir::compiler_query::PROGRAM.into());
        let mut config = RustConfiguration::for_target(target);
        config.edition.clone_from(&unit.edition);
        config.features.clone_from(&unit.features);
        config.environment.clone_from(&fixed);
        config.source_roots = Some(vec![unit.manifest.parent().unwrap().to_owned()]);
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
        let mut environment = runtime_environment(&fixed)?;
        environment.extend(
            laminaria_ir::compiler_query::environment(target)
                .into_iter()
                .map(|(key, value)| (key.into(), value.into())),
        );
        let manifest = fs::read_to_string(&unit.manifest)?;
        let mut input = script_identity(&manifest, &fixed, &source_bytes)?;
        add_field(
            &mut input,
            self.fingerprint.as_deref().unwrap_or_default().as_bytes(),
        );
        for (key, value) in &environment {
            add_field(&mut input, key.as_encoded_bytes());
            add_field(&mut input, value.as_encoded_bytes());
        }
        for source in &sources {
            add_field(&mut input, source.name.as_bytes());
            add_field(&mut input, &serde_json::to_vec(&source.aliases)?);
            for (alias, (owner, provider)) in &source.config.derive_dependencies {
                add_field(&mut input, alias.as_bytes());
                add_field(&mut input, owner.as_bytes());
                add_field(&mut input, provider.version().as_bytes());
            }
            add_field(&mut input, source.config.edition.as_bytes());
            add_field(&mut input, &serde_json::to_vec(&source.config.features)?);
            add_field(&mut input, &serde_json::to_vec(&source.config.environment)?);
            add_field(&mut input, &serde_json::to_vec(&source.generated)?);
            add_field(&mut input, source.path.as_os_str().as_encoded_bytes());
            add_field(&mut input, &serde_json::to_vec(&source.config.custom_cfg)?);
            add_field(&mut input, &serde_json::to_vec(&source.config.check_cfg)?);
            add_field(
                &mut input,
                &serde_json::to_vec(&source.config.source_roots)?,
            );
        }

        let manifest_dir = unit.manifest.parent().unwrap();
        fs::create_dir_all(&self.backend.scratch)?;
        let scratch = self.backend.scratch.canonicalize()?;
        let exclude = |path: &Path| path == cache.root().parent().unwrap() || path == scratch;
        let watched =
            |directives: &Directives| watch(directives, manifest_dir, &environment, &exclude);
        let native_cas = out_dir.parent().unwrap().join("native");
        cache.materialize(input.finalize().into(), out_dir, watched, |staged_out| {
            let manifest = toml::from_str::<toml::Value>(&manifest)
                .map_err(|error| llvm_invalid(error.to_string()))?;
            let exports_metadata = manifest
                .get("package")
                .and_then(|package| package.get("links"))
                .is_some();
            let mut graph = lower(&sources, target)?;
            validate_foreign_calls(&mut graph)?;
            let mut compiler_inputs = CompilerInputs::default();
            for (_, module) in &graph.units {
                compiler_inputs.files.extend(module.source_files.clone());
                compiler_inputs.files.extend(module.included_files.clone());
                compiler_inputs
                    .absent_modules
                    .extend(module.absent_modules.clone());
                compiler_inputs.paths.extend(module.source_paths.clone());
            }
            let initial_digest = Fingerprint::from(Sha256::digest(&source_bytes));
            if compiler_inputs.files.get(script) != Some(&initial_digest) {
                return Err(llvm_invalid("build script changed before lowering"));
            }
            let executable = if let Some(items) = item_path {
                let native = items.with_cas(&self.cas.join("host-items"));
                let build = native.build(&into_items(graph, &sources)?)?;
                work.compilations += usize::from(build.rebuilt.contains_key("main"));
                build.executable
            } else {
                let mut native = LlvmHandoff::new(self.backend.clone(), native_cas);
                let build = compile(&mut native, &sources, graph, true)?;
                work.compilations +=
                    usize::from(build.rebuilt.iter().any(|(name, _)| name == SCRIPT_UNIT));
                native.evict_stale_cas()?;
                build.executable
            };

            let (directives, observed) = observe_execution(watched, || {
                let result = sandbox::command(
                    &executable,
                    manifest_dir,
                    staged_out,
                    &self.backend.llvm_bin,
                )?
                .envs(&environment)
                .output()?;
                work.executions += 1;
                if !result.status.success() {
                    return Err(llvm_invalid(format!(
                        "exited with {}\nstdout:\n{}\nstderr:\n{}",
                        result.status,
                        String::from_utf8_lossy(&result.stdout),
                        String::from_utf8_lossy(&result.stderr),
                    )));
                }
                let stdout = std::str::from_utf8(&result.stdout)
                    .map_err(|error| llvm_invalid(format!("stdout is not UTF-8: {error}")))?;
                let directives = Directives::read(stdout, exports_metadata)?;
                if !directives.link.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        format!("unsupported link input: {}", directives.link.join(", ")),
                    ));
                }
                Ok(directives)
            })?;
            Ok((directives, observed, compiler_inputs))
        })
    }
}

// The Command query is an owned runtime operation. Raw FFI has no declared
// capability or observation and must be rejected before creating the host ELF.
fn validate_foreign_calls(graph: &mut LoweredRustGraph) -> io::Result<()> {
    use laminaria_ir::types::{CollectionOp, Expr, LibraryOp};

    for module in graph
        .units
        .iter_mut()
        .map(|(_, module)| module)
        .chain(graph.instances.values_mut())
    {
        for function in module.program.functions.values_mut() {
            let mut foreign = None;
            function.body.walk_exprs_mut(&mut |expr| {
                if let Expr::Collection(CollectionOp::Library(LibraryOp::ForeignCall(call)), ..) =
                    expr
                {
                    foreign = Some(call.symbol.clone());
                }
            });
            if let Some(symbol) = foreign {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("untracked foreign build script effect: {symbol}"),
                ));
            }
        }
    }
    Ok(())
}

fn script_error(unit: &RustWorkspaceCrate, script: &Path, error: io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        format!(
            "{}: build script {}: {error}",
            unit.package_name,
            script.display()
        ),
    )
}

fn script_identity(
    manifest: &str,
    fixed: &BTreeMap<String, String>,
    source: &[u8],
) -> io::Result<Sha256> {
    let mut digest = Sha256::new();
    add_field(&mut digest, IR_OUTPUT_VERSION);
    add_field(&mut digest, b"host-executable");
    add_field(&mut digest, manifest.as_bytes());
    add_field(&mut digest, &serde_json::to_vec(fixed)?);
    add_field(&mut digest, source);
    Ok(digest)
}

/// The same host compilation and sandbox as workspace builds, with per-script
/// diagnostics so a frontend probe can still inspect independent candidates.
#[derive(Debug)]
pub struct BuildScriptProjection {
    pub applied: Vec<String>,
    pub failures: BTreeMap<String, String>,
    pub executions: usize,
}

pub fn project_rust_build_script_inputs(
    crates: &[RustWorkspaceCrate],
    sources: &mut [(RustCrateSource<'_>, RustConfiguration)],
    host: &items::ItemHandoff,
    target: &str,
) -> io::Result<BuildScriptProjection> {
    let crates = crates.iter().collect::<Vec<_>>();
    let selected = sources
        .iter()
        .map(|(source, _)| source.name)
        .collect::<BTreeSet<_>>();
    let roots = crates
        .iter()
        .filter(|unit| selected.contains(unit.name.as_str()))
        .map(|unit| &unit.name);
    let mut work = ScriptWork::default();
    let mut failures = BTreeMap::new();
    let outputs = host.host_handoff().prepare_scripts(
        &crates,
        roots,
        target,
        Some(host),
        &mut work,
        |unit, error| {
            failures.insert(unit.name.clone(), error.to_string());
            Ok(())
        },
    )?;
    let mut applied = Vec::new();
    for (source, config) in sources {
        let unit = crates
            .iter()
            .find(|unit| unit.name == source.name)
            .ok_or_else(|| llvm_invalid(format!("unknown source unit {}", source.name)))?;
        config.environment.extend(package_environment(unit));
        if let Some(output) = outputs.get(&unit.manifest) {
            output.apply(config);
            applied.push(unit.name.clone());
        }
    }
    Ok(BuildScriptProjection {
        applied,
        failures,
        executions: work.executions,
    })
}

fn runtime_environment(
    fixed: &BTreeMap<String, String>,
) -> io::Result<BTreeMap<OsString, OsString>> {
    let mut environment = BTreeMap::from([
        ("LANG".into(), "C".into()),
        ("LC_ALL".into(), "C".into()),
        ("TZ".into(), "UTC".into()),
    ]);
    environment.extend(fixed.iter().map(|(key, value)| (key.into(), value.into())));
    let names = match std::env::var("LAMINARIA_BUILD_ENV") {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => String::new(),
        Err(error) => return Err(llvm_invalid(error.to_string())),
    };
    for name in names.split_ascii_whitespace() {
        validate_env_key(name, "LAMINARIA_BUILD_ENV")?;
        if environment.contains_key(OsStr::new(name))
            || [
                "CARGO",
                "RUSTC",
                "LD_",
                "GLIBC_",
                "PATH",
                "HOME",
                "DEP_",
                "LAMINARIA_QUERY_",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            return Err(llvm_invalid(format!(
                "reserved build environment variable '{name}'"
            )));
        }
        if let Some(value) = std::env::var_os(name) {
            environment.insert(name.into(), value);
        }
    }
    Ok(environment)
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
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned())),
    );
    environment.extend(RustConfiguration::target_cfg_environment(target));
    environment
}
