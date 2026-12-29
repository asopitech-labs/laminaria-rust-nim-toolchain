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

    fn handoff(&self) -> LlvmHandoff<LlvmIrBackend> {
        let bin = self.root.join("bin");
        fs::create_dir(&bin).unwrap();
        for tool in ["llvm-as", "opt", "llc", "clang", "ld.lld"] {
            let wrapper = bin.join(tool);
            // Only the native toolchain is available to the backend in this
            // directory. clang receives objects and invokes the wrapped lld.
            fs::write(&wrapper, format!(
                "#!/bin/sh\nprintf '%s\\n' '{tool}' >> \"$(dirname \"$0\")/../calls\"\nexec /usr/lib/llvm-14/bin/{tool} \"$@\"\n"
            )).unwrap();
            fs::set_permissions(wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        }
        LlvmHandoff::new(
            LlvmIrBackend {
                llvm_bin: bin,
                scratch: self.root.join("scratch"),
            },
            self.root.join("cas"),
        )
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
