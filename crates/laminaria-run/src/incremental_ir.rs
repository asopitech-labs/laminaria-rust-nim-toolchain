//! Resident build experiment for a closed, input-free IR entry. The entry's
//! return value is the process exit status. No general Rust/Nim driver or
//! runtime contract is inferred from source outside the requested closure.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use laminaria_ir::native_x86_64::generate_elf_x86_64_exit_object;
use laminaria_ir::validate::ValidatedProgram;
use laminaria_plan::incremental::{ActionState, IncrementalPlannerResponse};
use laminaria_plan::PlanningInput;
use serde::Serialize;

use crate::compiler_work_executor::{compute_source_snapshot_id, source_chain_actions};
use crate::incremental_executor::{run_source_revision, SlotEventKind};
use crate::incremental_session_client::IncrementalSessionClient;
use crate::reuse::hash_bytes;

#[derive(Clone, Serialize)]
pub struct FunctionIdentity {
    signature: String,
    body_with_provenance: String,
}

#[derive(Clone, Serialize)]
pub struct RevisionReport {
    source_snapshot: String,
    reason: &'static str,
    functions: BTreeMap<String, FunctionIdentity>,
    validation_retained: Vec<String>,
    executed: Vec<String>,
    status: u8,
    compiler_work_ns: BTreeMap<String, u128>,
}

struct Revision {
    validated: ValidatedProgram,
    report: RevisionReport,
}

/// One owner for an output directory and source request, with the most
/// recent successful revision retained until the next one is published.
pub struct ResidentIrBuild {
    planner: PathBuf,
    source: String,
    language: String,
    functions: Vec<String>,
    entry: String,
    output: PathBuf,
    previous: Option<Revision>,
}

impl ResidentIrBuild {
    pub fn new(
        planner: PathBuf,
        source: String,
        language: String,
        functions: Vec<String>,
        entry: String,
        output: PathBuf,
    ) -> Self {
        Self {
            planner,
            source,
            language,
            functions,
            entry,
            output,
            previous: None,
        }
    }

    pub fn build(&mut self) -> Result<RevisionReport, Box<dyn Error>> {
        let text = fs::read_to_string(&self.source)?;
        let snapshot = compute_source_snapshot_id(&text);
        if let Some(previous) = &self.previous {
            if previous.report.source_snapshot == snapshot && self.output.join("program").is_file()
            {
                let mut report = previous.report.clone();
                report.reason = "source_bytes_equal";
                report.executed.clear();
                report.compiler_work_ns.clear();
                report.validation_retained = report.functions.keys().cloned().collect();
                return Ok(report);
            }
        }

        let names: Vec<_> = self.functions.iter().map(String::as_str).collect();
        let (actions, evidence_id) = source_chain_actions(
            &self.language,
            &self.source,
            &text,
            &names,
            &self.entry,
            &[vec![]],
        );
        let validation_id = actions[1].id.clone();
        let (mut planner, initial) = IncrementalSessionClient::start(
            &self.planner,
            "source-revision",
            PlanningInput::new(vec![evidence_id.clone()], actions.clone()),
            vec![],
        )?;
        let IncrementalPlannerResponse::PlanDelta {
            changed_actions,
            diagnostic: None,
            ..
        } = initial
        else {
            return Err(format!("planner rejected source revision: {initial:?}").into());
        };
        let mut initial_known = Vec::new();
        let mut ready = Vec::new();
        for change in changed_actions {
            let action = change
                .new_action
                .ok_or("initial action has no descriptor")?;
            if !actions.contains(&action) {
                return Err("planner changed source revision action".into());
            }
            if change.to_state == Some(ActionState::Ready) {
                ready.push(action.clone());
            }
            initial_known.push(action);
        }
        let previous = self.previous.as_ref().map(|revision| &revision.validated);
        let (artifacts, execution) =
            run_source_revision(&mut planner, ready, &initial_known, previous)?;
        planner.close()?;
        if let Some((action, failure)) = execution.failures.first() {
            return Err(format!("{action}: {failure}").into());
        }
        let (validated, validation_retained) = artifacts
            .validated_of(&validation_id)
            .ok_or("planned validation produced no artifact")?;
        let outcomes = artifacts
            .evidence_of(&evidence_id)
            .ok_or("planned evaluation produced no artifact")?;
        let [outcome] = outcomes.as_slice() else {
            return Err("expected one result for the input-free entry".into());
        };
        let status = outcome.value as u8;
        let functions: BTreeMap<_, _> = validated
            .program()
            .functions
            .iter()
            .map(|(name, fact)| {
                let widths: Vec<_> = fact.params.iter().map(|(_, width)| width).collect();
                // These diagnostic hashes are scoped to this compiler build.
                // Validation reuse compares the typed facts directly.
                let signature =
                    hash_bytes(format!("{name:?} {widths:?} {:?}", fact.return_width).as_bytes());
                let body_with_provenance = hash_bytes(format!("{:?}", fact.body).as_bytes());
                (
                    name.clone(),
                    FunctionIdentity {
                        signature,
                        body_with_provenance,
                    },
                )
            })
            .collect();
        let reason = self.previous.as_ref().map_or("cold", |previous| {
            if previous.report.source_snapshot == snapshot {
                "missing_executable"
            } else if previous.report.functions.len() != functions.len()
                || functions.iter().any(|(name, identity)| {
                    previous
                        .report
                        .functions
                        .get(name)
                        .map(|old| &old.signature)
                        != Some(&identity.signature)
                })
            {
                "signature_changed"
            } else {
                "source_changed_signatures_equal"
            }
        });

        let mut executed = Vec::new();
        let mut compiler_work_ns = BTreeMap::new();
        for event in execution
            .slot_events
            .iter()
            .filter(|event| event.kind == SlotEventKind::Acquired)
        {
            let action = actions
                .iter()
                .find(|action| action.id == event.action_id)
                .ok_or("executor ran an action outside the request")?;
            let end = execution
                .slot_released_at(&action.id)
                .ok_or("missing slot release")?;
            executed.push(action.command_identity.clone());
            compiler_work_ns.insert(action.command_identity.clone(), (end - event.at).as_nanos());
        }
        fs::create_dir_all(&self.output)?;
        let object = self.output.join("entry.pending.o");
        let staging = self.output.join("program.pending");
        let linked = (|| {
            fs::write(&object, generate_elf_x86_64_exit_object(status)?)?;
            if !Command::new("ld")
                .arg("-o")
                .arg(&staging)
                .arg(&object)
                .status()?
                .success()
            {
                return Err("GNU ld failed to link owned exit object".into());
            }
            fs::remove_file(&object)?;
            fs::rename(&staging, self.output.join("program"))?;
            Ok::<_, Box<dyn Error>>(())
        })();
        if linked.is_err() {
            // Only the pending paths belong to this attempt. A prior
            // successful executable and its IR are still available.
            let _ = fs::remove_file(&object);
            let _ = fs::remove_file(&staging);
        }
        linked?;
        executed.extend(["emit_exit_object".into(), "ld".into()]);
        let report = RevisionReport {
            source_snapshot: snapshot,
            reason,
            functions,
            validation_retained,
            executed,
            status,
            compiler_work_ns,
        };
        self.previous = Some(Revision {
            validated,
            report: report.clone(),
        });
        Ok(report)
    }
}
