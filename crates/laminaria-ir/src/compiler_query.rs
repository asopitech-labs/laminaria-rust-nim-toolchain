//! The bounded compiler-query protocol used by the Rust host runtime.
//! Command execution stays within this protocol; it has no native spawn path.

use crate::cfg_predicate::RustTarget;

pub const PROGRAM: &str = "/laminaria/compiler-query";
pub const TARGET_ENV: &str = "LAMINARIA_QUERY_TARGET";
pub const ENABLE_ENV: &str = "LAMINARIA_QUERY_ENABLED";

// Compatibility level of the version wire format. Actual target capabilities
// come from RustTarget. Unsupported requests never get a success response.
const RELEASE: &str = "1.85.0";

#[derive(Clone, Copy)]
pub struct Query {
    pub args: &'static [&'static str],
    pub env: &'static str,
}

const SHORT: &str = "LAMINARIA_QUERY_VERSION";
const VERBOSE: &str = "LAMINARIA_QUERY_VERBOSE_VERSION";
const CFG: &str = "LAMINARIA_QUERY_CFG";

pub const QUERIES: &[Query] = &[
    Query {
        args: &["--version"],
        env: SHORT,
    },
    Query {
        args: &["-V"],
        env: SHORT,
    },
    Query {
        args: &["-vV"],
        env: VERBOSE,
    },
    Query {
        args: &["-Vv"],
        env: VERBOSE,
    },
    Query {
        args: &["--version", "--verbose"],
        env: VERBOSE,
    },
    Query {
        args: &["--print", "cfg"],
        env: CFG,
    },
    Query {
        args: &["--print=cfg"],
        env: CFG,
    },
    Query {
        args: &["--print", "cfg", "--target", ""],
        env: CFG,
    },
    Query {
        args: &["--target", "", "--print", "cfg"],
        env: CFG,
    },
];

pub fn environment(target: &str) -> [(String, String); 6] {
    let short = format!("rustc {RELEASE} (LAMINARIA)\n");
    let verbose = format!("{short}binary: laminaria\ncommit-hash: unknown\ncommit-date: unknown\nhost: {target}\nrelease: {RELEASE}\n");
    let mut cfg = String::new();
    use std::fmt::Write as _;
    for (key, values) in RustTarget::for_target(target).cfg_environment() {
        let name = key.trim_start_matches("CARGO_CFG_").to_ascii_lowercase();
        match name.as_str() {
            "unix" | "windows" => writeln!(cfg, "{name}").unwrap(),
            "target_feature" | "target_has_atomic" if values.is_empty() => {}
            _ => {
                for value in values.split(',') {
                    writeln!(cfg, "{name}=\"{value}\"").unwrap();
                }
            }
        }
    }
    [
        ("RUSTC".into(), PROGRAM.into()),
        (TARGET_ENV.into(), target.into()),
        (ENABLE_ENV.into(), "1".into()),
        (SHORT.into(), short),
        (VERBOSE.into(), verbose),
        (CFG.into(), cfg),
    ]
}
