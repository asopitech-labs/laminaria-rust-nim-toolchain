use laminaria_ir::ra_frontend::typed::Artifact;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;
use std::process::{Command, Stdio};

pub(super) fn workload(
    shared: usize,
    used: bool,
    retained: bool,
) -> (String, BTreeMap<String, Artifact>) {
    assert!(shared > 0);
    let (params, args, leaf) = if retained {
        ("", "", "getpid()")
    } else if used {
        ("value: i32", "value", "value")
    } else {
        ("", "", "0")
    };
    let mut source = String::new();
    if used || retained {
        source.push_str(
            "unsafe extern \"C\" { safe fn getpid() -> i32; safe fn getppid() -> i32; safe fn putchar(c: i32) -> i32; }\n",
        );
    }
    for i in 1..=shared {
        let left = 2 * i;
        let right = left + 1;
        let body = if right <= shared {
            format!("let _left = shared{left}({args}); shared{right}({args})")
        } else if left <= shared {
            format!("shared{left}({args})")
        } else {
            leaf.into()
        };
        writeln!(source, "fn shared{i}({params}) -> i32 {{ {body} }}").unwrap();
    }
    let mut artifacts = BTreeMap::new();
    for i in 0..32 {
        let body = if retained {
            format!("let _char = putchar({}); shared1()", 65 + i)
        } else if used {
            format!("let _char = putchar({}); shared1(getpid())", 65 + i)
        } else {
            format!("let _value = shared1(); {i}")
        };
        writeln!(source, "fn entry{i}() -> i32 {{ {body} }}").unwrap();
        artifacts.insert(format!("out{i}"), Artifact::Bin(format!("entry::entry{i}")));
    }
    (source, artifacts)
}

pub(super) fn check_output(path: &Path, used: bool, index: usize, edited: bool) {
    let child = Command::new(path).stdout(Stdio::piped()).spawn().unwrap();
    let pid = child.id();
    let output = child.wait_with_output().unwrap();
    if used {
        let expected = if edited { std::process::id() } else { pid };
        assert_eq!(output.status.code(), Some((expected & 255) as i32));
        assert_eq!(output.stdout, [65 + index as u8]);
    } else {
        assert_eq!(output.status.code(), Some(index as i32));
        assert!(output.stdout.is_empty());
    }
}

pub(super) fn edit_leaf(source: &str, shared: usize) -> (usize, String) {
    let mut leaf = 1;
    while 2 * leaf <= shared {
        leaf = (2 * leaf + 1).min(shared);
    }
    let row = format!("fn shared{leaf}() -> i32 {{ getpid() }}");
    assert!(source.contains(&row));
    (
        leaf,
        source.replace(&row, &format!("fn shared{leaf}() -> i32 {{ getppid() }}")),
    )
}
