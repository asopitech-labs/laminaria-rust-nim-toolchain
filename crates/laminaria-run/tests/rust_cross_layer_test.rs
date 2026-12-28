//! Issue #50's existing locked Rust workload, through the owned source-fact
//! collector and pure feedback planner. Cargo is used only after that check as
//! the reference executable oracle; it is never a producer on this path.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use laminaria_ir::rust_dependency_discover::discover_external_crate_references;
use laminaria_ir::rust_generic_demand::{
    discover_generic_functions, discover_generic_instances,
    RustGenericInstance as DiscoveredGenericInstance,
};
use laminaria_ir::rust_generic_fold::{OverflowPolicy, ScalarType};
use laminaria_plan::rust_cross_layer::{
    plan_rust_artifact_feedback, plan_rust_generic_work, RustArtifactFeedbackInput,
    RustCrossLayerInput, RustGenericInstance as PlannedGenericInstance,
};
use laminaria_plan::rust_cross_layer::{plan_rust_cross_layer, RustWorkStage};
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
use laminaria_run::rust_entry_semantic_bridge::RustSourceSnapshot;
use laminaria_run::rust_generic_semantic_bridge::{
    generate_selected_generic_fold_objects, lower_selected_generic_folds, GenericProviderSource,
    NativeGenericTarget,
};

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn fixture_oracle(workspace: &Path) -> Vec<u8> {
    use std::process::Command;

    let oracle = Command::new("cargo")
        .current_dir(workspace)
        .args(["run", "-q", "-p", "fixture-bin", "--offline"])
        .output()
        .unwrap();
    assert!(
        oracle.status.success(),
        "{}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    assert_eq!(
        oracle.stdout,
        b"points=45\nperimeter=391\ncentroid=Some(Point { x: 89, y: 93 })\nsum_x=4028\n"
    );
    oracle.stdout
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn build_fixture_planner(dir: &Path) -> PathBuf {
    use std::process::Command;

    let planner_dir = repo_root().join("nim-planner");
    let planner = dir.join("laminaria-planner");
    let nim = Command::new("nim")
        .current_dir(planner_dir)
        .args(["c", "--path:src"])
        .arg(format!("--nimcache:{}", dir.join("nimcache").display()))
        .arg(format!("-o:{}", planner.display()))
        .arg("src/laminaria_planner.nim")
        .output()
        .unwrap();
    assert!(
        nim.status.success(),
        "{}",
        String::from_utf8_lossy(&nim.stderr)
    );
    planner
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn fixture_source_paths(workspace: &Path) -> [PathBuf; 3] {
    [
        "fixture-core/src/lib.rs",
        "fixture-mid/src/lib.rs",
        "fixture-bin/src/main.rs",
    ]
    .map(|path| workspace.join("crates").join(path))
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn fixture_native_input(
    plan: &laminaria_plan::rust_cross_layer::RustArtifactFeedbackPlan,
    paths: &[PathBuf; 3],
    binary: &str,
    feedback: bool,
) -> laminaria_plan::PlanningInput {
    use laminaria_run::rust_native_work::rust_native_planning_input;

    let core = std::fs::read_to_string(&paths[0]).unwrap();
    let middle = std::fs::read_to_string(&paths[1]).unwrap();
    rust_native_planning_input(
        plan,
        "fixture-core",
        RustSourceSnapshot {
            path: &paths[0],
            text: &core,
        },
        RustSourceSnapshot {
            path: &paths[1],
            text: &middle,
        },
        RustSourceSnapshot {
            path: &paths[2],
            text: binary,
        },
        if cfg!(target_os = "macos") {
            NativeGenericTarget::MacOsAarch64
        } else {
            NativeGenericTarget::LinuxX86_64
        },
        feedback,
    )
    .unwrap()
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn validated_fixture_plan(
    planner: &Path,
    input: &laminaria_plan::PlanningInput,
) -> laminaria_plan::ExecutionPlan {
    use laminaria_plan::PlanOutcome;

    let PlanOutcome::Planned(execution) = laminaria_plan::call_planner(planner, input).unwrap()
    else {
        panic!("native graph rejected");
    };
    laminaria_plan::validate(&execution, input).unwrap();
    execution
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn assert_pruned_test_fold(
    eager: &laminaria_plan::ExecutionPlan,
    feedback: &laminaria_plan::ExecutionPlan,
) {
    assert!(feedback
        .actions
        .iter()
        .all(|(id, action)| eager.actions.get(id) == Some(action)));
    let eager_only: Vec<_> = eager
        .actions
        .values()
        .filter(|action| !feedback.actions.contains_key(&action.id))
        .collect();
    assert_eq!(eager_only.len(), 2);
    assert!(eager_only.iter().any(|action| action
        .command_identity
        .contains(r#""type_arguments":["i32"]"#)));
    let object = eager_only
        .iter()
        .find(|action| action.command_identity.contains("generate_fold"))
        .unwrap();
    let lower = eager_only
        .iter()
        .find(|action| action.id != object.id)
        .unwrap();
    assert_eq!(object.inputs, lower.outputs);
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn run_published_fixture(dir: &Path, bytes: &[u8]) -> Vec<u8> {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let path = dir.join("fixture-bin");
    fs::write(&path, bytes).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    let run = Command::new(path)
        .env_clear()
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    run.stdout
}

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64")
))]
fn verify_owned_executable_graph(
    plan: &laminaria_plan::rust_cross_layer::RustArtifactFeedbackPlan,
    workspace: &Path,
) {
    use std::fs;
    use std::num::NonZeroUsize;

    use laminaria_plan::ArtifactRef;
    use laminaria_run::compiler_work_executor::{
        build_execution_receipt, run_compiler_work_plan_with_dispatch_trace,
        validate_execution_receipt, ArtifactStore, ExecutionReceiptError,
    };
    let oracle = fixture_oracle(workspace);
    let dir = std::env::temp_dir().join(laminaria_run::generate_run_id());
    fs::create_dir(&dir).unwrap();
    let planner = build_fixture_planner(&dir);

    let paths = fixture_source_paths(workspace);
    let binary = fs::read_to_string(&paths[2]).unwrap();
    let input_for = |feedback, binary: &str| fixture_native_input(plan, &paths, binary, feedback);
    let eager = validated_fixture_plan(&planner, &input_for(false, &binary));
    let feedback = validated_fixture_plan(&planner, &input_for(true, &binary));
    assert_pruned_test_fold(&eager, &feedback);

    let requested = "fixture-bin";
    let producer = feedback
        .actions
        .values()
        .find(|action| action.outputs == [ArtifactRef::declared(requested)])
        .unwrap();
    assert_ne!(producer.id, requested);
    let budget = NonZeroUsize::new(2).unwrap();
    let mut store = ArtifactStore::new();
    for execution in [&eager, &feedback] {
        let (result, successful) =
            run_compiler_work_plan_with_dispatch_trace(execution, &mut store, budget);
        result.unwrap();
        let selected: BTreeSet<_> = execution.actions.keys().cloned().collect();
        assert_eq!(successful, selected);
        let receipt = build_execution_receipt(execution, selected, successful, &store);
        validate_execution_receipt(execution, &receipt, requested).unwrap();
        assert_eq!(
            run_published_fixture(&dir, store.native_executable(requested).unwrap()),
            oracle
        );
        let ArtifactRef::Declared {
            artifact_id: dependency,
        } = &producer.inputs[0]
        else {
            panic!("final link must consume a declared entry object");
        };
        let mut missing_dependency = receipt.clone();
        missing_dependency.successful_actions.remove(dependency);
        assert_eq!(
            validate_execution_receipt(execution, &missing_dependency, requested),
            Err(ExecutionReceiptError::UnsuccessfulDependency {
                consumer: producer.id.clone(),
                producer: dependency.clone(),
            })
        );
        let mut tampered = receipt;
        tampered.successful_actions.remove(&producer.id);
        assert_eq!(
            validate_execution_receipt(execution, &tampered, requested),
            Err(ExecutionReceiptError::RequestedArtifactNotSuccessful(
                requested.into()
            ))
        );
    }

    let changed_source = format!("{binary}\n");
    let stale = validated_fixture_plan(&planner, &input_for(true, &changed_source));
    let (result, successful) =
        run_compiler_work_plan_with_dispatch_trace(&stale, &mut store, budget);
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("native source snapshot changed"));
    assert!(store.native_executable(requested).is_none());
    let receipt = build_execution_receipt(
        &stale,
        stale.actions.keys().cloned().collect(),
        successful,
        &store,
    );
    assert_eq!(
        validate_execution_receipt(&stale, &receipt, requested),
        Err(ExecutionReceiptError::RequestedArtifactNotProduced(
            requested.into()
        ))
    );
    fs::remove_dir_all(dir).unwrap();
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn locked_packages(lock: &Path) -> BTreeSet<String> {
    std::fs::read_to_string(lock)
        .unwrap()
        .lines()
        .filter_map(|line| line.trim().strip_prefix("name = \"")?.strip_suffix('\"'))
        .map(str::to_string)
        .collect()
}

fn declared_dependencies(manifest: &Path) -> BTreeSet<String> {
    let content = std::fs::read_to_string(manifest).unwrap();
    let mut in_dependencies = false;
    content
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.starts_with('[') {
                in_dependencies = line == "[dependencies]";
                return None;
            }
            in_dependencies
                .then(|| {
                    line.split_once('=')
                        .map(|(name, _)| name.trim().to_string())
                })
                .flatten()
        })
        .collect()
}

#[test]
fn feedback_from_real_rust_source_prunes_existing_locked_workspace_members_before_compilation() {
    let workspace = repo_root().join("fixtures/many-unrequested-targets/small");
    let source = std::fs::read_to_string(workspace.join("crates/fixture-bin/src/main.rs")).unwrap();
    let semantic_references = discover_external_crate_references(&source).unwrap();
    let plan = plan_rust_cross_layer(&RustCrossLayerInput {
        requested_artifact: "fixture-bin".to_string(),
        entry_package: "fixture-bin".to_string(),
        package_candidates: locked_packages(&workspace.join("Cargo.lock")),
        declared_dependency_packages: declared_dependencies(
            &workspace.join("crates/fixture-bin/Cargo.toml"),
        ),
        semantic_references,
    })
    .expect("the lock must provide each source-referenced crate");

    assert_eq!(
        plan.selected_packages,
        ["fixture-bin", "used-core", "used-util"]
            .into_iter()
            .map(str::to_string)
            .collect()
    );
    assert_eq!(plan.pruned_packages.len(), 4);
    assert!(plan
        .pruned_packages
        .iter()
        .all(|package| package.starts_with("unused-pkg-")));
    assert!(plan.feedback_work.iter().all(|work| {
        !work.package.starts_with("unused-pkg-")
            && matches!(
                work.stage,
                RustWorkStage::Parse
                    | RustWorkStage::Typecheck
                    | RustWorkStage::Lower
                    | RustWorkStage::Codegen
            )
    }));
    assert_eq!(plan.eager_work.len() - plan.feedback_work.len(), 16);
}

#[test]
fn generic_feedback_keeps_requested_fixture_instance_and_prunes_test_only_instance() {
    let workspace = repo_root().join("fixtures/rust-heavy-workspace");
    let core = std::fs::read_to_string(workspace.join("crates/fixture-core/src/lib.rs")).unwrap();
    let binary = std::fs::read_to_string(workspace.join("crates/fixture-bin/src/main.rs")).unwrap();
    let functions = discover_generic_functions("fixture-core", &core).unwrap();
    let requested = discover_generic_instances("fixture-bin", &binary, &functions, false).unwrap();
    let test_demand = discover_generic_instances("fixture-core", &core, &functions, true).unwrap();
    let eager: BTreeSet<DiscoveredGenericInstance> =
        requested.union(&test_demand).cloned().collect();

    let to_plan_identity = |instance: &DiscoveredGenericInstance| PlannedGenericInstance {
        package: instance.package.clone(),
        function: instance.function.clone(),
        type_arguments: instance.type_arguments.clone(),
    };
    let eager = eager.iter().map(to_plan_identity).collect();
    let requested = requested.iter().map(to_plan_identity).collect();
    let plan = plan_rust_generic_work(&eager, &requested)
        .expect("requested generic work must be included in the conservative eager inventory");

    assert_eq!(plan.eager_work.len(), 10);
    assert_eq!(plan.feedback_work.len(), 5);
    assert_eq!(plan.pruned_work.len(), 5);
    assert!(plan.feedback_work.iter().all(|work| {
        work.instance.package == "fixture-core" && work.instance.type_arguments == ["i64"]
    }));
    assert!(plan.pruned_work.iter().all(|work| {
        work.instance.package == "fixture-core" && work.instance.type_arguments == ["i32"]
    }));

    let core_tests = test_demand.iter().map(to_plan_identity).collect();
    let test_plan = plan_rust_generic_work(&eager, &core_tests)
        .expect("the core-test request must retain its own generic demand");
    assert!(test_plan.feedback_work.iter().all(|work| {
        work.instance.package == "fixture-core" && work.instance.type_arguments == ["i32"]
    }));
    assert!(test_plan.pruned_work.iter().all(|work| {
        work.instance.package == "fixture-core" && work.instance.type_arguments == ["i64"]
    }));
}

fn discover_fixture_demands(
    workspace: &Path,
    core: &str,
    binary: &str,
) -> (RustArtifactFeedbackInput, BTreeSet<PlannedGenericInstance>) {
    let metadata = cargo_metadata::MetadataCommand::new()
        .manifest_path(workspace.join("Cargo.toml"))
        .other_options(vec!["--offline".into()])
        .exec()
        .expect("Cargo metadata must describe the locked workspace");
    let workspace_packages: BTreeSet<_> = metadata.workspace_members.iter().cloned().collect();
    let package_candidates: BTreeSet<String> = metadata
        .packages
        .iter()
        .filter(|package| workspace_packages.contains(&package.id))
        .map(|package| package.name.clone())
        .collect();
    let binary_package = metadata
        .packages
        .iter()
        .find(|package| package.name == "fixture-bin")
        .expect("the requested executable package is in Cargo metadata");
    let declared_dependency_packages = binary_package
        .dependencies
        .iter()
        .filter(|dependency| {
            !matches!(
                dependency.kind,
                cargo_metadata::DependencyKind::Development | cargo_metadata::DependencyKind::Build
            )
        })
        .map(|dependency| dependency.name.clone())
        .collect();
    let known = discover_generic_functions("fixture-core", core).unwrap();
    let requested = discover_generic_instances("fixture-bin", binary, &known, false).unwrap();
    let test_demand = discover_generic_instances("fixture-core", core, &known, true).unwrap();
    let eager_discovered: BTreeSet<DiscoveredGenericInstance> =
        requested.union(&test_demand).cloned().collect();
    let to_planned = |instance: &DiscoveredGenericInstance| PlannedGenericInstance {
        package: instance.package.clone(),
        function: instance.function.clone(),
        type_arguments: instance.type_arguments.clone(),
    };
    let eager_instances: BTreeSet<PlannedGenericInstance> =
        eager_discovered.iter().map(to_planned).collect();
    let requested_instances: BTreeSet<PlannedGenericInstance> =
        requested.iter().map(to_planned).collect();
    let binary_references = discover_external_crate_references(binary).unwrap();
    let executable = RustArtifactFeedbackInput {
        package_input: RustCrossLayerInput {
            requested_artifact: "fixture-bin".to_string(),
            entry_package: "fixture-bin".to_string(),
            package_candidates,
            declared_dependency_packages,
            semantic_references: binary_references,
        },
        eager_instances,
        requested_instances,
    };
    (executable, test_demand.iter().map(to_planned).collect())
}

#[test]
fn artifact_feedback_joins_cargo_workspace_packages_to_fixture_generic_demand() {
    let workspace = repo_root().join("fixtures/rust-heavy-workspace");
    let core = std::fs::read_to_string(workspace.join("crates/fixture-core/src/lib.rs")).unwrap();
    let binary = std::fs::read_to_string(workspace.join("crates/fixture-bin/src/main.rs")).unwrap();
    let (demand, core_tests) = discover_fixture_demands(&workspace, &core, &binary);
    let plan = plan_rust_artifact_feedback(&demand)
        .expect("the executable's packages must include its generic provider");

    assert_eq!(
        plan.package_plan.selected_packages,
        ["fixture-bin", "fixture-core", "fixture-mid"]
            .into_iter()
            .map(str::to_string)
            .collect()
    );
    assert_eq!(plan.generic_work_plan.feedback_work.len(), 5);
    assert_eq!(plan.generic_work_plan.pruned_work.len(), 5);
    assert!(plan.generic_work_plan.feedback_work.iter().all(|work| {
        work.instance.function == "sum_generic" && work.instance.type_arguments == ["i64"]
    }));

    let sources = BTreeMap::from([(
        "fixture-core".to_string(),
        GenericProviderSource {
            path: workspace.join("crates/fixture-core/src/lib.rs"),
            text: &core,
        },
    )]);
    let eager_ir = lower_selected_generic_folds(&plan, &sources, OverflowPolicy::Checked, false)
        .expect("both source-derived instances must lower for eager work");
    let feedback_ir = lower_selected_generic_folds(&plan, &sources, OverflowPolicy::Checked, true)
        .expect("the requested source-derived instance must lower for feedback work");
    assert_eq!(eager_ir.len(), 2);
    assert_eq!(feedback_ir.len(), 1);
    assert!(feedback_ir
        .keys()
        .all(|instance| eager_ir.contains_key(instance)));
    let (_, requested_ir) = feedback_ir.first_key_value().unwrap();
    assert_eq!(requested_ir.scalar, ScalarType::I64);
    assert_eq!(requested_ir.evaluate_i64(&[12, 30]).unwrap(), 42);
    let (_, test_only_ir) = eager_ir
        .iter()
        .find(|(instance, _)| instance.type_arguments == ["i32"])
        .unwrap();
    assert_eq!(test_only_ir.evaluate_i32(&[1, 2, 3, 4]).unwrap(), 10);

    let eager_objects = generate_selected_generic_fold_objects(
        &plan,
        &eager_ir,
        false,
        NativeGenericTarget::MacOsAarch64,
    )
    .expect("eager codegen must consume both lowered instances");
    let feedback_objects = generate_selected_generic_fold_objects(
        &plan,
        &feedback_ir,
        true,
        NativeGenericTarget::MacOsAarch64,
    )
    .expect("feedback codegen must consume only the requested instance");
    assert_eq!(eager_objects.len(), 2);
    assert_eq!(feedback_objects.len(), 1);
    let (_, requested_object) = feedback_objects.first_key_value().unwrap();
    assert!(requested_object.symbol_name.ends_with("_i64"));
    assert_eq!(
        &requested_object.bytes[..4],
        &0xfeed_facfu32.to_le_bytes(),
        "selected native object must be Mach-O"
    );
    assert!(feedback_objects
        .keys()
        .all(|instance| eager_objects.contains_key(instance)));
    #[cfg(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64")
    ))]
    verify_owned_executable_graph(&plan, &workspace);

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let linux_objects = generate_selected_generic_fold_objects(
            &plan,
            &feedback_ir,
            true,
            NativeGenericTarget::LinuxX86_64,
        )
        .expect("the requested instance must be available for the Linux target");
        assert_eq!(linux_objects.len(), 1);
        let (_, linux_object) = linux_objects.first_key_value().unwrap();
        assert_eq!(linux_object.target, NativeGenericTarget::LinuxX86_64);
        assert_eq!(&linux_object.bytes[..4], b"\x7fELF");
        assert_eq!(linux_object.symbol_name, requested_object.symbol_name);
    }

    let test_plan = plan_rust_artifact_feedback(&RustArtifactFeedbackInput {
        package_input: RustCrossLayerInput {
            requested_artifact: "fixture-core-tests".into(),
            entry_package: "fixture-core".into(),
            package_candidates: demand.package_input.package_candidates,
            declared_dependency_packages: BTreeSet::new(),
            semantic_references: BTreeSet::new(),
        },
        eager_instances: demand.eager_instances,
        requested_instances: core_tests,
    })
    .expect("the core-test request must include its generic provider");
    assert_eq!(
        test_plan.package_plan.selected_packages,
        BTreeSet::from(["fixture-core".to_string()])
    );
    assert!(test_plan
        .generic_work_plan
        .feedback_work
        .iter()
        .all(|work| { work.instance.type_arguments == ["i32"] }));
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[path = "support/r2_fixture_measurement.rs"]
mod r2_fixture_measurement;
