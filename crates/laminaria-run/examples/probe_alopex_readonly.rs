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
    inspect_rust_workspace, items::ItemHandoff, project_rust_build_script_inputs, LlvmIrBackend,
    RustProcMacroBoundary, RustWorkspaceFeatures,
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

fn probe(
    manifest: &Path,
    registry: &Path,
    core: bool,
    host: &ItemHandoff,
) -> (&'static str, usize) {
    let label = if core {
        "alopex-core"
    } else {
        manifest
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
    };
    let resolved = match inspect_rust_workspace(
        manifest,
        "step-probe",
        &RustWorkspaceFeatures::default(),
        &[registry.to_owned()],
    ) {
        Ok(units) => units,
        Err(error) => {
            println!("RESULT\t{label}\tresolver\t{error}");
            return ("resolver", 0);
        }
    };
    if !core
        && resolved
            .iter()
            .any(|unit| unit.proc_macro_boundary == RustProcMacroBoundary::Unsupported)
    {
        println!("RESULT\t{label}\ttarget-boundary");
        return ("target-boundary", 0);
    }
    let providers: BTreeMap<_, _> = resolved
        .iter()
        .filter_map(|unit| Some((unit.name.as_str(), unit.derive_provider()?)))
        .collect();
    let mut runtime = BTreeSet::from([resolved.last().unwrap().name.as_str()]);
    for unit in resolved.iter().rev() {
        if !unit.proc_macro && runtime.contains(unit.name.as_str()) {
            runtime.extend(unit.dependencies.values().map(String::as_str));
        }
    }
    let units: Vec<_> = resolved
        .iter()
        .filter(|unit| !unit.proc_macro && runtime.contains(unit.name.as_str()))
        .collect();
    let aliases: Vec<Vec<_>> = units
        .iter()
        .map(|unit| {
            unit.dependencies
                .iter()
                .filter(|(_, key)| units.iter().any(|unit| unit.name == **key))
                .map(|(alias, key)| (alias.as_str(), key.as_str()))
                .collect()
        })
        .collect();
    let config: Vec<_> = units
        .iter()
        .zip(&aliases)
        .map(|(unit, aliases)| {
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
            config.environment.extend([
                (
                    "CARGO_MANIFEST_DIR".into(),
                    unit.manifest.parent().unwrap().display().to_string(),
                ),
                (
                    "CARGO_MANIFEST_PATH".into(),
                    unit.manifest.display().to_string(),
                ),
                ("CARGO_PKG_NAME".into(), unit.package_name.clone()),
                ("CARGO_PKG_VERSION".into(), unit.package_version.clone()),
            ]);
            (
                RustCrateSource {
                    name: &unit.name,
                    root: &unit.root,
                    dependencies: aliases,
                    entry_point: unit.entry_point,
                },
                config,
            )
        })
        .collect();

    let closure_end = if core {
        let end = config
            .iter()
            .position(|(unit, _)| unit.name == "alopex_core")
            .expect("alopex-core library");
        let closure = &config[..=end];
        match inspect_rust_crate_closure(closure, TARGET) {
            Ok(inspection) => {
                println!(
                    "CORE\tmodules={}\tfiles={}\tdiagnostics={}",
                    inspection.modules.len(),
                    inspection.files.len(),
                    inspection.diagnostics.len(),
                );
                report("alopex-core inspection", &inspection.diagnostics);
            }
            Err(errors) => {
                report("alopex-core inspection failure", &errors);
                return ("inspection-failure", errors.len());
            }
        }
        end + 1
    } else {
        config.len()
    };
    let mut config = config;
    config.truncate(closure_end);
    let runtime_units = &units[..closure_end];
    let projected = project_rust_build_script_inputs(&resolved, &mut config, host, TARGET)
        .expect("build script projection");
    let scripts = runtime_units
        .iter()
        .filter(|unit| unit.build_script.is_some())
        .map(|unit| unit.name.as_str())
        .collect::<Vec<_>>();
    if !scripts.is_empty() {
        println!(
            "SCRIPTS\t{label}\tactive={scripts:?}\tprojected={:?}\texecutions={}",
            projected.applied, projected.executions
        );
    }
    for (unit, error) in projected.failures {
        println!("SCRIPT-FAIL\t{label}\t{unit}\t{}", error.escape_default());
    }
    let errors = lower_rust_crates_configured(&config, TARGET)
        .err()
        .unwrap_or_default();
    let status = if errors.is_empty() {
        "pass"
    } else {
        "frontend"
    };
    println!("RESULT\t{label}\t{status}");
    report(label, &errors);
    (status, errors.len())
}

fn main() {
    let root = PathBuf::from("/probe/inputs");
    let scratch = Path::new("/generated");
    let host = ItemHandoff::new(
        LlvmIrBackend {
            llvm_bin: "/usr/lib/llvm-14/bin".into(),
            scratch: scratch.join("scratch"),
        },
        scratch,
    )
    .expect("initialize LLVM host handoff");
    let core = root.join("core-closure/Cargo.toml");
    let (status, _) = probe(&core, &root.join("core-registry"), true, &host);
    assert!(
        matches!(status, "pass" | "frontend"),
        "core probe failed: {status}"
    );

    let mut totals = BTreeMap::new();
    let mut diagnostics = 0;
    let mut candidates = 0;
    for candidate in fs::read_to_string(root.join("candidates")).unwrap().lines() {
        let (status, count) = probe(
            &root.join(candidate).join("Cargo.toml"),
            &root.join("external-registry"),
            false,
            &host,
        );
        *totals.entry(status).or_insert(0) += 1;
        diagnostics += count;
        candidates += 1;
    }
    println!("EXTERNAL\tcandidates={candidates}\tdiagnostics={diagnostics}\t{totals:?}");
}
