use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::process::Command;

use laminaria_ir::ra_frontend::typed::{
    Artifact, Dependency, LibraryRoots, OwnedCrate, RejectedDemand, Snapshot, TARGET,
};
use laminaria_ir::ra_frontend::CrateInput;
use laminaria_ir::rust_frontend::RustConfiguration;
use laminaria_run::llvm_handoff::items::{ItemHandoff, TypedItemBuild};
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
    observations: Rows,
    provenance: Rows,
    instances: Rows,
    objects: Rows,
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
    let mut declared = BTreeMap::new();
    let mut typed = Rows::new();
    let mut observations = Rows::new();
    let mut provenance = Rows::new();
    let mut instances = Rows::new();
    for fact in &graph.facts {
        if fact.kind == "typed-observations" {
            observations.insert(fact.declaration.clone(), fact.payload.clone());
        }
    }
    for (symbol, item) in graph.items() {
        let (_, mut reads): Observations = serde_json::from_slice(&observations[symbol]).unwrap();
        let declaration = reads
            .iter()
            .find_map(|(dependency, _)| match dependency {
                Dependency::Tokens(declaration) => Some(declaration.clone()),
                _ => None,
            })
            .expect("the typed body records its source declaration");
        // A trait default body is prepared as Trait::method, even when A7
        // names its instance after the selected impl and receiver.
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
        typed.insert(symbol.clone(), encode(&(ir, reads)));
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
    let mut artifacts = Rows::new();
    for (name, artifact) in &build.artifacts {
        artifacts.insert(name.clone(), fs::read(&artifact.path).unwrap());
        for (symbol, path) in &artifact.item_objects {
            let object = fs::read(path).unwrap();
            if let Some(previous) = objects.insert(symbol.clone(), object.clone()) {
                assert_eq!(previous, object, "shared object of {symbol}");
            }
        }
    }
    ResultRows {
        declared,
        typed,
        observations,
        provenance,
        instances,
        objects,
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

fn changes(before: &Rows, after: &Rows) -> Names {
    after
        .iter()
        .filter(|(name, value)| before.get(*name) != Some(*value))
        .map(|(name, _)| name.clone())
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

fn check_rows(name: &str, warm: &ResultRows, cold: &ResultRows) {
    for (kind, left, right) in [
        ("A6", &warm.typed, &cold.typed),
        ("observations", &warm.observations, &cold.observations),
        ("provenance", &warm.provenance, &cold.provenance),
        ("A7", &warm.instances, &cold.instances),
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
}

fn compare(lanes: &Lanes, name: &str, before: Revision, after: Revision, exit: i32) {
    let before = before.view();
    let before_build = lanes
        .warm
        .build_typed(&before, TYPED_BUDGET)
        .unwrap_or_else(|error| panic!("{name}: old cold: {error}"));
    let before = capture(&before, &before_build);
    let edited = after.view();
    let warm = lanes
        .warm
        .build_typed(&edited, TYPED_BUDGET)
        .unwrap_or_else(|error| panic!("{name}: warm: {error}"));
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
    check_rows(name, &warm_rows, &cold_rows);
    for (artifact, value) in [("app", exit), ("sibling", 31), ("apart", 37)] {
        assert_eq!(
            Command::new(&warm.artifacts[artifact].path)
                .status()
                .unwrap()
                .code(),
            Some(value),
            "{name}: {artifact}"
        );
    }
    let analysis = &warm.analysis;
    let declared = |items: Names| {
        items
            .iter()
            .map(|symbol| cold_rows.declared[symbol].clone())
            .collect::<Names>()
    };
    let prepared = analysis.prepared_bodies.iter().cloned().collect::<Names>();
    assert!(
        !prepared.contains("apart::main"),
        "{name}: independent root"
    );
    match name {
        "generic-body" => assert_eq!(prepared, BTreeSet::from(["entry::answer".into()])),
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
    let a7 = impact(
        changes(&before.instances, &cold_rows.instances),
        analysis.monomorphized_bodies.iter().cloned().collect(),
        &Names::new(),
    );
    let llvm = impact(
        changes(&before.objects, &cold_rows.objects),
        warm.llvm_inputs.clone(),
        &Names::new(),
    );
    assert_eq!(warm.metrics.llvm_items, llvm.processed.len(), "{name}");
    assert_eq!(cold.metrics.llvm_items, cold_rows.objects.len(), "{name}");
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
            "a6_refreshed": refresh,
            "a7": a7,
            "llvm": llvm,
            "removed": before.typed.keys().filter(|key| !cold_rows.typed.contains_key(*key))
                .collect::<BTreeSet<_>>(),
        })
    );
    for (stage, row) in [("A6", a6), ("A7", a7), ("LLVM", llvm)] {
        assert!(row.missing.is_empty(), "{name}: {stage}: {:?}", row.missing);
    }
    lanes.clear();
}

fn rejected(lanes: &Lanes, name: &str, before: Revision, after: Revision, message: &str) {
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
}
