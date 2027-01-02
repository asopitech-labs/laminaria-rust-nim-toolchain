use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::process::Command;

use laminaria_ir::ra_frontend::typed::{
    Artifact, Dependency, ImpactReport, LibraryRoots, OwnedCrate, RejectedDemand, Snapshot, TARGET,
};
use laminaria_ir::ra_frontend::CrateInput;
use laminaria_ir::rust_frontend::RustConfiguration;
use laminaria_run::llvm_handoff::items::{ItemHandoff, TypedItemBuild};
use object::{Object, ObjectSection, SectionKind};
use serde::Serialize;

use super::{assert_child, item_tools, typed_child, typed_source, Fixture, TYPED_BUDGET};

type Names = BTreeSet<String>;
type Rows = BTreeMap<String, Vec<u8>>;
type Observations = ([u8; 32], Vec<(Dependency, Option<[u8; 32]>)>);

struct Revision {
    crates: Vec<OwnedCrate>,
    artifacts: BTreeMap<String, Artifact>,
}

struct Lanes {
    warm: ItemHandoff,
    cold: ItemHandoff,
    previous: Fixture,
    reference: Fixture,
    llvm_resends: Cell<usize>,
    shared_edge_resends: Cell<usize>,
}

impl Lanes {
    fn new() -> Self {
        let previous = Fixture::new();
        let reference = Fixture::new();
        Self {
            warm: item_tools(&previous),
            cold: item_tools(&reference),
            previous,
            reference,
            llvm_resends: Cell::default(),
            shared_edge_resends: Cell::default(),
        }
    }

    fn clear(&self) {
        for fixture in [&self.previous, &self.reference] {
            fs::remove_dir_all(fixture.cas()).unwrap();
        }
    }
}

impl Revision {
    fn view(&self) -> Snapshot {
        Snapshot::for_artifacts(self.crates.clone(), self.artifacts.clone())
    }
}

fn revision(entry: &str) -> Revision {
    let entry = format!("{entry}\nmod neighbor;\nfn sibling() -> i32 {{ neighbor::unaffected() }}");
    let cfg = RustConfiguration::for_target(TARGET);
    workspace(&entry, cfg, None)
}

fn sysroot_revision(value: u32) -> Revision {
    let cfg = RustConfiguration::for_target(TARGET);
    let mut view = workspace(
        "mod neighbor; fn sibling() -> i32 { neighbor::unaffected() }
         fn main() -> i32 { core::read() }",
        cfg.clone(),
        Some(("core", "core_fixture", "")),
    );
    let text = format!("pub fn read() -> i32 {{ {value} }}");
    let source = OwnedCrate::from_sysroot_input(
        CrateInput {
            key: "core_fixture",
            name: "core",
            edition: "2021",
            root: "lib.rs",
            files: [("lib.rs", text.as_str())].into(),
            dependencies: BTreeMap::new(),
        },
        cfg,
    );
    view.crates[1] = source;
    view
}

fn workspace(
    entry: &str,
    cfg: RustConfiguration,
    dependency: Option<(&str, &str, &str)>,
) -> Revision {
    let mut crates = vec![OwnedCrate::from_input(
        CrateInput {
            key: "entry",
            name: "entry",
            edition: "2021",
            root: "lib.rs",
            files: [
                ("lib.rs", entry),
                ("neighbor.rs", "pub fn unaffected() -> i32 { 31 }"),
            ]
            .into(),
            dependencies: dependency
                .map_or_else(BTreeMap::new, |(alias, key, _)| [(alias, key)].into()),
        },
        cfg,
    )];
    if let Some((_, key, source)) = dependency {
        crates.push(typed_source(key, source));
    }
    crates.push(typed_source("apart", "fn main() -> i32 { 37 }"));
    Revision {
        crates,
        artifacts: [
            ("app".into(), Artifact::Bin("entry::main".into())),
            ("sibling".into(), Artifact::Test("entry::sibling".into())),
            ("apart".into(), Artifact::Test("apart::main".into())),
        ]
        .into(),
    }
}

fn visibility(source: &str) -> Revision {
    let mut view = revision(&format!("{source}\npub fn stable() -> i32 {{ 9 }}"));
    view.artifacts.insert(
        "api".into(),
        Artifact::Staticlib(LibraryRoots::Crate("entry".into())),
    );
    view
}

fn shared_generic(source: &str) -> Revision {
    let mut view = revision(&format!("{source}\nfn second() -> i32 {{ answer(1_i32) }}"));
    view.artifacts
        .insert("second".into(), Artifact::Test("entry::second".into()));
    view
}

#[derive(Debug, PartialEq, Eq)]
struct ResultRows {
    declared: BTreeMap<String, String>,
    typed: Rows,
    typed_values: Rows,
    callees: BTreeMap<String, Names>,
    native_inputs: Rows,
    native_callees: BTreeMap<String, Names>,
    native_index: Option<serde_json::Value>,
    observations: Rows,
    provenance: Rows,
    instances: Rows,
    objects: Rows,
    object_groups: BTreeMap<String, Names>,
    artifacts: Rows,
    roots: Rows,
    layouts: Vec<u8>,
    requests: BTreeSet<Vec<u8>>,
    diagnostics: Vec<laminaria_ir::ra_frontend::typed::Diagnostic>,
}

fn capture(view: &Snapshot, build: &TypedItemBuild) -> ResultRows {
    // The two compiler invocations each own their graph. Fetch the already
    // published graph from the same snapshot and compare its values.
    let analysis = view.publish(view.analyze(TYPED_BUDGET).unwrap()).unwrap();
    let graph = &analysis.graph;
    let codegen = graph.codegen_items(true).unwrap();
    let mut declared = BTreeMap::new();
    let mut typed = Rows::new();
    let mut typed_values = Rows::new();
    let mut callees = BTreeMap::new();
    let witness = std::env::var_os("LAMINARIA_STEP29C_QUERY_WITNESSES").is_some();
    let projected = witness.then(|| {
        let mut projected = graph.codegen_items(true).unwrap();
        if analysis.artifacts.len() > 1
            && analysis
                .artifacts
                .values()
                .all(|roots| roots.kind.is_executable())
        {
            projected
                .project_shared_executables(
                    analysis
                        .artifacts
                        .values()
                        .map(|roots| roots.exports.values().map(String::as_str)),
                )
                .unwrap();
        }
        projected
    });
    let mut native_inputs = Rows::new();
    let native_callees = projected.as_ref().map_or_else(BTreeMap::new, |projected| {
        projected
            .reachable_from(
                analysis
                    .artifacts
                    .values()
                    .flat_map(|roots| roots.exports.values().map(String::as_str)),
            )
            .unwrap()
            .into_iter()
            .map(|symbol| (symbol.to_owned(), projected.item(symbol).callees.clone()))
            .collect()
    });
    let mut observations = Rows::new();
    let mut provenance = Rows::new();
    let mut instances = Rows::new();
    for fact in &graph.facts {
        if fact.kind == "typed-observations" {
            observations.insert(fact.declaration.clone(), fact.payload.clone());
        }
    }
    for (symbol, item) in graph.items() {
        if witness {
            callees.insert(symbol.clone(), item.callees.clone());
        }
        let (_, mut reads): Observations = serde_json::from_slice(&observations[symbol]).unwrap();
        let declaration = reads
            .iter()
            .find_map(|(dependency, _)| match dependency {
                Dependency::Tokens(declaration) => Some(declaration.clone()),
                _ => None,
            })
            .expect("the typed body records its source declaration");
        declared.insert(symbol.clone(), declaration);
        let abis = item
            .callees
            .iter()
            .map(|name| (name, graph.signature(name)))
            .collect::<Vec<_>>();
        let layouts = item
            .layouts
            .iter()
            .map(|ty| graph.layout_payload(ty).unwrap())
            .collect::<Vec<_>>();
        let ir = encode(&(&item.body, &item.instance, abis, layouts));
        if item.instance.is_some() {
            instances.insert(symbol.clone(), ir.clone());
        }
        reads.retain(|(key, _)| !matches!(key, Dependency::Tokens(_)));
        let native = codegen.item(symbol);
        let native_abis = native
            .callees
            .iter()
            .map(|name| (name, graph.signature(name)))
            .collect::<Vec<_>>();
        let native_layouts = native
            .layouts
            .iter()
            .map(|ty| graph.layout_payload(ty).unwrap())
            .collect::<Vec<_>>();
        native_inputs.insert(
            symbol.clone(),
            encode(&(&native.body, native_abis, native_layouts)),
        );
        typed.insert(symbol.clone(), encode(&(&ir, reads)));
        typed_values.insert(symbol.clone(), ir);
        let mut spans = vec![
            item.body.provenance.clone(),
            item.body.body.provenance().clone(),
        ];
        item.body
            .body
            .walk_exprs(&mut |expr| spans.push(expr.provenance().clone()));
        provenance.insert(symbol.clone(), encode(&spans));
    }
    let mut objects = Rows::new();
    let mut object_groups = BTreeMap::<_, Names>::new();
    let mut artifacts = Rows::new();
    for (name, artifact) in &build.artifacts {
        artifacts.insert(name.clone(), fs::read(&artifact.path).unwrap());
        for (symbol, path) in &artifact.item_objects {
            object_groups
                .entry(path.to_path_buf())
                .or_default()
                .insert(symbol.clone());
            let object = fs::read(path).unwrap();
            if let Some(previous) = objects.insert(symbol.clone(), object.clone()) {
                assert_eq!(previous, object, "shared object of {symbol}");
            }
        }
    }
    let mut memberships = BTreeMap::<String, Names>::new();
    for members in object_groups.into_values() {
        for member in &members {
            memberships
                .entry(member.clone())
                .or_default()
                .extend(members.iter().cloned());
        }
    }
    ResultRows {
        declared,
        typed,
        typed_values,
        callees,
        native_inputs,
        native_callees,
        native_index: witness
            .then(|| super::read_item_index(build.artifacts.values().next().unwrap())),
        observations,
        provenance,
        instances,
        objects,
        object_groups: memberships,
        artifacts,
        roots: analysis
            .artifacts
            .iter()
            .map(|(name, roots)| (name.clone(), encode(roots)))
            .collect(),
        layouts: encode(
            &graph
                .layout_types()
                .map(|ty| graph.layout_payload(&ty).unwrap())
                .collect::<Vec<_>>(),
        ),
        requests: graph.requests.iter().map(encode).collect(),
        diagnostics: analysis.diagnostics.clone(),
    }
}

fn encode(data: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(data).unwrap()
}

fn test_text(rows: &ResultRows, name: &str) -> Option<Rows> {
    let bytes = rows.artifacts.get(name)?;
    let executable = object::File::parse(bytes.as_slice()).unwrap();
    Some(
        executable
            .sections()
            .filter(|section| section.kind() == SectionKind::Text)
            .map(|section| {
                (
                    section.name().unwrap().to_owned(),
                    section.data().unwrap().to_vec(),
                )
            })
            .collect(),
    )
}

fn changes(before: &Rows, after: &Rows) -> Names {
    after
        .iter()
        .filter(|(name, value)| before.get(*name) != Some(*value))
        .map(|(name, _)| name.clone())
        .collect()
}

fn result_differences(before: &Rows, after: &Rows) -> Names {
    changes(before, after)
        .into_iter()
        .chain(
            before
                .keys()
                .filter(|name| !after.contains_key(*name))
                .cloned(),
        )
        .collect()
}

#[derive(Serialize)]
struct Impact {
    changed: Names,
    processed: Names,
    extra: Names,
    extra_rate: Option<f64>,
    missing: Names,
}

fn impact(changed: Names, processed: Names, refreshed: &Names) -> Impact {
    let extra: Names = processed.difference(&changed).cloned().collect();
    let extra_rate = (!processed.is_empty()).then(|| extra.len() as f64 / processed.len() as f64);
    let missing = changed
        .difference(&processed)
        .filter(|name| !refreshed.contains(*name))
        .cloned()
        .collect();
    Impact {
        changed,
        processed,
        extra,
        extra_rate,
        missing,
    }
}

/// Expand the declaration families reported before building over the entire
/// cold result, including unchanged instances and the objects that contain them.
fn expand_instance_families(
    predicted: &ImpactReport,
    native_inputs: &Rows,
    object_groups: &BTreeMap<String, Names>,
) -> (Names, Names) {
    let items = native_inputs
        .keys()
        .filter(|symbol| {
            predicted.affects_instance_family(symbol) && !predicted.items.contains(*symbol)
        })
        .cloned()
        .collect();
    let objects = object_groups
        .iter()
        .filter(|(symbol, _)| predicted.affects_instance_family(symbol))
        .flat_map(|(_, members)| members)
        .filter(|member| !predicted.objects.contains(*member))
        .cloned()
        .collect();
    (items, objects)
}

#[test]
fn step29c_scores_unchanged_instances_and_their_objects_in_declaration_families() {
    let unchanged = "entry::answer::<i32>".to_owned();
    let new = "entry::answer::<i64>".to_owned();
    let removed = "entry::answer::<bool>".to_owned();
    let neighbor = "entry::other::answer::<i64>".to_owned();
    let predicted = ImpactReport {
        unresolved_instances: [("entry::answer".into(), Names::new())].into(),
        ..ImpactReport::default()
    };
    let cold = [
        (unchanged.clone(), vec![1]),
        (new.clone(), vec![2]),
        (neighbor.clone(), vec![3]),
    ]
    .into();
    let old = [
        (unchanged.clone(), vec![1]),
        (removed.clone(), vec![4]),
        (neighbor.clone(), vec![3]),
    ]
    .into();
    let groups = [
        (new.clone(), [new.clone()].into()),
        (
            unchanged.clone(),
            [unchanged.clone(), neighbor.clone()].into(),
        ),
        (
            neighbor.clone(),
            [unchanged.clone(), neighbor.clone()].into(),
        ),
    ]
    .into();
    let (items, objects) = expand_instance_families(&predicted, &cold, &groups);
    let changed = result_differences(&old, &cold);
    let a9 = impact(changed.clone(), items, &Names::new());
    let objects = impact(changed, objects, &Names::new());
    assert_eq!(a9.processed, [unchanged.clone(), new.clone()].into());
    assert_eq!(a9.extra, [unchanged.clone()].into());
    assert_eq!(a9.missing, [removed.clone()].into());
    assert_eq!(
        objects.processed,
        [new, unchanged.clone(), neighbor.clone()].into()
    );
    assert_eq!(objects.extra, [unchanged, neighbor].into());
    assert_eq!(objects.missing, [removed].into());
}

fn check_rows(name: &str, warm: &ResultRows, cold: &ResultRows) -> bool {
    let objects_match = warm.objects == cold.objects;
    for (kind, left, right) in [
        ("A6", &warm.typed, &cold.typed),
        ("observations", &warm.observations, &cold.observations),
        ("provenance", &warm.provenance, &cold.provenance),
        ("A7", &warm.instances, &cold.instances),
        ("LLVM input", &warm.native_inputs, &cold.native_inputs),
        ("object", &warm.objects, &cold.objects),
        ("artifact", &warm.artifacts, &cold.artifacts),
    ] {
        let differences = changes(left, right)
            .union(&changes(right, left))
            .cloned()
            .collect::<Names>();
        assert!(differences.is_empty(), "{name}: {kind}: {differences:?}");
    }
    assert_eq!(warm.declared, cold.declared, "{name}: declarations");
    assert_eq!(warm.roots, cold.roots, "{name}: roots");
    assert_eq!(warm.layouts, cold.layouts, "{name}: layouts");
    assert_eq!(warm.requests, cold.requests, "{name}: A7 requests");
    assert_eq!(warm.diagnostics, cold.diagnostics, "{name}: diagnostics");
    objects_match
}

fn compare(lanes: &Lanes, name: &str, before: Revision, after: Revision, exit: i32) {
    compare_outputs(lanes, name, before, after, &[("app", exit)]);
}

fn missed_edges(
    before: &ResultRows,
    after: &ResultRows,
    a9: &Impact,
    objects: &Impact,
) -> Vec<serde_json::Value> {
    fn callers(rows: &ResultRows, item: &str) -> BTreeMap<String, Vec<Dependency>> {
        rows.callees
            .iter()
            .filter(|(_, children)| children.contains(item))
            .map(|(owner, _)| {
                let (_, observations): Observations =
                    serde_json::from_slice(&rows.observations[owner]).unwrap();
                (
                    owner.clone(),
                    observations
                        .into_iter()
                        .map(|(key, _)| key)
                        .filter(|key| !matches!(key, Dependency::Tokens(_)))
                        .collect(),
                )
            })
            .collect()
    }
    a9.missing
        .union(&objects.missing)
        .map(|item| {
            serde_json::json!({
                "item": item,
                "old_present": before.typed_values.contains_key(item),
                "new_present": after.typed_values.contains_key(item),
                "old_callers": callers(before, item),
                "new_callers": callers(after, item),
                "old_object_group": before.object_groups.get(item),
                "new_object_group": after.object_groups.get(item),
            })
        })
        .collect()
}

// Record both revisions for all callers of a changed target. A caller that
// stopped using the target still has a new receipt and often a replacement edge.
fn edge_witnesses(
    before: &ResultRows,
    after: &ResultRows,
    a9: &Impact,
    objects: &Impact,
) -> serde_json::Value {
    let targets = a9.changed.union(&objects.changed).collect::<BTreeSet<_>>();
    let callers = before
        .callees
        .iter()
        .chain(&after.callees)
        .filter(|(_, children)| children.iter().any(|target| targets.contains(target)))
        .map(|(caller, _)| caller)
        .collect::<BTreeSet<_>>();
    let rows = |revision: &ResultRows| {
        callers
            .iter()
            .filter_map(|&caller| {
                let children = revision.callees.get(caller)?;
                let (_, reads): Observations =
                    serde_json::from_slice(&revision.observations[caller]).unwrap();
                Some((
                    caller.clone(),
                    serde_json::json!({"calls": children, "reads": reads}),
                ))
            })
            .collect::<BTreeMap<_, _>>()
    };
    serde_json::json!({"before": rows(before), "after": rows(after)})
}

fn native_witnesses(
    before: (&TypedItemBuild, &ResultRows),
    after: (&TypedItemBuild, &ResultRows),
    a9: &Impact,
    objects: &Impact,
) -> serde_json::Value {
    fn symbols(path: &std::path::Path) -> BTreeMap<String, String> {
        let output = Command::new("/usr/lib/llvm-14/bin/llvm-nm")
            .args(["--format=posix", "--print-size"])
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let name = fields.next()?.to_owned();
                Some((name, fields.collect::<Vec<_>>().join(" ")))
            })
            .collect()
    }
    let targets = objects.changed.difference(&a9.changed).collect::<Vec<_>>();
    if targets.is_empty() {
        return serde_json::Value::Null;
    }
    let rows = |(build, graph): (&TypedItemBuild, &ResultRows)| {
        let index = graph.native_index.as_ref().unwrap();
        let facts = index["facts"].as_array().unwrap();
        let receipts = &index["artifacts"];
        let mut groups = BTreeMap::new();
        for (artifact, build) in &build.artifacts {
            let output = build.path.file_name().unwrap().to_str().unwrap();
            let receipt = receipts
                .get("rows")
                .unwrap_or(receipts)
                .as_object()
                .unwrap()
                .iter()
                .find_map(|(key, receipt)| {
                    (key.ends_with(&format!("/{artifact}"))
                        && receipt["output"].as_str() == Some(output))
                    .then_some(receipt)
                })
                .unwrap();
            let roots: laminaria_ir::ra_frontend::typed::ArtifactRoots =
                serde_json::from_slice(&graph.roots[artifact]).unwrap();
            let mut entry = BTreeMap::new();
            for root in roots.exports.values() {
                if let Some(path) = build.item_objects.get(root) {
                    entry.insert(root.clone(), symbols(path));
                }
            }
            groups.insert(format!("{artifact}/@entry"), serde_json::json!({
                "action": receipt["emit_action"], "elf_symbols": symbols(&build.object),
                "root_symbols": entry,
                "root_calls": roots.exports.values().map(|root| (root, graph.native_callees.get(root))).collect::<BTreeMap<_, _>>()
            }));
            for target in &targets {
                let Some(path) = build.item_objects.get(target.as_str()) else {
                    continue;
                };
                let object = path.file_name().unwrap().to_str().unwrap();
                let indexed;
                let units = if let Some(indices) = receipt["indices"].as_array() {
                    indexed = indices
                        .iter()
                        .map(|index| &receipts["unit_table"][index.as_u64().unwrap() as usize])
                        .collect::<Vec<_>>();
                    indexed
                } else {
                    receipt["units"].as_array().into_iter().flatten().collect()
                };
                let action = units
                    .into_iter()
                    .find_map(|unit| (unit[1].as_str() == Some(object)).then_some(&unit[0]));
                let members = build
                    .item_objects
                    .into_iter()
                    .filter(|(_, candidate)| **candidate == *path)
                    .map(|(item, _)| item)
                    .collect::<Vec<_>>();
                let abi_names = members
                    .iter()
                    .flat_map(|item| {
                        std::iter::once(item.as_str()).chain(
                            graph
                                .native_callees
                                .get(*item)
                                .into_iter()
                                .flatten()
                                .map(String::as_str),
                        )
                    })
                    .collect::<BTreeSet<_>>();
                let abi = facts
                    .iter()
                    .filter_map(|fact| {
                        let name = fact[1].as_str()?;
                        (fact[0].as_str() == Some("abi") && abi_names.contains(name))
                            .then_some((name.to_owned(), fact[2].clone()))
                    })
                    .collect::<BTreeMap<_, _>>();
                let calls = members
                    .iter()
                    .map(|item| ((*item).clone(), graph.native_callees.get(*item)))
                    .collect::<BTreeMap<_, _>>();
                let incoming = members
                    .iter()
                    .map(|member| {
                        let readers = graph
                            .native_callees
                            .iter()
                            .filter_map(|(reader, callees)| {
                                callees.contains(*member).then_some(reader)
                            })
                            .collect::<Vec<_>>();
                        ((*member).clone(), readers)
                    })
                    .collect::<BTreeMap<_, _>>();
                groups.insert(format!("{artifact}/{target}"), serde_json::json!({
                    "members": members, "action": action, "object": object, "elf_symbols": symbols(path),
                    "abi": abi, "calls": calls, "incoming": incoming
                }));
            }
        }
        groups
    };
    serde_json::json!({"before": rows(before), "after": rows(after)})
}

#[derive(Default)]
struct TestEditOutcome {
    changed_execution: Names,
    changed_text: Names,
    selected: Names,
    overpredicted_objects: Names,
}

fn compare_outputs(
    lanes: &Lanes,
    name: &str,
    before: Revision,
    after: Revision,
    outputs: &[(&str, i32)],
) -> TestEditOutcome {
    if std::env::var("LAMINARIA_TYPED_IMPACT_CASE").is_ok_and(|prefix| !name.starts_with(&prefix)) {
        return TestEditOutcome::default();
    }
    let [old_tests, new_tests] = [&before, &after].map(|revision| {
        revision
            .artifacts
            .iter()
            .filter(|(_, request)| matches!(request, Artifact::Test(_)))
            .map(|(name, _)| name.clone())
            .collect::<Names>()
    });
    let before_view = before.view();
    let before_build = lanes
        .warm
        .build_typed(&before_view, TYPED_BUDGET)
        .unwrap_or_else(|error| panic!("{name}: old cold: {error}"));
    assert!(
        !before_build.analysis.cache_loaded && before_build.analysis.database_built,
        "{name}: edited baseline must start cold"
    );
    let before = capture(&before_view, &before_build);
    let observed = lanes.warm.record_test_coverage(&before_view).unwrap();
    let previous = lanes
        .warm
        .published_typed_cache(&before_view)
        .unwrap()
        .expect("the previous build published its graph and object partition");
    let edited = after.view();
    let predicted = edited.predict_impact(&previous).unwrap();
    let plan = lanes
        .warm
        .predict_typed_impact(&edited, &previous, TYPED_BUDGET)
        .unwrap();
    let warm = lanes
        .warm
        .build_typed(&edited, TYPED_BUDGET)
        .unwrap_or_else(|error| panic!("{name}: warm: {error}"));
    lanes
        .llvm_resends
        .set(lanes.llvm_resends.get() + warm.metrics.llvm_items);
    if name.starts_with("shared-region/call-edge/") {
        lanes
            .shared_edge_resends
            .set(lanes.shared_edge_resends.get() + warm.metrics.llvm_items);
    }
    let warm_rows = capture(&edited, &warm);
    let fresh = after.view();
    let cold = lanes
        .cold
        .build_typed(&fresh, TYPED_BUDGET)
        .unwrap_or_else(|error| panic!("{name}: new cold: {error}"));
    let cold_rows = capture(&fresh, &cold);
    assert!(
        !cold.analysis.cache_loaded && cold.analysis.database_built,
        "{name}"
    );
    let objects_match = check_rows(name, &warm_rows, &cold_rows);
    if std::env::var_os("LAMINARIA_STEP29C_QUERY_WITNESSES").is_some() {
        for (mode, build) in [("before", &before_build), ("after", &cold)] {
            for (artifact, _) in outputs {
                let Some(executable) = build.artifacts.get(*artifact) else {
                    continue;
                };
                let output = Command::new(&executable.path).output().unwrap();
                println!(
                    "cold-exit {}",
                    serde_json::json!({
                        "case": name,
                        "revision": mode,
                        "artifact": artifact,
                        "cache_loaded": build.analysis.cache_loaded,
                        "database_built": build.analysis.database_built,
                        "status": output.status.code(),
                        "stdout_bytes": output.stdout.len(),
                        "stderr_bytes": output.stderr.len(),
                    })
                );
            }
        }
    }
    let outcome = {
        let change = edited.detect_changes(TYPED_BUDGET, &previous).unwrap();
        let no_refresh = Names::new();
        let actual_typed = result_differences(&before.typed_values, &cold_rows.typed_values);
        let predicted_changes = change
            .added
            .into_iter()
            .chain(change.modified)
            .chain(change.removed)
            .collect();
        let tests: Names = old_tests.union(&new_tests).cloned().collect();
        let cold_coverage = (!new_tests.is_empty()).then(|| {
            lanes.cold.record_test_coverage(&fresh).unwrap();
            lanes.cold.published_typed_cache(&fresh).unwrap().unwrap()
        });
        let mut tests_without_execution = Names::new();
        let test_code_changes = tests
            .iter()
            .filter(|test| test_text(&before, test) != test_text(&cold_rows, test))
            .cloned()
            .collect::<Names>();
        let mut native_test_changes = test_code_changes.clone();
        let actual_tests: Names = tests
            .iter()
            .filter(|test| {
                let result = |build: &TypedItemBuild, present: &Names| {
                    present.contains(*test).then(|| {
                        let output = Command::new(&build.artifacts[*test].path).output().unwrap();
                        (output.status, output.stdout, output.stderr)
                    })
                };
                let expected = result(&cold, &new_tests);
                assert_eq!(result(&warm, &new_tests), expected, "{name}: {test}");
                let before_items = previous.recorded_test_items(test);
                let after_items = cold_coverage
                    .as_ref()
                    .and_then(|cache| cache.recorded_test_items(test));
                let execution_changed = match (before_items, after_items) {
                    (Some(old), Some(new)) => {
                        old != new
                            || old.iter().any(|item| {
                                before.native_inputs.get(item) != cold_rows.native_inputs.get(item)
                            })
                    }
                    _ => {
                        if old_tests.contains(*test) && new_tests.contains(*test) {
                            tests_without_execution.insert((*test).clone());
                        }
                        false
                    }
                };
                let result_changed = result(&before_build, &old_tests) != expected;
                if result_changed {
                    native_test_changes.insert((*test).clone());
                }
                result_changed || execution_changed
            })
            .cloned()
            .collect();
        let actual_a9 = result_differences(&before.native_inputs, &cold_rows.native_inputs);
        let actual_objects = result_differences(&before.objects, &cold_rows.objects);
        let actual_artifacts = result_differences(&before.artifacts, &cold_rows.artifacts);
        let (unresolved_a9, unresolved_objects) = expand_instance_families(
            &predicted,
            &cold_rows.native_inputs,
            &cold_rows.object_groups,
        );
        let a9 = impact(
            actual_a9.clone(),
            predicted.items.union(&unresolved_a9).cloned().collect(),
            &no_refresh,
        );
        let objects = impact(
            actual_objects.clone(),
            predicted
                .objects
                .union(&unresolved_objects)
                .cloned()
                .collect(),
            &no_refresh,
        );
        let test_scope = impact(actual_tests.clone(), predicted.tests.clone(), &no_refresh);
        let artifact_scope = impact(
            actual_artifacts.clone(),
            predicted.artifacts.keys().cloned().collect(),
            &no_refresh,
        );
        let witnesses = std::env::var_os("LAMINARIA_STEP29C_QUERY_WITNESSES")
            .map(|_| missed_edges(&before, &cold_rows, &a9, &objects));
        let details = witnesses.as_ref().map(|_| {
            serde_json::json!({
                "edges": edge_witnesses(&before, &cold_rows, &a9, &objects),
                "native": native_witnesses((&before_build, &before), (&cold, &cold_rows), &a9, &objects)
            })
        });
        let change_score = impact(actual_typed, predicted_changes, &no_refresh);
        println!(
            "independent-query {}",
            serde_json::json!({
                "case": name,
                "change": change_score,
                "artifacts": artifact_scope,
                "a9": a9,
                "objects": objects,
                "witnesses": witnesses,
                "details": details,
                "prediction_edges": witnesses.as_ref().map(|_| &predicted.explanation),
                "tests": test_scope,
                "test_text_changes": test_code_changes,
                "tests_without_execution": tests_without_execution,
                "unknown_test_coverage": predicted.unknown_test_coverage.len(),
                "recorded_test_coverage": observed.recorded.len(),
                "unavailable_test_coverage": observed.unavailable,
                "candidate_items": predicted.candidate_items,
                "unresolved_items": predicted.unresolved_scopes,
                "unresolved_names": predicted.unresolved_names,
                "unresolved_instances": predicted.unresolved_instances,
                "unenumerated_a9": unresolved_a9,
                "unenumerated_objects": unresolved_objects,
            })
        );
        for (kind, score) in [
            ("change", &change_score),
            ("A9", &a9),
            ("object", &objects),
            ("artifact", &artifact_scope),
            ("test", &test_scope),
        ] {
            assert!(
                score.missing.is_empty(),
                "{name}: {kind}: {:?}",
                score.missing
            );
        }
        println!(
            "generation-plan {}",
            serde_json::json!({
                "case": name,
                "artifacts": impact(actual_artifacts, plan.artifacts, &no_refresh),
                "a9": impact(actual_a9, plan.items, &no_refresh),
                "objects": impact(actual_objects, plan.objects, &no_refresh),
                "tests": impact(native_test_changes, plan.tests, &no_refresh),
                "unresolved_native_demand": plan.unresolved_native_demand,
            })
        );
        TestEditOutcome {
            changed_execution: actual_tests,
            changed_text: test_code_changes,
            selected: predicted.tests,
            overpredicted_objects: objects.extra,
        }
    };
    for (mode, build) in [("incremental", &warm), ("cold", &cold)] {
        for (artifact, value) in outputs
            .iter()
            .copied()
            .chain([("sibling", 31), ("apart", 37)])
        {
            let output = Command::new(&build.artifacts[artifact].path)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(value),
                "{name}: {mode} {artifact}"
            );
            if name == "signature-effectful-discard" && artifact == "app" {
                assert_eq!(output.stdout, b"B", "{name}: {mode} {artifact}");
            }
            if name == "native-arguments/effect" && artifact == "app" {
                assert_eq!(output.stdout, b"XA", "{name}: {mode} {artifact}");
            }
            if name.starts_with("shared-region/effect/") && matches!(artifact, "app" | "smoke") {
                let mut expected = vec![if artifact == "app" { b'A' } else { b'B' }];
                expected.extend(std::iter::repeat_n(b'Z', 400 - 400 / 2));
                // The edited node is on the right branch of the root. Every
                // leaf under the left branch must run before the new effect.
                expected.insert(1 + leaves_at_node(2, 400), b'X');
                assert_eq!(output.stdout, expected, "{name}: {mode} {artifact}");
            }
        }
    }
    let analysis = &warm.analysis;
    assert!(analysis.cache_loaded, "{name}: shared graph continuity");
    let declared = |items: Names| {
        items
            .iter()
            .map(|symbol| {
                cold_rows
                    .declared
                    .get(symbol)
                    .or_else(|| before.declared.get(symbol))
                    .unwrap_or(symbol)
                    .clone()
            })
            .collect::<Names>()
    };
    let prepared = analysis.prepared_bodies.iter().cloned().collect::<Names>();
    if name == "visibility-library/macro" {
        assert!(prepared.is_empty(), "{name}: the existing body is reusable");
        assert!(!before_build.artifacts["api"].items.contains("entry::read"));
        assert!(warm.artifacts["api"].items.contains("entry::read"));
    }
    if name.starts_with("matrix/visibility/") && name.ends_with("/cfg") {
        assert!(
            prepared.is_empty(),
            "{name}: active AST changed only in visibility"
        );
        assert!(
            analysis.verified_bodies.is_empty(),
            "{name}: the effective declaration tree covers the readers"
        );
    }
    if name.starts_with("matrix/visibility/") && name.ends_with("/macro") {
        assert!(
            prepared.is_empty(),
            "{name}: expansion changed only in visibility"
        );
        assert_eq!(analysis.verified_bodies.len(), 2, "{name}: expanded bodies");
        assert!(
            analysis
                .verified_bodies
                .iter()
                .all(|name| name.contains("::m::")),
            "{name}: ordinary readers reuse the declaration tree"
        );
    }
    assert!(
        !prepared.contains("apart::main"),
        "{name}: independent root"
    );
    assert!(
        !warm.llvm_inputs.contains("apart::main"),
        "{name}: independent native entry"
    );
    match name {
        "generic-body" => assert_eq!(prepared, BTreeSet::from(["entry::answer".into()])),
        "public-add" | "public-remove" | "public-remove-descendant" => {
            assert!(prepared.is_empty(), "{name}: visibility changed only");
            assert_eq!(analysis.projected_bodies.as_slice(), ["entry::api"]);
            assert!(analysis
                .reused_bodies
                .iter()
                .any(|body| body == "entry::main"));
        }
        "matrix/visibility/local/direct" => {
            assert!(prepared.is_empty(), "{name}: visibility changed only");
            assert!(analysis
                .projected_bodies
                .iter()
                .any(|body| body == "entry::m::read"));
            assert!(analysis
                .reused_bodies
                .iter()
                .any(|body| body == "entry::m::relay"));
        }
        "cfg" | "feature" => {
            assert!(analysis.restamped_files.is_empty(), "{name}: syntax stamps");
            assert_eq!(prepared, BTreeSet::from(["entry::selected".into()]));
        }
        "dependency-version" => {
            assert!(analysis.cache_loaded, "{name}: shared graph continuity");
            assert_eq!(
                prepared,
                BTreeSet::from(["dep_v2::read".into(), "entry::main".into()])
            );
        }
        "sysroot-edit" => {
            assert_eq!(prepared, BTreeSet::from(["core_fixture::read".into()]));
            assert!(analysis.verified_bodies.contains("entry::main"));
        }
        "arbitrary-struct-independent" => assert!(prepared.is_empty(), "{name}"),
        _ => {}
    }
    let refresh = &declared(analysis.projected_bodies.iter().cloned().collect()) - &prepared;
    let a6 = impact(
        declared(changes(&before.typed, &cold_rows.typed)),
        prepared,
        &refresh,
    );
    let checked = &a6.processed | &declared(analysis.verified_bodies.iter().cloned().collect());
    let a6_with_verification = impact(a6.changed.clone(), checked, &refresh);
    let a7 = impact(
        changes(&before.instances, &cold_rows.instances),
        analysis.monomorphized_bodies.iter().cloned().collect(),
        &Names::new(),
    );
    let changed_objects = changes(&before.objects, &cold_rows.objects);
    // A physical object can already be present or be produced by another
    // logical terminal with the same owned body. Its aliases are checked
    // against the cold link above and need no additional LLVM input.
    let available_objects = before
        .objects
        .values()
        .chain(
            warm.llvm_inputs
                .iter()
                .filter_map(|name| cold_rows.objects.get(name)),
        )
        .collect::<BTreeSet<_>>();
    let rebound = cold_rows
        .objects
        .iter()
        .filter(|(_, object)| available_objects.contains(object))
        .map(|(name, _)| name.clone())
        .collect();
    let objects = impact(changed_objects, warm.llvm_inputs.clone(), &rebound);
    let native_changes = changes(&before.native_inputs, &cold_rows.native_inputs);
    let mut llvm = impact(native_changes.clone(), warm.llvm_inputs.clone(), &rebound);
    // An input that the cold result does not need has no required codegen.
    llvm.missing
        .retain(|name| cold_rows.objects.contains_key(name));
    let summary_extra = &warm.llvm_summary_inputs - &native_changes;
    let region_edit = name.starts_with("shared-region/");
    let region_resources = region_edit.then(|| {
        use std::os::unix::fs::MetadataExt;
        serde_json::json!({
            "edited_cas": warm.metrics.cas_allocated,
            "cold_cas": cold.metrics.cas_allocated,
            "largest_executable": outputs.iter().map(|(artifact, _)| {
                fs::metadata(&warm.artifacts[*artifact].path).unwrap().blocks() * 512
            }).max(),
        })
    });
    assert_eq!(warm.metrics.llvm_items, llvm.processed.len(), "{name}");
    assert_eq!(cold.metrics.llvm_items, cold.llvm_inputs.len(), "{name}");
    assert_eq!(
        warm.metrics.llvm_summary_items,
        warm.llvm_summary_inputs.len(),
        "{name}"
    );
    assert_eq!(
        cold.metrics.llvm_summary_items,
        cold.llvm_summary_inputs.len(),
        "{name}"
    );
    let scope_extra = a6
        .extra
        .iter()
        .filter(|item| {
            item.split_once("::")
                .is_some_and(|(owner, _)| analysis.invalidated_scopes.contains(owner))
        })
        .collect::<Vec<_>>();
    println!(
        "typed-impact {}",
        serde_json::json!({
            "case": name,
            "cache_loaded": analysis.cache_loaded,
            "database_built": analysis.database_built,
            "name_scopes": analysis.name_scopes,
            "verified_bodies": analysis.verified_bodies,
            "changed_roots": changes(&before.roots, &cold_rows.roots),
            "scope_invalidations": analysis.invalidated_scopes,
            "scope_extra_a6": scope_extra,
            "restamped_files": analysis.restamped_files
                .iter().map(|file| (&file.owner, &file.path, file.opaque)).collect::<Vec<_>>(),
            "a6": a6,
            "a6_with_verification": a6_with_verification,
            "a6_refreshed": refresh,
            "a7": a7,
            "llvm": llvm,
            "llvm_summary": { "processed": warm.llvm_summary_inputs, "extra": summary_extra },
            "object_check": { "matches_cold": objects_match, "missing": objects.missing },
            "cas": { "cold": cold.metrics.cas_allocated, "edited": warm.metrics.cas_allocated },
            "region_resources": region_resources,
            "removed": before.typed.keys().filter(|key| !cold_rows.typed.contains_key(*key))
                .collect::<BTreeSet<_>>(),
        })
    );
    if name == "shared-region/signature/7" {
        assert!(warm.llvm_inputs.contains("entry::shared7"));
    }
    if let Some(leaf) = name.strip_prefix("shared-region/terminal-body/") {
        assert_eq!(warm.llvm_inputs, [format!("entry::shared{leaf}")].into());
        assert_eq!(warm.metrics.llvm_summary_items, 0);
    }
    if let Some(resources) = region_resources {
        assert_eq!(resources["largest_executable"], 8192, "{name}");
    }
    if matches!(
        name,
        "type-annotation-width" | "signature-reader" | "signature-unused-chain"
    ) || name.starts_with("review/raw-result-")
    {
        assert!(
            warm.llvm_inputs.is_empty(),
            "{name}: no surviving native signature dependency"
        );
    }
    if name == "review/signature-impl-selection/local/direct" {
        assert!(!warm.llvm_inputs.contains("entry::make"));
    }
    for (stage, row) in [("A6", a6), ("A7", a7), ("LLVM", llvm), ("object", objects)] {
        assert!(row.missing.is_empty(), "{name}: {stage}: {:?}", row.missing);
    }
    lanes.clear();
    outcome
}

fn specialized_edits(lanes: &Lanes) {
    let cfg = || RustConfiguration::for_target(TARGET);
    for (shape, declarations, first, second) in [
        (
            "concrete",
            "pub struct W<T>(T);
             impl W<i32> { pub fn get() -> i32 { 41 } }
             impl W<bool> { pub fn get() -> i32 { 42 } }
             pub type First = W<i32>; pub type Second = W<bool>;",
            "W::<i32>",
            "W::<bool>",
        ),
        (
            "partial",
            "pub struct P<A, B>(A, B);
             impl<A> P<A, i32> { pub fn get() -> i32 { 41 } }
             impl<B> P<B, bool> { pub fn get() -> i32 { 42 } }
             pub type First = P<bool, i32>; pub type Second = P<bool, bool>;",
            "P::<bool, i32>",
            "P::<bool, bool>",
        ),
    ] {
        for (location, qualifier) in [("local", ""), ("dependency", "provider::")] {
            for (spelling, before, after) in
                [("direct", first, second), ("alias", "First", "Second")]
            {
                let revision = |query: &str| {
                    let entry = format!(
                        "mod neighbor;
                        fn sibling() -> i32 {{ neighbor::unaffected() }}
                        fn main() -> i32 {{ {query} }}"
                    );
                    if qualifier.is_empty() {
                        workspace(&format!("{declarations}\n{entry}"), cfg(), None)
                    } else {
                        workspace(&entry, cfg(), Some(("provider", "dep", declarations)))
                    }
                };
                let before = format!("{qualifier}{before}::get()");
                let after = format!("{qualifier}{after}::get()");
                compare(
                    lanes,
                    &format!("specialization/{shape}/{location}/{spelling}"),
                    revision(&before),
                    revision(&after),
                    42,
                );
                if spelling == "direct" {
                    compare(
                        lanes,
                        &format!("specialization/{shape}/{location}/coexist"),
                        revision(&before),
                        revision(&format!("let _first = {before}; {after}")),
                        42,
                    );
                }
            }
        }
        for same_name in [false, true] {
            let source = format!(
                "{declarations}
                fn main() -> i32 {{ {first}::get() }}
                fn other() -> i32 {{ {second}::get() }}"
            );
            let name = if same_name { "app" } else { "other" };
            let mut after = revision(&source);
            after.artifacts.remove("app");
            after
                .artifacts
                .insert(name.into(), Artifact::Bin("entry::other".into()));
            compare_outputs(
                lanes,
                &format!("artifact-request/{shape}/{name}"),
                revision(&source),
                after,
                &[(name, 42)],
            );
        }
    }
    let template = "struct G<T>(T); impl<A> G<A> { fn get() -> i32 { 43 } }";
    compare(
        lanes,
        "generic-substitution/inherent",
        revision(&format!(
            "{template} fn main() -> i32 {{ G::<i32>::get() }}"
        )),
        revision(&format!(
            "{template} fn main() -> i32 {{ G::<bool>::get() }}"
        )),
        43,
    );
}

fn rejected(lanes: &Lanes, name: &str, before: Revision, after: Revision, message: &str) {
    if std::env::var("LAMINARIA_TYPED_IMPACT_CASE").is_ok_and(|prefix| !name.starts_with(&prefix)) {
        return;
    }
    let handoff = &lanes.warm;
    handoff.build_typed(&before.view(), TYPED_BUDGET).unwrap();
    let generation = handoff.typed_revision().unwrap();
    let warm = handoff
        .build_typed(&after.view(), TYPED_BUDGET)
        .unwrap_err();
    let cold = lanes
        .cold
        .build_typed(&after.view(), TYPED_BUDGET)
        .unwrap_err();
    assert_eq!(warm.kind(), cold.kind(), "{name}");
    assert_eq!(warm.to_string(), cold.to_string(), "{name}");
    assert!(cold.to_string().contains(message), "{name}: {cold}");
    let reads = |error: &std::io::Error| {
        error
            .get_ref()
            .and_then(|cause| cause.downcast_ref::<RejectedDemand>())
            .map(|demand| demand.reads.clone())
    };
    assert_eq!(reads(&warm), reads(&cold), "{name}: rejection evidence");
    assert_eq!(
        generation,
        handoff.typed_revision().unwrap(),
        "{name}: published"
    );
    println!(
        "typed-impact {}",
        serde_json::json!({"case": name, "rejected": cold.to_string()})
    );
    lanes.clear();
}

#[derive(Clone, Copy)]
enum Place {
    Local,
    Dependency,
    Intermediate,
}

impl Place {
    fn name(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Dependency => "dependency",
            Self::Intermediate => "intermediate",
        }
    }

    fn revision(self, declarations: &str, query: &str, cfg: RustConfiguration) -> Revision {
        self.configured(declarations, query, cfg, None)
    }

    fn configured(
        self,
        declarations: &str,
        query: &str,
        cfg: RustConfiguration,
        version: Option<(&str, &str)>,
    ) -> Revision {
        let entry = "mod neighbor; fn sibling() -> i32 { neighbor::unaffected() }";
        if matches!(self, Self::Local) {
            return workspace(
                &format!("{entry}\n{declarations}\nfn main() -> i32 {{ {query} }}"),
                cfg,
                None,
            );
        }
        let key = match self {
            Self::Dependency => "dep",
            Self::Intermediate => "middle",
            Self::Local => unreachable!(),
        };
        let source = format!("{declarations}\npub fn invoke() -> i32 {{ {query} }}");
        let mut dependencies = match self {
            Self::Intermediate => [("base", "base")].into(),
            _ => BTreeMap::new(),
        };
        let (source, invoke) = if matches!(self, Self::Intermediate) {
            (
                source + "\npub fn through() -> i32 { base::zero() }",
                "let _through = provider::through(); provider::invoke()",
            )
        } else {
            (source, "provider::invoke()")
        };
        let mut view = workspace(
            &format!("{entry}\nfn main() -> i32 {{ {invoke} }}"),
            RustConfiguration::for_target(TARGET),
            Some(("provider", key, &source)),
        );
        if matches!(self, Self::Intermediate) {
            view.crates
                .push(typed_source("base", "pub fn zero() -> i32 { 0 }"));
        }
        if let Some((version_key, text)) = version {
            dependencies.insert("version", version_key);
            view.crates.push(typed_source(version_key, text));
        }
        view.crates[1] = OwnedCrate::from_input(
            CrateInput {
                key,
                name: key,
                edition: "2021",
                root: "lib.rs",
                files: [("lib.rs", source.as_str())].into(),
                dependencies,
            },
            cfg,
        );
        view
    }
}

fn staged(
    place: Place,
    before: &str,
    after: &str,
    query: &str,
    mechanism: &str,
) -> (Revision, Revision) {
    let base = RustConfiguration::for_target(TARGET);
    match mechanism {
        "direct" => (
            place.revision(before, query, base.clone()),
            place.revision(after, query, base),
        ),
        "cfg" => {
            let text = format!(
                "#[cfg(not(feature = \"edit\"))]
                 mod selected {{ {before} pub fn run() -> i32 {{ {query} }} }}
                 #[cfg(feature = \"edit\")]
                 mod selected {{ {after} pub fn run() -> i32 {{ {query} }} }}"
            );
            let mut edited = base.clone();
            edited.features.insert("edit".into());
            (
                place.revision(&text, "selected::run()", base),
                place.revision(&text, "selected::run()", edited),
            )
        }
        "macro" => {
            let text = |body| {
                format!(
                    "macro_rules! declaration {{ () => {{ {body} }} }}
                 declaration!();"
                )
            };
            (
                place.revision(&text(before), query, base.clone()),
                place.revision(&text(after), query, base),
            )
        }
        _ => unreachable!(),
    }
}

fn generated_edits(lanes: &Lanes) {
    let variants = [
        (
            "body",
            "fn leaf() -> i32 { 2 }",
            "fn leaf() -> i32 { 3 }",
            "leaf()",
            3,
        ),
        (
            "signature",
            "fn r#try(a: i32, _b: i32) -> i32 { a }",
            "fn r#try(_b: i32, a: i32) -> i32 { a }",
            "r#try(6, 7)",
            7,
        ),
        (
            "visibility",
            "mod m { fn read() -> i32 { 8 } pub fn relay() -> i32 { read() } }",
            "mod m { pub\n fn read() -> i32 { 8 } pub fn relay() -> i32 { read() } }",
            "m::relay()",
            8,
        ),
        (
            "impl",
            "struct Tag; trait Read { fn read(&self) -> i32 { 10 } } impl Read for Tag {}",
            "struct Tag; trait Read { fn read(&self) -> i32 { 10 } } impl Read for Tag {}
             impl Tag { fn read(&self) -> i32 { 11 } }",
            "let tag = Tag; tag.read()",
            11,
        ),
        (
            "trait-default",
            "struct Tag; trait Read { fn read(&self) -> i32 { 10 } } impl Read for Tag {}",
            "struct Tag; trait Read { fn read(&self) -> i32 { 12 } } impl Read for Tag {}",
            "let tag = Tag; tag.read()",
            12,
        ),
        (
            "trait-override",
            "struct Tag; trait Read { fn read(&self) -> i32 { 10 } } impl Read for Tag {}",
            "struct Tag; trait Read { fn read(&self) -> i32 { 10 } }
             impl Read for Tag { fn read(&self) -> i32 { 11 } }",
            "let tag = Tag; tag.read()",
            11,
        ),
        (
            "use",
            "mod a { pub fn read() -> i32 { 14 } } mod b { pub fn read() -> i32 { 15 } }
                 use a::read as choose;",
            "mod a { pub fn read() -> i32 { 14 } } mod b { pub fn read() -> i32 { 15 } }
             use b::read as choose;",
            "choose()",
            15,
        ),
        (
            "glob",
            "mod a { pub fn read() -> i32 { 14 } } mod b { pub fn read() -> i32 { 15 } } use a::*;",
            "mod a { pub fn read() -> i32 { 14 } } mod b { pub fn read() -> i32 { 15 } } use b::*;",
            "read()",
            15,
        ),
        (
            "macro",
            "macro_rules! pick { () => { fn read() -> i32 { 16 } } } pick!();",
            "macro_rules! pick { () => { fn read() -> i32 { 17 } } } pick!();",
            "read()",
            17,
        ),
        (
            "cfg-feature",
            "#[cfg(not(feature = \"other\"))] fn read() -> i32 { 19 }",
            "#[cfg(not(feature = \"other\"))] fn read() -> i32 { 20 }",
            "read()",
            20,
        ),
    ];
    for (kind, old, new, query, exit) in variants {
        for place in [Place::Local, Place::Dependency, Place::Intermediate] {
            for mechanism in ["direct", "cfg", "macro"] {
                let name = format!("matrix/{kind}/{}/{mechanism}", place.name());
                let (before, after) = staged(place, old, new, query, mechanism);
                compare(lanes, &name, before, after, exit);
            }
        }
    }
    let private = "mod m { fn read() -> i32 { 8 } pub fn relay() -> i32 { read() } }";
    let widened_and_edited =
        "mod m { pub fn read() -> i32 { 9 } pub fn relay() -> i32 { read() } }";
    for mechanism in ["cfg", "macro"] {
        let (before, after) = staged(
            Place::Dependency,
            private,
            widened_and_edited,
            "m::relay()",
            mechanism,
        );
        compare(
            lanes,
            &format!("visibility-with-body-change/{mechanism}"),
            before,
            after,
            9,
        );
    }
    let public = private.replace("fn read", "pub fn read");
    let (before, after) = staged(Place::Local, &public, private, "m::read()", "macro");
    rejected(
        lanes,
        "visibility-narrowing/macro",
        before,
        after,
        "unresolved name read",
    );
    let library = |export| {
        visibility(&format!(
            "macro_rules! exports {{ () => {{ {export} fn read() -> i32 {{ 8 }} }} }}
             exports!(); fn main() -> i32 {{ read() }}"
        ))
    };
    compare(
        lanes,
        "visibility-library/macro",
        library(""),
        library("pub"),
        8,
    );
    for place in [Place::Dependency, Place::Intermediate] {
        let revision = |key: &str, value| {
            let cfg = RustConfiguration::for_target(TARGET);
            place.configured(
                "",
                "version::value()",
                cfg,
                Some((key, &format!("pub fn value() -> i32 {{ {value} }}"))),
            )
        };
        compare(
            lanes,
            &format!("matrix/dependency-version/{}/direct", place.name()),
            revision("v1", 21),
            revision("v2", 22),
            22,
        );
    }
}

fn reviewed_edits(lanes: &Lanes) {
    let base = RustConfiguration::for_target(TARGET);
    let implementation = |body: &str| {
        format!(
            "use traits::Read; struct Tag; {body}
         pub fn run() -> i32 {{ let tag = Tag; tag.read() }}"
        )
    };
    let trait_source = typed_source("traits", "pub trait Read { fn read(&self) -> i32 { 10 } }");
    let direct = |body: &str, cfg, intermediate: bool| {
        let entry = "mod neighbor; fn sibling() -> i32 { neighbor::unaffected() }";
        let source = implementation(body);
        if intermediate {
            let mut view = workspace(
                &format!("{entry}\nfn main() -> i32 {{ middle::run() }}"),
                base.clone(),
                Some(("middle", "middle", &source)),
            );
            view.crates[1] = OwnedCrate::from_input(
                CrateInput {
                    key: "middle",
                    name: "middle",
                    edition: "2021",
                    root: "lib.rs",
                    files: [("lib.rs", source.as_str())].into(),
                    dependencies: [("traits", "traits")].into(),
                },
                cfg,
            );
            view.crates.push(trait_source.clone());
            view
        } else {
            workspace(
                &format!("{entry}\n{source}\nfn main() -> i32 {{ run() }}"),
                cfg,
                Some((
                    "traits",
                    "traits",
                    "pub trait Read { fn read(&self) -> i32 { 10 } }",
                )),
            )
        }
    };
    let default = "impl Read for Tag {}";
    let overridden = "impl Read for Tag { fn read(&self) -> i32 { 11 } }";
    let conditional = "#[cfg(not(active))] impl Read for Tag {}
        #[cfg(active)] impl Read for Tag { fn read(&self) -> i32 { 11 } }";
    let mut active = base.clone();
    active.custom_cfg.push("active".into());
    for (name, before, after, result) in [
        (
            "review/trait-override/local/direct",
            direct(default, base.clone(), false),
            direct(overridden, base.clone(), false),
            11,
        ),
        (
            "review/trait-override/local/cfg",
            direct(conditional, base.clone(), false),
            direct(conditional, active.clone(), false),
            11,
        ),
        (
            "review/trait-override/intermediate/direct",
            direct(default, base.clone(), true),
            direct(overridden, base.clone(), true),
            11,
        ),
        (
            "review/trait-override-removal/local/direct",
            direct(overridden, base.clone(), false),
            direct(default, base.clone(), false),
            10,
        ),
    ] {
        compare(lanes, name, before, after, result);
    }
    for place in [Place::Local, Place::Dependency] {
        let id = place.name();
        compare(
            lanes,
            &format!("review/raw-parameters/{id}/direct"),
            place.revision(
                "fn r#try(a: i32, b: i32) -> i32 { a }",
                "r#try(6, 7)",
                base.clone(),
            ),
            place.revision(
                "fn r#try(b: i32, a: i32) -> i32 { a }",
                "r#try(6, 7)",
                base.clone(),
            ),
            7,
        );
        for (name, prefix, query) in [
            ("qualified", "", "let _unused = r#inner::r#try(); 9"),
            (
                "renamed",
                "use r#inner::r#try as choice;",
                "let _unused = choice(); 9",
            ),
        ] {
            let source = |ty| format!("mod r#inner {{ pub fn r#try() -> {ty} {{ 6 }} }} {prefix}");
            compare(
                lanes,
                &format!("review/raw-result-{name}/{id}/direct"),
                place.revision(&source("i32"), query, base.clone()),
                place.revision(&source("i64"), query, base.clone()),
                9,
            );
        }
    }
    let same = "trait Read { fn read(&self) -> i32 { 10 } } struct Tag; impl Read for Tag {}";
    compare(
        lanes,
        "review/trait-override-same-crate/local/direct",
        revision(&format!(
            "{same} fn main() -> i32 {{ let tag = Tag; tag.read() }}"
        )),
        revision(&format!(
            "{} fn main() -> i32 {{ let tag = Tag; tag.read() }}",
            same.replace(default, overridden)
        )),
        11,
    );
    compare(
        lanes,
        "review/ordinary-parameters/local/direct",
        revision("fn pick(a: i32, b: i32) -> i32 { a } fn main() -> i32 { pick(6, 7) }"),
        revision("fn pick(b: i32, a: i32) -> i32 { a } fn main() -> i32 { pick(6, 7) }"),
        7,
    );

    let imported = |extra: &str| {
        format!(
            "mod neighbor; fn sibling() -> i32 {{ neighbor::unaffected() }}
         use upstream::*; {extra} fn main() -> i32 {{ pick() }}"
        )
    };
    let glob = |extra: &str, source: &str, cfg| {
        workspace(&imported(extra), cfg, Some(("upstream", "dep", source)))
    };
    let upstream = "pub fn pick() -> i32 { 14 }";
    let renamed = "mod original { pub fn read() -> i32 { 14 } } pub use original::read as pick;";
    let hidden = "fn pick() -> i32 { 18 }";
    let empty = || glob("", upstream, base.clone());
    compare(
        lanes,
        "review/glob-rename-shadow/local/direct",
        glob("", renamed, base.clone()),
        glob("fn pick() -> i32 { 15 }", renamed, base.clone()),
        15,
    );
    compare(
        lanes,
        "review/glob-unrelated/dependency/direct",
        empty(),
        glob(
            "",
            &format!("{upstream} pub fn spare() -> i32 {{ 2 }}"),
            base.clone(),
        ),
        14,
    );
    compare(
        lanes,
        "review/glob-shadow/local/direct",
        empty(),
        glob(hidden, upstream, base.clone()),
        18,
    );
    let gated = "#[cfg(active)] fn pick() -> i32 { 18 }";
    compare(
        lanes,
        "review/glob-shadow/local/cfg",
        glob(gated, upstream, base.clone()),
        glob(gated, upstream, active.clone()),
        18,
    );
    let conflict = |visibility: &str| {
        format!("{upstream} mod other {{ {visibility} fn pick() -> i32 {{ 15 }} }}")
    };
    let imports = "use upstream::other::*;";
    for (name, source) in [
        (
            "glob-ambiguous-add",
            format!("{upstream} pub mod other {{}}"),
        ),
        ("glob-ambiguous-public", conflict("")),
    ] {
        let source = source.replace(" mod other", " pub mod other");
        let after = conflict("pub").replace(" mod other", " pub mod other");
        rejected(
            lanes,
            &format!("review/{name}/dependency/direct"),
            glob(imports, &source, base.clone()),
            glob(imports, &after, base.clone()),
            "ambiguous glob import",
        );
    }
    let method = "struct Tag; trait Read { fn r#try(&self) -> i32 { 10 } }
        impl Read for Tag {} fn main() -> i32 { let tag = Tag; tag.r#try() }";
    compare(
        lanes,
        "review/raw-inherent/local/direct",
        revision(method),
        revision(&format!(
            "{method}\nimpl Tag {{ fn r#try(&self) -> i32 {{ 21 }} }}"
        )),
        21,
    );
    let inherent = format!(
        "{method}\n#[cfg(active)] impl Tag {{ fn r#try(&self) -> i32 {{ 11 }} }}
        mod neighbor; fn sibling() -> i32 {{ neighbor::unaffected() }}"
    );
    compare(
        lanes,
        "review/inherent/local/cfg",
        workspace(&inherent, base.clone(), None),
        workspace(&inherent, active, None),
        11,
    );
    let dispatch = |tag| {
        format!(
            "struct First; struct Second; trait Read {{ fn read(&self) -> i32; }}
         impl Read for First {{ fn read(&self) -> i32 {{ 12 }} }}
         impl Read for Second {{ fn read(&self) -> i32 {{ 13 }} }}
         fn make() -> {tag} {{ {tag} }} fn main() -> i32 {{ let tag = make(); tag.read() }}"
        )
    };
    compare(
        lanes,
        "review/signature-impl-selection/local/direct",
        revision(&dispatch("First")),
        revision(&dispatch("Second")),
        13,
    );
}

fn leaves_at_node(node: usize, count: usize) -> usize {
    if node > count {
        0
    } else if 2 * node > count {
        1
    } else {
        leaves_at_node(2 * node, count) + leaves_at_node(2 * node + 1, count)
    }
}

fn native_argument_edits(lanes: &Lanes) {
    let source = "unsafe extern \"C\" { safe fn putchar(c: i32) -> i32; }
        fn shared(value: i32) -> i32 { putchar(value) }
        fn main() -> i32 { shared(65) }
        fn second() -> i32 { shared(65) }";
    let view = |text: &str| {
        let mut view = revision(text);
        view.artifacts
            .insert("second".into(), Artifact::Test("entry::second".into()));
        view
    };
    compare_outputs(
        lanes,
        "native-arguments/conflicting-readers",
        view(source),
        view(&source.replace(
            "second() -> i32 { shared(65)",
            "second() -> i32 { shared(66)",
        )),
        &[("app", 65), ("second", 66)],
    );
    let unused = source.replace("{ putchar(value) }", "{ putchar(65) }");
    compare_outputs(
        lanes,
        "native-arguments/effect",
        view(&unused),
        view(&unused.replace(
            "main() -> i32 { shared(65)",
            "main() -> i32 { shared(putchar(88))",
        )),
        &[("app", 65), ("second", 65)],
    );
}

fn shared_region_edits(lanes: &Lanes) {
    use super::native_fixture::{constant_leaves, last_leaf, region_edit, workload};

    const SHARED: usize = 400;
    let (tree, _) = workload(SHARED, false, true);
    let forwarding = tree.replace("{ getpid() }", "{ putchar(65) }");
    let source = constant_leaves(tree.clone(), SHARED, "getpid()");
    let effectful = constant_leaves(tree, SHARED, "putchar(90)");
    let revision = |tree: &str| {
        let mut view = revision(tree);
        view.artifacts
            .insert("app".into(), Artifact::Bin("entry::entry0".into()));
        view.artifacts
            .insert("smoke".into(), Artifact::Test("entry::entry1".into()));
        view
    };
    // Exercise several depths on the result path of the tree, including
    // functions that LLVM can inline and calls that cross a region boundary.
    for node in [3, 7, 15, 63] {
        for edit in ["body", "signature", "call-edge"] {
            let (before, _, next, expected) = region_edit(&source, SHARED, node, edit);
            compare_outputs(
                lanes,
                &format!("shared-region/{edit}/{node}"),
                revision(&before),
                revision(&next),
                &[("app", expected), ("smoke", expected)],
            );
        }
    }
    let (before, _, next, expected) = region_edit(&effectful, SHARED, 3, "effect");
    compare_outputs(
        lanes,
        "shared-region/effect/3",
        revision(&before),
        revision(&next),
        &[("app", expected), ("smoke", expected)],
    );
    let leaf = last_leaf(1, SHARED);
    let row = format!("fn shared{leaf}() -> i32 {{ putchar(65) }}");
    assert!(forwarding.contains(&row));
    let body = row.replace("putchar(65)", "putchar(66)");
    let signature = forwarding
        .replace(
            &row,
            &format!("fn shared{leaf}(value: i32) -> i32 {{ putchar(value) }}"),
        )
        .replace(&format!("shared{leaf}()"), &format!("shared{leaf}(67)"));
    let edge = row.replace("putchar(65)", &format!("shared{}()", leaf - 1));
    for (kind, edited, result) in [
        ("terminal-body", forwarding.replace(&row, &body), 66),
        ("terminal-signature", signature, 67),
        ("terminal-edge", forwarding.replace(&row, &edge), 65),
    ] {
        compare_outputs(
            lanes,
            &format!("shared-region/{kind}/{leaf}"),
            revision(&forwarding),
            revision(&edited),
            &[("app", result), ("smoke", result)],
        );
    }
}

#[test]
fn step29c_edit_impact_against_clean_build() {
    const TEST: &str = "typed::impact::step29c_edit_impact_against_clean_build";
    const CHILD: &str = "LAMINARIA_TYPED_IMPACT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let lanes = Lanes::new();
    let scalar = "fn leaf() -> i32 { 2 } fn main() -> i32 { leaf() }";
    let local = "fn main() -> i32 { let old: i32 = 3; old }";
    let generic = "fn answer<T>(_arg: T) -> i32 { 5 } fn main() -> i32 { answer(0_i32) }";
    let fields = "struct Tag; struct Mark { a: Tag }
        fn consume(_mark: Mark) -> i32 { 7 }
        fn main() -> i32 { consume(Mark { a: Tag }) }";
    let public = "pub fn api() -> i32 { 8 } fn main() -> i32 { api() }";
    let descendant = "pub\nfn api() -> i32 { 8 } mod child { pub fn read() -> i32 { super::api() } } fn main() -> i32 { child::read() }";
    let dispatch = "struct Tag;
        trait Read { fn read(&self) -> i32 { 10 } }
        impl Read for Tag {}
        fn main() -> i32 { let tag = Tag; tag.read() }";
    let inherent = format!("{dispatch}\nimpl Tag {{ fn read(&self) -> i32 {{ 11 }} }}");
    let no_trait_impl = inherent.replace("impl Read for Tag {}", "");
    let names = "mod base { pub fn read() -> i32 { 14 } }
        mod alternate { pub fn read() -> i32 { 15 } }
        mod facade { pub use super::base::*; }
        fn main() -> i32 { facade::read() }";
    let explicit = names.replace(
        "super::base::*;",
        "super::base::*; pub use super::alternate::read;",
    );
    let glob = names.replace(
        "super::base::*;",
        "super::base::*; pub use super::alternate::*;",
    );
    let macros = "mod base { pub fn read() -> i32 { 16 } }
        mod alternate { pub fn read() -> i32 { 17 } }
        macro_rules! connect { ($m:ident) => { use $m::read as choose; } }
        connect!(base); fn main() -> i32 { choose() }";
    let selectors = "#[cfg(any(active, feature = \"other\"))] fn selected() -> i32 { 19 }
        #[cfg(not(any(active, feature = \"other\")))] fn selected() -> i32 { 20 }
        mod neighbor; fn sibling() -> i32 { neighbor::unaffected() }
        fn main() -> i32 { selected() }";
    let base_config = RustConfiguration::for_target(TARGET);
    let mut cfg = base_config.clone();
    cfg.custom_cfg.push("active".into());
    let mut feature = base_config.clone();
    feature.features.insert("other".into());
    let dependency = "mod neighbor; fn sibling() -> i32 { neighbor::unaffected() }
        fn main() -> i32 { dep::read() }";

    for (name, before, after, exit) in [
        ("no-edit", revision(scalar), revision(scalar), 2),
        (
            "literal-control",
            revision(scalar),
            revision(&scalar.replace("{ 2 }", "{ 4 }")),
            4,
        ),
        (
            "body-expression",
            revision(scalar),
            revision(&scalar.replace("{ 2 }", "{ if true { 3 } else { 4 } }")),
            3,
        ),
        (
            "local-rename",
            revision(local),
            revision(&local.replace("old", "renamed")),
            3,
        ),
        (
            "type-annotation",
            revision(local),
            revision(&local.replace("old: i32", "old")),
            3,
        ),
        (
            "type-annotation-width",
            revision("fn main() -> i32 { let _unused: i32 = 3; 3 }"),
            revision("fn main() -> i32 { let _unused: i64 = 3; 3 }"),
            3,
        ),
        (
            "generic-body",
            shared_generic(generic),
            shared_generic(&generic.replace("{ 5 }", "{ 6 }")),
            6,
        ),
        (
            "signature",
            revision(scalar),
            revision("fn leaf(v: i32) -> i32 { v } fn main() -> i32 { leaf(6) }"),
            6,
        ),
        (
            "signature-reader",
            revision("fn leaf() -> i32 { 2 } fn main() -> i32 { let _unused = leaf(); 3 }"),
            revision("fn leaf() -> i64 { 2 } fn main() -> i32 { let _unused = leaf(); 3 }"),
            3,
        ),
        (
            "signature-unused-chain",
            revision("fn leaf(value: i32) -> i32 { value } fn main() -> i32 { let value = 2; let _unused = leaf(value); 3 }"),
            revision("fn leaf(_value: i32) -> i64 { 2 } fn main() -> i32 { let value = 2; let _unused = leaf(value); 3 }"),
            3,
        ),
        (
            "signature-effectful-discard",
            revision("unsafe extern \"C\" { safe fn putchar(c: i32) -> i32; } fn leaf() -> i32 { putchar(65) } fn main() -> i32 { let _unused = leaf(); 3 }"),
            revision("unsafe extern \"C\" { safe fn putchar(c: i32) -> i32; } fn leaf() -> i64 { let _mark = putchar(66); 2 } fn main() -> i32 { let _unused = leaf(); 3 }"),
            3,
        ),
        (
            "struct-field",
            revision(fields),
            revision(&fields.replace("a: Tag", "b: Tag")),
            7,
        ),
        (
            "public-add",
            visibility(&public.replace("pub ", "")),
            visibility(public),
            8,
        ),
        (
            "public-remove",
            visibility(public),
            visibility(&public.replace("pub ", "")),
            8,
        ),
        (
            "public-remove-descendant",
            visibility(descendant),
            visibility(&descendant.replace("pub\n", "")),
            8,
        ),
        ("impl-add", revision(dispatch), revision(&inherent), 11),
        ("impl-remove", revision(&inherent), revision(dispatch), 10),
        (
            "trait-impl-add",
            revision(&no_trait_impl),
            revision(&inherent),
            11,
        ),
        (
            "trait-impl-remove",
            revision(&inherent),
            revision(&no_trait_impl),
            11,
        ),
        (
            "trait-method-add",
            revision(dispatch),
            revision(
                &dispatch
                    .replace(
                        "-> i32 { 10 } }",
                        "-> i32 { 10 } fn second(&self) -> i32 { 12 } }",
                    )
                    .replace("tag.read()", "tag.second()"),
            ),
            12,
        ),
        ("use-add", revision(names), revision(&explicit), 15),
        ("use-remove", revision(&explicit), revision(names), 14),
        (
            "glob-remove",
            revision(&glob.replace("facade::read()", "base::read()")),
            revision(&names.replace("facade::read()", "base::read()")),
            14,
        ),
        (
            "glob-add",
            revision(&names.replace("facade::read()", "base::read()")),
            revision(&glob.replace("facade::read()", "base::read()")),
            14,
        ),
        (
            "macro-definition",
            revision(macros),
            revision(&macros.replace("use $m::read", "use alternate::read")),
            17,
        ),
        (
            "macro-call",
            revision(macros),
            revision(&macros.replace("connect!(base)", "connect!(alternate)")),
            17,
        ),
        (
            "cfg",
            workspace(selectors, base_config.clone(), None),
            workspace(selectors, cfg, None),
            19,
        ),
        (
            "feature",
            workspace(selectors, base_config.clone(), None),
            workspace(selectors, feature, None),
            19,
        ),
        (
            "dependency-version",
            workspace(
                dependency,
                base_config.clone(),
                Some(("dep", "dep_v1", "pub fn read() -> i32 { 21 }")),
            ),
            workspace(
                dependency,
                base_config,
                Some(("dep", "dep_v2", "pub fn read() -> i32 { 22 }")),
            ),
            22,
        ),
        ("sysroot-edit", sysroot_revision(23), sysroot_revision(24), 24),
        (
            "macro-generated-definition",
            revision("macro_rules! make { ($name:ident, $n:expr) => { fn $name() -> i32 { $n } } }\nmake!(f, 25);\nfn main() -> i32 { f() }"),
            revision("macro_rules! make { ($name:ident, $n:expr) => { fn $name() -> i32 { let value = $n; value } } }\nmake!(f, 26);\nfn main() -> i32 { f() }"),
            26,
        ),
        (
            "arbitrary-struct-independent",
            revision("struct Record<T> { values: [T; 4], flag: bool } fn leaf() -> i32 { 29 } fn main() -> i32 { leaf() }"),
            revision("struct Record<T> { values: [T; 5], flag: bool, count: i64 } fn leaf() -> i32 { 29 } fn main() -> i32 { leaf() }"),
            29,
        ),
    ] {
        compare(&lanes, name, before, after, exit);
    }
    rejected(
        &lanes,
        "glob-add-ambiguous",
        revision(names),
        revision(&glob),
        "ambiguous glob import",
    );
    rejected(
        &lanes,
        "arbitrary-struct-demanded",
        visibility("pub struct Record<T> { pub values: [T; 4] } fn main() -> i32 { 29 }"),
        visibility("pub struct Record<T> { pub values: [T; 5] } pub fn read(record: Record<i32>) -> i32 { record.values[0] } fn main() -> i32 { 29 }"),
        "type is outside the admitted scalar and zero-sized ABI",
    );
    compare(
        &lanes,
        "macro-generated-body",
        revision("macro_rules! make { () => { fn generated() -> i32 { 5 } } }\nmake!();\nfn main() -> i32 { 5 }"),
        revision("macro_rules! make { () => { fn generated() -> i32 { 5 } } }\nmake!();\nfn main() -> i32 { generated() }"),
        5,
    );
    reviewed_edits(&lanes);
    generated_edits(&lanes);
    specialized_edits(&lanes);
    native_argument_edits(&lanes);
    shared_region_edits(&lanes);
    // The measured budgets come from 8da43e0 on the same edit suite.
    // Count the actual native submissions, independently of the forecast.
    let resends = lanes.llvm_resends.get();
    let edge_resends = lanes.shared_edge_resends.get();
    assert!(resends <= 263, "LLVM resends after edits: {resends}");
    assert!(
        edge_resends <= 33,
        "LLVM resends after shared edge edits: {edge_resends}"
    );
}

#[test]
fn step29c_proposed_generic_calls_use_signature_dependencies() {
    const TEST: &str = "typed::impact::step29c_proposed_generic_calls_use_signature_dependencies";
    const CHILD: &str = "LAMINARIA_GENERIC_CALL_IMPACT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let lanes = Lanes::new();
    let source = |expression| {
        revision(&format!(
            "fn answer<T>(_value: T) -> i32 {{ 9 }}
             fn make() -> i64 {{ 12 }}
             fn main() -> i32 {{ {expression} }}"
        ))
    };
    for (name, expression) in [
        ("nested-call", "answer(make())"),
        ("local-binding", "let value = make(); answer(value)"),
    ] {
        compare(&lanes, name, source("answer(0_i32)"), source(expression), 9);
    }
    let unenumerated = |expression| {
        revision(&format!(
            "struct First;
             struct Second;
             fn answer<T>(_value: T) -> i32 {{ 9 }}
             fn main() -> i32 {{ {expression} }}"
        ))
    };
    compare(
        &lanes,
        "unresolved-unit-substitution",
        unenumerated("answer(First)"),
        unenumerated("answer(Second)"),
        9,
    );
}

#[test]
fn step29c_generated_generic_impact_crosses_signature_edits_with_binding_changes() {
    const TEST: &str =
        "typed::impact::step29c_generated_generic_impact_crosses_signature_edits_with_binding_changes";
    const CHILD: &str = "LAMINARIA_GENERATED_IMPACT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let lanes = Lanes::new();
    let bindings = ["signature", "use", "glob", "impl", "trait", "macro", "cfg"];
    for binding in bindings {
        for (context, expression) in [
            ("argument", "answer(make())"),
            ("binding", "let value = make(); answer(value)"),
            ("annotation", "let value: WIDTH = make(); answer(value)"),
            (
                "result",
                // The other call exercises argument inference. Its discarded
                // result does not contribute to the process's exit status.
                "let value: WIDTH = relay(0); let _other = answer(make()); answer(value)",
            ),
        ] {
            let view = |wide| {
                let width = if wide { "i64" } else { "i32" };
                let selected = if wide { "long" } else { "short" };
                let mut cfg = RustConfiguration::for_target(TARGET);
                let provider = match binding {
                    "signature" => format!("fn make() -> {width} {{ 12 }}"),
                    "use" | "glob" => {
                        let imported = if binding == "use" { "make" } else { "*" };
                        format!(
                            "mod short {{ pub fn make() -> i32 {{ 12 }} }}
                             mod long {{ pub fn make() -> i64 {{ 12 }} }}
                             use {selected}::{imported};"
                        )
                    }
                    "impl" => format!(
                        "struct Provider;
                         impl Provider {{ fn read(&self) -> {width} {{ 12 }} }}
                         fn make() -> {width} {{ let provider = Provider; provider.read() }}"
                    ),
                    "trait" => format!(
                        "struct Provider;
                         trait Read {{ fn read(&self) -> {width}; }}
                         impl Read for Provider {{ fn read(&self) -> {width} {{ 12 }} }}
                         fn make() -> {width} {{ let provider = Provider; provider.read() }}"
                    ),
                    "macro" => format!(
                        "macro_rules! provider {{ ($width:ty) => {{ fn make() -> $width {{ 12 }} }} }}
                         provider!({width});"
                    ),
                    "cfg" => {
                        if wide {
                            cfg.custom_cfg.push("wide".into());
                        }
                        "#[cfg(not(wide))] fn make() -> i32 { 12 }
                         #[cfg(wide)] fn make() -> i64 { 12 }"
                            .into()
                    }
                    _ => unreachable!(),
                };
                let expression = expression.replace("WIDTH", width);
                workspace(
                    &format!(
                        "{provider}
                         fn answer<T>(_value: T) -> i32 {{ 9 }}
                         fn relay<T>(value: T) -> T {{ value }}
                         mod neighbor;
                         fn sibling() -> i32 {{ neighbor::unaffected() }}
                         fn main() -> i32 {{ {expression} }}"
                    ),
                    cfg,
                    None,
                )
            };
            compare(
                &lanes,
                &format!("generic-discovery/{binding}/{context}"),
                view(false),
                view(true),
                9,
            );
        }
    }
}

#[test]
fn step29c_rechecks_inherent_dispatch_when_a_by_value_trait_appears() {
    const TEST: &str =
        "typed::impact::step29c_rechecks_inherent_dispatch_when_a_by_value_trait_appears";
    const CHILD: &str = "LAMINARIA_STEP29C_RECEIVER_PRECEDENCE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let source = "
        struct Tag;
        impl Tag { fn read(&self) -> i32 { 11 } }
        trait Read { fn read(self) -> i32 { 13 } }
        fn main() -> i32 { let tag = Tag; tag.read() }
    ";
    let lanes = Lanes::new();
    let before = revision(source).view();
    let edited = revision(&format!("{source}\nimpl Read for Tag {{}}")).view();
    lanes.warm.build_typed(&before, TYPED_BUDGET).unwrap();
    let prior = lanes.warm.published_typed_cache(&before).unwrap().unwrap();
    let predicted = edited.predict_impact(&prior).unwrap();
    assert!(predicted.items.contains("entry::main"));
    assert!(predicted.artifacts.contains_key("app"));
}

#[test]
fn step29c_test_marks_executed_items_independently_of_linked_text() {
    const TEST: &str =
        "typed::impact::step29c_test_marks_executed_items_independently_of_linked_text";
    const CHILD: &str = "LAMINARIA_EXECUTED_ITEM_ORACLE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let lanes = Lanes::new();
    let view = |skipped| {
        let mut view = revision(&format!(
            "fn choose() -> bool {{ true }}
             fn taken() -> i32 {{ 12 }}
             fn skipped() -> i32 {{ {skipped} }}
             fn branch() -> i32 {{ if choose() {{ taken() }} else {{ skipped() }} }}
             fn main() -> i32 {{ 0 }}"
        ));
        view.artifacts
            .insert("branch".into(), Artifact::Test("entry::branch".into()));
        view
    };
    let outcome = compare_outputs(
        &lanes,
        "test-execution/untaken-branch",
        view(13),
        view(27),
        &[("app", 0), ("branch", 12)],
    );
    assert_eq!(outcome.changed_text, ["branch".to_owned()].into());
    assert!(outcome.changed_execution.is_empty());
    assert!(outcome.selected.is_empty());
}

#[test]
fn step29c_native_body_copy_changes_reach_published_readers() {
    const TEST: &str = "typed::impact::step29c_native_body_copy_changes_reach_published_readers";
    const CHILD: &str = "LAMINARIA_STEP29C_NATIVE_COPIES_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let lanes = Lanes::new();
    let source = r#"
        unsafe extern "C" { safe fn putchar(c: i32) -> i32; }
        fn leaf() -> i32 { putchar(65) }
        fn middle() -> i32 { leaf() }
        fn outer() -> i32 { middle() }
        fn main() -> i32 { let a = leaf(); let _x = putchar(a); let _b = middle(); outer() }
        fn second() -> i32 { let a = leaf(); let _x = putchar(a); let _b = middle(); outer() }
    "#;
    let view = |text: &str| {
        let mut old = revision(text);
        old.artifacts
            .insert("second".into(), Artifact::Bin("entry::second".into()));
        old
    };
    // Changing the original body and changing the intermediate source
    // both affect the private copy observed by the executable roots.
    for (case, edited, exit) in [
        ("leaf", source.replace("putchar(65)", "putchar(66)"), 66),
        (
            "middle",
            source.replace("{ leaf() }", "{ putchar(67) }"),
            67,
        ),
    ] {
        let outcome = compare_outputs(
            &lanes,
            case,
            view(source),
            view(&edited),
            &[("app", exit), ("second", exit)],
        );
        if case == "leaf" {
            assert!(
                outcome.overpredicted_objects.is_empty(),
                "ordinary references do not read the terminal body: {:?}",
                outcome.overpredicted_objects
            );
        }
    }
}

#[test]
fn step29c_native_impact_separates_items_and_shared_objects() {
    const TEST: &str = "typed::impact::step29c_native_impact_separates_items_and_shared_objects";
    const CHILD: &str = "LAMINARIA_STEP29C_NATIVE_PLAN_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let fixture = Fixture::new();
    let handoff = item_tools(&fixture);
    let old = revision("fn leaf() -> i32 { 1 } fn main() -> i32 { leaf() }");
    let (_, prior) = old
        .view()
        .analyze_for_cache(TYPED_BUDGET, None, |_| Ok(()))
        .unwrap();
    let proposed = revision("fn leaf() -> i32 { 2 } fn main() -> i32 { leaf() }");
    let proposed = proposed.view();
    let impact = handoff
        .predict_typed_impact(&proposed, &prior, TYPED_BUDGET)
        .unwrap();
    let (later, _) = proposed
        .analyze_for_cache(TYPED_BUDGET, Some(&prior), |_| Ok(()))
        .unwrap();
    assert!(later
        .metrics
        .prepared_bodies
        .iter()
        .chain(&later.metrics.projected_bodies)
        .any(|item| item == "entry::leaf"));
    assert_eq!(impact.items, ["entry::leaf".into()].into());
    assert_eq!(impact.objects, ["entry::leaf".into()].into());
    assert_eq!(impact.artifacts, ["app".into()].into());
    assert!(impact.tests.is_empty());

    use super::native_fixture::{constant_leaves, region_edit, workload};
    let (tree, _) = workload(400, false, true);
    let tree = constant_leaves(tree, 400, "getpid()");
    let (old, _, proposed, _) = region_edit(&tree, 400, 15, "call-edge");
    let with_shared_roots = |text: &str| {
        let mut source = revision(text);
        source
            .artifacts
            .insert("app".into(), Artifact::Bin("entry::entry0".into()));
        source
            .artifacts
            .insert("smoke".into(), Artifact::Test("entry::entry1".into()));
        source.view()
    };
    let (_, prior) = with_shared_roots(&old)
        .analyze_for_cache(TYPED_BUDGET, None, |_| Ok(()))
        .unwrap();
    let impact = handoff
        .predict_typed_impact(&with_shared_roots(&proposed), &prior, TYPED_BUDGET)
        .unwrap();
    for member in ["entry::shared13", "entry::shared26"] {
        assert!(impact.objects.contains(member), "{member}");
        assert!(!impact.items.contains(member), "{member}");
    }
}

#[test]
fn step29c_proposed_import_edges_exist_before_native_build() {
    const TEST: &str = "typed::impact::step29c_proposed_import_edges_exist_before_native_build";
    const CHILD: &str = "LAMINARIA_STEP29C_PROPOSED_EDGES_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let source = |module| {
        revision(&format!(
            "mod base {{ pub fn read() -> i32 {{ 1 }} }}
         mod alternate {{ pub fn read() -> i32 {{ helper() }} fn helper() -> i32 {{ 2 }} }}
         mod facade {{ pub use super::{module}::read; }}
         fn main() -> i32 {{ facade::read() }}"
        ))
    };
    let (_, prior) = source("base")
        .view()
        .analyze_for_cache(TYPED_BUDGET, None, |_| Ok(()))
        .unwrap();
    let proposed = source("alternate").view().predict_impact(&prior).unwrap();
    let main = &proposed.call_edges["entry::main"];
    assert_eq!(main.removed, ["entry::base::read".into()].into());
    assert_eq!(main.added, ["entry::alternate::read".into()].into());
    let alternate = &proposed.call_edges["entry::alternate::read"];
    assert_eq!(alternate.added, ["entry::alternate::helper".into()].into());
    assert!(proposed.items.contains("entry::alternate::helper"));
    assert!(proposed.artifacts.contains_key("app"));
    assert!(!proposed.artifacts.contains_key("apart"));

    let incomplete = revision("fn main() -> i32 { 1_i32.pending_method() }").view();
    let proposed = incomplete.predict_impact(&prior).unwrap();
    assert_eq!(
        proposed.unresolved_names["entry::main"],
        ["pending_method".to_owned()].into()
    );
    assert!(proposed.artifacts.contains_key("app"));
    assert!(incomplete.analyze_proposed(TYPED_BUDGET, &prior).is_err());

    let alongside = |source| {
        let mut graph = revision(&format!(
            "{source}\nmod unrelated {{ pub fn helper() -> i32 {{ 8 }} }}"
        ));
        graph.artifacts.insert(
            "unrelated".into(),
            Artifact::Test("entry::unrelated::helper".into()),
        );
        graph.view()
    };
    let previous = alongside(
        "struct Tag; impl Tag { fn prior(&self) -> i32 { 4 } }
         fn main() -> i32 { let tag = Tag; tag.prior() }",
    );
    let edited = alongside(
        "struct Tag; impl Tag { fn read(&self) -> i32 { helper() } }
         fn helper() -> i32 { leaf() } fn leaf() -> i32 { 9 }
         fn main() -> i32 { let tag = Tag; tag.read() }",
    );
    let fixture = Fixture::new();
    let handoff = item_tools(&fixture);
    handoff.build_typed(&previous, TYPED_BUDGET).unwrap();
    let previous = handoff.published_typed_cache(&previous).unwrap().unwrap();
    let proposed = edited.predict_impact(&previous).unwrap();
    for symbol in [
        "entry::impl<entry::Tag>::prior",
        "entry::impl<entry::Tag>::read",
        "entry::helper",
        "entry::leaf",
    ] {
        assert!(proposed.items.contains(symbol), "{symbol}");
        assert!(proposed.objects.contains(symbol), "{symbol}");
    }
    assert!(!proposed.items.contains("entry::neighbor::unaffected"));
    assert!(!proposed.items.contains("entry::unrelated::helper"));
}

#[test]
fn step29c_test_selection_reads_published_execution() {
    const TEST: &str = "typed::impact::step29c_test_selection_reads_published_execution";
    const CHILD: &str = "LAMINARIA_STEP29C_TEST_COVERAGE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let source = |value| {
        let mut graph = revision(&format!(
            "fn choose() -> bool {{ true }}
             fn taken() -> i32 {{ 33 }} fn skipped() -> i32 {{ 44 }}
             fn branch() -> i32 {{ if choose() {{ taken() }} else {{ skipped() }} }}
             fn leaf() -> i32 {{ {value} }} fn main() -> i32 {{ leaf() }}"
        ));
        graph
            .artifacts
            .insert("branch".into(), Artifact::Test("entry::branch".into()));
        graph.view()
    };
    let previous = source(2);
    let proposed = source(3);
    let fixture = Fixture::new();
    let handoff = item_tools(&fixture);
    handoff.build_typed(&previous, TYPED_BUDGET).unwrap();
    let old = handoff.published_typed_cache(&previous).unwrap().unwrap();
    let unknown = proposed.predict_impact(&old).unwrap();
    assert_eq!(
        unknown.tests,
        ["apart".into(), "branch".into(), "sibling".into()].into()
    );
    assert_eq!(unknown.tests, unknown.unknown_test_coverage);
    let record = handoff.record_test_coverage(&previous).unwrap();
    assert!(record.unavailable.is_empty(), "{:?}", record.unavailable);
    assert_eq!(record.recorded, unknown.tests);

    handoff.evict_stale().unwrap();
    let old = handoff.published_typed_cache(&previous).unwrap().unwrap();
    assert_eq!(
        old.recorded_test_items("branch").unwrap(),
        &[
            "entry::branch".into(),
            "entry::choose".into(),
            "entry::taken".into()
        ]
        .into()
    );
    let known = proposed.predict_impact(&old).unwrap();
    assert!(known.tests.is_empty(), "{:?}", known.tests);
    assert!(known.unknown_test_coverage.is_empty());
}

#[test]
fn step29c_separate_queries_against_cold_results() {
    const TEST: &str = "typed::impact::step29c_separate_queries_against_cold_results";
    const CHILD: &str = "LAMINARIA_STEP29C_SEPARATE_QUERIES_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let path = std::env::var_os("PATH").unwrap();
    for program in ["cargo", "rustc", "rustdoc"] {
        assert!(
            std::env::split_paths(&path).all(|dir| !dir.join(program).is_file()),
            "{program} must be absent from the product test PATH",
        );
    }
    let original = "fn leaf() -> i32 { 2 } fn main() -> i32 { leaf() }";
    let before = revision(original);
    let before_view = before.view();
    let local_before = Fixture::new();
    let handoff = item_tools(&local_before);
    let old_build = handoff.build_typed(&before_view, TYPED_BUDGET).unwrap();
    let coverage = handoff.record_test_coverage(&before_view).unwrap();
    assert!(coverage.unavailable.is_empty());
    assert_eq!(
        coverage.recorded,
        ["apart".to_owned(), "sibling".to_owned()].into()
    );
    let previous = handoff
        .published_typed_cache(&before_view)
        .unwrap()
        .unwrap();
    let old = capture(&before_view, &old_build);

    for (edit, source, ret) in [
        ("body", original.replace("{ 2 }", "{ 3 }"), 3),
        ("format", original.replace("fn main", "\nfn main"), 2),
    ] {
        let local_after = Fixture::new();
        let proposed = revision(&source).view();
        let change = proposed.detect_changes(TYPED_BUDGET, &previous).unwrap();
        let impact = proposed.predict_impact(&previous).unwrap();

        let new_build = item_tools(&local_after)
            .build_typed(&proposed, TYPED_BUDGET)
            .unwrap();
        let new = capture(&proposed, &new_build);

        let actual_typed = changes(&old.typed_values, &new.typed_values);
        assert_eq!(change.modified, actual_typed, "{edit}: typed change");
        assert!(change.added.is_empty() && change.removed.is_empty());

        let actual_artifacts = changes(&old.artifacts, &new.artifacts);
        assert_eq!(
            impact.artifacts.keys().cloned().collect::<Names>(),
            actual_artifacts,
            "{edit}: artifact bytes",
        );
        let native = changes(&old.native_inputs, &new.native_inputs);
        let objects = changes(&old.objects, &new.objects);
        assert!(
            native.is_subset(&impact.items),
            "{edit}: missing item impact"
        );
        assert!(
            objects.is_subset(&impact.objects),
            "{edit}: missing object impact"
        );
        println!(
            "{edit}: typed actual={} predicted={} | artifact actual={} predicted={} | native actual={} predicted={} | objects actual={} | tests predicted={}",
            actual_typed.len(),
            change.modified.len(),
            actual_artifacts.len(),
            impact.artifacts.len(),
            native.len(),
            impact.items.len(),
            objects.len(),
            impact.tests.len(),
        );
        for test in ["sibling", "apart"] {
            let before = Command::new(&old_build.artifacts[test].path)
                .output()
                .unwrap();
            let after = Command::new(&new_build.artifacts[test].path)
                .output()
                .unwrap();
            assert_eq!(
                (before.status, before.stdout, before.stderr),
                (after.status, after.stdout, after.stderr)
            );
            assert!(!impact.tests.contains(test), "{edit}: unrelated test");
        }
        assert_eq!(
            Command::new(&new_build.artifacts["app"].path)
                .status()
                .unwrap()
                .code(),
            Some(ret),
        );
    }
}

#[test]
fn step29c_same_selection_refreshes_lookup_receipt() {
    const TEST: &str = "typed::impact::step29c_same_selection_refreshes_lookup_receipt";
    const CHILD: &str = "LAMINARIA_STEP29C_LOOKUP_RECEIPT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let lanes = Lanes::new();
    let first = "
        mod base { pub fn read() -> i32 { 2 } }
        mod intermediate { pub use super::base::read; }
        mod facade { pub use super::base::read; }
        fn main() -> i32 { facade::read() }
    ";
    let second = first.replace(
        "mod facade { pub use super::base::read; }",
        "mod facade { pub use super::intermediate::read; }",
    );
    let third = second.replace(
        "mod intermediate { pub use super::base::read; }",
        "mod intermediate { pub fn read() -> i32 { 5 } }",
    );
    let old = revision(first).view();
    let first = lanes.warm.build_typed(&old, TYPED_BUDGET).unwrap();
    let before = capture(&old, &first);

    let edited = revision(&second).view();
    let second = lanes.warm.build_typed(&edited, TYPED_BUDGET).unwrap();
    let after = capture(&edited, &second);
    assert!(
        second.analysis.verified_bodies.contains("entry::main"),
        "same selected body should survive the re-export edit: {:?}",
        second.analysis,
    );
    assert_ne!(
        before.observations["entry::main"],
        after.observations["entry::main"]
    );
    assert_eq!(before.artifacts, after.artifacts);
    assert_eq!(before.objects, after.objects);

    let new = revision(&third).view();
    let warm = lanes.warm.build_typed(&new, TYPED_BUDGET).unwrap();
    let reference = revision(&third).view();
    let cold = lanes.cold.build_typed(&reference, TYPED_BUDGET).unwrap();
    check_rows(
        "re-export after same-value cutoff",
        &capture(&new, &warm),
        &capture(&reference, &cold),
    );
    assert_eq!(
        Command::new(&warm.artifacts["app"].path)
            .status()
            .unwrap()
            .code(),
        Some(5),
    );
}

#[test]
fn step29c_diff_uses_last_request_with_a_retained_graph() {
    use laminaria_ir::ra_frontend::typed::Cache;

    const TEST: &str = "typed::impact::step29c_diff_uses_last_request_with_a_retained_graph";
    const CHILD: &str = "LAMINARIA_STEP29C_ACTIVE_REQUEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let view = |artifact: &str, root: &str| {
        Snapshot::for_artifacts(
            vec![typed_source(
                "entry",
                "fn main() -> i32 { 1 } fn other() -> i32 { 2 }",
            )],
            [(artifact.into(), Artifact::Bin(format!("entry::{root}")))].into(),
        )
    };
    let first = view("app", "main");
    let (_, old) = first
        .analyze_for_cache(TYPED_BUDGET, None, |_| Ok(()))
        .unwrap();
    let (_, second) = view("other", "other")
        .analyze_for_cache(TYPED_BUDGET, Some(&old), |_| Ok(()))
        .unwrap();

    let items = second
        .encode_items()
        .collect::<std::io::Result<Vec<_>>>()
        .unwrap();
    let restored = Cache::decode(&second.encode_manifest().unwrap(), items)
        .unwrap()
        .unwrap();
    let change = first.detect_changes(TYPED_BUDGET, &restored).unwrap();
    let impact = first.predict_impact(&restored).unwrap();
    assert_eq!(change.added, ["entry::main".into()].into());
    assert_eq!(change.removed, ["entry::other".into()].into());
    assert!(change.modified.is_empty());
    assert_eq!(
        impact.items,
        ["entry::main".into(), "entry::other".into()].into()
    );
    assert_eq!(
        impact.artifacts.into_keys().collect::<Names>(),
        ["app".into(), "other".into()].into()
    );
    assert!(impact.unresolved_scopes.is_empty());
}
