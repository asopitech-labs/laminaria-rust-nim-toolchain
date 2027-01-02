use super::{item_tools, Fixture};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use laminaria_run::llvm_handoff::items::{ArtifactBuild, TypedItemBuild};

#[path = "typed_impact.rs"]
mod impact;
#[path = "typed_demand_fixture.rs"]
mod native_fixture;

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
    let bytes = fs::read(item_cas(build).join("current.json")).unwrap();
    if let Some(packed) = bytes.strip_prefix(b"LAMINARIA-DEFLATE\0") {
        let (length, payload) = packed.split_at(8);
        let length = usize::try_from(u64::from_le_bytes(length.try_into().unwrap())).unwrap();
        let decoded =
            miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(payload, length).unwrap();
        assert_eq!(decoded.len(), length);
        serde_json::from_slice(&decoded).unwrap()
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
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
        64 * (2 * build.artifacts.len() as u64
            + build
                .artifacts
                .values()
                .flat_map(|artifact| artifact.item_objects.values())
                .collect::<BTreeSet<_>>()
                .len() as u64)
    );
    let outputs = build
        .artifacts
        .values()
        .map(|artifact| artifact.path.clone())
        .collect::<BTreeSet<_>>();
    let blobs = files(&root.join("blobs"));
    assert!(outputs.is_subset(&blobs));
    let packs = (&blobs - &outputs).into_iter().collect::<Vec<_>>();
    assert_eq!(packs.len(), 1);
    assert!(packs[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("objects-"));
}

#[test]
fn step29b_pinned_sources_share_a7_across_artifacts() {
    use laminaria_ir::ra_frontend::typed::{sources, Artifact, OwnedCrate, Snapshot, TARGET};
    use laminaria_ir::ra_frontend::CrateInput;
    use laminaria_ir::rust_frontend::RustConfiguration;
    use laminaria_run::llvm_handoff::items::ItemExecution;

    const CHILD: &str = "LAMINARIA_STEP29B_RESOURCE_CHILD";
    const BUDGET: u64 = 1_610_612_736;
    const REPORTED_OOM: i32 = 12;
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
            limited.status.code() == Some(REPORTED_OOM)
                || String::from_utf8_lossy(&limited.stderr).contains("memory allocation"),
            "{}",
            String::from_utf8_lossy(&limited.stderr)
        );
        return;
    }

    let fixture = Fixture::new();
    let scratch = std::env::var_os("LAMINARIA_STEP29C_STD_SRC")
        .map_or_else(|| fixture.root.join("sources"), PathBuf::from);
    fs::create_dir(&scratch).unwrap();
    let archives = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sources/step29b");
    use laminaria_ir::rust_frontend::RustCrateSource;
    use laminaria_run::llvm_handoff::{
        project_rust_build_script_inputs, RustProcMacroBoundary, RustWorkspaceCrate,
    };

    let mut config = RustConfiguration::for_target(TARGET);
    config.features.insert("std".into());
    let limited = std::env::var(CHILD).as_deref() == Ok("limited");
    let mut crates = match sources::load(&archives, &scratch, TARGET, config.clone()) {
        Err(error) if limited && error.kind() == std::io::ErrorKind::OutOfMemory => {
            std::process::exit(REPORTED_OOM);
        }
        result => result.unwrap(),
    };
    if limited {
        // Start the same real source analysis before initializing LLVM.
        // A reported allocation failure and an allocator abort both stop
        // this process before it can publish partial A6 state.
        if Snapshot::new(sources::CORE, crates)
            .analyze(BUDGET)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::OutOfMemory)
        {
            std::process::exit(REPORTED_OOM);
        }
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
    let bench = std::env::var("LAMINARIA_STEP29C_STD_MODE").ok();
    let handoff = if let Some(cas) = std::env::var_os("LAMINARIA_STEP29C_STD_CAS") {
        use laminaria_run::llvm_handoff::{items::ItemHandoff, LlvmIrBackend};
        ItemHandoff::new(
            LlvmIrBackend {
                llvm_bin: "/usr/lib/llvm-14/bin".into(),
                scratch: fixture.root.join("scratch"),
            },
            Path::new(&cas),
        )
        .unwrap()
    } else {
        item_tools(&fixture)
    }
    .with_execution(ItemExecution::Items)
    .with_typed_codegen(measurement_codegen());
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
    const LEFT: &str = r#"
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
        "#;
    let left_dependencies = [
        ("core", sources::CORE),
        ("alloc", sources::ALLOC),
        ("std", sources::STD),
        ("serde_core", sources::SERDE),
    ];
    crates.extend([
        source("left", LEFT, &left_dependencies),
        source("right", RIGHT, &right_dependencies),
        source("entry", ENTRY, &[("left", "left"), ("right", "right")]),
    ]);

    if let Some(mode) = bench {
        let first = crates.len() - 3;
        let expected = match mode.as_str() {
            "cold" | "unchanged" => 17,
            "edited" => {
                let entry = ENTRY.replace("{ 17 }", "{ 18 }");
                crates[first + 2] =
                    source("entry", &entry, &[("left", "left"), ("right", "right")]);
                18
            }
            "signature" => {
                let right = RIGHT
                    .replace("fn enabled()", "fn enabled(_value: i32)")
                    .replace("identity(enabled())", "identity(enabled(0))");
                crates[first + 1] = source("right", &right, &right_dependencies);
                17
            }
            "impl" => {
                let left = format!(
                    "{LEFT}\nimpl Reader {{ pub fn is_read_vectored(&self) -> bool {{ true }} }}"
                );
                crates[first] = source("left", &left, &left_dependencies);
                92
            }
            _ => panic!("unknown benchmark mode {mode}"),
        };
        let view = Snapshot::for_artifacts(crates, artifact_requests());
        let started = std::time::Instant::now();
        let build = handoff.build_typed(&view, BUDGET).unwrap();
        let elapsed = started.elapsed();
        assert_eq!(
            Command::new(&build.artifacts["app"].path)
                .status()
                .unwrap()
                .code(),
            Some(expected)
        );
        let status = fs::read_to_string("/proc/self/status").unwrap();
        let peak = status
            .lines()
            .find(|line| line.starts_with("VmHWM:"))
            .unwrap();
        println!(
            "step29c std mode={mode} elapsed={elapsed:?} names={:?} db={} name_scopes={} resolved_roots={} reused_roots={} prepared={} projected={} reused={} llvm_items={} {peak}",
            build.analysis.name_tables,
            build.analysis.database_built,
            build.analysis.name_scopes,
            build.analysis.resolved_roots,
            build.analysis.reused_roots,
            build.analysis.prepared_bodies.len(),
            build.analysis.projected_bodies.len(),
            build.analysis.reused_bodies.len(),
            build.metrics.llvm_items,
        );
        return;
    }

    let scopes = crates.len();
    let first = Snapshot::for_artifacts(crates.clone(), artifact_requests());
    let build = handoff.build_typed(&first, BUDGET).unwrap();
    use laminaria_ir::ra_frontend::typed::DiagnosticKind;
    for (kind, count) in [
        (DiagnosticKind::UnresolvedExternCrate, 2),
        (DiagnosticKind::UnresolvedImport, 72),
    ] {
        let diagnostics = build
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.owner == sources::STD && diagnostic.kind == kind)
            .collect::<Vec<_>>();
        assert_eq!(diagnostics.len(), count, "{diagnostics:?}");
        assert!(diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.text.is_empty() && diagnostic.location.is_some()));
    }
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
    assert!(!smoke.items.iter().any(|name| {
        let file = &graph.items()[name].body.provenance.source_file;
        file.starts_with("left") || file.starts_with(sources::SERDE)
    }));
    assert_ne!(app.object, smoke.object);
    for artifact in [app, smoke] {
        assert!(artifact.emitted && artifact.sealed);
        assert_eq!(
            named_symbols(&artifact.object, &["--extern-only", "--defined-only"]),
            ["main".into()].into()
        );
    }
    assert_artifact_store(&build);
    let native_items = build
        .artifacts
        .values()
        .flat_map(|artifact| artifact.item_objects.iter().map(|(name, _)| name.clone()))
        .collect::<BTreeSet<_>>();
    assert_eq!(build.llvm_inputs, native_items);
    let native_objects = build
        .artifacts
        .values()
        .flat_map(|artifact| artifact.item_objects.values())
        .collect::<BTreeSet<_>>();
    assert_eq!(build.metrics.group_misses, native_objects.len() + 2);
    assert_eq!(build.metrics.objects.count, 1);
    assert!(!app.items.is_disjoint(&smoke.items));
    for (name, object) in &app.item_objects {
        if let Some(other) = smoke.item_objects.get(name) {
            assert_eq!(object, other, "{name}");
        }
    }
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
    assert!(fact_rows
        .iter()
        .all(|row| matches!(row[0].as_str(), Some("abi" | "layout"))));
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
    assert!(!warm.analysis.database_built);
    assert_eq!(warm.analysis.name_scopes, 0);
    assert_eq!(warm.analysis.resolved_roots, 0);
    assert_eq!(warm.analysis.reused_roots, 2);
    assert!(warm.analysis.prepared_bodies.is_empty());
    assert_eq!(warm.analysis.projected_bodies, ["entry::main"]);
    assert_eq!(warm.analysis.reused_bodies.len(), graph.items().len() - 1);
    assert_eq!(warm.metrics.llvm_items, 1);
    assert_eq!(warm.metrics.group_misses, 1);
    assert_eq!(warm.metrics.objects.count, 1);
    assert!(warm_app.emitted && warm_app.sealed);
    assert!(!warm_smoke.emitted && !warm_smoke.sealed);
    assert_eq!(smoke.object.file_name(), warm_smoke.object.file_name());
    assert_eq!(smoke.path, warm_smoke.path);
    assert_eq!(
        Command::new(&warm_app.path).status().unwrap().code(),
        Some(18)
    );
    let target = "entry::main";
    assert_eq!(before["facts"], after["facts"]);
    let scope = before["typed"].as_object().unwrap().keys().next().unwrap();
    let receipt =
        |index: &serde_json::Value, name| index["artifacts"][format!("{scope}/{name}")].clone();
    assert_eq!(
        receipt(&before, "app")["emit_action"],
        receipt(&after, "app")["emit_action"]
    );
    assert_ne!(
        receipt(&before, "app")["seal_action"],
        receipt(&after, "app")["seal_action"]
    );
    assert_eq!(receipt(&before, "smoke"), receipt(&after, "smoke"));
    let old_reads = before["typed"][scope]["items"].as_object().unwrap();
    let new_reads = after["typed"][scope]["items"].as_object().unwrap();
    assert_eq!(
        old_reads.keys().collect::<Vec<_>>(),
        new_reads.keys().collect::<Vec<_>>()
    );
    for (name, old) in old_reads {
        let new = &new_reads[name];
        assert_eq!(
            old["observations"] != new["observations"],
            name == target,
            "{name}"
        );
        assert_eq!(old["body"] != new["body"], name == target, "{name}");
    }
    handoff.evict_stale().unwrap();
    assert!(!app.path.exists());
    assert!(app.item_objects[target].exists()); // The earlier build still owns its lease.
    assert_eq!(app.object.file_name(), warm_app.object.file_name());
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
        run(clang
            .args(["-fPIC", "-g", "-c"])
            .arg(&c)
            .arg("-o")
            .arg(&obj));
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
    let has_debug = |path: &Path| {
        let sections = run(Command::new("/usr/lib/llvm-14/bin/llvm-readelf")
            .arg("-S")
            .arg(path));
        String::from_utf8_lossy(&sections).contains(".debug_info")
    };
    assert!(has_debug(&app.path));
    let stripped = handoff
        .clone()
        .with_stripped_typed_executables(true)
        .build_typed_with_libraries(&view, BUDGET, &binaries)
        .unwrap();
    assert!(!has_debug(&stripped.artifacts["app"].path));
    assert_eq!(
        Command::new(&stripped.artifacts["app"].path)
            .status()
            .unwrap()
            .code(),
        Some(14)
    );
    assert!(stripped.artifacts["app"].sealed && stripped.artifacts["smoke"].sealed);
    assert_eq!(stripped.metrics.llvm_items, 0);
    for name in ["shared", "distribution"] {
        assert_eq!(stripped.artifacts[name].path, artifacts[name].path);
        assert!(!stripped.artifacts[name].sealed);
    }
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
    let names = String::from_utf8_lossy(&members);
    let actual: BTreeSet<_> = names.lines().collect();
    let expected = std::iter::once(&distribution.object)
        .chain(distribution.item_objects.values())
        .map(|path| path.file_name().unwrap().to_str().unwrap())
        .collect();
    assert_eq!(actual, expected);
    for (artifact, entry) in [(app, "driver::main"), (smoke, "driver::smoke")] {
        let undefined = run(Command::new("/usr/lib/llvm-14/bin/llvm-nm")
            .arg("--undefined-only")
            .arg(&artifact.item_objects[entry]));
        assert!(String::from_utf8_lossy(&undefined)
            .lines()
            .any(|line| line.trim() == "U opaque"));
    }
    for artifact in [cdylib, distribution] {
        let undefined = run(Command::new("/usr/lib/llvm-14/bin/llvm-nm")
            .arg("--undefined-only")
            .arg(&artifact.object));
        assert!(String::from_utf8_lossy(&undefined)
            .lines()
            .all(|line| { line.trim().starts_with("U laminaria.api::") }));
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
        assert_eq!(
            artifact.object.file_name(),
            artifacts[name].object.file_name()
        );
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
    assert_eq!(warm.analysis.prepared_bodies, ["entry::provider::read"]);
    assert_eq!(warm.analysis.reused_bodies, ["entry::main"]);
    assert_eq!(
        cold.artifacts["entry"].object.file_name(),
        warm.artifacts["entry"].object.file_name()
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
        .any(|request| request.key.declaration_id
            == "entry::impl<entry::Read for entry::Packet>::default::read"));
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
        ["entry::impl<entry::Packet>::read".into()].into()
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

fn typed_source(key: &str, text: &str) -> laminaria_ir::ra_frontend::typed::OwnedCrate {
    use laminaria_ir::ra_frontend::typed::{OwnedCrate, TARGET};
    use laminaria_ir::ra_frontend::CrateInput;
    use laminaria_ir::rust_frontend::RustConfiguration;

    OwnedCrate::from_input(
        CrateInput {
            key,
            name: key,
            edition: "2021",
            root: "lib.rs",
            files: [("lib.rs", text)].into(),
            dependencies: BTreeMap::new(),
        },
        RustConfiguration::for_target(TARGET),
    )
}

const TYPED_BUDGET: u64 = 1_610_612_736;

fn typed_child(test: &str) -> Command {
    let mut child = Command::new("prlimit");
    child
        .args(["--as=1610612736", "--core=0", "--"])
        .arg(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture"])
        .env("RAYON_NUM_THREADS", "2")
        .env("PATH", "/usr/bin:/bin");
    child
}

fn assert_child(child: &mut Command) {
    let output = child.output().unwrap();
    print!("{}", String::from_utf8_lossy(&output.stdout));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn step29c_body_and_signature_propagation_survive_restart() {
    use laminaria_ir::ra_frontend::typed::{Artifact, Snapshot};
    use laminaria_run::llvm_handoff::items::ItemHandoff;
    use laminaria_run::llvm_handoff::LlvmIrBackend;

    const TEST: &str = "typed::step29c_body_and_signature_propagation_survive_restart";
    const CAS: &str = "LAMINARIA_STEP29C_TEST_CACHE";
    const PHASE: &str = "LAMINARIA_STEP29C_TEST_PHASE";
    let Some(store) = std::env::var_os(CAS) else {
        let fixture = Fixture::new();
        for phase in ["cold", "resume", "rejoin"] {
            assert_child(typed_child(TEST).env(CAS, fixture.cas()).env(PHASE, phase));
        }
        return;
    };
    let original = "unsafe extern \"C\" { safe fn getpid() -> i32; }
        fn main() -> i32 { bridge() }
        fn bridge() -> i32 { let _ignored = leaf(); 9 }
        fn leaf() -> i32 { let _effect = getpid(); 17 }
        fn spare() -> i32 { 8 }";
    let view = |text: &str, both| {
        let mut requests = [("app".into(), Artifact::Bin("app::main".into()))].into();
        if both {
            BTreeMap::insert(
                &mut requests,
                "spare".into(),
                Artifact::Test("app::spare".into()),
            );
        }
        Snapshot::for_artifacts(vec![typed_source("app", text)], requests)
    };
    let fixture = Fixture::new();
    let cas = PathBuf::from(store);
    let handoff = ItemHandoff::new(
        LlvmIrBackend {
            llvm_bin: "/usr/lib/llvm-14/bin".into(),
            scratch: fixture.root.join("scratch"),
        },
        &cas,
    )
    .unwrap();
    let phase = std::env::var(PHASE).unwrap();
    if phase == "cold" {
        let cold = handoff
            .build_typed(&view(original, true), TYPED_BUDGET)
            .unwrap();
        assert!(cold.analysis.database_built);
        assert_eq!(cold.analysis.prepared_bodies.len(), 4);
        assert!(!cold.artifacts["spare"].item_objects.is_empty());
        fs::write(
            cas.join("spare-path"),
            cold.artifacts["spare"].path.as_os_str().as_encoded_bytes(),
        )
        .unwrap();
        return;
    }

    let edited = original.replace("; 17 }", ";\n18 }");
    let equivalent = edited.replace("18 }", "(18) }");
    let signature = equivalent.replace("leaf() -> i32", "leaf() -> i64");
    let spare = PathBuf::from(fs::read_to_string(cas.join("spare-path")).unwrap());
    if phase == "rejoin" {
        let rejoin_view = view(&signature, true);
        let rejoined = handoff.build_typed(&rejoin_view, TYPED_BUDGET).unwrap();
        assert!(!rejoined.analysis.database_built);
        assert_eq!(rejoined.analysis.reused_bodies.len(), 4);
        assert_eq!(rejoined.metrics.llvm_items, 0);
        assert_eq!(rejoined.artifacts["spare"].path, spare);

        let replay = rejoin_view
            .publish(rejoin_view.analyze(TYPED_BUDGET).unwrap())
            .unwrap();
        let cold_view = view(&signature, true);
        let cold = cold_view
            .publish(cold_view.analyze(TYPED_BUDGET).unwrap())
            .unwrap();
        assert_eq!(
            replay.graph.items()["app::spare"].body,
            cold.graph.items()["app::spare"].body
        );

        let spare_edit = signature.replace("{ 8 }", "{ 12 }");
        let subset = handoff
            .build_typed(&view(&spare_edit, false), TYPED_BUDGET)
            .unwrap();
        assert!(!subset.analysis.database_built);
        assert_eq!(subset.metrics.llvm_items, 0);
        let rejoined = handoff
            .build_typed(&view(&spare_edit, true), TYPED_BUDGET)
            .unwrap();
        assert_eq!(rejoined.analysis.prepared_bodies, ["app::spare"]);
        assert_eq!(rejoined.metrics.llvm_items, 1);
        assert_eq!(
            Command::new(&rejoined.artifacts["spare"].path)
                .status()
                .unwrap()
                .code(),
            Some(12)
        );
        return;
    }

    let fresh = handoff
        .build_typed(&view(original, false), TYPED_BUDGET)
        .unwrap();
    assert!(!fresh.analysis.database_built);
    assert!(fresh.analysis.prepared_bodies.is_empty());
    assert_eq!(fresh.analysis.reused_bodies.len(), 3);
    assert_eq!(fresh.metrics.llvm_items, 0);
    let restarted_both = handoff
        .build_typed(&view(original, true), TYPED_BUDGET)
        .unwrap();
    assert!(restarted_both.analysis.prepared_bodies.is_empty());
    assert_eq!(restarted_both.analysis.reused_bodies.len(), 4);
    assert_eq!(restarted_both.metrics.llvm_items, 0);
    let stale = handoff.typed_revision().unwrap();
    let edit_view = view(&edited, true);
    let edit = handoff
        .build_typed_at(stale, &edit_view, TYPED_BUDGET, &BTreeMap::new())
        .unwrap();
    assert_eq!(edit.analysis.prepared_bodies, ["app::leaf"]);
    assert_eq!(edit.analysis.projected_bodies, ["app::leaf"]);
    assert_eq!(edit.analysis.reused_bodies.len(), 3);
    assert_eq!(edit.metrics.llvm_items, 1);
    let replayed = edit_view
        .publish(edit_view.analyze(TYPED_BUDGET).unwrap())
        .unwrap();
    let cold_view = view(&edited, true);
    let cold_edit = cold_view
        .publish(cold_view.analyze(TYPED_BUDGET).unwrap())
        .unwrap();
    for (name, item) in cold_edit.graph.items() {
        assert_eq!(item.body, replayed.graph.items()[name].body, "{name}");
    }
    assert_eq!(
        handoff
            .build_typed_at(
                stale,
                &view(original, false),
                TYPED_BUDGET,
                &BTreeMap::new()
            )
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::Interrupted
    );
    assert_eq!(
        handoff
            .build_typed(&view(original, false), TYPED_BUDGET)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::Interrupted
    );

    let same = handoff
        .build_typed(&view(&equivalent, false), TYPED_BUDGET)
        .unwrap();
    assert_eq!(same.analysis.prepared_bodies, ["app::leaf"]);
    assert_eq!(same.metrics.llvm_items, 0);
    assert!(!same.artifacts["app"].sealed);
    let changed = handoff
        .build_typed(&view(&signature, false), TYPED_BUDGET)
        .unwrap();
    assert_eq!(
        changed
            .analysis
            .prepared_bodies
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        ["app::bridge", "app::leaf"].into()
    );
    assert_eq!(changed.analysis.reused_bodies, ["app::main"]);
    assert_eq!(changed.metrics.llvm_items, 2);
    assert_eq!(
        Command::new(&changed.artifacts["app"].path)
            .status()
            .unwrap()
            .code(),
        Some(9)
    );
    handoff.evict_stale().unwrap();
    assert_eq!(Command::new(spare).status().unwrap().code(), Some(8));
    assert!(restarted_both.artifacts["spare"]
        .item_objects
        .values()
        .all(|path| path.is_file()));
}

#[test]
fn step29c_name_glob_and_impl_additions_invalidate_selection() {
    use laminaria_ir::ra_frontend::typed::{Artifact, Dependency, RejectedDemand, Snapshot};
    use laminaria_ir::ra_frontend::Namespace;

    const TEST: &str = "typed::step29c_name_glob_and_impl_additions_invalidate_selection";
    const CHILD: &str = "LAMINARIA_STEP29C_SELECTION_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let fixture = Fixture::new();
    let handoff = item_tools(&fixture);
    let standalone = typed_source("separate", "fn main() -> i32 { 21 }");
    let view = |text| {
        Snapshot::for_artifacts(
            vec![typed_source("entry", text), standalone.clone()],
            [
                ("app".into(), Artifact::Bin("entry::main".into())),
                ("other".into(), Artifact::Test("separate::main".into())),
            ]
            .into(),
        )
    };
    let glob = "mod base { pub fn read() -> i32 { 17 } }
        mod facade { pub use crate::base::*; }
        fn main() -> i32 { facade::read() }";
    let local = glob.replace(
        "pub use crate::base::*;",
        "pub use crate::base::*; pub fn read() -> i32 { 18 }",
    );
    let alternate = "mod alternate { pub fn read() -> i32 { 19 } }
        mod facade { pub use crate::alternate::*; }
        fn main() -> i32 { facade::read() }";
    let dispatch = "struct Packet;
        trait Reader { fn read(&self) -> i32 { 20 } }
        impl Reader for Packet {}
        fn main() -> i32 { let packet = Packet; packet.read() }";
    let inherent = format!("{dispatch}\nimpl Packet {{ fn read(&self) -> i32 {{ 22 }} }}");
    for (index, (source, code, selected)) in [
        (glob, 17, "entry::base::read"),
        (&local, 18, "entry::facade::read"),
        (alternate, 19, "entry::alternate::read"),
        (dispatch, 20, "entry::Reader::read"),
        (&inherent, 22, "entry::impl<entry::Packet>::read"),
    ]
    .into_iter()
    .enumerate()
    {
        let built = handoff.build_typed(&view(source), TYPED_BUDGET).unwrap();
        assert!(built
            .analysis
            .prepared_bodies
            .iter()
            .any(|body| body == "entry::main"));
        assert!(
            built
                .analysis
                .prepared_bodies
                .iter()
                .any(|body| body == selected),
            "{:?}",
            built.analysis
        );
        assert_eq!(
            Command::new(&built.artifacts["app"].path)
                .status()
                .unwrap()
                .code(),
            Some(code)
        );
        if index != 0 {
            assert_eq!(built.analysis.reused_bodies, ["separate::main"]);
            assert!(!built.artifacts["other"].sealed);
        }
    }

    let unambiguous = "mod base { pub fn read() -> i32 { 23 } }
        mod alternate {}
        mod facade { pub use crate::base::*; pub use crate::alternate::*; }
        fn main() -> i32 { facade::read() }";
    let original = view(unambiguous);
    let built = handoff.build_typed(&original, TYPED_BUDGET).unwrap();
    let graph = original
        .publish(original.analyze(TYPED_BUDGET).unwrap())
        .unwrap();
    let observation = graph
        .graph
        .facts
        .iter()
        .find(|fact| fact.declaration == "entry::main")
        .unwrap();
    type ObservationPayload = ([u8; 32], Vec<(Dependency, Option<[u8; 32]>)>);
    let (_, rows): ObservationPayload = serde_json::from_slice(&observation.payload).unwrap();
    let empty = Dependency::LookupBinding {
        module: "entry::alternate".into(),
        namespace: Namespace::Value,
        name: "read".into(),
    };
    assert!(rows
        .iter()
        .any(|(input, value)| *input == empty && value.is_none()));

    let ambiguous = unambiguous.replace(
        "mod alternate {}",
        "mod alternate { pub fn read() -> i32 { 24 } }",
    );
    let error = handoff
        .build_typed(&view(&ambiguous), TYPED_BUDGET)
        .unwrap_err();
    let rejected = error
        .get_ref()
        .unwrap()
        .downcast_ref::<RejectedDemand>()
        .unwrap();
    assert!(rejected.cause.to_string().contains("ambiguous glob import"));
    assert!(rejected
        .reads
        .rows()
        .iter()
        .any(|(input, value)| **input == empty && value.is_some()));
    assert_eq!(
        Command::new(&built.artifacts["app"].path)
            .status()
            .unwrap()
            .code(),
        Some(23)
    );
}

#[test]
fn step29c_item_name_deltas_reuse_unaffected_roots_and_diagnostics() {
    use laminaria_ir::ra_frontend::typed::{Artifact, Snapshot};
    use laminaria_ir::ra_frontend::CrateInput;
    use laminaria_ir::rust_frontend::RustConfiguration;

    const TEST: &str = "typed::step29c_item_name_deltas_reuse_unaffected_roots_and_diagnostics";
    const CHILD: &str = "LAMINARIA_TYPED_NAME_DELTAS_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let caller = laminaria_ir::ra_frontend::typed::OwnedCrate::from_input(
        CrateInput {
            key: "caller",
            name: "caller",
            edition: "2021",
            root: "lib.rs",
            files: [(
                "lib.rs",
                "use provider::math::leaf as value;
                fn dispatch() -> i32 { provider::invoke() }
                fn signature() -> i32 { let _unused = value(); 9 }",
            )]
            .into(),
            dependencies: [("provider", "provider")].into(),
        },
        RustConfiguration::for_target(laminaria_ir::ra_frontend::typed::TARGET),
    );
    let separate = typed_source("apart", "use crate::missing; fn spare() -> i32 { 6 }");
    let view = |provider| {
        Snapshot::for_artifacts(
            vec![
                typed_source("provider", provider),
                caller.clone(),
                separate.clone(),
            ],
            BTreeMap::from([
                ("dispatch".into(), Artifact::Bin("caller::dispatch".into())),
                (
                    "signature".into(),
                    Artifact::Test("caller::signature".into()),
                ),
                ("spare".into(), Artifact::Test("apart::spare".into())),
            ]),
        )
    };
    let fixture = Fixture::new();
    let handoff = item_tools(&fixture);
    const BEFORE: &str = "struct Packet;
        trait Reader { fn read(&self) -> i32 { 20 } }
        impl Reader for Packet {}
        pub fn invoke() -> i32 { let packet = Packet; packet.read() }
        pub mod math { pub fn leaf() -> i32 { 8 } }";
    let cold = handoff.build_typed(&view(BEFORE), TYPED_BUDGET).unwrap();
    assert_eq!(cold.analysis.name_scopes, 3);
    assert_eq!(cold.diagnostics.len(), 1);

    let changed = BEFORE.replace("leaf() -> i32", "leaf() -> i64");
    let signature = handoff.build_typed(&view(&changed), TYPED_BUDGET).unwrap();
    assert_eq!(signature.analysis.name_scopes, 0);
    assert_eq!(signature.analysis.resolved_roots, 1);
    assert_eq!(signature.analysis.reused_roots, 2);
    assert_eq!(
        signature
            .analysis
            .prepared_bodies
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        ["caller::signature", "provider::math::leaf"].into()
    );
    assert_eq!(signature.metrics.llvm_items, 0);
    assert_eq!(signature.diagnostics, cold.diagnostics);

    let changed = format!("impl Packet {{ fn read(&self) -> i32 {{ 22 }} }}\n{changed}");
    let implementation = handoff.build_typed(&view(&changed), TYPED_BUDGET).unwrap();
    assert_eq!(implementation.analysis.name_scopes, 0);
    assert_eq!(implementation.analysis.resolved_roots, 0);
    assert_eq!(implementation.analysis.reused_roots, 3);
    assert_eq!(
        implementation
            .analysis
            .prepared_bodies
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        ["provider::invoke", "provider::impl<provider::Packet>::read"].into()
    );
    assert_eq!(implementation.metrics.llvm_items, 2);
    assert_eq!(implementation.diagnostics, cold.diagnostics);
    assert_eq!(
        implementation.artifacts["signature"].path,
        signature.artifacts["signature"].path
    );
    assert_eq!(
        Command::new(&implementation.artifacts["dispatch"].path)
            .status()
            .unwrap()
            .code(),
        Some(22)
    );
}

#[test]
fn step29c_scalar_replay_requires_the_previous_typed_slot() {
    use laminaria_ir::ra_frontend::typed::{Artifact, Snapshot};

    const TEST: &str = "typed::step29c_scalar_replay_requires_the_previous_typed_slot";
    const CHILD: &str = "LAMINARIA_TYPED_SCALAR_REPLAY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let fixture = Fixture::new();
    let handoff = item_tools(&fixture);
    let view = |text| Snapshot::new("app", vec![typed_source("app", text)]);
    let before = "fn main() -> i32 { if ready() { 2147483646 } else { 17 } }
                  fn ready() -> bool { false }";
    handoff.build_typed(&view(before), TYPED_BUDGET).unwrap();
    let changed = before.replace("2147483646", "2147483647");
    let edit = view(&changed);
    let built = handoff.build_typed(&edit, TYPED_BUDGET).unwrap();
    assert!(!built.analysis.database_built);
    assert_eq!(built.analysis.projected_bodies, ["app::main"]);
    assert_eq!(built.metrics.llvm_items, 1);
    let reused = edit.publish(edit.analyze(TYPED_BUDGET).unwrap()).unwrap();
    let cold = view(&changed);
    let cold = cold.publish(cold.analyze(TYPED_BUDGET).unwrap()).unwrap();
    assert_eq!(
        reused.graph.items()["app::main"].body,
        cold.graph.items()["app::main"].body
    );
    let observations = |analysis: &laminaria_ir::ra_frontend::typed::Analysis| {
        analysis
            .graph
            .facts
            .iter()
            .find(|fact| fact.declaration == "app::main")
            .unwrap()
            .payload
            .clone()
    };
    assert_eq!(observations(&reused), observations(&cold));

    let renamed = Snapshot::for_artifacts(
        vec![typed_source("app", &changed)],
        [("renamed".into(), Artifact::Bin("app::main".into()))].into(),
    );
    let built = handoff.build_typed(&renamed, TYPED_BUDGET).unwrap();
    assert!(!built.analysis.database_built);
    assert_eq!(built.analysis.reused_roots, 1);
    assert_eq!(built.metrics.llvm_items, 0);

    let overflowing = changed.replace("2147483647", "2147483648");
    let error = handoff
        .build_typed(&view(&overflowing), TYPED_BUDGET)
        .unwrap_err();
    assert!(error.to_string().contains("out of range"));
}

#[test]
fn step29c_replays_explicit_roots_without_freezing_library_exports() {
    use laminaria_ir::ra_frontend::typed::{Artifact, LibraryRoots, Snapshot};

    const TEST: &str = "typed::step29c_replays_explicit_roots_without_freezing_library_exports";
    const CHILD: &str = "LAMINARIA_STEP29C_ROOT_READS_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }

    let fixture = Fixture::new();
    let handoff = item_tools(&fixture);
    let view = |text, include_distribution| {
        let mut requests = BTreeMap::from([("app".into(), Artifact::Bin("app::main".into()))]);
        if include_distribution {
            requests.insert(
                "distribution".into(),
                Artifact::Staticlib(LibraryRoots::Crate("app".into())),
            );
        }
        Snapshot::for_artifacts(vec![typed_source("app", text)], requests)
    };
    const BEFORE: &str = "fn main() -> i32 { existing() } pub fn existing() -> i32 { 7 }";
    const UNREAD: &str = "fn main() -> i32 { existing() } pub fn existing() -> i32 { 7 }
        fn helper() -> i32 { 11 }";
    const EXPORTED: &str = "fn main() -> i32 { existing() } pub fn existing() -> i32 { 7 }
        pub fn helper() -> i32 { 11 }";
    handoff
        .build_typed(&view(BEFORE, true), TYPED_BUDGET)
        .unwrap();
    let previous = handoff
        .build_typed(&view(UNREAD, true), TYPED_BUDGET)
        .unwrap();
    assert!(!previous.analysis.database_built);
    assert!(previous.analysis.prepared_bodies.is_empty());
    assert_eq!(previous.metrics.llvm_items, 0);
    assert!(!previous.artifacts["distribution"]
        .items
        .contains("app::helper"));

    let crossing = handoff
        .build_typed(&view(EXPORTED, true), TYPED_BUDGET)
        .unwrap();
    assert!(crossing.analysis.database_built);
    assert_eq!(crossing.analysis.prepared_bodies, ["app::helper"]);
    assert_eq!(crossing.metrics.llvm_items, 1);
    assert_eq!(
        crossing.artifacts["app"].path,
        previous.artifacts["app"].path
    );
    assert_eq!(
        named_symbols(
            &crossing.artifacts["distribution"].object,
            &["--defined-only"]
        ),
        ["existing".into(), "helper".into()].into()
    );

    let revision = handoff.typed_revision().unwrap();
    let only_app = handoff
        .build_typed_at(
            revision,
            &view(UNREAD, false),
            TYPED_BUDGET,
            &BTreeMap::new(),
        )
        .unwrap();
    assert!(!only_app.analysis.database_built);
    assert!(only_app.analysis.prepared_bodies.is_empty());
    assert_eq!(only_app.metrics.llvm_items, 0);
    let distribution = handoff
        .build_typed(&view(UNREAD, true), TYPED_BUDGET)
        .unwrap();
    assert!(distribution.analysis.database_built);
    assert!(distribution.analysis.prepared_bodies.is_empty());
    assert!(!distribution.artifacts["distribution"]
        .items
        .contains("app::helper"));
}

fn measurement_codegen() -> laminaria_run::llvm_handoff::items::TypedCodegenProfile {
    use laminaria_run::llvm_handoff::items::TypedCodegenProfile;
    if std::env::var_os("LAMINARIA_STEP29C_BASELINE").is_some() {
        TypedCodegenProfile::Baseline
    } else {
        TypedCodegenProfile::Optimized
    }
}

#[test]
fn step29c_keeps_aot_codegen_profiles_distinct_in_one_cas() {
    use laminaria_ir::ra_frontend::typed::{Artifact, LibraryRoots, Snapshot};
    use laminaria_run::llvm_handoff::items::TypedCodegenProfile;

    const TEST: &str = "typed::step29c_keeps_aot_codegen_profiles_distinct_in_one_cas";
    const CHILD: &str = "LAMINARIA_STEP29C_PROFILE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let view = || {
        Snapshot::for_artifacts(
            vec![typed_source(
                "app",
                "fn gate() -> bool { true }
                 pub fn value() -> i32 { if gate() { 26 } else { 5 } }
                 fn main() -> i32 { value() }",
            )],
            [
                ("app".into(), Artifact::Bin("app::main".into())),
                ("check".into(), Artifact::Test("app::main".into())),
                (
                    "shared".into(),
                    Artifact::Cdylib(LibraryRoots::Crate("app".into())),
                ),
                (
                    "distribution".into(),
                    Artifact::Staticlib(LibraryRoots::Crate("app".into())),
                ),
            ]
            .into(),
        )
    };
    let fixture = Fixture::new();
    let handoff = item_tools(&fixture).with_typed_codegen(TypedCodegenProfile::Baseline);
    let baseline = handoff.build_typed(&view(), TYPED_BUDGET).unwrap();
    assert_eq!(baseline.analysis.prepared_bodies.len(), 3);
    assert_eq!(baseline.metrics.llvm_items, 3);
    assert_eq!(
        baseline.artifacts["app"].item_objects["app::value"],
        baseline.artifacts["distribution"].item_objects["app::value"]
    );

    let optimized_handoff = item_tools(&fixture);
    let optimized = optimized_handoff
        .build_typed(&view(), TYPED_BUDGET)
        .unwrap();
    assert!(!optimized.analysis.database_built);
    assert_eq!(optimized.analysis.reused_bodies.len(), 3);
    assert_eq!(optimized.metrics.llvm_items, 3);
    assert_eq!(optimized.metrics.group_misses, 2);
    assert_eq!(
        optimized.artifacts["app"].item_objects["app::gate"],
        optimized.artifacts["app"].item_objects["app::value"]
    );
    assert_ne!(
        optimized.artifacts["app"].item_objects["app::value"].file_name(),
        baseline.artifacts["app"].item_objects["app::value"].file_name()
    );
    for name in ["app", "check"] {
        for build in [&baseline, &optimized] {
            assert_eq!(
                Command::new(&build.artifacts[name].path)
                    .status()
                    .unwrap()
                    .code(),
                Some(26)
            );
        }
    }
    for name in ["shared", "distribution"] {
        assert_eq!(
            baseline.artifacts[name].object.file_name(),
            optimized.artifacts[name].object.file_name()
        );
        assert!(
            named_symbols(&optimized.artifacts[name].object, &["--defined-only"]).contains("value")
        );
    }
    let baseline_again = handoff.build_typed(&view(), TYPED_BUDGET).unwrap();
    assert_eq!(baseline_again.metrics.llvm_items, 0);
    let optimized_again = optimized_handoff
        .build_typed(&view(), TYPED_BUDGET)
        .unwrap();
    assert_eq!(optimized_again.metrics.llvm_items, 0);
    assert_eq!(
        optimized_again.artifacts["app"].path,
        optimized.artifacts["app"].path
    );
}

#[test]
fn step29c_projects_thirty_two_artifacts_from_single_llvm_producers() {
    use laminaria_ir::ra_frontend::typed::Snapshot;
    use laminaria_run::llvm_handoff::items::{ItemExecution, TypedCodegenProfile};

    const TEST: &str = "typed::step29c_projects_thirty_two_artifacts_from_single_llvm_producers";
    const CHILD: &str = "LAMINARIA_STEP29C_LLVM_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let shared = std::env::var("LAMINARIA_STEP29C_SHARED_BODIES")
        .ok()
        .map(|value| value.parse::<usize>().unwrap())
        .unwrap_or(1);
    let execution = if std::env::var_os("LAMINARIA_STEP29C_SERIAL").is_some() {
        Some(ItemExecution::Items)
    } else if std::env::var_os("LAMINARIA_STEP29C_PARALLEL").is_some() {
        Some(ItemExecution::ClusterWorkers)
    } else {
        None
    };
    let used = std::env::var_os("LAMINARIA_STEP29C_USE_RESULT").is_some();
    let retained = std::env::var_os("LAMINARIA_STEP29C_RETAIN_SHARED").is_some();
    let measure = std::env::var_os("LAMINARIA_STEP29C_NATIVE_MEASURE");
    let (source, artifacts) = native_fixture::workload(shared, used, retained);
    let fixture = Fixture::new();
    let profile = measurement_codegen();
    let handoff = item_tools(&fixture)
        .with_typed_codegen(profile)
        .with_stripped_typed_executables(std::env::var_os("LAMINARIA_STEP29C_STRIP").is_some());
    let handoff = match execution {
        Some(execution) => handoff.with_execution(execution),
        None => handoff,
    };
    let view =
        |text: &str| Snapshot::for_artifacts(vec![typed_source("entry", text)], artifacts.clone());
    if let Ok(kind) = std::env::var("LAMINARIA_STEP29C_EDIT_KIND") {
        assert!(retained);
        let source = native_fixture::constant_leaves(source, shared, "getpid()");
        let (before, initial, after, edited) =
            native_fixture::region_edit(&source, shared, 3, &kind);
        for (phase, source, expected) in [("cold", before, initial), ("edited", after, edited)] {
            use std::os::unix::fs::MetadataExt;
            let start = std::time::Instant::now();
            let build = handoff.build_typed(&view(&source), TYPED_BUDGET).unwrap();
            let elapsed = start.elapsed().as_secs_f64();
            let mut output_allocated = 0;
            for i in 0..32 {
                let artifact = &build.artifacts[&format!("out{i}")];
                output_allocated =
                    output_allocated.max(fs::metadata(&artifact.path).unwrap().blocks() * 512);
                let run = Command::new(&artifact.path).output().unwrap();
                assert_eq!(run.status.code(), Some(expected));
                let expected_stdout = [65 + i as u8, b'X'];
                let length = if phase == "edited" && kind == "effect" {
                    2
                } else {
                    1
                };
                assert_eq!(run.stdout, expected_stdout[..length]);
            }
            println!("producer-measure {phase} elapsed={elapsed:.6} cas={} output={output_allocated} llvm={}", build.metrics.cas_allocated, build.metrics.llvm_items);
        }
        return;
    }
    let start = std::time::Instant::now();
    let build = handoff.build_typed(&view(&source), TYPED_BUDGET).unwrap();
    let elapsed = start.elapsed();
    assert_eq!(build.analysis.prepared_bodies.len(), shared + 32);
    if profile == TypedCodegenProfile::Optimized && !retained {
        let removed_before_summary = !used && shared == 1;
        if removed_before_summary {
            assert_eq!(build.metrics.llvm_summary_items, 0);
        } else {
            assert!((1..=shared).contains(&build.metrics.llvm_summary_items));
        }
        assert_eq!(build.metrics.llvm_items, 32);
        assert_eq!(
            build.metrics.link_object_inputs,
            if removed_before_summary { 64 } else { 32 }
        );
        for (i, artifact) in (0..32).map(|i| (i, &build.artifacts[&format!("out{i}")])) {
            assert_eq!(artifact.item_objects.len(), 1);
            if !removed_before_summary {
                assert_eq!(
                    artifact.item_objects[&format!("entry::entry{i}")],
                    artifact.object
                );
            }
        }
    } else if profile == TypedCodegenProfile::Baseline {
        assert_eq!(build.metrics.llvm_items, shared + 32);
        assert_eq!(build.metrics.group_misses, shared + 64);
    } else if shared >= 4 {
        assert!(build.metrics.llvm_items <= shared + 32);
        assert_eq!(build.metrics.llvm_summary_items, 0);
        let first = &build.artifacts["out0"].item_objects;
        for artifact in build.artifacts.values() {
            for (name, object) in artifact.item_objects.iter() {
                if name.starts_with("entry::shared") {
                    assert_eq!(object, &first[name]);
                }
            }
        }
    }
    for i in 0..32 {
        let artifact = &build.artifacts[&format!("out{i}")];
        assert_eq!(artifact.items.len(), shared + 1);
        native_fixture::check_output(&artifact.path, used || retained, i, false);
    }
    if measure.is_none() {
        let warm = handoff.build_typed(&view(&source), TYPED_BUDGET).unwrap();
        assert_eq!(warm.metrics.llvm_summary_items, 0);
        assert_eq!(warm.metrics.llvm_items, 0);
        assert_eq!(warm.metrics.link_object_inputs, 0);
    }
    println!("step29c artifacts=32 shared={shared} used={used} retained={retained} scheduling={execution:?} elapsed={elapsed:?} llvm_items={} llvm_summary_items={} worker_launches={} stored_objects_bytes={} stored_objects_allocated={} cas_allocated={} link_object_inputs={} fsyncs={}",
        build.metrics.llvm_items, build.metrics.llvm_summary_items, build.metrics.worker_launches, build.metrics.objects.logical, build.metrics.objects.allocated, build.metrics.cas_allocated, build.metrics.link_object_inputs, build.metrics.fsyncs);
    let largest_output = |build: &laminaria_run::llvm_handoff::items::TypedItemBuild| {
        use std::os::unix::fs::MetadataExt;
        build
            .artifacts
            .values()
            .map(|artifact| fs::metadata(&artifact.path).unwrap().blocks() * 512)
            .max()
            .unwrap()
    };
    println!(
        "step29c CAS parts facts={} index={} executables={} transient={} output_allocated={}",
        build.metrics.facts.allocated,
        build.metrics.index.allocated,
        build.metrics.executable.allocated,
        build.metrics.transient.allocated,
        largest_output(&build),
    );
    if retained {
        let (leaf, edited) = native_fixture::edit_leaf(&source, shared);
        let start = std::time::Instant::now();
        let warm = handoff.build_typed(&view(&edited), TYPED_BUDGET).unwrap();
        let elapsed = start.elapsed();
        assert!(warm.llvm_inputs.contains(&format!("entry::shared{leaf}")));
        if profile == TypedCodegenProfile::Optimized && shared >= 4 {
            assert_eq!(warm.llvm_inputs, [format!("entry::shared{leaf}")].into());
            if matches!(shared, 30 | 62 | 400) {
                for built in [&build, &warm] {
                    assert!(largest_output(built) <= 8192);
                }
            }
        }
        assert_eq!(warm.metrics.llvm_summary_items, 0);
        for i in 0..32 {
            native_fixture::check_output(&warm.artifacts[&format!("out{i}")].path, true, i, true);
        }
        println!(
            "step29c edited elapsed={elapsed:?} llvm_items={} cas_allocated={} output_allocated={}",
            warm.metrics.llvm_items,
            warm.metrics.cas_allocated,
            largest_output(&warm)
        );
        if measure.is_some_and(|mode| mode != "build-only") {
            handoff.evict_stale().unwrap();
            let after_gc = handoff.build_typed(&view(&edited), TYPED_BUDGET).unwrap();
            assert!(after_gc.llvm_inputs.is_empty());
            println!(
                "step29c gc cas_allocated={}",
                after_gc.metrics.cas_allocated
            );
        }
    }
}

#[test]
fn step29c_shared_region_uses_the_exact_artifact_membership() {
    use laminaria_ir::ra_frontend::typed::{Artifact, Snapshot};

    const TEST: &str = "typed::step29c_shared_region_uses_the_exact_artifact_membership";
    const CHILD: &str = "LAMINARIA_STEP29C_REGION_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let source = r#"
        unsafe extern "C" { safe fn putchar(c: i32) -> i32; }
        fn left_same() -> i32 { putchar(65) }
        fn left_leaf() -> i32 { putchar(65) }
        fn left_inner() -> i32 { let _same = left_same(); left_leaf() }
        fn left() -> i32 { left_inner() }
        fn right_leaf() -> i32 { putchar(67) }
        fn right_inner() -> i32 { right_leaf() }
        fn right() -> i32 { right_inner() }
        fn both() -> i32 { let _left = left(); right() }
        fn left_only() -> i32 { left() }
        fn right_only() -> i32 { right() }
    "#;
    let view = |source| {
        Snapshot::for_artifacts(
            vec![typed_source("entry", source)],
            ["both", "left_only", "right_only"]
                .into_iter()
                .map(|name| (name.into(), Artifact::Bin(format!("entry::{name}"))))
                .collect(),
        )
    };
    let fixture = Fixture::new();
    let handoff = item_tools(&fixture);
    let cold = handoff.build_typed(&view(source), TYPED_BUDGET).unwrap();
    let both = &cold.artifacts["both"];
    let left = &cold.artifacts["left_only"];
    let right = &cold.artifacts["right_only"];
    assert_eq!(
        left.item_objects["entry::left"],
        both.item_objects["entry::left_inner"]
    );
    assert_eq!(
        right.item_objects["entry::right"],
        both.item_objects["entry::right_inner"]
    );
    assert_eq!(
        left.item_objects["entry::left_leaf"],
        left.item_objects["entry::left_same"]
    );
    assert_ne!(
        left.item_objects["entry::left"],
        left.item_objects["entry::left_leaf"]
    );
    assert!(!left.item_objects.contains_key("entry::right"));
    assert!(!right.item_objects.contains_key("entry::left"));
    for (artifact, boundary, inner) in [
        (left, "left", "left_inner"),
        (right, "right", "right_inner"),
    ] {
        let object = &artifact.item_objects[&format!("entry::{boundary}")];
        let boundary_symbol = format!("laminaria.entry::{boundary}");
        let inner_symbol = format!("laminaria.entry::{inner}");
        assert_eq!(
            named_symbols(object, &["--defined-only", "--extern-only"]),
            [boundary_symbol.clone()].into()
        );
        assert!(!named_symbols(object, &["--defined-only"]).contains(&inner_symbol));
        let executable_symbols = named_symbols(&artifact.path, &["--defined-only"]);
        assert!(executable_symbols.contains(&boundary_symbol));
        assert!(executable_symbols.contains("main"));
    }
    let edited = source.replace(
        "left_leaf() -> i32 { putchar(65)",
        "left_leaf() -> i32 { putchar(66)",
    );
    let warm = handoff.build_typed(&view(&edited), TYPED_BUDGET).unwrap();
    assert_eq!(warm.llvm_inputs, ["entry::left_leaf".to_owned()].into());
    assert_eq!(warm.metrics.llvm_summary_items, 0);
    assert_eq!(
        warm.artifacts["left_only"].item_objects["entry::left"].file_name(),
        left.item_objects["entry::left"].file_name()
    );
    assert_eq!(warm.artifacts["right_only"].path, right.path);
    assert!(!warm.artifacts["right_only"].sealed);
    for (name, stdout, exit) in [
        ("both", &b"ABC"[..], 67),
        ("left_only", &b"AB"[..], 66),
        ("right_only", &b"C"[..], 67),
    ] {
        let output = Command::new(&warm.artifacts[name].path).output().unwrap();
        assert_eq!(output.stdout, stdout);
        assert_eq!(output.status.code(), Some(exit));
    }
}

#[test]
fn step29c_relinks_when_only_a_terminal_binding_changes() {
    use laminaria_ir::ra_frontend::typed::{Artifact, Snapshot};

    const TEST: &str = "typed::step29c_relinks_when_only_a_terminal_binding_changes";
    const CHILD: &str = "LAMINARIA_STEP29C_TERMINAL_BINDING_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let source = r#"
        unsafe extern "C" { safe fn putchar(c: i32) -> i32; }
        fn a() -> i32 { putchar(65) }
        fn b() -> i32 { putchar(66) }
        fn selected() -> i32 { putchar(65) }
        fn inner() -> i32 { let _a = a(); let _b = b(); selected() }
        fn shared() -> i32 { inner() }
        fn first() -> i32 { shared() }
        fn second() -> i32 { shared() }
        fn separate() -> i32 { let _first = a(); let _second = b(); selected() }
    "#;
    let view = |text| {
        Snapshot::for_artifacts(
            vec![typed_source("entry", text)],
            ["first", "second", "separate"]
                .into_iter()
                .map(|name| (name.into(), Artifact::Bin(format!("entry::{name}"))))
                .collect(),
        )
    };
    let fixture = Fixture::new();
    let clean = Fixture::new();
    let handoff = item_tools(&fixture);
    let original = handoff.build_typed(&view(source), TYPED_BUDGET).unwrap();
    let edited = source.replace(
        "selected() -> i32 { putchar(65)",
        "selected() -> i32 { putchar(66)",
    );
    let warm = handoff.build_typed(&view(&edited), TYPED_BUDGET).unwrap();
    let cold = item_tools(&clean)
        .build_typed(&view(&edited), TYPED_BUDGET)
        .unwrap();
    assert!(warm.llvm_inputs.is_empty());
    assert_eq!(warm.metrics.llvm_summary_items, 0);
    for (name, artifact) in &warm.artifacts {
        let old = &original.artifacts[name].item_objects;
        let new = &artifact.item_objects;
        assert_eq!(old["entry::selected"], old["entry::a"]);
        assert_eq!(new["entry::selected"], new["entry::b"]);
        assert!(artifact.sealed);
        assert_eq!(
            fs::read(&artifact.path).unwrap(),
            fs::read(&cold.artifacts[name].path).unwrap()
        );
        let output = Command::new(&artifact.path).output().unwrap();
        assert_eq!(output.stdout, b"ABB");
        assert_eq!(output.status.code(), Some(66));
    }
    let reordered = edited.replace("let _a = a(); let _b = b();", "let _b = b(); let _a = a();");
    let warm = handoff
        .build_typed(&view(&reordered), TYPED_BUDGET)
        .unwrap();
    assert_eq!(
        warm.llvm_inputs,
        ["entry::inner".into(), "entry::shared".into()].into()
    );
    let output = Command::new(&warm.artifacts["first"].path)
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"BAB");
    assert_eq!(output.status.code(), Some(66));
}

#[test]
fn step29c_packs_live_objects_and_collects_edit_history() {
    use laminaria_ir::ra_frontend::typed::{Artifact, Snapshot};

    const TEST: &str = "typed::step29c_packs_live_objects_and_collects_edit_history";
    const CHILD: &str = "LAMINARIA_STEP29C_PACK_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let shared = 30;
    let (source, mut artifacts) = native_fixture::workload(shared, false, true);
    artifacts.retain(|name, _| matches!(name.as_str(), "out0" | "out1"));
    artifacts.insert("spare".into(), Artifact::Bin("entry::spare".into()));
    let view = |value| {
        let source = format!("{source}\nfn spare() -> i32 {{ {value} }}");
        Snapshot::for_artifacts(vec![typed_source("entry", &source)], artifacts.clone())
    };
    let fixture = Fixture::new();
    let original = item_tools(&fixture)
        .build_typed(&view(10), TYPED_BUDGET)
        .unwrap();
    let cas = item_cas(&original.artifacts["out0"]).to_owned();
    assert_eq!(original.metrics.objects.count, 1);
    assert!(original.metrics.worker_launches <= 3);
    assert_eq!(original.llvm_inputs.len(), shared / 2 + 4);
    let shared_object = &original.artifacts["out0"].item_objects["entry::shared1"];
    assert!(shared_object.is_file());
    assert!(!named_symbols(&original.artifacts["out0"].path, &["--defined-only"]).is_empty());
    assert!(std::ptr::eq(
        shared_object,
        &original.artifacts["out1"].item_objects["entry::shared1"]
    ));
    let staged = cas.join(".stage-test");
    fs::write(&staged, b"incomplete").unwrap();
    let staged_native = cas.join(".stage-native-test");
    fs::create_dir(&staged_native).unwrap();
    fs::write(staged_native.join("linked"), b"incomplete").unwrap();
    let workspaces = shared_object.parent().unwrap().parent().unwrap();
    let abandoned = workspaces.join("action-abandoned-test");
    fs::create_dir(&abandoned).unwrap();
    fs::write(abandoned.join("lease"), []).unwrap();
    fs::write(abandoned.join("object"), b"incomplete").unwrap();
    let handoff = item_tools(&fixture);
    for value in 11..=26 {
        let edited = handoff.build_typed(&view(value), TYPED_BUDGET).unwrap();
        assert_eq!(edited.llvm_inputs, ["entry::spare".to_owned()].into());
        assert_eq!(
            Command::new(&edited.artifacts["spare"].path)
                .status()
                .unwrap()
                .code(),
            Some(value)
        );
        assert!(files(&cas.join("facts")).len() <= 8);
        assert!(!staged.exists());
        assert!(!staged_native.exists());
        assert!(!abandoned.exists());
        assert!(shared_object.is_file());
    }
    for fact in files(&cas.join("facts")) {
        fs::remove_file(fact).unwrap();
    }
    let rebuilt = handoff.build_typed(&view(26), TYPED_BUDGET).unwrap();
    assert!(!rebuilt.analysis.cache_loaded);
    assert!(rebuilt.llvm_inputs.is_empty());
    let object_packs = files(&cas.join("blobs"))
        .into_iter()
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("objects-")
        })
        .count();
    assert!(object_packs < 8);
    handoff.evict_stale().unwrap();
    let replay = handoff.build_typed(&view(26), TYPED_BUDGET).unwrap();
    assert!(replay.llvm_inputs.is_empty());
    assert_eq!(files(&cas.join("facts")).len(), 1);
    native_fixture::check_output(&replay.artifacts["out0"].path, true, 0, false);
    native_fixture::check_output(&replay.artifacts["out1"].path, true, 1, false);
}

#[test]
fn step29c_recovers_the_index_and_keeps_other_scope_receipts() {
    use laminaria_ir::ra_frontend::typed::{Artifact, Snapshot};

    const TEST: &str = "typed::step29c_recovers_the_index_and_keeps_other_scope_receipts";
    const CHILD: &str = "LAMINARIA_STEP29C_RECOVERY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let fixture = Fixture::new();
    let handoff = item_tools(&fixture);
    let view = |owner: &str, value| {
        Snapshot::for_artifacts(
            vec![typed_source(
                owner,
                &format!("fn main() -> i32 {{ {value} }}"),
            )],
            [("app".into(), Artifact::Bin(format!("{owner}::main")))].into(),
        )
    };
    let original = handoff
        .build_typed(&view("first", 11), TYPED_BUDGET)
        .unwrap();
    let before = handoff.typed_revision().unwrap();
    let second = handoff
        .build_typed(&view("second", 12), TYPED_BUDGET)
        .unwrap();
    let edit = handoff
        .build_typed_at(before, &view("first", 13), TYPED_BUDGET, &BTreeMap::new())
        .unwrap();
    handoff.evict_stale().unwrap();
    for (build, expected) in [(&second, 12), (&edit, 13)] {
        assert_eq!(
            Command::new(&build.artifacts["app"].path)
                .status()
                .unwrap()
                .code(),
            Some(expected)
        );
    }
    let cas = item_cas(&original.artifacts["app"]);
    let before_corruption = handoff.typed_revision().unwrap();
    fs::write(cas.join("current.json"), b"{").unwrap();
    let stale = handoff
        .build_typed_at(
            before_corruption,
            &view("second", 12),
            TYPED_BUDGET,
            &BTreeMap::new(),
        )
        .unwrap_err();
    assert_eq!(stale.kind(), std::io::ErrorKind::Interrupted);
    let recovered = handoff
        .build_typed(&view("second", 12), TYPED_BUDGET)
        .unwrap();
    assert!(!recovered.analysis.cache_loaded);
    assert_eq!(recovered.metrics.llvm_items, 0);
    assert_eq!(
        Command::new(&recovered.artifacts["app"].path)
            .status()
            .unwrap()
            .code(),
        Some(12)
    );
    assert!(
        handoff
            .build_typed(&view("second", 12), TYPED_BUDGET)
            .unwrap()
            .analysis
            .cache_loaded
    );
}

#[test]
fn step29c_native_demand_follows_the_residual_elf_and_revokes_a_proof() {
    use laminaria_ir::ra_frontend::typed::{Artifact, Snapshot};

    const TEST: &str = "typed::step29c_native_demand_follows_the_residual_elf_and_revokes_a_proof";
    const CHILD: &str = "LAMINARIA_STEP29C_NATIVE_DEMAND_CHILD";
    if std::env::var_os(CHILD).is_none() {
        assert_child(typed_child(TEST).env(CHILD, "1"));
        return;
    }
    let source = "unsafe extern \"C\" { safe fn putchar(c: i32) -> i32; }
        fn pure() -> i32 { if true { 1 } else { 2 } }
        fn native() -> i32 { putchar(66) }
        fn retained() -> i32 { native() }
        fn main() -> i32 { let _ignored = pure(); retained() }
        fn second() -> i32 { let _ignored = pure(); retained() }";
    let view = |source| {
        Snapshot::for_artifacts(
            vec![typed_source("entry", source)],
            [
                ("first".into(), Artifact::Bin("entry::main".into())),
                ("second".into(), Artifact::Test("entry::second".into())),
            ]
            .into(),
        )
    };
    let fixture = Fixture::new();
    let handoff = item_tools(&fixture);
    let cold = handoff.build_typed(&view(source), TYPED_BUDGET).unwrap();
    assert_eq!(cold.metrics.llvm_summary_items, 1);
    assert_eq!(
        cold.llvm_inputs,
        [
            "entry::main",
            "entry::native",
            "entry::retained",
            "entry::second"
        ]
        .map(str::to_owned)
        .into()
    );
    assert_eq!(
        cold.artifacts["first"].item_objects["entry::retained"],
        cold.artifacts["second"].item_objects["entry::retained"]
    );
    for artifact in cold.artifacts.values() {
        assert!(artifact.items.contains("entry::pure"));
        assert!(!artifact.item_objects.contains_key("entry::pure"));
        let output = Command::new(&artifact.path).output().unwrap();
        assert_eq!(output.status.code(), Some(66));
        assert_eq!(output.stdout, b"B");
    }

    // The changed shared body still returns the same value. The new
    // proof is checked, but the entry objects read the same proof value.
    let equivalent = source.replace("if true { 1 } else { 2 }", "if false { 2 } else { 1 }");
    let warm = handoff
        .build_typed(&view(&equivalent), TYPED_BUDGET)
        .unwrap();
    assert_eq!(warm.metrics.llvm_summary_items, 1);
    assert!(warm.llvm_inputs.is_empty());
    assert_eq!(warm.metrics.link_object_inputs, 0);

    let effects = source.replace("if true { 1 } else { 2 }", "putchar(65)");
    let changed = handoff.build_typed(&view(&effects), TYPED_BUDGET).unwrap();
    assert!(changed.llvm_inputs.contains("entry::pure"));
    for artifact in changed.artifacts.values() {
        let output = Command::new(&artifact.path).output().unwrap();
        assert_eq!(output.status.code(), Some(66));
        assert_eq!(output.stdout, b"AB");
    }
}
