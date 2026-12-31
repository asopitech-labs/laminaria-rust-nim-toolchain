use super::{item_tools, Fixture};
use std::{collections::BTreeMap, fs, path::Path, process::Command};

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
        let _ = Snapshot::new(crates).analyze(sources::CORE, BUDGET);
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
    crates.extend([
        source("left", r#"
            #![feature(can_vector)]
            extern crate alloc;
            use serde_core::Deserializer;
            use std::io::Read;
            struct Reader;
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
        source("right", "pub fn read() -> bool { core::convert::identity(true) }",
            &[("core", sources::CORE)]),
        source("entry", "fn main() -> i32 { if left::read() { if right::read() { 17 } else { 91 } } else { 92 } }",
            &[("left", "left"), ("right", "right")]),
    ]);

    let first = Snapshot::new(crates.clone());
    let pending = first.analyze("entry", BUDGET).unwrap();
    let metrics = pending.metrics;
    let graph = first.publish(pending).unwrap();
    let unchanged = first.analyze("entry", BUDGET).unwrap();
    assert_eq!(unchanged.metrics.bodies, 0);
    assert!(std::sync::Arc::ptr_eq(
        &graph,
        &first.publish(unchanged).unwrap()
    ));
    let wanted = graph
        .requests
        .iter()
        .find(|request| {
            request.key.declaration_id == "core@1.98.1::convert::identity"
                && request.key.type_arguments == ["bool"]
        })
        .unwrap()
        .key
        .clone();
    assert_eq!(
        graph
            .requests
            .iter()
            .filter(|request| request.key == wanted)
            .count(),
        2
    );
    assert!(graph.items().values().any(|item| item
        .instance
        .as_ref()
        .is_some_and(|key| key.type_arguments == ["alloc@1.98.1::alloc::Global"])));
    assert!(graph
        .items()
        .values()
        .any(|item| item.instance.as_ref().is_some_and(|key| key
            .declaration_id
            .contains("serde_core@1.0.228::de::Deserializer")
            && key.declaration_id.ends_with("::is_human_readable"))));
    assert!(graph.items().values().any(|item| item
        .instance
        .as_ref()
        .is_some_and(|key| key.declaration_id.contains("std@1.98.1::io::Read")
            && key.declaration_id.ends_with("::is_read_vectored"))));
    assert!(metrics.bodies < 12);
    let cold = handoff.build(&graph).unwrap();
    assert_eq!(
        cold.instances.keys().filter(|key| **key == wanted).count(),
        1
    );
    assert!(cold.instances[&wanted].is_file());
    assert_eq!(
        Command::new(&cold.executable).status().unwrap().code(),
        Some(17)
    );

    crates.reverse();
    // Rewrite one body without changing its canonical IR, and rebuild RA
    // with the opposite input order. The LLVM cache must hit in both cases.
    let right = 1;
    crates[right] = source(
        "right",
        "pub fn read() -> bool { (core::convert::identity(true)) }",
        &[("core", sources::CORE)],
    );
    let rebuilt = Snapshot::new(crates);
    let pending = rebuilt.analyze("entry", BUDGET).unwrap();
    let graph = rebuilt.publish(pending).unwrap();
    let warm = handoff.build(&graph).unwrap();
    assert_eq!(cold.instances, warm.instances);
    assert!(warm.rebuilt.is_empty());
    assert!(!warm.relinked);
    let rss = fs::read_to_string("/proc/self/status").unwrap();
    let peak = rss.lines().find(|line| line.starts_with("VmHWM:")).unwrap();
    println!(
        "step29b name tables: {:?}, bodies: {}, {}",
        metrics.name_tables, metrics.bodies, peak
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
        Snapshot::new(vec![OwnedCrate::from_input(
            laminaria_ir::ra_frontend::CrateInput {
                key: "entry",
                name: "entry",
                edition: "2021",
                root: "lib.rs",
                files: [("lib.rs", source)].into(),
                dependencies: BTreeMap::new(),
            },
            RustConfiguration::for_target(TARGET),
        )])
    };
    let rejected = |view: &Snapshot| match view.analyze("entry", BUDGET) {
        Ok(_) => panic!("invalid program admitted"),
        Err(error) => error,
    };
    let resolve = |view: &Snapshot| {
        view.publish(view.analyze("entry", BUDGET).unwrap())
            .unwrap()
    };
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
    let generated = Snapshot::new(vec![OwnedCrate::from_input(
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
    )]);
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
            original.analyze("entry", BUDGET).unwrap()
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
