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
    let mut build = |body: &str, value_type: &str, inline: i32, generic: i32| {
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
    let first = build("1", "i32", 0, 0);
    let code = |path: &PathBuf| Command::new(path).status().unwrap().code();
    assert_eq!(code(&first.executable), Some(5));
    assert_eq!(first.rebuilt.len(), 2);
    assert!(first.relinked);
    assert_eq!(fs::read_dir(&cas).unwrap().count(), 3);

    let edited = build("2", "i32", 0, 0);
    assert_eq!(
        edited.rebuilt,
        vec![("producer".into(), DirtyReason::BodyOnly)]
    );
    assert!(edited.relinked);
    assert_eq!(code(&edited.executable), Some(6));
    assert_eq!(fs::read_dir(&cas).unwrap().count(), 5);

    for (signature, inline, generic, exit) in
        [("i64", 0, 0, 6), ("i64", 2, 0, 8), ("i64", 2, 3, 11)]
    {
        let changed = build("2", signature, inline, generic);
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
    let restored = build("1", "i32", 0, 0);
    assert_eq!(restored.executable, first.executable);
    assert_eq!(fs::read_dir(&cas).unwrap().count(), entries);
    let stable = build("1", "i32", 0, 0);
    assert!(stable.rebuilt.is_empty());
    assert!(!stable.relinked);
}
