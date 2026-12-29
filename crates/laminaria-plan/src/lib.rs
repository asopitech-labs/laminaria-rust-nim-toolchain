//! `PlanningInput -> ExecutionPlan` contract and Nim Planning Kernel
//! subprocess client for LAMINARIA (issue #8), the Rust half of
//! `nim-planner/`. See `docs/04-guides/self-build.md` for the full protocol.

pub mod compiler_work;
pub mod dependency_graph;
pub mod incremental;
pub mod nim_planner_client;
pub mod obligation_lifecycle;
pub mod physical_work;
pub mod plan_integrity;
pub mod rust_cross_layer;
pub mod types;
pub mod validate;

pub use compiler_work::{
    discover_source_dependencies_artifact_id, evaluate_evidence_artifact_id,
    lower_source_artifact_id, transform_function_artifact_id, validate_ir_artifact_id,
    CompilerWorkDescriptor, ResourceRequest, SourceProvenanceRef, TransformKind,
    TransformParameters, COMPILER_WORK_SCHEMA_VERSION,
};
pub use nim_planner_client::{
    call_default_planner, call_planner, find_planner_binary, PlannerCallError,
};
pub use types::{
    Action, ActionKind, ArtifactRef, ExecutionPlan, PlanOutcome, PlanRejection, PlanningInput,
    RejectionReasonKind, PLAN_SCHEMA_VERSION, PRODUCED_BY,
};
pub use validate::{validate, ValidationError};

/// Builds the planner input for one LLVM link closure. Each compile action's
/// declared inputs name its direct dependencies. The executor interprets its
/// command identity as a versioned unit declaration.
pub fn llvm_link_planning_input(mut units: Vec<Action>, output: &str) -> PlanningInput {
    let inputs = units.iter().flat_map(|unit| unit.outputs.clone()).collect();
    units.push(Action {
        id: format!("a12:{output}"),
        kind: ActionKind::LlvmLink,
        command_identity: "llvm-link-v1".into(),
        inputs,
        outputs: vec![ArtifactRef::declared(output)],
        compiler_work: None,
    });
    PlanningInput::new(vec![output.into()], units)
}
