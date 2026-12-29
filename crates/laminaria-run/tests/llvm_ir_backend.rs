#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use laminaria_ir::invalidation::DirtyReason;
use laminaria_ir::monomorphization::{InstantiationKey, InstantiationRequest};
use laminaria_run::llvm_handoff::{
    BuildResult, LlvmHandoff, LlvmIrBackend, LlvmSource, LlvmSourceLanguage, PreparedInstantiation,
    RustUnit,
};

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = loop {
            let root = std::env::temp_dir().join(format!(
                "laminaria-llvm-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&root) {
                Ok(()) => break root,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("{error}"),
            }
        };
        Self { root }
    }

    fn install_tools(&self) {
        let bin = self.root.join("bin");
        fs::create_dir(&bin).unwrap();
        for tool in ["llvm-as", "opt", "llc", "clang", "ld.lld"] {
            let wrapper = bin.join(tool);
            // Only the native toolchain is available to the backend in this
            // directory. clang receives objects and invokes the wrapped lld.
            let script = format!(
                "#!/bin/sh\nprintf '%s\\n' '{tool}' >> \"$(dirname \"$0\")/../calls\"\nexec /usr/lib/llvm-14/bin/{tool} \"$@\"\n"
            );
            // Write in a child so parallel test processes cannot inherit the writable descriptor.
            assert!(Command::new("/bin/sh")
                .args([
                    "-ec",
                    r#"printf '%s' "$1" > "$2.tmp"; chmod 755 "$2.tmp"; mv "$2.tmp" "$2""#,
                    "install-wrapper"
                ])
                .arg(script)
                .arg(wrapper)
                .status()
                .unwrap()
                .success());
        }
    }

    fn backend(&self) -> LlvmIrBackend {
        LlvmIrBackend {
            llvm_bin: self.root.join("bin"),
            scratch: self.root.join("scratch"),
        }
    }

    fn cas(&self) -> PathBuf {
        self.root.join("cas")
    }

    fn handoff(&self) -> LlvmHandoff<LlvmIrBackend> {
        if !self.backend().llvm_bin.is_dir() {
            self.install_tools();
        }
        LlvmHandoff::new(self.backend(), self.cas())
    }

    fn assert_calls(&self, compiles: usize, links: usize) {
        let log = self.root.join("calls");
        let calls = fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(calls.lines().count(), compiles * 3 + links * 2, "{calls}");
        for (name, count) in [
            ("llvm-as", compiles),
            ("opt", compiles),
            ("llc", compiles),
            ("clang", links),
            ("ld.lld", links),
        ] {
            assert_eq!(
                calls.lines().filter(|line| *line == name).count(),
                count,
                "{calls}"
            );
        }
        fs::write(log, "").unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn source(
    language: LlvmSourceLanguage,
    text: &str,
    definition: &str,
    imports: BTreeMap<String, usize>,
) -> Vec<u8> {
    serde_json::to_vec(&LlvmSource {
        language,
        source: text.into(),
        definitions: vec![definition.into()],
        instantiation_imports: imports,
    })
    .unwrap()
}

fn rust(text: &str, definition: &str) -> Vec<u8> {
    source(LlvmSourceLanguage::Rust, text, definition, BTreeMap::new())
}

fn unit<'a>(
    name: &'a str,
    dependencies: &'a [&'a str],
    interface: &'a [u8],
    body: &'a [u8],
) -> RustUnit<'a> {
    RustUnit {
        name,
        dependencies,
        interface,
        body,
    }
}

fn exit_code(executable: &Path) -> i32 {
    Command::new(executable).status().unwrap().code().unwrap()
}

fn chain(
    handoff: &mut LlvmHandoff<LlvmIrBackend>,
    core_text: &str,
    changed_abi: bool,
) -> BuildResult {
    let core = rust(core_text, "base");
    let (arity, mid) = if changed_abi {
        (
            br#"{"base":2}"#.as_slice(),
            rust("fn middle(x: i32) -> i32 { base(x, 2) }", "middle"),
        )
    } else {
        (
            br#"{"base":1}"#.as_slice(),
            rust("fn middle(x: i32) -> i32 { base(x) }", "middle"),
        )
    };
    let app = rust(
        "fn main() -> i32 { let x = middle(5); if x != 0 { x.wrapping_mul(2) } else { 1 } }",
        "main",
    );
    handoff
        .build(&[
            unit("core", &[], arity, &core),
            unit("mid", &["core"], br#"{"middle":1}"#, &mid),
            unit("app", &["mid"], br#"{"main":0}"#, &app),
        ])
        .unwrap()
}

#[test]
fn llvm_ir_backend_incremental_native_chain_and_cas_eviction() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let first = chain(
        &mut handoff,
        "fn base(x: i32) -> i32 { x.wrapping_add(3) }",
        false,
    );
    assert_eq!(exit_code(&first.executable), 16);
    assert_eq!(first.rebuilt.len(), 3);
    fixture.assert_calls(3, 1);

    let body = chain(
        &mut handoff,
        "fn base(x: i32) -> i32 { x.wrapping_add(4) }",
        false,
    );
    assert_eq!(exit_code(&body.executable), 18);
    assert_eq!(body.rebuilt, vec![("core".into(), DirtyReason::BodyOnly)]);
    assert!(body.relinked);
    fixture.assert_calls(1, 1);

    let definitions = "fn base(x: i32, y: i32) -> i32 { x.wrapping_mul(y) }";
    let signature = chain(&mut handoff, definitions, true);
    assert_eq!(exit_code(&signature.executable), 20);
    assert_eq!(
        signature.rebuilt,
        ["core", "mid", "app"].map(|name| (name.into(), DirtyReason::InterfaceChanged))
    );
    fixture.assert_calls(3, 1);

    let live = handoff.live_cas_entries();
    let before = fs::read_dir(fixture.root.join("cas"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.file_name().unwrap() != "handoff-state.v1.json")
        .collect::<std::collections::BTreeSet<_>>();
    let removed = handoff.evict_stale_cas().unwrap();
    assert_eq!(
        removed,
        before.difference(&live).cloned().collect::<Vec<_>>()
    );
    assert!(removed.contains(&first.executable));
    assert!(removed.contains(&body.executable));
    assert!(removed.iter().all(|path| !path.exists()));
    assert!(live.iter().all(|path| path.is_file()));
    let clean = chain(&mut handoff, definitions, true);
    assert!(clean.rebuilt.is_empty());
    assert!(!clean.relinked);
    assert_eq!(clean.executable, signature.executable);
    assert_eq!(exit_code(&clean.executable), 20);
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_one_instantiation_for_two_callers() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let key = InstantiationKey {
        declaration_id: "increment".into(),
        type_arguments: vec!["i32".into()],
        const_generic_values: vec![],
        abi_target: "linux-native".into(),
        enabled_features: vec![],
    };
    let instance = rust(
        "fn increment_i32(x: i32) -> i32 { x.wrapping_add(1) }",
        "increment_i32",
    );
    let caller = |name| {
        source(
            LlvmSourceLanguage::Rust,
            &format!("fn {name}(x: i32) -> i32 {{ increment_i32(x) }}"),
            name,
            [("increment_i32".into(), 1)].into(),
        )
    };
    let left = caller("left");
    let right = caller("right");
    let app = rust(
        "fn main() -> i32 { left(10).wrapping_add(right(20)) }",
        "main",
    );
    let units = [
        unit("left", &[], br#"{"left":1}"#, &left),
        unit("right", &[], br#"{"right":1}"#, &right),
        unit("app", &["left", "right"], br#"{"main":0}"#, &app),
    ];
    let requests = ["left", "right"].map(|name| InstantiationRequest {
        key: key.clone(),
        requesting_declaration: name.into(),
    });
    let definitions = [PreparedInstantiation {
        key: &key,
        body: &instance,
    }];
    let result = handoff
        .build_with_instantiations(&units, &requests, &definitions)
        .unwrap();
    assert_eq!(exit_code(&result.executable), 32);
    assert_eq!(result.llvm_invocations, 1);
    assert_eq!(result.instantiations.len(), 1);
    let artifacts = &result.instantiations[&key];
    assert!(fs::read(&artifacts.bitcode)
        .unwrap()
        .starts_with(b"BC\xc0\xde"));
    assert!(fs::read(&artifacts.object).unwrap().starts_with(b"\x7fELF"));
    // Three source units and exactly one additional instance action.
    fixture.assert_calls(4, 1);
    let reused = handoff
        .build_with_instantiations(&units, &requests, &definitions)
        .unwrap();
    assert_eq!(reused.llvm_invocations, 0);
    assert!(!reused.relinked);
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_links_rust_and_nim() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let nim = source(
        LlvmSourceLanguage::Nim,
        "proc twice(x: int32): int32 =\n  base(x) *% 2\n",
        "twice",
        BTreeMap::new(),
    );
    let base = rust("fn base(x: i32) -> i32 { x.wrapping_add(1) }", "base");
    let app = rust("fn main() -> i32 { twice(20) }", "main");
    let result = handoff
        .build(&[
            unit("base", &[], br#"{"base":1}"#, &base),
            unit("nim", &["base"], br#"{"twice":1}"#, &nim),
            unit("app", &["nim"], br#"{"main":0}"#, &app),
        ])
        .unwrap();
    assert_eq!(exit_code(&result.executable), 42);
    fixture.assert_calls(3, 1);
}

#[test]
fn llvm_ir_backend_preserves_user_libc_names_at_o2() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let provider = serde_json::to_vec(&LlvmSource {
        language: LlvmSourceLanguage::Rust,
        source: "
            fn abs(x: i32) -> i32 { x.wrapping_add(3) }
            fn isdigit(x: i32) -> i32 { x.wrapping_add(3) }
            fn ffs(x: i32) -> i32 { x.wrapping_add(3) }
            fn toascii(x: i32) -> i32 { x.wrapping_add(300) }
            fn local_abs() -> i32 { abs(5) }
        "
        .into(),
        definitions: ["abs", "isdigit", "ffs", "toascii", "local_abs"]
            .map(String::from)
            .into(),
        instantiation_imports: BTreeMap::new(),
    })
    .unwrap();
    let app = rust(
        "fn main() -> i32 {
            if abs(5).wrapping_sub(8) != 0 { 1 }
            else { if isdigit(5).wrapping_sub(8) != 0 { 2 }
            else { if ffs(5).wrapping_sub(8) != 0 { 3 }
            else { if toascii(5).wrapping_sub(305) != 0 { 4 }
            else { local_abs() } } } }
        }",
        "main",
    );
    let result = handoff
        .build(&[
            unit(
                "provider",
                &[],
                br#"{"abs":1,"isdigit":1,"ffs":1,"toascii":1,"local_abs":0}"#,
                &provider,
            ),
            unit("app", &["provider"], br#"{"main":0}"#, &app),
        ])
        .unwrap();
    assert_eq!(exit_code(&result.executable), 8);
    fixture.assert_calls(2, 1);
}

#[test]
fn llvm_ir_backend_keeps_downstream_objects_when_internal_instance_changes() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let key = instance_key();
    let request = [InstantiationRequest {
        key: key.clone(),
        requesting_declaration: "lib_value".into(),
    }];
    let mid = rust("fn mid_value() -> i32 { lib_value() }", "mid_value");
    let app = rust("fn main() -> i32 { mid_value() }", "main");
    let mut build = |lib: &[u8], instance: Option<&[u8]>| {
        let units = [
            unit("lib", &[], br#"{"lib_value":0}"#, lib),
            unit("mid", &["lib"], br#"{"mid_value":0}"#, &mid),
            unit("app", &["mid"], br#"{"main":0}"#, &app),
        ];
        match instance {
            Some(body) => handoff.build_with_instantiations(
                &units,
                &request,
                &[PreparedInstantiation { key: &key, body }],
            ),
            None => handoff.build_with_instantiations(&units, &[], &[]),
        }
        .unwrap()
    };

    let initial = rust("fn lib_value() -> i32 { 3 }", "lib_value");
    let result = build(&initial, None);
    assert_eq!(exit_code(&result.executable), 3);
    fixture.assert_calls(3, 1);

    for (lib_source, arity, instance_source, expected_exit) in [
        (
            "fn lib_value() -> i32 { instance(5) }",
            1,
            Some("fn instance(x: i32) -> i32 { x }"),
            5,
        ),
        (
            "fn lib_value() -> i32 { instance(5, 17) }",
            2,
            Some("fn instance(x: i32, y: i32) -> i32 { y }"),
            17,
        ),
        ("fn lib_value() -> i32 { 23 }", 0, None, 23),
    ] {
        let imports = instance_source
            .map(|_| [("instance".into(), arity)].into())
            .unwrap_or_default();
        let lib = source(LlvmSourceLanguage::Rust, lib_source, "lib_value", imports);
        let instance = instance_source.map(|text| rust(text, "instance"));
        let result = build(&lib, instance.as_deref());
        let instance_compiles = usize::from(instance.is_some());
        assert_eq!(result.rebuilt, [("lib".into(), DirtyReason::BodyOnly)]);
        assert_eq!(result.llvm_invocations, instance_compiles);
        assert!(result.relinked);
        assert_eq!(exit_code(&result.executable), expected_exit);
        fixture.assert_calls(1 + instance_compiles, 1);
    }
}

#[test]
fn llvm_ir_backend_rejects_stale_instance_caller_signature() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let key = instance_key();
    let request = [InstantiationRequest {
        key: key.clone(),
        requesting_declaration: "main".into(),
    }];
    let build = |handoff: &mut LlvmHandoff<LlvmIrBackend>, arity, call, instance: &[u8]| {
        let app = source(
            LlvmSourceLanguage::Rust,
            call,
            "main",
            [("instance".into(), arity)].into(),
        );
        handoff.build_with_instantiations(
            &[unit("app", &[], br#"{"main":0}"#, &app)],
            &request,
            &[PreparedInstantiation {
                key: &key,
                body: instance,
            }],
        )
    };
    let old = rust("fn instance(x: i32) -> i32 { x }", "instance");
    let new = rust("fn instance(x: i32, y: i32) -> i32 { y }", "instance");
    let call = "fn main() -> i32 { instance(5) }";
    let first = build(&mut handoff, 1, call, &old).unwrap();
    assert_eq!(exit_code(&first.executable), 5);
    fixture.assert_calls(2, 1);

    let error = build(&mut handoff, 1, call, &new).unwrap_err();
    assert!(error
        .to_string()
        .contains("signature mismatch for instance"));
    fixture.assert_calls(0, 0);
    let clean = Fixture::new();
    let error = build(&mut clean.handoff(), 1, call, &new).unwrap_err();
    assert!(error
        .to_string()
        .contains("signature mismatch for instance"));
    clean.assert_calls(0, 0);

    let updated = build(
        &mut handoff,
        2,
        "fn main() -> i32 { instance(5, 17) }",
        &new,
    )
    .unwrap();
    assert_eq!(updated.rebuilt, [("app".into(), DirtyReason::BodyOnly)]);
    assert_eq!(updated.llvm_invocations, 1);
    assert_eq!(exit_code(&updated.executable), 17);
    fixture.assert_calls(2, 1);
}

#[test]
fn llvm_ir_backend_rejects_stale_instance_upstream_signature() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let key = instance_key();
    let requests = [InstantiationRequest {
        key: key.clone(),
        requesting_declaration: "main".into(),
    }];
    let app = source(
        LlvmSourceLanguage::Rust,
        "fn main() -> i32 { instance(5) }",
        "main",
        [("instance".into(), 1)].into(),
    );
    let build = |handoff: &mut LlvmHandoff<LlvmIrBackend>, api: &[u8], base, arity, instance| {
        let base = rust(base, "base");
        let instance = source(
            LlvmSourceLanguage::Rust,
            instance,
            "instance",
            [("base".into(), arity)].into(),
        );
        handoff.build_with_instantiations(
            &[
                unit("base", &[], api, &base),
                unit("app", &[], br#"{"main":0}"#, &app),
            ],
            &requests,
            &[PreparedInstantiation {
                key: &key,
                body: &instance,
            }],
        )
    };
    let call = "fn instance(x: i32) -> i32 { base(x) }";
    let first = build(
        &mut handoff,
        br#"{"base":1}"#,
        "fn base(x: i32) -> i32 { x }",
        1,
        call,
    )
    .unwrap();
    assert_eq!(exit_code(&first.executable), 5);
    fixture.assert_calls(3, 1);

    let body = build(
        &mut handoff,
        br#"{"base":1}"#,
        "fn base(x: i32) -> i32 { x.wrapping_add(1) }",
        1,
        call,
    )
    .unwrap();
    assert_eq!(body.rebuilt, [("base".into(), DirtyReason::BodyOnly)]);
    assert_eq!(body.llvm_invocations, 0);
    assert!(body.relinked);
    assert_eq!(exit_code(&body.executable), 6);
    fixture.assert_calls(1, 1);

    let new = "fn base(x: i32, y: i32) -> i32 { y }";
    let error = build(&mut handoff, br#"{"base":2}"#, new, 1, call).unwrap_err();
    assert!(error.to_string().contains("signature mismatch for base"));
    fixture.assert_calls(0, 0);
    let clean = Fixture::new();
    let error = build(&mut clean.handoff(), br#"{"base":2}"#, new, 1, call).unwrap_err();
    assert!(error.to_string().contains("signature mismatch for base"));
    clean.assert_calls(0, 0);

    let updated = build(
        &mut handoff,
        br#"{"base":2}"#,
        new,
        2,
        "fn instance(x: i32) -> i32 { base(x, 19) }",
    )
    .unwrap();
    assert_eq!(
        updated.rebuilt,
        [("base".into(), DirtyReason::InterfaceChanged)]
    );
    assert_eq!(updated.llvm_invocations, 1);
    assert_eq!(exit_code(&updated.executable), 19);
    fixture.assert_calls(2, 1);
}

fn instance_key() -> InstantiationKey {
    InstantiationKey {
        declaration_id: "instance".into(),
        type_arguments: vec!["i32".into()],
        const_generic_values: vec![],
        abi_target: "linux-native".into(),
        enabled_features: vec![],
    }
}

#[test]
fn llvm_ir_backend_publishes_same_executable_concurrently() {
    let fixture = Fixture::new();
    let first = fixture.handoff();
    let second = LlvmHandoff::new(
        LlvmIrBackend {
            llvm_bin: fixture.root.join("bin"),
            scratch: fixture.root.join("scratch"),
        },
        fixture.root.join("cas"),
    );
    let start = std::sync::Barrier::new(2);
    let build = |mut handoff: LlvmHandoff<LlvmIrBackend>| {
        let app = rust("fn main() -> i32 { 23 }", "main");
        start.wait();
        let linked = handoff
            .build(&[unit("app", &[], br#"{"main":0}"#, &app)])
            .unwrap();
        assert_eq!(exit_code(&linked.executable), 23);
        linked.executable
    };
    std::thread::scope(|scope| {
        let thread = scope.spawn(|| build(first));
        let path = build(second);
        assert_eq!(thread.join().unwrap(), path);
    });
    assert!(fs::read_dir(fixture.root.join("cas"))
        .unwrap()
        .all(|entry| entry.unwrap().file_type().unwrap().is_file()));
}

#[test]
fn llvm_ir_backend_reuses_and_evicts_across_sessions() {
    let fixture = Fixture::new();
    let key = InstantiationKey {
        declaration_id: "instance".into(),
        type_arguments: vec!["i32".into()],
        const_generic_values: vec![],
        abi_target: "linux-native".into(),
        enabled_features: vec![],
    };
    let build = |handoff: &mut LlvmHandoff<LlvmIrBackend>, offset, instance_offset| {
        let core = rust(
            &format!("fn base(x: i32) -> i32 {{ x.wrapping_add({offset}) }}"),
            "base",
        );
        let mid = rust("fn middle(x: i32) -> i32 { base(x) }", "middle");
        let app = source(
            LlvmSourceLanguage::Rust,
            "fn main() -> i32 { instance(middle(5)) }",
            "main",
            [("instance".into(), 1)].into(),
        );
        let instance = rust(
            &format!("fn instance(x: i32) -> i32 {{ x.wrapping_add({instance_offset}) }}"),
            "instance",
        );
        handoff
            .build_with_instantiations(
                &[
                    unit("core", &[], br#"{"base":1}"#, &core),
                    unit("mid", &["core"], br#"{"middle":1}"#, &mid),
                    unit("app", &["mid"], br#"{"main":0}"#, &app),
                ],
                &[InstantiationRequest {
                    key: key.clone(),
                    requesting_declaration: "app".into(),
                }],
                &[PreparedInstantiation {
                    key: &key,
                    body: &instance,
                }],
            )
            .unwrap()
    };
    let mut first = fixture.handoff();
    // Leave an older A7 version in the ledger before the baseline graph.
    let prior = build(&mut first, 3, 1);
    let baseline = build(&mut first, 3, 2);
    let baseline_live = first.live_cas_entries();
    assert_eq!(exit_code(&baseline.executable), 10);
    fixture.assert_calls(5, 2);
    drop(first);

    let mut second = fixture.handoff();
    let stable = build(&mut second, 3, 2);
    assert!(stable.rebuilt.is_empty());
    assert_eq!(stable.llvm_invocations, 0);
    assert!(!stable.relinked);
    assert_eq!(exit_code(&stable.executable), 10);
    fixture.assert_calls(0, 0);

    let edited = build(&mut second, 4, 2);
    assert_eq!(edited.rebuilt, [("core".into(), DirtyReason::BodyOnly)]);
    assert_eq!(edited.llvm_invocations, 0);
    assert!(edited.relinked);
    assert_eq!(exit_code(&edited.executable), 11);
    fixture.assert_calls(1, 1);

    let live = second.live_cas_entries();
    let older = &prior.instantiations[&key];
    let expected = baseline_live
        .difference(&live)
        .cloned()
        .chain([
            prior.executable,
            older.bitcode.clone(),
            older.object.clone(),
        ])
        .collect::<std::collections::BTreeSet<_>>();
    let removed = second.evict_stale_cas().unwrap();
    assert_eq!(removed, expected.into_iter().collect::<Vec<_>>());
    assert!(removed.iter().all(|path| !path.exists()));
    assert!(live.iter().all(|path| path.is_file()));
    assert!(fixture.cas().join("handoff-state.v1.json").is_file());
    drop(second);

    let stable = build(&mut fixture.handoff(), 4, 2);
    assert!(stable.rebuilt.is_empty());
    assert_eq!(stable.llvm_invocations, 0);
    assert!(!stable.relinked);
    assert_eq!(exit_code(&stable.executable), 11);
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_repairs_corruption_across_sessions() {
    let fixture = Fixture::new();
    let app = source(
        LlvmSourceLanguage::Rust,
        "fn main() -> i32 { value() }",
        "main",
        [("value".into(), 0)].into(),
    );
    let body = rust("fn value() -> i32 { 27 }", "value");
    let key = InstantiationKey {
        declaration_id: "value".into(),
        type_arguments: vec![],
        const_generic_values: vec![],
        abi_target: "linux-native".into(),
        enabled_features: vec![],
    };
    let build = |handoff: &mut LlvmHandoff<LlvmIrBackend>| {
        handoff
            .build_with_instantiations(
                &[unit("app", &[], br#"{"main":0}"#, &app)],
                &[InstantiationRequest {
                    key: key.clone(),
                    requesting_declaration: "app".into(),
                }],
                &[PreparedInstantiation {
                    key: &key,
                    body: &body,
                }],
            )
            .unwrap()
    };
    let mut handoff = fixture.handoff();
    let initial = build(&mut handoff);
    assert_eq!(exit_code(&initial.executable), 27);
    let instance = &initial.instantiations[&key];
    let object = handoff
        .live_cas_entries()
        .into_iter()
        .find(|path| {
            *path != initial.executable && *path != instance.bitcode && *path != instance.object
        })
        .unwrap();
    drop(handoff);
    fixture.assert_calls(2, 1);

    for (path, bytes, units, instances, links) in [
        (&object, b"".as_slice(), 1, 0, 1),
        (&instance.object, b"invalid object", 0, 1, 1),
        (&instance.bitcode, b"invalid bitcode", 0, 1, 0),
        (&initial.executable, b"invalid executable", 0, 0, 1),
    ] {
        fs::write(path, bytes).unwrap();
        let repaired = build(&mut fixture.handoff());
        assert_eq!(repaired.rebuilt.len(), units);
        if units != 0 {
            assert_eq!(
                repaired.rebuilt,
                [("app".into(), DirtyReason::ArtifactMissing)]
            );
        }
        assert_eq!(repaired.llvm_invocations, instances);
        assert_eq!(repaired.relinked, links != 0);
        assert_eq!(repaired.executable, initial.executable);
        assert_ne!(fs::read(path).unwrap(), bytes);
        assert_eq!(exit_code(&repaired.executable), 27);
        fixture.assert_calls(units + instances, links);
    }

    let state = fixture.cas().join("handoff-state.v1.json");
    let mut future: serde_json::Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    future["payload"]["version"] = 3.into();
    refresh_state_checksum(&mut future);
    for bytes in [b"{".to_vec(), serde_json::to_vec(&future).unwrap()] {
        fs::write(&state, bytes).unwrap();
        let rebuilt = build(&mut fixture.handoff());
        assert_eq!(rebuilt.rebuilt, [("app".into(), DirtyReason::NewUnit)]);
        assert!(rebuilt.relinked);
        assert_eq!(exit_code(&rebuilt.executable), 27);
        fixture.assert_calls(2, 1);
        let stable = build(&mut fixture.handoff());
        assert!(stable.rebuilt.is_empty());
        assert!(!stable.relinked);
        fixture.assert_calls(0, 0);
    }
}

fn refresh_state_checksum(state: &mut serde_json::Value) {
    use sha2::{Digest, Sha256};

    let checksum: [u8; 32] = Sha256::digest(serde_json::to_vec(&state["payload"]).unwrap()).into();
    state["checksum"] = serde_json::to_value(checksum).unwrap();
}

fn assert_no_orphan_blobs(fixture: &Fixture, handoff: &LlvmHandoff<LlvmIrBackend>) {
    let blobs = fs::read_dir(fixture.cas())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.file_name().unwrap() != "handoff-state.v1.json")
        .collect();
    assert_eq!(handoff.live_cas_entries(), blobs);
}

#[test]
fn llvm_ir_backend_evicts_failed_link_artifacts_across_sessions() {
    let fixture = Fixture::new();
    let app = rust("fn main() -> i32 { 1 }", "main");
    let good = unit("app", &[], br#"{"main":0}"#, &app);
    let mut first = fixture.handoff();
    let prior = first.build(&[good]).unwrap();

    let orphan = rust("fn orphan() -> i32 { 23 }", "orphan");
    let instance = rust("fn instance() -> i32 { 33 }", "instance");
    let key = InstantiationKey {
        declaration_id: "instance".into(),
        type_arguments: vec![],
        const_generic_values: vec![],
        abi_target: "linux-native".into(),
        enabled_features: vec![],
    };
    let live = first.live_cas_entries();
    let error = first
        .build_with_instantiations(
            &[unit("bad", &[], br#"{"orphan":0}"#, &orphan)],
            &[InstantiationRequest {
                key: key.clone(),
                requesting_declaration: "bad".into(),
            }],
            &[PreparedInstantiation {
                key: &key,
                body: &instance,
            }],
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("undefined symbol: main"),
        "{error}"
    );
    assert_eq!(first.live_cas_entries(), live);
    assert_eq!(exit_code(&prior.executable), 1);
    fixture.assert_calls(3, 2);
    drop(first);

    let mut resumed = fixture.handoff();
    let stable = resumed
        .build(&[unit("app", &[], br#"{"main":0}"#, &app)])
        .unwrap();
    assert_eq!(stable.executable, prior.executable);
    assert!(stable.rebuilt.is_empty());
    assert!(!stable.relinked);
    fixture.assert_calls(0, 0);
    assert_eq!(resumed.evict_stale_cas().unwrap().len(), 3);
    assert_no_orphan_blobs(&fixture, &resumed);
    assert_eq!(exit_code(&prior.executable), 1);
}

#[test]
fn llvm_ir_backend_rejects_inconsistent_persistent_link_records() {
    let fixture = Fixture::new();
    let build = |handoff: &mut LlvmHandoff<LlvmIrBackend>, code| {
        let app = rust(&format!("fn main() -> i32 {{ {code} }}"), "main");
        handoff
            .build(&[unit("app", &[], br#"{"main":0}"#, &app)])
            .unwrap()
    };
    let mut first = fixture.handoff();
    let old = build(&mut first, 1);
    let current = build(&mut first, 2);
    drop(first);
    assert_eq!(exit_code(&old.executable), 1);
    assert_eq!(exit_code(&current.executable), 2);
    fixture.assert_calls(2, 2);

    let path = fixture.cas().join("handoff-state.v1.json");
    let original: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for refresh in [false, true] {
        let mut wrong = original.clone();
        wrong["payload"]["linked"][1] = serde_json::to_value(&old.executable).unwrap();
        if refresh {
            refresh_state_checksum(&mut wrong);
        }
        fs::write(&path, serde_json::to_vec(&wrong).unwrap()).unwrap();
        let rebuilt = build(&mut fixture.handoff(), 2);
        assert_eq!(rebuilt.rebuilt.len(), 1);
        assert!(rebuilt.relinked);
        assert_eq!(exit_code(&rebuilt.executable), 2);
        fixture.assert_calls(1, 1);
    }
}

#[test]
fn llvm_ir_backend_invalidates_changed_toolchain_fingerprint() {
    let fixture = Fixture::new();
    let app = rust("fn main() -> i32 { 17 }", "main");
    let build = |mut handoff: LlvmHandoff<LlvmIrBackend>| {
        handoff
            .build(&[unit("app", &[], br#"{"main":0}"#, &app)])
            .unwrap()
    };
    let first = build(fixture.handoff());
    assert_eq!(exit_code(&first.executable), 17);
    fixture.assert_calls(1, 1);

    let mut backend = fixture.backend();
    let original_bin = backend.llvm_bin.clone();
    backend.llvm_bin = fixture.root.join("other-bin");
    std::os::unix::fs::symlink(original_bin, &backend.llvm_bin).unwrap();
    let rebuilt = build(LlvmHandoff::new(backend.clone(), fixture.cas()));
    assert_eq!(rebuilt.rebuilt.len(), 1);
    assert!(rebuilt.relinked);
    assert_eq!(exit_code(&rebuilt.executable), 17);
    fixture.assert_calls(1, 1);

    let stable = build(LlvmHandoff::new(backend, fixture.cas()));
    assert!(stable.rebuilt.is_empty());
    assert_eq!(stable.llvm_invocations, 0);
    assert!(!stable.relinked);
    assert_eq!(exit_code(&stable.executable), 17);
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_repairs_executable_permissions() {
    let fixture = Fixture::new();
    let app = rust("fn main() -> i32 { 19 }", "main");
    let build = || {
        fixture
            .handoff()
            .build(&[unit("app", &[], br#"{"main":0}"#, &app)])
            .unwrap()
    };
    let first = build();
    fs::set_permissions(&first.executable, fs::Permissions::from_mode(0o644)).unwrap();
    fixture.assert_calls(1, 1);

    let repaired = build();
    assert_eq!(repaired.executable, first.executable);
    assert!(repaired.rebuilt.is_empty());
    assert!(repaired.relinked);
    assert_eq!(exit_code(&repaired.executable), 19);
    fixture.assert_calls(0, 1);
}

#[test]
fn compiler_work_plan_links_rust_and_nim_and_reuses_llvm_cas() {
    use laminaria_plan::{llvm_link_planning_input, validate, ExecutionPlan};
    use laminaria_run::compiler_work_executor::{
        llvm_compile_unit_action, run_compiler_work_plan, ArtifactStore,
    };

    let fixture = Fixture::new();
    fixture.install_tools();
    let action = |name: &str, dependencies: &[&str], language, text: &str| {
        llvm_compile_unit_action(
            name,
            dependencies,
            &[(name.into(), 0)].into(),
            &LlvmSource {
                language,
                source: text.into(),
                definitions: vec![name.into()],
                instantiation_imports: BTreeMap::new(),
            },
        )
    };
    let plan_for = |actions| {
        let input = llvm_link_planning_input(actions, "executable");
        // Exercise the executor with a validated planner-shaped fixture, with no
        // requirement to build a planner executable in this test.
        let plan = ExecutionPlan {
            schema_version: input.schema_version.clone(),
            produced_by: laminaria_plan::types::PRODUCED_BY.into(),
            producer_version: "test".into(),
            plan_id: "llvm-cross-language".into(),
            ordered_actions: input
                .actions
                .iter()
                .map(|action| action.id.clone())
                .collect(),
            actions: input
                .actions
                .iter()
                .map(|action| (action.id.clone(), action.clone()))
                .collect(),
            physical_work: BTreeMap::new(),
        };
        validate(&plan, &input).unwrap();

        plan
    };
    let plan = plan_for(vec![
        action(
            "base",
            &[],
            LlvmSourceLanguage::Rust,
            "fn base() -> i32 { 6 }",
        ),
        action(
            "twice",
            &[],
            LlvmSourceLanguage::Nim,
            "proc twice(): int32 =
  8
",
        ),
        action(
            "main",
            &["base", "twice"],
            LlvmSourceLanguage::Rust,
            "fn main() -> i32 { base().wrapping_mul(twice()) }",
        ),
    ]);

    for (compiles, links) in [(3, 1), (0, 0)] {
        let mut store = ArtifactStore::with_llvm(fixture.backend(), fixture.cas());
        run_compiler_work_plan(&plan, &mut store, 2.try_into().unwrap()).unwrap();
        let output = store.llvm_executable("executable").unwrap();
        assert_eq!(output.rebuilt.len(), compiles);
        assert_eq!(output.relinked, links != 0);
        assert_eq!(exit_code(&output.executable), 48);
        fixture.assert_calls(compiles, links);
    }

    let failed = plan_for(vec![action(
        "orphan",
        &[],
        LlvmSourceLanguage::Rust,
        "fn orphan() -> i32 { 29 }",
    )]);
    let mut store = ArtifactStore::with_llvm(fixture.backend(), fixture.cas());
    let error = run_compiler_work_plan(&failed, &mut store, 2.try_into().unwrap()).unwrap_err();
    assert!(
        error.to_string().contains("undefined symbol: main"),
        "{error}"
    );
    fixture.assert_calls(1, 1);
    let mut store = ArtifactStore::with_llvm(fixture.backend(), fixture.cas());
    run_compiler_work_plan(&plan, &mut store, 2.try_into().unwrap()).unwrap();
    let stable = store.llvm_executable("executable").unwrap();
    assert_eq!(exit_code(&stable.executable), 48);
    fixture.assert_calls(0, 0);
    drop(store);
    let mut resumed = fixture.handoff();
    assert_eq!(resumed.evict_stale_cas().unwrap().len(), 1);
    assert_no_orphan_blobs(&fixture, &resumed);
}
