use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use laminaria_ir::{
    diagnostics::Diagnostic,
    rust_frontend::{
        inspect_rust_crate_closure, lower_rust_crates_configured, RustConfiguration,
        RustCrateSource,
    },
};
use laminaria_run::llvm_handoff::{
    inspect_rust_workspace, inspect_rust_workspace_closure, items::ItemHandoff,
    project_rust_build_script_inputs, BuildScriptProjection, LlvmIrBackend, RustProcMacroBoundary,
    RustWorkspaceCrate, RustWorkspaceFeatures,
};

const TARGET: &str = "x86_64-unknown-linux-gnu";

fn report(label: &str, errors: &[Diagnostic]) {
    for error in errors {
        println!(
            "DIAG\t{label}\t{}:{}\t{}",
            error.span.start.line,
            error.span.start.column,
            error.message.escape_default(),
        );
    }
}

fn closure<'a>(
    units: &'a [RustWorkspaceCrate],
    roots: impl IntoIterator<Item = &'a str>,
    build: bool,
) -> BTreeSet<&'a str> {
    let mut wanted: BTreeSet<_> = roots.into_iter().collect();
    for unit in units.iter().rev().filter(|unit| !unit.proc_macro || build) {
        if wanted.contains(unit.name.as_str()) {
            wanted.extend(unit.dependencies.values().map(String::as_str));
            if build && unit.build_script.is_some() {
                wanted.extend(unit.build_dependencies.values().map(String::as_str));
            }
        }
    }
    wanted
}

fn project<'a>(
    label: &str,
    units: &'a [RustWorkspaceCrate],
    source_ids: &BTreeSet<&str>,
    aliases: &'a [Vec<(&'a str, &'a str)>],
    host: &ItemHandoff,
) -> (
    Vec<(RustCrateSource<'a>, RustConfiguration)>,
    BuildScriptProjection,
) {
    let providers: BTreeMap<_, _> = units
        .iter()
        .filter_map(|unit| Some((unit.name.as_str(), unit.derive_provider()?)))
        .collect();
    let mut config: Vec<_> = units
        .iter()
        .zip(aliases)
        .filter(|(unit, _)| !unit.proc_macro && source_ids.contains(unit.name.as_str()))
        .map(|(unit, dependencies)| {
            let mut config = RustConfiguration::for_target(TARGET);
            config.edition.clone_from(&unit.edition);
            config.features.clone_from(&unit.features);
            config.derive_dependencies = unit
                .dependencies
                .iter()
                .filter_map(|(alias, key)| {
                    Some((alias.clone(), (key.clone(), *providers.get(key.as_str())?)))
                })
                .collect();
            (
                RustCrateSource {
                    name: &unit.name,
                    root: &unit.root,
                    dependencies,
                    entry_point: unit.entry_point,
                },
                config,
            )
        })
        .collect();
    let scripts = project_rust_build_script_inputs(units, &mut config, host, TARGET)
        .expect("build script projection");
    println!(
        "SCRIPTS\t{label}\tactive={}\texecutions={}\tsuccessful={}\tapplied={}\tfailed={}\tlink_directives={}\tmetadata_keys={}",
        scripts.active.len(),
        scripts.executions,
        scripts.successful.len(),
        scripts.applied.len(),
        scripts.failures.len(),
        scripts.link_directives,
        scripts.metadata_keys,
    );
    for unit in &scripts.active {
        let action = if scripts.executed.contains(unit) {
            "executed"
        } else if scripts.successful.contains(unit) {
            "cache-hit"
        } else {
            "stopped-before-execution"
        };
        let effect = if scripts.applied.contains(unit) {
            "applied"
        } else if scripts.successful.contains(unit) {
            "build-dependency"
        } else {
            "failed"
        };
        println!("SCRIPT\t{label}\t{unit}\t{action}\t{effect}");
    }
    for (unit, error) in &scripts.failures {
        println!("SCRIPT-FAIL\t{label}\t{unit}\t{}", error.escape_default());
    }
    for (source, configuration) in &config {
        if !configuration.custom_cfg.is_empty() {
            println!(
                "SCRIPT-CFG\t{label}\t{}\t{:?}",
                source.name, configuration.custom_cfg
            );
        }
    }
    for (unit, messages) in &scripts.excluded_links {
        for message in messages {
            println!("LINK-EXCLUDED\t{label}\t{unit}\t{message}");
        }
    }
    (config, scripts)
}

fn aliases(units: &[RustWorkspaceCrate]) -> Vec<Vec<(&str, &str)>> {
    let resolver_libraries: BTreeSet<_> = units
        .iter()
        .filter(|unit| !unit.proc_macro)
        .map(|unit| unit.name.as_str())
        .collect();
    units
        .iter()
        .map(|unit| {
            unit.dependencies
                .iter()
                .filter(|(_, owner)| resolver_libraries.contains(owner.as_str()))
                .map(|(alias, owner)| (alias.as_str(), owner.as_str()))
                .collect()
        })
        .collect()
}

fn lower(
    label: &str,
    config: &[(RustCrateSource<'_>, RustConfiguration)],
) -> (&'static str, usize) {
    let errors = lower_rust_crates_configured(config, TARGET)
        .err()
        .unwrap_or_default();
    report(label, &errors);
    (
        if errors.is_empty() {
            "pass"
        } else {
            "frontend"
        },
        errors.len(),
    )
}

fn core_probe(root: &Path, registry: &[PathBuf], host: &ItemHandoff) {
    let units = inspect_rust_workspace(
        &root.join("core-closure/Cargo.toml"),
        "step-probe",
        &RustWorkspaceFeatures::default(),
        registry,
    )
    .expect("resolve the standalone alopex-core closure");
    let selected = closure(&units, ["alopex_core"], false);
    let aliases = aliases(&units);
    let (config, _) = project("alopex-core", &units, &selected, &aliases, host);
    match inspect_rust_crate_closure(&config, TARGET) {
        Ok(inspection) => {
            println!(
                "CORE\tmodules={}\tfiles={}\tdiagnostics={}",
                inspection.modules.len(),
                inspection.files.len(),
                inspection.diagnostics.len(),
            );
            report("alopex-core inspection", &inspection.diagnostics);
        }
        Err(errors) => report("alopex-core inspection failure", &errors),
    }
    let (status, _) = lower("alopex-core", &config);
    println!("RESULT\talopex-core\t{status}");
}

fn host() -> ItemHandoff {
    let scratch = Path::new("/generated");
    ItemHandoff::new(
        LlvmIrBackend {
            llvm_bin: "/usr/lib/llvm-14/bin".into(),
            scratch: scratch.join("scratch"),
        },
        scratch,
    )
    .expect("initialize LLVM host handoff")
}

fn main() {
    let root = PathBuf::from("/probe/inputs");
    let registry = [root.join("registry")];
    let mode = std::env::args().nth(1);
    if let Some(manifest) = mode
        .as_deref()
        .and_then(|arg| arg.strip_prefix("--script-case="))
    {
        let units = inspect_rust_workspace(
            Path::new(manifest),
            "step-probe",
            &RustWorkspaceFeatures::default(),
            &registry,
        )
        .expect("resolve the standalone build-script case");
        let all = units.iter().map(|unit| unit.name.as_str()).collect();
        let aliases = aliases(&units);
        let (config, _) = project("case", &units, &all, &aliases, &host());
        if std::env::args().nth(2).as_deref() == Some("--lower") {
            let (status, _) = lower("case", &config);
            println!("RESULT\tcase\t{status}");
        }
        return;
    }
    let units = inspect_rust_workspace_closure(Path::new("/alopex/Cargo.toml"), TARGET, &registry)
        .expect("resolve the Linux default-feature workspace closure");
    let candidates: BTreeSet<_> = units
        .iter()
        .filter(|unit| !unit.manifest.starts_with("/alopex"))
        .map(|unit| unit.name.as_str())
        .collect();
    let old = fs::read_to_string(root.join("old-candidates")).unwrap();
    let old: BTreeSet<_> = old.lines().collect();
    println!(
        "CANDIDATES\tprevious={}\tcurrent={}\tretained={}\texcluded={}\tadded={}",
        old.len(),
        candidates.len(),
        old.intersection(&candidates).count(),
        old.difference(&candidates).count(),
        candidates.difference(&old).count()
    );
    for name in old.union(&candidates) {
        println!(
            "CANDIDATE\t{name}\t{}\t{}",
            old.contains(name),
            candidates.contains(name)
        );
    }
    for unit in &units {
        if unit.build_script.is_some() {
            let tools = closure(
                &units,
                unit.build_dependencies.values().map(String::as_str),
                true,
            );
            if tools.iter().any(|id| {
                units
                    .iter()
                    .any(|dep| dep.name == **id && dep.package_name == "cc")
            }) {
                println!(
                    "CC-SCRIPT\t{}\tactive cc dependency; native compilation deferred",
                    unit.name
                );
            }
            if unit.proc_macro_boundary == RustProcMacroBoundary::Native {
                println!("SCRIPT-SKIP\t{}\tembedded proc-macro provider", unit.name);
            }
        }
    }
    if mode.as_deref() == Some("--selection-only") {
        return;
    }

    let host = host();
    core_probe(&root, &registry, &host);

    let all: BTreeSet<_> = units.iter().map(|unit| unit.name.as_str()).collect();
    let aliases = aliases(&units);
    let (config, scripts) = project("workspace", &units, &all, &aliases, &host);
    if mode.as_deref() == Some("--scripts-only") {
        return;
    }
    let mut totals = BTreeMap::new();
    let mut diagnostics = 0;
    let mut clean_passes = 0;
    let mut frontend_failures = BTreeSet::new();
    for unit in units
        .iter()
        .filter(|unit| candidates.contains(unit.name.as_str()))
    {
        let candidate = unit.name.as_str();
        let runtime = closure(&units, [candidate], false);
        let script_closure = closure(&units, [candidate], true);
        let failed = scripts
            .failures
            .keys()
            .filter(|name| script_closure.contains(name.as_str()))
            .count();
        let (status, count) = if units.iter().any(|unit| {
            runtime.contains(unit.name.as_str())
                && unit.proc_macro_boundary == RustProcMacroBoundary::Unsupported
        }) || unit.proc_macro
        {
            ("target-boundary", 0)
        } else if let Some(dependency) = runtime.intersection(&frontend_failures).next() {
            println!("BLOCKED\t{candidate}\t{dependency}");
            ("frontend-dependency", 0)
        } else {
            let sources: Vec<_> = config
                .iter()
                .filter(|(source, _)| runtime.contains(source.name))
                .map(|(source, config)| (RustCrateSource { ..*source }, config.clone()))
                .collect();
            lower(candidate, &sources)
        };
        if matches!(status, "frontend" | "frontend-dependency") {
            frontend_failures.insert(candidate);
        }
        println!("RESULT\t{candidate}\t{status}\tfailed_scripts={failed}");
        *totals.entry(status).or_insert(0) += 1;
        diagnostics += count;
        clean_passes += usize::from(status == "pass" && failed == 0);
    }
    println!("EXTERNAL\tcandidates={}\tdiagnostics={diagnostics}\tpass_with_all_scripts={clean_passes}\t{totals:?}", candidates.len());
}
