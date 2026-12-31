#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use laminaria_ir::invalidation::DirtyReason;
use laminaria_ir::monomorphization::{InstantiationKey, InstantiationRequest};
use laminaria_ir::types::PublicInterface;
use laminaria_run::llvm_handoff::{
    BuildResult, LlvmHandoff, LlvmIrBackend, LlvmSource, LlvmSourceLanguage, PreparedInstantiation,
    PreparedRustUnit, RustUnit, RustWorkspaceFeatures,
};

struct Fixture {
    root: PathBuf,
}

#[path = "llvm_ir_backend/typed.rs"]
mod typed;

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
                "#!/bin/sh\ncase \"${{1:-}}\" in --print-file-name=*) ;; *) printf '%s\\n' '{tool}' >> \"$(dirname \"$0\")/../calls\" ;; esac\nexec /usr/lib/llvm-14/bin/{tool} \"$@\"\n"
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
        instantiation_imports: PublicInterface::legacy_i32(&imports),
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
        ["core", "mid"].map(|name| (name.into(), DirtyReason::InterfaceChanged))
    );
    fixture.assert_calls(2, 1);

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
        instantiation_imports: PublicInterface::default(),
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

fn llvm_test_plan(actions: Vec<laminaria_plan::types::Action>) -> laminaria_plan::ExecutionPlan {
    use laminaria_plan::{llvm_link_planning_input, validate, ExecutionPlan};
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
}

#[test]
fn compiler_work_plan_links_rust_and_nim_and_reuses_llvm_cas() {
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
                instantiation_imports: PublicInterface::default(),
            },
        )
    };
    let plan = llvm_test_plan(vec![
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

    let failed = llvm_test_plan(vec![action(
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

const TYPED_CORE: &str = "
    pub struct Range { pub start: i64, pub end: i64 }
    pub fn range() -> Range { Range { end: 4294967337, start: 0 } }
    pub fn span(r: Range) -> i64 {
        if r.start != 0 { return 0; }
        offset(r.end)
    }
    fn offset(n: i64) -> i64 { n }
    pub fn note() {}
    pub fn gate(flag: bool, _note: ()) -> bool { flag }
";

const TYPED_MID: &str = "
    pub fn make() -> Range { range() }
    pub fn length(r: Range) -> i64 {
        if r.end == 0 { return 0; }
        span(r)
    }
    pub fn ping() -> () { note() }
    pub fn pass(flag: bool, token: ()) -> bool { gate(flag, token) }
";

const TYPED_APP: &str = "
    fn main() -> i32 {
        let range = make();
        if pass(false, ping()) { return 99; }
        if pass(true, ()) { ping(); } else { return 98; }
        let span = length(range);
        if span.wrapping_sub(4294967337) == 0 { 41 }
        else if span.wrapping_sub(4294967338) == 0 { 42 }
        else if span.wrapping_sub(4294967339) == 0 { 43 }
        else { 97 }
    }
";

fn typed_chain(core: &str, app: &str) -> [PreparedRustUnit; 3] {
    let core = PreparedRustUnit::new("core", core, &[]).unwrap();
    let mid = PreparedRustUnit::new("mid", TYPED_MID, &[("core", core.interface())]).unwrap();
    let app = PreparedRustUnit::new("app", app, &[("mid", mid.interface())]).unwrap();
    [core, mid, app]
}

fn build_typed_chain(
    handoff: &mut LlvmHandoff<LlvmIrBackend>,
    [core, mid, app]: &[PreparedRustUnit; 3],
) -> BuildResult {
    handoff
        .build(&[
            core.as_unit(&[]),
            mid.as_unit(&["core"]),
            app.as_unit(&["mid"]),
        ])
        .unwrap()
}

#[test]
fn llvm_ir_backend_builds_source_derived_typed_units() {
    use laminaria_ir::interpreter::{eval_typed_function, Value};
    use laminaria_ir::rust_frontend::lower_rust_unit;
    use laminaria_run::compiler_work_executor::{
        llvm_compile_prepared_rust_unit_action, run_compiler_work_plan, ArtifactStore,
    };

    let fixture = Fixture::new();
    fixture.install_tools();
    let chain = typed_chain(TYPED_CORE, TYPED_APP);
    assert_eq!(
        chain[0]
            .interface()
            .functions
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["core::gate", "core::note", "core::range", "core::span"]
    );
    assert_eq!(chain[1].interface().layouts, chain[0].interface().layouts);
    assert!(chain[2].interface().functions.is_empty());
    let plan = llvm_test_plan(vec![
        llvm_compile_prepared_rust_unit_action(&[], &chain[0]),
        llvm_compile_prepared_rust_unit_action(&["core"], &chain[1]),
        llvm_compile_prepared_rust_unit_action(&["mid"], &chain[2]),
    ]);
    let mut store = ArtifactStore::with_llvm(fixture.backend(), fixture.cas());
    run_compiler_work_plan(&plan, &mut store, 2.try_into().unwrap()).unwrap();
    let build = store.llvm_executable("executable").unwrap();
    assert_eq!(exit_code(&build.executable), 41);

    let core = lower_rust_unit(
        Path::new("core.rs"),
        TYPED_CORE,
        &PublicInterface::default(),
    )
    .unwrap();
    let range = eval_typed_function(&core.program, "range", &[])
        .unwrap()
        .value;
    let span = eval_typed_function(&core.program, "span", &[range]).unwrap();
    assert_eq!(span.value, Value::I64(4294967337));
    fixture.assert_calls(3, 1);

    // Ordinary Rust main has unit semantics internally and returns zero
    // across the process entry ABI, even after a false branch.
    let unit_main = typed_chain(
        TYPED_CORE,
        "
        fn main() {
            if pass(true, ping()) { ping() }
            if pass(false, ()) { ping(); }
            ping();
        }
    ",
    );
    let build = build_typed_chain(&mut fixture.handoff(), &unit_main);
    assert_eq!(exit_code(&build.executable), 0);
    fixture.assert_calls(1, 1);
}

#[test]
fn llvm_ir_backend_keeps_public_and_private_body_edits_local() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let original = typed_chain(TYPED_CORE, TYPED_APP);
    assert_eq!(
        exit_code(&build_typed_chain(&mut handoff, &original).executable),
        41
    );
    fixture.assert_calls(3, 1);

    let public_body = TYPED_CORE.replace("offset(r.end)", "offset(r.end).wrapping_add(1)");
    let private_body = public_body.replace(
        "fn offset(n: i64) -> i64 { n }",
        "fn offset(input: i64) -> i64 { input.wrapping_add(1) }",
    );
    for (core, expected) in [(public_body, 42), (private_body, 43)] {
        let updated = typed_chain(&core, TYPED_APP);
        assert_eq!(original[0].interface(), updated[0].interface());
        let build = build_typed_chain(&mut handoff, &updated);
        assert_eq!(build.rebuilt, [("core".into(), DirtyReason::BodyOnly)]);
        assert_eq!(exit_code(&build.executable), expected);
        fixture.assert_calls(1, 1);
    }
}

#[test]
fn llvm_ir_backend_propagates_struct_field_type_order_and_addition() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let original = typed_chain(TYPED_CORE, TYPED_APP);
    assert_eq!(
        exit_code(&build_typed_chain(&mut handoff, &original).executable),
        41
    );
    fixture.assert_calls(3, 1);

    let field_type = TYPED_CORE.replace("start: i64", "start: i32");
    let reordered = field_type.replace(
        "pub start: i32, pub end: i64",
        "pub end: i64, pub start: i32",
    );
    let added = reordered
        .replace(
            "pub end: i64, pub start: i32",
            "pub end: i64, pub start: i32, pub valid: bool",
        )
        .replace(
            "end: 4294967337, start: 0",
            "valid: true, end: 4294967337, start: 0",
        );
    let mut previous = original;
    for source in [&field_type, &reordered, &added] {
        let changed = typed_chain(source, TYPED_APP);
        assert_ne!(previous[0].interface(), changed[0].interface());
        assert_ne!(previous[1].interface(), changed[1].interface());
        assert_eq!(previous[2].interface(), changed[2].interface());
        let build = build_typed_chain(&mut handoff, &changed);
        assert_eq!(
            build.rebuilt,
            ["core", "mid", "app"].map(|name| (name.into(), DirtyReason::InterfaceChanged))
        );
        assert_eq!(exit_code(&build.executable), 41);
        fixture.assert_calls(3, 1);
        previous = changed;
    }
}

#[test]
fn llvm_ir_backend_rejects_same_arity_stale_unit_calls() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let core = PreparedRustUnit::new("core", "pub fn score(n: i32) -> i32 { n }", &[]).unwrap();
    let app = PreparedRustUnit::new(
        "app",
        "fn main() -> i32 { score(41i32) }",
        &[("core", core.interface())],
    )
    .unwrap();
    let build = handoff
        .build(&[core.as_unit(&[]), app.as_unit(&["core"])])
        .unwrap();
    assert_eq!(exit_code(&build.executable), 41);
    fixture.assert_calls(2, 1);

    for (provider, caller) in [
        (
            "pub fn score(n: i64) -> i32 { if n != 0 { 42 } else { 0 } }",
            "fn main() -> i32 { score(41i64) }",
        ),
        (
            "pub fn score(n: i32) -> i64 { if n != 0 { 42 } else { 0 } }",
            "fn main() -> i32 { if score(41).wrapping_sub(42) != 0 { 0 } else { 42 } }",
        ),
    ] {
        let changed = PreparedRustUnit::new("core", provider, &[]).unwrap();
        let units = [changed.as_unit(&[]), app.as_unit(&["core"])];
        let error = handoff.build(&units).unwrap_err();
        assert!(error.to_string().contains("expected"), "{error}");
        fixture.assert_calls(1, 0);
        let updated =
            PreparedRustUnit::new("app", caller, &[("core", changed.interface())]).unwrap();
        let build = handoff
            .build(&[changed.as_unit(&[]), updated.as_unit(&["core"])])
            .unwrap();
        assert!(build
            .rebuilt
            .contains(&("app".into(), DirtyReason::InterfaceChanged)));
        assert_eq!(exit_code(&build.executable), 42);
        fixture.assert_calls(2, 1);
    }
}

#[test]
fn llvm_ir_backend_checks_instance_types_and_referenced_layouts_before_codegen() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let key = instance_key();
    let requests = [InstantiationRequest {
        key: key.clone(),
        requesting_declaration: "main".into(),
    }];
    let build = |handoff: &mut LlvmHandoff<LlvmIrBackend>,
                 provider: &str,
                 caller: &str,
                 imports: &PublicInterface| {
        let instance = rust(provider, "instance");
        let app = serde_json::to_vec(&LlvmSource {
            language: LlvmSourceLanguage::Rust,
            source: caller.into(),
            definitions: vec!["main".into()],
            instantiation_imports: imports.clone(),
        })
        .unwrap();
        handoff.build_with_instantiations(
            &[unit("app", &[], br#"{"main":0}"#, &app)],
            &requests,
            &[PreparedInstantiation {
                key: &key,
                body: &instance,
            }],
        )
    };

    let original = "pub struct Range { pub start: i64, pub end: i64 }
        pub fn instance(r: Range) -> i32 { if r.start != 0 { 0 } else { 41 } }";
    let instance_interface = |source| {
        laminaria_ir::rust_frontend::lower_rust_unit(
            Path::new("instance.rs"),
            source,
            &PublicInterface::default(),
        )
        .unwrap()
        .interface
    };
    let original_api = instance_interface(original);
    let call = "fn main() -> i32 { instance(Range { end: 1, start: 0 }) }";
    let result = build(&mut handoff, original, call, &original_api).unwrap();
    assert_eq!(exit_code(&result.executable), 41);
    fixture.assert_calls(2, 1);

    let layout = original.replace(
        "pub start: i64, pub end: i64",
        "pub end: i64, pub start: i32",
    );
    for (changed, updated_call) in [
        (layout.as_str(), call),
        (
            "pub fn instance(r: i64) -> i32 { if r != 0 { 41 } else { 0 } }",
            "fn main() -> i32 { instance(1i64) }",
        ),
        (
            "pub struct Range { pub start: i64, pub end: i64 }
          pub fn instance(r: Range) -> bool { r.end != 0 }",
            "fn main() -> i32 { if instance(Range { start: 0, end: 1 }) { 41 } else { 0 } }",
        ),
    ] {
        let error = build(&mut handoff, changed, call, &original_api).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("signature mismatch for instance"),
            "{error}"
        );
        fixture.assert_calls(0, 0);
        let updated_api = instance_interface(changed);
        let result = build(&mut handoff, changed, updated_call, &updated_api).unwrap();
        assert_eq!(exit_code(&result.executable), 41);
        fixture.assert_calls(2, 1);
    }
}

#[test]
fn llvm_ir_backend_resolves_names_and_distinguishes_same_named_structs() {
    for (extra_field, extra_value) in [("", ""), (", pub wide: i64", ", wide: 4294967296")] {
        let fixture = Fixture::new();
        let mut handoff = fixture.handoff();
        let a = PreparedRustUnit::new(
            "unit_a",
            "pub struct Config { pub value: i32 }
             pub fn make() -> Config { Config { value: 20 } }
             pub fn take_a(input: Config) -> i32 { input.value }",
            &[],
        )
        .unwrap();
        let b = PreparedRustUnit::new(
            "unit_b",
            &format!(
                "pub struct Config {{ pub value: i32{extra_field} }}
             pub fn make() -> Config {{ Config {{ value: 21{extra_value} }} }}
             pub fn take_b(input: Config) -> i32 {{ input.value }}"
            ),
            &[],
        )
        .unwrap();
        let imports = [("unit_a", a.interface()), ("unit_b", b.interface())];
        let app = PreparedRustUnit::new(
            "app",
            &format!(
                "use unit_a::Config;
             use unit_a::make;
             use unit_b::Config as OtherConfig;
             fn main() -> i32 {{
                 let a: Config = make();
                 let b: OtherConfig = unit_b::make();
                 let third: unit_b::Config = unit_b::Config {{ value: 1{extra_value} }};
                 take_a(a).wrapping_add(unit_b::take_b(b)).wrapping_add(third.value)
             }}"
            ),
            &imports,
        )
        .unwrap();
        let units = [
            a.as_unit(&[]),
            b.as_unit(&[]),
            app.as_unit(&["unit_a", "unit_b"]),
        ];
        let build = handoff.build(&units).unwrap();
        assert_eq!(exit_code(&build.executable), 42);
        fixture.assert_calls(3, 1);

        for (source, diagnostic) in [
            (
                "fn main() -> i32 { unit_a::take_a(unit_b::make()) }",
                "unit_a::Config",
            ),
            (
                "fn main() -> i32 { let x: Config = unit_a::make(); x.value }",
                "ambiguous name 'Config'",
            ),
            ("fn main() -> i32 { make().value }", "ambiguous name 'make'"),
        ] {
            let error = PreparedRustUnit::new("app", source, &imports)
                .err()
                .unwrap()
                .to_string();
            assert!(error.contains(diagnostic), "{error}");
            if source.contains("take_a") {
                assert!(error.contains("unit_b::Config"), "{error}");
            }
        }
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_keeps_private_signature_types_opaque() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let core = PreparedRustUnit::new(
        "core",
        "
        struct Record { pub value: i32 }
        enum State { Empty, Ready(Record) }
        pub fn record() -> Record { Record { value: 41 } }
        pub fn state() -> State { State::Ready(record()) }
        pub fn read_record(input: Record) -> i32 { input.value }
        pub fn read_state(input: State) -> i32 {
            match input { State::Empty => 0, State::Ready(record) => record.value }
        }
    ",
        &[],
    )
    .unwrap();
    let imports = [("core", core.interface())];
    let app = PreparedRustUnit::new(
        "app",
        "
        fn main() -> i32 {
            let opaque = state();
            if read_record(record()) == 0 { return 1; }
            read_state(opaque)
        }
    ",
        &imports,
    )
    .unwrap();
    let build = handoff
        .build(&[core.as_unit(&[]), app.as_unit(&["core"])])
        .unwrap();
    assert_eq!(exit_code(&build.executable), 41);
    fixture.assert_calls(2, 1);

    for (source, diagnostic) in [
        ("use core::Record; fn main() -> i32 { 0 }", "private import"),
        ("use core::State; fn main() -> i32 { 0 }", "private import"),
        (
            "fn main() -> i32 { let x: core::Record = record(); 0 }",
            "private type",
        ),
        (
            "fn main() -> i32 { let x: core::State = state(); 0 }",
            "private type",
        ),
        (
            "fn main() -> i32 { read_record(core::Record { value: 1 }) }",
            "private type",
        ),
        (
            "fn main() -> i32 { read_state(core::State::Empty) }",
            "private type",
        ),
        (
            "fn main() -> i32 { match state() { core::State::Empty => 1, _ => 0 } }",
            "private type",
        ),
        ("fn main() -> i32 { record().value }", "private field"),
    ] {
        let error = PreparedRustUnit::new("app", source, &imports)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains(diagnostic), "{error}");
    }
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_stops_interface_invalidation_at_unchanged_middle_unit() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let first = typed_chain(TYPED_CORE, TYPED_APP);
    let build = build_typed_chain(&mut handoff, &first);
    assert_eq!(exit_code(&build.executable), 41);
    fixture.assert_calls(3, 1);

    let extended = format!("{TYPED_CORE}\npub fn unrelated() -> i32 {{ 7 }}");
    let second = typed_chain(&extended, TYPED_APP);
    assert_ne!(first[0].interface(), second[0].interface());
    assert_eq!(first[1].interface(), second[1].interface());
    let build = build_typed_chain(&mut handoff, &second);
    assert_eq!(
        build.rebuilt,
        ["core", "mid"].map(|name| (name.into(), DirtyReason::InterfaceChanged)),
    );
    assert_eq!(exit_code(&build.executable), 41);
    fixture.assert_calls(2, 1);

    let changed = extended.replace("pub start: i64", "pub start: i32");
    let third = typed_chain(&changed, TYPED_APP);
    assert_ne!(second[1].interface(), third[1].interface());
    let build = build_typed_chain(&mut handoff, &third);
    assert_eq!(
        build.rebuilt,
        ["core", "mid", "app"].map(|name| (name.into(), DirtyReason::InterfaceChanged)),
    );
    assert_eq!(exit_code(&build.executable), 41);
    fixture.assert_calls(3, 1);
}

#[test]
fn llvm_ir_backend_builds_enum_match_and_tracks_variant_layout_changes() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let core = "
        pub struct Range { pub base: i32 }
        pub enum Lookup { Missing, Found(i64), Range(Range, i32, ()) }
        pub fn lookup() -> Lookup { Lookup::Range(Range { base: 19 }, 20, ()) }
        pub fn missing() -> Lookup { Lookup::Missing }
        pub fn found() -> Lookup { Lookup::Found(4294967296) }
        pub fn wide(n: i64) -> i32 { if n.wrapping_sub(4294967296) == 0 { 1 } else { 99 } }
    ";
    let build = |handoff: &mut LlvmHandoff<LlvmIrBackend>, source: &str, expected| {
        let core = PreparedRustUnit::new("core", source, &[]).unwrap();
        let mid = PreparedRustUnit::new(
            "mid",
            "
            use core::Lookup;
            use core::lookup as find;
            pub fn forward() -> Lookup { find() }
            pub fn empty() -> Lookup { core::missing() }
            pub fn hit() -> Lookup { core::found() }
            pub fn score(input: core::Lookup) -> i32 {
                let base = 1;
                let score = match input {
                    Lookup::Missing => base,
                    core::Lookup::Found(n) => core::wide(n),
                    Lookup::Range(range, points, _) => {
                        let base = range.base;
                        match core::Lookup::Missing {
                            Lookup::Missing => base.wrapping_add(points),
                            _ => 99,
                        }
                    }
                    _ => 0,
                };
                score
            }
        ",
            &[("core", core.interface())],
        )
        .unwrap();
        let app = PreparedRustUnit::new("app", "
            fn main() -> i32 {
                mid::score(mid::forward()).wrapping_add(score(mid::empty())).wrapping_add(score(mid::hit()))
            }
        ", &[("mid", mid.interface())]).unwrap();
        let build = build_typed_chain(handoff, &[core, mid, app]);
        assert_eq!(exit_code(&build.executable), expected);
        build
    };

    // A spare variant makes the wildcard reachable in every source revision.
    let core = core.replace("Missing, Found(i64)", "Missing, Spare, Found(i64)");
    assert_eq!(build(&mut handoff, &core, 41).rebuilt.len(), 3);
    fixture.assert_calls(3, 1);

    let body = core.replace("base: 19", "base: 20");
    let changed = build(&mut handoff, &body, 42);
    assert_eq!(changed.rebuilt, [("core".into(), DirtyReason::BodyOnly)]);
    assert!(changed.relinked);
    fixture.assert_calls(1, 1);

    let added = body.replace(
        "Missing, Spare, Found(i64)",
        "Missing, Extra, Spare, Found(i64)",
    );
    let reordered = added.replace(
        "Missing, Extra, Spare, Found(i64)",
        "Found(i64), Spare, Missing, Extra",
    );
    let payload = reordered
        .replace("Range(Range, i32, ())", "Range(Range, i32, bool)")
        .replace("20, ())", "20, true)");
    let removed = payload.replace("Missing, Extra", "Missing");
    let nested_layout = removed
        .replace("pub base: i32", "pub pad: bool, pub base: i32")
        .replace("Range { base: 20 }", "Range { pad: true, base: 20 }");
    for source in [&added, &reordered, &payload, &removed, &nested_layout] {
        let changed = build(&mut handoff, source, 42);
        assert_eq!(
            changed.rebuilt,
            ["core", "mid", "app"].map(|name| (name.into(), DirtyReason::InterfaceChanged))
        );
        fixture.assert_calls(3, 1);
    }
    let unchanged = build(&mut handoff, &nested_layout, 42);
    assert!(unchanged.rebuilt.is_empty());
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_rejects_invalid_enum_matches_and_constructors() {
    for (expression, diagnostic) in [
        ("match value { Choice::Empty => 0 }", "missing Data"),
        (
            "match value { Choice::Empty => 0, Choice::Empty => 1, _ => 2 }",
            "duplicate match arm",
        ),
        (
            "match value { _ => 0, Choice::Empty => 1 }",
            "unreachable match arm",
        ),
        (
            "match value { Choice::Empty => 0, Choice::Data(n) => n }",
            "expected I32, got I64",
        ),
        (
            "match value { Choice::Empty => 0, Choice::Data => 1 }",
            "wrong pattern shape",
        ),
        (
            "match value { Choice::Empty => 0, Other::Data(n) => 1 }",
            "expected a variant",
        ),
        ("read(Choice::Empty())", "wrong constructor shape"),
        ("read(Choice::Data(true))", "expected I64, got Bool"),
        ("read(Choice::Data)", "wrong constructor shape"),
    ] {
        let source = format!(
            "enum Choice {{ Empty, Data(i64) }}
             enum Other {{ Data(i64) }}
             fn read(value: Choice) -> i32 {{ {expression} }}"
        );
        let error = PreparedRustUnit::new("bad", &source, &[])
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains(diagnostic), "{expression}: {error}");
    }
}

#[test]
fn llvm_ir_backend_match_bindings_preserve_interpreter_effect_order_under_anf() {
    use laminaria_ir::interpreter::{eval_typed_function, TypedEvalOutcome, Value};
    use laminaria_ir::rust_frontend::lower_rust_unit;
    use laminaria_ir::transform::{
        anf_insert::anf_insert, checked_inline::checked_inline, TransformError,
    };

    let lowered = lower_rust_unit(
        Path::new("match.rs"),
        "
        enum Choice { Empty, Data(i32, i32) }
        fn mark(n: i32) -> i32 { n }
        fn make(hit: bool) -> Choice {
            mark(2);
            if hit { Choice::Data(1, 10) } else { Choice::Empty }
        }
        fn pick(value: Choice, extra: i32) -> i32 {
            match value {
                Choice::Empty => 0,
                Choice::Data(x, _) => mark(x).wrapping_add(extra),
            }
        }
        fn main() -> i32 {
            let x = 20;
            pick(make(false), mark(x)).wrapping_add(pick(make(true), mark(x))).wrapping_add(x)
        }
    ",
        &PublicInterface::default(),
    )
    .unwrap();
    let marked = |outcome: &TypedEvalOutcome| {
        outcome
            .effects
            .iter()
            .filter(|event| event.fn_name == "mark")
            .map(|event| event.args[0].clone())
            .collect::<Vec<_>>()
    };
    let expected = [2, 20, 2, 20, 1].map(Value::I32);
    let before = eval_typed_function(&lowered.program, "main", &[]).unwrap();
    assert_eq!(before.value, Value::I32(41));
    assert_eq!(marked(&before), expected);
    let transformed = anf_insert(&lowered.program, "main", "pick").unwrap();
    let after = eval_typed_function(&transformed, "main", &[]).unwrap();
    assert_eq!(after.value, before.value);
    assert_eq!(marked(&after), expected);
    assert!(matches!(
        checked_inline(&lowered.program, "main", "pick"),
        Err(TransformError::WouldDropEffect { param_index: 1, .. })
    ));
}

#[test]
fn llvm_ir_backend_resolves_owned_and_legacy_symbols_across_rust_and_nim() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let core = PreparedRustUnit::new(
        "core",
        "
        pub fn base(n: i32) -> i32 { n.wrapping_add(1) }
    ",
        &[],
    )
    .unwrap();
    let mid = source(
        LlvmSourceLanguage::Nim,
        "proc middle(x: int32): int32 =\n  base(x)\n",
        "middle",
        BTreeMap::new(),
    );
    let published = PublicInterface::legacy_i32(&[("middle".into(), 1)].into());
    let app = PreparedRustUnit::new(
        "app",
        "
        use mid::middle;
        fn main() -> i32 { middle(20).wrapping_add(mid::middle(20)) }
    ",
        &[("mid", &published)],
    )
    .unwrap();
    let result = handoff
        .build(&[
            core.as_unit(&[]),
            unit("mid", &["core"], br#"{"middle":1}"#, &mid),
            app.as_unit(&["mid"]),
        ])
        .unwrap();
    assert_eq!(exit_code(&result.executable), 42);
    fixture.assert_calls(3, 1);
}

#[test]
fn llvm_ir_backend_names_only_direct_types_and_prefers_local_enum_variants() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let core = PreparedRustUnit::new(
        "core",
        "
        pub struct Config { pub value: i32 }
        pub fn build() -> Config { Config { value: 41 } }
    ",
        &[],
    )
    .unwrap();
    let mid = PreparedRustUnit::new(
        "mid",
        "
        pub struct Config { pub inner: core::Config }
        pub fn make() -> Config { Config { inner: core::build() } }
        pub fn Select(n: i32) -> i32 { n }
    ",
        &[("core", core.interface())],
    )
    .unwrap();
    let imports = [("mid", mid.interface())];
    let app = PreparedRustUnit::new(
        "app",
        "
        enum mid { Select(i32) }
        fn main() -> i32 {
            let x: Config = make();
            match mid::Select(x.inner.value) { mid::Select(value) => value }
        }
    ",
        &imports,
    )
    .unwrap();
    let build = build_typed_chain(&mut handoff, &[core, mid, app]);
    assert_eq!(exit_code(&build.executable), 41);
    fixture.assert_calls(3, 1);
}

#[test]
fn llvm_ir_backend_rejects_transitive_type_names_while_carrying_layouts() {
    let core = PreparedRustUnit::new(
        "core",
        "
        pub struct Config { pub value: i32 }
        pub fn build() -> Config { Config { value: 41 } }
    ",
        &[],
    )
    .unwrap();
    let mid = PreparedRustUnit::new(
        "mid",
        "
        pub fn make() -> core::Config { core::build() }
    ",
        &[("core", core.interface())],
    )
    .unwrap();
    for source in [
        "use core::Config; fn main() -> i32 { 0 }",
        "fn main() -> i32 { let c: core::Config = make(); c.value }",
        "fn main() -> i32 { core::Config { value: 1 }.value }",
    ] {
        let error = PreparedRustUnit::new("app", source, &[("mid", mid.interface())])
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("unknown or private"), "{error}");
    }
}

#[test]
fn llvm_ir_backend_selected_rust_ignores_unrelated_import_syntax() {
    let program = laminaria_ir::rust_frontend::lower_rust_source(
        Path::new("selected.rs"),
        "use std::collections::BTreeMap;
         fn unrelated(_: BTreeMap<i32, i32>) {}
         fn selected(n: i32) -> i32 { n }",
        &["selected"],
    )
    .unwrap();
    let value = laminaria_ir::interpreter::eval_function(&program, "selected", &[41]).unwrap();
    assert_eq!(value.value, 41);
}

#[test]
fn llvm_ir_backend_inherent_methods_and_references_invalidate_at_public_signatures() {
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let core = "
        pub struct Counter { pub value: i64 }
        impl Counter {
            pub fn new(value: i64) -> Self { Self { value } }
            pub fn add(&mut self, delta: i64) { self.value = self.value.wrapping_add(delta); }
            pub fn get(&self) -> i64 { self.value }
            pub fn finish(self) -> i64 { self.value }
        }
        pub fn update(place: &mut i64, value: i64) { *place = value; }
        pub fn read(place: &i64) -> i64 { *place }
    ";
    let mid = "
        use core::Counter as Count;
        pub fn count() -> i64 {
            let mut value: i64 = 0;
            value = value.wrapping_add(4);
            let mut counter = Count::new(value);
            core::update(&mut counter.value, 30);
            let reference: &mut Count = &mut counter;
            reference.value = core::read(&reference.value).wrapping_add(1);
            reference.add(10);
            let result = counter.get();
            Count::new(result).finish()
        }
    ";
    let app = "
        fn main() -> i32 {
            let count = mid::count();
            if count.wrapping_sub(41) == 0 { 41 }
            else if count.wrapping_sub(42) == 0 { 42 }
            else { 99 }
        }
    ";
    let build = |handoff: &mut LlvmHandoff<LlvmIrBackend>, source: &str| {
        let core = PreparedRustUnit::new("core", source, &[]).unwrap();
        let mid = PreparedRustUnit::new("mid", mid, &[("core", core.interface())]).unwrap();
        let app = PreparedRustUnit::new("app", app, &[("mid", mid.interface())]).unwrap();
        build_typed_chain(handoff, &[core, mid, app])
    };
    let first = build(&mut handoff, core);
    assert_eq!(exit_code(&first.executable), 41);
    fixture.assert_calls(3, 1);

    let body = core.replace("wrapping_add(delta)", "wrapping_add(delta).wrapping_add(1)");
    let changed = build(&mut handoff, &body);
    assert_eq!(changed.rebuilt, [("core".into(), DirtyReason::BodyOnly)]);
    assert_eq!(exit_code(&changed.executable), 42);
    assert!(changed.relinked);
    fixture.assert_calls(1, 1);

    let signature = body.replace("fn get(&self)", "fn get(self)");
    let changed = build(&mut handoff, &signature);
    assert_eq!(
        changed.rebuilt,
        ["core", "mid"].map(|unit| (unit.into(), DirtyReason::InterfaceChanged))
    );
    assert_eq!(exit_code(&changed.executable), 42);
    fixture.assert_calls(2, 1);

    let source = format!(
        "{core} {}",
        mid.replace("use core::Counter as Count;", "")
            .replace("Count", "Counter")
            .replace("core::", "")
    );
    let program = laminaria_ir::rust_frontend::lower_rust_unit(
        Path::new("counter.rs"),
        &source,
        &PublicInterface::default(),
    )
    .unwrap()
    .program;
    assert_eq!(
        laminaria_ir::interpreter::eval_typed_function(&program, "count", &[])
            .unwrap()
            .value,
        laminaria_ir::interpreter::Value::I64(41)
    );
    for invalid in [
        "fn invalid(c: &Counter) { c.value = 0; }",
        "fn invalid() { let c = Counter::new(0); c.add(1); }",
        "fn invalid() -> &i64 { let x = 0; &x }",
    ] {
        assert!(PreparedRustUnit::new("core", &format!("{core}\n{invalid}"), &[]).is_err());
    }
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_source_graph_owns_one_generic_instance_for_two_callers() {
    use laminaria_ir::rust_frontend::RustGraphUnit;

    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let core = "
        pub struct Range { pub end: i64 }
        impl Range { pub fn end(&self) -> i64 { self.end } }
        pub struct Pair<T> { pub first: T, pub second: T }
        pub fn swap_second<T>(p: Pair<T>) -> T {
            if second() { p.second } else { p.first }
        }
        fn second() -> bool { true }
    ";
    let left = "
        use core::Pair as Duo;
        use core::swap_second as select;
        pub fn run() -> i64 {
            let p: Duo<core::Range> = Duo {
                first: core::Range { end: 10 }, second: core::Range { end: 20 },
            };
            select(p).end()
        }
    ";
    let right = "
        pub fn run() -> i64 {
            core::swap_second::<core::Range>(core::Pair::<core::Range> {
                first: core::Range { end: 11 }, second: core::Range { end: 21 },
            }).end
        }
    ";
    let app = "
        fn main() -> i32 {
            let sum = left::run().wrapping_add(right::run());
            if sum.wrapping_sub(41) == 0 { 41 }
            else if sum.wrapping_sub(21) == 0 { 21 }
            else { 99 }
        }
    ";
    let build = |handoff: &mut LlvmHandoff<LlvmIrBackend>, core: &str, left: &str, right: &str| {
        handoff.build_rust_graph(&[
            RustGraphUnit {
                name: "core",
                source_file: Path::new("core.rs"),
                source: core,
                dependencies: &[],
            },
            RustGraphUnit {
                name: "left",
                source_file: Path::new("left.rs"),
                source: left,
                dependencies: &["core"],
            },
            RustGraphUnit {
                name: "right",
                source_file: Path::new("right.rs"),
                source: right,
                dependencies: &["core"],
            },
            RustGraphUnit {
                name: "app",
                source_file: Path::new("app.rs"),
                source: app,
                dependencies: &["left", "right"],
            },
        ])
    };
    let first = build(&mut handoff, core, left, right).unwrap();
    assert_eq!(exit_code(&first.executable), 41);
    assert_eq!(first.rebuilt.len(), 4);
    assert_eq!(first.llvm_invocations, 1);
    assert_eq!(first.instantiations.len(), 1);
    let key = first.instantiations.keys().next().unwrap();
    assert_eq!(key.declaration_id, "core::swap_second");
    assert_eq!(key.type_arguments, ["core::Range"]);
    fixture.assert_calls(5, 1);
    assert_eq!(
        build(&mut handoff, core, left, right)
            .unwrap()
            .llvm_invocations,
        0
    );
    fixture.assert_calls(0, 0);

    // Move spans of the rest of core as well as changing the concrete body.
    let body = core.replace(
        "if second() { p.second } else { p.first }",
        "if second() {\n p.first\n } else { p.second }",
    );
    let changed = build(&mut handoff, &body, left, right).unwrap();
    assert!(changed.rebuilt.is_empty());
    assert_eq!(changed.llvm_invocations, 1);
    assert!(changed.relinked);
    assert_eq!(exit_code(&changed.executable), 21);
    fixture.assert_calls(1, 1);

    let signature = body.replace("(p: Pair<T>)", "(p: Pair<T>, _flag: bool)");
    let error = build(&mut handoff, &signature, left, right).unwrap_err();
    assert!(error.to_string().contains("expects 2 arguments"), "{error}");
    fixture.assert_calls(0, 0);
    let left = left.replace("select(p)", "select(p, true)");
    let right = right.replace("}).end", "}, false).end");
    let rebuilt = build(&mut handoff, &signature, &left, &right).unwrap();
    assert_eq!(
        rebuilt.rebuilt,
        ["core", "left", "right"].map(|unit| (unit.into(), DirtyReason::InterfaceChanged))
    );
    assert_eq!(rebuilt.llvm_invocations, 1);
    assert_eq!(exit_code(&rebuilt.executable), 21);
    fixture.assert_calls(4, 1);

    let nested = "
        pub struct Pair<T> { pub first: T, pub second: T }
        pub fn swap_second<T>(p: Pair<T>, _flag: bool) -> T {
            pick_second(p.first, p.second)
        }
        fn pick_second<T>(_a: T, b: T) -> T { b }
    ";
    let left = "
        pub fn run() -> i64 {
            core::swap_second(core::Pair { first: 0, second: 20i64 }, true)
        }
    ";
    let right = "
        pub fn run() -> i64 {
            core::swap_second::<i64>(core::Pair { first: 0, second: 21 }, false)
        }
    ";
    let result = build(&mut handoff, nested, left, right).unwrap();
    assert_eq!(exit_code(&result.executable), 41);
    assert_eq!(result.llvm_invocations, 2);
    assert_eq!(
        result
            .instantiations
            .keys()
            .map(|key| (key.declaration_id.as_str(), key.type_arguments.as_slice()))
            .collect::<Vec<_>>(),
        [
            ("core::pick_second", &["i64".to_owned()][..]),
            ("core::swap_second", &["i64".to_owned()][..])
        ]
    );
    fixture.assert_calls(5, 1);
}

fn write_workspace_file(root: &Path, path: &str, source: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, source).unwrap();
}

fn write_rust_workspace_fixture(fixture: &Fixture, units: &[(&str, &[&str], &str)]) {
    let mut workspace = String::from("[workspace]\nmembers = [");
    for (index, (unit, dependencies, source)) in units.iter().enumerate() {
        if index != 0 {
            workspace.push_str(", ");
        }
        workspace.push_str(&format!("'{unit}'"));
        let mut manifest = format!("[package]\nname = '{unit}'\n[dependencies]\n");
        for dependency in *dependencies {
            manifest.push_str(&format!("{dependency} = {{ path = '../{dependency}' }}\n"));
        }
        let root = if *unit == "app" { "main" } else { "lib" };
        write_workspace_file(&fixture.root, &format!("{unit}/Cargo.toml"), &manifest);
        write_workspace_file(&fixture.root, &format!("{unit}/src/{root}.rs"), source);
    }
    workspace.push_str("]\n");
    write_workspace_file(&fixture.root, "Cargo.toml", &workspace);
}

fn interpret_rust_workspace_fixture(fixture: &Fixture, units: &[(&str, &[&str], &str)]) -> i32 {
    evaluate_rust_workspace_fixture(fixture, units).unwrap()
}

fn evaluate_rust_workspace_fixture(
    fixture: &Fixture,
    units: &[(&str, &[&str], &str)],
) -> Result<i32, laminaria_ir::interpreter::EvalError> {
    evaluate_configured_workspace_fixture(fixture, units, &[])
}

fn evaluate_configured_workspace_fixture(
    fixture: &Fixture,
    units: &[(&str, &[&str], &str)],
    configurations: &[(&str, &[&str])],
) -> Result<i32, laminaria_ir::interpreter::EvalError> {
    evaluate_lowered_workspace(lower_workspace_fixture(fixture, units, configurations))
}

fn lower_workspace_fixture(
    fixture: &Fixture,
    units: &[(&str, &[&str], &str)],
    configurations: &[(&str, &[&str])],
) -> laminaria_ir::rust_frontend::LoweredRustGraph {
    use laminaria_ir::rust_frontend::{
        lower_rust_crates_configured, RustConfiguration, RustCrateSource,
    };

    let paths = units
        .iter()
        .map(|(name, _, _)| {
            let file = if *name == "app" { "main" } else { "lib" };
            fixture.root.join(format!("{name}/src/{file}.rs"))
        })
        .collect::<Vec<_>>();
    let dependencies = units
        .iter()
        .map(|(_, deps, _)| deps.iter().map(|dep| (*dep, *dep)).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let sources = units
        .iter()
        .zip(paths.iter().zip(&dependencies))
        .map(|((name, _, _), (root, dependencies))| {
            let features = configurations
                .iter()
                .find(|(unit, _)| unit == name)
                .into_iter()
                .flat_map(|(_, features)| features.iter())
                .map(|feature| (*feature).to_owned())
                .collect();
            (
                RustCrateSource {
                    name,
                    root,
                    dependencies,
                    entry_point: *name == "app",
                },
                RustConfiguration {
                    features,
                    ..RustConfiguration::for_target("linux")
                },
            )
        })
        .collect::<Vec<_>>();
    lower_rust_crates_configured(&sources, &format!("{}-linux", std::env::consts::ARCH)).unwrap()
}

fn evaluate_lowered_workspace(
    graph: laminaria_ir::rust_frontend::LoweredRustGraph,
) -> Result<i32, laminaria_ir::interpreter::EvalError> {
    use laminaria_ir::interpreter::{eval_typed_function, Value};
    use laminaria_ir::types::Program;

    let mut program = Program::default();
    for module in graph
        .units
        .into_iter()
        .map(|(_, module)| module)
        .chain(graph.instances.into_values())
    {
        program.functions.extend(module.program.functions);
        program
            .layouts
            .structs
            .extend(module.program.layouts.structs);
        program.layouts.enums.extend(module.program.layouts.enums);
        program
            .layouts
            .private
            .extend(module.program.layouts.private);
        program
            .layouts
            .derives
            .extend(module.program.layouts.derives);
    }
    let outcome = eval_typed_function(&program, "main", &[])?;
    let Value::I32(value) = outcome.value else {
        panic!("unexpected main result {:?}", outcome.value);
    };
    Ok(value)
}

fn run_with_native_tools_only(test: &str) -> bool {
    run_with_native_tools_only_env(test, |_| ())
}

fn run_with_native_tools_only_env(test: &str, configure: impl FnOnce(&mut Command)) -> bool {
    const CHILD: &str = "LAMINARIA_LLVM_ONLY_TEST";
    if std::env::var(CHILD).as_deref() == Ok(test) {
        return false;
    }
    let fixture = Fixture::new();
    for tool in ["chmod", "mv", "dirname"] {
        std::os::unix::fs::symlink(Path::new("/usr/bin").join(tool), fixture.root.join(tool))
            .unwrap();
    }
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, test)
        .env("PATH", &fixture.root);
    configure(&mut child);
    let output = child.output().unwrap();
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{}
{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    true
}

#[test]
fn llvm_ir_backend_integer_casts_and_nested_loop_workspace() {
    if run_with_native_tools_only("llvm_ir_backend_integer_casts_and_nested_loop_workspace") {
        return;
    }
    let fixture = Fixture::new();
    let core = r#"
        pub fn score(input: u64, divisor: u64) -> usize {
            let quotient = input / divisor;
            let remainder = input % divisor;
            let byte = quotient as u8;
            let bits = ((byte >> 1u8) as u32 | 2) ^ 2;
            let signed = ((input as i64) >> 63u32) as isize;
            let left = (1usize << 63) & input as usize;
            let signed_div = -17isize / 4;
            let signed_rem = -17isize % 4;
            if input <= 0x7fff_ffff_ffff_ffff { return 240; }
            if signed >= 0 { return 241; }
            if signed_div != -4 { return 242; }
            if signed_rem != -1 { return 243; }
            if left != 0x8000_0000_0000_0000 { return 244; }
            if input as i64 as u64 != input { return 245; }
            if (-1i32 as i64) != -1 { return 246; }
            if byte as u32 != 129 { return 247; }

            let mut i = 0usize;
            let mut total = 0usize;
            while i < 5 {
                i += 1;
                if i == 2 { continue; }
                let mut attempts = 0;
                let delta = loop {
                    attempts += 1;
                    if attempts == 1 { continue; }
                    break i;
                };
                total += delta;
            }
            total + bits as usize + remainder as usize + bias()
        }
        fn bias() -> usize { 1 }
        pub fn early(flag: bool) -> i32 {
            loop {
                while flag { return 3; }
                break 4;
            }
        }
    "#;
    let app = r#"
        fn main() -> i32 {
            core::score(0x8000_0000_0000_0103, 2) as i32 + core::early(true) + core::early(false)
        }
    "#;
    let units: &[(&str, &[&str], &str)] = &[("core", &[], core), ("app", &["core"], app)];
    write_rust_workspace_fixture(&fixture, units);
    let mut handoff = fixture.handoff();
    let manifest = fixture.root.join("Cargo.toml");
    let first = handoff.build_rust_workspace(&manifest, "app").unwrap();
    // The loop sums 1 + 3 + 4 + 5. The truncated quotient contributes
    // 129 >> 1, the remainder and bias contribute one each, and early adds 3 + 4.
    assert_eq!(interpret_rust_workspace_fixture(&fixture, units), 86);
    assert_eq!(exit_code(&first.executable), 86);
    fixture.assert_calls(2, 1);

    let changed = core.replace("fn bias() -> usize { 1 }", "fn bias() -> usize { 3 }");
    write_workspace_file(&fixture.root, "core/src/lib.rs", &changed);
    let rebuild = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(rebuild.rebuilt, [("core".into(), DirtyReason::BodyOnly)]);
    assert_eq!(rebuild.llvm_invocations, 0);
    assert!(rebuild.relinked);
    assert_eq!(interpret_rust_workspace_fixture(&fixture, units), 88);
    assert_eq!(exit_code(&rebuild.executable), 88);
    fixture.assert_calls(1, 1);

    for (invalid, expected) in [
        ("fn main() -> i32 { break 1; }", "break outside a loop"),
        ("fn main() { continue; }", "continue outside a loop"),
        (
            "fn main() -> i32 { let x = loop { if true { break 3u8; } break 4i32; }; x as i32 }",
            "loop break value",
        ),
        (
            "fn main() { while true { break 1; } }",
            "while cannot break with a value",
        ),
    ] {
        write_workspace_file(&fixture.root, "app/src/main.rs", invalid);
        let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_prelude_tuples_try_and_single_owner_workspace() {
    if run_with_native_tools_only("llvm_ir_backend_prelude_tuples_try_and_single_owner_workspace") {
        return;
    }
    let fixture = Fixture::new();
    let core = r#"
        pub fn pair(flag: bool) -> Result<(u64, u32), u8> {
            if flag { Result::Ok((256, 7)) } else { Err(19) }
        }
        pub fn checked_map<T, E>(input: Result<T, E>) -> Result<T, E> {
            let value = input?;
            Ok(value)
        }
        pub fn pass(value: Option<(u64, u32)>) -> Option<(u64, u32)> { value }
    "#;
    let left = r#"
        pub fn run(flag: bool) -> Result<(u64, u32), u8> {
            loop {
                let (a, b) = core::checked_map(core::pair(flag))?;
                break Ok((a + 1, b + 2));
            }
        }
        pub fn maybe(input: Option<(u64, u32)>) -> Option<u32> {
            let pair = core::pass(input)?;
            Option::Some(pair.1)
        }
    "#;
    let right = r#"
        pub fn run(flag: bool) -> Result<u32, u8> {
            let pair = core::checked_map::<(u64, u32), u8>(core::pair(flag))?;
            Ok(pair.1)
        }
    "#;
    let app = r#"
        fn main() -> i32 {
            let left_ok = match left::run(true) { Ok(pair) => pair.0 as u8 as i32 + pair.1 as i32, Err(_) => 80 };
            let left_err = match left::run(false) { Ok(_) => 80, Err(code) => code as i32 };
            let right_ok = match right::run(true) { Ok(value) => value as i32, Err(_) => 80 };
            let right_err = match right::run(false) { Ok(_) => 80, Err(code) => code as i32 };
            let some = match left::maybe(Some((0, 11))) { Some(value) => value as i32, None => 80 };
            let none = match left::maybe(None) { Some(_) => 80, Option::None => 3 };
            left_ok + left_err + right_ok + right_err + some + none
        }
    "#;
    let units: &[(&str, &[&str], &str)] = &[
        ("core", &[], core),
        ("left", &["core"], left),
        ("right", &["core"], right),
        ("app", &["left", "right"], app),
    ];
    write_rust_workspace_fixture(&fixture, units);
    let mut handoff = fixture.handoff();
    let manifest = fixture.root.join("Cargo.toml");
    let first = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(first.llvm_invocations, 1);
    assert_eq!(first.instantiations.len(), 1);
    let key = first.instantiations.keys().next().unwrap();
    assert_eq!(key.declaration_id, "core::checked_map");
    assert_eq!(key.type_arguments, ["(u64,u32)", "u8"]);
    assert_eq!(interpret_rust_workspace_fixture(&fixture, units), 69);
    assert_eq!(exit_code(&first.executable), 69);
    fixture.assert_calls(5, 1);
    let reused = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(reused.llvm_invocations, 0);
    assert!(!reused.relinked);
    fixture.assert_calls(0, 0);

    for (invalid, diagnostic) in [
        (
            "pub fn invalid() -> Option<u64> { let p = pair(true)?; Some(p.0) }",
            "'?' cannot propagate",
        ),
        (
            "pub fn invalid() -> Result<u64, i8> { let p = pair(true)?; Ok(p.0) }",
            "missing From<u8> implementation for i8",
        ),
        (
            "pub fn invalid(p: Option<u64>) -> Result<u64, u8> { Ok(p?) }",
            "'?' cannot propagate",
        ),
    ] {
        write_workspace_file(
            &fixture.root,
            "core/src/lib.rs",
            &format!("{core}\n{invalid}"),
        );
        let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
        assert!(error.to_string().contains(diagnostic), "{error}");
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_loads_path_workspace_and_rebuilds_edited_submodules() {
    // Run the whole build loop in a child whose PATH has only the wrapper
    // setup utilities. The backend must find LLVM through its explicit path.
    if run_with_native_tools_only(
        "llvm_ir_backend_loads_path_workspace_and_rebuilds_edited_submodules",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let write = |path: &str, text: &str| write_workspace_file(&fixture.root, path, text);
    write(
        "Cargo.toml",
        r#"
        [workspace]
        members = ["app", "crates/*"]
        [workspace.dependencies]
        metrics = { path = "crates/core", package = "core" }
        "#,
    );
    write(
        "crates/core/Cargo.toml",
        "[package]\nname = 'core'\n[lib]\nname = 'scores'\n",
    );
    write("crates/core/src/lib.rs", "pub mod math; pub mod model;");
    write(
        "crates/core/src/model/mod.rs",
        "pub mod item; fn base() -> i32 { 10 }",
    );
    write(
        "crates/core/src/model/item.rs",
        "
        pub struct Item { pub value: i32 }
        pub fn build() -> self::Item { Item { value: super::base() } }
        ",
    );
    let math = "
        use crate::model::item::Item as Value;
        pub fn score(x: Value) -> i32 { x.value.wrapping_add(crate::math::bonus()) }
        fn bonus() -> i32 { 5 }
    ";
    write("crates/core/src/math.rs", math);
    write(
        "crates/left/Cargo.toml",
        "[package]\nname = 'left'\n[lib]\npath = 'code/root.rs'\n[dependencies]\nmetrics = { workspace = true }",
    );
    let left = "
        use metrics::model::item;
        pub fn run() -> i32 { metrics::math::score(item::build()) }
    ";
    write("crates/left/code/root.rs", left);
    write(
        "crates/right/Cargo.toml",
        "[package]\nname = 'right'\n[dependencies]\ncore = { path = '../core' }",
    );
    let right = "
        pub fn run() -> i32 { scores::math::score(scores::model::item::Item { value: 11 }) }
    ";
    write("crates/right/src/lib.rs", right);
    write(
        "app/Cargo.toml",
        "
        [package]
        name = 'driver'
        [[bin]]
        name = 'app'
        path = 'entry.rs'
        [dependencies]
        left = { path = '../crates/left' }
        renamed = { path = '../crates/right', package = 'right' }
        ",
    );
    write(
        "app/entry.rs",
        "fn main() -> i32 { left::run().wrapping_add(renamed::run()) }",
    );

    let build = |handoff: &mut LlvmHandoff<LlvmIrBackend>| {
        handoff.build_rust_workspace(&fixture.root.join("Cargo.toml"), "app")
    };
    let first = build(&mut handoff).unwrap();
    assert_eq!(exit_code(&first.executable), 31);
    assert_eq!(
        first.rebuilt,
        ["core", "left", "right", "app"].map(|name| (name.into(), DirtyReason::NewUnit))
    );
    fixture.assert_calls(4, 1);
    assert!(!build(&mut handoff).unwrap().relinked);
    fixture.assert_calls(0, 0);

    let math = math.replace("{ 5 }", "{\n    7\n}");
    write("crates/core/src/math.rs", &math);
    let changed = build(&mut handoff).unwrap();
    assert_eq!(exit_code(&changed.executable), 35);
    assert_eq!(changed.rebuilt, [("core".into(), DirtyReason::BodyOnly)]);
    assert!(changed.relinked);
    assert_eq!(changed.llvm_invocations, 0);
    fixture.assert_calls(1, 1);

    let math = math.replace("score(x: Value)", "score(x: Value, _flag: bool)");
    write("crates/core/src/math.rs", &math);
    let error = build(&mut handoff).unwrap_err();
    assert!(error.to_string().contains("declares 2"), "{error}");
    fixture.assert_calls(0, 0);
    write(
        "crates/left/code/root.rs",
        &left.replace("score(item::build())", "score(item::build(), true)"),
    );
    write(
        "crates/right/src/lib.rs",
        &right.replace("value: 11 })", "value: 11 }, false)"),
    );
    let rebuilt = build(&mut handoff).unwrap();
    assert_eq!(exit_code(&rebuilt.executable), 35);
    assert_eq!(
        rebuilt.rebuilt,
        ["core", "left", "right"].map(|name| (name.into(), DirtyReason::InterfaceChanged))
    );
    fixture.assert_calls(3, 1);

    write("crates/core/src/math/mod.rs", "");
    let error = build(&mut handoff).unwrap_err();
    assert!(
        error.to_string().contains("ambiguous module 'math'"),
        "{error}"
    );
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_owns_one_trait_bounded_instance_for_two_callers() {
    use laminaria_ir::rust_frontend::RustGraphUnit;

    if run_with_native_tools_only("llvm_ir_backend_owns_one_trait_bounded_instance_for_two_callers")
    {
        return;
    }
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let core = "
        pub trait Score { fn score(&self) -> i64; }
        pub struct Item { pub value: i64 }
        pub struct NoScore { pub value: i64 }
        impl Score for Item { fn score(&self) -> i64 { self.value } }
        impl Item { pub fn score(&self) -> i64 { 100 } }
        pub fn double_score<T>(x: &T) -> i64 where T: Score {
            let y = x;
            x.score().wrapping_add(y.score())
        }
    ";
    let left = "
        pub fn run() -> i64 {
            let x = core::Item { value: 4 };
            core::double_score(&x)
        }
    ";
    let right = "
        use core::Item;
        pub fn run() -> i64 {
            let x = Item { value: 7 };
            core::double_score::<Item>(&x)
        }
    ";
    let app = "
        fn main() -> i32 {
            let sum = left::run().wrapping_add(right::run());
            if sum.wrapping_sub(22) == 0 { 22 }
            else if sum.wrapping_sub(34) == 0 { 34 }
            else { 99 }
        }
    ";
    let build = |handoff: &mut LlvmHandoff<LlvmIrBackend>, core: &str, left: &str| {
        handoff.build_rust_graph(&[
            RustGraphUnit {
                name: "core",
                source_file: Path::new("core.rs"),
                source: core,
                dependencies: &[],
            },
            RustGraphUnit {
                name: "left",
                source_file: Path::new("left.rs"),
                source: left,
                dependencies: &["core"],
            },
            RustGraphUnit {
                name: "right",
                source_file: Path::new("right.rs"),
                source: right,
                dependencies: &["core"],
            },
            RustGraphUnit {
                name: "app",
                source_file: Path::new("app.rs"),
                source: app,
                dependencies: &["left", "right"],
            },
        ])
    };
    let first = build(&mut handoff, core, left).unwrap();
    assert_eq!(exit_code(&first.executable), 22);
    assert_eq!(first.llvm_invocations, 1);
    assert_eq!(first.instantiations.len(), 1);
    let key = first.instantiations.keys().next().unwrap();
    assert_eq!(key.declaration_id, "core::double_score");
    assert_eq!(key.type_arguments, ["core::Item"]);
    fixture.assert_calls(5, 1);

    let invalid = left.replace("core::Item", "core::NoScore");
    let error = build(&mut handoff, core, &invalid).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("does not implement trait 'core::Score'"),
        "{error}"
    );
    fixture.assert_calls(0, 0);

    let changed = core.replace("{ self.value }", "{\n self.value.wrapping_add(3)\n }");
    let body_edit = build(&mut handoff, &changed, left).unwrap();
    assert_eq!(body_edit.rebuilt, [("core".into(), DirtyReason::BodyOnly)]);
    assert_eq!(body_edit.llvm_invocations, 0);
    assert!(body_edit.relinked);
    assert_eq!(exit_code(&body_edit.executable), 34);
    fixture.assert_calls(1, 1);

    let declaration_edit = changed.replace(
        "fn score(&self) -> i64;",
        "fn score(&self, extra: i64) -> i64;",
    );
    let error = build(&mut handoff, &declaration_edit, left).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("signature mismatch for trait method"),
        "{error}"
    );
    fixture.assert_calls(0, 0);

    let repaired = declaration_edit
        .replace(
            "impl Score for Item { fn score(&self)",
            "impl Score for Item { fn score(&self, _extra: i64)",
        )
        .replace(".score()", ".score(1)");
    let result = build(&mut handoff, &repaired, left).unwrap();
    assert_eq!(
        result.rebuilt,
        ["core", "left", "right"].map(|name| (name.into(), DirtyReason::InterfaceChanged))
    );
    assert_eq!(result.llvm_invocations, 1);
    assert_eq!(exit_code(&result.executable), 34);
    fixture.assert_calls(4, 1);
}

#[test]
fn llvm_ir_backend_dispatches_foreign_trait_with_mutable_and_owned_receivers() {
    use laminaria_ir::rust_frontend::RustGraphUnit;

    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let result = handoff
        .build_rust_graph(&[
            RustGraphUnit {
                name: "metric",
                source_file: Path::new("metric.rs"),
                source: "
                pub trait Metric { fn bump(&mut self, value: i32); fn finish(self) -> i32; }
                pub fn run<T: Metric>(mut x: T) -> i32 {
                    x.bump(3);
                    x.finish()
                }
            ",
                dependencies: &[],
            },
            RustGraphUnit {
                name: "app",
                source_file: Path::new("app.rs"),
                source: "
                use metric::Metric as Score;
                struct Item { value: i32 }
                impl Score for Item {
                    fn bump(&mut self, value: i32) { self.value = self.value.wrapping_add(value); }
                    fn finish(self) -> i32 { self.value }
                }
                fn main() -> i32 { metric::run(Item { value: 39 }) }
            ",
                dependencies: &["metric"],
            },
        ])
        .unwrap();
    assert_eq!(exit_code(&result.executable), 42);
    assert_eq!(result.llvm_invocations, 1);
    fixture.assert_calls(3, 1);
}

#[test]
fn compiler_work_plan_stops_llvm_invalidation_at_unchanged_middle_interface() {
    use laminaria_run::compiler_work_executor::{
        llvm_compile_prepared_rust_unit_action, run_compiler_work_plan, ArtifactStore,
    };

    let fixture = Fixture::new();
    fixture.install_tools();
    let plan = |source: &str| {
        let [core, mid, app] = typed_chain(source, TYPED_APP);
        llvm_test_plan(vec![
            llvm_compile_prepared_rust_unit_action(&[], &core),
            llvm_compile_prepared_rust_unit_action(&["core"], &mid),
            llvm_compile_prepared_rust_unit_action(&["mid"], &app),
        ])
    };
    for (source, expected) in [
        (TYPED_CORE.to_owned(), vec!["app", "core", "mid"]),
        (
            format!("{TYPED_CORE}\npub fn unrelated() -> i32 {{ 7 }}"),
            vec!["core", "mid"],
        ),
    ] {
        let mut store = ArtifactStore::with_llvm(fixture.backend(), fixture.cas());
        run_compiler_work_plan(&plan(&source), &mut store, 2.try_into().unwrap()).unwrap();
        let output = store.llvm_executable("executable").unwrap();
        let mut rebuilt = output
            .rebuilt
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        rebuilt.sort_unstable();
        assert_eq!(rebuilt, expected);
        assert_eq!(exit_code(&output.executable), 41);
        assert!(output.relinked);
        fixture.assert_calls(expected.len(), 1);
    }
}

#[test]
fn llvm_ir_backend_arrays_slices_and_strings_keep_downstream_objects() {
    if run_with_native_tools_only(
        "llvm_ir_backend_arrays_slices_and_strings_keep_downstream_objects",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let core = r#"
        pub fn array(seed: u8) -> [u8; 4] { [seed, 2, 3, 4] }
        pub fn tail(data: &[u8]) -> &[u8] { &data[1..] }
        pub fn text() -> &str { "é\0x" }
        pub fn score(data: &[u8], words: &mut [u64], text: &str) -> i32 {
            let bytes = text.as_bytes();
            let part = &mut words[1..];
            part[0] = (data[0] as u64) + 4;
            if text.is_empty() { return 250; }
            (data.len() as i32) + (text.len() as i32) + (bytes[3] as i32)
                + (bytes[2] as i32) + bias()
        }
        fn bias() -> i32 { 1 }
    "#;
    let mid = r#"
        pub fn data() -> [u8; 4] { core::array(5) }
        pub fn score(data: &[u8], words: &mut [u64], text: &str) -> i32 {
            core::score(core::tail(data), words, text)
        }
        pub fn text() -> &str { core::text() }
    "#;
    let app = r#"
        fn main() -> i32 {
            let mut data = mid::data();
            data[1] = 6;
            let mut words = [2u64; 4];
            let score = mid::score(&data, &mut words[1..3], mid::text());
            let literal: &[u8] = b"AB";
            let all: &mut [u64] = &mut words;
            all[0] = 3;
            let empty: &[u8] = &[];
            if !empty.is_empty() { return 251; }
            let first = all[0];
            score + (words[2] as i32) + (first as i32)
                + (data.len() as i32) + (literal[1] as i32)
        }
    "#;
    let units: &[(&str, &[&str], &str)] = &[
        ("core", &[], core),
        ("mid", &["core"], mid),
        ("app", &["mid"], app),
    ];
    write_rust_workspace_fixture(&fixture, units);
    let mut handoff = fixture.handoff();
    let manifest = fixture.root.join("Cargo.toml");
    let first = handoff.build_rust_workspace(&manifest, "app").unwrap();
    // 3 sliced bytes, 4 UTF-8 bytes, 'x' and NUL, bias, 10 and 3
    // from the aliased array, 4 array elements, and 'B'.
    assert_eq!(interpret_rust_workspace_fixture(&fixture, units), 211);
    assert_eq!(exit_code(&first.executable), 211);
    fixture.assert_calls(3, 1);

    let changed = core.replace("fn bias() -> i32 { 1 }", "fn bias() -> i32 { 3 }");
    write_workspace_file(&fixture.root, "core/src/lib.rs", &changed);
    let rebuilt = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(rebuilt.rebuilt, [("core".into(), DirtyReason::BodyOnly)]);
    assert_eq!(rebuilt.llvm_invocations, 0);
    assert!(rebuilt.relinked);
    assert_eq!(interpret_rust_workspace_fixture(&fixture, units), 213);
    assert_eq!(exit_code(&rebuilt.executable), 213);
    fixture.assert_calls(1, 1);

    for (invalid, expected) in [
        (
            mid.replace("data: &[u8]", "data: &[u64]"),
            "Slice(U64, false)",
        ),
        (
            format!("{mid} pub fn escape() -> &[u8] {{ let local = [1u8]; &local }}"),
            "a returned view must borrow an input or a static literal",
        ),
    ] {
        write_workspace_file(&fixture.root, "mid/src/lib.rs", &invalid);
        let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_heap_owners_share_one_generic_instance() {
    if run_with_native_tools_only("llvm_ir_backend_heap_owners_share_one_generic_instance") {
        return;
    }
    let fixture = Fixture::new();
    let core = r#"
        pub trait Score { fn score(&self) -> i64; }
        pub struct Item { pub value: i64 }
        impl Score for Item { fn score(&self) -> i64 { self.value } }
        impl Item { pub fn score(&self) -> i64 { 99 } }
        pub struct Bundle<T> { pub values: Vec<T>, pub boxed: Box<T>, pub text: String }
        pub fn bytes(value: &String) -> &[u8] { value.as_bytes() }
        pub fn build<T: Score>(
            mut values: Vec<T>, boxed: Box<T>, item: T, items: &[T], mut text: String,
        ) -> (Bundle<T>, i64) {
            let item_score = item.score();
            let mut score = items[0].score();
            let was_empty = values.is_empty();
            values.push(item);
            if was_empty { score += 1; }
            score += match values.pop() { Some(_) => item_score, None => 90 };
            text.push_str("é");
            text.push_str("!");
            (Bundle { values: values, boxed: boxed, text: text }, score)
        }
    "#;
    let left = r#"
        pub fn run(seed: i64) -> i64 {
            let mut values = Vec::new();
            values.push(core::Item { value: 0i64 });
            let mut i = 1i64;
            while i < 9 {
                values.push(core::Item { value: i });
                i += 1;
            }
            let mut boxed = Box::new(core::Item { value: seed });
            boxed.value = seed + 2;
            let items = [core::Item { value: seed }];
            let (mut result, score) = core::build(
                values, boxed, core::Item { value: 7 }, &items, String::from("a"),
            );
            result.values.as_mut_slice()[0].value = 4;
            let word = result.text.as_str();
            let bytes = core::bytes(&result.text);
            if bytes[1] != 195 { return 110; }
            let sum = score + (result.values.len() as i64) + result.values.as_slice()[8].value
                + result.values[0].value + (*result.boxed).value + (word.len() as i64)
                + 1;
            drop(result.values);
            drop(result.boxed);
            drop(result.text);
            sum
        }
    "#;
    let right = r#"
        use core::Item;
        pub fn run(seed: i64) -> i64 {
            let mut values: Vec<Item> = Vec::new();
            let mut text = String::new();
            if !text.is_empty() { return 100; }
            let mut nested = Vec::<Box<i64>>::new();
            nested.push(Box::new(1));
            nested.push(Box::new(2));
            let popped = match nested.pop() { Some(boxed) => *boxed, None => 99 };
            if popped != 2 { return 101; }
            if *Box::new(9i64) != 9 { return 102; }
            text.push_str("");
            text.push_str("a");
            let items = [Item { value: seed }];
            let empty = match values.pop() { Some(_) => 100i64, None => 0 };
            let (result, score) = core::build::<Item>(
                values, Box::new(Item { value: seed }), Item { value: 7 },
                &items[..], text,
            );
            let borrowed = &result.boxed;
            empty + borrowed.value + score + (result.text.len() as i64)
        }
    "#;
    let app = r#"fn main() -> i32 { (left::run(3) + right::run(4)) as i32 }"#;
    let units: &[(&str, &[&str], &str)] = &[
        ("core", &[], core),
        ("left", &["core"], left),
        ("right", &["core"], right),
        ("app", &["left", "right"], app),
    ];
    write_rust_workspace_fixture(&fixture, units);
    let mut handoff = fixture.handoff();
    let result = handoff
        .build_rust_workspace(&fixture.root.join("Cargo.toml"), "app")
        .unwrap();
    // Left: score 10, len 9, elements 8 and 4, box 5, string 4, byte check 1.
    // Right: box 4, score 12 (starts empty), string 4.
    assert_eq!(interpret_rust_workspace_fixture(&fixture, units), 61);
    assert_eq!(exit_code(&result.executable), 61);
    assert_eq!(result.llvm_invocations, 1);
    assert_eq!(result.instantiations.len(), 1);
    let key = result.instantiations.keys().next().unwrap();
    assert_eq!(key.declaration_id, "core::build");
    assert_eq!(key.type_arguments, ["core::Item"]);
    fixture.assert_calls(5, 1);
}

#[test]
fn llvm_ir_backend_collection_bounds_trap() {
    use std::os::unix::process::ExitStatusExt;

    if run_with_native_tools_only("llvm_ir_backend_collection_bounds_trap") {
        return;
    }
    let fixture = Fixture::new();
    let core = "
        pub fn read(items: &[u8], at: usize) -> u8 { items[at] }
        pub fn range(items: &[u8], lo: usize, hi: usize) -> usize { (&items[lo..hi]).len() }
        pub fn write(items: &mut [u8], at: usize) { items[at] = 0; }
    ";
    let units: &[(&str, &[&str], &str)] = &[("core", &[], core), ("app", &["core"], "")];
    write_rust_workspace_fixture(&fixture, units);
    let mut handoff = fixture.handoff();
    for body in [
        "core::read(b\"xy\", 2) as i32",
        "core::range(b\"xy\", 2, 1) as i32",
        "core::range(b\"xy\", 0, 3) as i32",
        "let mut values = [1u8; 2]; core::write(&mut values, 2); 0",
        "let values = Vec::<u64>::new(); values[0] as i32",
    ] {
        write_workspace_file(
            &fixture.root,
            "app/src/main.rs",
            &format!("fn main() -> i32 {{ {body} }}"),
        );
        let output = handoff
            .build_rust_workspace(&fixture.root.join("Cargo.toml"), "app")
            .unwrap();
        let status = Command::new(output.executable).status().unwrap();
        #[cfg(target_arch = "x86_64")]
        assert_eq!(status.signal(), Some(4), "{body}: {status}");
        #[cfg(target_arch = "aarch64")]
        assert_eq!(status.signal(), Some(5), "{body}: {status}");
        assert!(
            matches!(
                evaluate_rust_workspace_fixture(&fixture, units),
                Err(laminaria_ir::interpreter::EvalError::InvalidValue(message))
                    if message.contains("out of bounds")
            ),
            "{body}"
        );
    }
}

#[test]
fn llvm_ir_backend_step_23g_cfg_derives_macros_and_feature_invalidation() {
    if run_with_native_tools_only(
        "llvm_ir_backend_step_23g_cfg_derives_macros_and_feature_invalidation",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let core = r#"
        #[cfg(test)] mod absent;
        #[cfg(not(target_os = "linux"))] use missing::Item;
        #[cfg(target_os = "linux")]
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub struct Score { pub raw: i32 }
        #[derive(Clone, PartialEq, Eq)]
        pub enum Packet { Empty, Item(Score) }

        #[cfg(all(feature = "flavor", feature = "boost", not(test)))]
        fn bonus() -> i32 { 10 }
        #[cfg(all(feature = "flavor", feature = "extra", not(feature = "boost")))]
        fn bonus() -> i32 { 20 }
        #[cfg(any(feature = "bad", target_os = "windows"))]
        impl Score { fn unsupported() { unknown!(); } }
        #[cfg(all(target_os = "linux", not(feature = "bad")))]
        impl Score { pub fn value(&self) -> i32 { self.raw } }

        #[macro_export]
        macro_rules! packet {
            () => { $crate::Packet::Empty };
            ($t:ty; $i:ident; $($x:expr),+) => {{
                let $i: $t = 0 $(+ $x)*;
                $crate::Packet::Item($crate::Score { raw: $i })
            }};
        }
        macro_rules! add {
            ($($x:expr),*) => { 0 $(+ $x)* };
        }
        macro_rules! sum_fn {
            ($name:ident) => { pub fn $name() -> i32 { add!() + bonus() + bias() } };
        }
        sum_fn!(base);
        fn bias() -> i32 { 1 }
    "#;
    let mid = r#"
        use core::packet as from_core;
        pub fn packet(value: i32) -> core::Packet { from_core!(i32; payload; value, 2) }
        pub fn empty() -> core::Packet { core::packet!() }
        pub fn base() -> i32 { core::base() }
        pub fn payload(packet: core::Packet) -> i32 {
            match packet {
                core::Packet::Item(score) => score.value(),
                core::Packet::Empty => 0,
            }
        }
    "#;
    let app = r#"
        #[derive(Clone, PartialEq, Eq)]
        struct Owner { values: Vec<Box<i32>>, label: String }
        fn main() -> i32 {
            #[cfg(test)] missing!();
            #[cfg(all())] let value = mid::packet(
                #[cfg(feature = "normal")] 3,
                #[cfg(not(feature = "normal"))] 4,
            );
            #[cfg(any())] { return unknown; }
            let mut data = Vec::new();
            data.push(Box::new(8));
            let original = Owner { values: data, label: String::from("λ") };
            let mut cloned = original.clone();
            if cloned != original { return 220; }
            *cloned.values[0] = 9;
            if original == cloned { return 221; }
            if value.clone() != value { return 222; }
            if value == mid::empty() { return 223; }
            if value == mid::packet(0) { return 224; }
            mid::payload(value.clone()) + mid::base() + *original.values[0]
        }
    "#;
    let units: &[(&str, &[&str], &str)] = &[
        ("core", &[], core),
        ("mid", &["core"], mid),
        ("app", &["mid"], app),
    ];
    write_rust_workspace_fixture(&fixture, units);
    let root = &fixture.root;
    write_workspace_file(
        root,
        "core/Cargo.toml",
        r#"
        [package]
        name = "core"
        [features]
        default = ["bad"]
        bad = []
        boost = []
        extra = []
        flavor = []
    "#,
    );
    write_workspace_file(
        root,
        "mid/Cargo.toml",
        r#"
        [package]
        name = "mid"
        [dependencies]
        core = { path = "../core", default-features = false, features = ["flavor"] }
        [features]
        boost = ["core/boost"]
        extra = ["core/extra"]
    "#,
    );
    write_workspace_file(
        root,
        "app/Cargo.toml",
        r#"
        [package]
        name = "app"
        [dependencies]
        mid = { path = "../mid" }
        [features]
        default = ["normal"]
        normal = ["mid/boost"]
        alternative = ["mid/extra"]
    "#,
    );
    let manifest = root.join("Cargo.toml");
    let normal: &[(&str, &[&str])] = &[
        ("core", &["boost", "flavor"]),
        ("mid", &["boost"]),
        ("app", &["default", "normal"]),
    ];
    let alternative: &[(&str, &[&str])] = &[
        ("core", &["extra", "flavor"]),
        ("mid", &["extra"]),
        ("app", &["alternative"]),
    ];
    let assert_output = |result: &BuildResult, cfg, expected| {
        assert_eq!(
            evaluate_configured_workspace_fixture(&fixture, units, cfg).unwrap(),
            expected
        );
        assert_eq!(exit_code(&result.executable), expected);
    };
    let mut handoff = fixture.handoff();
    let first = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_output(&first, normal, 24);
    fixture.assert_calls(3, 1);

    let core = core.replace("fn bias() -> i32 { 1 }", "fn bias() -> i32 { 2 }");
    write_workspace_file(root, "core/src/lib.rs", &core);
    let body = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(body.rebuilt, [("core".into(), DirtyReason::BodyOnly)]);
    assert_eq!(body.llvm_invocations, 0);
    assert!(body.relinked);
    assert_output(&body, normal, 25);
    fixture.assert_calls(1, 1);

    let core = core.replace("let $i: $t = 0", "let $i: $t = 1");
    write_workspace_file(root, "core/src/lib.rs", &core);
    let expanded = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(expanded.rebuilt, [("mid".into(), DirtyReason::BodyOnly)]);
    assert_output(&expanded, normal, 26);
    fixture.assert_calls(1, 1);

    let request = RustWorkspaceFeatures {
        default_features: false,
        features: ["alternative".into()].into(),
    };
    let switched = handoff
        .build_rust_workspace_with_features(&manifest, "app", &request)
        .unwrap();
    assert_output(&switched, alternative, 37);
    fixture.assert_calls(3, 1);
    let reused = handoff
        .build_rust_workspace_with_features(&manifest, "app", &request)
        .unwrap();
    assert_eq!(reused.executable, switched.executable);
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_step_23g_for_closure_combinators_share_one_a7_instance() {
    if run_with_native_tools_only(
        "llvm_ir_backend_step_23g_for_closure_combinators_share_one_a7_instance",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let core = r#"
        #[cfg(all(feature = "accept_left", feature = "accept_right"))]
        pub fn run<T>(item: T, slice: &[i32], seed: i32) -> (T, i32) {
            let mut total = 0;
            for i in 1..5 {
                if i == 2 { continue; }
                if i == 4 { break; }
                total += i;
            }
            for i in 254u8..=255u8 { total += (i as i32) - 253; }
            for i in 3..=2 { total += i + 130; }
            for x in slice { total += *x; }
            let mut values = Vec::new();
            values.push(1);
            values.push(2);
            values.push(3);
            for x in &values {
                if *x == 1 { continue; }
                if *x == 3 { break; }
                total += *x;
            }
            let item = match Some(item).map(|x| x) { Some(x) => x, None => loop {} };
            let mut calls = 0;
            let some = Some(seed).unwrap_or({ calls += 1; 100 });
            let none = None.unwrap_or_else(|| { calls += 2; 5 });
            let eager = None.unwrap_or(4);
            let inferred = Err(2).unwrap_or_else(|x| x + 2);
            if eager != inferred { return (item, 130); }
            let kept = Some(3).unwrap_or_else(|| { calls += 100; 50 });
            let good: Result<i32, i32> = Ok(some);
            let good = good.map(move |x| x + total).map_err(|x| x + 1);
            let bad: Result<i32, i32> = Err(2);
            let bad = bad.map(|x| { calls += 100; x })
                .map_err(|x| x + none)
                .unwrap_or_else(|err| err + kept);
            let good = good.unwrap_or_else(|err| err + 90);
            let direct = (move |x: i32| x + seed)(1);
            (item, good + bad + calls + direct)
        }
    "#;
    let left = r#"
        pub fn score() -> i32 {
            let (item, result) = core::run(2u64, &[3, 5], 3);
            (item as i32) + result
        }
    "#;
    let right = r#"
        pub fn score() -> i32 {
            let (item, result) = core::run::<u64>(4, &[4, 5], 4);
            (item as i32) + result
        }
    "#;
    let app = "fn main() -> i32 { left::score() + right::score() }";
    let units: &[(&str, &[&str], &str)] = &[
        ("core", &[], core),
        ("left", &["core"], left),
        ("right", &["core"], right),
        ("app", &["left", "right"], app),
    ];
    write_rust_workspace_fixture(&fixture, units);
    let root = &fixture.root;
    write_workspace_file(
        root,
        "core/Cargo.toml",
        r#"
        [package]
        name = "core"
        [features]
        accept_left = []
        accept_right = []
    "#,
    );
    for (name, feature) in [("left", "accept_left"), ("right", "accept_right")] {
        write_workspace_file(
            root,
            &format!("{name}/Cargo.toml"),
            &format!(
                r#"
            [package]
            name = "{name}"
            [dependencies]
            core = {{ path = "../core", features = ["{feature}"] }}
        "#
            ),
        );
    }
    let mut handoff = fixture.handoff();
    let manifest = root.join("Cargo.toml");
    let result = handoff.build_rust_workspace(&manifest, "app").unwrap();
    // The left and right totals before mapping are 17 and 18. Each
    // contributes its seed, 10 from the error path, 3 eager/lazy effects,
    // and its seed plus 1 from the immediate closure.
    assert_eq!(
        evaluate_configured_workspace_fixture(
            &fixture,
            units,
            &[("core", &["accept_left", "accept_right"])],
        )
        .unwrap(),
        83
    );
    assert_eq!(exit_code(&result.executable), 83);
    assert_eq!(result.llvm_invocations, 1);
    assert_eq!(result.instantiations.len(), 1);
    let key = result.instantiations.keys().next().unwrap();
    assert_eq!(key.declaration_id, "core::run");
    assert_eq!(key.type_arguments, ["u64"]);
    fixture.assert_calls(5, 1);

    for (invalid, diagnostic) in [
        ("fn main() -> i32 { unknown!() }", "undefined macro"),
        (
            "#[cfg(any(unix, unknown()))] fn main() -> i32 { 1 }",
            "unsupported cfg combinator",
        ),
        (
            "#[cfg(not(unix, test))] fn main() -> i32 { 1 }",
            "requires exactly one predicate",
        ),
        (
            "fn main() -> i32 { #[cfg(feature = 42)] let x = 1; 0 }",
            "expected string literal",
        ),
        (
            "fn main() -> i32 { let value: Option<i32> = Some(1); value.map(|x: bool| x).unwrap_or(0) }",
            "closure parameter type",
        ),
    ] {
        write_workspace_file(&fixture.root, "app/src/main.rs", invalid);
        let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
        assert!(error.to_string().contains(diagnostic), "{error}");
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_leaf_workspace_exports_and_body_only_rebuild() {
    if run_with_native_tools_only("llvm_ir_backend_leaf_workspace_exports_and_body_only_rebuild") {
        return;
    }
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let manifest = fixture.root.join("Cargo.toml");
    let core = r##"
        #![deny(missing_docs)]
        #![allow(dead_code)]
        #![warn(unused_imports)]
        #![expect(unused_imports)]
        #![doc = "Column storage types."]
        pub(crate) mod internal {
            pub(crate) const HIDDEN: usize = 1;
            pub(crate) struct Hidden(pub u32);
            pub(crate) enum PrivateTag { One }
            pub(crate) trait PrivateKernel { fn run(&self) -> i32; }
            pub(crate) type PrivateAlias = i32;
            pub(crate) static PRIVATE_STATIC: i32 = 1;
            pub(crate) fn private_fn() -> i32 { nested::local() as i32 }
            pub mod nested {
                pub(super) const EXTRA: usize = 2;
                pub(super) use self::EXTRA as OFFSET;
                pub(self) const SAME_MODULE: usize = 1;
                pub(super) fn local() -> usize { SAME_MODULE }
            }
            #[doc = "Default chunk length."]
            pub const DEFAULT_CHUNK_SIZE: usize = HIDDEN + nested::OFFSET + 1;
            pub const HEADER: &'static [u8] = &[3, 4, 5];
            pub const LABEL: &'static str = "alopex";
            pub const ACTIVE: bool = HIDDEN < DEFAULT_CHUNK_SIZE;
            pub static FIXED: i32 = 7;
            pub static FILE_TAG: &'static str = LABEL;
            pub fn fixed_ref() -> &'static i32 { &FIXED }
            #[non_exhaustive]
            pub enum CoreError { Invalid }
            pub type Result<T> = Result<T, CoreError>;
            #[repr(transparent)]
            #[derive(Clone, Copy, PartialEq, Eq)]
            pub struct ColumnId(pub u32);
            impl ColumnId {
                #[inline]
                #[must_use]
                pub fn raw(&self) -> u32 { self.0 }
            }
            pub struct ScalarKernel;
            impl ScalarKernel {
                #[inline(never)]
                #[cold]
                #[track_caller]
                pub fn bias(&self) -> i32 { 2 }
            }
            pub struct Scratch(pub(super) i32);
            pub(super) use self::PrivateAlias as InternalResult;
            #[inline(always)]
            #[must_use = "use the prefix"]
            #[allow(dead_code)]
            #[warn(unused_variables)]
            #[deny(unused_must_use)]
            #[expect(unused_variables)]
            pub fn slice_prefix<'a, 'b: 'a>(buf: &'a [u8], n: usize) -> &'a [u8] where 'a: 'b {
                &buf[..n]
            }
            pub fn add(id: ColumnId) -> Result<i32> { Ok(id.raw() as i32 + 5) }
        }
        pub use crate::internal::{
            ColumnId, ScalarKernel, CoreError, Result, DEFAULT_CHUNK_SIZE,
            HEADER, LABEL, ACTIVE, FIXED, FILE_TAG, fixed_ref, slice_prefix, add as score,
        };
        pub(crate) use crate::internal::PrivateAlias as HiddenAlias;
        pub fn same_crate() -> i32 {
            let scratch = internal::Scratch(internal::private_fn());
            let n: HiddenAlias = scratch.0;
            let another: internal::InternalResult = n;
            another
        }
    "##;
    let dataframe = r"
        use alopex_core::{
            self as storage, ACTIVE, ColumnId, DEFAULT_CHUNK_SIZE, FIXED, FILE_TAG,
            HEADER, LABEL, Result, ScalarKernel, slice_prefix,
        };
        fn read_fixed(value: &i32) -> i32 { *value }
        pub fn read() -> i32 {
            let id = ColumnId(8);
            let copied = id.clone();
            let ColumnId(raw) = copied;
            if id != copied { return 0; }
            let ids: [u32; DEFAULT_CHUNK_SIZE] = [raw; DEFAULT_CHUNK_SIZE];
            let result: Result<i32> = storage::score(ColumnId(ids[1]));
            let prefix = slice_prefix(HEADER, 2);
            let kernel = ScalarKernel;
            if ACTIVE {
                result.unwrap_or_else(|_| 0) + prefix[1] as i32 + LABEL.len() as i32
                    + read_fixed(&FIXED) + *storage::fixed_ref() - FIXED + kernel.bias() + storage::same_crate()
                    + FILE_TAG.len() as i32 - LABEL.len() as i32
            } else { 0 }
        }
    ";
    let app = "fn main() -> i32 { alopex_dataframe::read() }";
    let units = [
        ("alopex_core", &[][..], core),
        ("alopex_dataframe", &["alopex_core"][..], dataframe),
        ("app", &["alopex_dataframe"][..], app),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let write = |path, content| write_workspace_file(&fixture.root, path, content);
    write(
        "Cargo.toml",
        r#"
        [workspace]
        members = ["alopex_core", "alopex_dataframe", "app"]
        [workspace.package]
        version = "0.1.0"
        edition = "2021"
        license = "MIT"
        repository = "https://example.invalid/alopex"
        [workspace.dependencies]
        alopex-core = { path = "alopex_core" }
        [profile.release]
        opt-level = 2
        [patch.crates-io]
        unused-patch = { path = "unused-patch" }
    "#,
    );
    write(
        "alopex_core/Cargo.toml",
        r#"
        [package]
        name = "alopex-core"
        version.workspace = true
        edition.workspace = true
        license.workspace = true
        repository.workspace = true
        [dev-dependencies]
        unused-dev = "1"
        [[bench]]
        name = "columnar"
        harness = false
    "#,
    );
    write(
        "alopex_dataframe/Cargo.toml",
        r#"
        [package]
        name = "alopex-dataframe"
        version.workspace = true
        edition.workspace = true
        license.workspace = true
        repository.workspace = true
        [dependencies]
        alopex-core.workspace = true
    "#,
    );
    write("app/Cargo.toml", "[package]\nname = 'app'\n[dependencies]\nalopex-dataframe = { path = '../alopex_dataframe' }");

    let first = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(exit_code(&first.executable), 33);
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 33);
    fixture.assert_calls(3, 1);

    let changed = core.replace("as i32 + 5", "as i32 + 6");
    write("alopex_core/src/lib.rs", &changed);
    let rebuild = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(exit_code(&rebuild.executable), 34);
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 34);
    assert_eq!(
        rebuild.rebuilt,
        [("alopex_core".into(), DirtyReason::BodyOnly)]
    );
    assert_eq!(rebuild.llvm_invocations, 0);
    fixture.assert_calls(1, 1);

    for invalid in [
        "pub fn read() -> i32 { alopex_core::internal::private_fn() }",
        "use alopex_core::HiddenAlias; pub fn read() -> i32 { 0 }",
        "pub fn read() -> i32 { alopex_core::internal::HIDDEN as i32 }",
        "pub fn read() -> i32 { alopex_core::internal::PRIVATE_STATIC }",
        "pub fn read() -> i32 { alopex_core::internal::add(alopex_core::ColumnId(1)).unwrap_or_else(|_| 0) }",
    ] {
        write("alopex_dataframe/src/lib.rs", invalid);
        let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
        assert!(error.to_string().contains("private item"), "{error}");
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_glob_reexports_and_aliases_share_one_instantiation() {
    if run_with_native_tools_only(
        "llvm_ir_backend_glob_reexports_and_aliases_share_one_instantiation",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let core = r"
        pub mod api {
            pub struct SegmentId(pub u64);
            pub struct ScalarKernel;
            pub trait Score { fn score(&self) -> u64; }
            impl Score for SegmentId { fn score(&self) -> u64 { self.0 } }
            impl<'a> Score for ScalarKernel { fn score(&'a self) -> u64 { 5 } }
            pub type Measured<T> = core::result::Result<T, i32>;
            pub fn adjustment() -> u64 { 2 }
            pub fn measure<'a, T: Score + 'a>(value: Measured<T>) -> u64 where T: 'a {
                match value { Ok(value) => value.score() + ScalarKernel.score(), Err(_) => 0 }
            }
            pub mod sub {
                pub struct View<'a, 'b: 'a> { pub bytes: &'a [u8], pub other: &'b [u8] }
                pub enum Bytes<'a> { One(&'a [u8]) }
                pub type Alias<'a> = &'a [u8];
            }
        }
    ";
    let facade = "mod bridge { pub use core::api::*; } pub use crate::bridge::*;";
    let left = r"
        use core::api::{self, SegmentId as Id, sub::{Alias, Bytes, View}};
        pub fn run() -> u64 {
            let data: Alias<'static> = &[97, 98, 99];
            let view = View { bytes: data, other: data };
            let bytes = Bytes::One(view.bytes);
            let n = match bytes { Bytes::One(buf) => buf.len() };
            let value: api::Measured<Id> = Ok(Id(11));
            api::measure(value) + n as u64
        }
    ";
    let right = r"
        use facade::*;
        pub fn run() -> u64 {
            let data: sub::Alias<'static> = &[1, 2, 3];
            let value: Measured<SegmentId> = Ok(SegmentId(13));
            let id = match SegmentId(2) { SegmentId(value) => value };
            measure::<SegmentId>(value) + id + ScalarKernel.score() - data.len() as u64 - adjustment()
        }
    ";
    let app = "fn main() -> i32 { (left::run() + right::run()) as i32 }";
    let units = [
        ("core", &[][..], core),
        ("facade", &["core"][..], facade),
        ("left", &["core"][..], left),
        ("right", &["facade"][..], right),
        ("app", &["left", "right"][..], app),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let manifest = fixture.root.join("Cargo.toml");
    let first = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(exit_code(&first.executable), 39);
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 39);
    assert_eq!(first.llvm_invocations, 1);
    assert_eq!(first.instantiations.len(), 1);
    let key = first.instantiations.keys().next().unwrap();
    assert_eq!(key.declaration_id, "core::api::measure");
    assert_eq!(key.type_arguments, ["core::api::SegmentId"]);
    fixture.assert_calls(6, 1);

    for (invalid, expected) in [
        ("use facade::sub::Missing; pub fn run() -> u64 { 0 }", "unknown or private item"),
        ("pub fn run() -> u64 { core::api::measure::<facade::SegmentId>(Ok(facade::SegmentId(1))) }", "unknown name 'core"),
    ] {
        write_workspace_file(&fixture.root, "right/src/lib.rs", invalid);
        let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_resolved_exports_and_instance_keys_keep_declaration_owners() {
    let fixture = Fixture::new();
    let app = "use facade::{Token, apply}; fn main() -> i32 { apply(Token(23)).0 }";
    let first = [
        (
            "origin",
            &[][..],
            "mod implementation {
             pub struct Word(pub i32);
             pub fn identity<T>(value: T) -> T { value }
         }
         pub use implementation::{Word, identity};",
        ),
        (
            "facade",
            &["origin"][..],
            "pub use origin::{Word as Token, identity as apply};",
        ),
        ("app", &["facade"][..], app),
    ];
    let reordered = [
        (
            "origin",
            &[][..],
            "pub use implementation::{identity, Word};
         mod implementation {
             pub fn identity<T>(value: T) -> T { value }
             pub struct Word(pub i32);
         }",
        ),
        (
            "facade",
            &["origin"][..],
            "mod relay { pub use origin::*; }
         pub use relay::{identity as apply, Word as Token};",
        ),
        ("app", &["facade"][..], app),
    ];
    let lower = |units: &[(&str, &[&str], &str)]| {
        write_rust_workspace_fixture(&fixture, units);
        lower_workspace_fixture(&fixture, units, &[])
    };
    let first = lower(&first);
    let reordered = lower(&reordered);
    for graph in [&first, &reordered] {
        let (facade, _) = &graph.units[1];
        assert_eq!(
            facade.exports["facade::Token"],
            "origin::implementation::Word"
        );
        assert_eq!(
            facade.value_exports["facade::Token"],
            "origin::implementation::Word"
        );
        assert_eq!(
            facade.value_exports["facade::apply"],
            "origin::implementation::identity"
        );
        let key = graph.instances.keys().next().unwrap();
        assert_eq!(key.declaration_id, "origin::implementation::identity");
        assert_eq!(key.type_arguments, ["origin::implementation::Word"]);
    }
    assert_eq!(
        first.instances.keys().collect::<Vec<_>>(),
        reordered.instances.keys().collect::<Vec<_>>()
    );
    assert_eq!(evaluate_lowered_workspace(first).unwrap(), 23);
    assert_eq!(evaluate_lowered_workspace(reordered).unwrap(), 23);
}

#[test]
fn llvm_ir_backend_glob_shadowing_is_independent_of_import_order() {
    const TEST: &str = "llvm_ir_backend_glob_shadowing_is_independent_of_import_order";
    if run_with_native_tools_only(TEST) {
        return;
    }
    let fixture = Fixture::new();
    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    for (imports, definition, expected) in [
        ("use a::*;", "fn val() -> i32 { 3 }", 3),
        ("use a::*; use b::val;", "", 5),
        ("use b::val; use a::*;", "", 5),
        ("use a::*; use b::*; use c::val;", "", 9),
    ] {
        let source = format!(
            "mod a {{ pub fn val() -> i32 {{ 1 }} }}
             mod b {{ pub fn val() -> i32 {{ 5 }} }}
             mod c {{ pub fn val() -> i32 {{ 9 }} }}
             {imports} {definition} fn main() -> i32 {{ val() }}"
        );
        let units = [("app", &[][..], source.as_str())];
        write_rust_workspace_fixture(&fixture, &units);
        assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), expected);
        let built = handoff.build_rust_workspace(&manifest, "app").unwrap();
        assert_eq!(exit_code(&built.executable), expected);
    }
}

#[test]
fn llvm_ir_backend_glob_reexports_follow_explicit_bindings_through_chains() {
    const TEST: &str = "llvm_ir_backend_glob_reexports_follow_explicit_bindings_through_chains";
    if run_with_native_tools_only(TEST) {
        return;
    }
    let fixture = Fixture::new();
    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    let core = "pub mod a { pub fn v() -> i32 { 1 } }
                pub mod b { pub fn v() -> i32 { 7 } }";
    let downstream = "mod bridge { pub use facade::*; }
                      pub use self::bridge::v;";
    for facade in [
        "pub use core2::a::*; pub use core2::b::v;",
        "pub use core2::b::v; pub use core2::a::*;",
        "pub use self::first::*;
         mod first { pub use core2::a::*; pub use super::cycle::*; pub use super::second::v; }
         mod second { pub use core2::b::*; }
         mod cycle { pub use super::first::*; }",
    ] {
        let units = [
            ("core2", &[][..], core),
            ("facade", &["core2"][..], facade),
            ("downstream", &["facade"][..], downstream),
            (
                "app",
                &["facade", "downstream"][..],
                "fn main() -> i32 { facade::v() + downstream::v() }",
            ),
        ];
        write_rust_workspace_fixture(&fixture, &units);
        assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 14);
        let built = handoff.build_rust_workspace(&manifest, "app").unwrap();
        assert_eq!(exit_code(&built.executable), 14);
    }
}

#[test]
fn llvm_ir_backend_glob_ambiguity_is_reported_only_on_use() {
    const TEST: &str = "llvm_ir_backend_glob_ambiguity_is_reported_only_on_use";
    if run_with_native_tools_only(TEST) {
        return;
    }
    let fixture = Fixture::new();
    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    let facade = "
        mod a { pub fn v() -> i32 { 1 } pub fn same() -> i32 { 11 } pub type Mark = i32; }
        mod b { pub fn v() -> i32 { 2 } pub use super::a::same; pub type Mark = i64; }
        mod bridge { use super::a::*; pub use super::b::*; pub use super::a::*; }
        pub use self::bridge::*;
    ";
    let app = "use facade::*; fn main() -> i32 { same() }";
    let units = [("facade", &[][..], facade), ("app", &["facade"][..], app)];
    write_rust_workspace_fixture(&fixture, &units);
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 11);
    let built = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(exit_code(&built.executable), 11);
    fixture.assert_calls(2, 1);

    for (source, expected) in [
        (
            "fn main() -> i32 { facade::v() }",
            "ambiguous glob import 'facade::v'",
        ),
        (
            "use facade::*; fn main() -> i32 { v() }",
            "ambiguous glob import 'v'",
        ),
        (
            "use facade::v; fn main() -> i32 { 0 }",
            "ambiguous glob import 'facade::v'",
        ),
        (
            "fn main() -> i32 { let value: facade::Mark = 3; value }",
            "ambiguous glob import 'facade::Mark'",
        ),
        (
            "mod a { pub fn v() -> i32 { 1 } } mod b { pub fn v() -> i32 { 2 } }
             use a::*; use b::*; fn main() -> i32 { v() }",
            "ambiguous glob import 'v'",
        ),
        (
            "mod a { pub fn v() -> i32 { 1 } } mod b { pub fn v() -> i32 { 2 } }
             use a::v; use b::v; fn main() -> i32 { 0 }",
            "duplicate import 'v'",
        ),
    ] {
        write_workspace_file(&fixture.root, "app/src/main.rs", source);
        let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_glob_shadowing_is_per_namespace() {
    const TEST: &str = "llvm_ir_backend_glob_shadowing_is_per_namespace";
    if run_with_native_tools_only(TEST) {
        return;
    }
    let fixture = Fixture::new();
    let units = [(
        "app",
        &[][..],
        "
        mod types { pub type Token = i32; }
        mod values { pub fn Count() -> i32 { 7 } }
        use types::*;
        use values::*;
        use self::explicit::Count;
        mod explicit { pub type Count = i32; }
        fn Token() -> i32 { 5 }
        fn main() -> i32 {
            let token: Token = Token();
            let count: Count = Count();
            token + count
        }
    ",
    )];
    write_rust_workspace_fixture(&fixture, &units);
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 12);
    let built = fixture
        .handoff()
        .build_rust_workspace(&fixture.root.join("Cargo.toml"), "app")
        .unwrap();
    assert_eq!(exit_code(&built.executable), 12);
    fixture.assert_calls(1, 1);
}

#[test]
fn llvm_ir_backend_leaf_workspace_rejects_privacy_and_const_counterexamples() {
    if run_with_native_tools_only(
        "llvm_ir_backend_leaf_workspace_rejects_privacy_and_const_counterexamples",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let core = r"
        pub mod columns {
            pub(crate) type Internal = i32;
            pub(crate) struct Hidden;
            pub(crate) enum HiddenTag { One }
            pub(crate) trait HiddenKernel { fn run(&self) -> i32; }
            pub(crate) static COUNT: i32 = 5;
            pub(crate) const BASE: i32 = 3;
            pub(crate) use self::COUNT as CRATE_COUNT;
            pub struct ColumnId(pub(crate) i32, pub i32);
            impl ColumnId {
                pub(crate) fn internal(&self) -> i32 { self.0 }
                pub fn visible(&self) -> i32 { self.internal() + self.1 }
            }
            pub fn make() -> ColumnId { ColumnId(CRATE_COUNT, BASE) }
            pub fn value() -> i32 { make().visible() }
        }
    ";
    let units = [
        ("core", &[][..], core),
        (
            "app",
            &["core"][..],
            "fn main() -> i32 { core::columns::value() }",
        ),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let manifest = fixture.root.join("Cargo.toml");
    let first = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(exit_code(&first.executable), 8);
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 8);
    fixture.assert_calls(2, 1);

    let core_file = "core/src/lib.rs";
    let app_file = "app/src/main.rs";
    let assert_diagnostic =
        |handoff: &mut LlvmHandoff<LlvmIrBackend>, file, input: &str, expected| {
            write_workspace_file(&fixture.root, file, input);
            let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
            fixture.assert_calls(0, 0);
        };
    for name in [
        "Internal",
        "Hidden",
        "HiddenTag",
        "HiddenKernel",
        "COUNT",
        "BASE",
        "CRATE_COUNT",
    ] {
        let app = format!("use core::columns::{name}; fn main() -> i32 {{ 0 }}");
        assert_diagnostic(&mut handoff, app_file, &app, "unknown or private item");
    }
    for (source, expected) in [
        (
            "fn main() -> i32 { core::columns::make().0 }",
            "private field",
        ),
        (
            "fn main() -> i32 { core::columns::ColumnId(1, 2).visible() }",
            "private field",
        ),
        (
            "fn main() -> i32 { core::columns::make().internal() }",
            "method call 'internal'",
        ),
    ] {
        assert_diagnostic(&mut handoff, app_file, source, expected);
    }
    write_workspace_file(&fixture.root, app_file, units[1].2);
    for (extra, expected) in [
        (
            "pub use columns::Hidden as Leaked;",
            "cannot re-export restricted item",
        ),
        (
            "const A: usize = B; const B: usize = A;",
            "cyclic declaration",
        ),
        ("const A: u8 = 255 + 1;", "constant arithmetic overflow"),
        ("pub type Cycle<T> = Cycle<T>;", "cyclic declaration"),
        (
            "pub fn set_static() { columns::COUNT = 4; }",
            "mutable place",
        ),
        (
            "pub struct View<'a> { pub bytes: &'a [u8] }
             pub fn leak<'a>() -> View<'a> {
                 let data = [1u8, 2];
                 View { bytes: &data[..] }
             }",
            "must borrow an input or a static literal",
        ),
    ] {
        assert_diagnostic(
            &mut handoff,
            core_file,
            &format!("{core}\n{extra}"),
            expected,
        );
    }
}

#[test]
fn llvm_ir_backend_step_24b_primitives_patterns_and_body_only_relink() {
    if run_with_native_tools_only(
        "llvm_ir_backend_step_24b_primitives_patterns_and_body_only_relink",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let core = r#"
        pub struct Data { pub ratio: f64, pub marker: char, pub pair: (i8, i16) }
        pub enum Kind { A, B, C }
        pub fn data(x: f32, a: i8, b: i16) -> Data {
            let y: f32 = -x * 0.25_f32 + 1.5;
            let z: f64 = (y as f64 - 1.0) / 0.25;
            Data { ratio: z, marker: 'λ', pair: (a, b) }
        }
        pub fn numbers(a: i128, b: u128, c: u16) -> i32 {
            let result = (a / 4) + (b >> 127) as i128 + c as i128;
            let unsigned = (b / 3) % 7;
            let max: u128 = 340282366920938463463374607431768211455u128;
            let min = -170141183460469231731687303715884105728i128;
            let f = (result as f64 + unsigned as f64) as f32;
            let zero = f - f;
            let nan = zero / zero;
            let huge = 1.0_f64 / zero as f64;
            if max != b { return 100; }
            if min != i128::MIN { return 101; }
            if (huge as u16) != 65535 { return 102; }
            if ((-huge) as i8) != -128 { return 103; }
            if (nan as u128) != 0 { return 104; }
            if (97u8 as char) != 'a' { return 111; }
            if ('λ' as u32) != 955 { return 112; }
            if f <= 0.0 { return 105; }
            if f < 5.0 { return 106; }
            if f > 20.0 { return 107; }
            if f >= 21.0 { return 108; }
            if nan == nan { return 109; }
            if nan != nan { (f as i16) as i32 } else { 110 }
        }
        pub fn next(n: &mut i16) -> Option<i16> {
            if *n > 0 {
                let current = *n;
                *n = current - 1;
                Some(current)
            } else { None }
        }
        pub fn guard(count: &mut i16, x: i16) -> bool { *count += 1; x > 1 }
        pub fn bonus() -> i32 { 1 }
    "#;
    let mid = r#"
        use core::{Data, Kind};
        pub fn score(kind: Kind) -> i32 {
            let data = core::data(2.0, -5, 7);
            let n = match data {
                Data { ratio, marker: 'λ', pair: (a, b) } if ratio == 0.0 => b + a as i16,
                Data { marker, .. } if marker > 'a' => 33,
                _ => 34,
            };
            let start = match kind { Kind::A | Kind::B => n, Kind::C => 40 };
            let mut pending = 3i16;
            let mut sum = 0i16;
            while let Some(x) = core::next(&mut pending) {
                if x == 2 { continue; }
                sum += x;
            }
            if let Some(x) = core::next(&mut pending) { sum += x; }
            let guarded = match Some(sum) {
                Some(x) if x < 0 => 45,
                Some(x) if x > 0 => x as i32,
                _ => 46,
            };
            let selected = if let Some(x) = Some(start) { x as i32 } else { 47 };
            let letters = matches!('a', 'x' | 'a') as i32;
            let bound = matches!((1, 6), (1 | 2 | 3, x) if x > 5) as i32;
            let fallback = matches!(Some(1), Some(x) if x > 5) as i32;
            let renamed = match (1, 3) { (x, 0) | (1, x) => x, _ => 0 };
            let mut attempts = 0i16;
            let ordered = matches!((1i16, 2i16), (x, 2) | (1, x) if core::guard(&mut attempts, x));
            if !ordered { return 113; }
            if attempts != 2 { return 114; }
            let Data { pair: (_, last), .. } = core::data(2.0, -5, 7);
            if last != 7 { return 115; }
            selected + guarded + letters + bound + fallback + renamed
                + core::numbers(-16, 340282366920938463463374607431768211455u128, 12)
                + core::bonus()
        }
        pub fn run() -> i32 { score(Kind::B) }
    "#;
    let app = "fn main() -> i32 { mid::run() }";
    let units = [
        ("core", &[][..], core),
        ("mid", &["core"][..], mid),
        ("app", &["mid"][..], app),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    let first = handoff.build_rust_workspace(&manifest, "app").unwrap();
    // 2 from the struct, 4 from the loop, two successful matches,
    // 3 from the second OR alternative, 10 from the wide operands and 1 bonus.
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 22);
    assert_eq!(exit_code(&first.executable), 22);
    fixture.assert_calls(3, 1);

    let edited = core.replace("bonus() -> i32 { 1 }", "bonus() -> i32 { 2 }");
    write_workspace_file(&fixture.root, "core/src/lib.rs", &edited);
    let rebuilt = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(rebuilt.rebuilt, [("core".into(), DirtyReason::BodyOnly)]);
    assert_eq!(rebuilt.llvm_invocations, 0);
    assert!(rebuilt.relinked);
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 23);
    assert_eq!(exit_code(&rebuilt.executable), 23);
    fixture.assert_calls(1, 1);
}

#[test]
fn llvm_ir_backend_step_24b_associated_items_share_one_workspace_instantiation() {
    if run_with_native_tools_only(
        "llvm_ir_backend_step_24b_associated_items_share_one_workspace_instantiation",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let core = r#"
        fn offset() -> u32 { 3 }
        pub trait Base { fn base(&self) -> u32; }
        pub trait Codec: Base {
            type Output;
            const VERSION: u32 = 2;
            fn encode(&self) -> Self::Output;
            fn encoded_plus_ver(&self) -> u32 { self.base() + Self::VERSION + offset() }
        }
        pub struct Item(pub u32);
        impl Codec for Item {
            type Output = u32;
            fn encode(&self) -> Self::Output { self.0 * 2 }
        }
        impl Base for Item { fn base(&self) -> u32 { self.0 + 1 } }
        impl Item {
            pub const MAX: u32 = Self::LIMIT + 2;
            const LIMIT: u32 = 3;
        }
        pub struct Override;
        impl Base for Override { fn base(&self) -> u32 { 1 } }
        impl Codec for Override {
            type Output = i32;
            const VERSION: u32 = 4;
            fn encode(&self) -> Self::Output { 0 }
            fn encoded_plus_ver(&self) -> u32 { Self::VERSION + 3 }
        }
        pub fn score<T>(x: &T) -> T::Output where T: Codec<Output = u32> {
            x.encode() + x.encoded_plus_ver() + x.base() + T::VERSION
        }
    "#;
    let left = r#"
        use core::{Base, Codec, Item};
        struct Foreign;
        impl Base for Foreign { fn base(&self) -> u32 { 1 } }
        impl Codec for Foreign {
            type Output = u32;
            const VERSION: u32 = 8;
            fn encode(&self) -> <Self as Codec>::Output { 4 }
        }
        pub fn run() -> u32 {
            let item = Item(3);
            core::score(&item) + Foreign.encoded_plus_ver() + Item::MAX
        }
    "#;
    let right = r#"
        use core::{Codec, Item, Override};
        pub fn run() -> u32 {
            let item = Item(5);
            core::score::<Item>(&item) + Override.encoded_plus_ver()
        }
    "#;
    let app = "fn main() -> i32 { (left::run() + right::run()) as i32 }";
    let units = [
        ("core", &[][..], core),
        ("left", &["core"][..], left),
        ("right", &["core"][..], right),
        ("app", &["left", "right"][..], app),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    let first = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 74);
    assert_eq!(exit_code(&first.executable), 74);
    assert_eq!(first.llvm_invocations, 1);
    assert_eq!(first.instantiations.len(), 1);
    let key = first.instantiations.keys().next().unwrap();
    assert_eq!(key.declaration_id, "core::score");
    assert_eq!(key.type_arguments, ["core::Item"]);
    fixture.assert_calls(5, 1);

    let unchanged = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(unchanged.llvm_invocations, 0);
    fixture.assert_calls(0, 0);

    for (source, diagnostic) in [
        (
            core.replace(
                "impl Base for Item { fn base(&self) -> u32 { self.0 + 1 } }",
                "",
            ),
            "does not implement supertrait",
        ),
        (
            core.replace(
                "fn encode(&self) -> Self::Output { self.0 * 2 }",
                "fn encode(&self) -> i32 { 0 }",
            ),
            "signature mismatch for trait method",
        ),
    ] {
        write_workspace_file(&fixture.root, "core/src/lib.rs", &source);
        let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
        assert!(error.to_string().contains(diagnostic), "{error}");
        fixture.assert_calls(0, 0);
    }
    write_workspace_file(&fixture.root, "core/src/lib.rs", core);
    let invalid = "pub fn run() -> u32 { let value = core::Override; core::score(&value) as u32 }";
    write_workspace_file(&fixture.root, "right/src/lib.rs", invalid);
    let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
    assert!(
        error.to_string().contains("associated type mismatch"),
        "{error}"
    );
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_step_24c_collections_and_body_only_relink() {
    if run_with_native_tools_only("llvm_ir_backend_step_24c_collections_and_body_only_relink") {
        return;
    }
    let fixture = Fixture::new();
    let core = r#"
        use std::collections::{BTreeMap, HashMap, HashSet};
        use core::{cmp::{min, max as upper, Ordering}, mem::{swap, replace as take}};
        use alloc::vec::Vec;
        use alloc::string::String;
        pub use alloc::collections::BTreeMap as Tree;

        #[derive(PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct Key { pub group: i64, pub name: String }

        pub fn get(map: &BTreeMap<Key, u32>, key: &Key) -> Option<&u32> {
            map.get(key)
        }

        pub fn singleton() -> Tree<Key, u32> {
            let mut map = Tree::new();
            map.insert(Key { group: 3, name: String::from("mid") }, 2u32);
            map
        }

        pub fn run() -> i32 {
            let mut tree = std::collections::BTreeMap::<Key, u32>::new();
            if !tree.is_empty() { return 101; }
            let mut i = 8i64;
            while i > 0 {
                if tree.insert(Key { group: i, name: String::from("α") }, i as u32).is_some() {
                    return 102;
                }
                i -= 1;
            }
            if !tree.contains_key(&Key { group: 1, name: String::from("α") }) { return 103; }
            let key = Key { group: 5, name: String::from("α") };
            if *get(&tree, &key).unwrap() != 5 { return 104; }
            if tree.get(&Key { group: 5, name: String::from("β") }).is_some() { return 105; }
            let old = tree.insert(Key { group: 5, name: String::from("α") }, 17).unwrap();
            let removed = tree.remove(&key).unwrap();
            if tree.remove(&key).is_some() { return 106; }
            if tree.len() != 7 { return 106; }

            let mut hash: HashMap<String, String> = HashMap::new();
            if hash.insert(String::from("one"), String::from("old")).is_some() { return 107; }
            hash.insert(String::from("two"), String::from("after"));
            let text = hash.insert(String::from("one"), String::from("newer")).unwrap();
            if !hash.contains_key(&String::from("one")) { return 108; }
            if hash.get(&String::from("two")).unwrap().len() != 5 { return 109; }
            let newer = hash.remove(&String::from("one")).unwrap();
            if hash.len() != 1 { return 110; }
            if hash.contains_key(&String::from("one")) { return 110; }

            let mut bytes = Vec::new();
            bytes.push(97u8);
            bytes.push(98u8);
            let mut set = HashSet::new();
            let inserted = set.insert(bytes);
            if !inserted { return 111; }
            let mut a = Vec::<u8>::new();
            a.push(97);
            a.push(98);
            if !set.contains(&a) { return 112; }
            if set.is_empty() { return 112; }
            if set.len() != 1 { return 112; }
            let mut b = Vec::<u8>::new();
            b.push(97);
            b.push(98);
            if set.insert(b) { return 113; }
            if !set.remove(&a) { return 113; }
            if set.remove(&a) { return 113; }
            if !set.is_empty() { return 113; }

            let mut x = min(-4, 12i32);
            let mut y = upper(8, 3);
            swap(&mut x, &mut y);
            let saved = take(&mut y, std::cmp::max(1, 2));
            let ord = match x.cmp(&y) {
                Ordering::Less => 40,
                Ordering::Equal => 50,
                Ordering::Greater => 3,
            };
            (old + removed) as i32 + text.len() as i32 + newer.len() as i32 + x + y + saved + ord
        }
        pub fn bonus() -> i32 { 1 }
    "#;
    let mid = r#"
        use core::{Tree, Key};
        pub fn run() -> i32 {
            let map: Tree<Key, u32> = core::singleton();
            let key = Key { group: 3, name: String::from("mid") };
            let borrowed = core::get(&map, &key).unwrap();
            core::run() + core::bonus() + (*borrowed as i32)
        }
    "#;
    let app = "fn main() -> i32 { mid::run() }";
    let units = [
        ("core", &[][..], core),
        ("mid", &["core"][..], mid),
        ("app", &["mid"][..], app),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    let first = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 42);
    assert_eq!(exit_code(&first.executable), 42);
    fixture.assert_calls(3, 1);

    let changed = core.replace("bonus() -> i32 { 1 }", "bonus() -> i32 { 2 }");
    write_workspace_file(&fixture.root, "core/src/lib.rs", &changed);
    let rebuilt = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(rebuilt.rebuilt, [("core".into(), DirtyReason::BodyOnly)]);
    assert_eq!(rebuilt.llvm_invocations, 0);
    assert!(rebuilt.relinked);
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 43);
    assert_eq!(exit_code(&rebuilt.executable), 43);
    fixture.assert_calls(1, 1);
}

#[test]
fn llvm_ir_backend_step_24c_sync_owns_one_generic_instance() {
    if run_with_native_tools_only("llvm_ir_backend_step_24c_sync_owns_one_generic_instance") {
        return;
    }
    let fixture = Fixture::new();
    let core = r#"
        use std::{collections::BTreeMap, sync::{Arc, Mutex, RwLock}};
        pub fn update<K: Ord, T>(
            shared: Arc<Mutex<BTreeMap<K, u64>>>, counter: &RwLock<u64>, key: K, delta: u64,
            state: &RwLock<T>, value: T,
        ) -> (u64, T) {
            let mut guard = shared.lock().unwrap();
            let previous = match guard.get(&key) { Some(value) => *value, None => 0 };
            guard.insert(key, previous + delta);
            drop(guard);
            {
                let mut writer = counter.write().unwrap();
                *writer += delta;
            }
            let reader = counter.read().unwrap();
            let concurrent_reader = counter.read().unwrap();
            let mut writer = state.write().unwrap();
            let old = std::mem::replace(&mut *writer, value);
            (previous + *reader + *concurrent_reader, old)
        }
    "#;
    let left = r#"
        use alloc::sync::Arc as Shared;
        use std::{collections::BTreeMap as Tree, sync::{Mutex, RwLock}};
        pub fn run() -> u64 {
            let map = Shared::new(Mutex::new(Tree::<u64, u64>::new()));
            let counter = RwLock::new(1u64);
            let state = RwLock::new(String::new());
            let (first, _) = core::update(Shared::clone(&map), &counter, 9u64, 2, &state, String::from("a"));
            let (second, _) = core::update(map.clone(), &counter, 9u64, 3, &state, String::from("b"));
            let final_map = map.lock().unwrap();
            first + second + *final_map.get(&9).unwrap()
        }
    "#;
    let right = r#"
        use std::sync::{Arc, Mutex};
        use alloc::{collections::BTreeMap, sync::RwLock};
        pub fn run() -> u64 {
            let map = Arc::new(Mutex::new(BTreeMap::<u64, u64>::new()));
            let counter = std::sync::RwLock::new(4u64);
            let unrelated: RwLock<String> = RwLock::new(String::from("old"));
            let (first, text) = core::update::<u64, String>(map, &counter, 7, 1, &unrelated, String::from("newer"));
            let reader = unrelated.read().unwrap();
            let arc = Arc::new(6u64);
            let copy = arc.clone();
            drop(arc);
            let scratch = RwLock::new(1u64);
            let before = *scratch.read().unwrap();
            *scratch.write().unwrap() = before + 1;
            if *scratch.read().unwrap() != 2 { return 100; }
            first + text.len() as u64 + reader.len() as u64 + *copy
        }
    "#;
    let app = "fn main() -> i32 { (left::run() + right::run()) as i32 }";
    let units = [
        ("core", &[][..], core),
        ("left", &["core"][..], left),
        ("right", &["core"][..], right),
        ("app", &["left", "right"][..], app),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    let result = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 49);
    assert_eq!(exit_code(&result.executable), 49);
    assert_eq!(result.llvm_invocations, 1);
    assert_eq!(result.instantiations.len(), 1);
    let shared = result
        .instantiations
        .keys()
        .filter(|key| key.declaration_id == "core::update")
        .collect::<Vec<_>>();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].type_arguments, ["u64", "String"]);
    fixture.assert_calls(5, 1);
}

#[test]
fn llvm_ir_backend_step_24d_from_io_and_body_only_relink() {
    if run_with_native_tools_only("llvm_ir_backend_step_24d_from_io_and_body_only_relink") {
        return;
    }
    let fixture = Fixture::new();
    let flat = laminaria_ir::rust_frontend::lower_rust_graph(
        &[laminaria_ir::rust_frontend::RustGraphUnit {
            name: "flat",
            source_file: &fixture.root.join("flat.rs"),
            source: r#"
                struct Converted(i32);
                impl From<i32> for Converted {
                    fn from(value: i32) -> Self { Converted(value) }
                }
                fn main() -> i32 {
                    let value: Converted = 42.into();
                    value.0
                }
            "#,
            dependencies: &[],
        }],
        "x86_64-unknown-linux-gnu",
    )
    .unwrap();
    let flat_main =
        laminaria_ir::interpreter::eval_typed_function(&flat.units[0].1.program, "main", &[])
            .unwrap();
    assert_eq!(flat_main.value, laminaria_ir::interpreter::Value::I32(42));
    let conversion = r#"
        impl From<io::Error> for AppError {
            fn from(error: io::Error) -> Self {
                let code = error.raw_os_error().unwrap();
                let kind = error.kind();
                AppError { code, kind, marker: 17 }
            }
        }
    "#;
    let core = format!(
        r#"
        use std::fs::{{self, File}};
        use std::io::{{self, Read, Write}};
        use std::path::Path;
        use std::convert::From;

        pub struct AppError {{ pub code: i32, pub kind: io::ErrorKind, pub marker: i32 }}
        {conversion}

        pub fn round_trip(path: &Path, data: &str) -> io::Result<Vec<u8>> {{
            fs::write(path, "replaced")?;
            let mut output = File::create(path)?;
            output.write_all(data.as_bytes())?;
            drop(output);
            let mut input = File::open(path)?;
            let mut bytes: Vec<u8> = Vec::new();
            bytes.push(33);
            let count = Read::read_to_end(&mut input, &mut bytes)?;
            if count != data.len() {{ return Err(io::Error::from_raw_os_error(5)); }}
            if bytes[0] != 33 {{ return Err(io::Error::from_raw_os_error(5)); }}
            let copy = fs::read(path)?;
            fs::remove_file(path)?;
            Ok(copy)
        }}

        pub fn missing(path: &Path) -> io::Result<()> {{
            fs::remove_file(path)
        }}
        "#
    );
    let mid = format!(
        r#"
        use core::AppError;
        use std::io::{{Error, ErrorKind}};
        use std::path::{{Path as BorrowedPath, PathBuf}};

        fn run_inner() -> Result<i32, AppError> {{
            let root = PathBuf::from({root:?});
            let path = root.join("roundtrip");
            let text = String::from("α");
            let rendered = format!("{{{{{{}}}}}}:{{}}:{{}}:{{}}:{{}}{{}}{{}}{{}}",
                -12i128, text, true, 18446744073709551615u64, 'A', 'é', '雪', '𐀀');
            let expected = "{{-12}}:α:true:18446744073709551615:Aé雪𐀀";
            if rendered.as_str() != expected {{ return Ok(90); }}
            if text.as_str() != "α" {{ return Ok(90); }}
            let bytes = core::round_trip(path.as_path(), rendered.as_str())?;
            if bytes.as_slice() != expected.as_bytes() {{ return Ok(91); }}
            let path_text = path.as_path().to_str().unwrap();
            let missing = BorrowedPath::new(path_text);
            core::missing(missing)?;
            Ok(92)
        }}

        pub fn run() -> i32 {{
            let direct = AppError::from(Error::from_raw_os_error(13));
            let automatic: AppError = Error::from_raw_os_error(2).into();
            let reflexive: AppError = automatic.into();
            if direct.code != 13 {{ return 93; }}
            if direct.kind != ErrorKind::PermissionDenied {{ return 93; }}
            if reflexive.code != 2 {{ return 93; }}
            if reflexive.kind != ErrorKind::NotFound {{ return 93; }}
            match run_inner() {{
                Ok(code) => code,
                Err(error) => {{
                    if error.code != 2 {{ return 94; }}
                    if error.kind != ErrorKind::NotFound {{ return 94; }}
                    error.marker + 25
                }}
            }}
        }}
        "#,
        root = fixture.root.to_str().unwrap()
    );
    let units = [
        ("core", &[][..], core.as_str()),
        ("mid", &["core"][..], mid.as_str()),
        ("app", &["mid"][..], "fn main() -> i32 { mid::run() }"),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    let first = handoff.build_rust_workspace(&manifest, "app").unwrap();
    let interpreted = interpret_rust_workspace_fixture(&fixture, &units);
    assert_eq!(interpreted, 42);
    assert_eq!(exit_code(&first.executable), interpreted);
    assert!(!fixture.root.join("roundtrip").exists());
    fixture.assert_calls(3, 1);

    let changed = core.replace("marker: 17", "marker: 18");
    write_workspace_file(&fixture.root, "core/src/lib.rs", &changed);
    let rebuilt = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(rebuilt.rebuilt, [("core".into(), DirtyReason::BodyOnly)]);
    assert_eq!(rebuilt.llvm_invocations, 0);
    assert!(rebuilt.relinked);
    let interpreted = interpret_rust_workspace_fixture(&fixture, &units);
    assert_eq!(interpreted, 43);
    assert_eq!(exit_code(&rebuilt.executable), interpreted);
    assert!(!fixture.root.join("roundtrip").exists());
    fixture.assert_calls(1, 1);

    let no_conversion = core.replace(conversion, "");
    write_workspace_file(&fixture.root, "core/src/lib.rs", &no_conversion);
    write_workspace_file(
        &fixture.root,
        "mid/src/lib.rs",
        r#"
        use std::path::Path;
        fn must_convert(path: &Path) -> Result<(), core::AppError> {
            core::missing(path)?;
            Ok(())
        }
        pub fn run() -> i32 { 0 }
        "#,
    );
    let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("missing From<std::io::Error> implementation for core::AppError"),
        "{error}"
    );
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_step_24d_dyn_dispatch_and_body_only_relink() {
    if run_with_native_tools_only("llvm_ir_backend_step_24d_dyn_dispatch_and_body_only_relink") {
        return;
    }
    let fixture = Fixture::new();
    let core = r#"
        use std::sync::Arc;
        pub trait Engine {
            fn eval(&self, input: i32) -> i32;
            fn bump(&mut self, by: i32);
        }
        pub fn borrowed(engine: &dyn Engine) -> i32 { engine.eval(1) }
        pub fn bump(engine: &mut dyn Engine) { engine.bump(2); }
        pub fn shared(engine: Arc<dyn Engine>) -> i32 { engine.eval(3) }
    "#;
    let left = r#"
        use core::Engine;
        pub struct Left { pub value: i32, text: String }
        impl Engine for Left {
            fn eval(&self, input: i32) -> i32 { self.value + self.text.len() as i32 + input }
            fn bump(&mut self, by: i32) { self.value += by; }
        }
        pub fn concrete(value: i32) -> Left { Left { value, text: String::from("ab") } }
        pub fn boxed() -> Box<dyn Engine> { Box::new(concrete(4)) }
        pub fn erase(value: &Left) -> &dyn Engine { value }
    "#;
    let right = r#"
        use core::Engine;
        use std::sync::Arc;
        struct Right(i128, i32);
        impl Engine for Right {
            fn eval(&self, input: i32) -> i32 { self.0 as i32 + self.1 + input }
            fn bump(&mut self, by: i32) { self.1 += by; }
        }
        pub fn boxed() -> Box<dyn Engine> { Box::new(Right(2, 3)) }
        pub fn arc() -> Arc<dyn Engine> { Arc::new(Right(5, 3)) }
    "#;
    let app = r#"
        use core::Engine;
        use std::sync::Arc;
        fn main() -> i32 {
            let mut engines: Vec<Box<dyn Engine>> = Vec::new();
            engines.push(left::boxed());
            engines.push(right::boxed());
            let mut concrete = left::concrete(3);
            core::bump(&mut concrete);
            let borrowed = core::borrowed(left::erase(&concrete));
            let mutable = &mut *engines[0];
            core::bump(mutable);
            let boxed = engines[0].eval(1) + engines[1].eval(2);
            let arc = right::arc();
            let copy = Arc::clone(&arc);
            let shared = core::shared(copy);
            let shared_ref = core::borrowed(&*arc);
            drop(arc);
            drop(engines);
            borrowed + boxed + shared + shared_ref
        }
    "#;
    let units = [
        ("core", &[][..], core),
        ("left", &["core"][..], left),
        ("right", &["core"][..], right),
        ("app", &["core", "left", "right"][..], app),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    let first = handoff.build_rust_workspace(&manifest, "app").unwrap();
    let interpreted = interpret_rust_workspace_fixture(&fixture, &units);
    assert_eq!(interpreted, 44);
    assert_eq!(exit_code(&first.executable), interpreted);
    fixture.assert_calls(4, 1);

    let changed = right.replace(
        "self.0 as i32 + self.1 + input",
        "self.0 as i32 + self.1 + input + 1",
    );
    write_workspace_file(&fixture.root, "right/src/lib.rs", &changed);
    let rebuilt = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(rebuilt.rebuilt, [("right".into(), DirtyReason::BodyOnly)]);
    assert_eq!(rebuilt.llvm_invocations, 0);
    assert!(rebuilt.relinked);
    let interpreted = interpret_rust_workspace_fixture(&fixture, &units);
    assert_eq!(interpreted, 47);
    assert_eq!(exit_code(&rebuilt.executable), interpreted);
    fixture.assert_calls(1, 1);

    for method in [
        "fn duplicate(&self) -> Self;",
        "fn generic<T>(&self, x: T);",
        "fn construct() -> Self { panic!() }",
    ] {
        let invalid = core.replace(
            "pub trait Engine {",
            &format!("pub trait Engine {{ {method}"),
        );
        write_workspace_file(&fixture.root, "core/src/lib.rs", &invalid);
        let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
        assert!(error.to_string().contains("not object-safe"), "{error}");
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_step_24c_rejects_wrong_key_and_read_guard_write_before_codegen() {
    if run_with_native_tools_only(
        "llvm_ir_backend_step_24c_rejects_wrong_key_and_read_guard_write_before_codegen",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let manifest = fixture.root.join("Cargo.toml");
    for (broken, diagnostic) in [
        (
            "let mut map = std::collections::HashMap::<u64, u32>::new(); map.insert(1i64, 0);",
            "expected U64, got I64",
        ),
        (
            "let mut guard = std::sync::RwLock::new(1u64).read().unwrap(); *guard = 2;",
            "expected a mutable place",
        ),
    ] {
        let core = format!("pub fn run() -> i32 {{ {broken} 0 }}");
        write_rust_workspace_fixture(
            &fixture,
            &[
                ("core", &[], &core),
                ("app", &["core"], "fn main() -> i32 { core::run() }"),
            ],
        );
        let error = handoff
            .build_rust_workspace(&manifest, "app")
            .unwrap_err()
            .to_string();
        assert!(error.contains(diagnostic), "{error}");
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_step_25a_locked_registry_graph_and_body_only_relink() {
    use laminaria_ir::rust_frontend::{
        lower_rust_crates_configured, RustConfiguration, RustCrateSource,
    };

    if run_with_native_tools_only(
        "llvm_ir_backend_step_25a_locked_registry_graph_and_body_only_relink",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let external = Fixture::new();
    let vendor = external.root.join("vendor");
    let registry = external.root.join("registry-src");
    let roots = [vendor.clone(), registry.clone()];
    let workspace = "[workspace]\nmembers = ['app', 'engine']\n[workspace.dependencies]\ncodec = { version = '0.2.0', default-features = false }";
    let app = "fn main() -> i32 { engine::run() }";
    let engine = "pub fn run() -> i32 { codec::score(5) }";
    let codec = r#"
        #[cfg(feature = "fast")]
        pub fn score(x: i32) -> i32 { checksum::score(x) + next_checksum::score(x) }
    "#;
    let checksum = "pub fn score(x: i32) -> i32 { x + 10 }";
    let next_checksum = "pub fn score(x: i32) -> i32 { x * 2 }";
    let lockfile = r#"
version = 4
[[package]]
name = "app"
version = "0.1.0"
dependencies = ["engine"]
[[package]]
name = "engine"
version = "0.1.0"
dependencies = ["codec"]
[[package]]
name = "codec"
version = "0.2.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = ["checksum 0.1.0", "checksum 0.2.0"]
[[package]]
name = "checksum"
version = "0.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
[[package]]
name = "checksum"
version = "0.2.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;
    for (file, content) in [
        ("Cargo.toml", workspace),
        ("Cargo.lock", lockfile),
        ("app/Cargo.toml", "[package]\nname = 'app'\nversion = '0.1.0'\n[dependencies]\nengine = { path = '../engine' }"),
        ("engine/Cargo.toml", "[package]\nname = 'engine'\nversion = '0.1.0'\n[dependencies]\ncodec = { workspace = true, features = ['fast'] }"),
        ("app/src/main.rs", app),
        ("engine/src/lib.rs", engine),
    ] {
        write_workspace_file(&fixture.root, file, content);
    }
    let codec_manifest = "[package]\nname = 'codec'\nversion = '0.2.0'\n[features]\nfast = []\n[dependencies]\nchecksum = '0.1.0'\nnext_checksum = { package = 'checksum', version = '0.2.0' }";
    for (dir, manifest, source) in [
        (vendor.join("codec-0.2.0"), codec_manifest, codec),
        (
            registry.join("checksum-0.1.0"),
            "[package]\nname = 'checksum'\nversion = '0.1.0'",
            checksum,
        ),
        (
            vendor.join("checksum"),
            "[package]\nname = 'checksum'\nversion = '0.2.0'",
            next_checksum,
        ),
    ] {
        write_workspace_file(&dir, "Cargo.toml", manifest);
        write_workspace_file(&dir, "src/lib.rs", source);
    }

    let interpret = || {
        let sources = [
            (
                "checksum@0.1.0",
                registry.join("checksum-0.1.0/src/lib.rs"),
                &[][..],
            ),
            (
                "checksum@0.2.0",
                vendor.join("checksum/src/lib.rs"),
                &[][..],
            ),
            (
                "codec@0.2.0",
                vendor.join("codec-0.2.0/src/lib.rs"),
                &[
                    ("checksum", "checksum@0.1.0"),
                    ("next_checksum", "checksum@0.2.0"),
                ][..],
            ),
            (
                "engine",
                fixture.root.join("engine/src/lib.rs"),
                &[("codec", "codec@0.2.0")][..],
            ),
            (
                "app",
                fixture.root.join("app/src/main.rs"),
                &[("engine", "engine")][..],
            ),
        ];
        let inputs: Vec<_> = sources
            .iter()
            .map(|(name, root, dependencies)| {
                let mut configuration = RustConfiguration::for_target("linux");
                if *name == "codec@0.2.0" {
                    configuration.features.insert("fast".into());
                }
                (
                    RustCrateSource {
                        name,
                        root,
                        dependencies,
                        entry_point: *name == "app",
                    },
                    configuration,
                )
            })
            .collect();
        let graph =
            lower_rust_crates_configured(&inputs, &format!("{}-linux", std::env::consts::ARCH))
                .unwrap();
        evaluate_lowered_workspace(graph).unwrap()
    };
    let manifest = fixture.root.join("Cargo.toml");
    let features = RustWorkspaceFeatures::default();
    let mut handoff = fixture.handoff();
    let mut build =
        || handoff.build_rust_workspace_with_source_roots(&manifest, "app", &features, &roots);
    let first = build().unwrap();
    assert_eq!(interpret(), 25);
    assert_eq!(exit_code(&first.executable), 25);
    assert_eq!(first.rebuilt.len(), 5);
    fixture.assert_calls(5, 1);

    let checksum_path = registry.join("checksum-0.1.0/src/lib.rs");
    fs::write(&checksum_path, "pub fn score(x: i32) -> i32 { x + 12 }").unwrap();
    let rebuilt = build().unwrap();
    assert_eq!(
        rebuilt.rebuilt,
        [("checksum@0.1.0".into(), DirtyReason::BodyOnly)]
    );
    assert!(rebuilt.relinked);
    assert_eq!(rebuilt.llvm_invocations, 0);
    assert_eq!(interpret(), 27);
    assert_eq!(exit_code(&rebuilt.executable), 27);
    fixture.assert_calls(1, 1);

    fs::remove_file(&checksum_path).unwrap();
    assert!(build()
        .unwrap_err()
        .to_string()
        .contains("existing crate source"));
    fixture.assert_calls(0, 0);
    fs::write(&checksum_path, checksum).unwrap();
    let checksum_manifest = registry.join("checksum-0.1.0/Cargo.toml");
    let contents = fs::read_to_string(&checksum_manifest).unwrap();
    fs::remove_file(&checksum_manifest).unwrap();
    assert!(build()
        .unwrap_err()
        .to_string()
        .contains("missing local crate source for locked package 'checksum@0.1.0'"));
    fixture.assert_calls(0, 0);
    fs::write(&checksum_manifest, contents).unwrap();

    let lock = fixture.root.join("Cargo.lock");
    for (bad, diagnostic) in [
        (
            lockfile.replace("\"checksum 0.1.0\", ", ""),
            "unique registry dependency 'checksum'",
        ),
        (
            lockfile.replace("checksum 0.1.0", "checksum 0.9.0"),
            "unique registry dependency 'checksum'",
        ),
        (
            lockfile.replace("checksum 0.2.0\"]", "checksum 0.1.0\"]"),
            "duplicate Cargo.lock edge",
        ),
    ] {
        fs::write(&lock, bad).unwrap();
        let error = build().unwrap_err();
        assert!(error.to_string().contains(diagnostic), "{error}");
        fixture.assert_calls(0, 0);
    }
    write_workspace_file(
        &registry.join("checksum-0.1.0"),
        "Cargo.toml",
        "[package]\nname = 'checksum'\nversion = '0.1.0'\n[dependencies]\ncodec = '0.2.0'",
    );
    fs::write(&lock, lockfile.replace("version = \"0.1.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n", "version = \"0.1.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\ndependencies = [\"codec\"]\n")).unwrap();
    let error = build().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cycle in path dependencies or locked registry dependencies"),
        "{error}"
    );
    fixture.assert_calls(0, 0);
    fs::remove_file(&lock).unwrap();
    assert!(build()
        .unwrap_err()
        .to_string()
        .contains("cannot read Cargo.lock"));
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_step_25a_fused_iterators_numeric_methods_and_shared_instance() {
    use laminaria_ir::types::{CollectionOp, Expr};

    if run_with_native_tools_only(
        "llvm_ir_backend_step_25a_fused_iterators_numeric_methods_and_shared_instance",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let core = r#"
        pub trait Score { fn score(&self) -> u32; }
        pub struct Digit(pub u32);
        impl Score for Digit { fn score(&self) -> u32 { self.0 } }

        pub fn fused<T: Score>(items: &[T], seed: u32) -> Vec<u32> {
            let offset = u32::from_le_bytes(seed.to_le_bytes());
            let bits = f32::from_bits(0x80000000u32).to_bits();
            let maximal = u32::from_be_bytes([255u8; 4]);
            let over = match maximal.checked_add(1) {
                None => 1u32,
                Some(_) => 100,
            };
            items.iter().enumerate()
                .filter(|&(i, _)| i % 2 == 0)
                .map(|(i, digit)| digit.score().saturating_sub(offset) + i as u32 + over + (bits >> 31))
                .collect::<Vec<_>>()
        }

        pub fn extras() -> u32 {
            let fixed = [2u32, 3, 4, 5];
            let mut seen = 0u32;
            let any = fixed.iter().any(|n| { seen += 1; *n == 3 });
            let mut tested = 0u32;
            let all = (0u32..4).all(|n| { tested += 1; n < 1 });
            let handful: Vec<u32> = fixed.into_iter()
                .filter(|&n| n > 2)
                .enumerate()
                .filter(|(i, n)| *i < 2 && *n != 3)
                .map(|(i, n)| i as u32 + n)
                .collect();
            let total: u32 = handful.iter().filter(|&&x| x > 1).sum();
            let empty = (5i32..2).count();
            let count = (254u8..=255u8).into_iter().map(|n| n as u32).filter(|n| *n > 1).count();
            let boxes: Vec<Box<i32>> = [Box::new(4), Box::new(9)].into_iter().collect();
            let short = boxes.into_iter().any(|item| *item == 4);
            if any && !all && short {
                total + seen + tested + count as u32 + empty as u32
            } else { 200 }
        }
    "#;
    let left = r#"
        use core::Digit;
        pub fn run() -> u32 {
            let items = [Digit(2), Digit(3), Digit(4), Digit(5)];
            let filtered = core::fused(&items, 1);
            filtered.into_iter().sum::<u32>() + core::extras()
        }
    "#;
    let right = r#"
        use core::Digit;
        pub fn run() -> u32 {
            let items = [Digit(7), Digit(9)];
            let filtered = core::fused::<Digit>(&items, 4);
            filtered.iter().sum()
        }
    "#;
    let units = [
        ("core", &[][..], core),
        ("left", &["core"][..], left),
        ("right", &["core"][..], right),
        (
            "app",
            &["left", "right"][..],
            "fn main() -> i32 { (left::run() + right::run()) as i32 }",
        ),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    let built = handoff.build_rust_workspace(&manifest, "app").unwrap();
    let graph = lower_workspace_fixture(&fixture, &units, &[]);
    let instance = graph.instances.values().next().unwrap();
    let mut loops = 0;
    let mut vectors = 0;
    for function in instance.program.functions.values() {
        function.body.walk_exprs(&mut |expr| match expr {
            Expr::Loop { .. } => loops += 1,
            Expr::Collection(CollectionOp::VecNew(_), _, _) => vectors += 1,
            _ => {}
        });
    }
    assert_eq!((loops, vectors), (1, 1));
    let interpreted = evaluate_lowered_workspace(graph).unwrap();
    assert_eq!(interpreted, 26);
    assert_eq!(exit_code(&built.executable), interpreted);
    assert_eq!(built.llvm_invocations, 1);
    assert_eq!(built.instantiations.len(), 1);
    let key = built.instantiations.keys().next().unwrap();
    assert_eq!(key.declaration_id, "core::fused");
    assert_eq!(key.type_arguments, ["core::Digit"]);
    fixture.assert_calls(5, 1);

    for (bad, expected) in [
        ("[0u8; 2]", "expected Array(U8, 4), got Array(U8, 2)"),
        ("[0u16; 4]", "expected Array(U8, 4), got Array(U16, 4)"),
    ] {
        write_workspace_file(
            &fixture.root,
            "core/src/lib.rs",
            &core.replace("seed.to_le_bytes()", bad),
        );
        let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_step_25a_numeric_widths_and_bit_patterns() {
    use std::fmt::Write as _;

    if run_with_native_tools_only("llvm_ir_backend_step_25a_numeric_widths_and_bit_patterns") {
        return;
    }
    let fixture = Fixture::new();
    let mut numeric = String::new();
    let mut calls = Vec::new();
    for (ty, bits, signed) in [
        ("i8", 8, true),
        ("u8", 8, false),
        ("i16", 16, true),
        ("u16", 16, false),
        ("i32", 32, true),
        ("u32", 32, false),
        ("i64", 64, true),
        ("u64", 64, false),
        ("i128", 128, true),
        ("u128", 128, false),
        ("isize", 64, true),
        ("usize", 64, false),
    ] {
        let highest = u128::MAX >> (128 - bits + u32::from(signed));
        let lowest = if signed { -1i128 << (bits - 1) } else { 0 };
        let high_bit = if signed {
            lowest.to_string()
        } else {
            (1u128 << (bits - 1)).to_string()
        };
        let neg_two = if signed {
            "-2".into()
        } else {
            (highest - 1).to_string()
        };
        let count = bits + 1;
        let len = bits / 8;
        let little_last = len - 1;
        let le = (1..=len)
            .map(|n| format!("{n}u8"))
            .collect::<Vec<_>>()
            .join(", ");
        let be = (1..=len)
            .rev()
            .map(|n| format!("{n}u8"))
            .collect::<Vec<_>>()
            .join(", ");
        let word = (1..=len)
            .rev()
            .fold(0u128, |value, byte| (value << 8) | u128::from(byte));
        writeln!(
            numeric,
            r#"
            pub fn check_{ty}(hi: {ty}, lo: {ty}, word: {ty}, one: {ty}, two: {ty}) -> i32 {{
                let le = word.to_le_bytes();
                let be = word.to_be_bytes();
                let add = hi.checked_add(one).is_none();
                let sub = lo.checked_sub(one).is_none();
                let mul = hi.checked_mul(two).is_none();
                let ok = one.checked_mul(two).unwrap() == two
                    && hi.checked_sub(one).unwrap() == hi - one
                    && lo.checked_add(one).unwrap() == lo + one;
                if le[0] == 1 && le[{little_last}] == {len}
                    && be[0] == {len} && be[{little_last}] == 1
                    && {ty}::from_le_bytes([{le}]) == word
                    && {ty}::from_be_bytes([{be}]) == word
                    && {ty}::from_le_bytes(le) == {ty}::from_be_bytes(be)
                    && add && sub && mul && ok
                    && hi.saturating_add(one) == hi && lo.saturating_sub(one) == lo
                    && hi.saturating_sub(one) == hi - one && lo.saturating_add(one) == lo + one
                    && hi.wrapping_add(one) == lo && lo.wrapping_sub(one) == hi
                    && hi.wrapping_mul(two) == {neg_two}
                    && one.rotate_right({count}) == {high_bit}
                    && one.rotate_right({count}).rotate_left({count}) == one
                {{ 1 }} else {{ 0 }}
            }}
        "#
        )
        .unwrap();
        calls.push(format!(
            "numeric::check_{ty}({highest}, {lowest}, {word}, 1, 2)"
        ));
    }
    numeric.push_str(
        r#"
        pub fn float_bits(single: u32, double: u64) -> i32 {
            let f = f32::from_bits(single);
            let d = f64::from_bits(double);
            if f != f && d != d && f.to_bits() == single && d.to_bits() == double
                && (-0.0f32).to_bits() == 0x80000000
                && (-0.0f64).to_bits() == 0x8000000000000000
            { 1 } else { 0 }
        }
    "#,
    );
    calls.push("numeric::float_bits(0x7fc12345, 0xfff8123456789abc)".into());
    let app = format!("fn main() -> i32 {{ {} }}", calls.join(" + "));
    let units = [
        ("numeric", &[][..], numeric.as_str()),
        ("app", &["numeric"][..], app.as_str()),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let built = fixture
        .handoff()
        .build_rust_workspace(&fixture.root.join("Cargo.toml"), "app")
        .unwrap();
    let interpreted = interpret_rust_workspace_fixture(&fixture, &units);
    assert_eq!(interpreted, 13);
    assert_eq!(exit_code(&built.executable), interpreted);
    fixture.assert_calls(2, 1);
}

#[test]
fn llvm_ir_backend_step_25b_optional_target_graph_and_body_only_relink() {
    use laminaria_run::llvm_handoff::inspect_rust_workspace;

    if run_with_native_tools_only(
        "llvm_ir_backend_step_25b_optional_target_graph_and_body_only_relink",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let roots = [fixture.root.join("registry")];
    let manifest = fixture.root.join("Cargo.toml");
    let codec = roots[0].join("codec-0.1.0");
    let checksum = "a4".repeat(32);
    let lock = format!(
        r#"
version = 4
[[package]]
name = "engine"
version = "0.1.0"
dependencies = ["codec"]
[[package]]
name = "codec"
version = "0.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{checksum}"
"#
    );
    let codec_manifest = r#"
[package]
name = "codec"
version = "0.1.0"
build = false
[lib]
name = "real-codec"
path = "codec.rs"
[features]
default = []
boost = []
"#;
    for (path, content) in [
        ("Cargo.toml", r#"
[workspace]
members = ["app", "engine"]
[workspace.dependencies]
codec = { version = "0.1", default-features = false }
"#),
        ("Cargo.lock", &lock),
        ("app/Cargo.toml", r#"
[package]
name = "app"
[dependencies]
engine = { path = "../engine" }
relay = { path = "../relay", optional = true }
[features]
weak = ["engine/weak"]
on = ["engine/on"]
implicit = ["engine/extra"]
via = ["dep:relay"]
bad = ["engine/codec"]
"#),
        ("app/src/main.rs", "fn main() -> i32 { engine::score() }"),
        ("engine/Cargo.toml", r#"
[package]
name = "engine"
version = "0.1.0"
[features]
on = ["dep:codec"]
weak = ["codec?/boost"]
[target.'cfg(all(target_os = "linux", unix, not(windows), not(target_env = ""), target_endian = "little", target_pointer_width = "64"))'.dependencies]
codec = { workspace = true, optional = true }
base = { path = "../base", default_features = false }
extra = { path = "../extra", optional = true }
[target.'cfg(any(target_os = "windows", target_arch = "wasm32"))'.dependencies]
missing = { path = "../missing" }
[target.'cfg(any(tracing_unstable, getrandom_backend = "custom"))'.dependencies]
custom = { path = "../custom" }
"#),
        ("engine/src/lib.rs", r#"
pub fn score() -> i32 {
    let n = base::score();
    #[cfg(feature = "on")] let n = n + real_codec::score();
    #[cfg(feature = "extra")] let n = n + extra::score();
    n
}
"#),
        ("relay/Cargo.toml", "[package]\nname = 'relay'\n[dependencies]\nengine = { path = '../engine', features = ['on'] }"),
        ("relay/src/lib.rs", "pub fn marker() -> i32 { 0 }"),
        ("base/Cargo.toml", "[package]\nname = 'base'\n[features]\ndefault = []"),
        ("base/src/lib.rs", r#"
#[cfg(not(feature = "default"))] pub fn score() -> i32 { 10 }
"#),
        ("extra/Cargo.toml", "[package]\nname = 'extra'"),
        ("extra/src/lib.rs", "pub fn score() -> i32 { 3 }"),
    ] {
        write_workspace_file(&fixture.root, path, content);
    }
    write_workspace_file(&codec, "Cargo.toml", codec_manifest);
    write_workspace_file(&codec, "build.rs", "must not execute");
    write_workspace_file(
        &codec,
        ".cargo-checksum.json",
        &format!(r#"{{"package":"{checksum}"}}"#),
    );
    let implementation = r#"
#[cfg(all(feature = "boost", not(feature = "default")))] pub fn score() -> i32 { 5 }
#[cfg(all(not(feature = "boost"), not(feature = "default")))] pub fn score() -> i32 { 1 }
"#;
    write_workspace_file(&codec, "codec.rs", implementation);
    let features = |names: &[&str]| RustWorkspaceFeatures {
        default_features: false,
        features: names.iter().map(|name| (*name).into()).collect(),
    };
    let mut handoff = fixture.handoff();
    let mut build = |names: &[&str]| {
        handoff.build_rust_workspace_with_source_roots(&manifest, "app", &features(names), &roots)
    };
    for (names, expected, crates) in [
        (&["weak"][..], 10, &["base", "engine", "app"][..]),
        (
            &["on"][..],
            11,
            &["base", "codec@0.1.0", "engine", "app"][..],
        ),
        (
            &["implicit", "via", "weak"][..],
            18,
            &["base", "codec@0.1.0", "extra", "engine", "relay", "app"][..],
        ),
    ] {
        let units = inspect_rust_workspace(&manifest, "app", &features(names), &roots).unwrap();
        assert_eq!(
            units
                .iter()
                .map(|unit| unit.name.as_str())
                .collect::<Vec<_>>(),
            crates
        );
        let built = build(names).unwrap();
        assert_eq!(exit_code(&built.executable), expected);
    }
    assert!(build(&["bad"])
        .unwrap_err()
        .to_string()
        .contains("unknown feature"));
    let _ = fs::remove_file(fixture.root.join("calls"));
    fs::write(
        codec.join("codec.rs"),
        implementation.replace("{ 5 }", "{ 7 }"),
    )
    .unwrap();
    let rebuilt = build(&["implicit", "via", "weak"]).unwrap();
    assert_eq!(
        rebuilt.rebuilt,
        [("codec@0.1.0".into(), DirtyReason::BodyOnly)]
    );
    assert_eq!(exit_code(&rebuilt.executable), 20);
    fixture.assert_calls(1, 1);

    let metadata = codec.join(".cargo-checksum.json");
    fs::write(&metadata, format!(r#"{{"package":"{}"}}"#, "b0".repeat(32))).unwrap();
    assert!(build(&["on"])
        .unwrap_err()
        .to_string()
        .contains("package checksum mismatch"));
    fs::remove_file(metadata).unwrap();
    fs::write(
        fixture.root.join("Cargo.lock"),
        lock.replace(&checksum, &checksum.to_uppercase()),
    )
    .unwrap();
    assert!(build(&["on"])
        .unwrap_err()
        .to_string()
        .contains("invalid SHA-256 checksum"));
    fs::write(fixture.root.join("Cargo.lock"), lock).unwrap();

    for (contents, diagnostic, script) in [
        (
            codec_manifest.replace("[lib]", "[lib]\nproc-macro = true"),
            "proc-macro target is unsupported",
            None,
        ),
        (
            codec_manifest.replace("build = false", ""),
            "build script",
            Some("build.rs"),
        ),
        (
            codec_manifest.replace("build = false", "build = 'scripts/gen.rs'"),
            "scripts/gen.rs",
            Some("scripts/gen.rs"),
        ),
    ] {
        fs::write(codec.join("Cargo.toml"), contents).unwrap();
        let units = inspect_rust_workspace(&manifest, "app", &features(&["on"]), &roots).unwrap();
        let unit = units
            .iter()
            .find(|unit| unit.name == "codec@0.1.0")
            .unwrap();
        assert_eq!(unit.proc_macro, script.is_none());
        assert_eq!(unit.build_script, script.map(|path| codec.join(path)));
        let error = build(&["on"]).unwrap_err();
        assert!(error.to_string().contains(diagnostic), "{error}");
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_step_25b_module_includes_and_restricted_visibility() {
    use sha2::{Digest, Sha256};

    if run_with_native_tools_only(
        "llvm_ir_backend_step_25b_module_includes_and_restricted_visibility",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let library = r#"
#[cfg(all(target_arch = "x86_64", target_endian = "little", target_pointer_width = "64", target_family = "unix", unix, not(windows)))]
#[path = "parts/logic.rs"]
pub mod api;
#[cfg(windows)]
#[path = "missing.rs"]
mod unavailable;
pub fn run() -> i32 { api::score() }
"#;
    let app = "fn main() -> i32 { engine::run() }";
    let units = [("engine", &[][..], library), ("app", &["engine"][..], app)];
    write_rust_workspace_fixture(&fixture, &units);
    let root = fixture.root.join("engine/src");
    write_workspace_file(
        &root,
        "parts/logic.rs",
        r#"
pub mod nested;
pub fn score() -> i32 { nested::restricted() }
"#,
    );
    let nested = r#"
#[path = "detail/bytes.rs"]
mod contents;
const TEXT: &str = include_str!("label.txt");
static BYTES: &[u8] = include_bytes!("data.bin");
pub(in crate::api) fn restricted() -> i32 {
    let tail = &BYTES[1..3];
    tail[0] as i32 + tail.len() as i32 + TEXT.len() as i32
        + contents::extra() + local() + include_str!("label.txt").len() as i32
}
pub(in self) fn local() -> i32 { 2 }
"#;
    write_workspace_file(&root, "parts/nested.rs", nested);
    write_workspace_file(
        &root,
        "parts/detail/bytes.rs",
        r#"
pub(in super) fn extra() -> i32 { include_bytes!("../data.bin")[0] as i32 }
"#,
    );
    write_workspace_file(&root, "parts/label.txt", "abc");
    let data = root.join("parts/data.bin");
    fs::write(&data, [9, 4, 255]).unwrap();
    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    let mut build = || handoff.build_rust_workspace(&manifest, "app");

    let first = build().unwrap();
    let graph = lower_workspace_fixture(&fixture, &units, &[]);
    assert_eq!(graph.units[0].1.included_files.len(), 2);
    assert_eq!(
        graph.units[0].1.included_files[&data],
        <[u8; 32]>::from(Sha256::digest([9, 4, 255]))
    );
    assert!(graph.units[1].1.included_files.is_empty());
    assert_eq!(evaluate_lowered_workspace(graph).unwrap(), 23);
    assert_eq!(exit_code(&first.executable), 23);
    fixture.assert_calls(2, 1);

    fs::write(&data, [9, 8, 255]).unwrap();
    let changed = build().unwrap();
    assert_eq!(changed.rebuilt, [("engine".into(), DirtyReason::BodyOnly)]);
    assert!(changed.relinked);
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 27);
    assert_eq!(exit_code(&changed.executable), 27);
    fixture.assert_calls(1, 1);

    let library_path = root.join("lib.rs");
    for (source, diagnostic) in [
        (
            library.replace("api::score()", "api::nested::restricted()"),
            "private item",
        ),
        (
            library.replace("parts/logic.rs", "parts/missing.rs"),
            "parts/missing.rs",
        ),
        (
            library.replace("\"parts/logic.rs\"", "42"),
            "invalid #[path]",
        ),
    ] {
        fs::write(&library_path, source).unwrap();
        let error = build().unwrap_err();
        assert!(error.to_string().contains(diagnostic), "{error}");
        fixture.assert_calls(0, 0);
    }
    fs::write(library_path, library).unwrap();
    let app_path = fixture.root.join("app/src/main.rs");
    fs::write(
        &app_path,
        "fn main() -> i32 { engine::api::nested::restricted() }",
    )
    .unwrap();
    let error = build().unwrap_err();
    assert!(error.to_string().contains("private item"), "{error}");
    fixture.assert_calls(0, 0);
    fs::write(app_path, app).unwrap();
    fs::write(
        root.join("parts/nested.rs"),
        nested.replace("crate::api", "crate::other"),
    )
    .unwrap();
    let error = build().unwrap_err();
    assert!(
        error.to_string().contains("must name an ancestor module"),
        "{error}"
    );
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_step_25c_build_script_outputs_only_rebuild_owner() {
    use laminaria_ir::rust_frontend::{
        lower_rust_crates_configured, RustConfiguration, RustCrateSource,
    };
    use std::os::unix::ffi::OsStrExt;

    const TEST: &str = "llvm_ir_backend_step_25c_build_script_outputs_only_rebuild_owner";
    const WATCH: &str = "LAMINARIA_STEP_25C_WATCH";
    const REOPEN: &str = "LAMINARIA_STEP_25C_REOPEN";
    if run_with_native_tools_only_env(TEST, |child| {
        child
            .env_remove(WATCH)
            .env_remove(REOPEN)
            .env("LAMINARIA_BUILD_ENV", WATCH)
            .env(
                "LAMINARIA_STEP_25C_BYTES",
                std::ffi::OsStr::from_bytes(b"\xf0\x80\x80\xaf"),
            );
    }) {
        return;
    }
    let assert_output = |executable: &Path, expected| {
        let output = Command::new(executable).output().unwrap();
        assert_eq!(output.status.code(), Some(expected));
        assert_eq!(output.stdout, format!("{expected}\n").into_bytes());
    };
    if let Some(root) = std::env::var_os(REOPEN).map(PathBuf::from) {
        let backend = LlvmIrBackend {
            llvm_bin: root.join("bin"),
            scratch: root.join("scratch"),
        };
        let result = LlvmHandoff::new(backend, root.join("cas"))
            .build_rust_workspace_with_source_roots(
                &root.join("Cargo.toml"),
                "app",
                &RustWorkspaceFeatures::default(),
                &[root.join("registry")],
            )
            .unwrap();
        assert_eq!(result.build_script_executions, 1);
        assert_eq!(result.build_script_compilations, 0);
        assert_eq!(result.rebuilt, [("engine".into(), DirtyReason::BodyOnly)]);
        assert!(result.relinked);
        assert_output(&result.executable, 29);
        return;
    }
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    let checksum = "af".repeat(32);
    let lib = r#"
#[cfg(all(laminaria_generated, generator = "native", not(generator = "other"), not(alternative)))]
include!(concat!(env!("OUT_DIR"), "/generated.rs"));
const STAMP: &str = env!("LAMINARIA_STAMP");
pub fn score() -> i32 {
    let absent = option_env!("LAMINARIA_STEP_25C_UNSET");
    let present = option_env!("LAMINARIA_STAMP");
    let included = include!("number.rs");
    if STAMP == concat!(env!("CARGO_PKG_VERSION"), concat!('=', 1))
        && present.unwrap() == STAMP && absent.is_none()
        && concat!(0x2, true, 'é', 3.5f32, -7) == "2trueé3.5-7"
        && std::env::var("PATH").is_ok() && std::env::var("BAD=KEY").is_err()
        && std::env::var_os("BAD=KEY").is_none()
        && std::env::var("LAMINARIA_STEP_25C_BYTES").is_err()
        && std::env::var_os("LAMINARIA_STEP_25C_BYTES").unwrap().to_str().is_none()
    {
        generated() + included
    } else { 0 }
}
"#;
    let app = r#"fn main() -> i32 { let score = engine::score(); println!("{}", score); score }"#;
    let units = [("engine", &[][..], lib), ("app", &["engine"][..], app)];
    write_rust_workspace_fixture(&fixture, &units);
    write_workspace_file(
        &fixture.root,
        "engine/Cargo.toml",
        r#"
[package]
name = "engine"
version = "1.2.3"
build = "scripts/generate.rs"
[features]
default = ["special-mode"]
special-mode = []
[dependencies]
helper = { path = "../inactive-helper", optional = true }
[build-dependencies]
helper = { path = "../helper" }
source = { package = "locked-helper", version = "0.1" }
"#,
    );
    write_workspace_file(
        &fixture.root,
        "app/Cargo.toml",
        "[package]\nname = 'app'\n[dependencies]\nengine = { path = '../engine' }\n",
    );
    write_workspace_file(
        &fixture.root,
        "helper/Cargo.toml",
        "[package]\nname = 'helper'\n",
    );
    write_workspace_file(
        &fixture.root,
        "helper/src/lib.rs",
        "pub fn offset() -> i32 { 2 }",
    );
    write_workspace_file(
        &fixture.root,
        "Cargo.lock",
        &format!(
            r#"
version = 4
[[package]]
name = "engine"
version = "1.2.3"
dependencies = ["locked-helper"]
[[package]]
name = "locked-helper"
version = "0.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{checksum}"
"#
        ),
    );
    write_workspace_file(
        &registry,
        "locked-helper-0.1.0/Cargo.toml",
        "[package]\nname = 'locked-helper'\nversion = '0.1.0'\n",
    );
    write_workspace_file(
        &registry,
        "locked-helper-0.1.0/src/lib.rs",
        "pub fn offset() -> i32 { 3 }",
    );
    write_workspace_file(
        &fixture.root,
        "engine/src/number.rs",
        "include!(\"nested.rs\")",
    );
    write_workspace_file(&fixture.root, "engine/src/nested.rs", "5");
    write_workspace_file(&fixture.root, "engine/input.txt", "abc");
    write_workspace_file(
        &fixture.root,
        "engine/scripts/generate.rs",
        r#"
use std::{env, fs, path::PathBuf};
fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let input = fs::read("input.txt").unwrap();
    let extra = if env::var("LAMINARIA_STEP_25C_WATCH").is_ok() { 10 } else { 0 };
    let body = input.len() as i32 + helper::offset() + source::offset() + extra;
    let name = env!("CARGO_PKG_NAME");
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let enabled = env::var("CARGO_FEATURE_SPECIAL_MODE").unwrap();
    if name == "engine" && env::var("HOST").unwrap() == env::var("TARGET").unwrap()
        && env::var("CARGO_MANIFEST_DIR").unwrap().as_str() == env!("CARGO_MANIFEST_DIR")
        && env::var("OPT_LEVEL").unwrap().as_str() == "2"
        && env::var("PROFILE").unwrap().as_str() == "release"
    {
        fs::write(out.join("generated.rs"), format!("pub fn generated() -> i32 {{ {} }}", body)).unwrap();
    }
    println!("cargo::rustc-cfg=laminaria_generated");
    println!("cargo:rustc-cfg=generator=\"native\"");
    println!("cargo::rustc-check-cfg=cfg(alternative)");
    println!("cargo:rustc-check-cfg=cfg(generator, values(\"native\", \"other\"))");
    println!("cargo::rustc-env=LAMINARIA_STAMP={}={}", version, enabled);
    println!("cargo::rerun-if-changed=input.txt");
    println!("cargo:rerun-if-env-changed=LAMINARIA_STEP_25C_WATCH");
}
"#,
    );
    let manifest = fixture.root.join("Cargo.toml");
    let build = |handoff: &mut LlvmHandoff<LlvmIrBackend>| {
        handoff
            .build_rust_workspace_with_source_roots(
                &manifest,
                "app",
                &RustWorkspaceFeatures::default(),
                std::slice::from_ref(&registry),
            )
            .unwrap()
    };
    let first = build(&mut fixture.handoff());
    assert_eq!(first.build_script_executions, 1);
    assert_eq!(first.build_script_compilations, 1);
    assert_eq!(
        first
            .rebuilt
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["engine", "app"]
    );
    assert_output(&first.executable, 13);
    fixture.assert_calls(5, 2);

    let mut handoff = fixture.handoff();
    let cached = build(&mut handoff);
    assert_eq!(cached.build_script_executions, 0);
    assert_eq!(cached.build_script_compilations, 0);
    assert!(cached.rebuilt.is_empty() && !cached.relinked);
    fixture.assert_calls(0, 0);

    fs::write(fixture.root.join("engine/input.txt"), "changed").unwrap();
    let changed = build(&mut handoff);
    assert_eq!(changed.build_script_executions, 1);
    assert_eq!(changed.build_script_compilations, 0);
    assert_eq!(changed.rebuilt, [("engine".into(), DirtyReason::BodyOnly)]);
    assert!(changed.relinked);
    fixture.assert_calls(1, 1);

    let mut script_caches = fs::read_dir(fixture.cas().join("build-scripts-v1/views")).unwrap();
    let out = script_caches.next().unwrap().unwrap().path().join("out");
    assert!(script_caches.next().is_none());
    let engine = fixture.root.join("engine/src/lib.rs");
    let app = fixture.root.join("app/src/main.rs");
    let mut config = RustConfiguration::host();
    config.environment.extend([
        ("OUT_DIR".into(), out.to_str().unwrap().into()),
        ("CARGO_PKG_VERSION".into(), "1.2.3".into()),
        ("LAMINARIA_STAMP".into(), "1.2.3=1".into()),
    ]);
    config.custom_cfg = vec!["laminaria_generated".into(), "generator=\"native\"".into()];
    config.check_cfg = vec![
        "cfg(alternative)".into(),
        "cfg(generator, values(\"native\", \"other\"))".into(),
    ];
    let graph = lower_rust_crates_configured(
        &[
            (
                RustCrateSource {
                    name: "engine",
                    root: &engine,
                    dependencies: &[],
                    entry_point: false,
                },
                config,
            ),
            (
                RustCrateSource {
                    name: "app",
                    root: &app,
                    dependencies: &[("engine", "engine")],
                    entry_point: true,
                },
                RustConfiguration::host(),
            ),
        ],
        &format!("{}-linux", std::env::consts::ARCH),
    )
    .unwrap();
    let interpreted = evaluate_lowered_workspace(graph).unwrap();
    assert_eq!(interpreted, 17);
    assert_output(&changed.executable, interpreted);

    fs::write(
        fixture.root.join("helper/src/lib.rs"),
        "pub fn offset() -> i32 { 4 }",
    )
    .unwrap();
    let changed_dependency = build(&mut handoff);
    assert_eq!(changed_dependency.build_script_executions, 1);
    assert_eq!(changed_dependency.build_script_compilations, 0);
    assert_eq!(
        changed_dependency.rebuilt,
        [("engine".into(), DirtyReason::BodyOnly)]
    );
    assert_output(&changed_dependency.executable, 19);
    fixture.assert_calls(2, 2);

    fs::remove_file(out.join("generated.rs")).unwrap();
    let repaired = build(&mut handoff);
    assert_eq!(repaired.build_script_executions, 1);
    assert_output(&repaired.executable, 19);
    assert!(repaired.rebuilt.is_empty() && !repaired.relinked);
    fixture.assert_calls(0, 0);

    let reopened = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(REOPEN, &fixture.root)
        .env(WATCH, "changed")
        .output()
        .unwrap();
    assert!(
        reopened.status.success(),
        "{}",
        String::from_utf8_lossy(&reopened.stderr)
    );
    fixture.assert_calls(1, 1);
}

#[test]
fn llvm_ir_backend_step_25c_build_script_and_macro_diagnostics() {
    if run_with_native_tools_only("llvm_ir_backend_step_25c_build_script_and_macro_diagnostics") {
        return;
    }
    let fixture = Fixture::new();
    let manifest = fixture.root.join("Cargo.toml");
    write_workspace_file(&fixture.root, "Cargo.toml", "[package]\nname = 'app'\n");
    write_workspace_file(&fixture.root, "src/main.rs", "fn main() -> i32 { 0 }");
    write_workspace_file(
        &fixture.root,
        "build.rs",
        r#"fn main() { println!("script stdout"); eprintln!("script stderr"); std::process::exit(7); }"#,
    );
    let mut handoff = fixture.handoff();
    let mut build = || handoff.build_rust_workspace(&manifest, "app");
    for expected_calls in [(1, 1), (0, 0)] {
        let error = build().unwrap_err().to_string();
        for expected in [
            "build.rs",
            "exit status: 7",
            "script stdout",
            "script stderr",
        ] {
            assert!(error.contains(expected), "{error}");
        }
        fixture.assert_calls(expected_calls.0, expected_calls.1);
    }

    fs::write(&manifest, "[package]\nname = 'app'\nbuild = false\n").unwrap();
    write_workspace_file(&fixture.root, "src/malformed.rs", "pub fn {");
    write_workspace_file(
        &fixture.root,
        "src/recursive.rs",
        r#"mod nested { include!("recursive.rs"); }"#,
    );
    for (source, expected) in [
        (
            r#"fn main() { let _ = env!("MISSING_VAR", "custom environment diagnostic"); }"#,
            "custom environment diagnostic",
        ),
        (
            r#"fn main() { let _ = env!("MISSING_VAR"); }"#,
            "environment variable 'MISSING_VAR' is not defined",
        ),
        (
            r#"fn main() { let _ = include!("missing.rs"); }"#,
            "include! cannot read",
        ),
        (
            r#"fn main() { let _ = include!("\0"); }"#,
            "include! invalid file path",
        ),
        (r#"include!("malformed.rs"); fn main() {}"#, "include!"),
        (
            r#"include!("recursive.rs"); fn main() {}"#,
            "recursive include!",
        ),
    ] {
        fs::write(fixture.root.join("src/main.rs"), source).unwrap();
        let error = build().unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_rejects_a_locked_derive_version_mismatch() {
    if run_with_native_tools_only("llvm_ir_backend_rejects_a_locked_derive_version_mismatch") {
        return;
    }
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    write_rust_workspace_fixture(&fixture, &[("app", &[], "fn main() -> i32 { 42 }")]);
    write_workspace_file(
        &fixture.root,
        "app/Cargo.toml",
        "[package]\nname = 'app'\nversion = '0.1.0'\nedition = '2021'\n\
         [dependencies]\nwire_macros = { package = 'serde_derive', version = '=1.0.227' }\n",
    );
    write_workspace_file(
        &fixture.root,
        "Cargo.lock",
        "version = 4\n\
         [[package]]\nname = 'app'\nversion = '0.1.0'\ndependencies = ['serde_derive']\n\
         [[package]]\nname = 'serde_derive'\nversion = '1.0.227'\n\
         source = 'registry+https://github.com/rust-lang/crates.io-index'\n",
    );
    write_workspace_file(
        &registry,
        "serde_derive-1.0.227/Cargo.toml",
        "[package]\nname = 'serde_derive'\nversion = '1.0.227'\n[lib]\nproc-macro = true\n",
    );
    write_workspace_file(
        &registry,
        "serde_derive-1.0.227/src/lib.rs",
        "The target compiler must never read this as Rust source.",
    );
    let error = fixture
        .handoff()
        .build_rust_workspace_with_source_roots(
            &fixture.root.join("Cargo.toml"),
            "app",
            &RustWorkspaceFeatures::default(),
            &[registry],
        )
        .expect_err("a different release cannot use the registered expander");
    assert!(
        error.to_string().contains(
            "proc-macro version mismatch for serde_derive: resolved 1.0.227, supported 1.0.228"
        ),
        "{error}"
    );
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_lowers_an_impl_from_the_registered_thiserror_expansion() {
    if run_with_native_tools_only(
        "llvm_ir_backend_lowers_an_impl_from_the_registered_thiserror_expansion",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let registry = fixture.root.join("registry");
    // Supply the trait namespace to isolate the impl handoff from sysroot
    // loading. The generic call requires the impl produced by the derive.
    let contract = "pub mod error { pub trait Error {} }";
    let app = r#"
        #![no_std]
        use error_macros::Error as Failure;

        mod packet {
            use super::Failure;
            #[doc = "A card with a registered derive alias."]
            #[derive(Debug, Failure)]
            pub struct Broken;
        }

        fn test<T: std::error::Error>(_input: &T) -> i32 { 42 }
        fn main() -> i32 { let broken = packet::Broken; test(&broken) }
    "#;
    write_rust_workspace_fixture(&fixture, &[("std", &[], contract), ("app", &["std"], app)]);
    write_workspace_file(
        &fixture.root,
        "app/Cargo.toml",
        "[package]\nname = 'app'\nversion = '0.1.0'\nedition = '2021'\n\
         [dependencies]\nstd = { path = '../std' }\nerror_macros = { package = 'thiserror-impl', version = '=1.0.69' }\n",
    );
    write_workspace_file(
        &fixture.root,
        "Cargo.lock",
        "version = 4\n\
         [[package]]\nname = 'app'\nversion = '0.1.0'\ndependencies = ['std', 'thiserror-impl']\n\
         [[package]]\nname = 'thiserror-impl'\nversion = '1.0.69'\n\
         source = 'registry+https://github.com/rust-lang/crates.io-index'\n",
    );
    write_workspace_file(
        &registry,
        "thiserror-impl-1.0.69/Cargo.toml",
        "[package]\nname = 'thiserror-impl'\nversion = '1.0.69'\n[lib]\nproc-macro = true\n",
    );
    write_workspace_file(
        &registry,
        "thiserror-impl-1.0.69/src/lib.rs",
        "The target compiler must never read this as Rust source.",
    );
    let result = fixture
        .handoff()
        .build_rust_workspace_with_source_roots(
            &fixture.root.join("Cargo.toml"),
            "app",
            &RustWorkspaceFeatures::default(),
            &[registry],
        )
        .unwrap();
    assert_eq!(result.rebuilt.len(), 2);
    assert_eq!(result.build_script_executions, 0);
    assert_eq!(exit_code(&result.executable), 42);
}

#[test]
fn llvm_ir_backend_source_text_derives_keep_same_named_nested_types_distinct() {
    use laminaria_ir::rust_frontend::{RustConfiguration, RustDeriveCrate, RustGraphUnit};

    if run_with_native_tools_only(
        "llvm_ir_backend_source_text_derives_keep_same_named_nested_types_distinct",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let sources = [
        RustGraphUnit {
            name: "std",
            source_file: Path::new("std.rs"),
            source: "pub mod error { pub trait Error {} }",
            dependencies: &[],
        },
        RustGraphUnit {
            name: "app",
            source_file: Path::new("app.rs"),
            source: r#"
                #![no_std]
                use error_macros::Error as Failure;
                mod left {
                    #[derive(super::Failure)]
                    pub struct Broken;
                }
                mod right {
                    pub mod nested {
                        #[derive(crate::Failure)]
                        pub struct Broken;
                    }
                }
                fn test<T: std::error::Error>(_input: &T) -> i32 { 21 }
                fn main() -> i32 {
                    let left = left::Broken;
                    let right = right::nested::Broken;
                    test(&left) + test(&right)
                }
            "#,
            dependencies: &["std"],
        },
    ];
    let target = format!("{}-linux", std::env::consts::ARCH);
    let mut config = RustConfiguration::for_target(&target);
    config.derive_dependencies.insert(
        "error_macros".into(),
        ("thiserror_impl_locked".into(), RustDeriveCrate::Thiserror),
    );
    let result = fixture
        .handoff()
        .build_rust_graph_configured(&sources, &BTreeMap::from([("app", config)]))
        .unwrap();
    assert_eq!(result.instantiations.len(), 2);
    assert_eq!(exit_code(&result.executable), 42);
}

#[test]
fn llvm_ir_backend_registers_serde_derive_from_path_and_locked_git() {
    use laminaria_run::llvm_handoff::{inspect_rust_workspace, RustProcMacroBoundary};

    if run_with_native_tools_only("llvm_ir_backend_registers_serde_derive_from_path_and_locked_git")
    {
        return;
    }
    let fixture = Fixture::new();
    let manifest = fixture.root.join("Cargo.toml");
    let roots = [fixture.root.join("sources")];
    write_rust_workspace_fixture(
        &fixture,
        &[(
            "app",
            &[],
            r#"
            #[derive(wire_macros::Serialize)]
            #[serde(nonexistent)]
            struct Invalid;
            fn main() -> i32 { 42 }
        "#,
        )],
    );
    write_workspace_file(
        &fixture.root,
        "sources/serde_derive-1.0.228/Cargo.toml",
        "[package]\nname = 'serde_derive'\nversion = '1.0.228'\n[lib]\nproc-macro = true\n",
    );
    write_workspace_file(
        &fixture.root,
        "sources/serde_derive-1.0.228/src/lib.rs",
        "must never lower the proc-macro target",
    );
    let features = RustWorkspaceFeatures::default();
    let mut handoff = fixture.handoff();
    for dependency in [
        "path = '../sources/serde_derive-1.0.228'",
        "git = 'https://example.invalid/serde'",
    ] {
        write_workspace_file(
            &fixture.root,
            "app/Cargo.toml",
            &format!(
                "[package]\nname = 'app'\nversion = '0.1.0'\nedition = '2021'\n\
                 [dependencies]\nwire_macros = {{ package = 'serde_derive', {dependency}, version = '=1.0.228' }}\n"
            ),
        );
        if dependency.starts_with("git") {
            write_workspace_file(
                &fixture.root,
                "Cargo.lock",
                "version = 4\n\
                 [[package]]\nname = 'app'\nversion = '0.1.0'\ndependencies = ['serde_derive']\n\
                 [[package]]\nname = 'serde_derive'\nversion = '1.0.228'\n\
                 source = 'git+https://example.invalid/serde#0123456789abcdef0123456789abcdef01234567'\n",
            );
        }
        let units = inspect_rust_workspace(&manifest, "app", &features, &roots).unwrap();
        assert_eq!(units[0].proc_macro_boundary, RustProcMacroBoundary::Native);
        let error = handoff
            .build_rust_workspace_with_source_roots(&manifest, "app", &features, &roots)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("unknown serde container attribute"),
            "{error}"
        );
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_reports_import_error_before_lowering_without_derives() {
    if run_with_native_tools_only(
        "llvm_ir_backend_reports_import_error_before_lowering_without_derives",
    ) {
        return;
    }
    let fixture = Fixture::new();
    write_rust_workspace_fixture(
        &fixture,
        &[(
            "app",
            &[],
            r#"
        mod packets { struct Private; }
        use packets::Private;
        union Unsupported { field: i32 }
        fn main() {}
    "#,
        )],
    );
    let error = fixture
        .handoff()
        .build_rust_workspace(&fixture.root.join("Cargo.toml"), "app")
        .unwrap_err()
        .to_string();
    assert!(error.contains("packets::Private"), "{error}");
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_macro_generated_external_module_and_inner_expr_binding() {
    if run_with_native_tools_only(
        "llvm_ir_backend_macro_generated_external_module_and_inner_expr_binding",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let frontend = r#"
        #[macro_use]
        mod crate_root;
        crate_root!();
        macro_rules! value {
            ($ty:ident $(<$lifetime:tt>)*) => { 21 };
            ($($token:tt)*) => { 0 };
        }
        pub fn answer() -> i32 { inner!((value!(Input<'a>)) * 2) }
    "#;
    let facade = "pub use serde_core::{answer, de};";
    let app = r#"
        use serde::de::DeserializeOwned;
        struct Packet;
        impl DeserializeOwned for Packet {}
        fn answer<T: DeserializeOwned>(_input: &T) -> i32 { serde::answer() }
        fn main() -> i32 { let packet = Packet; answer(&packet) }
    "#;
    write_rust_workspace_fixture(
        &fixture,
        &[
            ("serde_core", &[], frontend),
            ("serde", &["serde_core"], facade),
            ("app", &["serde"], app),
        ],
    );
    write_workspace_file(
        &fixture.root,
        "serde_core/src/crate_root.rs",
        r#"
            macro_rules! crate_root {
                () => {
                    macro_rules! inner { ($expr:expr) => { $expr } }
                    pub mod de;
                };
            }
        "#,
    );
    write_workspace_file(
        &fixture.root,
        "serde_core/src/de/mod.rs",
        "pub trait DeserializeOwned {}",
    );
    let result = fixture
        .handoff()
        .build_rust_workspace(&fixture.root.join("Cargo.toml"), "app")
        .unwrap();
    assert_eq!(exit_code(&result.executable), 42);
}

#[test]
fn llvm_ir_backend_builtin_derives_and_body_only_relink() {
    use laminaria_ir::rust_frontend::{lower_rust_graph, RustGraphUnit};

    if run_with_native_tools_only("llvm_ir_backend_builtin_derives_and_body_only_relink") {
        return;
    }
    let fixture = Fixture::new();
    let rendered = fixture.root.join("rendered");
    let engine = r#"
        #[derive(std::fmt::Debug, Default, Hash, PartialEq, Eq, PartialOrd, Ord)]
        pub struct Key {
            pub first_item: i32,
            pub label: String,
            pub scratch: i32,
        }

        #[derive(Debug, Default, Hash, PartialEq, Eq, PartialOrd, Ord)]
        pub enum Choice {
            #[default]
            Empty,
            Pair(i32, i32),
            NamedEntry { item: i32 },
        }

        #[derive(Debug, Default)]
        pub struct Token(pub i32);
        #[derive(Debug, Default)]
        pub struct Unit;

        #[derive(Debug, Default)]
        pub struct Nested(pub Vec<Option<String>>, pub [bool; 2]);

        #[derive(PartialEq, PartialOrd)]
        pub struct Measurement(pub f64, pub i32);

        pub fn order<T: Ord>(a: &T, b: &T) -> std::cmp::Ordering { Ord::cmp(a, b) }

        pub fn bonus() -> i32 { 40 }
    "#;
    let app = r#"
        use engine::{Key, Choice, Token, Unit, Nested, Measurement};
        use std::{cmp::Ordering, collections::{HashMap, HashSet}};

        fn main() -> i32 {
            let default: Key = Default::default();
            let key = Key { first_item: 7, label: String::from("α\n"), scratch: 9 };
            if !(default < key && default <= key && key > default && key >= default) { return 1; }
            if key.partial_cmp(&default) != Some(Ordering::Greater) { return 2; }
            if engine::order(&default, &key) != Ordering::Less { return 3; }
            if PartialOrd::partial_cmp(&key, &key) != Some(Ordering::Equal) { return 4; }
            let mut keys: HashMap<Key, i32> = HashMap::new();
            keys.insert(key, 3);
            let key = Key { first_item: 7, label: String::from("α\n"), scratch: 9 };
            if *keys.get(&key).unwrap() != 3 { return 5; }
            let mut choices: HashSet<Choice> = HashSet::new();
            choices.insert(Choice::Pair(1, 2));
            if !choices.contains(&Choice::Pair(1, 2)) || choices.contains(&Choice::Pair(2, 1)) { return 6; }
            let choice = Choice::default();
            if choice != Choice::Empty || Choice::Pair(1, 7).cmp(&Choice::NamedEntry { item: -9 }) != Ordering::Less { return 7; }

            let out = Choice::NamedEntry { item: 12 };
            let ordinary = Measurement(1.0f64, 0);
            let unordered = Measurement(f64::from_bits(0x7ff8000000000000u64), 0);
            if unordered.partial_cmp(&ordinary).is_some() || unordered < ordinary || unordered <= ordinary || unordered > ordinary || unordered >= ordinary { return 17; }
            let mut values = Vec::<Option<String>>::new();
            values.push(Some(String::from("ready")));
            values.push(None);
            let nested = Nested(values, [true, false]);
            let nested_text = format!("{:?}", nested);
            if nested_text.as_str() != "Nested([Some(\"ready\"), None], [true, false])" { return 18; }

            let text = format!("{:?}|{:?}|{:?}|{:?}", key, out, Token::default(), Unit::default());
            if std::fs::write("OUTPUT", text.as_bytes()).is_err() { return 16; }
            engine::bonus() + 2
        }
    "#.replace("OUTPUT", rendered.to_str().unwrap());
    let engine_path = fixture.root.join("engine.rs");
    let app_path = fixture.root.join("app.rs");
    let units = |engine| {
        [
            RustGraphUnit {
                name: "engine",
                source_file: &engine_path,
                source: engine,
                dependencies: &[],
            },
            RustGraphUnit {
                name: "app",
                source_file: &app_path,
                source: &app,
                dependencies: &["engine"],
            },
        ]
    };
    let assert_output = |source, result: &BuildResult, expected| {
        let graph =
            lower_rust_graph(&units(source), &format!("{}-linux", std::env::consts::ARCH)).unwrap();
        let interpreted = evaluate_lowered_workspace(graph).unwrap();
        assert_eq!(interpreted, expected);
        let text = fs::read(&rendered).unwrap();
        assert_eq!(text, "Key { first_item: 7, label: \"α\\n\", scratch: 9 }|NamedEntry { item: 12 }|Token(0)|Unit".as_bytes());
        fs::remove_file(&rendered).unwrap();
        assert_eq!(exit_code(&result.executable), interpreted);
        assert_eq!(fs::read(&rendered).unwrap(), text);
    };

    let mut handoff = fixture.handoff();
    let first = handoff.build_rust_graph(&units(engine)).unwrap();
    assert_output(engine, &first, 42);
    assert_eq!(first.instantiations.len(), 1);
    assert_eq!(first.build_script_executions, 0);
    fixture.assert_calls(3, 1);

    let changed = engine.replace("bonus() -> i32 { 40 }", "bonus() -> i32 { 41 }");
    let second = handoff.build_rust_graph(&units(&changed)).unwrap();
    assert_output(&changed, &second, 43);
    assert_eq!(second.rebuilt, [("engine".into(), DirtyReason::BodyOnly)]);
    assert_eq!(second.llvm_invocations, 0);
    assert!(second.relinked);
    fixture.assert_calls(1, 1);
}

#[test]
fn llvm_ir_backend_step_25d_rejects_unknown_macros_and_undeclared_cfg_values() {
    use laminaria_run::llvm_handoff::{inspect_rust_workspace, RustProcMacroBoundary};

    if run_with_native_tools_only(
        "llvm_ir_backend_step_25d_rejects_unknown_macros_and_undeclared_cfg_values",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let manifest = fixture.root.join("Cargo.toml");
    let units = [
        ("custom_macro", &[][..], "macro code must not reach LLVM"),
        ("app", &["custom_macro"][..], "fn main() -> i32 { 0 }"),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    write_workspace_file(
        &fixture.root,
        "custom_macro/Cargo.toml",
        "[package]\nname = 'custom_macro'\n[lib]\nproc-macro = true\n",
    );
    let inspected =
        inspect_rust_workspace(&manifest, "app", &RustWorkspaceFeatures::default(), &[]).unwrap();
    assert_eq!(
        inspected[0].proc_macro_boundary,
        RustProcMacroBoundary::Unsupported
    );

    let mut handoff = fixture.handoff();
    let error = handoff
        .build_rust_workspace(&manifest, "app")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("custom_macro") && error.contains("proc-macro target is unsupported"),
        "{error}"
    );
    fixture.assert_calls(0, 0);

    write_rust_workspace_fixture(&fixture, &[("app", &[], "fn main() -> i32 { 0 }")]);
    write_workspace_file(
        &fixture.root,
        "app/build.rs",
        r#"fn main() {
        println!("cargo:rustc-check-cfg=cfg(mode, values(\"known\"))");
        println!("cargo:rustc-cfg=mode=\"known\"");
        println!("cargo:rerun-if-changed=build.rs");
    }"#,
    );
    handoff.build_rust_workspace(&manifest, "app").unwrap();
    fixture.assert_calls(2, 2);
    write_workspace_file(
        &fixture.root,
        "app/src/main.rs",
        r#"
        #[cfg(mode = "typo")] fn broken() -> i32 { 1 }
        fn main() -> i32 { 0 }
    "#,
    );
    let error = handoff
        .build_rust_workspace(&manifest, "app")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("unexpected cfg value for 'mode'") && error.contains("typo"),
        "{error}"
    );
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_step_25e_shared_const_instances_and_unsafe_body_only_relink() {
    if run_with_native_tools_only(
        "llvm_ir_backend_step_25e_shared_const_instances_and_unsafe_body_only_relink",
    ) {
        return;
    }

    let fixture = Fixture::new();
    let rendered = fixture.root.join("rendered");
    let manifest = fixture.root.join("Cargo.toml");
    let engine = r#"
        use core::ffi::{c_char, c_int, c_void};
        use core::ptr::{self, copy_nonoverlapping};
        use std::slice;

        pub const fn width(seed: usize) -> usize {
            let bits = (seed ^ 3) & (!0usize & 7);
            if bits >= 2 { (bits + 1) * 6 / 3 - 2 } else { 3 }
        }
        pub const COUNT: usize = width(1);

        pub struct FixedBuf<T, const N: usize> { data: [T; N] }
        impl<T: Copy, const N: usize> FixedBuf<T, N> {
            pub fn filled(value: T) -> Self { Self { data: [value; N] } }
            pub fn len(&self) -> usize { N }
        }

        pub fn transfer<T: Copy, const N: usize>(input: &[T; N], fill: T) -> FixedBuf<T, N> {
            let mut result = FixedBuf::<T, N>::filled(fill);
            unsafe { copy_nonoverlapping(input.as_ptr(), result.data.as_mut_ptr(), N); }
            result
        }

        pub fn sum_array<const N: usize>(xs: &[u64; N]) -> u64 {
            let mut sum = 0u64;
            let mut index = 0usize;
            while index < N {
                sum += xs[index];
                index += 1;
            }
            sum
        }

        extern "C" {
            fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> c_int;
            #[link_name = "strlen"]
            fn c_length(s: *const c_char) -> usize;
        }

        unsafe fn read_at(ptr: *const u64, n: isize) -> u64 { ptr.offset(n).read() }
        unsafe fn read_view<'a>(ptr: *const u64, len: usize) -> &'a [u64] {
            core::slice::from_raw_parts(ptr, len)
        }

        pub fn exercise(mut result: FixedBuf<u64, COUNT>) -> u64 {
            let mut empty: Vec<u64> = Vec::new();
            if empty.as_ptr().is_null() || empty.as_mut_ptr().is_null() { return 204; }
            let null: *const u64 = ptr::null();
            let mutable_null = std::ptr::null_mut::<u64>();
            if !null.is_null() || !mutable_null.is_null() { return 200; }
            let mut scalar = 5u64;
            let local = &mut scalar as *mut u64;
            let n = result.len();
            unsafe {
                local.write(6);
                let start = result.data.as_mut_ptr();
                let shared = &scalar as *const u64;
                let second = start.add(2).sub(1);
                second.write(second.read() + *shared);
                *start = read_at(start.cast_const(), 0) + 1;
                let last = *start + 4;
                let view = slice::from_raw_parts_mut(start, n);
                view[3] = last;
                let read = read_view(result.data.as_ptr(), n);
                let byte = read.as_ptr().cast::<u8>().add(1).read();
                if byte != 0 { return 203; }
                let spelling = b"four\0";
                let other = b"five\0";
                let compared = memcmp(spelling.as_ptr().cast::<c_void>(), other.as_ptr().cast::<c_void>(), 1);
                if compared != 0 { return 201; }
                let same = memcmp(read.as_ptr().cast::<c_void>(), read.as_ptr().cast::<c_void>(), n * 8);
                let ordered = memcmp(spelling.as_ptr().add(1).cast::<c_void>(), other.as_ptr().add(1).cast::<c_void>(), 1);
                if same != 0 || ordered != 6 { return 202; }
                sum_array(&result.data) + read[2] + c_length(spelling.as_ptr().cast::<c_char>()) as u64 + *shared
            }
        }
        #[inline(never)]
        pub fn bonus() -> i32 { 4 }
    "#;
    let left = r#"
        pub fn run() -> u64 {
            let data = [1u64, 2, 3, 4];
            let value: engine::FixedBuf<u64, { engine::width(1) }> = engine::transfer(&data, 0);
            engine::exercise(value)
        }
    "#;
    let right = r#"
        pub fn run() -> u64 {
            let data = [2u64, 3, 4, 5];
            engine::exercise(engine::transfer::<u64, 4>(&data, 0))
        }
    "#;
    let app = r#"
        fn main() -> i32 {
            let own = engine::exercise(engine::transfer::<u64, { 2 + 2 }>(&[3, 4, 5, 6], 0));
            let short = engine::sum_array(&[1, 2, 3]);
            let checked: [u64; engine::width(2)] = [1, 2, 3];
            if short != engine::sum_array::<{ engine::width(2) }>(&checked) { return 211; }
            let folded: [u64; engine::width(1)] = [3u64; engine::COUNT];
            let result = left::run() + right::run() + own + short + folded[0] + engine::width(1) as u64;
            let text = format!("{}", result);
            if std::fs::write("OUTPUT", text.as_bytes()).is_err() { return 210; }
            engine::bonus()
        }
    "#.replace("OUTPUT", rendered.to_str().unwrap());
    let units = [
        ("engine", &[][..], engine),
        ("left", &["engine"][..], left),
        ("right", &["engine"][..], right),
        ("app", &["left", "right", "engine"][..], app.as_str()),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let mut handoff = fixture.handoff();
    let build = |handoff: &mut LlvmHandoff<LlvmIrBackend>| {
        handoff.build_rust_workspace(&manifest, "app").unwrap()
    };
    let verify_output = |result: &BuildResult, expected| {
        let interpreted = interpret_rust_workspace_fixture(&fixture, &units);
        assert_eq!(interpreted, expected);
        let interpreted_bytes = fs::read(&rendered).unwrap();
        fs::remove_file(&rendered).unwrap();
        assert_eq!(exit_code(&result.executable), interpreted);
        assert_eq!(fs::read(&rendered).unwrap(), interpreted_bytes);
        assert_eq!(interpreted_bytes, b"124");
        fs::remove_file(&rendered).unwrap();
    };

    let first = build(&mut handoff);
    verify_output(&first, 4);
    let graph = lower_workspace_fixture(&fixture, &units, &[]);
    let key = graph
        .instances
        .keys()
        .find(|key| key.declaration_id == "engine::transfer")
        .unwrap();
    assert_eq!(key.type_arguments, ["u64"]);
    assert_eq!(key.const_generic_values, ["4"]);
    let callers = graph
        .requests
        .iter()
        .filter(|request| request.key == *key)
        .map(|request| request.requesting_declaration.as_str())
        .collect::<Vec<_>>();
    assert_eq!(callers, ["left::run", "main", "right::run"]);
    assert_eq!(graph.instances[key].program.functions.len(), 1);
    assert_eq!(
        first
            .instantiations
            .keys()
            .filter(|key| key.declaration_id == "engine::transfer")
            .count(),
        1
    );
    assert_eq!(first.llvm_invocations, 5);
    assert_eq!(
        first
            .instantiations
            .keys()
            .filter(|key| key.declaration_id == "engine::sum_array")
            .map(|key| key.const_generic_values.as_slice())
            .collect::<Vec<_>>(),
        [&["3".to_owned()][..], &["4".to_owned()][..]],
    );
    fixture.assert_calls(9, 1);

    let changed = engine.replace("bonus() -> i32 { 4 }", "bonus() -> i32 { 5 }");
    write_workspace_file(&fixture.root, "engine/src/lib.rs", &changed);
    let second = build(&mut handoff);
    assert_eq!(second.rebuilt, [("engine".into(), DirtyReason::BodyOnly)]);
    assert_eq!(second.llvm_invocations, 0);
    assert!(second.relinked);
    verify_output(&second, 5);
    fixture.assert_calls(1, 1);
}

#[test]
fn llvm_ir_backend_step_25e_rejects_unsafe_operations_before_codegen() {
    if run_with_native_tools_only(
        "llvm_ir_backend_step_25e_rejects_unsafe_operations_before_codegen",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let engine = r#"
        pub unsafe fn imported() -> i32 { 7 }
        extern "C" { pub fn strlen(s: *const u8) -> usize; }
    "#;
    let owner = PreparedRustUnit::new("engine", engine, &[]).unwrap();
    for (source, operation) in [
        (
            "fn main() -> i32 { engine::imported() }",
            "call to unsafe function",
        ),
        (
            r#"fn main() -> i32 { engine::strlen(b"x\0".as_ptr()) as i32 }"#,
            "call to extern",
        ),
    ] {
        let error = PreparedRustUnit::new("app", source, &[("engine", owner.interface())])
            .err()
            .expect("unsafe call must be rejected while preparing the source unit");
        assert!(error.to_string().contains(operation), "{error}");
    }
    let app = r#"
        use core::ptr;
        use std::slice;
        extern "C" { fn strlen(s: *const u8) -> usize; }
        unsafe fn local() -> i32 { 3 }
        unsafe fn generic<const N: usize>() -> usize { N }
        fn main() {
            let value = 1u8;
            let p = &value as *const u8;
            let mut target = 0u8;
            let q = &mut target as *mut u8;
            unsafe { let _ = *p; }
            OPERATION
        }
    "#;
    let units = [("engine", &[][..], engine), ("app", &["engine"][..], app)];
    write_rust_workspace_fixture(&fixture, &units);
    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    for (operation, diagnostic) in [
        ("let _ = *p;", "raw pointer dereference"),
        ("*q = 1;", "raw pointer dereference"),
        ("let _ = p.read();", "raw pointer read"),
        ("q.write(1);", "raw pointer write"),
        ("local();", "call to unsafe function"),
        ("engine::imported();", "call to unsafe function"),
        ("generic::<1>();", "call to unsafe function"),
        ("strlen(p);", "call to extern"),
        ("engine::strlen(p);", "call to extern"),
        (
            "ptr::copy_nonoverlapping(p, q, 1);",
            "ptr::copy_nonoverlapping",
        ),
        (
            "let _ = slice::from_raw_parts(p, 1);",
            "slice::from_raw_parts",
        ),
        (
            "let _ = slice::from_raw_parts_mut(q, 1);",
            "slice::from_raw_parts_mut",
        ),
    ] {
        write_workspace_file(
            &fixture.root,
            "app/src/main.rs",
            &app.replace("OPERATION", operation),
        );
        let error = handoff
            .build_rust_workspace(&manifest, "app")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(diagnostic) && error.contains("requires an unsafe context"),
            "{operation}: {error}"
        );
        fixture.assert_calls(0, 0);
    }
    let source = r#"fn main() -> i32 { unsafe { engine::strlen(b"ok\0".as_ptr()) as i32 } }"#;
    let app = PreparedRustUnit::new("app", source, &[("engine", owner.interface())]).unwrap();
    let result = handoff
        .build(&[owner.as_unit(&[]), app.as_unit(&["engine"])])
        .unwrap();
    assert_eq!(exit_code(&result.executable), 2);
    fixture.assert_calls(2, 1);
}

#[test]
fn llvm_ir_backend_step_25f_locked_leaf_macros_and_body_only_relink() {
    use laminaria_ir::rust_frontend::{
        lower_rust_crates_configured, RustConfiguration, RustCrateSource,
    };
    use laminaria_run::llvm_handoff::inspect_rust_workspace;

    if run_with_native_tools_only(
        "llvm_ir_backend_step_25f_locked_leaf_macros_and_body_only_relink",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let vendor = fixture.root.join("vendor");
    let output = fixture.root.join("result");
    let manifest = fixture.root.join("Cargo.toml");
    let features = RustWorkspaceFeatures::default();
    let target = format!("{}-unknown-linux-gnu", std::env::consts::ARCH);
    let app = r#"
        fn main() -> i32 {
            let score = checksum::score(b"abc");
            let text = format!("{}", score);
            if std::fs::write("RESULT", text.as_bytes()).is_err() { return 1; }
            0
        }
    "#
    .replace("RESULT", output.to_str().unwrap());
    let baseline = r#"
        fn next(state: &mut u8, digit: u8) -> u8 {
            *state = *state * 2 + digit;
            *state
        }

        fn length(calls: &mut usize, len: usize) -> usize {
            *calls += 1;
            len
        }

        #[inline(never)]
        pub fn score(input: &[u8]) -> i32 {
            let mut state = crate::Flags::LOW;
            let mut start = crate::Flags::HIGH;
            mask_defs::_core::mem::swap(&mut state, &mut start);
            let mut calls = 0usize;
            let empty: Vec<u8> = vec![next(&mut state, 1); length(&mut calls, 0)];
            let data = vec![next(&mut state, 2), next(&mut state, 3),];
            let fill = vec![next(&mut state, 4); length(&mut calls, input.len())];
            let typed = vec![1, 2u8];
            let shared = &typed[0] as *const u8;
            if shared.is_null() || !empty.is_empty() || fill.len() != input.len()
                || !cfg!(all(unix, not(windows))) {
                return 1;
            }
            data[0] as i32 + data[1] as i32 + fill[2] as i32 + calls as i32 + 200
        }
    "#;
    for (path, source) in [
        ("Cargo.toml", "[package]\nname = 'app'\nversion = '0.1.0'\n[dependencies]\nchecksum = { path = 'checksum' }"),
        ("Cargo.lock", r#"
version = 4
[[package]]
name = "app"
version = "0.1.0"
dependencies = ["checksum"]
[[package]]
name = "checksum"
version = "0.1.0"
dependencies = ["cfg_switch", "mask_defs"]
[[package]]
name = "cfg_switch"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
[[package]]
name = "mask_defs"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#),
        ("src/main.rs", app.as_str()),
        ("checksum/Cargo.toml", "[package]\nname = 'checksum'\nversion = '0.1.0'\n[dependencies]\ncfg_switch = '1'\nmask_defs = '1'"),
        ("checksum/src/lib.rs", r#"
            #![cfg_attr(not(test), no_std)]
            #![forbid(unsafe_code)]
            #[test]
            fn private_test() { unsupported_test_only_macro!(); }

            cfg_switch::choose! {
                if #[cfg(windows)] { mod missing; }
                else if #[cfg(all(unix, target_os = "linux"))] {
                    #[cfg_attr(unix, cfg_attr(target_os = "linux", path = "baseline.rs"), allow(dead_code))]
                    mod routine;
                    pub use self::routine::score;
                } else if #[cfg(unix)] { mod must_not_be_loaded; }
                else { mod fallback; }
            }
            cfg_switch::choose! { if #[cfg(test)] { mod other_missing; } }

            mask_defs::flags! {
                #[allow(dead_code)]
                pub(crate) struct Flags: u8 {
                    #[allow(dead_code)]
                    #[cfg_attr(unix, cfg(windows))]
                    const INACTIVE = unknown_function();
                    const LOW = 2;
                    #[allow(dead_code)]
                    const HIGH = 1;
                }
            }
        "#),
        ("checksum/src/baseline.rs", baseline),
        ("vendor/cfg_switch-1.0.0/Cargo.toml", "[package]\nname = 'cfg_switch'\nversion = '1.0.0'"),
        ("vendor/cfg_switch-1.0.0/src/lib.rs", r#"
            #![no_std]
            #![cfg_attr(docsrs, feature(doc_cfg))]
            #[macro_export]
            macro_rules! choose {
                (if #[cfg($($first:tt)+)] {$($body:tt)*}
                 $(else if #[cfg($($case:tt)+)] {$($more:tt)*})*
                 $(else {$($last:tt)*})?) => {
                    $crate::choose! { @scan ();
                        (($($first)+) ($($body)*)),
                        $((($($case)+) ($($more)*)),)*
                        $((() ($($last)*)),)?
                    }
                };
                (@scan ($(( $($previous:tt)+ ),)*);) => {};
                (@scan ($(( $($previous:tt)+ ),)*);
                    (($( $($current:tt)+ )?) ($($body:tt)*)), $($rest:tt)*
                ) => {
                    #[cfg(all($($($current)+,)? not(any($($($previous)+),*))))]
                    $crate::choose! { @emit $($body)* }
                    $crate::choose! { @scan ($(( $($previous)+ ),)* $(( $($current)+ ),)?);
                        $($rest)*
                    }
                };
                (@emit $($body:tt)*) => { $($body)* };
            }
        "#),
        ("vendor/mask_defs-1.0.0/Cargo.toml", "[package]\nname = 'mask_defs'\nversion = '1.0.0'"),
        ("vendor/mask_defs-1.0.0/src/lib.rs", r#"
            #![no_std]
            #[doc(hidden)]
            pub extern crate core as _core;

            #[macro_export(local_inner_macros)]
            macro_rules! flags {
                ($(#[$outer:meta])* $vis:vis struct $name:ident: $width:ty {
                    $($(#[$inner:meta])* const $key:ident = $value:expr;)*
                }) => {
                    $(#[$outer])*
                    $vis struct $name { bits: $width }
                    flag_members! { $name: $width {
                        $($(#[$inner])* $key = $value;)*
                    } }
                };
            }

            #[macro_export]
            #[doc(hidden)]
            macro_rules! flag_members {
                ($name:ident: $width:ty { $($(#[$inner:meta])* $key:ident = $value:expr;)* }) => {
                    impl $name { $($(#[$inner])* pub const $key: $width = $value;)* }
                };
            }
        "#),
    ] {
        write_workspace_file(&fixture.root, path, source);
    }

    let roots = [vendor];
    let mut handoff = fixture.handoff();
    let mut build =
        || handoff.build_rust_workspace_with_source_roots(&manifest, "app", &features, &roots);
    let verify = |result: &BuildResult, expected: &[u8]| {
        let resolved = inspect_rust_workspace(&manifest, "app", &features, &roots).unwrap();
        let aliases: Vec<Vec<_>> = resolved
            .iter()
            .map(|unit| {
                unit.dependencies
                    .iter()
                    .map(|(alias, owner)| (alias.as_str(), owner.as_str()))
                    .collect()
            })
            .collect();
        let sources: Vec<_> = resolved
            .iter()
            .zip(&aliases)
            .map(|(unit, dependencies)| {
                let mut config = RustConfiguration::for_target(&target);
                config.features.clone_from(&unit.features);
                (
                    RustCrateSource {
                        name: &unit.name,
                        root: &unit.root,
                        dependencies,
                        entry_point: unit.entry_point,
                    },
                    config,
                )
            })
            .collect();
        let ir = lower_rust_crates_configured(&sources, &target).unwrap();
        let interpreted = evaluate_lowered_workspace(ir).unwrap();
        let interpreted_bytes = fs::read(&output).unwrap();
        fs::remove_file(&output).unwrap();
        assert_eq!(interpreted, 0);
        assert_eq!(exit_code(&result.executable), interpreted);
        assert_eq!(fs::read(&output).unwrap(), interpreted_bytes);
        assert_eq!(interpreted_bytes, expected);
        fs::remove_file(&output).unwrap();
    };

    let first = build().unwrap();
    verify(&first, b"271");
    fixture.assert_calls(4, 1);

    write_workspace_file(
        &fixture.root,
        "checksum/src/baseline.rs",
        &baseline.replace("+ 200", "+ 201"),
    );
    let changed = build().unwrap();
    assert_eq!(
        changed.rebuilt,
        [("checksum".into(), DirtyReason::BodyOnly)]
    );
    assert!(changed.relinked);
    verify(&changed, b"272");
    fixture.assert_calls(1, 1);

    for (source, diagnosis) in [
        (
            "fn main() -> i32 { let x = 1u8; let p = &x as *mut u8; 0 }",
            "invalid as cast",
        ),
        (
            "fn main() -> i32 { checksum::Flags::HIGH as i32 }",
            "unknown or private item",
        ),
        (
            "#[cfg_attr(unix, cfg(unknown_gate()))] fn main() -> i32 { 0 }",
            "unsupported cfg combinator 'unknown_gate'",
        ),
        (
            "macro_rules! zip { (($($key:ident),*); ($($value:expr),*)) => { $(let $key = $value;)* }; } fn main() -> i32 { zip!((a, b); (1)); 0 }",
            "macro repetition lengths differ",
        ),
    ] {
        write_workspace_file(&fixture.root, "src/main.rs", source);
        let error = build().unwrap_err().to_string();
        assert!(error.contains(diagnosis), "{error}");
        fixture.assert_calls(0, 0);
    }
}

#[test]
#[cfg(target_arch = "x86_64")]
fn llvm_ir_backend_step_25g_writers_cfg_and_never_relink() {
    use laminaria_ir::interpreter::EvalError;
    use std::os::unix::process::ExitStatusExt;

    if run_with_native_tools_only("llvm_ir_backend_step_25g_writers_cfg_and_never_relink") {
        return;
    }

    let fixture = Fixture::new();
    let output = fixture.root.join("formatted");
    let manifest = fixture.root.join("Cargo.toml");
    let dependency = r#"
        use core::fmt;
        pub struct Number(pub u8);
        impl fmt::Display for Number {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                core::write!(f, "n={:02x}", self.0)
            }
        }

        impl fmt::Debug for Number {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("debug")
            }
        }

        #[inline(never)]
        #[cfg(target_feature = "sse2")]
        #[target_feature(enable = "sse2")]
        pub unsafe fn number() -> Number {
            Number(10)
        }

        #[cfg(target_feature = "avx2")]
        mod unavailable;
    "#;
    let app = r#"
        use std::fmt;

        struct Buffer { text: String }
        impl fmt::Write for Buffer {
            fn write_str(&mut self, text: &str) -> fmt::Result {
                self.text.push_str(text);
                Ok(())
            }
        }
        fn touch(count: &mut i32) -> i32 {
            *count += 1;
            *count
        }
        fn tail() -> i32 { panic!("tail"); }
        fn main() -> i32 {
            let mut calls = 0;
            debug_assert!(touch(&mut calls) != 0, "called");
            debug_assert_eq!(touch(&mut calls), 1, "count {}", calls);
            debug_assert_ne!(touch(&mut calls), 0);
            assert!(cfg!(all(target_feature = "sse", target_feature = "sse2")), "target");
            assert_eq!(cfg!(any(target_feature = "avx2", target_feature = "neon")), false);
            assert_ne!(touch(&mut calls), touch(&mut calls), "called {}", tail());
            assert_eq!(calls, 2);

            let number = match cfg!(target_feature = "sse2") {
                false => unreachable!(),
                true => unsafe { sample::number() },
            };
            let hex = if calls == 2 { 0xabu8 } else { panic!("calls: {}", calls) };
            let mut custom = Buffer { text: String::new() };
            write!(&mut custom, "{number} / {number:?}").unwrap();
            let mut text = String::from("head ");
            writeln!(&mut text, "{} {hex:#06X} {2}{1}{2}", custom.text.as_str(), "a", "b").unwrap();
            let mut bytes: Vec<u8> = vec![b'>'];
            write!(&mut bytes, "{}", text).unwrap();
            writeln!(&mut bytes).unwrap();
            std::fs::write("OUTPUT_PATH", bytes.as_slice()).unwrap();
            calls + 15
        }
    "#
    .replace("OUTPUT_PATH", output.to_str().unwrap());

    let units = [
        ("sample", &[] as &[&str], dependency),
        ("app", &["sample"], app.as_str()),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let mut handoff = fixture.handoff();
    let mut build = || {
        handoff.build_rust_workspace_with_source_roots(
            &manifest,
            "app",
            &RustWorkspaceFeatures::default(),
            &[],
        )
    };
    let check = |built: &BuildResult, expected: &[u8]| {
        let interpreted = evaluate_rust_workspace_fixture(&fixture, &units).unwrap();
        let text = fs::read(&output).unwrap();
        assert_eq!(text, expected);
        fs::remove_file(&output).unwrap();
        assert_eq!(exit_code(&built.executable), interpreted);
        assert_eq!(interpreted, 17);
        assert_eq!(fs::read(&output).unwrap(), text);
        fs::remove_file(&output).unwrap();
    };

    let first = build().unwrap();
    check(&first, b">head n=0a / debug 0x00AB bab\n\n");
    fixture.assert_calls(2, 1);

    write_workspace_file(
        &fixture.root,
        "sample/src/lib.rs",
        &dependency.replace("Number(10)", "Number(11)"),
    );
    let changed = build().unwrap();
    assert_eq!(changed.rebuilt, [("sample".into(), DirtyReason::BodyOnly)]);
    assert!(changed.relinked);
    check(&changed, b">head n=0b / debug 0x00AB bab\n\n");
    fixture.assert_calls(1, 1);

    for source in [
        r#"fn main() -> i32 { assert_ne!(1, 1, "same {}", 1); 0 }"#,
        r#"fn main() -> i32 { match 2 { 0 => 0, _ => unreachable!("unexpected {}", 2) } }"#,
        "fn main() -> i32 { if true { todo!() } else { unimplemented!() } }",
    ] {
        write_workspace_file(&fixture.root, "app/src/main.rs", source);
        let trapped = build().unwrap();
        let native = Command::new(&trapped.executable).status().unwrap();
        assert_eq!(native.signal(), Some(libc::SIGILL));
        assert_eq!(
            evaluate_rust_workspace_fixture(&fixture, &units),
            Err(EvalError::Trap)
        );
        fixture.assert_calls(1, usize::from(trapped.relinked));
    }

    write_workspace_file(
        &fixture.root,
        "app/src/main.rs",
        "fn main() { debug_assert_eq!(1); }",
    );
    let error = build().unwrap_err().to_string();
    assert!(error.contains("missing an operand"), "{error}");
    fixture.assert_calls(0, 0);
}

#[test]
#[cfg(target_arch = "x86_64")]
fn llvm_ir_backend_step_25h_cells_os_strings_and_format_args_relink() {
    use laminaria_ir::interpreter::EvalError;
    use std::os::unix::{ffi::OsStringExt, process::ExitStatusExt};

    const TEST: &str = "llvm_ir_backend_step_25h_cells_os_strings_and_format_args_relink";
    const INVALID_OS_KEY: &str = "LAMINARIA_STEP_25H_INVALID_OS";
    if run_with_native_tools_only_env(TEST, |command| {
        command.env(
            INVALID_OS_KEY,
            std::ffi::OsString::from_vec(vec![
                b'A', 0xe2, 0x82, b'Z', 0xed, 0xa0, 0x80, 0xf0, 0x9f,
            ]),
        );
    }) {
        return;
    }

    let fixture = Fixture::new();
    let output = fixture.root.join("formatted");
    let manifest = fixture.root.join("Cargo.toml");
    let library = r#"
        #[cfg(any(miri, loom, stable_arm_crc32_intrinsics, unconfigured = "yes"))]
        mod absent;

        #[macro_use]
        mod metadata {
            macro_rules! counter { ($value:expr) => { metadata::Counter($value) }; }
            #[non_exhaustive]
            #[repr(transparent)]
            pub struct Counter(pub i32);
        }

        #[macro_export]
        macro_rules! declare {
            ($(#[$attribute:meta])* $vis:vis fn $name:ident() -> i32 $body:block; $extra:item; $carry:path) => {
                $(#[$attribute])* $vis fn $name() -> i32 { $carry(core::cell::Cell::new($body)).get() }
                $extra
            };
        }

        pub trait Seed {
            #[target_feature(enable = "sse2")]
            unsafe fn read(&self) -> i32;
        }
        impl Seed for metadata::Counter {
            unsafe fn read(&self) -> i32 { self.0 }
        }

        #[track_caller]
        #[no_mangle]
        #[inline(never)]
        pub fn seed() -> i32 { unsafe { counter!(10).read() } }

        pub fn carry<T>(value: T) -> T { value }
    "#;
    let adapter = r#"
        use core::cell::Cell;
        library::declare! {
            #[doc(hidden)] #[deprecated(note = "test metadata")]
            pub fn offset() -> i32 { 4i32 };
            #[automatically_derived] #[unsafe(export_name = "auxiliary")] fn auxiliary() -> i32 { 5 };
            library::carry
        }
        pub fn update(cell: &Cell<i32>) -> i32 {
            let previous = cell.replace(offset());
            cell.set(cell.get() + auxiliary());
            previous
        }
    "#;
    let app = r#"
        use core::cell::{Cell, UnsafeCell, RefCell};
        use std::{ffi::{OsStr, OsString}, fmt};

        macro_rules! select {
            ($lifetime:lifetime, $value:literal, $pattern:pat) => {{
                let text: &$lifetime str = "ok";
                match $value { $pattern => text, _ => panic!() }
            }};
        }

        fn add_line(out: &mut String, args: fmt::Arguments<'_>) {
            fmt::Write::write_fmt(out, args).unwrap();
        }

        fn main() -> i32 {
            assert!(!cfg!(any(miri, loom, stable_arm_crc32_intrinsics, fuzzing = "on")));
            let cell = library::carry(Cell::new(library::seed()));
            let original = adapter::update(&cell);
            let raw = UnsafeCell::new(cell.into_inner());
            unsafe { *raw.get() += 3; }
            let inner = RefCell::new(raw.into_inner());
            let first = inner.borrow();
            let second = inner.borrow();
            let sum = *first + *second;
            drop(first);
            drop(second);
            {
                let mut update = inner.borrow_mut();
                *update += original;
            }
            let final_value = inner.into_inner();

            let os = OsString::from(OsStr::new(select!('static, -2, -2)));
            let slice: &OsStr = os.as_os_str();
            assert_eq!(slice.as_encoded_bytes()[0], b'o');
            assert_eq!(OsString::new().as_os_str().to_str().unwrap().len(), 0);
            let invalid = std::env::var_os("LAMINARIA_STEP_25H_INVALID_OS").unwrap();
            assert!(invalid.to_str().is_none());
            let invalid = match invalid.into_string() {
                Err(bytes) => bytes,
                Ok(_) => panic!(format_args!("invalid OS data at {}", original)),
            };
            assert_eq!(invalid.as_encoded_bytes().len(), 9);
            let text = os.into_string().unwrap();
            let mut out = fmt::format(format_args!("{text}:"));
            let counts = format_args!(" {original}/{sum}");
            assert_eq!(counts.to_string().len(), 6);
            write!(&mut out, "{}", counts).unwrap();
            add_line(&mut out, format_args!("/{final_value} "));
            writeln!(&mut out, format_args!("{}", invalid.to_string_lossy())).unwrap();
            let mut file = std::fs::File::create("OUTPUT_PATH").unwrap();
            std::io::Write::write_fmt(&mut file, format_args!("{out}")).unwrap();
            final_value
        }
    "#
    .replace("OUTPUT_PATH", output.to_str().unwrap());
    let units = [
        ("library", &[][..], library),
        ("adapter", &["library"][..], adapter),
        ("app", &["adapter", "library"][..], app.as_str()),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let mut handoff = fixture.handoff();
    let mut build = || {
        handoff.build_rust_workspace_with_source_roots(
            &manifest,
            "app",
            &RustWorkspaceFeatures::default(),
            &[],
        )
    };
    let check = |built: &BuildResult, status, text: &str| {
        let native = Command::new(&built.executable).output().unwrap();
        assert!(native.stdout.is_empty());
        assert!(native.stderr.is_empty());
        assert_eq!(native.status.code(), Some(status));
        let bytes = fs::read(&output).unwrap();
        assert_eq!(bytes, text.as_bytes());
        fs::remove_file(&output).unwrap();
        assert_eq!(
            evaluate_rust_workspace_fixture(&fixture, &units),
            Ok(status)
        );
        assert_eq!(fs::read(&output).unwrap(), bytes);
        fs::remove_file(&output).unwrap();
    };

    let first = build().unwrap();
    assert_eq!(first.instantiations.len(), 1);
    let key = first.instantiations.keys().next().unwrap();
    assert_eq!(key.declaration_id, "library::carry");
    assert_eq!(key.type_arguments, ["core::cell::Cell<i32>"]);
    check(&first, 22, "ok: 10/24/22 A�Z����\n");
    fixture.assert_calls(4, 1);

    write_workspace_file(
        &fixture.root,
        "library/src/lib.rs",
        &library.replace("counter!(10)", "counter!(11)"),
    );
    let changed = build().unwrap();
    assert_eq!(changed.rebuilt, [("library".into(), DirtyReason::BodyOnly)]);
    assert!(changed.relinked);
    check(&changed, 23, "ok: 11/24/23 A�Z����\n");
    fixture.assert_calls(1, 1);

    write_workspace_file(
        &fixture.root,
        "app/src/main.rs",
        r#"use core::cell::RefCell;
        fn main() -> i32 {
            let cell = RefCell::new(1);
            let held = cell.borrow();
            let mut exclusive = cell.borrow_mut();
            *exclusive += *held;
            *exclusive
        }"#,
    );
    let conflict = build().unwrap();
    assert_eq!(
        Command::new(conflict.executable).status().unwrap().signal(),
        Some(libc::SIGILL)
    );
    assert_eq!(
        evaluate_rust_workspace_fixture(&fixture, &units),
        Err(EvalError::Trap)
    );

    write_workspace_file(
        &fixture.root,
        "app/build.rs",
        r#"fn main() { println!("cargo:rustc-check-cfg=cfg(mode, values(\"known\"))"); }"#,
    );
    write_workspace_file(
        &fixture.root,
        "app/src/main.rs",
        "#[cfg(mode = \"unknown\")] mod spelling_error; fn main() -> i32 { 0 }",
    );
    let error = build().unwrap_err().to_string();
    assert!(
        error.contains("unexpected cfg value for 'mode'") && error.contains("unknown"),
        "{error}"
    );
}

#[test]
fn llvm_ir_backend_step_25g_debug_assertions_follow_target_cfg() {
    use laminaria_ir::{
        interpreter::EvalError,
        llvm_ir_target::LoweredModule,
        rust_frontend::{lower_rust_crates_configured, RustConfiguration, RustCrateSource},
    };
    use std::os::unix::process::ExitStatusExt;

    if run_with_native_tools_only("llvm_ir_backend_step_25g_debug_assertions_follow_target_cfg") {
        return;
    }
    let fixture = Fixture::new();
    fixture.install_tools();
    let root = fixture.root.join("main.rs");
    let executable = fixture.root.join("app");
    let target = format!("{}-unknown-linux-gnu", std::env::consts::ARCH);
    let source = r#"
        fn next(count: &mut i32) -> i32 {
            *count += 1;
            *count
        }
        fn main() -> i32 {
            let mut count = 0;
            debug_assert!(next(&mut count) == 1, "first {}", count);
            debug_assert_eq!(next(&mut count), 2, "second {}", count);
            debug_assert_ne!(next(&mut count), 3, "third {}", count);
            assert_eq!(count, 0);
            23
        }
    "#;
    fs::write(&root, source).unwrap();

    for enabled in [false, true] {
        let mut configuration = RustConfiguration::for_target(&target);
        if enabled {
            configuration.custom_cfg.push("debug_assertions".into());
        }
        let lower = || {
            lower_rust_crates_configured(
                &[(
                    RustCrateSource {
                        name: "app",
                        root: &root,
                        dependencies: &[],
                        entry_point: true,
                    },
                    configuration.clone(),
                )],
                &target,
            )
            .unwrap()
        };
        let ir = evaluate_lowered_workspace(lower());
        let unit = lower().units.pop().unwrap().1;
        let llvm = LoweredModule {
            program: unit.program,
            imports: unit.imports,
            exports: ["main".into()].into(),
        }
        .emit_llvm_ir()
        .unwrap();
        fs::write(fixture.root.join("app.ll"), llvm).unwrap();
        for (tool, args) in [
            ("llvm-as", &["app.ll", "-o", "app.bc"][..]),
            ("opt", &["-O2", "app.bc", "-o", "app.opt.bc"][..]),
            (
                "llc",
                &[
                    "-filetype=obj",
                    "-relocation-model=pic",
                    "app.opt.bc",
                    "-o",
                    "app.o",
                ][..],
            ),
            ("clang", &["--ld-path=bin/ld.lld", "app.o", "-o", "app"][..]),
        ] {
            let status = Command::new(fixture.backend().llvm_bin.join(tool))
                .current_dir(&fixture.root)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "{tool}: {status}");
        }
        let native = Command::new(&executable).status().unwrap();
        if enabled {
            assert_eq!(ir, Err(EvalError::Trap));
            assert_eq!(native.signal(), Some(libc::SIGILL));
        } else {
            assert_eq!(ir, Ok(23));
            assert_eq!(native.code(), Some(23));
        }
        fixture.assert_calls(1, 1);
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn llvm_ir_backend_step_25i_macros_tuple_fields_and_relink() {
    const TEST: &str = "llvm_ir_backend_step_25i_macros_tuple_fields_and_relink";
    if run_with_native_tools_only(TEST) {
        return;
    }
    let fixture = Fixture::new();
    let library = r#"
        use ::core::ops::{self, BitAnd, Deref, RangeInclusive};
        use std::{io::{IoSlice, IoSliceMut}, panic::{RefUnwindSafe, UnwindSafe}};
        use core::{iter::{self, FromIterator}, panic::Location};
        use alloc::alloc::Layout;
        use std::arch::is_x86_feature_detected as detected;

        pub fn carry<T>(value: T) -> T { value }
        struct Pair(i32, i32);
        pub fn seed() -> i32 { Pair(3, 10).0 + Pair(9, 20).1 }
        const BASELINE: bool = detected!("sse2");
        pub fn capabilities() -> i32 {
            assert_eq!(BASELINE, cfg!(target_feature = "sse2"));
            (detected!("pclmulqdq") as i32) + 2 * (detected!("avx2") as i32)
                + 4 * (std::is_x86_feature_detected!("avx512bw") as i32)
        }
    "#;
    let adapter = "pub fn seed() -> i32 { library::carry(library::seed()) }";
    let app = r#"
        use std::fmt;
        use log::{trace, debug, info, warn as warning, error};
        use tracing::warn as event;
        const COUNT: u32 = 4;
        const PREFIX: &str = "item";
        const SHOW: &str = "[{value}]";
        macro_rules! flag { () => { true } }
        macro_rules! inner { () => { core::concat!(stringify!(id), '=', COUNT) } }
        const LABEL: &str = concat!(PREFIX, ':', inner!(), '/', concat!(flag!(), -2));
        fn side_effect() -> i32 { panic!("disabled logging called an argument") }
        fn main() -> i32 {
            assert_eq!(LABEL, "item:id=4/true-2");
            let value = adapter::seed();
            let args = format_args!(concat!("", SHOW));
            let first = fmt::format(args);
            let again = fmt::format(args);
            assert_eq!(first, again);
            assert_eq!(first.len(), 4);
            trace!("hidden {}", side_effect());
            debug!("hidden {result}", result = side_effect());
            info!("hidden {value}");
            warning!(target: "fixture", "hidden {value}");
            error!("hidden {:?}", value);
            log::log!(log::Level::Warn, "hidden {}", side_effect());
            event!(value = %value, result = ?side_effect(), "hidden {value}");
            library::carry(value) + library::capabilities()
        }
    "#;
    let units = |library| {
        [
            ("library", &[][..], library),
            ("adapter", &["library"][..], adapter),
            ("app", &["library", "adapter"][..], app),
        ]
    };
    write_rust_workspace_fixture(&fixture, &units(library));
    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    let mut build = || handoff.build_rust_workspace(&manifest, "app").unwrap();
    let capability = i32::from(std::is_x86_feature_detected!("pclmulqdq"))
        + 2 * i32::from(std::is_x86_feature_detected!("avx2"))
        + 4 * i32::from(std::is_x86_feature_detected!("avx512bw"));
    let check = |built: &BuildResult, library, seed| {
        let native = Command::new(&built.executable).output().unwrap();
        assert_eq!(native.status.code(), Some(seed + capability), "{native:?}");
        assert!(
            native.stdout.is_empty() && native.stderr.is_empty(),
            "{native:?}"
        );
        assert_eq!(
            evaluate_rust_workspace_fixture(&fixture, &units(library)),
            Ok(seed + capability)
        );
    };
    let first = build();
    let [key] = first.instantiations.keys().collect::<Vec<_>>()[..] else {
        panic!(
            "expected one shared instance, got {:?}",
            first.instantiations
        );
    };
    assert_eq!(key.declaration_id, "library::carry");
    assert_eq!(key.type_arguments, ["i32"]);
    check(&first, library, 23);
    fixture.assert_calls(4, 1);

    let edited = library.replace("Pair(3, 10)", "Pair(4, 10)");
    write_workspace_file(&fixture.root, "library/src/lib.rs", &edited);
    let changed = build();
    assert_eq!(changed.rebuilt, [("library".into(), DirtyReason::BodyOnly)]);
    assert_eq!(changed.instantiations.len(), 1);
    assert_eq!(
        changed.instantiations[key].object,
        first.instantiations[key].object
    );
    assert!(changed.relinked);
    check(&changed, &edited, 24);
    fixture.assert_calls(1, 1);
}

#[test]
fn llvm_ir_backend_step_25i_selected_tuple_constructor_and_diagnostics() {
    use laminaria_ir::{interpreter::eval_function, rust_frontend::lower_rust_source};
    const TEST: &str = "llvm_ir_backend_step_25i_selected_tuple_constructor_and_diagnostics";
    if run_with_native_tools_only(TEST) {
        return;
    }
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let source = "struct S(i32); fn main() -> i32 { S(3).0 }";
    let program = lower_rust_source(Path::new("input.rs"), source, &["main"]).unwrap();
    assert_eq!(eval_function(&program, "main", &[]).unwrap().value, 3);
    let prepared = rust(source, "main");
    let result = handoff
        .build(&[unit("app", &[], br#"{"main":0}"#, &prepared)])
        .unwrap();
    assert_eq!(exit_code(&result.executable), 3);
    fixture.assert_calls(1, 1);

    for (source, expected) in [
        (
            "fn main() { log::warn!(\"{}\"); }",
            "missing format argument",
        ),
        (
            "fn main() { tracing::info!(value = %, \"message\"); }",
            "expected an expression",
        ),
        (
            "fn main() { log::debug!(\"literal\", 1); }",
            "unused format argument",
        ),
        (
            "fn main() -> bool { is_x86_feature_detected!(\"not-a-feature\") }",
            "unknown or unsupported x86 feature",
        ),
        (
            "fn main(x: i32) -> &str { concat!(\"\", x) }",
            "unknown or private constant",
        ),
        (
            "struct S(i32); fn main() -> i32 { S(3).1 }",
            "unknown or private field",
        ),
    ] {
        let errors = lower_rust_source(Path::new("input.rs"), source, &["main"]).unwrap_err();
        assert!(
            errors.iter().any(|error| error.message.contains(expected)),
            "{errors:?}"
        );
    }
}

#[test]
fn llvm_ir_backend_stringify_token_spelling() {
    const TEST: &str = "llvm_ir_backend_stringify_token_spelling";
    if run_with_native_tools_only(TEST) {
        return;
    }
    let fixture = Fixture::new();
    let source = r####"
        macro_rules! forward { ($($token:tt)*) => { stringify!($($token)*) }; }
        macro_rules! expression { ($expr:expr) => { stringify!($expr) }; }
        macro_rules! path_fragment { ($path:path) => { stringify!($path+) }; }
        macro_rules! template { () => { stringify!(a::b, 1+2, {x}[y]+z) }; }
        macro_rules! spaced_ids { ($($id:ident),*) => { stringify!($($id)*) }; }
        const LABEL: &str = concat!("<", forward!(a::b), "/", stringify!(1+2), ">");
        fn main() -> i32 {
            assert_eq!(stringify!(a::b), "a::b");
            assert_eq!(stringify!(1+2), "1+2");
            assert_eq!(stringify!(a+b * c), "a+b * c");
            assert_eq!(stringify!(a :: b), "a :: b");
            assert_eq!(stringify!(left  /* gap */ +
                right), "left + right");
            assert_eq!(stringify!(f ( a . b , [1 ; 2] )), "f(a.b, [1; 2])");
            assert_eq!(stringify!({x} { x} {x } { }), "{x} { x } {x} {}");
            assert_eq!(stringify!(a ..= b && c<<=d), "a ..= b && c<<=d");
            assert_eq!(stringify!(if !x { m !([()]) }), "if !x { m!([()]) }");
            assert_eq!(stringify!(#[flag] 'a r#type "a\nb" r##"a b"## 0xff_u8),
                       r###"#[flag] 'a r#type "a\nb" r##"a b"## 0xff_u8"###);
            assert_eq!(stringify!(concat!(a, b)), "concat!(a, b)");
            assert_eq!(stringify!(), "");
            assert_eq!(forward!(a+b * c), "a+b * c");
            assert_eq!(expression!(a+b * c), "a+b * c");
            assert_eq!(path_fragment!(a::b), "a::b +");
            assert_eq!(template!(), "a :: b, 1 + 2, {x}[y] + z");
            assert_eq!(spaced_ids!(x,y,z), "x y z");
            assert_eq!(LABEL, "<a::b/1+2>");
            assert_eq!(6 & 3, 2);
            stringify!(a::b).len() as i32
                + stringify!(1+2).len() as i32
                + stringify!(a+b * c).len() as i32
        }
    "####;
    let units = [("app", &[][..], source)];
    write_rust_workspace_fixture(&fixture, &units);
    assert_eq!(evaluate_rust_workspace_fixture(&fixture, &units), Ok(14));
    let mut handoff = fixture.handoff();
    let built = handoff
        .build_rust_workspace(&fixture.root.join("Cargo.toml"), "app")
        .unwrap();
    assert_eq!(exit_code(&built.executable), 14);
    fixture.assert_calls(1, 1);
}

#[test]
fn llvm_ir_backend_rejects_unowned_library_types_and_operator_traits_before_codegen() {
    const TEST: &str =
        "llvm_ir_backend_rejects_unowned_library_types_and_operator_traits_before_codegen";
    if run_with_native_tools_only(TEST) {
        return;
    }
    let fixture = Fixture::new();
    let flat = "use std::collections::VecDeque; fn main() { let _ = VecDeque::new(); }";
    let errors =
        laminaria_ir::rust_frontend::lower_rust_source(Path::new("input.rs"), flat, &["main"])
            .unwrap_err();
    assert!(
        errors.iter().any(|error| error
            .message
            .contains("standard library type 'collections::VecDeque' is outside the owned subset")),
        "{errors:?}"
    );
    for (source, expected) in [
        (
            flat,
            "standard library associated item 'collections::VecDeque::new' is outside the owned subset",
        ),
        (
            "fn main() { let _ = std::collections::VecDeque::new(); }",
            "standard library associated item 'collections::VecDeque::new' is outside the owned subset",
        ),
        (
            "struct W(i32); fn main() { let _ = W(6) & W(3); }",
            "operator trait dispatch for '&' on type",
        ),
        (
            "struct W(i32); fn main() { let mut w = W(6); w &= W(3); }",
            "operator trait dispatch for '&=' on type",
        ),
        (
            "struct W(i32); fn main() { let _ = !W(6); }",
            "operator trait dispatch for '!' on type",
        ),
        (
            "fn main() { let _ = std::collections::Wrong::new(); }",
            "unknown or private",
        ),
        (
            "mod inner { struct Hidden; } fn main() { let _: inner::Hidden = inner::Hidden; }",
            "unknown or private",
        ),
        (
            "fn main() { let _ = 1i32 & false; }",
            "uses a bool operand in integer arithmetic",
        ),
    ] {
        write_rust_workspace_fixture(&fixture, &[("app", &[], source)]);
        let error = fixture
            .handoff()
            .build_rust_workspace(&fixture.root.join("Cargo.toml"), "app")
            .unwrap_err();
        let message = error.to_string();
        assert!(message.contains(expected), "{source}\n{message}");
        if source.contains("struct W") {
            assert!(
                message.contains("W' is outside the owned subset"),
                "{message}"
            );
        }
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_step_25j_disk_modules_share_one_instance_and_relink() {
    if run_with_native_tools_only(
        "llvm_ir_backend_step_25j_disk_modules_share_one_instance_and_relink",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let write = |path: &str, source: &str| write_workspace_file(&fixture.root, path, source);
    let units = [
        ("storage", &[][..], "mod detail; pub mod nested; pub use self::detail::{kernel, Count};"),
        ("facade", &["storage"][..], "pub use ::storage::{kernel as api, Count, nested::util};"),
        ("left", &["storage"][..], "pub fn run() -> i32 { storage::kernel::measure(storage::Count(5)) }"),
        ("right", &["facade"][..], "pub fn run() -> i32 { ::facade::api::measure::<facade::Count>(facade::Count(7)) + facade::api() }"),
        ("app", &["left", "right"][..], "fn main() -> i32 { left::run() + right::run() }"),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    write(
        "storage/src/detail.rs",
        r#"
        #[path = "switched/custom.rs"]
        pub mod kernel;
        pub struct Count(pub i32);
        pub fn kernel() -> i32 { crate::nested::util::extra() }
        impl self::kernel::Score for Count {
            fn score(&self) -> i32 { self.0 + self::kernel::offset() }
        }
    "#,
    );
    write(
        "storage/src/switched/custom.rs",
        "
        mod math;
        pub trait Score { fn score(&self) -> i32; }
        pub fn measure<T: Score>(value: T) -> i32 { value.score() }
        pub(super) fn offset() -> i32 { self::math::bias() }
        pub fn origin() -> i32 { super::kernel() }
    ",
    );
    let math = "pub(super) fn bias() -> i32 { 2 }";
    write("storage/src/switched/math.rs", math);
    write(
        "storage/src/nested/mod.rs",
        "pub mod util; fn util() -> i32 { 99 }",
    );
    write("storage/src/nested/util.rs", "pub fn extra() -> i32 { 3 }");

    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    let first = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(exit_code(&first.executable), 19);
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 19);
    assert_eq!(first.llvm_invocations, 1);
    assert_eq!(first.instantiations.len(), 1);
    let key = first.instantiations.keys().next().unwrap();
    assert_eq!(key.declaration_id, "storage::detail::kernel::measure");
    assert_eq!(key.type_arguments, ["storage::detail::Count"]);
    fixture.assert_calls(6, 1);

    write(
        "storage/src/switched/math.rs",
        &math.replace("{ 2 }", "{ 4 }"),
    );
    let edited = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(exit_code(&edited.executable), 23);
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 23);
    assert_eq!(edited.rebuilt, [("storage".into(), DirtyReason::BodyOnly)]);
    assert_eq!(edited.llvm_invocations, 0);
    assert_eq!(
        edited.instantiations[key].object,
        first.instantiations[key].object
    );
    assert!(edited.relinked);
    fixture.assert_calls(1, 1);

    write(
        "right/src/lib.rs",
        "pub fn run() -> i32 { ::facade::util() }",
    );
    let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
    assert!(
        error.to_string().contains("unknown or private item"),
        "{error}"
    );
    fixture.assert_calls(0, 0);
    write("right/src/lib.rs", units[3].2);

    write(
        "storage/src/lib.rs",
        &format!("mod absent; {} use crate::absent::Missing;", units[0].2),
    );
    use laminaria_ir::rust_frontend::{inspect_rust_crate, RustConfiguration, RustCrateSource};
    let root = fixture.root.join("storage/src/lib.rs");
    let inspection = inspect_rust_crate(
        &RustCrateSource {
            name: "storage",
            root: &root,
            dependencies: &[],
            entry_point: false,
        },
        &RustConfiguration::host(),
        "x86_64-unknown-linux-gnu",
        &Default::default(),
    );
    assert_eq!(inspection.modules.len(), 6);
    assert_eq!(inspection.files.len(), 6);
    assert!(!inspection.modules.contains_key("absent"));
    assert_eq!(
        inspection.modules["detail::kernel::math"],
        fixture.root.join("storage/src/switched/math.rs")
    );
    assert_eq!(inspection.diagnostics.len(), 2);
    let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
    assert!(
        error.to_string().contains("missing module 'absent'"),
        "{error}"
    );
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_step_25j_owned_default_and_legacy_macros() {
    if run_with_native_tools_only("llvm_ir_backend_step_25j_owned_default_and_legacy_macros") {
        return;
    }
    let fixture = Fixture::new();
    let defaults = r"
        pub struct Manual(pub i32);
        impl Default for Manual { fn default() -> Manual { Manual(5) } }
        pub struct Wrapper<T> { pub inner: T }
        impl<T: Default> Default for Wrapper<T> {
            fn default() -> Self { Self { inner: T::default() } }
        }
        pub fn fresh<T: Default>() -> T { Default::default() }
    ";
    let app = r"
        use core::ptr::{self, addr_of as address};
        fn pick(flag: bool) -> Result<i32, i32> {
            if flag { Ok(7) } else { Err(11) }
        }
        fn add(flag: bool) -> Result<i32, i32> {
            let a: defaults::Wrapper<defaults::Manual> = defaults::fresh();
            let mut n = a.inner.0;
            let p = ptr::addr_of_mut!(n);
            unsafe { p.write(p.read() + 4); }
            let q = address!(n);
            Ok(unsafe { q.read() } + r#try!(pick(flag)))
        }
        fn main() -> i32 {
            add(true).unwrap() + match add(false) { Ok(_) => 99, Err(n) => n }
        }
    ";
    let units = [
        ("defaults", &[][..], defaults),
        ("app", &["defaults"][..], app),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let mut handoff = fixture.handoff();
    let manifest = fixture.root.join("Cargo.toml");
    let first = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(exit_code(&first.executable), 27);
    assert_eq!(interpret_rust_workspace_fixture(&fixture, &units), 27);
    assert_eq!(first.instantiations.len(), 2);
    assert_eq!(first.llvm_invocations, 2);
    fixture.assert_calls(4, 1);

    let invalid = app.replace("r#try!(pick(flag))", "r#try!(Some(7))");
    write_workspace_file(&fixture.root, "app/src/main.rs", &invalid);
    let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
    assert!(
        error.to_string().contains("try! requires a Result operand"),
        "{error}"
    );
    fixture.assert_calls(0, 0);

    write_workspace_file(&fixture.root, "app/src/main.rs", app);
    let invalid = defaults.replace("fn default() -> Manual", "fn default() -> i32");
    write_workspace_file(&fixture.root, "defaults/src/lib.rs", &invalid);
    let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Default implementation returns a different type"),
        "{error}"
    );
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_step_25j_parameterized_library_type_diagnostic() {
    if run_with_native_tools_only("llvm_ir_backend_step_25j_parameterized_library_type_diagnostic")
    {
        return;
    }
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let manifest = fixture.root.join("Cargo.toml");
    for source in [
        "fn invalid(_value: std::collections::VecDeque<i32>) {} fn main() {}",
        "use std::collections::VecDeque as Queue; fn invalid<T>(_value: Queue<T>) {} fn main() {}",
    ] {
        write_rust_workspace_fixture(&fixture, &[("app", &[], source)]);
        let error = handoff.build_rust_workspace(&manifest, "app").unwrap_err();
        assert!(
            error.to_string().contains(
                "standard library type 'collections::VecDeque' is outside the owned subset"
            ),
            "{error}"
        );
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_generic_trait_impl_reexports_share_instances_and_relink() {
    if run_with_native_tools_only(
        "llvm_ir_backend_generic_trait_impl_reexports_share_instances_and_relink",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let contract = "
        pub trait Read {
            type Output: Sized;
            fn read(&self) -> (Self::Output, i32);
            fn add(value: Self::Output) -> Self::Output;
        }
    ";
    let owner = "
        use contract::Read;
        pub struct Cell<T: Copy> { pub value: T }
        impl<T: Copy> Read for Cell<T> {
            type Output = T;
            fn read(&self) -> (Self::Output, i32) { (self.value, 1) }
            fn add(value: T) -> T { value }
        }
    ";
    // Use the qualified form through the facade and receiver dispatch through
    // a direct import. Both consumers demand the same implementation.
    let facade = "pub use contract::Read; pub use owner::Cell;";
    let left = "
        use contract::Read;
        pub fn run() -> i32 {
            let x = owner::Cell::<i32> { value: 14 };
            let (value, extra) = x.read();
            value + extra
        }
    ";
    let right = "
        use facade::{Cell, Read};
        pub fn run() -> i32 {
            let x = Cell::<i32> { value: 20 };
            let (value, extra) = <Cell<i32> as Read>::read(&x);
            value + extra + <Cell<i32> as Read>::add(3)
        }
    ";
    let app = "fn main() -> i32 { left::run() + right::run() }";
    let units = [
        ("contract", &[][..], contract),
        ("owner", &["contract"][..], owner),
        ("facade", &["contract", "owner"][..], facade),
        ("left", &["contract", "owner"][..], left),
        ("right", &["facade"][..], right),
        ("app", &["left", "right"][..], app),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let graph = lower_workspace_fixture(&fixture, &units, &[]);
    let owner_interface = &graph.units[1].0;
    let facade_interface = &graph.units[2].0;
    assert_eq!(
        owner_interface.generic_structs["owner::Cell"].bounds[0].len(),
        1
    );
    let (impl_id, scheme) = owner_interface.generic_trait_impls["contract::Read"]
        .first_key_value()
        .unwrap();
    assert_eq!(
        scheme,
        &facade_interface.generic_trait_impls["contract::Read"][impl_id]
    );
    assert_eq!(
        scheme.associated_types["Output"],
        laminaria_ir::types::TypePattern::Parameter(0)
    );
    assert!(facade_interface
        .generic_functions
        .contains_key(&scheme.methods["read"]));
    let read_requests = graph
        .requests
        .iter()
        .filter(|request| request.key.declaration_id == scheme.methods["read"])
        .collect::<Vec<_>>();
    assert_eq!(read_requests.len(), 2);
    assert_eq!(read_requests[0].key, read_requests[1].key);
    assert_eq!(read_requests[0].key.type_arguments, ["i32"]);
    assert!(read_requests[0].key.declaration_id.starts_with("owner::"));

    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    let first = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(exit_code(&first.executable), 39);
    assert_eq!(first.llvm_invocations, 2);
    fixture.assert_calls(8, 1);

    let changed = owner.replace("(self.value, 1)", "(self.value, 2)");
    write_workspace_file(&fixture.root, "owner/src/lib.rs", &changed);
    let rebuilt = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(exit_code(&rebuilt.executable), 41);
    assert!(rebuilt.rebuilt.is_empty());
    assert_eq!(rebuilt.llvm_invocations, 1);
    assert!(rebuilt.relinked);
    fixture.assert_calls(1, 1);
    assert!(
        !handoff
            .build_rust_workspace(&manifest, "app")
            .unwrap()
            .relinked
    );
    fixture.assert_calls(0, 0);
}

#[test]
fn llvm_ir_backend_const_generic_trait_impl_for_arrays() {
    if run_with_native_tools_only("llvm_ir_backend_const_generic_trait_impl_for_arrays") {
        return;
    }
    let fixture = Fixture::new();
    let source = "
        trait ArrayLength { fn length(&self) -> usize; }
        impl<T: ?Sized, const N: usize> ArrayLength for [T; N] {
            fn length(&self) -> usize { N }
        }
        fn size<T: ArrayLength>(value: &T) -> usize { value.length() }
        fn main() -> i32 {
            let values = [2i32, 3, 4];
            let erased: &dyn ArrayLength = &values;
            (size(&values) + <[i32; 3] as ArrayLength>::length(&values) + erased.length()) as i32
        }
    ";
    write_rust_workspace_fixture(&fixture, &[("app", &[], source)]);
    let result = fixture
        .handoff()
        .build_rust_workspace(&fixture.root.join("Cargo.toml"), "app")
        .unwrap();
    assert_eq!(exit_code(&result.executable), 9);
    assert_eq!(result.llvm_invocations, 2);
    let key = result
        .instantiations
        .keys()
        .find(|key| key.declaration_id.ends_with("::length"))
        .unwrap();
    assert_eq!(key.type_arguments, ["i32"]);
    assert_eq!(key.const_generic_values, ["3"]);
    fixture.assert_calls(3, 1);
}

#[test]
fn llvm_ir_backend_generic_trait_boundaries_are_diagnosed_before_codegen() {
    if run_with_native_tools_only(
        "llvm_ir_backend_generic_trait_boundaries_are_diagnosed_before_codegen",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let declarations = "
        struct Data<T> { value: T }
        trait Read { fn read(&self) -> i32; }
        fn read<T: Read>(value: &T) -> i32 { value.read() }
    ";
    for (implementation, main, diagnostic) in [
        (
            "impl<T> Read for Data<T> { fn read(&self) -> bool { false } }",
            "fn main() -> i32 { 0 }",
            "signature mismatch for trait method",
        ),
        (
            "impl<T> Read for Data<T> { fn read(&self) -> i32 { 1 } }
             impl<U> Read for Data<U> { fn read(&self) -> i32 { 2 } }",
            "fn main() -> i32 { 0 }",
            "potentially overlapping impl",
        ),
        (
            "fn wrong<String>(x: String<i32>) {}",
            "fn main() -> i32 { 0 }",
            "arguments on a generic type parameter",
        ),
        (
            "impl<T> Read for Data<T> { fn read(&self) -> i32 { 1 } }
             impl Read for Data<i32> { fn read(&self) -> i32 { 2 } }",
            "fn main() -> i32 { 0 }",
            "potentially overlapping impl",
        ),
        (
            "impl<T: Copy> Read for Data<T> { fn read(&self) -> i32 { 1 } }",
            "fn main() -> i32 { let x = Data { value: String::new() }; read(&x) }",
            "does not implement Copy",
        ),
        (
            "impl<T> Read for &T { fn read(&self) -> i32 { 1 } }",
            "fn main() -> i32 { 0 }",
            "generic trait impl receiver",
        ),
        (
            "impl<T, U> Read for Data<T> { fn read(&self) -> i32 { 1 } }",
            "fn main() -> i32 { 0 }",
            "parameters inferable from its receiver",
        ),
        (
            "struct Limited<T: Copy> { value: T }",
            "fn main() -> i32 { let x = Limited { value: String::new() }; 0 }",
            "does not implement Copy",
        ),
        (
            "trait Cycle { type Item; }
             impl<T> Cycle for Data<T> { type Item = <Data<T> as Cycle>::Item; }
             pub fn demand(x: <Data<i32> as Cycle>::Item) -> i32 { 0 }",
            "fn main() -> i32 { 0 }",
            "recursive associated type",
        ),
        (
            "use std::sync::Condvar as Signal; pub fn wait(_signal: Signal) {}",
            "fn main() -> i32 { 0 }",
            "standard library type 'sync::Condvar' is outside the owned subset",
        ),
    ] {
        let source = format!("{declarations} {implementation} {main}");
        write_rust_workspace_fixture(&fixture, &[("app", &[], &source)]);
        let error = fixture
            .handoff()
            .build_rust_workspace(&fixture.root.join("Cargo.toml"), "app")
            .unwrap_err();
        assert!(error.to_string().contains(diagnostic), "{error}");
        fixture.assert_calls(0, 0);
    }
}

#[test]
fn llvm_ir_backend_stale_ir_version_rebuilds() {
    use laminaria_run::llvm_handoff::NativeBackend;
    use sha2::{Digest, Sha256};

    if run_with_native_tools_only("llvm_ir_backend_stale_ir_version_rebuilds") {
        return;
    }
    let fixture = Fixture::new();
    let mut handoff = fixture.handoff();
    let source = rust("fn main() -> i32 { 24 }", "main");
    let build = |handoff: &mut LlvmHandoff<LlvmIrBackend>| {
        handoff
            .build(&[unit("app", &[], br#"{"main":0}"#, &source)])
            .unwrap()
    };
    let first = build(&mut handoff);
    assert_eq!(exit_code(&first.executable), 24);
    fixture.assert_calls(1, 1);
    drop(handoff);
    assert!(!build(&mut fixture.handoff()).relinked);
    fixture.assert_calls(0, 0);

    let fingerprint = |version: &[u8]| {
        let mut digest = Sha256::new();
        let mut field = |value: &[u8]| {
            digest.update((value.len() as u64).to_le_bytes());
            digest.update(value);
        };
        let backend = fixture.backend();
        field(std::any::type_name::<LlvmIrBackend>().as_bytes());
        field(version);
        field(backend.llvm_bin.as_os_str().as_encoded_bytes());
        for tool in ["llvm-as", "opt", "llc", "clang", "ld.lld"] {
            field(&Sha256::digest(
                fs::read(backend.llvm_bin.join(tool)).unwrap(),
            ));
        }
        format!("{:x}", digest.finalize())
    };
    assert_ne!(fixture.backend().cache_fingerprint(), fingerprint(b"33"));
    let path = fixture.cas().join("handoff-state.v1.json");
    let mut envelope: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    envelope["payload"]["backend"] = fingerprint(b"33").into();
    // Keep the ledger checksummed and leave the previous objects on disk.
    let checksum: [u8; 32] =
        Sha256::digest(serde_json::to_vec(&envelope["payload"]).unwrap()).into();
    envelope["checksum"] = serde_json::to_value(checksum).unwrap();
    fs::write(path, serde_json::to_vec(&envelope).unwrap()).unwrap();

    let rebuilt = build(&mut fixture.handoff());
    assert_eq!(rebuilt.rebuilt, [("app".into(), DirtyReason::NewUnit)]);
    assert!(rebuilt.relinked);
    assert_eq!(exit_code(&rebuilt.executable), 24);
    fixture.assert_calls(1, 1);

    let item = item_tools(&fixture)
        .build_sources(
            &[laminaria_ir::rust_frontend::RustGraphUnit {
                name: "app",
                source_file: Path::new("app.rs"),
                source: "fn main() -> i32 { 24 }",
                dependencies: &[],
            }],
            &BTreeMap::new(),
        )
        .unwrap();
    assert_eq!(item.rebuilt, [("main".into(), DirtyReason::NewUnit)].into());
    assert_eq!(exit_code(&item.executable), 24);
}

#[test]
fn llvm_ir_backend_disjoint_impl_headers_share_a_receiver_family() {
    if run_with_native_tools_only("llvm_ir_backend_disjoint_impl_headers_share_a_receiver_family") {
        return;
    }
    let fixture = Fixture::new();
    let first = "impl<T> Weight for Matrix<T, 1> { fn weight(&self) -> i32 { 10 } }";
    let second = "impl<T> Weight for Matrix<T, 2> { fn weight(&self) -> i32 { 20 } }";
    let core = format!(
        "
        use std::path::Path;
        pub struct Matrix<String, const N: usize> {{ pub value: String }}
        pub trait Weight {{ fn weight(&self) -> i32; }}
        {first}
        {second}
        impl Weight for Matrix<i32, 3> {{ fn weight(&self) -> i32 {{ 3 }} }}
        pub fn weigh<Path: Weight>(value: &Path) -> i32 {{ value.weight() }}
        pub fn with_path(value: &Path) -> bool {{ value.to_str().is_some() }}
        "
    );
    let facade = "pub use math::{Matrix, Weight, weigh};";
    let app = "
        use facade::{Matrix, Weight, weigh};
        fn main() -> i32 {
            let a = Matrix::<i32, 1> { value: 1 };
            let b = Matrix::<i32, 2> { value: 2 };
            let c = Matrix::<i32, 3> { value: 3 };
            a.weight() + weigh(&b) + <Matrix<i32, 3> as Weight>::weight(&c)
        }
    ";
    let units = [
        ("math", &[][..], core.as_str()),
        ("facade", &["math"][..], facade),
        ("app", &["facade"][..], app),
    ];
    write_rust_workspace_fixture(&fixture, &units);
    let graph = lower_workspace_fixture(&fixture, &units, &[]);
    let schemes = &graph.units[0].0.generic_trait_impls["math::Weight"];
    assert_eq!(schemes.len(), 2);
    assert_eq!(
        schemes,
        &graph.units[1].0.generic_trait_impls["math::Weight"]
    );
    let manifest = fixture.root.join("Cargo.toml");
    let mut handoff = fixture.handoff();
    let result = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(exit_code(&result.executable), 33);
    let method_keys = result
        .instantiations
        .keys()
        .filter(|key| key.declaration_id.ends_with("::weight"))
        .collect::<Vec<_>>();
    assert_eq!(method_keys.len(), 2);
    assert_eq!(method_keys[0].type_arguments, method_keys[1].type_arguments);
    assert_ne!(method_keys[0].declaration_id, method_keys[1].declaration_id);
    fixture.assert_calls(6, 1);

    // Swap the original declarations without changing either header or body.
    let reordered = core.replace(
        &format!("{first}\n        {second}"),
        &format!("{second}\n        {first}"),
    );
    write_workspace_file(&fixture.root, "math/src/lib.rs", &reordered);
    let again = handoff.build_rust_workspace(&manifest, "app").unwrap();
    assert_eq!(exit_code(&again.executable), 33);
    assert!(again.instantiations.keys().eq(result.instantiations.keys()));
}

fn item_tools(fixture: &Fixture) -> laminaria_run::llvm_handoff::items::ItemHandoff {
    use laminaria_run::llvm_handoff::items::ItemHandoff;

    ItemHandoff::new(
        LlvmIrBackend {
            llvm_bin: "/usr/lib/llvm-14/bin".into(),
            scratch: fixture.root.join("scratch"),
        },
        &fixture.cas(),
    )
    .unwrap()
}

#[test]
fn llvm_ir_backend_step27b_shared_instance_and_private_scopes() {
    use laminaria_ir::rust_frontend::{RustConfiguration, RustGraphUnit};
    use laminaria_run::llvm_handoff::items::{ItemExecution, ItemHandoff};

    if run_with_native_tools_only("llvm_ir_backend_step27b_shared_instance_and_private_scopes") {
        return;
    }
    let fixture = Fixture::new();
    fixture.install_tools();
    let llc = fixture.backend().llvm_bin.join("llc");
    fs::remove_file(&llc).unwrap();
    std::os::unix::fs::symlink("/usr/lib/llvm-14/bin/llc", llc).unwrap();
    let handoff = ItemHandoff::new(fixture.backend(), &fixture.cas())
        .unwrap()
        .with_execution(ItemExecution::Workers);
    let log = fixture.root.join("calls");
    fs::write(&log, "").unwrap();
    let mut config = RustConfiguration::host();
    config.features.insert("selected".into());
    let configs = BTreeMap::from([("common", config)]);
    let build = |common| {
        handoff
            .build_sources(
                &[
                    RustGraphUnit {
                        name: "common",
                        source_file: Path::new("common.rs"),
                        source: common,
                        dependencies: &[],
                    },
                    RustGraphUnit {
                        name: "left",
                        source_file: Path::new("left.rs"),
                        source: "fn value() -> i32 { 21 } pub fn left() -> i32 { common::id(value()) }",
                        dependencies: &["common"],
                    },
                    RustGraphUnit {
                        name: "right",
                        source_file: Path::new("right.rs"),
                        source: "fn value() -> i32 { 21 } pub fn right() -> i32 { common::id(value()) }",
                        dependencies: &["common"],
                    },
                    RustGraphUnit {
                        name: "app",
                        source_file: Path::new("app.rs"),
                        source: "fn main() -> i32 { left::left() + right::right() }",
                        dependencies: &["left", "right"],
                    },
                ],
                &configs,
            )
            .unwrap()
    };
    let result = build("pub fn id<T>(x: T) -> T { x }");
    assert_eq!(exit_code(&result.executable), 42);
    assert_eq!(result.instances.len(), 1);
    assert_eq!(
        result.instances.keys().next().unwrap().enabled_features,
        ["selected"]
    );
    assert_eq!(result.rebuilt.len(), 6);
    assert_ne!(
        result.symbols["left::value"],
        result.symbols["right::value"]
    );
    assert_eq!(result.metrics.index.count, 3);
    let worker_budget = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(result.rebuilt.len()) as u64;
    assert!((1..=worker_budget).contains(&result.metrics.worker_launches));
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(calls.lines().filter(|line| *line == "llc").count(), 0);
    assert_eq!(calls.lines().filter(|line| *line == "ld.lld").count(), 1);
    assert!(!calls.lines().any(|line| line == "clang"), "{calls}");
    let warm = build("pub fn id<T>(x: T) -> T { x }");
    assert_eq!(warm.object_hits, 6);
    assert!(!warm.relinked);
    assert_eq!(warm.metrics.index.count, 0);
    assert_eq!(warm.metrics.worker_launches, 0);
    assert_eq!(fs::read_to_string(log).unwrap(), calls);
}

#[test]
fn llvm_ir_backend_step27b_body_and_abi_edits() {
    use laminaria_ir::rust_frontend::RustGraphUnit;
    use laminaria_run::llvm_handoff::items::ItemExecution;

    if run_with_native_tools_only("llvm_ir_backend_step27b_body_and_abi_edits") {
        return;
    }
    let fixture = Fixture::new();
    let handoff = item_tools(&fixture).with_execution(ItemExecution::Items);
    let first = "fn private(v: i32) -> i32 { v as i32 + 1 }
                 fn wrapper() -> i32 { private(40) }
                 fn unrelated() -> i32 { 1 }
                 fn main() -> i32 { wrapper() + unrelated() }";
    let build = |input| {
        handoff
            .build_sources(
                &[RustGraphUnit {
                    name: "app",
                    source_file: Path::new("app.rs"),
                    source: input,
                    dependencies: &[],
                }],
                &BTreeMap::new(),
            )
            .unwrap()
    };
    let cold = build(first);
    let edited = first.replace("+ 1 }", "+ 2 }");
    let body = build(&edited);
    assert_eq!(exit_code(&cold.executable), 42);
    assert_eq!(exit_code(&body.executable), 43);
    assert_eq!(
        body.rebuilt,
        [("app::private".into(), DirtyReason::BodyOnly)].into()
    );
    assert_eq!(body.symbols["app::wrapper"], cold.symbols["app::wrapper"]);

    let edited = edited.replace("private(v: i32)", "private(v: i64)");
    let abi = build(&edited);
    assert_eq!(exit_code(&abi.executable), 43);
    assert_eq!(
        abi.rebuilt,
        [
            ("app::private".into(), DirtyReason::InterfaceChanged),
            ("app::wrapper".into(), DirtyReason::InterfaceChanged),
        ]
        .into()
    );
    assert_eq!(abi.symbols["main"], cold.symbols["main"]);
}

#[test]
fn llvm_ir_backend_step27b_derive_cfg_and_layout_inputs() {
    use laminaria_ir::rust_frontend::{RustConfiguration, RustDeriveCrate, RustGraphUnit};

    if run_with_native_tools_only("llvm_ir_backend_step27b_derive_cfg_and_layout_inputs") {
        return;
    }
    let fixture = Fixture::new();
    let handoff = item_tools(&fixture);
    let clean_fixture = Fixture::new();
    let clean = item_tools(&clean_fixture);
    let program = r#"
        #![no_std]
        use error_macros::Error as Failure;
        mod packet {
            #[cfg(not(feature = "wide"))]
            #[derive(super::Failure)]
            pub struct Broken;
            #[cfg(feature = "wide")]
            #[derive(super::Failure)]
            pub struct Broken { pub code: i32 }
        }
        fn check<T: std::error::Error>(_value: &T) -> i32 { 40 }
        fn main() -> i32 {
            #[cfg(not(feature = "wide"))]
            let value = packet::Broken;
            #[cfg(feature = "wide")]
            let value = packet::Broken { code: 5 };
            let values: Vec<packet::Broken> = Vec::new();
            check(&value) + values.len() as i32 + 2
        }
    "#;
    let inputs = [
        RustGraphUnit {
            name: "std",
            source_file: Path::new("std.rs"),
            source: "pub mod error { pub trait Error {} }",
            dependencies: &[],
        },
        RustGraphUnit {
            name: "app",
            source_file: Path::new("app.rs"),
            source: program,
            dependencies: &["std"],
        },
    ];
    let mut config = RustConfiguration::host();
    config.derive_dependencies.insert(
        "error_macros".into(),
        ("thiserror_impl_locked".into(), RustDeriveCrate::Thiserror),
    );
    let cold = handoff
        .build_sources(&inputs, &[("app", config.clone())].into())
        .unwrap();
    assert_eq!(exit_code(&cold.executable), 42);
    config.features.insert("wide".into());
    let configurations = [("app", config)].into();
    let edited = handoff.build_sources(&inputs, &configurations).unwrap();
    let fresh = clean.build_sources(&inputs, &configurations).unwrap();
    assert!(edited.rebuilt.contains_key("main"));
    assert_eq!(
        edited.instances.keys().next().unwrap().enabled_features,
        ["wide"]
    );
    assert_eq!(exit_code(&edited.executable), 42);
    assert_eq!(
        fs::read(edited.executable).unwrap(),
        fs::read(fresh.executable).unwrap()
    );
}

#[test]
fn llvm_ir_backend_step27b_workspace_script_and_shared_static() {
    if run_with_native_tools_only("llvm_ir_backend_step27b_workspace_script_and_shared_static") {
        return;
    }
    let fixture = Fixture::new();
    write_rust_workspace_fixture(
        &fixture,
        &[(
            "app",
            &[],
            r#"
            static CODE: i32 = 21;
            fn left() -> &'static i32 { &CODE }
            fn right() -> &'static i32 { &CODE }
            #[cfg(from_build)]
            fn main() -> i32 { *left() + *right() }
        "#,
        )],
    );
    write_workspace_file(
        &fixture.root,
        "app/build.rs",
        r#"fn main() { println!("cargo:rustc-cfg=from_build"); }"#,
    );
    let handoff = item_tools(&fixture);
    let build = || {
        handoff
            .build_workspace(
                &fixture.root.join("Cargo.toml"),
                "app",
                &RustWorkspaceFeatures::default(),
                &[],
            )
            .unwrap()
    };
    let first = build();
    assert_eq!(exit_code(&first.executable), 42);
    assert_eq!(first.symbols.len(), 4);
    assert_eq!(
        first
            .symbols
            .keys()
            .filter(|name| name.starts_with("static "))
            .count(),
        1
    );
    let second = build();
    assert_eq!(second.object_hits, 4);
    assert!(!second.relinked);
}
