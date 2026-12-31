use super::{item_tools, Fixture};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use laminaria_run::llvm_handoff::items::ItemBuild;

fn files(path: &Path) -> BTreeSet<PathBuf> {
    fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

fn item_cas(build: &ItemBuild) -> &Path {
    build.executable.parent().unwrap().parent().unwrap()
}

fn read_item_index(build: &ItemBuild) -> serde_json::Value {
    serde_json::from_slice(&fs::read(item_cas(build).join("current.json")).unwrap()).unwrap()
}

fn assert_cluster_artifacts(build: &ItemBuild) {
    let root = item_cas(build);
    let entries = files(root);
    let expected: BTreeSet<_> = ["lock", "facts", "blobs", "actions.pack", "current.json"]
        .into_iter()
        .map(|name| root.join(name))
        .collect();
    // Host build effects have their own graph and store.
    assert_eq!(
        entries
            .into_iter()
            .filter(|path| !path.ends_with("host"))
            .collect::<BTreeSet<_>>(),
        expected,
    );
    assert_eq!(files(&root.join("facts")).len(), 1);
    assert_eq!(
        fs::metadata(root.join("actions.pack")).unwrap().len(),
        64 * (build.groups.len() as u64 + 1)
    );

    let objects: BTreeSet<_> = build.symbols.values().cloned().collect();
    assert_eq!(build.groups.len(), objects.len());
    let mut blobs = objects.clone();
    blobs.insert(build.executable.clone());
    assert_eq!(files(&root.join("blobs")), blobs);
    for group in &build.groups {
        let path = &build.symbols[&group[0]];
        assert!(group.iter().all(|name| &build.symbols[name] == path));
        let output = Command::new("/usr/lib/llvm-14/bin/llvm-nm")
            .args(["--extern-only", "--defined-only"])
            .arg(path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let symbols = String::from_utf8(output.stdout).unwrap();
        let definitions = symbols
            .lines()
            .map(|line| line.splitn(3, ' ').nth(2).unwrap().to_owned())
            .collect::<BTreeSet<_>>();
        let planned = group
            .iter()
            .map(|name| {
                if name == "main" {
                    name.clone()
                } else {
                    format!("laminaria.{name}")
                }
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(definitions, planned, "{}", path.display());
    }
}

#[test]
fn step29b_pinned_sources_share_a7_objects() {
    use laminaria_ir::ra_frontend::typed::{sources, OwnedCrate, Snapshot, TARGET};
    use laminaria_ir::ra_frontend::CrateInput;
    use laminaria_ir::rust_frontend::RustConfiguration;
    use laminaria_run::llvm_handoff::items::ItemExecution;

    const CHILD: &str = "LAMINARIA_STEP29B_RESOURCE_CHILD";
    const BUDGET: u64 = 1_610_612_736;
    if std::env::var_os(CHILD).is_none() {
        let tmp = Fixture::new();
        let executable = format!("/proc/{}/exe", std::process::id());
        let run = |limit: u64, mode: &str| {
            Command::new("prlimit")
                .args([format!("--as={limit}").as_str(), "--core=0", "--"])
                .arg(&executable)
                .args([
                    "typed::step29b_pinned_sources_share_a7_objects",
                    "--exact",
                    "--nocapture",
                ])
                .env(CHILD, mode)
                .env("TMPDIR", &tmp.root)
                .env("RAYON_NUM_THREADS", "2")
                .env("PATH", "/usr/bin:/bin")
                .output()
                .unwrap()
        };
        let bounded = run(BUDGET, "normal");
        print!("{}", String::from_utf8_lossy(&bounded.stdout));
        assert!(
            bounded.status.success(),
            "{}",
            String::from_utf8_lossy(&bounded.stderr)
        );
        let limited = run(134_217_728, "limited");
        assert!(
            !limited.status.success(),
            "the source analysis unexpectedly fit in 128 MiB"
        );
        assert!(
            String::from_utf8_lossy(&limited.stderr).contains("memory allocation"),
            "{}",
            String::from_utf8_lossy(&limited.stderr)
        );
        return;
    }

    let fixture = Fixture::new();
    let scratch = fixture.root.join("sources");
    fs::create_dir(&scratch).unwrap();
    let archives = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sources/step29b");
    use laminaria_ir::rust_frontend::RustCrateSource;
    use laminaria_run::llvm_handoff::{
        project_rust_build_script_inputs, RustProcMacroBoundary, RustWorkspaceCrate,
    };

    let mut config = RustConfiguration::for_target(TARGET);
    config.features.insert("std".into());
    let mut crates = sources::load(&archives, &scratch, TARGET, config.clone()).unwrap();
    if std::env::var(CHILD).as_deref() == Ok("limited") {
        // Start the same real source analysis before initializing LLVM.
        // The worker dies in this process rather than publishing partial A6 state.
        let _ = Snapshot::new(sources::CORE, crates).analyze(BUDGET);
        return;
    }
    let serde_path = scratch.join("serde_core-1.0.228");
    let serde = RustWorkspaceCrate {
        name: sources::SERDE.into(),
        target_name: "serde_core".into(),
        root: serde_path.join("src/lib.rs"),
        dependencies: BTreeMap::new(),
        entry_point: false,
        features: config.features.clone(),
        edition: config.edition.clone(),
        manifest: serde_path.join("Cargo.toml"),
        proc_macro: false,
        proc_macro_boundary: RustProcMacroBoundary::Ordinary,
        build_script: Some(serde_path.join("build.rs")),
        build_dependencies: BTreeMap::new(),
        links: None,
        package_name: "serde_core".into(),
        package_version: "1.0.228".into(),
    };
    config.edition = "2021".into();
    let handoff = item_tools(&fixture).with_execution(ItemExecution::Items);
    let mut projection = [(
        RustCrateSource {
            name: sources::SERDE,
            root: &serde.root.clone(),
            dependencies: &[],
            entry_point: false,
        },
        config,
    )];
    let effects =
        project_rust_build_script_inputs(&[serde], &mut projection, &handoff, TARGET).unwrap();
    assert_eq!(effects.applied, [sources::SERDE], "{:?}", effects.failures);
    let [(_, config)] = projection;
    sources::apply_build_effect(crates.last_mut().unwrap(), config).unwrap();
    let source = |key: &str, code: &str, dependencies: &[(&str, &str)]| {
        OwnedCrate::from_input(
            CrateInput {
                key,
                name: key,
                edition: "2021",
                root: "lib.rs",
                files: [("lib.rs", code)].into(),
                dependencies: dependencies.iter().copied().collect(),
            },
            RustConfiguration::for_target(TARGET),
        )
    };
    const RIGHT: &str = r#"
        #![feature(can_vector)]
        use std::io::Read;
        fn enabled() -> bool { true }
        pub fn read() -> bool {
            let reader = left::Reader;
            if reader.is_read_vectored() { false } else { core::convert::identity(enabled()) }
        }
    "#;
    let right_dependencies = [
        ("core", sources::CORE),
        ("std", sources::STD),
        ("left", "left"),
    ];
    crates.extend([
        source("left", r#"
            #![feature(can_vector)]
            extern crate alloc;
            use serde_core::Deserializer;
            use std::io::Read;
            pub struct Reader;
            impl Read for Reader {
                fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> { Ok(0) }
            }
            pub fn read() -> bool {
                let global = core::convert::identity::<alloc::alloc::Global>(alloc::alloc::Global);
                let decoder = serde_core::de::value::UnitDeserializer::<serde_core::de::value::Error>::new();
                let reader = Reader;
                if reader.is_read_vectored() { false } else {
                    std::convert::identity(decoder.is_human_readable())
                }
            }
            fn unused() { unsupported_macro!(); }
        "#, &[("core", sources::CORE), ("alloc", sources::ALLOC), ("std", sources::STD),
            ("serde_core", sources::SERDE)]),
        source("right", RIGHT, &right_dependencies),
        source("entry", "fn main() -> i32 { if left::read() { if right::read() { 17 } else { 91 } } else { 92 } }",
            &[("left", "left"), ("right", "right")]),
    ]);

    let scopes = crates.len();
    let first = Snapshot::new("entry", crates.clone());
    let build = handoff.build_typed(&first, BUDGET).unwrap();
    let metrics = build.analysis;
    let cold = build.native;
    let cached = first.analyze(BUDGET).unwrap();
    assert_eq!(cached.metrics.name_scopes, 0);
    assert!(cached.metrics.prepared_bodies.is_empty());
    assert!(cached.metrics.projected_bodies.is_empty());
    let graph = first.publish(cached).unwrap();
    assert_eq!(metrics.name_scopes, scopes);

    let consumers: BTreeSet<&str> = ["left::read", "right::read"].into();
    for declaration in [
        "core@1.98.1::convert::identity",
        "std@1.98.1::io::Read::is_read_vectored",
    ] {
        let matches = |symbol: &str| {
            if declaration.starts_with("core") {
                symbol == declaration
            } else {
                symbol == declaration
                    || (symbol.contains("std@1.98.1::io::Read")
                        && symbol.ends_with("::is_read_vectored"))
            }
        };
        let demands: Vec<_> = graph
            .requests
            .iter()
            .filter(|request| {
                consumers.contains(request.requesting_declaration.as_str())
                    && matches(&request.key.declaration_id)
                    && (request.key.declaration_id != "core@1.98.1::convert::identity"
                        || request.key.type_arguments == ["bool"])
            })
            .collect();
        assert_eq!(demands.len(), 2, "{declaration}");
        assert_eq!(demands[0].key, demands[1].key);
        assert_eq!(
            demands
                .iter()
                .map(|request| request.requesting_declaration.as_str())
                .collect::<BTreeSet<_>>(),
            consumers
        );
        let key = &demands[0].key;
        let producer = graph
            .items()
            .iter()
            .find(|(_, item)| item.instance.as_ref() == Some(key))
            .unwrap()
            .0;
        assert_eq!(
            metrics
                .prepared_bodies
                .iter()
                .filter(|name| name.as_str() == declaration)
                .count(),
            1
        );
        assert_eq!(
            metrics
                .projected_bodies
                .iter()
                .filter(|name| *name == producer)
                .count(),
            1
        );
        assert_eq!(cold.instances[key], cold.symbols[producer]);
        for consumer in &consumers {
            assert!(graph.items()[*consumer].callees.contains(producer));
        }
    }
    assert!(graph.items().values().any(|item| item
        .instance
        .as_ref()
        .is_some_and(|key| key.type_arguments == ["alloc@1.98.1::alloc::Global"])));
    assert!(metrics
        .prepared_bodies
        .iter()
        .any(|name| name == "serde_core@1.0.228::de::Deserializer::is_human_readable"));
    assert_eq!(metrics.projected_bodies.len(), graph.items().len());
    assert_eq!(
        metrics.projected_bodies.len(),
        metrics.prepared_bodies.len() + 1
    );
    assert!(!metrics
        .prepared_bodies
        .iter()
        .any(|name| name.ends_with("::unused")));

    assert_eq!(cold.metrics.group_splits, 0);
    assert_eq!(cold.metrics.group_misses, cold.groups.len());
    assert!(cold.metrics.worker_launches > 0);
    assert!(cold.groups.len() < cold.symbols.len(), "{:?}", cold.groups);
    assert!(
        cold.groups.iter().any(|group| group
            .iter()
            .any(|name| name.starts_with("left::") || name.starts_with("right::"))
            && group
                .iter()
                .any(|name| name.starts_with("core@") || name.contains("std@"))),
        "{:?}",
        cold.groups
    );
    assert_cluster_artifacts(&cold);
    assert_eq!(cold.metrics.objects.count as usize, cold.groups.len());
    assert_eq!(
        Command::new(&cold.executable).status().unwrap().code(),
        Some(17)
    );

    let unchanged = handoff.build_typed(&first, BUDGET).unwrap();
    assert!(unchanged.analysis.prepared_bodies.is_empty());
    assert_eq!(unchanged.native.metrics.group_misses, 0);
    assert_eq!(unchanged.native.metrics.worker_launches, 0);
    assert!(!unchanged.native.relinked);

    let before = read_item_index(&cold);
    let fact_rows = before["facts"].as_array().unwrap();
    assert!(fact_rows.iter().all(|row| matches!(
        row[0].as_str(),
        Some("abi" | "body" | "typed-observations" | "layout")
    )));
    for kind in ["abi", "body", "typed-observations"] {
        let items = fact_rows
            .iter()
            .filter(|row| row[0] == kind)
            .map(|row| row[1].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            items,
            graph.items().keys().map(String::as_str).collect::<Vec<_>>()
        );
    }
    // Change one of two bodies in the same crate and rebuild RA in the
    // opposite input order. A9 item identity and A10 group identity are
    // checked independently, since other members of the group may re-emit.
    let edited = RIGHT.replace(
        "fn enabled() -> bool { true }",
        "fn enabled() -> bool { false }",
    );
    crates[scopes - 2] = source("right", &edited, &right_dependencies);
    crates.reverse();
    let rebuilt = Snapshot::new("entry", crates);
    let edited_build = handoff.build_typed(&rebuilt, BUDGET).unwrap();
    let warm_analysis = edited_build.analysis;
    let warm = edited_build.native;
    let after = read_item_index(&warm);
    // RA's incomplete dependency capture makes an edited revision a new
    // analysis. A9 and A10 independently reuse unaffected content addresses.
    assert_eq!(warm_analysis.name_scopes, scopes);
    assert_eq!(
        warm_analysis.prepared_bodies.len(),
        metrics.prepared_bodies.len()
    );
    assert_eq!(cold.groups, warm.groups);
    assert_eq!(warm.metrics.group_splits, 0);
    assert_eq!(warm.metrics.group_misses, 1);
    assert_eq!(warm.metrics.objects.count, 1);
    assert!(warm.object_hits > 0);
    assert!(warm.relinked);
    assert_eq!(
        Command::new(&warm.executable).status().unwrap().code(),
        Some(91)
    );
    let target = "right::enabled";
    let members: BTreeSet<_> = cold
        .groups
        .iter()
        .find(|group| group.iter().any(|name| name == target))
        .unwrap()
        .iter()
        .map(String::as_str)
        .collect();
    assert_eq!(
        warm.rebuilt
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        members
    );
    for name in cold.symbols.keys() {
        let old = &before["symbols"][name];
        let new = &after["symbols"][name];
        assert_eq!(old["abi_inputs"], new["abi_inputs"], "{name}");
        assert_eq!(old["a9"] != new["a9"], name == target, "{name}");
        assert_eq!(
            old["action"] != new["action"],
            members.contains(name.as_str()),
            "{name}"
        );
        if !members.contains(name.as_str()) {
            assert_eq!(cold.symbols[name], warm.symbols[name], "{name}");
        }
    }
    let observations = |index: &serde_json::Value| -> BTreeMap<String, String> {
        index["facts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row[0] == "typed-observations")
            .map(|row| {
                (
                    row[1].as_str().unwrap().to_owned(),
                    row[2].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    let old_reads = observations(&before);
    let new_reads = observations(&after);
    assert_eq!(
        old_reads.keys().collect::<Vec<_>>(),
        new_reads.keys().collect::<Vec<_>>()
    );
    for (name, address) in old_reads {
        assert_eq!(address != new_reads[&name], name == target, "{name}");
    }
    handoff.evict_stale().unwrap();
    assert!(!cold.executable.exists());
    assert!(!cold.symbols[target].exists());
    assert_cluster_artifacts(&warm);
    let rss = fs::read_to_string("/proc/self/status").unwrap();
    let peak = rss.lines().find(|line| line.starts_with("VmHWM:")).unwrap();
    println!(
        "step29b cold: {} scopes, {} prepared declarations, {} A9 bodies, {} LLVM clusters, {} objects, names {:?}, {peak}",
        metrics.name_scopes, metrics.prepared_bodies.len(), metrics.projected_bodies.len(),
        cold.groups.len(), cold.metrics.objects.count, metrics.name_tables,
    );
    println!(
        "step29b edit: {} prepared declarations, {} LLVM misses, {} unchanged symbol receipts",
        warm_analysis.prepared_bodies.len(),
        warm.metrics.group_misses,
        warm.object_hits
    );
}

#[test]
fn step29b_typed_counterexamples() {
    use laminaria_ir::ra_frontend::typed::{
        Dependency, OwnedCrate, RejectedDemand, Snapshot, TARGET,
    };
    use laminaria_ir::ra_frontend::Namespace;
    use laminaria_ir::rust_frontend::RustConfiguration;

    const TEST: &str = "typed::step29b_typed_counterexamples";
    const CHILD: &str = "LAMINARIA_STEP29B_COUNTEREXAMPLES";
    const BUDGET: u64 = 1_610_612_736;
    if std::env::var_os(CHILD).is_none() {
        let child = Command::new("prlimit")
            .args(["--as=1610612736", "--core=0", "--"])
            .arg(std::env::current_exe().unwrap())
            .args([TEST, "--exact", "--nocapture"])
            .env(CHILD, "1")
            .env("RAYON_NUM_THREADS", "2")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }

    let snapshot = |source: &str| {
        Snapshot::new(
            "entry",
            vec![OwnedCrate::from_input(
                laminaria_ir::ra_frontend::CrateInput {
                    key: "entry",
                    name: "entry",
                    edition: "2021",
                    root: "lib.rs",
                    files: [("lib.rs", source)].into(),
                    dependencies: BTreeMap::new(),
                },
                RustConfiguration::for_target(TARGET),
            )],
        )
    };
    let rejected = |view: &Snapshot| match view.analyze(BUDGET) {
        Ok(_) => panic!("invalid program admitted"),
        Err(error) => error,
    };
    let resolve = |view: &Snapshot| view.publish(view.analyze(BUDGET).unwrap()).unwrap();
    let missing_name = "mod facade {} fn main() -> i32 { facade::read() }";
    let error = rejected(&snapshot(missing_name));
    let report = error
        .get_ref()
        .unwrap()
        .downcast_ref::<RejectedDemand>()
        .unwrap();
    assert!(
        report.reads.rows().into_iter().any(|(key, value)| *key
            == Dependency::Name {
                module: "entry::facade".into(),
                namespace: Namespace::Value,
                name: "read".into()
            }
            && value.is_none()),
        "{report:?}"
    );
    let reexport = "mod provider { pub fn read() -> i32 { 17 } }
        mod facade { pub use crate::provider::read; } fn main() -> i32 { facade::read() }";
    assert!(resolve(&snapshot(reexport)).items()["main"]
        .callees
        .contains("entry::provider::read"));
    let shared = snapshot(reexport);
    let (left, right) = std::thread::scope(|scope| {
        let left = scope.spawn(|| shared.analyze(BUDGET).unwrap());
        let right = shared.analyze(BUDGET).unwrap();
        (left.join().unwrap(), right)
    });
    assert_eq!(left.metrics.name_scopes + right.metrics.name_scopes, 1);
    assert!(std::sync::Arc::ptr_eq(
        &shared.publish(left).unwrap(),
        &shared.publish(right).unwrap(),
    ));

    let fixture = Fixture::new();
    let handoff = item_tools(&fixture);
    let cold = handoff.build_typed(&shared, BUDGET).unwrap().native;
    let equivalent = reexport.replace("{ 17 }", "{ (17) }");
    let warm = handoff
        .build_typed(&snapshot(&equivalent), BUDGET)
        .unwrap()
        .native;
    assert_eq!(warm.metrics.group_misses, 0);
    assert_eq!(cold.symbols, warm.symbols);
    assert!(!warm.relinked);

    let trait_use = "struct Packet;
        trait Read { fn read(&self) -> i32 { 17 } }
        fn main() -> i32 { let packet = Packet; packet.read() }";
    let error = rejected(&snapshot(trait_use));
    let report = error
        .get_ref()
        .unwrap()
        .downcast_ref::<RejectedDemand>()
        .unwrap();
    assert!(
        report.reads.rows().into_iter().any(|(key, value)| *key
            == Dependency::Impl {
                trait_id: "entry::Read".into(),
                self_head: "entry::Packet".into()
            }
            && value.is_none()),
        "{report:?}"
    );
    assert!(report.reads.rows().into_iter().any(|(key, value)| *key
        == Dependency::Blanket {
            trait_id: "entry::Read".into()
        }
        && value.is_none()));
    let static_default = format!("{trait_use}\nimpl Read for Packet {{}}");
    let graph = resolve(&snapshot(&static_default));
    assert!(graph
        .requests
        .iter()
        .any(|request| request.key.declaration_id == "impl<entry::Read for entry::Packet>::read"));
    assert!(
        rejected(&snapshot(&format!("{trait_use}\nimpl<T> Read for T {{}}")))
            .to_string()
            .contains("concrete impl")
    );

    let dyn_call = "struct Packet;
        trait Read { fn read(&self) -> i32 { 17 } }
        impl Read for Packet {}
        fn read(packet: &dyn Read) -> i32 { packet.read() }
        fn main() -> i32 { read(&Packet) }";
    assert!(rejected(&snapshot(dyn_call))
        .to_string()
        .contains("dyn dispatch"));

    let both_forms = "struct Packet;
        impl Packet { fn read(self) -> i32 { 17 } }
        fn main() -> i32 { let unused = Packet.read(); Packet::read(Packet) }";
    let graph = resolve(&snapshot(both_forms));
    assert_eq!(
        graph.items()["main"].callees,
        ["entry::Packet::read".into()].into()
    );
    assert_eq!(graph.items().len(), 2);

    let bounded =
        "struct Packet; fn f<T: Copy>(_x: T) -> i32 { 17 } fn main() -> i32 { f(Packet) }";
    assert!(rejected(&snapshot(bounded))
        .to_string()
        .contains("generic bounds"));
    let out_of_range = "fn main() -> i32 { let x = 18446744073709551615i64; 17 }";
    assert!(rejected(&snapshot(out_of_range))
        .to_string()
        .contains("out of range"));

    let mut generated_config = RustConfiguration::for_target(TARGET);
    generated_config.custom_cfg.push("script_selected".into());
    let generated = Snapshot::new(
        "entry",
        vec![OwnedCrate::from_input(
            laminaria_ir::ra_frontend::CrateInput {
                key: "entry",
                name: "entry",
                edition: "2021",
                root: "lib.rs",
                files: [
                    (
                        "lib.rs",
                        r#"#[path = "$out/produced.rs"] mod generated;
                    fn main() -> i32 { generated::read() }"#,
                    ),
                    (
                        "$out/produced.rs",
                        "#[cfg(any(missing, script_selected))] pub fn read() -> i32 { 17 }",
                    ),
                ]
                .into(),
                dependencies: BTreeMap::new(),
            },
            generated_config,
        )],
    );
    let graph = resolve(&generated);
    let observation = graph
        .facts
        .iter()
        .find(|fact| {
            fact.kind == "typed-observations" && fact.declaration == "entry::generated::read"
        })
        .unwrap();
    let observation: serde_json::Value = serde_json::from_slice(&observation.payload).unwrap();
    let rows = observation[1].as_array().unwrap();
    for (kind, key, name, missing) in [
        ("Generated", "path", "$out/produced.rs", false),
        ("Cfg", "name", "script_selected", false),
        ("Cfg", "name", "missing", true),
    ] {
        assert!(
            rows.iter()
                .any(|row| row[0][kind][key] == name && row[1].is_null() == missing),
            "{observation}"
        );
    }

    let original = snapshot(reexport);
    let started = std::sync::Barrier::new(2);
    let pending = std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            started.wait();
            original.analyze(BUDGET).unwrap()
        });
        started.wait();
        let edited = snapshot(&reexport.replace("17", "18"));
        let pending = worker.join().unwrap();
        (edited, pending)
    });
    assert_eq!(
        pending.0.publish(pending.1).err().unwrap().kind(),
        std::io::ErrorKind::Interrupted
    );
}
