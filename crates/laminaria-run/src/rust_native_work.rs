//! Owned native work for the input-free Rust entry subset.

use std::collections::BTreeMap;
use std::path::Path;

use laminaria_ir::rust_generic_demand::RustGenericInstance as SourceInstance;
use laminaria_ir::rust_generic_fold::{lower_generic_fold, GenericFoldIr, OverflowPolicy};
use laminaria_plan::rust_cross_layer::{
    RustArtifactFeedbackPlan, RustExecutionWork, RustGenericInstance, RustGenericWorkStage,
};
use laminaria_plan::{Action, ActionKind, ArtifactRef, PlanningInput};
use serde::{Deserialize, Serialize};

use crate::compiler_work_executor::compute_source_snapshot_id;
use crate::rust_entry_semantic_bridge::{
    generate_entry_object, link_entry_objects, specialize_rust_entry, RustSourceSnapshot,
};
use crate::rust_generic_semantic_bridge::{
    generate_generic_fold_object, NativeGenericObject, NativeGenericTarget,
};

#[derive(Deserialize, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum NativeWorkV1 {
    LowerFold {
        package: String,
        function: String,
        type_arguments: Vec<String>,
        snapshot: String,
    },
    GenerateFold {
        target: NativeGenericTarget,
    },
    SpecializeEntry {
        snapshots: [String; 3],
    },
    LinkExecutable,
}

#[derive(Clone)]
pub(crate) enum NativeArtifact {
    Fold(GenericFoldIr),
    GenericObject(NativeGenericObject),
    EntryObject(Vec<u8>),
    Executable(Vec<u8>),
}

fn source(snapshot: &RustSourceSnapshot<'_>) -> Result<ArtifactRef, String> {
    snapshot
        .path
        .to_str()
        .map(ArtifactRef::source)
        .ok_or_else(|| format!("non-UTF-8 source path: {:?}", snapshot.path))
}

fn native_action(work: &NativeWorkV1, inputs: Vec<ArtifactRef>, output: Option<&str>) -> Action {
    let command_identity = serde_json::to_string(work).expect("serialize native operation");
    let identity = serde_json::to_string(&("rust-native-v1", &command_identity, &inputs, output))
        .expect("serialize native action identity");
    let id = format!("rust-native:{}", compute_source_snapshot_id(&identity));
    let outputs = vec![ArtifactRef::declared(output.unwrap_or(&id))];
    Action {
        id,
        kind: ActionKind::RustNative,
        command_identity,
        inputs,
        outputs,
        compiler_work: None,
    }
}

/// Build the same native chain for eager and feedback planning. The eager
/// demand adds the generic Codegen roots selected by the eager inventory.
/// Feedback instead roots the graph only at the requested executable.
pub fn rust_native_planning_input(
    plan: &RustArtifactFeedbackPlan,
    core_package: &str,
    core: RustSourceSnapshot<'_>,
    middle: RustSourceSnapshot<'_>,
    binary: RustSourceSnapshot<'_>,
    target: NativeGenericTarget,
    feedback: bool,
) -> Result<PlanningInput, String> {
    let mut actions = Vec::new();
    let mut action_work = BTreeMap::new();
    let mut entry_dependencies = None;
    for work in &plan.generic_work_plan.eager_work {
        if work.stage != RustGenericWorkStage::Codegen {
            continue;
        }
        let instance = &work.instance;
        if instance.package != core_package {
            return Err(format!(
                "no native provider source for {:?}",
                instance.package
            ));
        }
        let lower = native_action(
            &NativeWorkV1::LowerFold {
                package: instance.package.clone(),
                function: instance.function.clone(),
                type_arguments: instance.type_arguments.clone(),
                snapshot: compute_source_snapshot_id(core.text),
            },
            vec![source(&core)?],
            None,
        );
        let codegen = native_action(
            &NativeWorkV1::GenerateFold { target },
            lower.outputs.clone(),
            None,
        );
        action_work.insert(codegen.id.clone(), RustExecutionWork::Generic(work.clone()));
        if plan.generic_work_plan.feedback_work.contains(work) {
            if instance.function != "sum_generic" || instance.type_arguments != ["i64"] {
                return Err(format!(
                    "unsupported generic requirement for native entry: {instance:?}"
                ));
            }
            entry_dependencies = Some((lower.outputs[0].clone(), codegen.outputs[0].clone()));
        }
        actions.extend([lower, codegen]);
    }

    let (fold, generic_object) = entry_dependencies
        .ok_or_else(|| "entry requires a feedback-selected sum_generic<i64>".to_string())?;
    let entry = native_action(
        &NativeWorkV1::SpecializeEntry {
            snapshots: [&core, &middle, &binary].map(|item| compute_source_snapshot_id(item.text)),
        },
        vec![
            source(&core)?,
            source(&middle)?,
            source(&binary)?,
            fold,
            generic_object.clone(),
        ],
        None,
    );
    let requested = &plan.package_plan.requested_artifact;
    let link = native_action(
        &NativeWorkV1::LinkExecutable,
        vec![entry.outputs[0].clone(), generic_object],
        Some(requested),
    );
    actions.extend([entry, link]);
    let mut demanded = vec![requested.clone()];
    if !feedback {
        demanded.extend(plan.select_action_ids(&action_work, false));
    }
    Ok(PlanningInput::new(demanded, actions))
}

fn read_source(input: &ArtifactRef, snapshot: &str) -> Result<String, String> {
    let ArtifactRef::Source { path } = input else {
        return Err("expected native source input".into());
    };
    let text = std::fs::read_to_string(path).map_err(|error| format!("read {path}: {error}"))?;
    if compute_source_snapshot_id(&text) != snapshot {
        return Err(format!("native source snapshot changed: {path}"));
    }
    Ok(text)
}

pub(crate) fn execute(
    action: &Action,
    get: impl Fn(&ArtifactRef) -> Option<NativeArtifact>,
) -> Result<NativeArtifact, String> {
    let work = serde_json::from_str(&action.command_identity)
        .map_err(|error| format!("invalid native operation: {error}"))?;
    let output = match (&work, action.outputs.as_slice()) {
        (NativeWorkV1::LinkExecutable, [ArtifactRef::Declared { artifact_id }]) => {
            Some(artifact_id.as_str())
        }
        _ => None,
    };
    if native_action(&work, action.inputs.clone(), output) != *action {
        return Err(
            "native action identity does not match its operation, inputs and output".into(),
        );
    }
    let malformed = || "invalid native operation inputs".to_string();
    match (work, action.inputs.as_slice()) {
        (
            NativeWorkV1::LowerFold {
                package,
                function,
                type_arguments,
                snapshot,
            },
            [input @ ArtifactRef::Source { path }],
        ) => lower_generic_fold(
            Path::new(path),
            &read_source(input, &snapshot)?,
            &SourceInstance {
                package,
                function,
                type_arguments,
            },
            OverflowPolicy::Checked,
        )
        .map(NativeArtifact::Fold)
        .map_err(|error| error.to_string()),
        (NativeWorkV1::GenerateFold { target }, [fold]) => {
            let Some(NativeArtifact::Fold(ir)) = get(fold) else {
                return Err(malformed());
            };
            let instance = RustGenericInstance {
                package: ir.package.clone(),
                function: ir.function.clone(),
                type_arguments: vec![match ir.scalar {
                    laminaria_ir::rust_generic_fold::ScalarType::I32 => "i32",
                    laminaria_ir::rust_generic_fold::ScalarType::I64 => "i64",
                }
                .into()],
            };
            generate_generic_fold_object(&instance, &ir, target)
                .map(NativeArtifact::GenericObject)
                .map_err(|error| error.to_string())
        }
        (
            NativeWorkV1::SpecializeEntry { snapshots },
            [core @ ArtifactRef::Source { path: core_path }, middle @ ArtifactRef::Source { path: middle_path }, binary @ ArtifactRef::Source { path: binary_path }, fold, object],
        ) => {
            let (Some(NativeArtifact::Fold(ir)), Some(NativeArtifact::GenericObject(object))) =
                (get(fold), get(object))
            else {
                return Err(malformed());
            };
            let specialized = specialize_rust_entry(
                RustSourceSnapshot {
                    path: Path::new(core_path),
                    text: &read_source(core, &snapshots[0])?,
                },
                RustSourceSnapshot {
                    path: Path::new(middle_path),
                    text: &read_source(middle, &snapshots[1])?,
                },
                RustSourceSnapshot {
                    path: Path::new(binary_path),
                    text: &read_source(binary, &snapshots[2])?,
                },
                &ir,
            )
            .map_err(|error| error.to_string())?;
            generate_entry_object(&specialized, &object)
                .map(NativeArtifact::EntryObject)
                .map_err(|error| error.to_string())
        }
        (NativeWorkV1::LinkExecutable, [entry, generic]) => {
            let (
                Some(NativeArtifact::EntryObject(entry)),
                Some(NativeArtifact::GenericObject(generic)),
            ) = (get(entry), get(generic))
            else {
                return Err(malformed());
            };
            link(&entry, &generic).map(NativeArtifact::Executable)
        }
        _ => Err(malformed()),
    }
}

fn link(entry: &[u8], generic: &NativeGenericObject) -> Result<Vec<u8>, String> {
    let supported = match generic.target {
        NativeGenericTarget::MacOsAarch64 => {
            cfg!(all(target_os = "macos", target_arch = "aarch64"))
        }
        NativeGenericTarget::LinuxX86_64 => cfg!(all(target_os = "linux", target_arch = "x86_64")),
    };
    if !supported {
        return Err(format!(
            "owned final link requires a {:?} host",
            generic.target
        ));
    }
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_LINK: AtomicU64 = AtomicU64::new(0);
    let directory = loop {
        let sequence = NEXT_LINK.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "laminaria-native-{}-{sequence}",
            std::process::id()
        ));
        match std::fs::create_dir(&path) {
            Ok(()) => break path,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("create native link directory: {error}")),
        }
    };
    let result = link_entry_objects(entry, generic, &directory.join("executable"))
        .map_err(|error| error.to_string())
        .and_then(|artifact| std::fs::read(artifact.executable).map_err(|error| error.to_string()));
    let cleanup = std::fs::remove_dir_all(directory);
    let bytes = result?;
    cleanup.map_err(|error| format!("clean native link directory: {error}"))?;
    Ok(bytes)
}

pub(crate) fn is_link_action(action: &Action) -> bool {
    matches!(
        serde_json::from_str(&action.command_identity),
        Ok(NativeWorkV1::LinkExecutable)
    )
}
