use laminaria_ir::ra_frontend::typed::Artifact;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;
use std::process::{Command, Stdio};

pub(super) fn workload(shared: usize, used: bool) -> (String, BTreeMap<String, Artifact>) {
    assert!(shared > 0);
    let (params, args, leaf) = if used {
        ("value: i32", "value", "value")
    } else {
        ("", "", "0")
    };
    let mut source = String::new();
    if used {
        source.push_str(
            "unsafe extern \"C\" { safe fn getpid() -> i32; safe fn putchar(c: i32) -> i32; }\n",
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
        let body = if used {
            format!("let _char = putchar({}); shared1(getpid())", 65 + i)
        } else {
            format!("let _value = shared1(); {i}")
        };
        writeln!(source, "fn entry{i}() -> i32 {{ {body} }}").unwrap();
        artifacts.insert(format!("out{i}"), Artifact::Bin(format!("entry::entry{i}")));
    }
    (source, artifacts)
}

pub(super) fn check_output(path: &Path, used: bool, index: usize) {
    let child = Command::new(path).stdout(Stdio::piped()).spawn().unwrap();
    let pid = child.id();
    let output = child.wait_with_output().unwrap();
    if used {
        assert_eq!(output.status.code(), Some((pid & 255) as i32));
        assert_eq!(output.stdout, [65 + index as u8]);
    } else {
        assert_eq!(output.status.code(), Some(index as i32));
        assert!(output.stdout.is_empty());
    }
}
