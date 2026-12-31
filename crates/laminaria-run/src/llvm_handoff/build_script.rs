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
mod serde_recipe;

use cache::{observe_execution, watch, Cache, Receipt};
use serde_recipe::Recipe;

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
                "error" => return Err(llvm_invalid(format!("cargo:error={value}"))),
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

struct ScriptOutput {
    out_dir: PathBuf,
    receipt: Receipt,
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
    graph: LoweredRustGraph,
    work: ScriptWork,
}

impl PreparedWorkspace<'_> {
    pub(super) fn into_items(self) -> io::Result<RustItemGraph> {
        into_items(self.graph, &self.sources)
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
        let mut cache = None;
        for unit in closure(crates, std::iter::once(&entry_point.name), true) {
            let Some(script) = &unit.build_script else {
                continue;
            };
            if outputs.contains_key(&unit.manifest) {
                continue;
            }
            if cache.is_none() {
                cache = Some(Cache::open(&self.cas)?);
            }
            let cache = cache.as_ref().unwrap();
            let libs = closure(crates, unit.build_dependencies.values(), false)
                .map(|lib| Source::new(lib, outputs.get(&lib.manifest), &target, &native))
                .collect();
            let output = self
                .run_build_script(
                    cache, unit, script, libs, &target, &native, &mut work, item_path,
                )
                .map_err(|error| script_error(unit, script, error))?;
            outputs.insert(unit.manifest.clone(), output);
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
        let fixed = script_environment(unit, &out_dir, target);
        if let Some(recipe) = Recipe::select(unit, &source_bytes)? {
            let output =
                materialize_recipe(cache, unit, script, out_dir, &fixed, &source_bytes, recipe)?;
            return Ok(output);
        }

        let mut config = RustConfiguration::for_target(target);
        config.edition.clone_from(&unit.edition);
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
        let mut graph = lower(&sources, target)?;
        validate_host_effects(&mut graph)?;

        let environment = runtime_environment(&fixed)?;
        let mut input = script_identity(b"host-executable", unit, &fixed, &source_bytes)?;
        add_field(
            &mut input,
            self.fingerprint.as_deref().unwrap_or_default().as_bytes(),
        );
        for (key, value) in &environment {
            add_field(&mut input, key.as_encoded_bytes());
            add_field(&mut input, value.as_encoded_bytes());
        }
        for (source, (_, module)) in sources.iter().zip(&graph.units) {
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
            for files in [&module.source_files, &module.included_files] {
                add_field(&mut input, &serde_json::to_vec(files)?);
            }
        }

        let manifest_dir = unit.manifest.parent().unwrap();
        fs::create_dir_all(&self.backend.scratch)?;
        let scratch = self.backend.scratch.canonicalize()?;
        let exclude = |path: &Path| path == cache.root().parent().unwrap() || path == scratch;
        let watched =
            |directives: &Directives| watch(directives, manifest_dir, &environment, &exclude);
        let native_cas = out_dir.parent().unwrap().join("native");
        cache.materialize(input.finalize().into(), out_dir, watched, |staged_out| {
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

            observe_execution(watched, || {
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
                let directives = Directives::read(stdout)?;
                if !directives.link.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        format!("unsupported link input: {}", directives.link.join(", ")),
                    ));
                }
                Ok(directives)
            })
        })
    }
}

fn validate_host_effects(graph: &mut LoweredRustGraph) -> io::Result<()> {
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
    provider: &[u8],
    unit: &RustWorkspaceCrate,
    fixed: &BTreeMap<String, String>,
    source: &[u8],
) -> io::Result<Sha256> {
    let mut digest = Sha256::new();
    add_field(&mut digest, IR_OUTPUT_VERSION);
    add_field(&mut digest, provider);
    add_field(&mut digest, &fs::read(&unit.manifest)?);
    add_field(&mut digest, &serde_json::to_vec(fixed)?);
    add_field(&mut digest, source);
    Ok(digest)
}

fn materialize_recipe(
    cache: &Cache,
    unit: &RustWorkspaceCrate,
    script: &Path,
    out_dir: PathBuf,
    fixed: &BTreeMap<String, String>,
    source: &[u8],
    recipe: Recipe,
) -> io::Result<ScriptOutput> {
    let input = script_identity(b"reviewed-effect", unit, fixed, source)?
        .finalize()
        .into();
    let environment = BTreeMap::new();
    let watched = |directives: &Directives| {
        watch(
            directives,
            unit.manifest.parent().unwrap(),
            &environment,
            &|_| false,
        )
    };
    cache.materialize(input, out_dir, watched, |stage| {
        let directives = recipe.run(stage, script, unit, fixed)?;
        let observed = watched(&directives)?;
        Ok((directives, observed))
    })
}

/// Apply reviewed generation effects without compiling or starting host scripts.
/// The caller owns the scratch CAS and uses the resulting configuration for
/// frontend-only inspection.
pub fn project_rust_build_script_inputs(
    crates: &[&RustWorkspaceCrate],
    sources: &mut [(RustCrateSource<'_>, RustConfiguration)],
    cas: &Path,
    target: &str,
) -> io::Result<Vec<String>> {
    let mut cache = None;
    let mut projected = Vec::new();
    for (source_unit, config) in sources {
        let unit = crates
            .iter()
            .find(|unit| unit.name == source_unit.name)
            .ok_or_else(|| llvm_invalid(format!("unknown source unit {}", source_unit.name)))?;
        let Some(script) = &unit.build_script else {
            continue;
        };
        let result = (|| {
            let source = fs::read(script)?;
            let Some(recipe) = Recipe::select(unit, &source)? else {
                return Ok(None);
            };
            if cache.is_none() {
                cache = Some(Cache::open(cas)?);
            }
            let cache = cache.as_ref().unwrap();
            let out_dir = cache.view(unit, target)?;
            let fixed = script_environment(unit, &out_dir, target);
            let output = materialize_recipe(cache, unit, script, out_dir, &fixed, &source, recipe)?;
            Ok(Some(output))
        })()
        .map_err(|error| script_error(unit, script, error))?;
        if let Some(output) = result {
            config.environment.extend(package_environment(unit));
            output.apply(config);
            projected.push(unit.name.clone());
        }
    }
    Ok(projected)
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
            || ["CARGO", "RUSTC", "LD_", "GLIBC_", "PATH", "HOME", "DEP_"]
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
