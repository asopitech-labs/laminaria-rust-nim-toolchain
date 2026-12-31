//! The bounded compiler-query protocol used by the Rust host runtime.
//! Command execution stays within this protocol; it has no native spawn path.

use crate::cfg_predicate::{RustTarget, BUILD_SCRIPT_RUST_RELEASE};

pub const PROGRAM: &str = "/laminaria/compiler-query";
pub const TARGET_ENV: &str = "LAMINARIA_QUERY_TARGET";
pub const ENABLE_ENV: &str = "LAMINARIA_QUERY_ENABLED";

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
    let (major, minor, patch) = BUILD_SCRIPT_RUST_RELEASE;
    let release = format!("{major}.{minor}.{patch}");
    let short = format!("rustc {release} (LAMINARIA)\n");
    let verbose = format!("{short}binary: laminaria\ncommit-hash: unknown\ncommit-date: unknown\nhost: {target}\nrelease: {release}\n");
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cfg_predicate::CfgPredicate, rust_frontend::RustConfiguration};
    use std::collections::BTreeMap;

    #[test]
    fn step28c_compiler_query_matches_the_frontend_cfg_and_build_script_thresholds() {
        let target = "x86_64-unknown-linux-gnu";
        let wire: BTreeMap<_, _> = environment(target).into_iter().collect();
        let short = wire[SHORT].split_ascii_whitespace().nth(1).unwrap();
        let (major, minor, _) = BUILD_SCRIPT_RUST_RELEASE;
        assert_eq!(major, 1);
        assert!(
            minor >= 61,
            "Serde must keep the derive and target cfg paths"
        );
        assert!(
            minor < 64,
            "Serde would expose an unchecked core::ffi::CStr path"
        );
        assert!(wire[VERBOSE].contains(&format!("release: {short}\n")));
        for cfg in wire[CFG].lines() {
            CfgPredicate::parse(cfg).unwrap();
            assert!(
                RustConfiguration::matches_target_cfg(target, cfg).unwrap(),
                "{cfg}"
            );
        }
        for (cfg, expected) in [
            ("target_has_atomic = \"64\"", true),
            ("target_has_atomic = \"128\"", false),
            ("target_feature = \"avx\"", false),
            ("windows", false),
        ] {
            assert_eq!(
                wire[CFG]
                    .lines()
                    .any(|line| line == cfg.replace(" = ", "=")),
                expected
            );
            assert_eq!(
                RustConfiguration::matches_target_cfg(target, cfg).unwrap(),
                expected
            );
        }
    }
}
