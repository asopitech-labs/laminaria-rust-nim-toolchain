use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

use super::{invalid, OwnedCrate};
use crate::rust_frontend::RustConfiguration;

pub const RUST_SOURCE_DIGEST: &str =
    "5c846ebcebcc7e2e0777a4cdaa12051691593f16a7e94edbae5e6241cc62d98c";
pub const SERDE_SOURCE_DIGEST: &str =
    "41d385c7d4ca58e59fc732af25c3983b67ac852c1a25000afe1175de458b67ad";

pub const CORE: &str = "core@1.98.1";
pub const ALLOC: &str = "alloc@1.98.1";
pub const STD: &str = "std@1.98.1";
pub const SERDE: &str = "serde_core@1.0.228";

/// Read the original release archives in a caller-owned, empty work directory.
/// tar only receives bytes already verified against the pins. The resulting
/// source snapshot owns its text and never rereads the extraction directory.
pub fn load(
    directory: &Path,
    scratch: &Path,
    target: &str,
    serde_configuration: RustConfiguration,
) -> io::Result<Vec<OwnedCrate>> {
    if fs::read_dir(scratch)?.next().is_some() {
        return Err(invalid("source extraction directory must be empty"));
    }
    unpack(
        directory,
        scratch,
        "rust-src-1.98.1.tar.xz",
        RUST_SOURCE_DIGEST,
        "-xJf",
    )?;
    unpack(
        directory,
        scratch,
        "serde_core-1.0.228.crate",
        SERDE_SOURCE_DIGEST,
        "-xzf",
    )?;
    let library = scratch.join("rust-src-1.98.1/rust-src/lib/rustlib/src/rust/library");
    let mut crates = Vec::new();
    for (name, key, deps, trees) in [
        (
            "core",
            CORE,
            &[][..],
            &["core", "portable-simd", "stdarch"][..],
        ),
        ("alloc", ALLOC, &[("core", CORE)][..], &["alloc"][..]),
        (
            "std",
            STD,
            &[("core", CORE), ("alloc", ALLOC)][..],
            &["std", "backtrace"][..],
        ),
    ] {
        let mut files = BTreeMap::new();
        for tree in trees {
            read_sources(&library, tree, &mut files)?;
        }
        let mut configuration = RustConfiguration::for_target(target);
        configuration.edition = "2024".into();
        configuration.custom_cfg.push("panic=\"unwind\"".into());
        if name == "std" {
            configuration.custom_cfg.push("backtrace_in_libstd".into());
        }
        crates.push(OwnedCrate {
            key: key.into(),
            name: name.into(),
            root: format!("{name}/src/lib.rs"),
            files,
            dependencies: deps.iter().map(|&(a, k)| (a.into(), k.into())).collect(),
            configuration,
            sysroot: true,
            source_digest: Some(RUST_SOURCE_DIGEST),
        });
    }
    let mut files = BTreeMap::new();
    read_sources(&scratch.join("serde_core-1.0.228"), "src", &mut files)?;
    crates.push(OwnedCrate {
        key: SERDE.into(),
        name: "serde_core".into(),
        root: "src/lib.rs".into(),
        files,
        dependencies: [("core", CORE), ("alloc", ALLOC), ("std", STD)]
            .into_iter()
            .map(|(a, k)| (a.into(), k.into()))
            .collect(),
        configuration: serde_configuration,
        sysroot: false,
        source_digest: Some(SERDE_SOURCE_DIGEST),
    });
    Ok(crates)
}

fn unpack(
    directory: &Path,
    scratch: &Path,
    name: &str,
    expected: &str,
    compression: &str,
) -> io::Result<()> {
    let bytes = fs::read(directory.join(name))?;
    if format!("{:x}", Sha256::digest(&bytes)) != expected {
        return Err(invalid(format!("source archive digest mismatch: {name}")));
    }
    let mut child = Command::new("tar")
        .args([compression, "-", "--no-same-owner", "--no-same-permissions"])
        .current_dir(scratch)
        .stdin(Stdio::piped())
        .spawn()?;
    let result = child.stdin.take().unwrap().write_all(&bytes);
    let status = child.wait()?;
    result?;
    if !status.success() {
        return Err(invalid(format!("source archive extraction failed: {name}")));
    }
    Ok(())
}

fn read_sources(
    root: &Path,
    relative: &str,
    files: &mut BTreeMap<String, String>,
) -> io::Result<()> {
    for entry in fs::read_dir(root.join(relative))? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| invalid("non-UTF8 source path"))?;
        let path = if relative.is_empty() {
            name.to_owned()
        } else {
            format!("{relative}/{name}")
        };
        let kind = entry.file_type()?;
        if kind.is_dir() {
            read_sources(root, &path, files)?;
        } else if kind.is_file() && path.ends_with(".rs") {
            files.insert(path, fs::read_to_string(entry.path())?);
        }
    }
    Ok(())
}

/// Import the effect of an already executed host action. Only its read-only
/// output view and declared configuration enter the target source snapshot.
pub fn apply_build_effect(
    source: &mut OwnedCrate,
    configuration: RustConfiguration,
) -> io::Result<()> {
    let output = configuration
        .environment
        .get("OUT_DIR")
        .ok_or_else(|| invalid("build effect did not supply OUT_DIR"))?;
    let mut generated = BTreeMap::new();
    read_sources(Path::new(output), "", &mut generated)?;
    source.files.retain(|path, _| !path.starts_with("$out/"));
    source.files.extend(
        generated
            .into_iter()
            .map(|(path, text)| (format!("$out/{path}"), text)),
    );
    source.configuration = configuration;
    Ok(())
}
