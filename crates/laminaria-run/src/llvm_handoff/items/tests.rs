use super::*;

const TOOLS: &str = "/usr/lib/llvm-14/bin";

fn handoff(scratch: &Scratch) -> ItemHandoff {
    ItemHandoff::new(
        LlvmIrBackend {
            llvm_bin: TOOLS.into(),
            scratch: scratch.0.join("tmp"),
        },
        &scratch.0.join("cas"),
    )
    .unwrap()
    .with_execution(ItemExecution::Items)
}

fn source(text: &str) -> RustGraphUnit<'_> {
    RustGraphUnit {
        name: "app",
        source_file: Path::new("app.rs"),
        source: text,
        dependencies: &[],
    }
}

#[test]
fn elf_linker_passes_oversized_arguments_in_a_response_file() {
    let linker = Path::new(TOOLS).join("ld.lld");
    if !linker.is_file() {
        return;
    }
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let input = scratch.0.join("binary \"payload\"");
    let output = scratch.0.join("relocatable object.o");
    fs::write(&input, b"payload").unwrap();
    // Linux bounds a single argument to 32 pages (at most 2 MiB).
    let sysroot = format!("--sysroot=/{}", "x".repeat(2 * 1024 * 1024));
    let mut metrics = ItemMetrics::default();
    run_elf_linker(
        Command::new(linker)
            .arg(sysroot)
            .args(["-m", "elf_x86_64", "-r", "--format=binary"])
            .arg(&input)
            .arg("-o")
            .arg(&output),
        &output,
        &mut metrics,
    )
    .unwrap();
    assert!(fs::read(output).unwrap().starts_with(b"\x7fELF"));
    assert_eq!(metrics.transient.count, 1);
}

#[test]
fn step27b_action_failure_releases_claim_and_retry_checks_receipt_digest() {
    if !Path::new(TOOLS).is_dir() {
        return;
    }
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let item = handoff(&scratch);
    let key = address(b"test", &[b"action"]);
    let mut metrics = ItemMetrics::default();
    {
        let _claim = item.lock().unwrap();
        let mut packs = Packs::open(&item.root).unwrap();
        let key = address(b"test", &[b"action"]);
        packs.put(key, b"object", false, &mut metrics).unwrap();
        // An interruption before the receipt is committed leaves only an orphan.
    }
    let _recovered = item.lock().unwrap();
    let mut packs = Packs::open(&item.root).unwrap();
    assert!(packs.get(key, false).is_none());
    let digest = packs.put(key, b"object", false, &mut metrics).unwrap();

    let blocked = item.root.join("actions.pack");
    fs::create_dir(&blocked).unwrap();
    assert!(packs.flush_actions(&mut metrics).is_err());
    assert!(fs::read_dir(&item.root)
        .unwrap()
        .map(Result::unwrap)
        .all(|entry| !entry.file_name().to_string_lossy().starts_with(".stage-")));
    fs::remove_dir(&blocked).unwrap();
    packs.flush_actions(&mut metrics).unwrap();
    let mut packs = Packs::open(&item.root).unwrap();
    assert_eq!(packs.get(key, false), Some(digest));

    fs::remove_file(item.blob_path(&digest)).unwrap();
    assert!(packs.get(key, false).is_none());
    let error = packs
        .put(key, b"changed output", false, &mut metrics)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains(&format!("expected {}", hex(&digest))),
        "{error}"
    );
    assert_eq!(
        packs.put(key, b"object", false, &mut metrics).unwrap(),
        digest
    );
    assert_eq!(packs.get(key, false), Some(digest));
}

#[test]
fn step27b_worker_schedule_and_repair_match_a_clean_build() {
    if !Path::new(TOOLS).is_dir() {
        return;
    }
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let item = handoff(&scratch);
    let other = Scratch::new(&std::env::temp_dir()).unwrap();
    let clean = handoff(&other);
    let text = "fn even(n: i32) -> i32 { if n == 0 { 1 } else { odd(n - 1) } }
               fn odd(n: i32) -> i32 { if n == 0 { 0 } else { even(n - 1) } }
               fn main() -> i32 { even(6) * 42 + odd(6) }";
    let graph = lower_rust_graph_configured(&[source(text)], &BTreeMap::new(), TARGET)
        .unwrap()
        .into_items()
        .unwrap();
    let first = item.build(&graph).unwrap();
    let clean = clean.with_execution(ItemExecution::Workers);
    let expected = clean.build(&graph).unwrap();
    assert_eq!(
        fs::read(&first.executable).unwrap(),
        fs::read(&expected.executable).unwrap()
    );
    assert_eq!(
        Command::new(&first.executable).status().unwrap().code(),
        Some(42)
    );
    assert_eq!(item.snapshot().unwrap(), clean.snapshot().unwrap());
    fs::remove_file(&first.symbols["app::even"]).unwrap();
    let repaired = item.build(&graph).unwrap();
    assert_eq!(
        repaired.rebuilt,
        [("app::even".into(), DirtyReason::ArtifactMissing)].into()
    );
    assert_eq!(
        fs::read(&repaired.executable).unwrap(),
        fs::read(&expected.executable).unwrap()
    );
    let edited = text.replace("even(6) * 42", "even(6) * 43");
    let previous = item.snapshot().unwrap();
    let mut interrupted = item.clone();
    interrupted.runtime.before[0] = scratch.0.join("missing-crt.o");
    let error = interrupted
        .build_sources(&[source(&edited)], &BTreeMap::new())
        .unwrap_err();
    assert!(error.to_string().contains("missing-crt.o"), "{error}");
    assert_eq!(item.snapshot().unwrap(), previous);
    let updated = item
        .build_sources(&[source(&edited)], &BTreeMap::new())
        .unwrap();
    assert_eq!(updated.object_hits, 3);
    assert!(updated.relinked);
    item.evict_stale().unwrap();
    assert!(!first.executable.exists());
    assert_eq!(
        Command::new(&updated.executable).status().unwrap().code(),
        Some(43)
    );
    assert!(updated.symbols.values().all(|path| path.is_file()));
    let clean_edited = clean
        .build_sources(&[source(&edited)], &BTreeMap::new())
        .unwrap();
    assert_eq!(
        fs::read(updated.executable).unwrap(),
        fs::read(clean_edited.executable).unwrap()
    );
}

fn elf_headers(path: &Path) -> u64 {
    let elf = fs::read(path).unwrap();
    assert!(elf.starts_with(b"\x7fELF\x02\x01"));
    let field = |offset| {
        u64::from(u16::from_le_bytes(
            elf[offset..offset + 2].try_into().unwrap(),
        ))
    };
    field(52) + field(58) * field(60)
}

fn inventory(root: &Path) -> GeneratedFiles {
    fn collect(root: &Path, total: &mut GeneratedFiles) {
        for entry in fs::read_dir(root).unwrap().map(Result::unwrap) {
            let metadata = entry.metadata().unwrap();
            if metadata.is_dir() {
                collect(&entry.path(), total);
            } else {
                total.record(metadata);
            }
        }
    }
    let mut total = GeneratedFiles::default();
    collect(root, &mut total);
    total
}

#[test]
fn step27c_static_initializer_rebuilds_only_its_producer() {
    if !Path::new(TOOLS).is_dir() {
        return;
    }
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let item = handoff(&scratch).with_execution(ItemExecution::ClusterWorkers);
    let input = "static ANSWER: i32 = 41;
                 fn read() -> &'static i32 { &ANSWER }
                 fn main() -> i32 { *read() }";
    let build = |input| {
        item.build_sources(&[source(input)], &BTreeMap::new())
            .unwrap()
    };
    let first = build(input);
    let before = item.snapshot().unwrap();
    let changed = build(&input.replace("= 41", "= 42"));
    let after = item.snapshot().unwrap();

    assert_eq!(exit(&first.executable), Some(41));
    assert_eq!(exit(&changed.executable), Some(42));
    assert_eq!(
        changed.rebuilt,
        [("static app::ANSWER".into(), DirtyReason::BodyOnly)].into()
    );
    assert_eq!(changed.metrics.group_misses, 1);
    assert_eq!(before.symbols["app::read"], after.symbols["app::read"]);
    assert_eq!(first.symbols["app::read"], changed.symbols["app::read"]);
    assert_eq!(first.groups, changed.groups);
    assert!(changed.relinked);
}

#[test]
fn step27c_cluster_retry_publishes_unaffected_item_receipts() {
    if !Path::new(TOOLS).is_dir() {
        return;
    }
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let item = handoff(&scratch);
    let bad = "fn good() -> i32 { 42 } fn main(_unused: i32) -> i32 { good() }";
    let fresh = Scratch::new(&std::env::temp_dir()).unwrap();
    let graph = lower_rust_graph_configured(&[source(bad)], &BTreeMap::new(), TARGET)
        .unwrap()
        .into_items()
        .unwrap();
    for (index, mode) in EXECUTIONS.into_iter().enumerate() {
        let item = item
            .with_cas(&fresh.0.join(index.to_string()))
            .with_execution(mode);
        let error = item.build(&graph).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("main: main must have no parameters"),
            "{mode:?}: {error}"
        );
        let active = item.snapshot().unwrap();
        assert!(active.symbols.is_empty(), "{mode:?}");
        let good = bad.replace("main(_unused: i32)", "main()");
        let repair = item
            .with_execution(ItemExecution::Items)
            .build_sources(&[source(&good)], &BTreeMap::new())
            .unwrap();
        assert!(!repair.rebuilt.contains_key("app::good"), "{mode:?}");
        assert_eq!(exit(&repair.executable), Some(42));
    }
}

#[test]
fn step27c_worker_keeps_servicing_requests_after_llvm_rejection() {
    if !Path::new(TOOLS).is_dir() {
        return;
    }
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let item = handoff(&scratch);
    let launches = AtomicU64::new(0);
    let mut worker =
        Worker::start(&item.worker, TypedCodegenProfile::Optimized, &launches).unwrap();
    let error = worker.emit("invalid LLVM IR").unwrap().unwrap_err();
    assert!(error.to_string().contains("expected top-level entity"));
    let ir = format!("target triple = \"{TARGET}\"\ndefine i32 @main() {{ ret i32 42 }}\n");
    assert!(worker.emit(&ir).unwrap().unwrap().starts_with(b"\x7fELF"));
    assert_eq!(launches.load(Ordering::Relaxed), 1);
}

#[test]
fn step27c_vtable_dispatch_through_cross_scope_item_groups() {
    if !Path::new(TOOLS).is_dir() {
        return;
    }
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let item = handoff(&scratch).with_execution(ItemExecution::ClusterWorkers);
    let contract = "pub trait Answer { fn value(&self) -> i32; }
                    pub fn invoke(value: &dyn Answer) -> i32 { value.value() }";
    let producer = "pub struct Number(pub i32);
                    impl api::Answer for Number { fn value(&self) -> i32 { self.0 } }
                    pub fn erase(value: &Number) -> &dyn api::Answer { value }
                    pub fn check(value: &Number) -> i32 { api::invoke(erase(value)) }";
    let build = |producer| {
        item.build_sources(&[
        RustGraphUnit {name: "api", source_file: Path::new("api.rs"), source: contract, dependencies: &[]},
        RustGraphUnit {name: "provider", source_file: Path::new("provider.rs"), source: producer, dependencies: &["api"]},
        RustGraphUnit {dependencies: &["api", "provider"], ..source(
            "fn main() -> i32 { let value = provider::Number(40); provider::check(&value) }"
        )},
    ], &BTreeMap::new()).unwrap()
    };
    let first = build(producer);
    assert_eq!(exit(&first.executable), Some(40));
    assert!(first.groups.iter().any(|group| group
        .iter()
        .any(|item| item.starts_with("provider::"))
        && group.iter().any(|item| item.starts_with("api::"))));
    let patched = producer.replace("self.0 }", "self.0 + 2 }");
    let edited = build(&patched);
    assert_eq!(first.groups, edited.groups);
    assert_eq!(exit(&edited.executable), Some(42));
    assert!(build(&patched).rebuilt.is_empty());
}

#[test]
fn step28b_old_item_namespace_cannot_satisfy_current_build() {
    if !Path::new(TOOLS).is_dir() {
        return;
    }
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let item = handoff(&scratch);
    let source = [source("fn main() -> i32 { 42 }")];
    item.build_sources(&source, &BTreeMap::new()).unwrap();
    let old = scratch.0.join("cas/item-handoff-v2");
    let old_index = fs::read(item.root.join("current.json")).unwrap();
    fs::rename(&item.root, &old).unwrap();

    let first = item.build_sources(&source, &BTreeMap::new()).unwrap();
    assert_eq!(first.object_hits, 0);
    assert!(first.relinked);
    assert_eq!(exit(&first.executable), Some(42));
    assert_eq!(fs::read(old.join("current.json")).unwrap(), old_index);
}

#[test]
fn step28a_rename_measures_group_only_rebuilds() {
    use std::fmt::Write as _;

    if !Path::new(TOOLS).is_dir() {
        return;
    }
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let item = handoff(&scratch).with_execution(ItemExecution::ClusterWorkers);
    let mut input = "fn f00(x: i32) -> i32 { x + 1 }
"
    .to_owned();
    for i in 1..32 {
        writeln!(
            input,
            "fn f{i:02}(x: i32) -> i32 {{ f{:02}(x) + 1 }}",
            i - 1
        )
        .unwrap();
    }
    input.push_str("fn side(x: i32) -> i32 { x + 1 } fn main() -> i32 { f31(side(0)) }");
    let build = |text: &str| {
        item.build_sources(&[source(text)], &BTreeMap::new())
            .unwrap()
    };
    let first = build(&input);
    let changed = build(&input.replace("f01", "renamed1"));
    assert_eq!(exit(&first.executable), Some(33));
    assert_eq!(exit(&changed.executable), Some(33));
    let group_only = changed
        .rebuilt
        .iter()
        .filter(|(_, reason)| **reason == DirtyReason::GroupChanged)
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(changed.rebuilt.len(), 3, "{:?}", changed.rebuilt);
    assert_eq!(group_only, ["app::f00"]);
}

#[test]
fn step28a_item_build_script_isolated_and_failed_action_keeps_target_snapshot() {
    if !Path::new(TOOLS).is_dir() {
        return;
    }
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let item = handoff(&scratch);
    let package = scratch.0.join("app");
    fs::create_dir_all(package.join("src")).unwrap();
    let manifest = package.join("Cargo.toml");
    fs::write(&manifest, "[package]\nname = 'app'\nedition = '2021'\n").unwrap();
    fs::write(package.join("input"), b"twice").unwrap();
    fs::write(
        package.join("src/main.rs"),
        r#"
#[cfg(all(laminaria_generated, target_has_atomic = "64"))]
include!(concat!(env!("OUT_DIR"), "/generated.rs"));
fn main() -> i32 {
    if env!("BUILD_STAMP") == "stable" { generated() } else { 99 }
}
"#,
    )
    .unwrap();
    let script = package.join("build.rs");
    let generator = r#"
use std::{fs, env, path::PathBuf, process::Command};
fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let data = fs::read("input").unwrap();
    if fs::write("forbidden", "changed").is_ok()
        || fs::read("/etc/passwd").is_ok()
        || env::var_os("PATH").is_some()
        || env::var("CARGO_CFG_TARGET_HAS_ATOMIC").unwrap().as_str() != "8,16,32,64,ptr"
    {
        std::process::exit(91);
    }
    let compiler = env::var("RUSTC").unwrap();
    let version = Command::new(&compiler).arg("--version").output().unwrap();
    let mut query = Command::new(&compiler);
    query.arg("-vV");
    let verbose = query.output().unwrap();
    let cfg = Command::new(&compiler).arg("--print").arg("cfg").output().unwrap();
    if version.stdout[0] != b'r' || verbose.stdout.len() <= version.stdout.len()
        || cfg.stdout.len() == 0
        || Command::new(&compiler).arg("--print").arg("cfg").arg("--target").arg("other").output().is_ok()
        || Command::new(&compiler).arg("build.rs").output().is_ok()
        || Command::new("/bin/sh").arg("--version").output().is_ok()
    {
        std::process::exit(92);
    }
    fs::write(out.join("generated.rs"), format!("fn generated() -> i32 {{ {} }}", data.len())).unwrap();
    println!("cargo:rerun-if-changed=input");
    println!("cargo::rustc-cfg=laminaria_generated");
    println!("cargo::rustc-env=BUILD_STAMP=stable");
}
"#;
    fs::write(&script, generator).unwrap();
    let build = || {
        item.build_workspace(
            &manifest,
            "app",
            &super::super::RustWorkspaceFeatures::default(),
            &[],
        )
    };
    let first = build().unwrap();
    assert_eq!(exit(&first.executable), Some(5));
    assert!(!package.join("forbidden").exists());
    let snapshot = fs::read(item.root.join("current.json")).unwrap();
    let published = item.snapshot().unwrap();
    assert!(published.facts.iter().any(|row| row.0 == "generated-input"));

    for (replacement, expected) in [
        (
            r#"println!("cargo::error=declared failure");"#,
            "declared failure",
        ),
        (
            r#"println!("cargo::rustc-link-lib=foreign");"#,
            "native library 'foreign' was not found",
        ),
        (
            r#"println!("cargo::rustc-link-search=native={}", out.join("lib").display());"#,
            "native link path",
        ),
        (
            r#"println!("cargo::metadata=include");"#,
            "expected metadata=KEY=VALUE",
        ),
        (
            r#"eprintln!("partial output"); std::process::exit(7);"#,
            "partial output",
        ),
    ] {
        let original = r#"println!("cargo::rustc-env=BUILD_STAMP=stable");"#;
        let altered = generator.replace(original, &format!("{original}\n    {replacement}"));
        fs::write(&script, altered).unwrap();
        let error = build().unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
        assert_eq!(fs::read(item.root.join("current.json")).unwrap(), snapshot);
        assert_eq!(exit(&first.executable), Some(5));
    }

    fs::write(&script, generator).unwrap();
    let clean = build().unwrap();
    assert!(clean.rebuilt.is_empty() && !clean.relinked);
    assert_eq!(fs::read(item.root.join("current.json")).unwrap(), snapshot);
    fs::write(package.join("input"), b"seven!!").unwrap();
    let changed = build().unwrap();
    assert_eq!(exit(&changed.executable), Some(7));
    assert_ne!(item.snapshot().unwrap().facts, published.facts);
    fs::write(package.join("input"), b"twice").unwrap();
    let restored = build().unwrap();
    assert_eq!(restored.executable, first.executable);
    assert!(restored.rebuilt.is_empty() && !restored.relinked);
}

fn exit(path: &Path) -> Option<i32> {
    Command::new(path).status().unwrap().code()
}

const EXECUTIONS: [ItemExecution; 5] = [
    ItemExecution::Whole,
    ItemExecution::Items,
    ItemExecution::Clusters,
    ItemExecution::Workers,
    ItemExecution::ClusterWorkers,
];

#[test]
#[ignore = "opt-in, interleaved build-cost experiment"]
fn step27c_measure_build_cost() {
    use laminaria_ir::rust_frontend::RustDeriveCrate;
    use std::fmt::Write as _;

    const LOOPS: i64 = 500_003;
    const FUNCTIONS: i64 = 64;
    let mut core = String::from(
        "pub static CODE: i32 = 5;
         pub fn read() -> i32 { *&CODE }
         pub fn check_abi(x: i32) -> i32 { x as i32 }
         pub struct Word { pub code: i32 }
         pub fn check_layout() -> i32 { let word = Word { code: 7 }; word.code }
         pub fn f00(x: i32) -> i32 { x.wrapping_add(1) }\n",
    );
    let mut bridge = String::from(
        "#![no_std]
         use error_macros::Error as Failure;
         mod packet {
             #[doc = \"before\"]
             #[derive(super::Failure)]
             pub struct Broken;
         }
         fn check<T: std::error::Error>(_value: &T) -> i32 { 9 }
         pub fn check_derive() -> i32 { let broken = packet::Broken; check(&broken) }\n",
    );
    let mut edge = String::new();
    for name in 1..FUNCTIONS {
        let (buffer, prefix) = match name {
            1..=20 => (&mut core, ""),
            21 => (&mut bridge, "base::"),
            22..=42 => (&mut bridge, ""),
            43 => (&mut edge, "bridge::"),
            _ => (&mut edge, ""),
        };
        writeln!(
            buffer,
            "pub fn f{name:02}(x: i32) -> i32 {{ {prefix}f{:02}(x).wrapping_add(1) }}",
            name - 1
        )
        .unwrap();
    }
    let app = format!(
        "fn main() -> i32 {{
            let mut i = 0;
            let mut value = 0;
            while i < {LOOPS} {{
                value = edge::f63(value);
                i += 1;
            }}
            (value + base::read() + base::check_abi(4) + base::check_layout() + bridge::check_derive()) & 127
        }}",
    );
    let core_body = core.replace("x.wrapping_add(1)", "x.wrapping_add(2)");
    let core_abi = core_body.replace("check_abi(x: i32)", "check_abi(x: i64)");
    let core_layout = core_abi
        .replace("pub code: i32", "pub code: i32, pub unused: i32")
        .replace("Word { code: 7 }", "Word { code: 7, unused: 13 }");
    let core_static = core_layout.replace("CODE: i32 = 5", "CODE: i32 = 6");
    let bridge_derive = bridge.replace("before", "after");
    let core_topology = core_static
        .replace("f00(x).wrapping_add(1)", "inserted(x).wrapping_add(1)")
        + "\nfn inserted(x: i32) -> i32 { f00(x) }";
    let lower = |core, bridge, app: &str| {
        let mut config = RustConfiguration::for_target(TARGET);
        config.derive_dependencies.insert(
            "error_macros".into(),
            ("thiserror_impl_locked".into(), RustDeriveCrate::Thiserror),
        );
        lower_rust_graph_configured(
            &[
                RustGraphUnit {
                    name: "std",
                    source_file: Path::new("std.rs"),
                    source: "pub mod error { pub trait Error {} }",
                    dependencies: &[],
                },
                RustGraphUnit {
                    name: "base",
                    source_file: Path::new("base.rs"),
                    source: core,
                    dependencies: &[],
                },
                RustGraphUnit {
                    name: "bridge",
                    source_file: Path::new("bridge.rs"),
                    source: bridge,
                    dependencies: &["base", "std"],
                },
                RustGraphUnit {
                    name: "edge",
                    source_file: Path::new("edge.rs"),
                    source: &edge,
                    dependencies: &["bridge"],
                },
                RustGraphUnit {
                    dependencies: &["base", "bridge", "edge"],
                    ..source(app)
                },
            ],
            &[("bridge", config)].into(),
            TARGET,
        )
        .map_err(super::super::llvm_diagnostics)?
        .into_items()
    };
    // Sample a single executed traversal separately from native timing and
    // disassembly. Backend inlining never changes this logical call depth.
    let depth = |core, bridge| {
        let graph = lower(core, bridge, "fn main() -> i32 { edge::f63(0) }").unwrap();
        let module = graph
            .module_for(&graph.reachable().into_iter().collect::<Vec<_>>())
            .unwrap();
        let run =
            laminaria_ir::interpreter::eval_typed_function(&module.program, "main", &[]).unwrap();
        run.effects.iter().map(|call| call.depth).max().unwrap()
    };
    // The debug interpreter uses multiple native frames per logical call.
    // Give the untimed depth sample room independently of the test harness.
    let (initial_depth, topology_depth) = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn_scoped(scope, || {
                (depth(&core, &bridge), depth(&core_topology, &bridge_derive))
            })
            .unwrap()
            .join()
            .unwrap()
    });
    assert_eq!(initial_depth, FUNCTIONS as usize);
    assert_eq!(topology_depth, FUNCTIONS as usize + 1);

    let blocks = std::env::var("LAMINARIA_STEP27C_BLOCKS")
        .ok()
        .map(|value| value.parse::<usize>().unwrap())
        .unwrap_or(11);
    for block in 0..blocks {
        let mut order = EXECUTIONS;
        order.rotate_left(block % EXECUTIONS.len());
        if block > EXECUTIONS.len() {
            order.reverse();
        }
        for (position, execution) in order.into_iter().enumerate() {
            let trial = Scratch::new(&std::env::temp_dir()).unwrap();
            let initialized = Instant::now();
            let item = handoff(&trial).with_execution(execution);
            let init = initialized.elapsed();
            let mut before = BTreeMap::new();
            let mut derive = None;
            for (phase, core, bridge, delta, static_delta) in [
                ("cold", &core, &bridge, 0, 0),
                ("warm", &core, &bridge, 0, 0),
                ("body", &core_body, &bridge, 1, 0),
                ("abi", &core_abi, &bridge, 1, 0),
                ("layout", &core_layout, &bridge, 1, 0),
                ("derive", &core_layout, &bridge_derive, 1, 0),
                ("static", &core_static, &bridge_derive, 1, 1),
                ("topology", &core_topology, &bridge_derive, 1, 1),
            ] {
                let start = Instant::now();
                let result = lower(core, bridge, &app)
                    .and_then(|graph| item.build(&graph))
                    .unwrap_or_else(|error| panic!("{execution:?} {phase}: {error}"));
                let elapsed = start.elapsed();
                let runtime = Instant::now();
                let status = exit(&result.executable);
                let run_ns = runtime.elapsed().as_nanos() as u64;
                assert_eq!(
                    status,
                    Some(((LOOPS * (FUNCTIONS + delta) + 25 + static_delta) & 127) as i32)
                );
                let snapshot = item.snapshot().unwrap();
                let current_derive = snapshot
                    .facts
                    .iter()
                    .find(|row| row.0 == "derive")
                    .unwrap()
                    .2;
                if phase == "derive" {
                    assert_ne!(derive.unwrap(), current_derive);
                }
                if phase == "static" && execution != ItemExecution::Whole {
                    assert_eq!(
                        result.rebuilt.keys().collect::<Vec<_>>(),
                        ["static base::CODE"]
                    );
                }
                derive = Some(current_derive);
                let groups = result
                    .groups
                    .iter()
                    .flat_map(|group| {
                        group
                            .iter()
                            .map(move |member| (member.clone(), group.clone()))
                    })
                    .collect::<BTreeMap<_, _>>();
                let moved = before
                    .iter()
                    .filter(|(name, members)| groups.get(*name) != Some(*members))
                    .count();
                if phase == "abi" || phase == "body" || phase == "static" {
                    assert_eq!(moved, 0, "{execution:?} {phase}");
                }
                if phase == "topology"
                    && matches!(
                        execution,
                        ItemExecution::Clusters | ItemExecution::ClusterWorkers
                    )
                {
                    assert!(
                        moved < FUNCTIONS as usize / 2,
                        "{execution:?} moved {moved} existing items"
                    );
                }
                before = groups;
                let init_files = if phase == "cold" {
                    item.initialization_files()
                } else {
                    GeneratedFiles::default()
                };
                let metrics = &result.metrics;
                let generated = [
                    init_files,
                    metrics.transient,
                    metrics.facts,
                    metrics.objects,
                    metrics.index,
                    metrics.executable,
                ];
                let objects = result.symbols.values().collect::<BTreeSet<_>>();
                let elf_header_bytes: u64 = objects.iter().map(|file| elf_headers(file)).sum();
                let machine_calls = Command::new("/usr/bin/objdump")
                    .args(["-d"])
                    .arg(&result.executable)
                    .output()
                    .unwrap();
                assert!(machine_calls.status.success());
                let chain_calls = String::from_utf8_lossy(&machine_calls.stdout)
                    .lines()
                    .filter(|line| {
                        (line.contains("call") || line.contains("jmp"))
                            && line.rsplit('<').next().is_some_and(|name| {
                                [
                                    "laminaria.base::f",
                                    "laminaria.bridge::f",
                                    "laminaria.edge::f",
                                ]
                                .iter()
                                .any(|prefix| name.starts_with(prefix))
                            })
                    })
                    .count();
                println!(
                    "step27c_sample={}",
                    serde_json::json!({
                        "mode": format!("{execution:?}"), "block": block, "warmup": block == 0,
                        "position": position, "phase": phase, "status": status,
                        "wall_ns": (elapsed + if phase == "cold" { init } else { Duration::ZERO }).as_nanos() as u64,
                        "init_ns": if phase == "cold" { init.as_nanos() as u64 } else { 0 },
                        "run_ns": run_ns, "groups": result.groups.len(), "moved": moved,
                        "group_misses": metrics.group_misses, "item_hits": result.object_hits,
                        "objects": objects.len(), "elf_headers": elf_header_bytes, "chain_calls": chain_calls,
                        "chain_dynamic_depth": if phase == "topology" { topology_depth } else { initial_depth },
                        "generated": totals(&generated), "retained": retained(&item), "retained_cas": inventory(&item.root),
                        "init_files": init_files, "worker_launches": metrics.worker_launches,
                        "fsyncs": metrics.fsyncs, "detail": metrics,
                    })
                );
            }
            let start = Instant::now();
            let mut metrics = ItemMetrics::default();
            {
                let _claim = item.lock().unwrap();
                let active = item.snapshot().unwrap();
                Packs::open(&item.root)
                    .unwrap()
                    .evict(&active, &mut metrics)
                    .unwrap();
            }
            let elapsed = start.elapsed();
            println!(
                "step27c_sample={}",
                serde_json::json!({
                    "mode": format!("{execution:?}"), "block": block, "warmup": block == 0,
                    "position": position, "phase": "gc", "wall_ns": elapsed.as_nanos() as u64,
                    "generated": totals(&[metrics.facts, metrics.index]), "retained": retained(&item), "retained_cas": inventory(&item.root),
                    "fsyncs": metrics.fsyncs, "detail": metrics,
                })
            );
        }
    }
}

fn totals(files: &[GeneratedFiles]) -> GeneratedFiles {
    GeneratedFiles {
        count: files.iter().map(|row| row.count).sum(),
        logical: files.iter().map(|row| row.logical).sum(),
        allocated: files.iter().map(|row| row.allocated).sum(),
    }
}

fn retained(item: &ItemHandoff) -> GeneratedFiles {
    let mut files = inventory(&item.root);
    files.record(fs::metadata(item.worker.0.join("llvm-worker")).unwrap());
    files
}

#[test]
fn step28c_const_slices_promote_typed_arrays_and_resolve_library_globs() {
    if !Path::new(TOOLS).is_dir() {
        return;
    }
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let app = scratch.0.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    let manifest = app.join("Cargo.toml");
    fs::write(&manifest, "[package]\nname = 'app'\nedition = '2021'\n").unwrap();
    fs::write(
        app.join("build.rs"),
        r#"
mod facade {
    mod core { pub use std::*; }
    pub use self::core::{f32, f64};
}
#[diagnostic::on_unimplemented(message = "test")]
trait Witness {}
const WORDS: [&str; 2] = ["first", "second"];
const EMPTY: &[&str] = &[];
static CONFIG: &[(&str, &[&str])] = &[("first", &WORDS), ("second", &["yes"; 2])];
fn words() -> &'static [&'static str] { CONFIG[0].1 }
fn main() {
    if words()[1] == "second" && CONFIG[1].1[0] == "yes" && EMPTY.len() == 0 {
        println!("cargo::rustc-cfg=has_static_config");
    }
}
"#,
    )
    .unwrap();
    fs::write(
        app.join("src/main.rs"),
        r#"
#[cfg(has_static_config)]
fn main() -> i32 { 42 }
"#,
    )
    .unwrap();
    let build = handoff(&scratch)
        .build_workspace(
            &manifest,
            "app",
            &super::super::RustWorkspaceFeatures::default(),
            &[],
        )
        .unwrap();
    assert_eq!(exit(&build.executable), Some(42));
}

#[test]
fn step28c_native_link_and_metadata_invalidate_their_consumers() {
    if !Path::new(TOOLS).is_dir() {
        return;
    }
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let app = scratch.0.join("app");
    let provider = scratch.0.join("provider");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::create_dir_all(provider.join("src")).unwrap();
    let manifest = app.join("Cargo.toml");
    fs::write(&manifest, "[package]\nname = 'app'\nedition = '2021'\n[dependencies]\np = { package = 'provider', path = '../provider' }\n").unwrap();
    fs::write(
        provider.join("Cargo.toml"),
        "[package]\nname = 'provider'\nedition = '2021'\nlinks = 'native-sample'\n",
    )
    .unwrap();
    fs::write(
        provider.join("src/lib.rs"),
        r#"
extern "C" { fn answer() -> i32; }
pub fn call() -> i32 { unsafe { answer() } }
"#,
    )
    .unwrap();
    fs::write(
        app.join("src/main.rs"),
        r#"
fn main() -> i32 {
    if env!("FROM_DEP") == "alpha" { p::call() } else { p::call() + 1 }
}
"#,
    )
    .unwrap();
    fs::write(
        provider.join("build.rs"),
        r#"
use std::{env, fs, path::PathBuf};
fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("stamp"), fs::read("metadata").unwrap()).unwrap();
    println!("cargo:rerun-if-changed=metadata");
    println!("cargo:rustc-link-search=native=.");
    println!("cargo::rustc-link-lib=static=native_test");
    println!("cargo::rustc-link-lib=dylib=pthread");
    println!("cargo::rustc-link-lib=framework=Foreign");
    println!("cargo::metadata=stamp={}", out.join("stamp").display());
    println!("cargo:protocol=legacy");
}
"#,
    )
    .unwrap();
    fs::write(
        app.join("build.rs"),
        r#"
use std::{env, fs};
fn main() {
    println!("cargo::rustc-link-arg-bin=app=--gc-sections");
    if env::var("DEP_NATIVE_SAMPLE_PROTOCOL").unwrap() == "legacy" {
        let stamp = env::var("DEP_NATIVE_SAMPLE_STAMP").unwrap();
        let bytes = fs::read(&stamp).unwrap();
        println!("cargo::rustc-env=FROM_DEP={}", std::str::from_utf8(&bytes).unwrap());
    }
}
"#,
    )
    .unwrap();
    fs::write(provider.join("metadata"), "alpha").unwrap();

    let archive = |number| {
        let source = scratch.0.join("native.c");
        let object = scratch.0.join("native.o");
        fs::write(&source, format!("int answer(void) {{ return {number}; }}")).unwrap();
        assert!(Command::new(Path::new(TOOLS).join("clang"))
            .arg("-c")
            .arg(&source)
            .arg("-o")
            .arg(&object)
            .status()
            .unwrap()
            .success());
        assert!(Command::new(Path::new(TOOLS).join("llvm-ar"))
            .arg("rcs")
            .arg(provider.join("libnative_test.a"))
            .arg(object)
            .status()
            .unwrap()
            .success());
    };
    let item = handoff(&scratch);
    let build = || {
        item.build_workspace(
            &manifest,
            "app",
            &super::super::RustWorkspaceFeatures::default(),
            &[],
        )
        .unwrap()
    };
    archive(40);
    assert_eq!(exit(&build().executable), Some(40));
    let snapshot = item.snapshot().unwrap();
    for fact in [
        "build-metadata",
        "build-link-directives",
        "native-link-inputs",
    ] {
        assert!(snapshot.facts.iter().any(|row| row.0 == fact), "{fact}");
    }
    assert!(!build().relinked);
    archive(41);
    let changed = build();
    assert!(changed.relinked);
    assert!(changed.rebuilt.is_empty(), "{:?}", changed.rebuilt);
    assert_eq!(exit(&changed.executable), Some(41));
    fs::write(provider.join("metadata"), "beta").unwrap();
    let changed = build();
    assert_eq!(exit(&changed.executable), Some(42));
    assert!(changed.rebuilt.contains_key("main"));
}

#[test]
fn step28c_default_closure_evaluates_exact_targets_cfgs_and_features() {
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let root = &scratch.0;
    fs::write(
        root.join("Cargo.toml"),
        r#"
[workspace]
members = ["app"]
exclude = ["excluded"]
"#,
    )
    .unwrap();
    for package in ["app", "native", "optional", "build-tool", "excluded"] {
        fs::create_dir_all(root.join(package).join("src")).unwrap();
        fs::write(root.join(package).join("src/lib.rs"), "").unwrap();
        fs::write(
            root.join(package).join("Cargo.toml"),
            format!("[package]\nname = '{package}'\n"),
        )
        .unwrap();
    }
    fs::write(root.join("app/build.rs"), "fn main() {}").unwrap();
    fs::write(
        root.join("app/Cargo.toml"),
        r#"
[package]
name = "app"
[features]
default = ["dep:optional"]
[dependencies]
optional = { path = "../optional", optional = true }
[build-dependencies]
build-tool = { path = "../build-tool" }
[target."x86_64-unknown-linux-gnu".dependencies]
native = { path = "../native" }
[target."x86_64-pc-windows-gnu".dependencies]
wrong = { path = "../missing" }
[target.'cfg(windows)'.dependencies]
wrong = { path = "../missing" }
[target.'cfg(all(unix, target_arch = "x86_64"))'.dependencies]
native = { path = "../native" }
[dev-dependencies]
wrong = { path = "../missing" }
"#,
    )
    .unwrap();
    let units = super::super::inspect_rust_workspace_closure(
        &root.join("Cargo.toml"),
        "x86_64-unknown-linux-gnu",
        &[],
    )
    .unwrap();
    let names: BTreeSet<_> = units
        .iter()
        .map(|unit| unit.package_name.as_str())
        .collect();
    assert_eq!(
        names,
        BTreeSet::from(["app", "build-tool", "native", "optional"])
    );
}
