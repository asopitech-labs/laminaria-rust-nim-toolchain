//! Pre-build reverse lookup over the published typed graph.
use super::super::{ArtifactKind, Snapshot};
use super::*;

mod namespace;
mod native_reads;

#[derive(Debug, Default, Serialize)]
pub struct ImpactReport {
    pub items: BTreeSet<String>,
    pub objects: BTreeSet<String>,
    /// Callers that may require a candidate with the given complete identity.
    pub candidate_items: BTreeMap<String, BTreeSet<String>>,
    /// Recorded callers whose proposed names cannot determine an instance.
    pub unresolved_names: BTreeMap<String, BTreeSet<String>>,
    /// Resolved declarations whose edited uses may require any substitution.
    /// The values are the affected callers. Query membership with affects_item
    /// or affects_object when enumerating symbols from another graph.
    pub unresolved_instances: BTreeMap<String, BTreeSet<String>>,
    pub explanation: ImpactExplanation,
    pub callers: BTreeSet<String>,
    pub artifacts: BTreeMap<String, ArtifactKind>,
    pub tests: BTreeSet<String>,
    pub unknown_test_coverage: BTreeSet<String>,
    /// Executable producers and readers of a potentially changed native ABI.
    pub execution_abi: BTreeSet<String>,
    pub exports: BTreeMap<String, BTreeSet<String>>,
    /// Changed, source-resolved call edges in the proposed A6/A7 demand graph.
    pub call_edges: BTreeMap<String, CallEdgeDelta>,
    /// Source scopes where the previous graph cannot enumerate new items.
    pub unresolved_scopes: BTreeSet<String>,
    /// Library requests whose proposed export sets need name resolution.
    pub unresolved_exports: BTreeSet<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct ImpactExplanation {
    seeds: BTreeMap<String, Vec<&'static str>>,
    readers: BTreeMap<String, BTreeSet<String>>,
    shared_producers: BTreeSet<String>,
    prior_calls_with_unresolved_native_demand: BTreeMap<String, BTreeSet<String>>,
    object_partition_fallback: BTreeSet<String>,
    object_alias_rebinding: BTreeSet<String>,
    object_result_dependencies: BTreeSet<String>,
    object_inline_homes: BTreeSet<String>,
    artifact_roots: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Debug, Default, Serialize)]
pub struct CallEdgeDelta {
    pub added: BTreeSet<String>,
    pub removed: BTreeSet<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct TestSelection {
    pub selected: BTreeSet<String>,
    pub unknown_coverage: BTreeSet<String>,
}

impl ImpactReport {
    pub fn affects_item(&self, symbol: &str) -> bool {
        self.items.contains(symbol) || self.affects_instance_family(symbol)
    }

    pub fn affects_object(&self, symbol: &str) -> bool {
        self.objects.contains(symbol) || self.affects_instance_family(symbol)
    }

    /// Whether a declaration-wide prediction covers this complete instance ID.
    pub fn affects_instance_family(&self, symbol: &str) -> bool {
        symbol
            .split_once("::<")
            .is_some_and(|(declaration, _)| self.unresolved_instances.contains_key(declaration))
    }

    /// Coverage rows must be complete records from the previous revision.
    /// An omitted test has unknown coverage and is selected for safety.
    pub fn select_tests(
        &self,
        tests: impl IntoIterator<Item = String>,
        coverage: &BTreeMap<String, BTreeSet<String>>,
    ) -> TestSelection {
        let mut report = TestSelection::default();
        for test in tests {
            match coverage.get(&test) {
                None => {
                    report.unknown_coverage.insert(test.clone());
                    report.selected.insert(test);
                }
                Some(reads)
                    if self.tests.contains(&test)
                        || reads.iter().any(|name| self.affects_item(name)) =>
                {
                    report.selected.insert(test);
                }
                Some(_) => {}
            }
        }
        report
    }
}

impl Snapshot {
    /// Query the previous A6/A7 graph against proposed sources and demands.
    /// Resolve proposed names and keep prior targets for type-dependent calls.
    pub fn predict_impact(&self, previous: &Cache) -> io::Result<ImpactReport> {
        let proposed = Inputs::capture(&self.0.crates, Some(previous.inputs()), &mut Vec::new())?;
        let changes = proposed.changes(previous.inputs(), &BTreeSet::new());
        let items = participating_items(previous, &self.0.artifacts);
        let requests_changed = self
            .0
            .artifacts
            .iter()
            .any(|(name, request)| previous.active_request(name) != Some(request))
            || previous.requests.keys().any(|name| {
                previous.active_request(name).is_some() && !self.0.artifacts.contains_key(name)
            });
        let projection = if &proposed != previous.inputs() || requests_changed {
            Some(namespace::Projection::for_snapshot(
                self,
                previous,
                &changes.scopes,
            )?)
        } else {
            None
        };
        let mut report = predict(
            previous,
            &proposed,
            &self.0.artifacts,
            changes,
            items,
            projection,
        );
        let tests: BTreeSet<_> = previous
            .requests
            .keys()
            .chain(self.0.artifacts.keys())
            .filter(|name| {
                [previous.active_request(name), self.0.artifacts.get(*name)]
                    .into_iter()
                    .flatten()
                    .any(|request| matches!(request, Artifact::Test(_)))
            })
            .cloned()
            .collect();
        report.tests = tests
            .iter()
            .filter(|&name| previous.active_request(name) != self.0.artifacts.get(name))
            .cloned()
            .collect();
        let selected = report.select_tests(tests, &previous.test_coverage);
        report.tests = selected.selected;
        report.unknown_test_coverage = selected.unknown_coverage;
        Ok(report)
    }
}

fn predict(
    previous: &Cache,
    proposed: &Inputs,
    requests: &BTreeMap<String, Artifact>,
    changes: super::Changes,
    items: BTreeSet<&str>,
    projection: Option<namespace::Projection>,
) -> ImpactReport {
    let old = previous.inputs();
    let mut reverse = BTreeMap::<&str, Vec<&str>>::new();
    let mut roots = Vec::new();
    let mut explanation = ImpactExplanation::default();
    let no_projection = namespace::Projection::default();
    let proposed_graph = projection.as_ref().unwrap_or(&no_projection);
    let signature_edits = changes.scopes.is_empty()
        && changes.narrow.is_empty()
        && !changes.items.is_empty()
        && changes.items.values().all(|delta| {
            delta.visibility.is_empty()
                && delta.methods.is_empty()
                && delta.receivers.is_empty()
                && !delta.exports_changed
        });
    let erased_readers: BTreeSet<&str> = if signature_edits {
        proposed_graph
            .items
            .iter()
            .filter_map(|(name, reader)| {
                let prior = previous.items.get(name)?;
                (reader.complete
                    && reader.unchanged_erased_reader
                    && reader.callees == prior.evidence.callees
                    && reader.callees.iter().all(|callee| {
                        proposed_graph
                            .items
                            .get(callee)
                            .is_some_and(|callee| callee.inert_scalar_body)
                    }))
                .then_some(name.as_str())
            })
            .collect()
    } else {
        BTreeSet::new()
    };
    let mut edge_deltas = BTreeMap::new();
    let mut targets = BTreeSet::new();
    for (name, item) in &proposed_graph.items {
        let old = previous.items.get(name);
        let no_callees = BTreeSet::new();
        let old_callees = old.map_or(&no_callees, |old| &old.evidence.callees);
        let added = item
            .callees
            .difference(old_callees)
            .cloned()
            .collect::<BTreeSet<_>>();
        let removed = if item.complete {
            old_callees
                .difference(&item.callees)
                .cloned()
                .collect::<BTreeSet<_>>()
        } else {
            BTreeSet::new()
        };
        for callee in &item.callees {
            reverse.entry(callee).or_default().push(name);
        }
        if !added.is_empty() || !removed.is_empty() {
            roots.push(name.as_str());
            explanation
                .seeds
                .entry(name.clone())
                .or_default()
                .push("call-edge");
            targets.extend(added.iter().chain(&removed).cloned());
            edge_deltas.insert(name.clone(), CallEdgeDelta { added, removed });
        }
    }
    for name in items {
        let Some(item) = previous.items.get(name) else {
            continue;
        };
        for callee in &item.evidence.callees {
            reverse.entry(callee).or_default().push(name);
        }
        let owner = &item.evidence.origin.declaration.owner;
        let current = proposed_graph.items.get(name);
        if erased_readers.contains(name) || current.is_some_and(|item| item.stable_closed_body) {
            continue;
        }
        let own_changed = current
            .and_then(|current| current.tokens_changed)
            .unwrap_or_else(|| source_changed(item, old, proposed));
        // These proofs repeat the item's relevant namespace observations in
        // the proposed environment, including lookups through the sysroot.
        let scope_independent = !own_changed
            && current.is_some_and(|item| item.namespace_independent)
            && old
                .scopes
                .get(owner)
                .zip(proposed.scopes.get(owner))
                .is_some_and(|(before, after)| before.syntax_settings == after.syntax_settings);
        let reads_same_abi = signature_edits
            && !own_changed
            && current.is_some_and(|current| {
                current.complete
                    && current.stable_declared_abi
                    && current.callees == item.evidence.callees
                    && current.callees.iter().all(|callee| {
                        proposed_graph
                            .items
                            .get(callee)
                            .is_some_and(|callee| callee.stable_declared_abi)
                            && !reads_call_erasure(item, callee)
                    })
            });
        let reasons = [
            (
                "owner-scope",
                changes.scopes.contains(owner) && !scope_independent,
            ),
            (
                "resolved-read",
                !scope_independent && projected_reads_changed(item, current),
            ),
            (
                "mentioned-name",
                changes
                    .narrow
                    .get(owner)
                    .is_some_and(|delta| reads_direct_name(item, old, delta)),
            ),
            (
                "selection-owner",
                DependencySet::reads_selection_from(&item.observations, &changes.scopes),
            ),
            (
                "declaration-read",
                !reads_same_abi
                    && changes.items.get(owner).is_some_and(|delta| {
                        item.evidence
                            .origin
                            .file
                            .as_ref()
                            .and_then(|file| old.scopes.get(owner)?.files.get(file))
                            .is_none_or(|file| item.reads_changed_declaration(file, delta))
                    }),
            ),
            ("source-body-or-header", own_changed),
        ]
        .into_iter()
        .filter_map(|(reason, applies)| applies.then_some(reason))
        .collect::<Vec<_>>();
        if !reasons.is_empty() {
            roots.push(name);
            explanation
                .seeds
                .entry(name.to_owned())
                .or_default()
                .extend(reasons);
        }
    }
    // A closed body edit can change the immediate caller's A9 projection
    // through purity. A verified returned literal keeps that input stable.
    let same_declarations =
        changes.scopes.is_empty() && changes.narrow.is_empty() && changes.items.is_empty();
    let body_only = !roots.is_empty()
        && same_declarations
        && edge_deltas.is_empty()
        && roots.iter().all(|name| {
            proposed_graph
                .items
                .get(*name)
                .is_some_and(|item| item.complete)
        });
    let literals_only = body_only
        && roots.iter().all(|name| {
            previous.items.get(*name).is_some_and(|item| {
                source_body_pair(item, old, proposed).is_some_and(|(before, after)| {
                    before.header == after.header && item.with_literals(before, after).is_some()
                })
            })
        });
    let same_requests = requests
        .iter()
        .all(|(name, request)| previous.active_request(name) == Some(request))
        && previous
            .requests
            .keys()
            .all(|name| previous.active_request(name).is_none() || requests.contains_key(name));
    let erased_providers: BTreeSet<&str> = if same_requests
        && edge_deltas.is_empty()
        && proposed_graph.unresolved_artifacts.is_empty()
    {
        roots
            .iter()
            .copied()
            .filter(|name| {
                previous
                    .object_partition
                    .native
                    .as_ref()
                    .and_then(|native| native.materialized.as_ref())
                    .is_some_and(|native| !native.contains(*name))
                    && proposed_graph
                        .items
                        .get(*name)
                        .is_some_and(|callee| callee.inert_scalar_body)
                    && reverse.get(name).is_some_and(|readers| {
                        !readers.is_empty()
                            && readers.iter().all(|reader| erased_readers.contains(reader))
                    })
                    && !proposed_graph
                        .roots
                        .values()
                        .any(|roots| roots.exports.values().any(|export| export == name))
            })
            .collect()
    } else {
        BTreeSet::new()
    };
    let equivalent_forwarding = same_declarations
        && same_requests
        && native_reads::unchanged_terminal_redirection(
            previous,
            proposed_graph,
            &roots,
            &edge_deltas,
        )
        .is_some();
    let isolated_producer = (same_requests && signature_edits && edge_deltas.is_empty())
        .then(|| native_reads::constant_argument_producer(previous, proposed_graph, &roots))
        .flatten()
        .or_else(|| {
            (same_requests && body_only)
                .then(|| native_reads::existing_effect_region(previous, proposed_graph, &roots))
                .flatten()
        });
    let stable_partition = literals_only
        && same_requests
        && roots.iter().all(|name| {
            previous
                .object_partition
                .stable_literal_returns
                .contains(*name)
        });
    let terminal_updates = (body_only
        && same_requests
        && roots
            .iter()
            .all(|name| proposed_graph.items[*name].terminal_argument_edit))
    .then(|| roots.iter().map(|&name| name.to_owned()).collect());
    let mut producers = BTreeSet::new();
    if !roots.is_empty()
        && !stable_partition
        && !equivalent_forwarding
        && isolated_producer.is_none()
    {
        // A9's shared executable projection reads all consumers of a
        // producer when choosing its argument and result ABI. An edited use
        // can therefore affect another executable which keeps the same call.
        let shared = shared_executable_producers(previous);
        if !shared.is_empty() {
            let callees = previous.reachable_from(roots.iter().copied());
            producers.extend(
                callees
                    .intersection(&shared)
                    .copied()
                    .filter(|name| !erased_providers.contains(name)),
            );
        }
    }
    explanation.readers = reverse
        .iter()
        .map(|(name, readers)| {
            (
                (*name).to_owned(),
                readers.iter().map(|reader| (*reader).to_owned()).collect(),
            )
        })
        .collect();
    explanation.shared_producers = producers
        .iter()
        .map(|producer| (*producer).to_owned())
        .collect();
    let mut report = ImpactReport {
        explanation,
        call_edges: edge_deltas,
        unresolved_names: proposed_graph.unresolved_names.clone(),
        unresolved_scopes: proposed_graph.unresolved.clone(),
        unresolved_exports: proposed_graph.unresolved_artifacts.clone(),
        ..ImpactReport::default()
    };
    let mut item_inputs = roots.iter().copied().collect::<BTreeSet<_>>();
    let mut unknown_abi = Vec::new();
    let reads_a9 = |name: &str| {
        !erased_readers.contains(name)
            && proposed_graph
                .items
                .get(name)
                .is_none_or(|item| !item.stable_closed_body)
    };
    for &root in &roots {
        // The file stamp separates bodies only when they cannot publish
        // declarations or change an opaque return type or const value.
        let unchanged_abi = proposed_graph
            .items
            .get(root)
            .is_some_and(|item| item.stable_declared_abi)
            || (same_declarations
                && previous.items.get(root).is_some_and(|item| {
                    source_body_pair(item, old, proposed)
                        .is_some_and(|(before, after)| before.header == after.header)
                }));
        if literals_only {
            continue;
        }
        if unchanged_abi || body_only {
            item_inputs.extend(reverse.get(root).into_iter().flatten().filter(|&&reader| {
                reads_a9(reader)
                    && (!unchanged_abi
                        || previous
                            .items
                            .get(reader)
                            .is_none_or(|item| reads_call_erasure(item, root)))
            }));
        } else {
            unknown_abi.push(root);
        }
    }
    item_inputs.extend(reverse_reachable(&reverse, unknown_abi, reads_a9));
    let reachable = reverse_reachable(&reverse, roots.clone(), |_| true);
    let mut abi_readers = BTreeSet::new();
    for producer in &producers {
        abi_readers.extend(reverse.get(producer).into_iter().flatten().copied());
    }
    report.execution_abi.extend(
        producers
            .iter()
            .chain(&abi_readers)
            .map(|&item| item.to_owned()),
    );
    // Shared executable ABI projection follows the A9 item-input boundary.
    // Its producers and readers can alter object demand and link inputs.
    report.items = item_inputs.into_iter().map(str::to_owned).collect();
    report.items.extend(targets);
    if projection.is_some() {
        let old = previous.active_items();
        report.items.extend(
            proposed_graph
                .items
                .keys()
                .filter(|name| !old.contains(name.as_str()))
                .cloned(),
        );
        if proposed_graph.unresolved_artifacts.is_empty() {
            let retained = potentially_reachable(previous, proposed_graph);
            report.items.extend(
                old.into_iter()
                    .filter(|name| !retained.contains(name))
                    .map(str::to_owned),
            );
        }
    }
    report.callers = reachable
        .iter()
        .flat_map(|name| reverse.get(name).into_iter().flatten().copied())
        .chain(abi_readers)
        .map(str::to_owned)
        .collect();
    // A shared producer can alter an artifact's link inputs through a chain
    // of calls. Only its direct readers consume the projected ABI.
    let producers_for_objects = producers.clone();
    let mut affected_artifact_roots =
        reverse_reachable(&reverse, producers.into_iter().collect(), |reader| {
            !erased_readers.contains(reader)
        });
    if !equivalent_forwarding {
        affected_artifact_roots.extend(reverse_reachable(
            &reverse,
            roots
                .into_iter()
                .filter(|name| !erased_providers.contains(name))
                .collect(),
            |reader| !erased_readers.contains(reader),
        ));
    }

    let artifact_names: BTreeSet<_> = previous.requests.keys().chain(requests.keys()).collect();
    for name in artifact_names {
        let prior = previous.active_request(name);
        let next = requests.get(name);
        if prior.is_none() && next.is_none() {
            continue;
        }
        let request_changed = prior != next;
        let kind = kind(next.or(prior).expect("name has a request"));
        let scope = match next.or(prior) {
            Some(Artifact::Cdylib(LibraryRoots::Crate(scope)))
            | Some(Artifact::Staticlib(LibraryRoots::Crate(scope))) => Some(scope),
            _ => None,
        };
        let export_change = scope.is_some_and(|scope| {
            changes.scopes.contains(scope)
                || changes
                    .narrow
                    .get(scope)
                    .is_some_and(|delta| delta.exports_changed)
                || changes
                    .items
                    .get(scope)
                    .is_some_and(|delta| delta.exports_changed)
        });
        let prior_exports = previous.roots.get(name).map(|roots| &roots.exports);
        let next_exports = proposed_graph.roots.get(name).map(|roots| &roots.exports);
        report.explanation.artifact_roots.insert(
            name.clone(),
            prior_exports
                .into_iter()
                .chain(next_exports)
                .flat_map(|exports| exports.values().cloned())
                .collect(),
        );
        let bindings_changed = next_exports.is_some() && prior_exports != next_exports;
        if (export_change || (request_changed && scope.is_some())) && next_exports.is_none() {
            report.unresolved_exports.insert(name.clone());
        }
        if (export_change && next_exports.is_none())
            || bindings_changed
            || request_changed
            || prior_exports
                .into_iter()
                .chain(next_exports)
                .any(|exports| {
                    exports
                        .values()
                        .any(|root| affected_artifact_roots.contains(root.as_str()))
                })
        {
            report.artifacts.insert(name.clone(), kind);
        }
        if !kind.is_executable() && (request_changed || export_change || bindings_changed) {
            let affected = report.exports.entry(name.clone()).or_default();
            for (names, other) in [(prior_exports, next_exports), (next_exports, prior_exports)] {
                affected.extend(names.into_iter().flatten().filter_map(|(export, target)| {
                    (other.and_then(|other| other.get(export)) != Some(target))
                        .then_some(export.clone())
                }));
            }
        }
    }
    if (projection.is_none() || !proposed_graph.unresolved_artifacts.is_empty())
        && (previous.requests.iter().any(|(name, request)| {
            previous.active_request(name).is_some() && requests.get(name) != Some(request)
        }) || requests
            .iter()
            .any(|(name, request)| previous.active_request(name) != Some(request)))
    {
        let mut requested = Vec::new();
        for request in requests.values() {
            if let Some((name, _)) = previous
                .requests
                .iter()
                .find(|(_, present)| *present == request)
            {
                requested.extend(previous.roots[name].exports.values().map(String::as_str));
            } else {
                match request {
                    Artifact::Bin(root) | Artifact::Test(root) => requested.push(root),
                    Artifact::Cdylib(LibraryRoots::Exports(exports))
                    | Artifact::Staticlib(LibraryRoots::Exports(exports)) => {
                        requested.extend(exports.values().map(String::as_str));
                    }
                    Artifact::Cdylib(LibraryRoots::Crate(owner))
                    | Artifact::Staticlib(LibraryRoots::Crate(owner)) => {
                        report.unresolved_scopes.insert(owner.clone());
                    }
                }
            }
        }
        for root in &requested {
            if !previous.items.contains_key(*root) {
                if let Some((owner, _)) = root.split_once("::") {
                    report.unresolved_scopes.insert(owner.to_owned());
                }
            }
        }
        let proposed_items = previous.reachable_from(requested);
        report.items.extend(
            previous
                .active_items()
                .symmetric_difference(&proposed_items)
                .map(|name| (*name).to_owned()),
        );
    }
    let mut unresolved_callers = BTreeSet::new();
    for (caller, names) in &report.unresolved_names {
        if report.items.contains(caller) || reachable.contains(caller.as_str()) {
            unresolved_callers.insert(caller);
            for item in names
                .iter()
                .filter_map(|name| proposed_graph.candidate_items.get(name))
                .flatten()
            {
                report
                    .candidate_items
                    .entry(item.clone())
                    .or_default()
                    .insert(caller.clone());
            }
        }
    }
    report.items.extend(report.candidate_items.keys().cloned());
    for (caller, item) in &proposed_graph.items {
        if report.items.contains(caller) || reachable.contains(caller.as_str()) {
            for declaration in &item.unresolved_instances {
                report
                    .unresolved_instances
                    .entry(declaration.clone())
                    .or_default()
                    .insert(caller.clone());
            }
        }
    }
    let retired_candidates: BTreeSet<_> = unresolved_callers
        .into_iter()
        .filter_map(|caller| previous.items.get(caller))
        .flat_map(|old| &old.evidence.callees)
        .filter(|symbol| {
            // An edited call can also stop selecting its previous declaration
            // under a different name. Its prior demand can be removed.
            previous.items.get(*symbol).is_some_and(|item| {
                item.instance.is_some()
                    || item
                        .evidence
                        .origin
                        .declaration
                        .implementation_owner
                        .is_some()
            })
        })
        .cloned()
        .collect();
    report.items.extend(retired_candidates);
    if equivalent_forwarding {
        return report;
    }
    if let Some(producer) = isolated_producer {
        let native = previous
            .object_partition
            .native
            .as_ref()
            .expect("proved native placement");
        report.objects.insert(producer.to_owned());
        for copy in &native.copies {
            if copy.inputs.contains(producer) {
                report.objects.extend(copy.readers.iter().cloned());
            }
        }
        let mates = previous
            .object_partition
            .groups
            .iter()
            .filter(|group| !group.is_disjoint(&report.objects))
            .flatten()
            .cloned()
            .collect::<BTreeSet<_>>();
        report.objects.extend(mates);
        return report;
    }
    if let Some(terminals) = terminal_updates {
        // The caller keeps its reference to the logical terminal name.
        // A12 binds that unchanged reference to the new implementation.
        report.objects = terminals;
        return report;
    }
    report.objects = report
        .items
        .iter()
        .filter(|name| !erased_providers.contains(name.as_str()))
        .cloned()
        .collect();
    for caller in report.unresolved_names.keys() {
        let edited = report
            .explanation
            .seeds
            .get(caller)
            .is_some_and(|reasons| reasons.contains(&"source-body-or-header"));
        if let Some(old) = previous.items.get(caller).filter(|_| edited) {
            // The previous target may still have the same A9 input. A changed
            // use can remove its object from the native demand set.
            let prior_calls = &old.evidence.callees;
            report.objects.extend(prior_calls.iter().cloned());
            report
                .explanation
                .prior_calls_with_unresolved_native_demand
                .insert(caller.clone(), prior_calls.clone());
        }
    }
    if let Some(native) = &previous.object_partition.native {
        place_object_impact(
            previous,
            proposed_graph,
            &mut report,
            native,
            &producers_for_objects,
        );
    } else {
        for name in producers_for_objects {
            report.objects.insert(name.to_owned());
            report.objects.extend(
                reverse
                    .get(name)
                    .into_iter()
                    .flatten()
                    .map(|reader| (*reader).to_owned()),
            );
        }
    }
    let prior_mates = previous
        .object_partition
        .groups
        .iter()
        .filter(|group| group.iter().any(|item| report.affects_object(item)))
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>();
    report.objects.extend(prior_mates);
    // Changing a call can repartition shared regions within its demand set.
    let mut partition_fallback = BTreeSet::new();
    if previous.object_partition.native.is_none() && !report.call_edges.is_empty() {
        for artifact in report.artifacts.keys() {
            if let Some(old) = previous.roots.get(artifact) {
                let members = previous.reachable_from(old.exports.values().map(String::as_str));
                if previous
                    .object_partition
                    .groups
                    .iter()
                    .any(|group| group.iter().any(|name| members.contains(name.as_str())))
                {
                    partition_fallback.extend(members.into_iter().map(str::to_owned));
                }
            }
        }
    }
    let fallback_mates = previous
        .object_partition
        .groups
        .iter()
        .filter(|group| !group.is_disjoint(&partition_fallback))
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>();
    partition_fallback.extend(fallback_mates);
    report.explanation.object_partition_fallback = partition_fallback
        .iter()
        .filter(|item| !report.affects_object(item))
        .cloned()
        .collect();
    report.objects.extend(partition_fallback);
    report
}

fn reads_call_erasure(item: &CachedItem, callee: &str) -> bool {
    use crate::types::{Expr, Stmt};

    // A9's basic projection tests inert scalar calls in local initializers.
    // A caller that keeps the same symbol and ABI has no other read
    // of the callee body. Artifact codegen has separate native copy edges.
    let mut reads = false;
    item.body.body.walk_all(&mut |_| {}, &mut |stmt| {
        reads |= matches!(stmt, Stmt::Let { value: Expr::Call(name, ..), .. } if name.0 == callee);
    });
    reads
}

fn place_object_impact(
    previous: &Cache,
    proposed: &namespace::Projection,
    report: &mut ImpactReport,
    native: &super::NativePlacement,
    producers: &BTreeSet<&str>,
) {
    let was_materialized = |name: &str| {
        native
            .materialized
            .as_ref()
            .is_none_or(|items| items.contains(name))
    };
    let demanded =
        (!report.call_edges.is_empty()).then(|| potentially_reachable(previous, proposed));
    if let Some(demanded) = demanded
        .as_ref()
        .filter(|_| proposed.unresolved_artifacts.is_empty())
    {
        // A removed logical item with no old object has no work product to
        // retire. Keep candidates for definitions that might still be used.
        report
            .objects
            .retain(|name| was_materialized(name) || demanded.contains(name.as_str()));
    }
    let mut inputs = report.items.clone();
    for &provider in producers {
        inputs.insert(provider.to_owned());
        if was_materialized(provider) {
            report.objects.insert(provider.to_owned());
        }
    }
    for copy in &native.copies {
        if !copy.inputs.is_disjoint(&inputs) {
            report.objects.extend(copy.readers.iter().cloned());
        }
    }
    if let Some(demanded) = demanded {
        let aliases: BTreeMap<_, _> = native
            .aliases
            .iter()
            .flat_map(|(provider, names)| names.iter().map(move |name| (name.as_str(), provider)))
            .collect();
        let mut pending = Vec::new();
        for (caller, delta) in &report.call_edges {
            pending.extend(delta.removed.iter().cloned());
            if let Some(next) = proposed.items.get(caller) {
                pending.extend(next.callees.iter().cloned());
            }
        }
        let mut visited = BTreeSet::new();
        while let Some(name) = pending.pop() {
            if !visited.insert(name.clone()) {
                continue;
            }
            if was_materialized(&name) || demanded.contains(name.as_str()) {
                report
                    .explanation
                    .object_result_dependencies
                    .insert(name.clone());
            }
            if let Some(body) = previous.items.get(&name) {
                // A formerly discarded result may become live along this
                // chain. The other callees keep their ABI, but work products
                // whose definitions become imported can change linkage.
                crate::rust_frontend::item_graph::visit_used_call_results(
                    &body.body.body,
                    |callee| pending.push(callee.to_owned()),
                );
                for callee in &body.evidence.callees {
                    let provider = aliases.get(callee.as_str()).map_or(callee, |name| *name);
                    if was_materialized(provider) {
                        report
                            .explanation
                            .object_result_dependencies
                            .insert(provider.clone());
                    }
                }
            }
            if let Some(provider) = aliases.get(name.as_str()) {
                if was_materialized(provider) {
                    // A logical call that starts using its result can leave
                    // the old effect-only producer. Its home may change
                    // linkage even though the provider's body is unchanged.
                    report
                        .explanation
                        .object_result_dependencies
                        .insert((*provider).clone());
                }
            }
        }
        report.objects.extend(
            report
                .explanation
                .object_result_dependencies
                .iter()
                .cloned(),
        );
        for home in &native.externally_used_homes {
            if !home.is_disjoint(&report.explanation.object_result_dependencies) {
                // Losing a cross-home caller can internalize a definition.
                // The prior candidate home is available even if the members
                // were emitted separately in the previous build.
                report
                    .explanation
                    .object_inline_homes
                    .extend(home.iter().cloned());
                report.objects.extend(home.iter().cloned());
            }
        }
    }
    for (reader, item) in previous
        .items
        .iter()
        .filter(|(name, _)| was_materialized(name))
    {
        let calls = native.calls.get(reader).unwrap_or(&item.evidence.callees);
        for provider in calls.iter().filter(|name| {
            producers.contains(name.as_str())
                || inputs.contains(*name) && !report.call_edges.is_empty()
        }) {
            if producers.contains(provider.as_str()) {
                report.objects.insert(reader.clone());
            }
            if !report.call_edges.is_empty() {
                if let Some(peers) = native.aliases.get(provider) {
                    let names = proposed
                        .items
                        .get(reader)
                        .map_or(&item.evidence.callees, |body| &body.callees);
                    let candidates = peers.intersection(names);
                    for candidate in candidates {
                        report
                            .explanation
                            .object_alias_rebinding
                            .insert(candidate.clone());
                        report.objects.insert(candidate.clone());
                        report.objects.insert(reader.clone());
                    }
                }
            }
        }
    }
}

fn potentially_reachable<'a>(
    previous: &'a Cache,
    projection: &'a namespace::Projection,
) -> BTreeSet<&'a str> {
    let mut pending: Vec<_> = projection
        .roots
        .values()
        .flat_map(|roots| roots.exports.values().map(String::as_str))
        .collect();
    let mut retained = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if !retained.insert(name) {
            continue;
        }
        if let Some(item) = projection.items.get(name) {
            // The projection includes prior targets for unresolved calls.
            pending.extend(item.callees.iter().map(String::as_str));
        } else if let Some(item) = previous.items.get(name) {
            // A prior target may have no syntax-derived definition in the
            // new graph. Keep its old downstream demands as candidates.
            pending.extend(item.evidence.callees.iter().map(String::as_str));
        }
    }
    retained
}

fn projected_reads_changed(old: &CachedItem, current: Option<&namespace::Item>) -> bool {
    let (Some(old), Some(current)) = (DependencySet::decode(&old.observations), current) else {
        return false;
    };
    let current = current.reads.rows().into_iter().collect::<BTreeMap<_, _>>();
    old.rows()
        .into_iter()
        .any(|(key, expected)| current.get(key).is_some_and(|value| *value != expected))
}

// rust-analyzer 28ea2896, crates/base-db/src/input.rs:543–565:
// invert the forward graph and visit every reverse depender once. Here the
// worklist and visited set hold shared A6/A7 items.
fn reverse_reachable<'a>(
    inverted_graph: &BTreeMap<&'a str, Vec<&'a str>>,
    mut worklist: Vec<&'a str>,
    follows: impl Fn(&str) -> bool,
) -> BTreeSet<&'a str> {
    let mut rev_deps: BTreeSet<_> = worklist.iter().copied().collect();
    while let Some(item) = worklist.pop() {
        if let Some(item_rev_deps) = inverted_graph.get(item) {
            worklist.extend(
                item_rev_deps
                    .iter()
                    .copied()
                    .filter(|reader| follows(reader) && rev_deps.insert(reader)),
            );
        }
    }
    rev_deps
}

fn participating_items<'a>(
    previous: &'a Cache,
    proposed: &BTreeMap<String, Artifact>,
) -> BTreeSet<&'a str> {
    let mut active = previous.active_items();
    for (name, request) in &previous.requests {
        if previous.active_request(name).is_none()
            && proposed.values().any(|new_request| new_request == request)
        {
            active.extend(
                previous.reachable_from(previous.roots[name].exports.values().map(String::as_str)),
            );
        }
    }
    active
}

fn kind(request: &Artifact) -> ArtifactKind {
    match request {
        Artifact::Bin(_) => ArtifactKind::Bin,
        Artifact::Test(_) => ArtifactKind::Test,
        Artifact::Cdylib(_) => ArtifactKind::Cdylib,
        Artifact::Staticlib(_) => ArtifactKind::Staticlib,
    }
}

fn shared_executable_producers(previous: &Cache) -> BTreeSet<&str> {
    let mut uses = BTreeMap::<&str, usize>::new();
    let mut entry = BTreeSet::new();
    for (name, roots) in &previous.roots {
        if !previous
            .active_request(name)
            .is_some_and(|request| kind(request).is_executable())
        {
            continue;
        }
        let exports = roots.exports.values().map(String::as_str);
        entry.extend(exports.clone());
        for item in previous.reachable_from(exports) {
            *uses.entry(item).or_default() += 1;
        }
    }
    uses.into_iter()
        .filter_map(|(name, count)| {
            (count > 1
                && !entry.contains(name)
                && previous
                    .items
                    .get(name)
                    .is_some_and(|item| item.instance.is_none()))
            .then_some(name)
        })
        .collect()
}

fn reads_direct_name(item: &CachedItem, old: &Inputs, delta: &super::DirectChanges) -> bool {
    // This delta exists only for files containing direct declarations.
    // Use the recorded source item's name reads, including names in its
    // header, when the old body can be located unambiguously.
    let origin = &item.evidence.origin;
    if !origin.direct {
        return true;
    }
    let body = origin.file.as_ref().and_then(|file| {
        old.scopes
            .get(&origin.declaration.owner)?
            .files
            .get(file)?
            .body_at(item.evidence.trace.first()?.span.start)
    });
    body.is_none_or(|body| !body.mentions.is_disjoint(&delta.names))
}

fn source_changed(item: &CachedItem, old: &Inputs, proposed: &Inputs) -> bool {
    let owner = &item.evidence.origin.declaration.owner;
    let changed = || {
        let file = item.evidence.origin.file.as_ref()?;
        let before = old.scopes.get(owner)?.files.get(file)?;
        let after = proposed.scopes.get(owner)?.files.get(file)?;
        if before.content == after.content {
            return Some(false);
        }
        let origin = &item.evidence.origin;
        if !origin.direct {
            return Some(true);
        }
        let body = before.body_at(item.evidence.trace.first()?.span.start)?;
        let next = after.matching_body(body)?;
        // Capture produced visibility_tokens only when the old and new
        // signatures agree after removing the visibility facet. Binding
        // readers and public export requests are checked independently.
        Some(
            body.bytes != next.bytes
                || (body.header != next.header && next.visibility_tokens.is_none()),
        )
    };
    changed().unwrap_or(true)
}

fn source_body_pair<'a>(
    item: &CachedItem,
    old: &'a Inputs,
    proposed: &'a Inputs,
) -> Option<(&'a super::BodyStamp, &'a super::BodyStamp)> {
    let origin = &item.evidence.origin;
    let file = origin.file.as_ref()?;
    let before = old.scopes.get(&origin.declaration.owner)?.files.get(file)?;
    let after = proposed
        .scopes
        .get(&origin.declaration.owner)?
        .files
        .get(file)?;
    let body = before.body_at(item.evidence.trace.first()?.span.start)?;
    Some((body, after.matching_body(body)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step29c_test_selection_keeps_missing_coverage() {
        let report = ImpactReport {
            items: ["entry::changed".to_owned()].into(),
            execution_abi: ["entry::abi_reader".to_owned()].into(),
            objects: ["entry::regrouped".to_owned()].into(),
            tests: ["artifact".to_owned()].into(),
            ..ImpactReport::default()
        };
        let coverage = BTreeMap::from([
            ("abi".to_owned(), ["entry::abi_reader".to_owned()].into()),
            ("artifact".to_owned(), BTreeSet::new()),
            ("item".to_owned(), ["entry::changed".to_owned()].into()),
            ("object".to_owned(), ["entry::regrouped".to_owned()].into()),
            ("stable".to_owned(), ["entry::unchanged".to_owned()].into()),
        ]);
        let selection = report.select_tests(
            ["unknown", "artifact", "item", "abi", "object", "stable"].map(str::to_owned),
            &coverage,
        );
        assert_eq!(selection.unknown_coverage, ["unknown".to_owned()].into());
        assert_eq!(
            selection.selected,
            ["unknown", "artifact", "item"].map(str::to_owned).into()
        );
    }
}
