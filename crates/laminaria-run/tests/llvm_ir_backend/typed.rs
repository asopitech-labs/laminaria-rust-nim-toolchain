use super::{item_tools, Fixture};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use laminaria_run::llvm_handoff::items::{ArtifactBuild, TypedItemBuild};

fn files(path: &Path) -> BTreeSet<PathBuf> {
    fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

fn item_cas(build: &ArtifactBuild) -> &Path {
    build.path.parent().unwrap().parent().unwrap()
}

fn read_item_index(build: &ArtifactBuild) -> serde_json::Value {
    serde_json::from_slice(&fs::read(item_cas(build).join("current.json")).unwrap()).unwrap()
}

fn named_symbols(file: &Path, options: &[&str]) -> BTreeSet<String> {
    let output = Command::new("/usr/lib/llvm-14/bin/llvm-nm")
        .args(options)
        .arg(file)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| line.splitn(3, ' ').nth(2).map(str::to_owned))
        .collect()
}

fn assert_artifact_store(build: &TypedItemBuild) {
    let root = item_cas(build.artifacts.values().next().unwrap());
    let expected: BTreeSet<_> = ["lock", "facts", "blobs", "actions.pack", "current.json"]
        .into_iter()
        .map(|name| root.join(name))
        .collect();
    assert_eq!(
        files(root)
            .into_iter()
            .filter(|path| !path.ends_with("host"))
            .collect::<BTreeSet<_>>(),
        expected
    );
    assert_eq!(files(&root.join("facts")).len(), 1);
    assert_eq!(
        fs::metadata(root.join("actions.pack")).unwrap().len(),
        128 * build.artifacts.len() as u64
    );
    let blobs = build
        .artifacts
        .values()
        .flat_map(|artifact| [artifact.object.clone(), artifact.path.clone()])
        .collect();
    assert_eq!(files(&root.join("blobs")), blobs);
}

#[test]
fn step29b_pinned_sources_share_a7_across_artifacts() {
    use laminaria_ir::ra_frontend::typed::{sources, Artifact, OwnedCrate, Snapshot, TARGET};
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
                    "typed::step29b_pinned_sources_share_a7_across_artifacts",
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
    const ENTRY: &str = "
        fn main() -> i32 { if left::read() { if right::read() { 17 } else { 91 } } else { 92 } }
        fn smoke() -> i32 { if right::read() { 0 } else { 1 } }";
    let artifact_requests = || {
        [
            ("app".into(), Artifact::Bin("entry::main".into())),
            ("smoke".into(), Artifact::Test("entry::smoke".into())),
        ]
        .into()
    };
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
        source("entry", ENTRY,
            &[("left", "left"), ("right", "right")]),
    ]);

    let scopes = crates.len();
    let first = Snapshot::for_artifacts(crates.clone(), artifact_requests());
    let build = handoff.build_typed(&first, BUDGET).unwrap();
    let metrics = &build.analysis;
    let app = &build.artifacts["app"];
    let smoke = &build.artifacts["smoke"];
    let cached = first.analyze(BUDGET).unwrap();
    assert_eq!(cached.metrics.name_scopes, 0);
    assert!(cached.metrics.prepared_bodies.is_empty());
    assert!(cached.metrics.projected_bodies.is_empty());
    let analysis = first.publish(cached).unwrap();
    let graph = &analysis.graph;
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
        assert_eq!(
            graph
                .items()
                .values()
                .filter(|item| item.instance.as_ref() == Some(key))
                .count(),
            1
        );
        assert!(app.items.contains(producer));
        assert!(smoke.items.contains(producer));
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

    assert!(app.items.contains("left::read"));
    assert!(app.items.contains("right::read"));
    assert!(app.items.contains("entry::main"));
    assert!(!app.items.contains("entry::smoke"));
    assert!(smoke.items.contains("right::read"));
    assert!(smoke.items.contains("entry::smoke"));
    assert!(!smoke.items.contains("entry::main"));
    assert!(!smoke
        .items
        .iter()
        .any(|name| name.starts_with("left::") || name.starts_with("serde_core@")));
    assert_ne!(app.object, smoke.object);
    for artifact in [app, smoke] {
        assert!(artifact.emitted && artifact.sealed);
        assert_eq!(
            named_symbols(&artifact.object, &["--extern-only", "--defined-only"]),
            ["main".into()].into()
        );
    }
    assert_artifact_store(&build);
    assert_eq!(build.metrics.group_misses, 2);
    assert_eq!(build.metrics.worker_launches, 1);
    assert_eq!(build.metrics.objects.count, 2);
    assert_eq!(Command::new(&app.path).status().unwrap().code(), Some(17));
    assert_eq!(Command::new(&smoke.path).status().unwrap().code(), Some(0));

    let unchanged = handoff.build_typed(&first, BUDGET).unwrap();
    assert!(unchanged.analysis.prepared_bodies.is_empty());
    assert_eq!(unchanged.metrics.group_misses, 0);
    assert_eq!(unchanged.metrics.worker_launches, 0);
    assert!(unchanged
        .artifacts
        .values()
        .all(|artifact| !artifact.emitted && !artifact.sealed));

    let before = read_item_index(app);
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
    // The edit changes only the app's root. Reordering the source inputs
    // also checks that graph identities survive transient RA IDs changing.
    let edited = ENTRY.replace("{ 17 }", "{ 18 }");
    crates[scopes - 1] = source("entry", &edited, &[("left", "left"), ("right", "right")]);
    crates.reverse();
    let rebuilt = Snapshot::for_artifacts(crates, artifact_requests());
    let warm = handoff.build_typed(&rebuilt, BUDGET).unwrap();
    let warm_app = &warm.artifacts["app"];
    let warm_smoke = &warm.artifacts["smoke"];
    let after = read_item_index(warm_app);
    assert_eq!(warm.analysis.name_scopes, scopes);
    assert_eq!(
        warm.analysis.prepared_bodies.len(),
        metrics.prepared_bodies.len()
    );
    assert_eq!(warm.metrics.group_misses, 1);
    assert_eq!(warm.metrics.objects.count, 1);
    assert!(warm_app.emitted && warm_app.sealed);
    assert!(!warm_smoke.emitted && !warm_smoke.sealed);
    assert_eq!(smoke.object, warm_smoke.object);
    assert_eq!(smoke.path, warm_smoke.path);
    assert_eq!(
        Command::new(&warm_app.path).status().unwrap().code(),
        Some(18)
    );
    let target = "entry::main";
    for name in graph.items().keys() {
        let old = &before["symbols"][name];
        let new = &after["symbols"][name];
        assert_eq!(old["abi_inputs"], new["abi_inputs"], "{name}");
        assert_eq!(old["a9"] != new["a9"], name == target, "{name}");
    }
    assert_ne!(
        before["artifacts"]["app"]["emit_action"],
        after["artifacts"]["app"]["emit_action"]
    );
    assert_eq!(before["artifacts"]["smoke"], after["artifacts"]["smoke"]);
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
    assert!(!app.path.exists());
    assert!(!app.object.exists());
    assert_artifact_store(&warm);
    let rss = fs::read_to_string("/proc/self/status").unwrap();
    let peak = rss.lines().find(|line| line.starts_with("VmHWM:")).unwrap();
    println!(
        "step29b cold: {} scopes, {} prepared declarations, {} A9 bodies, {} LLVM inputs, {} objects, names {:?}, {peak}",
        metrics.name_scopes, metrics.prepared_bodies.len(), metrics.projected_bodies.len(),
        build.artifacts.len(), build.metrics.objects.count, metrics.name_tables,
    );
    println!(
        "step29b edit: {} prepared declarations, {} LLVM misses",
        warm.analysis.prepared_bodies.len(),
        warm.metrics.group_misses
    );
}

#[test]
fn step29b_native_artifact_kinds_and_prebuilt_links() {
    use laminaria_ir::ra_frontend::typed::{Artifact, LibraryRoots, OwnedCrate, Snapshot, TARGET};
    use laminaria_ir::ra_frontend::CrateInput;
    use laminaria_ir::rust_frontend::RustConfiguration;

    const TEST: &str = "typed::step29b_native_artifact_kinds_and_prebuilt_links";
    const CHILD: &str = "LAMINARIA_STEP29B_NATIVE_CHILD";
    const BUDGET: u64 = 1_610_612_736;
    if std::env::var_os(CHILD).is_none() {
        let child = Command::new("prlimit")
            .args(["--as=1610612736", "--core=0", "--"])
            .arg(std::env::current_exe().unwrap())
            .args([TEST, "--exact", "--nocapture"])
            .env(CHILD, "1")
            .env("RAYON_NUM_THREADS", "2")
            .env("PATH", "/usr/bin:/bin")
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

    let fixture = Fixture::new();
    let handoff = item_tools(&fixture);
    let run = |command: &mut Command| {
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{command:?}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    };
    let archive = fixture.root.join("libopaque.a");
    let shared = fixture.root.join("libopaque.so");
    let compile = |value: i32, bitcode: bool| {
        let c = fixture.root.join("opaque.c");
        let obj = fixture.root.join("opaque.o");
        fs::write(&c, format!("int opaque(void) {{ return {value}; }}")).unwrap();
        let mut clang = Command::new("/usr/lib/llvm-14/bin/clang");
        if bitcode {
            clang.arg("-emit-llvm");
        }
        run(clang.args(["-fPIC", "-c"]).arg(&c).arg("-o").arg(&obj));
        fs::remove_file(c).unwrap();
        obj
    };
    let opaque = compile(14, false);
    run(Command::new("/usr/lib/llvm-14/bin/ld.lld")
        .args(["-shared", "-soname", "libopaque.so", "-o"])
        .arg(&shared)
        .arg(&opaque));
    run(Command::new("/usr/lib/llvm-14/bin/llvm-ar")
        .arg("crsD")
        .arg(&archive)
        .arg(&opaque));
    fs::remove_file(opaque).unwrap();

    let source = |key: &str, code: &str, dependencies: &[(&str, &str)]| {
        OwnedCrate::from_input(
            CrateInput {
                key,
                name: key,
                edition: "2024",
                root: "lib.rs",
                files: [("lib.rs", code)].into(),
                dependencies: dependencies.iter().copied().collect(),
            },
            RustConfiguration::for_target(TARGET),
        )
    };
    let view = Snapshot::for_artifacts(
        vec![
            source(
                "api",
                "
            mod hidden { pub fn value() -> i32 { 8 } }
            use hidden::value as private_alias;
            pub fn exported() -> i32 { private_alias() }
            pub use hidden::value as renamed;
            pub mod math { pub use crate::hidden::value as read; }
            fn ignored() { unsupported_macro!(); }",
                &[],
            ),
            source(
                "driver",
                "
            unsafe extern \"C\" { safe fn opaque() -> i32; }
            fn main() -> i32 { let api_value = api::exported(); opaque() }
            fn smoke() -> i32 { opaque() }",
                &[("api", "api")],
            ),
        ],
        [
            ("app".into(), Artifact::Bin("driver::main".into())),
            ("smoke".into(), Artifact::Test("driver::smoke".into())),
            (
                "shared".into(),
                Artifact::Cdylib(LibraryRoots::Exports(
                    [("get_value".into(), "api::exported".into())].into(),
                )),
            ),
            (
                "distribution".into(),
                Artifact::Staticlib(LibraryRoots::Crate("api".into())),
            ),
        ]
        .into(),
    );
    let binaries = [
        ("app".into(), vec![archive.clone()]),
        ("smoke".into(), vec![shared]),
    ]
    .into();
    let built = handoff
        .build_typed_with_libraries(&view, BUDGET, &binaries)
        .unwrap();
    let artifacts = &built.artifacts;
    for items in [
        &built.analysis.prepared_bodies,
        &built.analysis.projected_bodies,
    ] {
        assert_eq!(
            items.iter().map(String::as_str).collect::<BTreeSet<_>>(),
            [
                "api::exported",
                "api::hidden::value",
                "driver::main",
                "driver::smoke"
            ]
            .into()
        );
        assert_eq!(items.len(), 4);
    }
    let app = &artifacts["app"];
    let smoke = &artifacts["smoke"];
    let cdylib = &artifacts["shared"];
    let distribution = &artifacts["distribution"];
    assert_eq!(app.items.len(), 3);
    assert_eq!(smoke.items, ["driver::smoke".into()].into());
    assert_eq!(
        cdylib.items,
        ["api::exported".into(), "api::hidden::value".into()].into()
    );
    assert_eq!(distribution.items, cdylib.items);
    assert_eq!(Command::new(&app.path).status().unwrap().code(), Some(14));
    assert_eq!(
        Command::new(&smoke.path)
            .env("LD_LIBRARY_PATH", &fixture.root)
            .status()
            .unwrap()
            .code(),
        Some(14)
    );
    assert_eq!(
        named_symbols(&cdylib.path, &["-D", "--defined-only"]),
        ["get_value".into()].into()
    );
    assert_eq!(
        named_symbols(&distribution.object, &["--extern-only", "--defined-only"]),
        ["exported".into(), "renamed".into(), "math.read".into()].into()
    );
    let exports = fixture.root.join("exports");
    let shared_file = cdylib.materialize(&exports).unwrap();
    let archive_file = distribution.materialize(&exports).unwrap();
    assert_eq!(shared_file, exports.join("libshared.so"));
    assert_eq!(archive_file, exports.join("libdistribution.a"));
    let consumer = fixture.root.join("native_consumer");
    let c = fixture.root.join("native_consumer.c");
    fs::write(&c, "int get_value(void); int exported(void); int main(void) { return get_value() + exported(); }").unwrap();
    run(Command::new("/usr/lib/llvm-14/bin/clang")
        .arg(&c)
        .arg(&shared_file)
        .arg(&archive_file)
        .arg("-o")
        .arg(&consumer));
    let dynamic = run(Command::new("/usr/lib/llvm-14/bin/llvm-readelf")
        .arg("-d")
        .arg(&consumer));
    assert!(String::from_utf8_lossy(&dynamic).contains("[libshared.so]"));
    assert_eq!(
        Command::new(&consumer)
            .env("LD_LIBRARY_PATH", &exports)
            .status()
            .unwrap()
            .code(),
        Some(16)
    );
    let members = run(Command::new("/usr/lib/llvm-14/bin/llvm-ar")
        .arg("t")
        .arg(&distribution.path));
    assert_eq!(
        String::from_utf8_lossy(&members).trim(),
        distribution.object.file_name().unwrap().to_str().unwrap()
    );
    for artifact in [app, smoke] {
        let undefined = run(Command::new("/usr/lib/llvm-14/bin/llvm-nm")
            .arg("--undefined-only")
            .arg(&artifact.object));
        assert!(String::from_utf8_lossy(&undefined)
            .lines()
            .any(|line| line.trim() == "U opaque"));
    }
    for artifact in [cdylib, distribution] {
        let undefined = run(Command::new("/usr/lib/llvm-14/bin/llvm-nm")
            .arg("--undefined-only")
            .arg(&artifact.object));
        assert!(undefined.is_empty());
    }

    let opaque = compile(19, false);
    run(Command::new("/usr/lib/llvm-14/bin/llvm-ar")
        .arg("crsD")
        .arg(&archive)
        .arg(&opaque));
    fs::remove_file(opaque).unwrap();
    let warm = handoff
        .build_typed_with_libraries(&view, BUDGET, &binaries)
        .unwrap();
    assert!(warm.analysis.prepared_bodies.is_empty());
    assert_eq!(warm.metrics.worker_launches, 0);
    assert_eq!(warm.metrics.group_misses, 0);
    for (name, artifact) in &warm.artifacts {
        assert!(!artifact.emitted);
        assert_eq!(artifact.sealed, name == "app");
        assert_eq!(artifact.object, artifacts[name].object);
    }
    assert_eq!(
        Command::new(&warm.artifacts["app"].path)
            .status()
            .unwrap()
            .code(),
        Some(19)
    );
    let opaque = compile(19, true);
    run(Command::new("/usr/lib/llvm-14/bin/llvm-ar")
        .arg("crsD")
        .arg(&archive)
        .arg(&opaque));
    fs::remove_file(opaque).unwrap();
    let error = handoff
        .build_typed_with_libraries(&view, BUDGET, &binaries)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("native x86-64 relocatable archive members"),
        "{error}"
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
    assert!(resolve(&snapshot(reexport)).graph.items()["entry::main"]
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
    let cold = handoff.build_typed(&shared, BUDGET).unwrap();
    let equivalent = reexport.replace("{ 17 }", "{ (17) }");
    let warm = handoff.build_typed(&snapshot(&equivalent), BUDGET).unwrap();
    assert_eq!(warm.metrics.group_misses, 0);
    assert_eq!(
        cold.artifacts["entry"].object,
        warm.artifacts["entry"].object
    );
    assert!(!warm.artifacts["entry"].sealed);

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
    let analysis = resolve(&snapshot(&static_default));
    let graph = &analysis.graph;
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
    let analysis = resolve(&snapshot(both_forms));
    let graph = &analysis.graph;
    assert_eq!(
        graph.items()["entry::main"].callees,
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
    let analysis = resolve(&generated);
    let graph = &analysis.graph;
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
