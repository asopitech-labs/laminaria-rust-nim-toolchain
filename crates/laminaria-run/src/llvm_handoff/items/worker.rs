use super::*;
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) const SOURCE: &str = include_str!("llvm_worker.c");
const PROGRAM: &str = "llvm-worker";

pub(super) fn llvm_library(bin: &Path) -> io::Result<PathBuf> {
    let output = Command::new("/usr/bin/ldd").arg(bin.join("llc")).output()?;
    if output.status.success() {
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if let Some((library, path)) = line.trim().split_once(" => ") {
                if library.starts_with("libLLVM-14.so") {
                    if let Some((path, _)) = path.rsplit_once(" (") {
                        return Path::new(path).canonicalize();
                    }
                }
            }
        }
    }
    Err(invalid(
        "the item worker requires the shared LLVM 14 library used by llc",
    ))
}

pub(super) fn build(
    backend: &LlvmIrBackend,
    lib: &Path,
    runtime: &LinuxRuntime,
) -> io::Result<(Scratch, GeneratedFiles)> {
    let scratch = Scratch::new(&backend.scratch)?;
    let object = scratch.0.join("worker.o");
    let mut child = Command::new(backend.llvm_bin.join("clang"))
        .args([
            "-std=c11", "-O0", "-Wall", "-Wextra", "-Werror", "-x", "c", "-c", "-", "-o",
        ])
        .arg(&object)
        .stdin(Stdio::piped())
        .spawn()?;
    let written = child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(SOURCE.as_bytes());
    let status = child.wait()?;
    written?;
    if !status.success() {
        return Err(invalid(format!(
            "LLVM worker compilation failed ({status})"
        )));
    }
    let program = scratch.0.join(PROGRAM);
    runtime.link_elf(
        backend,
        std::slice::from_ref(&object),
        &[
            lib.to_str()
                .ok_or_else(|| invalid("LLVM library path"))?
                .to_owned(),
            "-rpath".into(),
            lib.parent()
                .expect("absolute library")
                .display()
                .to_string(),
        ],
        &mut ItemMetrics::default(),
        ElfOutput {
            path: &program,
            soname: None,
            definitions: None,
            strip_static_symbols: false,
        },
    )?;
    let mut files = GeneratedFiles::default();
    files.record(fs::metadata(&object)?);
    files.record(fs::metadata(&program)?);
    fs::remove_file(object)?;
    Ok((scratch, files))
}

pub(super) struct Worker {
    child: Child,
    input: Option<ChildStdin>,
    output: Option<ChildStdout>,
}

impl Worker {
    pub(super) fn start(
        scratch: &Scratch,
        profile: TypedCodegenProfile,
        launches: &AtomicU64,
    ) -> io::Result<Self> {
        Self::start_mode(scratch, profile, launches, None)
    }

    pub(super) fn start_summary(scratch: &Scratch, launches: &AtomicU64) -> io::Result<Self> {
        Self::start_mode(
            scratch,
            TypedCodegenProfile::Optimized,
            launches,
            Some("summary"),
        )
    }

    fn start_mode(
        scratch: &Scratch,
        profile: TypedCodegenProfile,
        launches: &AtomicU64,
        mode: Option<&str>,
    ) -> io::Result<Self> {
        let mut child = Command::new(scratch.0.join(PROGRAM))
            .arg(TARGET)
            .arg(profile.worker_arg())
            .args(mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        launches.fetch_add(1, Ordering::Relaxed);
        Ok(Self {
            input: child.stdin.take(),
            output: child.stdout.take(),
            child,
        })
    }

    /// A normal LLVM rejection is a reply, leaving the worker reusable.
    /// A broken pipe discards this worker so the next independent job can run.
    pub(super) fn emit(&mut self, ir: &str) -> io::Result<io::Result<Vec<u8>>> {
        self.request(ir, 0)
    }

    pub(super) fn summarize(&mut self, ir: &str) -> io::Result<Vec<u8>> {
        self.request(ir, 2)?
    }

    fn request(&mut self, ir: &str, expected: u8) -> io::Result<io::Result<Vec<u8>>> {
        let input = self.input.as_mut().expect("live worker");
        input.write_all(&(ir.len() as u64).to_le_bytes())?;
        input.write_all(ir.as_bytes())?;
        let mut header = [0; 9];
        let output = self.output.as_mut().expect("live worker");
        output.read_exact(&mut header)?;
        let length = u64::from_le_bytes(header[1..].try_into().unwrap());
        let length = usize::try_from(length).map_err(|_| invalid("invalid worker reply length"))?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(length)
            .map_err(|error| invalid(error.to_string()))?;
        bytes.resize(length, 0);
        output.read_exact(&mut bytes)?;
        match header[0] {
            1 => Ok(Err(invalid(String::from_utf8_lossy(&bytes)))),
            tag if tag == expected && (tag == 2 || bytes.starts_with(b"\x7fELF")) => Ok(Ok(bytes)),
            _ => Err(invalid("invalid LLVM worker reply")),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        drop(self.input.take());
        drop(self.output.take());
        let _ = self.child.wait();
    }
}
