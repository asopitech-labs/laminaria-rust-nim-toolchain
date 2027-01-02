//! Native generation-plan differences after typed analysis, before LLVM.
use super::artifact::{artifact_codegen, plan_shared_jobs, private_executable_entries, Emission};
use super::native_demand::fusion_inputs;
use super::*;
use laminaria_ir::ra_frontend::typed::{self, ArtifactKind};

/// Differences between two typed generation plans.
#[derive(Debug, Default)]
pub struct NativeImpact {
    /// Changed item inputs before the artifact-specific native projection.
    pub items: BTreeSet<String>,
    /// Symbols whose native work product can change, appear, or disappear.
    pub objects: BTreeSet<String>,
    pub artifacts: BTreeSet<String>,
    pub tests: BTreeSet<String>,
    /// A proof or retained reference set would have to be obtained from LLVM.
    pub unresolved_native_demand: bool,
}

#[derive(PartialEq, Eq)]
struct ArtifactPlan {
    kind: u8,
    adapter: Fingerprint,
    objects: BTreeMap<String, Fingerprint>,
}

struct NativePlan {
    artifacts: BTreeMap<String, ArtifactPlan>,
    objects: BTreeMap<String, Fingerprint>,
    uncertain_objects: BTreeSet<String>,
    uncertain_artifacts: BTreeSet<String>,
}

impl ItemHandoff {
    /// Analyze both revisions and compare their plans before sending items to LLVM.
    ///
    /// Both versions are shared typed graphs. The candidate may reuse the
    /// old A6 receipts while resolving its source. Use `Snapshot::predict_impact`
    /// for a source-level query that can run before typed analysis.
    pub fn predict_typed_impact(
        &self,
        source: &typed::Snapshot,
        previous: &typed::Cache,
        budget: u64,
    ) -> io::Result<NativeImpact> {
        let old = previous.active_analysis()?;
        let proposed = source.analyze_proposed(budget, previous)?;
        let items = changed_keys(
            &self.typed_item_inputs(&old)?,
            &self.typed_item_inputs(&proposed)?,
        );
        let before = self.native_plan(&old)?;
        let after = self.native_plan(&proposed)?;
        let mut objects = changed_keys(&before.objects, &after.objects);
        let mut artifacts = changed_keys(&before.artifacts, &after.artifacts);
        let unresolved_native_demand = (!before.uncertain_artifacts.is_empty()
            || !after.uncertain_artifacts.is_empty())
            && (!items.is_empty() || !objects.is_empty() || !artifacts.is_empty());
        if unresolved_native_demand {
            objects.extend(
                before
                    .uncertain_objects
                    .into_iter()
                    .chain(after.uncertain_objects),
            );
            artifacts.extend(
                before
                    .uncertain_artifacts
                    .into_iter()
                    .chain(after.uncertain_artifacts),
            );
        }
        let tests = artifacts
            .iter()
            .filter(|name| {
                [old.artifacts.get(*name), proposed.artifacts.get(*name)]
                    .into_iter()
                    .flatten()
                    .any(|roots| matches!(roots.kind, ArtifactKind::Test))
            })
            .cloned()
            .collect();
        Ok(NativeImpact {
            items,
            objects,
            artifacts,
            tests,
            unresolved_native_demand,
        })
    }

    fn typed_item_inputs(
        &self,
        analysis: &typed::Analysis,
    ) -> io::Result<BTreeMap<String, Fingerprint>> {
        let graph = analysis
            .graph
            .codegen_items(self.typed_codegen == TypedCodegenProfile::Optimized)?;
        let nodes = graph.items().keys().map(String::as_str).collect();
        let mut snapshot = Snapshot::default();
        Self::describe_items(&graph, &nodes, Packs::fact_address, &mut snapshot)?;
        Ok(snapshot
            .symbols
            .into_iter()
            .map(|(key, symbol)| (key, symbol.a9))
            .collect())
    }

    fn native_plan(&self, analysis: &typed::Analysis) -> io::Result<NativePlan> {
        let optimized = self.typed_codegen == TypedCodegenProfile::Optimized;
        let closed = self.objcopy.is_some()
            && analysis
                .artifacts
                .values()
                .all(|roots| roots.kind.is_executable());
        let graph = artifact_codegen(analysis, optimized, closed)?;
        let nodes = graph.reachable_from(
            analysis
                .artifacts
                .values()
                .flat_map(|roots| roots.exports.values().map(String::as_str)),
        )?;
        let mut snapshot = Snapshot {
            llvm: self.llvm,
            ..Snapshot::default()
        };
        Self::describe_items(&graph, &nodes, Packs::fact_address, &mut snapshot)?;
        let private = if graph.shares_bodies() {
            private_executable_entries(&graph, &nodes, &analysis.artifacts)
        } else {
            BTreeSet::new()
        };
        let emissions = analysis
            .artifacts
            .iter()
            .map(|(name, roots)| {
                let entry = roots
                    .exports
                    .get("main")
                    .map(String::as_str)
                    .filter(|name| private.contains(name));
                Emission::new(&graph, roots, &snapshot, entry).map(|emission| (name, emission))
            })
            .collect::<io::Result<BTreeMap<_, _>>>()?;
        let fusion = if optimized {
            fusion_inputs(&graph, &analysis.artifacts)?
        } else {
            None
        };
        let roots = fusion
            .as_ref()
            .into_iter()
            .flat_map(|fusion| fusion.possible_roots(&graph))
            .collect::<Vec<_>>();
        let may_fuse = !roots.is_empty();
        let mut uncertain_artifacts = roots
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect::<BTreeSet<_>>();
        let mut uncertain_objects = graph
            .reachable_from(roots.iter().map(|(_, root)| *root))?
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        let mut regrouped = BTreeSet::new();
        let mut objects = BTreeMap::new();
        if optimized {
            for job in plan_shared_jobs(
                &graph,
                analysis,
                &emissions,
                closed,
                &snapshot,
                &mut Vec::new(),
            )?
            .0
            {
                for member in job.members {
                    objects.insert(member.to_owned(), job.key);
                    if may_fuse {
                        regrouped.insert(member.to_owned());
                    }
                }
            }
        }
        let mut artifacts = BTreeMap::new();
        for (name, emission) in emissions {
            if let Some(entry) = emission.entry {
                objects.insert(entry.to_owned(), emission.action);
                if may_fuse {
                    regrouped.insert(entry.to_owned());
                }
            }
            let mut linked = BTreeMap::new();
            for symbol in emission
                .members
                .iter()
                .copied()
                .map(std::borrow::Cow::Borrowed)
                .chain(
                    emission
                        .statics
                        .iter()
                        .map(|name| std::borrow::Cow::Owned(format!("static {name}"))),
                )
            {
                let action = *objects.entry(symbol.to_string()).or_insert_with(|| {
                    Job::new(
                        vec![symbol.as_ref()],
                        &snapshot,
                        &self.llvm,
                        Some(self.typed_codegen),
                    )
                    .key
                });
                linked.insert(symbol.into_owned(), action);
            }
            artifacts.insert(
                name.clone(),
                ArtifactPlan {
                    kind: match analysis.artifacts[name].kind {
                        ArtifactKind::Bin => 0,
                        ArtifactKind::Test => 1,
                        ArtifactKind::Cdylib => 2,
                        ArtifactKind::Staticlib => 3,
                    },
                    adapter: emission.action,
                    objects: linked,
                },
            );
        }
        // Fused mode bypasses packing and the private entry adapter.
        // Other artifacts keep their own demands. Include only users of a
        // work product whose grouping or entry adapter may switch modes.
        for (name, plan) in &artifacts {
            if plan.objects.keys().any(|member| regrouped.contains(member)) {
                uncertain_artifacts.insert(name.clone());
            }
        }
        uncertain_objects.extend(regrouped);
        Ok(NativePlan {
            artifacts,
            objects,
            uncertain_objects,
            uncertain_artifacts,
        })
    }
}

fn changed_keys<T: Eq>(
    before: &BTreeMap<String, T>,
    after: &BTreeMap<String, T>,
) -> BTreeSet<String> {
    before
        .keys()
        .chain(after.keys())
        .filter(|key| before.get(*key) != after.get(*key))
        .cloned()
        .collect()
}
