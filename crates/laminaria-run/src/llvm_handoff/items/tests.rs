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
fn step27b_action_failure_releases_claim_and_retry_checks_receipt_digest() {
    if !Path::new(TOOLS).is_dir() {
        return;
    }
    let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
    let item = handoff(&scratch);
    let key = address(b"test", &[b"action"]);
    let receipt = item.root.join("actions").join(hex(&key));
    let mut metrics = ItemMetrics::default();
    {
        let _claim = item.lock().unwrap();
        let result = item.action(key, false, &mut metrics, |_| {
            assert!(!receipt.exists());
            Err(io::Error::other("LLVM interrupted"))
        });
        assert_eq!(result.unwrap_err().to_string(), "LLVM interrupted");
        assert!(!receipt.exists());
    }
    let _recovered = item.lock().unwrap();
    let (digest, emitted) = item
        .action(key, false, &mut metrics, |_| Ok(b"object".to_vec()))
        .unwrap();
    assert!(emitted);
    assert_eq!(fs::read(&receipt).unwrap(), digest);
    assert!(matches_digest(&item.blob_path(&digest), &digest));

    fs::remove_file(item.blob_path(&digest)).unwrap();
    let error = item
        .action(key, false, &mut metrics, |_| Ok(b"changed output".to_vec()))
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains(&format!("expected {}", hex(&digest))),
        "{error}"
    );
    assert_eq!(fs::read(&receipt).unwrap(), digest);
    assert_eq!(
        item.action(key, false, &mut metrics, |_| Ok(b"object".to_vec()))
            .unwrap(),
        (digest, true)
    );
    assert_eq!(
        item.action(key, false, &mut metrics, |_| panic!("duplicate action"))
            .unwrap(),
        (digest, false)
    );

    let blocked = address(b"test", &[b"receipt publication"]);
    let blocked_receipt = item.root.join("actions").join(hex(&blocked));
    let failure = item.action(blocked, false, &mut metrics, |_| {
        fs::create_dir(&blocked_receipt)?;
        Ok(b"bytes ready".to_vec())
    });
    assert!(failure.is_err());
    assert!(blocked_receipt.is_dir());
    assert!(fs::read_dir(&item.root)
        .unwrap()
        .map(Result::unwrap)
        .all(|entry| !entry.file_name().to_string_lossy().starts_with(".stage-")));
    fs::remove_dir(&blocked_receipt).unwrap();
    let (digest, emitted) = item
        .action(
            blocked,
            false,
            &mut metrics,
            |_| Ok(b"bytes ready".to_vec()),
        )
        .unwrap();
    assert!(emitted);
    assert_eq!(fs::read(blocked_receipt).unwrap(), digest);
}

#[test]
fn step27b_reverse_schedule_and_repair_match_a_clean_build() {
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
    let expected = {
        let _claim = clean.lock().unwrap();
        clean
            .build_in_order(&graph, graph.reachable().into_iter().rev())
            .unwrap()
    };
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

#[test]
#[ignore = "opt-in, serial build-cost experiment"]
fn step27b_measure_build_cost() {
    use std::fmt::Write as _;

    const LOOPS: i64 = 200_003;
    let work = Scratch::new(&std::env::temp_dir()).unwrap();
    let start = Instant::now();
    let initialized = handoff(&work);
    println!("step27b_init_ns={}", start.elapsed().as_nanos());
    for functions in [4, 64] {
        let program = |increment| {
            let mut text = format!("fn f0(x: i32) -> i32 {{ x.wrapping_add({increment}) }}\n");
            for next in 1..functions {
                writeln!(
                    text,
                    "fn f{next}(x: i32) -> i32 {{ f{}(x).wrapping_add(1) }}",
                    next - 1
                )
                .unwrap();
            }
            writeln!(
                text,
                "
                fn main() -> i32 {{
                    let mut i = 0;
                    let mut value = 0;
                    while i < {LOOPS} {{
                        value = f{}(value);
                        i += 1;
                    }}
                    value & 127
                }}",
                functions - 1
            )
            .unwrap();
            text
        };
        let original = program(1);
        let edit = program(2);
        for block in 0..11 {
            for grouped in [block % 2 == 1, block % 2 == 0] {
                let trial = Scratch::new(&work.0).unwrap();
                let executor = initialized.with_cas(&trial.0);
                for (phase, text, expected) in [
                    ("cold", &original, LOOPS * functions),
                    ("warm", &original, LOOPS * functions),
                    ("body-edit", &edit, LOOPS * (functions + 1)),
                ] {
                    let start = Instant::now();
                    let (elf, metrics, objects, hits) = if grouped {
                        grouped_build(&executor, text)
                    } else {
                        let result = executor
                            .build_sources(&[source(text)], &BTreeMap::new())
                            .unwrap();
                        (
                            result.executable,
                            result.metrics,
                            result.symbols.into_values().collect(),
                            result.object_hits,
                        )
                    };
                    let elapsed = start.elapsed();
                    let runtime = Instant::now();
                    let status = Command::new(&elf).status().unwrap().code();
                    let run_ns = runtime.elapsed().as_nanos() as u64;
                    assert_eq!(status, Some((expected & 127) as i32));
                    assert_eq!(
                        objects.len(),
                        if grouped { 1 } else { functions as usize + 1 }
                    );
                    let header_bytes: u64 = objects.iter().map(|file| elf_headers(file)).sum();
                    let generated = [
                        &metrics.transient,
                        &metrics.facts,
                        &metrics.objects,
                        &metrics.index,
                        &metrics.executable,
                    ];
                    let retained = inventory(&executor.root);
                    let cross_calls = (phase == "cold").then(|| {
                        let disassembly = Command::new("/usr/bin/objdump")
                            .arg("-d")
                            .arg(&elf)
                            .output()
                            .unwrap();
                        assert!(disassembly.status.success());
                        String::from_utf8_lossy(&disassembly.stdout)
                            .lines()
                            .filter(|line| {
                                (line.contains("call") || line.contains("jmp"))
                                    && line.contains("<laminaria.app::f")
                            })
                            .count()
                    });
                    println!(
                        "step27b_sample={}",
                        serde_json::json!({
                            "functions": functions + 1,
                            "grouped": grouped,
                            "block": block,
                            "warmup": block < 2,
                            "phase": phase,
                            "wall_ns": elapsed.as_nanos() as u64,
                            "run_ns": run_ns,
                            "objects": objects.len(),
                            "object_hits": hits,
                            "elf_headers": header_bytes,
                            "cross_calls": cross_calls,
                            "generated_logical": generated.iter().map(|files| files.logical).sum::<u64>(),
                            "generated_allocated": generated.iter().map(|files| files.allocated).sum::<u64>(),
                            "retained": retained,
                            "detail": metrics,
                        })
                    );
                }
            }
        }
    }
}

// Use one module and one A10 receipt to isolate the cold-file and LLVM costs
// that change with granularity. This control persists its bundled input
// instead of the production graph's per-item facts.
fn grouped_build(
    executor: &ItemHandoff,
    text: &str,
) -> (PathBuf, ItemMetrics, Vec<PathBuf>, usize) {
    use laminaria_ir::llvm_ir_target::LoweredModule;
    let _claim = executor.lock().unwrap();
    let mut graph = lower_rust_graph_configured(&[source(text)], &BTreeMap::new(), TARGET).unwrap();
    let (_, module) = graph.units.pop().unwrap();
    let module = LoweredModule {
        exports: module.program.functions.keys().cloned().collect(),
        program: module.program,
        imports: module.imports,
    };
    let mut metrics = ItemMetrics::default();
    let body = executor
        .fact(
            "group",
            &serde_json::to_vec(&module).unwrap(),
            &mut metrics.facts,
        )
        .unwrap();
    let key = address(b"group-A10", &[&executor.llvm, &body]);
    let (object, emitted) = executor
        .action(key, false, &mut metrics, |metrics| {
            executor.codegen(module.emit_llvm_ir()?, metrics)
        })
        .unwrap();
    let link = address(b"group-A12", &[&executor.runtime.identity, &object]);
    let objects = vec![executor.blob_path(&object)];
    let (elf, _) = executor
        .action(link, true, &mut metrics, |metrics| {
            executor.runtime.link(&executor.backend, &objects, metrics)
        })
        .unwrap();
    (
        executor.blob_path(&elf),
        metrics,
        objects,
        usize::from(!emitted),
    )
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
