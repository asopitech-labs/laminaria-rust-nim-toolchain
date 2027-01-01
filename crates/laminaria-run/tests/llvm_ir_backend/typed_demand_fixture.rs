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
    let leaf = last_leaf(1, shared);
    let row = format!("fn shared{leaf}() -> i32 {{ getpid() }}");
    assert!(source.contains(&row));
    (
        leaf,
        source.replace(&row, &format!("fn shared{leaf}() -> i32 {{ getppid() }}")),
    )
}

pub(super) fn last_leaf(mut node: usize, shared: usize) -> usize {
    while 2 * node <= shared {
        node = (2 * node + 1).min(shared);
    }
    node
}

pub(super) fn leaf_value(leaf: usize) -> i32 {
    20 + (leaf % 73) as i32
}

pub(super) fn constant_leaves(mut source: String, shared: usize, effect: &str) -> String {
    for leaf in (shared / 2 + 1)..=shared {
        source = source.replace(
            &format!("fn shared{leaf}() -> i32 {{ getpid() }}"),
            &format!(
                "fn shared{leaf}() -> i32 {{ let _call = {effect}; {} }}",
                leaf_value(leaf)
            ),
        );
    }
    source
}

pub(super) fn region_edit(
    source: &str,
    shared: usize,
    node: usize,
    kind: &str,
) -> (String, i32, String, i32) {
    let (left, right) = (2 * node, 2 * node + 1);
    let row = format!("fn shared{node}() -> i32 {{ let _left = shared{left}(); shared{right}() }}");
    assert!(source.contains(&row));
    let returning_literal = row.replace(
        &format!("shared{right}() }}"),
        &format!("let _right = shared{right}(); 12 }}"),
    );
    let (before, previous, edited, expected) = match kind {
        "body" => (
            source.replace(&row, &returning_literal),
            12,
            source.replace(&row, &returning_literal.replace("; 12 }", "; 14 }")),
            14,
        ),
        "signature" => (
            source.replace(&row, &returning_literal),
            12,
            source
                .replace(
                    &row,
                    &returning_literal
                        .replace("() ->", "(value: i32) ->")
                        .replace("; 12 }", "; value }"),
                )
                .replace(&format!("shared{node}()"), &format!("shared{node}(15)")),
            15,
        ),
        "call-edge" => (
            source.to_owned(),
            leaf_value(last_leaf(1, shared)),
            source.replace(
                &row,
                &row.replace(
                    &format!("shared{right}() }}"),
                    &format!("shared{left}() }}"),
                ),
            ),
            leaf_value(last_leaf(left, shared)),
        ),
        "effect" => (
            source.to_owned(),
            leaf_value(last_leaf(1, shared)),
            source.replace(
                &row,
                &row.replace("{ let _left", "{ let _trace = putchar(88); let _left"),
            ),
            leaf_value(last_leaf(1, shared)),
        ),
        _ => panic!("unknown shared region edit {kind}"),
    };
    (before, previous, edited, expected)
}
