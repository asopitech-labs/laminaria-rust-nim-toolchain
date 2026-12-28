//! Opt-in matched resource experiment for the locked R0 executable.

use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::Command;

use laminaria_fingerprint::{doctor, exec};
use laminaria_plan::ExecutionPlan;
use laminaria_run::compiler_work_executor::{
    build_execution_receipt, run_compiler_work_plan_with_dispatch_trace,
    validate_execution_receipt, ArtifactStore, CompilerWorkExecutionReceipt,
};
use laminaria_run::types::{ProbeLevel, RootCommand};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    assert_pruned_test_fold, build_fixture_planner, discover_fixture_demands, fixture_native_input,
    fixture_oracle, fixture_source_paths, repo_root, run_published_fixture, validated_fixture_plan,
};

const REQUESTED: &str = "fixture-bin";
const WORKER: &str = "r2_fixture_measurement::measure_fixture_bin_sample";
const PAIRS: usize = 8;
const CPU_BUDGET: usize = 2;

#[derive(Serialize, Deserialize)]
struct SampleEvidence {
    plan: ExecutionPlan,
    receipt: CompilerWorkExecutionReceipt,
}

fn write_json(path: &Path, value: &impl Serialize) {
    serde_json::to_writer_pretty(fs::File::create(path).unwrap(), value).unwrap();
}

#[test]
#[ignore = "worker started by the matched R2 experiment"]
fn measure_fixture_bin_sample() {
    let Some(sample) = std::env::var_os("LAMINARIA_R2_SAMPLE").map(PathBuf::from) else {
        return;
    };
    let planner = PathBuf::from(std::env::var_os("LAMINARIA_R2_PLANNER").unwrap());
    let feedback = match std::env::var("LAMINARIA_R2_MODE").unwrap().as_str() {
        "eager" => false,
        "feedback" => true,
        mode => panic!("unknown R2 mode: {mode}"),
    };
    let workspace = repo_root().join("fixtures/rust-heavy-workspace");
    let paths = fixture_source_paths(&workspace);
    let core = fs::read_to_string(&paths[0]).unwrap();
    let binary = fs::read_to_string(&paths[2]).unwrap();
    let (demand, _) = discover_fixture_demands(&workspace, &core, &binary);
    let demand = laminaria_plan::rust_cross_layer::plan_rust_artifact_feedback(&demand).unwrap();
    let input = fixture_native_input(&demand, &paths, &binary, feedback);
    let plan = validated_fixture_plan(&planner, &input);
    let mut store = ArtifactStore::new();
    let (result, successful) = run_compiler_work_plan_with_dispatch_trace(
        &plan,
        &mut store,
        NonZeroUsize::new(CPU_BUDGET).unwrap(),
    );
    result.unwrap();
    let selected = plan.actions.keys().cloned().collect();
    assert_eq!(successful, selected);
    let receipt = build_execution_receipt(&plan, selected, successful, &store);
    validate_execution_receipt(&plan, &receipt, REQUESTED).unwrap();
    let bytes = store.native_executable(REQUESTED).unwrap();
    let stdout = run_published_fixture(&sample, bytes);
    fs::write(sample.join("fixture.stdout"), stdout).unwrap();
    write_json(
        &sample.join("actions.json"),
        &SampleEvidence { plan, receipt },
    );
}

#[test]
#[ignore = "opt-in repeated Linux resource measurement; set LAMINARIA_R2_RESULTS"]
fn measure_r2_fixture_bin() {
    let root = repo_root();
    let output = root.join(std::env::var_os("LAMINARIA_R2_RESULTS").unwrap());
    fs::create_dir(&output).expect("R2 output directory must be new");
    let output = output.canonicalize().unwrap();
    let workspace = root.join("fixtures/rust-heavy-workspace");
    let oracle = fixture_oracle(&workspace);
    fs::write(output.join("oracle.stdout"), &oracle).unwrap();
    let planner = build_fixture_planner(&output);
    let harness = std::env::current_exe().unwrap();
    let doctor = doctor::build(&root.join("toolchains.lock.toml"), &root);
    assert!(doctor.lock_load_error.is_none());
    let identify = |tool: &Path| {
        let path = tool.canonicalize().unwrap();
        json!({ "path": path, "sha256": exec::sha256_file(&path).unwrap() })
    };
    let version = |tool: &Path| {
        let output = Command::new(tool).arg("--version").output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let cargo = exec::which("cargo").unwrap();
    let cc = Path::new("/usr/bin/cc");
    write_json(
        &output.join("experiment.json"),
        &json!({
            "schema_version": 1,
            "requested_artifact": REQUESTED,
            "cpu_budget": CPU_BUDGET,
            "pairs": PAIRS,
            "harness": identify(&harness),
            "planner": identify(&planner),
            "cargo_version": version(&cargo),
            "link_driver": identify(cc),
            "link_driver_version": version(cc),
            "preparation": "Cargo oracle and Nim planner built once outside timed runs",
            "cache_state": "fresh worker and ArtifactStore per sample; OS page cache uncontrolled",
            "scope": "worker startup, discovery, planning, dispatch, link, exact artifact execution, evidence writes"
        }),
    );

    for pair in 0..PAIRS {
        let modes = if pair % 2 == 0 {
            ["eager", "feedback"]
        } else {
            ["feedback", "eager"]
        };
        let pair_dir = output.join(format!("pair-{pair:02}"));
        fs::create_dir(&pair_dir).unwrap();
        let mut plans = Vec::new();
        for mode in modes {
            let sample = pair_dir.join(mode);
            fs::create_dir(&sample).unwrap();
            let command = RootCommand {
                program: harness.to_str().unwrap().into(),
                args: ["--ignored", "--exact", WORKER].map(String::from).to_vec(),
                cwd: Some(root.clone()),
                env_overrides: [
                    (
                        "LAMINARIA_R2_SAMPLE".into(),
                        sample.to_str().unwrap().into(),
                    ),
                    (
                        "LAMINARIA_R2_PLANNER".into(),
                        planner.to_str().unwrap().into(),
                    ),
                    ("LAMINARIA_R2_MODE".into(), mode.into()),
                    ("TMPDIR".into(), sample.to_str().unwrap().into()),
                ]
                .into(),
            };
            let (run, run_dir) = laminaria_run::run_and_record_with_doctor(
                &doctor,
                &sample,
                "rust-heavy-workspace",
                mode,
                Some(REQUESTED.into()),
                command,
                ProbeLevel::Level1ProcessResource,
                &[sample.join(REQUESTED)],
            )
            .unwrap();
            let process = &run.process_trace.processes[0];
            assert!(process.exit_status.as_ref().unwrap().success, "{run_dir:?}");
            let usage = &process.resource_usage;
            assert!(process.end_elapsed_ns.unwrap() >= process.start_elapsed_ns);
            assert!(usage.user_cpu_seconds.is_some());
            assert!(usage.system_cpu_seconds.is_some());
            assert!(usage.peak_rss_bytes.unwrap() > 0);
            assert_eq!(fs::read(sample.join("fixture.stdout")).unwrap(), oracle);
            let evidence: SampleEvidence =
                serde_json::from_reader(fs::File::open(sample.join("actions.json")).unwrap())
                    .unwrap();
            validate_execution_receipt(&evidence.plan, &evidence.receipt, REQUESTED).unwrap();
            assert_eq!(
                evidence.receipt.successful_actions,
                evidence.plan.actions.keys().cloned().collect()
            );
            plans.push(evidence.plan);
        }
        if modes[0] == "feedback" {
            plans.swap(0, 1);
        }
        assert_pruned_test_fold(&plans[0], &plans[1]);
    }
    fs::write(
        output.join("complete"),
        b"R0 oracle and paired dispatch checks passed\n",
    )
    .unwrap();
}
