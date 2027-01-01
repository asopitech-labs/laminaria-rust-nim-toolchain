//! Ordered build-script link inputs for the single Linux ELF link.
use super::*;

// Serialized paths stay relative to the immutable generated tree. A NUL can
// mark an output reference because the protocol rejects NUL in directives.
const OUT: &str = "\0";
const SYSTEM: &[&str] = &["/usr/lib/x86_64-linux-gnu", "/lib/x86_64-linux-gnu"];

pub(super) fn normalize(value: &str, out: &Path) -> String {
    value.replace(out.to_string_lossy().as_ref(), OUT)
}

pub(super) fn expand(value: &str, out: &Path) -> String {
    value.replace(OUT, out.to_string_lossy().as_ref())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(in crate::llvm_handoff) struct Directive {
    pub(super) name: String,
    pub(super) value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) excluded: Option<String>,
}

impl Directive {
    pub(super) fn inactive_reason(&self, target: &str) -> Option<&'static str> {
        if self.value.split_once('=').is_some_and(|(kind, _)| {
            matches!(kind.split(':').next(), Some("framework" | "raw-dylib"))
        }) {
            return Some("framework and raw-dylib require Mach-O or Windows");
        }
        if self.value.starts_with("/ignore:")
            || self.value.ends_with(".lib")
            || self.value.ends_with(".dll")
        {
            return Some("MSVC linker input requires Windows");
        }
        if self.value.starts_with("-Wl,--export=") {
            return Some("Wasm export directive is outside the ELF link");
        }
        if self.name == "rustc-link-search"
            && (self.value.starts_with("dependency=") || self.value.starts_with("crate="))
        {
            return Some("Rust artifact search paths do not supply native ELF inputs");
        }
        if target != "x86_64-unknown-linux-gnu" {
            return Some("build-script native linking currently selects Linux x86-64 GNU ELF");
        }
        None
    }

    fn applies(&self, binary: Option<&str>) -> bool {
        match self.name.as_str() {
            "rustc-link-arg" | "rustc-link-arg-bins" => binary.is_some(),
            "rustc-link-arg-bin" => self
                .value
                .split_once('=')
                .is_some_and(|(name, _)| binary == Some(name)),
            "rustc-link-arg-tests"
            | "rustc-link-arg-examples"
            | "rustc-link-arg-benches"
            | "rustc-link-arg-cdylib"
            | "rustc-cdylib-link-arg" => false,
            _ => true,
        }
    }
}

pub(in crate::llvm_handoff) struct Owner {
    pub(super) package: PathBuf,
    pub(super) tree: PathBuf,
    pub(super) binary: Option<String>,
    pub(super) directives: Vec<Directive>,
}

impl NativeLinkInputs {
    pub(in crate::llvm_handoff) fn from_libraries(libraries: &[PathBuf]) -> io::Result<Self> {
        use std::io::{Read, Seek};
        let mut inputs = Self::default();
        for library in libraries {
            let path = library.canonicalize()?;
            let mut file = fs::File::open(&path)?;
            let mut header = [0; 20];
            let size = file.read(&mut header)?;
            if &header[..8] == b"!<arch>\n" {
                // Keep LLD's integrated LTO out of the opaque native-input
                // path. Only headers are read to classify archive members.
                file.rewind()?;
                validate_native_archive(&mut file, &path)?;
            } else if !elf_header(&header[..size]) || header[16..18] != [3, 0] {
                return Err(llvm_invalid(format!(
                    "expected a native x86-64 shared library or archive: {}",
                    path.display()
                )));
            }
            file.rewind()?;
            inputs.record_file(path, file, &[])?;
        }
        Ok(inputs)
    }

    pub(in crate::llvm_handoff) fn resolve(owners: &[Owner]) -> io::Result<Self> {
        let mut active = Vec::with_capacity(owners.len());
        let mut search = Vec::new();
        for owner in owners {
            let mut ordered = Vec::new();
            for directive in &owner.directives {
                if directive.excluded.is_some() || !directive.applies(owner.binary.as_deref()) {
                    continue;
                }
                if directive.name == "rustc-link-search" {
                    let path = directive.value.split_once('=').map_or(
                        Ok(directive.value.as_str()),
                        |(kind, value)| match kind {
                            "native" | "all" => Ok(value),
                            _ => Err(llvm_invalid(format!("unknown link search kind '{kind}'"))),
                        },
                    )?;
                    let path = owner.path(path)?;
                    if !path.is_dir() {
                        return Err(llvm_invalid(format!(
                            "native link search path is not a directory: {}",
                            path.display()
                        )));
                    }
                    if !search.iter().any(|(existing, _)| *existing == path) {
                        search.push((path, Some(owner)));
                    }
                } else {
                    ordered.push(directive);
                }
            }
            active.push((owner, ordered));
        }
        search.extend(SYSTEM.iter().map(|path| (PathBuf::from(path), None)));
        let mut inputs = Self::default();
        // Consumers precede providers for archive order. Each script retains
        // its stdout order, including repeated flags and libraries.
        for (owner, directives) in active.into_iter().rev() {
            for directive in directives {
                let value = directive.value.as_str();
                match directive.name.as_str() {
                    "rustc-link-lib" => inputs.library(value, &search)?,
                    "rustc-link-arg-bin" => {
                        inputs.argument(value.split_once('=').unwrap().1, owner, &search)?
                    }
                    "rustc-link-arg" | "rustc-link-arg-bins" => {
                        inputs.argument(value, owner, &search)?
                    }
                    _ => {
                        return Err(llvm_invalid(format!(
                            "unsupported linker instruction '{}'",
                            directive.name
                        )))
                    }
                }
            }
        }
        Ok(inputs)
    }

    fn library(&mut self, value: &str, search: &[(PathBuf, Option<&Owner>)]) -> io::Result<()> {
        let (kind, name) = value.split_once('=').unwrap_or(("", value));
        let (kind, modifiers) = kind.split_once(':').unwrap_or((kind, ""));
        let mut whole = false;
        let mut verbatim = false;
        for modifier in modifiers.split(',').filter(|modifier| !modifier.is_empty()) {
            match modifier {
                "+whole-archive" if kind == "static" => whole = true,
                "+verbatim" => verbatim = true,
                "+bundle" | "-bundle" | "-whole-archive" | "-verbatim" => (),
                _ => {
                    return Err(llvm_invalid(format!(
                        "unsupported native library modifier '{modifier}'"
                    )))
                }
            }
        }
        if !matches!(kind, "" | "static" | "dylib") || !simple_name(name) {
            return Err(llvm_invalid(format!("invalid native library '{value}'")));
        }
        let names = if verbatim {
            vec![name.to_owned()]
        } else {
            match kind {
                "static" => vec![format!("lib{name}.a")],
                "dylib" => vec![format!("lib{name}.so")],
                _ => vec![format!("lib{name}.so"), format!("lib{name}.a")],
            }
        };
        for (directory, owner) in search {
            for filename in &names {
                let mut path = directory.join(filename);
                // GNU libc's development .so files may be linker scripts.
                // Bind the corresponding dynamic object by its installed SONAME.
                if owner.is_none() && filename.ends_with(".so") {
                    let soname = match name {
                        "c" | "m" => Some(6),
                        "pthread" => Some(0),
                        "dl" => Some(2),
                        "rt" => Some(1),
                        _ => None,
                    };
                    if let Some(soname) = soname {
                        let candidate = directory.join(format!("{filename}.{soname}"));
                        if candidate.is_file() {
                            path = candidate;
                        }
                    }
                }
                if path.is_file() {
                    let path = match owner {
                        Some(owner) => owner.path(
                            path.to_str()
                                .ok_or_else(|| llvm_invalid("non-UTF-8 library path"))?,
                        )?,
                        None => path.canonicalize()?,
                    };
                    if whole {
                        self.args.push("--whole-archive".into());
                    }
                    self.file(path)?;
                    if whole {
                        self.args.push("--no-whole-archive".into());
                    }
                    return Ok(());
                }
            }
        }
        Err(llvm_invalid(format!(
            "native library '{value}' was not found in the selected link search paths"
        )))
    }

    fn argument(
        &mut self,
        value: &str,
        owner: &Owner,
        search: &[(PathBuf, Option<&Owner>)],
    ) -> io::Result<()> {
        let value = expand(value, &owner.tree);
        let mut parts = value
            .strip_prefix("-Wl,")
            .map_or_else(|| vec![value.as_str()], |args| args.split(',').collect())
            .into_iter();
        while let Some(flag) = parts.next() {
            match flag {
                "-pthread" => self.library("pthread", search)?,
                "-rpath" | "--rpath" | "--exclude-libs" | "--undefined" | "-u" => {
                    let argument = parts
                        .next()
                        .ok_or_else(|| llvm_invalid(format!("missing operand for '{flag}'")))?;
                    if argument.is_empty() || argument.starts_with('@') {
                        return Err(llvm_invalid(format!("invalid operand for '{flag}'")));
                    }
                    let flag = if flag == "-u" { "--undefined" } else { flag };
                    self.args.push(format!("{flag}={argument}"));
                }
                "--as-needed" | "--no-as-needed" | "--start-group" | "--end-group"
                | "--gc-sections" | "--no-gc-sections" | "--export-dynamic" | "--strip-debug"
                | "--whole-archive" | "--no-whole-archive" => self.args.push(flag.into()),
                flag if ["-rpath=", "--rpath=", "--exclude-libs=", "--undefined="]
                    .iter()
                    .any(|prefix| flag.starts_with(prefix)) =>
                {
                    self.args.push(flag.into())
                }
                file if file.ends_with(".o") || file.ends_with(".a") => {
                    self.file(owner.path(file)?)?
                }
                _ => {
                    return Err(llvm_invalid(format!(
                        "link argument '{flag}' has no Linux ELF projection"
                    )))
                }
            }
        }
        Ok(())
    }

    fn file(&mut self, path: PathBuf) -> io::Result<()> {
        use std::io::Read as _;
        let mut file = fs::File::open(&path)?;
        let mut header = [0; 20];
        let size = file.read(&mut header)?;
        if !elf_header(&header[..size]) && !header.starts_with(b"!<arch>\n") {
            return Err(llvm_invalid(format!(
                "native link input is not a Linux x86-64 ELF object or self-contained archive: {}",
                path.display()
            )));
        }
        self.record_file(path, file, &header[..size])
    }

    fn record_file(&mut self, path: PathBuf, mut file: fs::File, prefix: &[u8]) -> io::Result<()> {
        let mut digest = Sha256::new();
        digest.update(prefix);
        io::copy(&mut file, &mut digest)?;
        self.args.push(
            path.to_str()
                .ok_or_else(|| llvm_invalid("non-UTF-8 native link input"))?
                .into(),
        );
        self.files.push((path, digest.finalize().into()));
        Ok(())
    }
}

fn elf_header(header: &[u8]) -> bool {
    header.len() >= 20 && header.starts_with(b"\x7fELF\x02\x01") && header[18..20] == [62, 0]
}

fn validate_native_archive(file: &mut fs::File, path: &Path) -> io::Result<()> {
    use object::read::{archive::ArchiveFile, ReadCache, ReadRef};
    let failed = || {
        llvm_invalid(format!(
            "expected native x86-64 relocatable archive members: {}",
            path.display()
        ))
    };
    let data = ReadCache::new(file);
    let archive = ArchiveFile::parse(&data).map_err(|_| failed())?;
    for member in archive.members() {
        let (offset, size) = member.map_err(|_| failed())?.file_range();
        let header = data
            .read_bytes_at(offset, size.min(20))
            .map_err(|_| failed())?;
        if !elf_header(header) || header[16..18] != [1, 0] {
            return Err(failed());
        }
    }
    Ok(())
}

impl Owner {
    fn path(&self, value: &str) -> io::Result<PathBuf> {
        let path = self.package.join(expand(value, &self.tree));
        let path = path.canonicalize().map_err(|error| {
            llvm_invalid(format!(
                "cannot resolve native link path {}: {error}",
                path.display()
            ))
        })?;
        if path.starts_with(&self.tree)
            || path.starts_with(&self.package)
            || SYSTEM.iter().any(|directory| path.starts_with(directory))
        {
            Ok(path)
        } else {
            Err(llvm_invalid(format!(
                "native link path is outside the package, OUT_DIR and system roots: {}",
                path.display()
            )))
        }
    }
}

fn simple_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        && !name.starts_with('.')
}
