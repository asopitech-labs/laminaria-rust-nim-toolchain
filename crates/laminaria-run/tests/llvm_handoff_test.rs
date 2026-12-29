#![cfg(target_os = "linux")]

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use laminaria_ir::invalidation::DirtyReason;
use laminaria_run::llvm_handoff::{LlvmHandoff, RustUnit, RustcNativeBackend};

#[test]
fn llvm_handoff_rebuilds_only_units_whose_inputs_change() {
    let root = std::env::temp_dir().join(format!("laminaria-handoff-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let _cleanup = Cleanup(root.clone());
    let cas = root.join("cas");
    let mut graph = LlvmHandoff::new(
        RustcNativeBackend {
            rustc: "rustc".into(),
            linker_driver: "cc".into(),
            scratch: root.join("scratch"),
        },
        cas.clone(),
    );
    let application = br#"#![no_std]
        include!("dependency_0.rs");
        #[no_mangle] pub extern "C" fn main() -> i32 {
            adjust(read()).wrapping_add(generic::<i32>())
        }"#;
    let build = |graph: &mut LlvmHandoff<RustcNativeBackend>,
                 body: &str,
                 value_type: &str,
                 inline: i32,
                 generic: i32| {
        let interface = format!(
            r#"extern "C" {{ fn value() -> {value_type}; }}
            fn read() -> i32 {{ unsafe {{ value() as i32 }} }}
            #[inline] fn adjust(value: i32) -> i32 {{ value.wrapping_add({inline}) }}
            fn generic<T>() -> i32 {{ (core::mem::size_of::<T>() as i32).wrapping_add({generic}) }}"#
        );
        let producer = format!(
            r#"#![no_std]
            #[no_mangle] pub extern "C" fn value() -> {value_type} {{ {body} }}"#
        );
        graph
            .build(&[
                RustUnit {
                    name: "producer",
                    dependencies: &[],
                    interface: interface.as_bytes(),
                    body: producer.as_bytes(),
                },
                RustUnit {
                    name: "consumer",
                    dependencies: &["producer"],
                    interface: b"",
                    body: application,
                },
            ])
            .unwrap()
    };
    let first = build(&mut graph, "1", "i32", 0, 0);
    let code = |path: &PathBuf| Command::new(path).status().unwrap().code();
    assert_eq!(code(&first.executable), Some(5));
    assert_eq!(first.rebuilt.len(), 2);
    assert!(first.relinked);
    assert_eq!(fs::read_dir(&cas).unwrap().count(), 3);
    let first_live = graph.live_cas_entries();
    assert!(graph.evict_stale_cas().unwrap().is_empty());

    let edited = build(&mut graph, "2", "i32", 0, 0);
    assert_eq!(
        edited.rebuilt,
        vec![("producer".into(), DirtyReason::BodyOnly)]
    );
    assert!(edited.relinked);
    assert_eq!(code(&edited.executable), Some(6));
    assert_eq!(fs::read_dir(&cas).unwrap().count(), 5);
    let edited_live = graph.live_cas_entries();
    let removed = graph.evict_stale_cas().unwrap();
    assert_eq!(
        removed,
        first_live
            .difference(&edited_live)
            .cloned()
            .collect::<Vec<_>>()
    );
    assert_eq!(removed.len(), 2);
    assert!(edited_live.iter().all(|path| path.is_file()));
    assert!(graph.evict_stale_cas().unwrap().is_empty());
    assert_eq!(code(&edited.executable), Some(6));
    let stable = build(&mut graph, "2", "i32", 0, 0);
    assert!(stable.rebuilt.is_empty());
    assert!(!stable.relinked);

    for (signature, inline, generic, exit) in
        [("i64", 0, 0, 6), ("i64", 2, 0, 8), ("i64", 2, 3, 11)]
    {
        let changed = build(&mut graph, "2", signature, inline, generic);
        assert_eq!(
            changed.rebuilt,
            vec![
                ("producer".into(), DirtyReason::InterfaceChanged),
                ("consumer".into(), DirtyReason::InterfaceChanged),
            ]
        );
        assert_eq!(code(&changed.executable), Some(exit));
    }

    let entries = fs::read_dir(&cas).unwrap().count();
    let restored = build(&mut graph, "1", "i32", 0, 0);
    assert_eq!(restored.executable, first.executable);
    assert_eq!(fs::read_dir(&cas).unwrap().count(), entries + 2);
    let stable = build(&mut graph, "1", "i32", 0, 0);
    assert!(stable.rebuilt.is_empty());
    assert!(!stable.relinked);
}

#[test]
fn llvm_handoff_shares_one_native_instantiation_across_crates() {
    use laminaria_ir::monomorphization::{InstantiationKey, InstantiationRequest};
    use laminaria_run::llvm_handoff::PreparedInstantiation;

    let root = std::env::temp_dir().join(format!("laminaria-shared-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let mut graph = LlvmHandoff::new(
        RustcNativeBackend {
            rustc: "rustc".into(),
            linker_driver: "cc".into(),
            scratch: root.join("scratch"),
        },
        root.join("cas"),
    );
    let key = InstantiationKey {
        declaration_id: "shared::value".into(),
        type_arguments: vec!["i32".into()],
        const_generic_values: vec![],
        abi_target: "native".into(),
        enabled_features: vec![],
    };
    let requests = ["left", "right"].map(|name| InstantiationRequest {
        key: key.clone(),
        requesting_declaration: name.into(),
    });
    let build = |graph: &mut LlvmHandoff<RustcNativeBackend>, addend: i32, adjustment: i32| {
        let callers = [("left", adjustment), ("right", 0)].map(|(name, adjustment)| {
            format!(r#"#![no_std]
        extern "C" {{ fn shared_i32() -> i32; }}
        #[no_mangle] pub extern "C" fn {name}() -> i32 {{ unsafe {{ shared_i32() }}.wrapping_add({adjustment}) }}"#)
        });
        let body = format!(
            r#"#![no_std]
            fn value<T>() -> i32 {{ (core::mem::size_of::<T>() as i32).wrapping_add({addend}) }}
            #[no_mangle] pub extern "C" fn shared_i32() -> i32 {{ value::<i32>() }}"#
        );
        let units = [
            RustUnit {
                name: "left",
                dependencies: &[],
                interface: b"",
                body: callers[0].as_bytes(),
            },
            RustUnit {
                name: "right",
                dependencies: &[],
                interface: b"",
                body: callers[1].as_bytes(),
            },
            RustUnit {
                name: "app",
                dependencies: &["left", "right"],
                interface: b"",
                body: br#"#![no_std]
                    extern "C" { fn left() -> i32; fn right() -> i32; }
                    #[no_mangle] pub extern "C" fn main() -> i32 {
                        unsafe { left().wrapping_add(right()) }
                    }"#,
            },
        ];
        graph
            .build_with_instantiations(
                &units,
                &requests,
                &[PreparedInstantiation {
                    key: &key,
                    body: body.as_bytes(),
                }],
            )
            .unwrap()
    };
    let assert_output = |path: &PathBuf, exit| {
        assert_eq!(Command::new(path).status().unwrap().code(), Some(exit));
    };
    let assert_bitcode = |path: &PathBuf| {
        let bytes = fs::read(path).unwrap();
        assert!(bytes.starts_with(b"BC\xc0\xde") || bytes.starts_with(b"\xde\xc0\x17\x0b"));
    };
    let first = build(&mut graph, 1, 0);
    let original = &first.instantiations[&key];
    assert_eq!(first.llvm_invocations, 1);
    assert_bitcode(&original.bitcode);
    assert_output(&first.executable, 10);
    assert!(graph.evict_stale_cas().unwrap().is_empty());
    let unchanged = build(&mut graph, 1, 0);
    assert_eq!(unchanged.llvm_invocations, 0);
    assert!(!unchanged.relinked);

    let edited = build(&mut graph, 2, 0);
    let current = &edited.instantiations[&key];
    assert_eq!(edited.llvm_invocations, 1);
    assert!(edited.rebuilt.is_empty());
    assert!(edited.relinked);
    assert_output(&edited.executable, 12);
    let removed = graph.evict_stale_cas().unwrap();
    assert_eq!(removed.len(), 3);
    assert!(removed.contains(&original.bitcode));
    assert!(removed.contains(&original.object));
    assert!(removed.contains(&first.executable));
    assert!(graph.live_cas_entries().iter().all(|path| path.is_file()));
    assert_bitcode(&current.bitcode);
    assert!(current.object.is_file());
    assert!(graph.evict_stale_cas().unwrap().is_empty());
    let body_only = build(&mut graph, 2, 3);
    assert_eq!(
        body_only.rebuilt,
        vec![("left".into(), DirtyReason::BodyOnly)]
    );
    assert_eq!(body_only.llvm_invocations, 0);
    assert!(body_only.relinked);
    assert_eq!(body_only.instantiations[&key].bitcode, current.bitcode);
    assert_eq!(body_only.instantiations[&key].object, current.object);
    let removed = graph.evict_stale_cas().unwrap();
    assert_eq!(removed.len(), 2);
    assert!(removed.contains(&edited.executable));
    assert!(graph.live_cas_entries().iter().all(|path| path.is_file()));
    assert!(graph.evict_stale_cas().unwrap().is_empty());
    assert_output(&body_only.executable, 15);

    let stable = build(&mut graph, 2, 3);
    assert_eq!(stable.llvm_invocations, 0);
    assert!(stable.rebuilt.is_empty());
    assert!(!stable.relinked);
    assert_output(&stable.executable, 15);
    let restored = build(&mut graph, 1, 3);
    assert_eq!(restored.llvm_invocations, 1);
    assert_output(&restored.executable, 13);
    assert_eq!(build(&mut graph, 1, 3).llvm_invocations, 0);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn llvm_handoff_projects_cargo_interfaces_and_relinks_body_only_edits() {
    use laminaria_run::llvm_handoff::cargo::CargoHandoff;

    let root = std::env::temp_dir().join(format!("laminaria-cargo-handoff-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let _cleanup = Cleanup(root.clone());
    let write = |relative: &str, contents: &str| {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    };
    write(
        "Cargo.toml",
        r#"[workspace]
resolver = "2"
members = ["core", "mid", "app"]
"#,
    );
    for (name, dependencies) in [
        ("core", ""),
        (
            "mid",
            "upstream = { package = \"core\", path = \"../core\" }",
        ),
        ("app", "mid = { path = \"../mid\" }"),
    ] {
        write(
            &format!("{name}/Cargo.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n{dependencies}\n"
            ),
        );
    }
    write(
        "core/src/lib.rs",
        r#"
        mod api;
        #[path = "other/place.rs"] mod support;
        #[cfg(any())] mod not_in_this_build;
        pub use api::{value, adjusted, generic};
        "#,
    );
    write("core/src/other/place.rs", "pub const OFFSET: i32 = 0;");
    let core = |value: i32, signature: &str, inline: i32, generic: i32, private: i32| {
        write(
            "core/src/api.rs",
            &format!(
                r#"
                pub fn value() -> {signature} {{ {value} + crate::support::OFFSET as {signature} }}
                #[inline(always)]
                pub fn adjusted() -> i32 {{ {inline} }}
                pub fn generic<T>() -> i32 {{ hidden::<T>() + {generic} }}
                fn hidden<T>() -> i32 {{ std::mem::size_of::<T>() as i32 + {private} }}
                "#
            ),
        );
    };
    core(1, "i32", 2, 3, 4);
    write(
        "mid/src/lib.rs",
        r#"pub fn run() -> i32 { upstream::value() as i32 + upstream::adjusted() + upstream::generic::<i32>() }"#,
    );
    write(
        "app/src/main.rs",
        r#"fn main() { println!("{}", mid::run()); }"#,
    );
    let mut graph = CargoHandoff::new(root.join("cas"), root.join("scratch")).unwrap();
    let manifest = root.join("Cargo.toml");
    let build = |graph: &mut CargoHandoff| graph.build(&manifest, "app", "app").unwrap();
    let output = |build: &laminaria_run::llvm_handoff::BuildResult, expected: u32| {
        let result = Command::new(&build.executable).output().unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout, format!("{expected}\n").as_bytes());
    };
    let initial = build(&mut graph);
    assert_eq!(
        initial.rebuilt,
        ["core", "mid", "app"].map(|name| (name.into(), DirtyReason::NewUnit))
    );
    output(&initial, 14);
    let initial_interface = graph.interface_digest("core").unwrap();

    core(2, "i32", 2, 3, 4);
    let changed = build(&mut graph);
    assert_eq!(
        changed.rebuilt,
        vec![("core".into(), DirtyReason::BodyOnly)]
    );
    assert_eq!(graph.interface_digest("core"), Some(initial_interface));
    assert!(changed.relinked);
    output(&changed, 15);
    let evicted = graph.evict_stale_cas().unwrap();
    assert_eq!(evicted.len(), 2);
    assert!(evicted.contains(&initial.executable));
    let unchanged = build(&mut graph);
    assert!(unchanged.rebuilt.is_empty());
    assert!(!unchanged.relinked);

    // A subsequent downstream edit must still be able to compile against
    // the pinned metadata while A12 uses the newer upstream native archive.
    write(
        "app/src/main.rs",
        r#"fn main() { println!("{}", std::hint::black_box(mid::run())); }"#,
    );
    let downstream_only = build(&mut graph);
    assert_eq!(
        downstream_only.rebuilt,
        vec![("app".into(), DirtyReason::BodyOnly)]
    );
    output(&downstream_only, 15);

    for (value, signature, inline, generic, private, expected) in [
        (3, "i64", 2, 3, 4, 16),
        (3, "i64", 5, 3, 4, 19),
        (3, "i64", 5, 7, 4, 23),
        (3, "i64", 5, 7, 8, 27),
    ] {
        let previous = graph.interface_digest("core").unwrap();
        core(value, signature, inline, generic, private);
        let changed = build(&mut graph);
        assert_eq!(
            changed.rebuilt,
            ["core", "mid", "app"].map(|name| (name.into(), DirtyReason::InterfaceChanged))
        );
        assert_ne!(graph.interface_digest("core"), Some(previous));
        assert!(changed.relinked);
        output(&changed, expected);
    }
}

#[cfg(target_os = "linux")]
struct CargoOracle(PathBuf);

#[cfg(target_os = "linux")]
impl CargoOracle {
    fn new(case: &str, upstream: &str, mid: &str) -> Self {
        let root = std::env::temp_dir().join(format!("laminaria-a6-{}-{case}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let fixture = Self(root);
        fixture.write(
            "Cargo.toml",
            "[workspace]\nresolver = \"2\"\nmembers = [\"upstream\", \"mid\", \"app\"]",
        );
        for (name, dependencies) in [
            ("upstream", ""),
            ("mid", "upstream = { path = \"../upstream\" }"),
            ("app", "mid = { path = \"../mid\" }"),
        ] {
            fixture.write(
                &format!("{name}/Cargo.toml"),
                &format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n{dependencies}"
                ),
            );
        }
        fixture.write("upstream/src/lib.rs", upstream);
        fixture.write("mid/src/lib.rs", mid);
        fixture.write(
            "app/src/main.rs",
            "fn main() { println!(\"{:?}\", mid::run()); }",
        );
        fixture
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn compare(&self, edit: impl FnOnce(), check: impl Fn(&str, &str), reason: DirtyReason) {
        use laminaria_run::llvm_handoff::cargo::CargoHandoff;

        let mut graph = CargoHandoff::new(self.0.join("cas"), self.0.join("scratch")).unwrap();
        let mut build = || {
            let result = graph
                .build(&self.0.join("Cargo.toml"), "app", "app")
                .unwrap();
            let cargo = Command::new("cargo")
                .args(["build", "--offline", "-p", "app", "--target-dir"])
                .arg(self.0.join("cargo-target"))
                .current_dir(&self.0)
                .output()
                .unwrap();
            assert!(
                cargo.status.success(),
                "{}",
                String::from_utf8_lossy(&cargo.stderr)
            );
            let observe = |path: &std::path::Path| {
                let output = Command::new(path)
                    .current_dir(&self.0)
                    .env("RUST_BACKTRACE", "0")
                    .output()
                    .unwrap();
                if output.status.success() {
                    String::from_utf8(output.stdout).unwrap()
                } else {
                    let stderr = String::from_utf8(output.stderr).unwrap();
                    let (_, panic) = stderr
                        .split_once("panicked at ")
                        .unwrap_or_else(|| panic!("{stderr}"));
                    // The handoff passes an absolute crate root to rustc.
                    let workspace = format!("{}/", self.0.display());
                    panic.strip_prefix(&workspace).unwrap_or(panic).to_owned()
                }
            };
            let actual = observe(&result.executable);
            assert_eq!(actual, observe(&self.0.join("cargo-target/debug/app")));
            (result, actual)
        };
        let (_, before) = build();
        edit();
        let (changed, after) = build();
        check(&before, &after);
        let expected = if reason == DirtyReason::BodyOnly {
            vec![("upstream".into(), reason)]
        } else {
            ["upstream", "mid", "app"]
                .map(|name| (name.into(), reason))
                .to_vec()
        };
        assert_eq!(changed.rebuilt, expected);
        let unchanged = graph
            .build(&self.0.join("Cargo.toml"), "app", "app")
            .unwrap();
        assert!(unchanged.rebuilt.is_empty(), "{:?}", unchanged.rebuilt);
        assert!(!unchanged.relinked);
    }

    fn edit_source(&self, source: &str) {
        self.compare(
            || self.write("upstream/src/lib.rs", source),
            |before, after| assert_ne!(before, after),
            DirtyReason::InterfaceChanged,
        );
    }
}

#[cfg(target_os = "linux")]
impl Drop for CargoOracle {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_include_inside_macro() {
    let fixture = CargoOracle::new(
        "nested-include",
        r#"#[inline(always)] pub fn value() -> String { format!("{}", include_str!("a b/d.txt")) }"#,
        "pub fn run() -> String { upstream::value() }",
    );
    fixture.write("upstream/src/a b/d.txt", "before");
    fixture.compare(
        || fixture.write("upstream/src/a b/d.txt", "after"),
        |before, after| assert_ne!(before, after),
        DirtyReason::InterfaceChanged,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_qualified_includes() {
    let fixture = CargoOracle::new(
        "qualified-include",
        r#"
        pub const TEXT: &str = std::include_str!("text.txt");
        pub const BYTES: &[u8] = core::include_bytes!("data.bin");
        std::include!("extra.rs");
        "#,
        "pub fn run() -> (&'static str, u8, u32) { (upstream::TEXT, upstream::BYTES[0], upstream::EXTRA) }",
    );
    fixture.write("upstream/src/text.txt", "before");
    fixture.write("upstream/src/data.bin", "a");
    fixture.write("upstream/src/extra.rs", "pub const EXTRA: u32 = 1;");
    for (path, content) in [
        ("upstream/src/text.txt", "after"),
        ("upstream/src/data.bin", "b"),
        ("upstream/src/extra.rs", "pub const EXTRA: u32 = 2;"),
    ] {
        fixture.compare(
            || fixture.write(path, content),
            |before, after| assert_ne!(before, after),
            DirtyReason::InterfaceChanged,
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_macro_generated_module() {
    let fixture = CargoOracle::new(
        "macro-module",
        "macro_rules! generate { () => { mod h; }; } generate!(); pub use h::VALUE;",
        "pub fn run() -> u32 { upstream::VALUE }",
    );
    fixture.write("upstream/src/h.rs", "pub const VALUE: u32 = 1;");
    fixture.compare(
        || fixture.write("upstream/src/h.rs", "pub const VALUE: u32 = 2;"),
        |before, after| assert_ne!(before, after),
        DirtyReason::InterfaceChanged,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_rustc_environment_dependencies() {
    const WORKER: &str = "LAMINARIA_A6_ENV_TEST_WORKER";
    const OPTIONAL: &str = "LAMINARIA_A6_TEST\\OPTIONAL";
    const REQUIRED: &str = "LAMINARIA_A6_TEST_REQUIRED";
    if std::env::var_os(WORKER).is_none() {
        // Limit environment mutation to a subprocess that runs just this test.
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "llvm_handoff_tracks_rustc_environment_dependencies",
                "--test-threads=1",
            ])
            .env(WORKER, "1")
            .env_remove(OPTIONAL)
            .env(REQUIRED, "before")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        return;
    }
    let fixture = CargoOracle::new(
        "env",
        r#"
        pub const OPTIONAL: Option<&str> = option_env!("LAMINARIA_A6_TEST\\OPTIONAL");
        pub const REQUIRED: &str = env!("LAMINARIA_A6_TEST_REQUIRED");
        "#,
        "pub fn run() -> (Option<&'static str>, &'static str) { (upstream::OPTIONAL, upstream::REQUIRED) }",
    );
    for (name, value) in [(OPTIONAL, ""), (REQUIRED, "after\nwith\\escape")] {
        fixture.compare(
            || std::env::set_var(name, value),
            |before, after| assert_ne!(before, after),
            DirtyReason::InterfaceChanged,
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_retains_nested_inline_impl() {
    let source = |value| {
        format!(
        "pub struct T; pub fn define() {{ let _ = {{ impl T {{ #[inline(always)] pub fn value() -> u32 {{ {value} }} }} 0 }}; }}"
    )
    };
    let fixture = CargoOracle::new(
        "nested-inline",
        &source(1),
        "pub fn run() -> u32 { upstream::T::value() }",
    );
    fixture.edit_source(&source(2));
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_retains_nested_trait_impl_constant() {
    let source = |value| {
        format!(
        "pub struct T; pub trait Value {{ const VALUE: u32; }} pub fn define() {{ impl Value for T {{ const VALUE: u32 = {value}; }} }}"
    )
    };
    let fixture = CargoOracle::new(
        "nested-trait-constant",
        &source(1),
        "pub fn run() -> u32 { <upstream::T as upstream::Value>::VALUE }",
    );
    fixture.edit_source(&source(2));
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_retains_nested_exported_macro() {
    let source = |value| {
        format!(
            "pub fn define() {{ #[macro_export] macro_rules! value {{ () => {{ {value} }}; }} }}"
        )
    };
    let fixture = CargoOracle::new(
        "nested-exported-macro",
        &source(1),
        "pub fn run() -> u32 { upstream::value!() }",
    );
    fixture.edit_source(&source(2));
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_const_line_after_body_edit() {
    let source =
        |insert| format!("pub fn ordinary() {{ {insert}\n}}\npub const LINE: u32 = line!();\n");
    let fixture = CargoOracle::new(
        "const-line",
        &source(""),
        "pub fn run() -> u32 { upstream::LINE }",
    );
    let with_comment = source("// added comment\n");
    fixture.edit_source(&with_comment);
    fixture.write("upstream/src/lib.rs", &with_comment);
    fixture.edit_source(&source(""));
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_generic_panic_location_after_body_edit() {
    let source = |insert| {
        format!(
        "pub fn ordinary() {{ {insert}\n}}\npub fn fail<T>() -> u32 {{ panic!(\"generic failure\") }}\n"
    )
    };
    let fixture = CargoOracle::new(
        "generic-panic-line",
        &source(""),
        "pub fn run() -> u32 { upstream::fail::<u8>() }",
    );
    fixture.compare(
        || fixture.write("upstream/src/lib.rs", &source("\n")),
        |before, after| {
            assert!(before.starts_with("upstream/src/lib.rs:3:"), "{before}");
            assert!(after.starts_with("upstream/src/lib.rs:4:"), "{after}");
        },
        DirtyReason::InterfaceChanged,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_relinks_same_line_non_inline_edit() {
    let fixture = CargoOracle::new(
        "same-line",
        "pub fn value() -> u32 { 1 }",
        "pub fn run() -> u32 { upstream::value() }",
    );
    fixture.compare(
        || fixture.write("upstream/src/lib.rs", "pub fn value() -> u32 { 200 }"),
        |before, after| assert_ne!(before, after),
        DirtyReason::BodyOnly,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_relinks_nested_non_inline_method_edit() {
    let source = |value| {
        format!(
            "pub struct T; pub fn define() {{ impl T {{ pub fn value() -> u32 {{ {value} }} }} }}"
        )
    };
    let fixture = CargoOracle::new(
        "nested-non-inline",
        &source(1),
        "pub fn run() -> u32 { upstream::T::value() }",
    );
    fixture.compare(
        || fixture.write("upstream/src/lib.rs", &source(2)),
        |before, after| assert_ne!(before, after),
        DirtyReason::BodyOnly,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_source_also_read_by_include() {
    let source = |value| {
        format!(
            "macro_rules! read {{ ($reader:ident) => {{ $reader!(\"lib.rs\") }}; }}
         pub const TEXT: &str = read!(include_str); pub fn ordinary() -> u32 {{ {value} }}"
        )
    };
    let fixture = CargoOracle::new(
        "include-source",
        &source(1),
        "pub fn run() -> &'static str { upstream::TEXT }",
    );
    fixture.edit_source(&source(2));
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_source_read_by_imported_macro() {
    let source = |value| {
        format!(
            "pub const TEXT: &str = reader::read_source!(); pub fn ordinary() -> u32 {{ {value} }}"
        )
    };
    let fixture = CargoOracle::new(
        "imported-include-source",
        &source(1),
        "pub fn run() -> &'static str { upstream::TEXT }",
    );
    fixture.write(
        "reader/Cargo.toml",
        "[package]\nname = \"reader\"\nversion = \"0.1.0\"\nedition = \"2021\"",
    );
    fixture.write(
        "upstream/Cargo.toml",
        "[package]\nname = \"upstream\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nreader = { path = \"../reader\" }",
    );
    fixture.write(
        "reader/src/lib.rs",
        r#"#[macro_export] macro_rules! read_source { () => { include_str!("lib.rs") }; }"#,
    );
    fixture.edit_source(&source(2));
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_relinks_body_only_with_ordinary_macros() {
    let source = |value| {
        format!(
            r#"
        macro_rules! identity {{ ($value:expr) => {{ $value }}; }}
        #[cfg(test)]
        const SOURCE: &str = include_str!("lib.rs");
        pub fn value() -> u32 {{
            println!("ordinary");
            let values = vec![1];
            debug_assert_eq!(values.len(), 1);
            debug_assert!(true);
            #[cfg(test)]
            println!("{{}}", include_str!("lib.rs"));
            let include = identity!(0);
            include + {value}
        }}
    "#
        )
    };
    let fixture = CargoOracle::new(
        "ordinary-macros",
        &source(1),
        "pub fn run() -> u32 { upstream::value() }",
    );
    fixture.compare(
        || fixture.write("upstream/src/lib.rs", &source(2)),
        |before, after| {
            assert_eq!(before, "ordinary\n1\n");
            assert_eq!(after, "ordinary\n2\n");
        },
        DirtyReason::BodyOnly,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_inherited_workspace_edition() {
    let fixture = CargoOracle::new(
        "inherited-edition",
        // Observe the edition via disjoint closure capture.
        r#"struct Print(u32);
impl Drop for Print { fn drop(&mut self) { println!("{}", self.0); } }
pub fn value() {
    let pair = (Print(65), Print(1));
    let closure = move || drop(pair.0);
    drop(closure);
    println!("end");
}"#,
        "pub fn run() { upstream::value(); }",
    );
    fixture.write(
        "upstream/Cargo.toml",
        "[package]\nname = \"upstream\"\nversion = \"0.1.0\"\nedition.workspace = true",
    );
    let workspace = |edition| {
        format!(
        "[workspace]\nresolver = \"2\"\nmembers = [\"upstream\", \"mid\", \"app\"]\n[workspace.package]\nedition = \"{edition}\""
    )
    };
    fixture.write("Cargo.toml", &workspace(2018));
    fixture.compare(
        || fixture.write("Cargo.toml", &workspace(2021)),
        |before, after| {
            assert_eq!(before, "65\n1\nend\n()\n");
            assert_eq!(after, "65\nend\n1\n()\n");
        },
        DirtyReason::InterfaceChanged,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_group_column_in_inline_panic() {
    let fixture = CargoOracle::new(
        "group-column",
        "#[inline] pub fn value(a:u32,b:u32)->u32{   (a) / b }",
        "pub fn run() -> u32 { upstream::value(1, 0) }",
    );
    fixture.compare(
        || {
            fixture.write(
                "upstream/src/lib.rs",
                "#[inline] pub fn value(a:u32,b:u32)->u32{  ( a) / b }",
            )
        },
        |before, after| {
            assert!(before.starts_with("upstream/src/lib.rs:1:45:"), "{before}");
            assert!(after.starts_with("upstream/src/lib.rs:1:44:"), "{after}");
        },
        DirtyReason::InterfaceChanged,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_dependencies_replaced_by_files_and_directories() {
    let fixture = CargoOracle::new(
        "path-kinds",
        "pub mod data;",
        "pub fn run() -> u32 { upstream::data::VALUE }",
    );
    fixture.write("upstream/src/data.rs", "pub const VALUE: u32 = 1;");
    fixture.compare(
        || {
            fs::remove_file(fixture.0.join("upstream/src/data.rs")).unwrap();
            fs::create_dir(fixture.0.join("upstream/src/data.rs")).unwrap();
            fixture.write("upstream/src/data/mod.rs", "pub const VALUE: u32 = 2;");
            fixture.write(
                "upstream/src/lib.rs",
                r#"#[path = "data/mod.rs"] pub mod data;"#,
            );
        },
        |before, after| assert_eq!((before, after), ("1\n", "2\n")),
        DirtyReason::InterfaceChanged,
    );
    fixture.compare(
        || {
            fs::remove_dir(fixture.0.join("upstream/src/data.rs")).unwrap();
            fs::remove_file(fixture.0.join("upstream/src/data/mod.rs")).unwrap();
            fs::remove_dir(fixture.0.join("upstream/src/data")).unwrap();
            fixture.write("upstream/src/data", "a regular file");
            fixture.write("upstream/src/data.rs", "pub const VALUE: u32 = 3;");
            fixture.write("upstream/src/lib.rs", "pub mod data;");
        },
        |before, after| assert_eq!((before, after), ("2\n", "3\n")),
        DirtyReason::InterfaceChanged,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_dependency_with_trailing_backslash() {
    let fixture = CargoOracle::new(
        "trailing-backslash",
        r#"pub const TEXT: &str = concat!(include_str!("text\\"), include_str!("other"));"#,
        "pub fn run() -> &'static str { upstream::TEXT }",
    );
    fixture.write("upstream/src/text\\", "one");
    fixture.write("upstream/src/other", "!");
    fixture.compare(
        || fixture.write("upstream/src/text\\", "two"),
        |before, after| assert_eq!((before, after), ("\"one!\"\n", "\"two!\"\n")),
        DirtyReason::InterfaceChanged,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_rejects_dependency_edit_after_codegen() {
    use laminaria_run::llvm_handoff::cargo::CargoHandoff;
    use std::os::unix::fs::PermissionsExt;

    const CHILD: &str = "LAMINARIA_A6_INPUT_RACE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "llvm_handoff_rejects_dependency_edit_after_codegen",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let fixture = CargoOracle::new(
        "post-codegen-edit",
        r#"pub const TEXT: &str = include_str!("data.txt");"#,
        "pub fn run() -> &'static str { upstream::TEXT }",
    );
    fixture.write("upstream/src/data.txt", "one");
    fixture.write("change-once", "");
    fixture.write(
        "bin/rustc",
        r#"#!/bin/sh
set -eu
"$A6_REAL_RUSTC" "$@"
case " $* " in
    *' --emit=link,dep-info=inputs.d '*' --crate-name upstream '*)
        if [ -f "$A6_RACE_ROOT/change-once" ]; then
            printf two > "$A6_RACE_ROOT/upstream/src/data.txt"
            rm "$A6_RACE_ROOT/change-once"
        fi
        ;;
esac
"#,
    );
    fs::set_permissions(
        fixture.0.join("bin/rustc"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let path = std::env::var_os("PATH").unwrap();
    let real_rustc = std::env::split_paths(&path)
        .map(|dir| dir.join("rustc"))
        .find(|path| path.is_file())
        .unwrap();
    std::env::set_var("A6_REAL_RUSTC", real_rustc);
    std::env::set_var("A6_RACE_ROOT", &fixture.0);
    std::env::set_var(
        "PATH",
        std::env::join_paths(
            std::iter::once(fixture.0.join("bin")).chain(std::env::split_paths(&path)),
        )
        .unwrap(),
    );
    let mut graph = CargoHandoff::new(fixture.0.join("cas"), fixture.0.join("scratch")).unwrap();
    let manifest = fixture.0.join("Cargo.toml");
    let error = graph.build(&manifest, "app", "app").err().unwrap();
    assert!(
        error
            .to_string()
            .contains("Rust inputs changed during compilation"),
        "{error}"
    );

    let result = graph.build(&manifest, "app", "app").unwrap();
    let output = Command::new(result.executable).output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"\"two\"\n");
    let unchanged = graph.build(&manifest, "app", "app").unwrap();
    assert!(unchanged.rebuilt.is_empty(), "{:?}", unchanged.rebuilt);
    assert!(!unchanged.relinked);
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_raw_and_aliased_source_readers() {
    for (case, reader) in [
        (
            "raw-source-reader",
            r#"pub const TEXT: &str = r#include_str!("lib.rs");"#,
        ),
        (
            "aliased-source-reader",
            r#"use std::include_str as load;
pub const TEXT: &str = load!(concat!(stringify!(lib), ".", stringify!(rs)));"#,
        ),
    ] {
        let source = |value| format!("{reader} pub fn ordinary() -> u32 {{ {value} }}");
        let fixture = CargoOracle::new(
            case,
            &source(1),
            "pub fn run() -> &'static str { upstream::TEXT }",
        );
        fixture.edit_source(&source(2));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_source_reads_in_expanded_modules() {
    for (case, declaration) in [
        ("macro-mod", "macro_rules! d { () => { pub mod foo; }; } d!();"),
        (
            "macro-cfg-mod",
            "macro_rules! d { ($i:item) => { $i }; } d! { #[cfg(unix)] pub mod foo; }",
        ),
        (
            "macro-private-mod",
            "macro_rules! items { ($($i:item)*) => { $($i)* }; } items! { mod foo; } pub use foo::TEXT;",
        ),
    ] {
        let source = |value| format!("{declaration} pub fn ordinary() -> u32 {{ {value} }}");
        let read = if case == "macro-private-mod" {
            "upstream::TEXT"
        } else {
            "upstream::foo::TEXT"
        };
        let fixture = CargoOracle::new(
            case,
            &source(1),
            &format!("pub fn run() -> &'static str {{ {read} }}"),
        );
        fixture.write("upstream/src/foo.rs", r#"pub const TEXT: &str = include_str!("lib.rs");"#);
        fixture.edit_source(&source(2));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_imported_reader_from_expanded_module() {
    let source = |value| {
        format!(
            r#"pub const TEXT: &str = reader::rs!("lib"); pub fn ordinary() -> u32 {{ {value} }}"#
        )
    };
    let fixture = CargoOracle::new(
        "expanded-reader",
        &source(1),
        "pub fn run() -> &'static str { upstream::TEXT }",
    );
    fixture.write(
        "reader/Cargo.toml",
        "[package]\nname = \"reader\"\nversion = \"0.1.0\"\nedition = \"2021\"",
    );
    fixture.write(
        "upstream/Cargo.toml",
        "[package]\nname = \"upstream\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nreader = { path = \"../reader\" }",
    );
    fixture.write(
        "reader/src/lib.rs",
        "macro_rules! items { ($i:item) => { $i }; } items! { mod imp; }",
    );
    fixture.write(
        "reader/src/imp.rs",
        r#"#[macro_export] macro_rules! rs { ($stem:literal) => { include_str!(concat!($stem, ".rs")) }; }"#,
    );
    fixture.edit_source(&source(2));
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_retains_bodies_with_type_macros() {
    for (case, signature, call) in [
        (
            "type-macro-return",
            "pub fn value() -> o!()",
            "upstream::value()",
        ),
        (
            "type-macro-parameter",
            "pub fn value(_x: o!()) -> u32",
            "upstream::value(())",
        ),
    ] {
        let source = |value| {
            format!(
                "macro_rules! o {{ () => {{ impl std::fmt::Debug }}; }} {signature} {{ {value} }}"
            )
        };
        let fixture = CargoOracle::new(
            case,
            &source(if case == "type-macro-return" {
                "44u8"
            } else {
                "44"
            }),
            &format!("pub fn run() -> impl std::fmt::Debug {{ {call} }}"),
        );
        fixture.compare(
            || fixture.write("upstream/src/lib.rs", &source("300u32")),
            |before, after| assert_eq!((before, after), ("44\n", "300\n")),
            DirtyReason::InterfaceChanged,
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_matches_raw_cfg_predicates() {
    for (case, predicate) in [
        ("raw-target-include", r##"target_os = r"linux""##),
        ("raw-feature-include", r##"feature = r"f""##),
    ] {
        let source = |value| {
            format!(
                r##"#[cfg({predicate})] pub const TEXT: &str = include_str!("lib.rs");
pub fn ordinary() -> u32 {{ {value} }}"##
            )
        };
        let fixture = CargoOracle::new(
            case,
            &source(1),
            "pub fn run() -> &'static str { upstream::TEXT }",
        );
        fixture.write(
            "upstream/Cargo.toml",
            "[package]\nname = \"upstream\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\ndefault = [\"f\"]\nf = []",
        );
        fixture.edit_source(&source(2));
    }

    for (case, predicate) in [
        ("raw-target-constant", r##"target_os = r"linux""##),
        ("raw-unix-constant", "r#unix"),
    ] {
        let source = |value| {
            format!(
                "pub struct T; pub fn define() {{ #[cfg({predicate})] impl T {{ pub const VALUE: u32 = {value}; }} }}"
            )
        };
        let fixture = CargoOracle::new(
            case,
            &source(1),
            "pub fn run() -> u32 { upstream::T::VALUE }",
        );
        fixture.edit_source(&source(2));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_relinks_newly_used_transitive_archive() {
    for (case, statement) in [
        ("unused-leaf", ""),
        ("unused-leaf-with-macro", r#"println!("ordinary");"#),
    ] {
        let source = |value| format!("pub fn value() -> u32 {{ {statement} {value} }}");
        let fixture = CargoOracle::new(
            case,
            &source("1"),
            "pub fn run() -> u32 { upstream::value() }",
        );
        fixture.write(
            "upstream/Cargo.toml",
            "[package]\nname = \"upstream\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nleaf = { path = \"../leaf\" }",
        );
        fixture.write(
            "leaf/Cargo.toml",
            "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2021\"",
        );
        fixture.write("leaf/src/lib.rs", "pub fn v() -> u32 { 42 }");
        fixture.compare(
            || fixture.write("upstream/src/lib.rs", &source("leaf::v()")),
            |before, after| {
                assert_eq!(
                    (
                        before.strip_prefix("ordinary\n").unwrap_or(before),
                        after.strip_prefix("ordinary\n").unwrap_or(after)
                    ),
                    ("1\n", "42\n")
                )
            },
            DirtyReason::BodyOnly,
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_invalidates_renumbered_closure_definitions() {
    let source = |insert| {
        format!(
            r#"
pub trait Get {{ const VALUE: &'static dyn std::fmt::Debug; }}
pub struct First;
pub struct Second;
pub fn define() {{
    {insert}
    let _ = || {{
        struct X;
        impl std::fmt::Debug for X {{
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {{ f.write_str("first") }}
        }}
        impl Get for First {{ const VALUE: &'static dyn std::fmt::Debug = &X; }}
    }};
    let _ = || {{
        struct X;
        impl std::fmt::Debug for X {{
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {{ f.write_str("second") }}
        }}
        impl Get for Second {{ const VALUE: &'static dyn std::fmt::Debug = &X; }}
    }};
}}
"#
        )
    };
    let fixture = CargoOracle::new(
        "closure-definitions",
        &source(""),
        "pub fn run() -> &'static dyn std::fmt::Debug { <upstream::Second as upstream::Get>::VALUE }",
    );
    fixture.compare(
        || fixture.write("upstream/src/lib.rs", &source("let _ = || ();")),
        |before, after| assert_eq!((before, after), ("second\n", "second\n")),
        DirtyReason::InterfaceChanged,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_tracks_source_read_in_block_module() {
    let source = |value| {
        format!(
            r#"
pub struct T;
pub fn define() {{ #[path = "inner.rs"] mod inner; }}
pub fn ordinary() -> u32 {{ {value} }}
"#
        )
    };
    let fixture = CargoOracle::new(
        "block-module",
        &source(1),
        "pub fn run() -> &'static str { upstream::T::TEXT }",
    );
    fixture.write(
        "upstream/src/inner.rs",
        r#"impl crate::T { pub const TEXT: &str = include_str!("lib.rs"); }"#,
    );
    fixture.edit_source(&source(2));
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_retains_raw_and_conditional_inline_bodies() {
    for (case, attr) in [
        ("raw-inline", "#[r#inline]"),
        (
            "raw-cfg-inline",
            r##"#[cfg_attr(target_os = r"linux", inline)]"##,
        ),
    ] {
        let source = |value| format!("{attr} pub fn value() -> u32 {{ {value} }}");
        let fixture = CargoOracle::new(
            case,
            &source(1),
            "pub fn run() -> u32 { upstream::value() }",
        );
        fixture.edit_source(&source(2));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_preserves_inherited_rust_version_spelling() {
    let fixture = CargoOracle::new(
        "rust-version",
        r#"pub const VERSION: &str = env!("CARGO_PKG_RUST_VERSION");"#,
        "pub fn run() -> &'static str { upstream::VERSION }",
    );
    fixture.write(
        "upstream/Cargo.toml",
        "[package]\nname = \"upstream\"\nversion = \"0.1.0\"\nedition = \"2021\"\nrust-version.workspace = true",
    );
    let workspace = |version| {
        format!(
        "[workspace]\nresolver = \"2\"\nmembers = [\"upstream\", \"mid\", \"app\"]\n[workspace.package]\nrust-version = \"{version}\""
    )
    };
    fixture.write("Cargo.toml", &workspace("1.70"));
    fixture.compare(
        || fixture.write("Cargo.toml", &workspace("1.71.0")),
        |before, after| assert_eq!((before, after), ("\"1.70\"\n", "\"1.71.0\"\n")),
        DirtyReason::InterfaceChanged,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn llvm_handoff_relinks_with_literal_data_in_dependency_and_crate() {
    let source = |value| {
        format!(
            r#"
pub const DATA: &str = include_str!("data/input.txt");
pub fn value() -> u32 {{ println!("{{}}", DATA); {value} }}
"#
        )
    };
    let fixture = CargoOracle::new(
        "literal-data",
        &source(1),
        "pub fn run() -> u32 { upstream::value() }",
    );
    fixture.write(
        "upstream/Cargo.toml",
        "[package]\nname = \"upstream\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nreader = { path = \"../reader\" }",
    );
    fixture.write("upstream/src/data/input.txt", "data");
    fixture.write(
        "reader/Cargo.toml",
        "[package]\nname = \"reader\"\nversion = \"0.1.0\"\nedition = \"2021\"",
    );
    fixture.write(
        "reader/src/lib.rs",
        r#"#![doc = include_str!("../README.md")]"#,
    );
    fixture.write("reader/README.md", "documentation");
    fixture.compare(
        || fixture.write("upstream/src/lib.rs", &source(2)),
        |before, after| assert_eq!((before, after), ("data\n1\n", "data\n2\n")),
        DirtyReason::BodyOnly,
    );
    fixture.compare(
        || fixture.write("upstream/src/data/input.txt", "changed"),
        |before, after| assert_eq!((before, after), ("data\n2\n", "changed\n2\n")),
        DirtyReason::InterfaceChanged,
    );
}
