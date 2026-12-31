//! Linux host scripts need only an isolated package view, their output tree
//! and the language runtime. Deny other file access and process/network APIs.

use std::collections::BTreeSet;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const EXECUTE: u64 = 1 << 0;
const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
const REMOVE: u64 = (1 << 4) | (1 << 5);
const MAKE_DIR: u64 = 1 << 7;
const MAKE_REG: u64 = 1 << 8;
const REFER: u64 = 1 << 13;
const TRUNCATE: u64 = 1 << 14;
const ALL_ABI_3: u64 = (1 << 15) - 1;

#[repr(C, packed)]
struct PathRule {
    allowed: u64,
    parent: libc::c_int,
}

fn syscall_ok(value: libc::c_long) -> io::Result<libc::c_long> {
    if value < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(value)
    }
}

fn allow(rules: &File, path: &Path, allowed: u64) -> io::Result<()> {
    let dir = File::options()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(path)?;
    let attr = PathRule {
        allowed,
        parent: dir.as_raw_fd(),
    };
    // LANDLOCK_RULE_PATH_BENEATH. The kernel copies the rule and pins the inode.
    syscall_ok(unsafe {
        libc::syscall(libc::SYS_landlock_add_rule, rules.as_raw_fd(), 1, &attr, 0)
    })?;
    Ok(())
}

pub(super) fn command(
    executable: &Path,
    package: &Path,
    output: &Path,
    llvm_bin: &Path,
    dependency_outputs: &BTreeSet<PathBuf>,
) -> io::Result<Command> {
    let (arch, loader) = match std::env::consts::ARCH {
        "x86_64" => (0xc000_003e, "/lib64/ld-linux-x86-64.so.2"),
        "aarch64" => (0xc000_00b7, "/lib/ld-linux-aarch64.so.1"),
        _ => return Err(unsupported()),
    };
    // LANDLOCK_CREATE_RULESET_VERSION and ABI 3 (truncate restriction).
    let abi = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, 0, 0, 1) };
    if abi < 3 {
        return Err(unsupported());
    }
    let fd = syscall_ok(unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &ALL_ABI_3,
            std::mem::size_of::<u64>(),
            0,
        )
    })?;
    // The descriptor is owned by the parent and closes on exec.
    let rules = unsafe { File::from_raw_fd(fd as libc::c_int) };
    allow(&rules, package, READ_FILE | READ_DIR)?;
    for tree in dependency_outputs {
        allow(&rules, tree, READ_FILE | READ_DIR)?;
    }
    allow(
        &rules,
        output,
        READ_FILE | READ_DIR | WRITE_FILE | REMOVE | MAKE_DIR | MAKE_REG | REFER | TRUNCATE,
    )?;
    for program in [executable, Path::new(loader)] {
        allow(&rules, program, EXECUTE | READ_FILE)?;
    }
    for lib in ["libc.so.6", "libgcc_s.so.1"] {
        let path = runtime_library(llvm_bin, lib)?;
        allow(&rules, &path, READ_FILE)?;
    }

    let mut command = Command::new(executable);
    command.current_dir(package).env_clear();
    let filter = filter(arch);
    // The pre-exec hook uses only pre-opened descriptors and raw syscalls.
    unsafe {
        command.pre_exec(move || {
            // Preserve Command's child-error pipe until exec, without exposing
            // ambient descriptors to the script.
            syscall_ok(libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ))?;
            syscall_ok(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0).into())?;
            syscall_ok(libc::syscall(
                libc::SYS_landlock_restrict_self,
                rules.as_raw_fd(),
                0,
            ))?;
            let program = libc::sock_fprog {
                len: filter.len() as u16,
                filter: filter.as_ptr().cast_mut(),
            };
            syscall_ok(
                libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &program).into(),
            )?;
            Ok(())
        });
    }
    Ok(command)
}

fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "build script isolation requires Linux x86_64/aarch64 with Landlock ABI 3 or later",
    )
}

fn runtime_library(llvm_bin: &Path, name: &str) -> io::Result<PathBuf> {
    let output = Command::new(llvm_bin.join("clang"))
        .arg(format!("--print-file-name={name}"))
        .output()?;
    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    if output.status.success() && path.is_absolute() {
        path.canonicalize()
    } else {
        Err(io::Error::other(format!(
            "cannot locate host runtime {name}"
        )))
    }
}

fn filter(arch: u32) -> Vec<libc::sock_filter> {
    fn instruction(code: u16, k: u32, jf: u8) -> libc::sock_filter {
        libc::sock_filter { code, jt: 0, jf, k }
    }

    // struct seccomp_data begins with nr, arch. Match native syscall numbers
    // exactly, including on x86 kernels that also accept x32 or compat calls.
    let load_word = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
    let equal = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
    let ret = (libc::BPF_RET | libc::BPF_K) as u16;
    let deny = instruction(ret, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32, 0);
    let mut instructions = vec![
        instruction(load_word, 4, 0),
        libc::sock_filter {
            code: equal,
            jt: 1,
            jf: 0,
            k: arch,
        },
        deny,
        instruction(load_word, 0, 0),
    ];
    // Compiler queries are answered inside the generated script process.
    // They require no child setup or ambient kernel identity, time or entropy
    // calls. Keep clone/fork, uname, getpid, clock_gettime and getrandom out
    // of the syscall table until a supported host operation needs one.
    let permitted = [
        libc::SYS_execve,
        libc::SYS_exit,
        libc::SYS_exit_group,
        libc::SYS_read,
        libc::SYS_write,
        libc::SYS_writev,
        libc::SYS_pread64,
        libc::SYS_close,
        libc::SYS_openat,
        libc::SYS_lseek,
        libc::SYS_fstat,
        libc::SYS_newfstatat,
        libc::SYS_statx,
        libc::SYS_getdents64,
        libc::SYS_readlinkat,
        libc::SYS_getcwd,
        libc::SYS_faccessat,
        libc::SYS_faccessat2,
        libc::SYS_mkdirat,
        libc::SYS_unlinkat,
        libc::SYS_renameat,
        libc::SYS_renameat2,
        libc::SYS_ftruncate,
        libc::SYS_fsync,
        libc::SYS_fdatasync,
        libc::SYS_brk,
        libc::SYS_mmap,
        libc::SYS_munmap,
        libc::SYS_mremap,
        libc::SYS_mprotect,
        libc::SYS_madvise,
        libc::SYS_rt_sigaction,
        libc::SYS_rt_sigprocmask,
        libc::SYS_rt_sigreturn,
        libc::SYS_sigaltstack,
        libc::SYS_futex,
        libc::SYS_set_tid_address,
        libc::SYS_set_robust_list,
        libc::SYS_rseq,
        libc::SYS_prlimit64,
    ];
    #[cfg(target_arch = "x86_64")]
    let legacy = [
        libc::SYS_arch_prctl,
        libc::SYS_access,
        libc::SYS_open,
        libc::SYS_stat,
        libc::SYS_lstat,
        libc::SYS_readlink,
        libc::SYS_mkdir,
        libc::SYS_unlink,
        libc::SYS_rmdir,
        libc::SYS_rename,
    ];
    #[cfg(not(target_arch = "x86_64"))]
    let legacy: [libc::c_long; 0] = [];

    for number in permitted.into_iter().chain(legacy) {
        instructions.push(instruction(equal, number as u32, 1));
        instructions.push(instruction(ret, libc::SECCOMP_RET_ALLOW, 0));
    }
    instructions.push(deny);
    instructions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llvm_handoff::Scratch;
    use std::fs;

    #[test]
    fn step28a_sandbox_denies_socket_and_process_creation() {
        let llvm = Path::new("/usr/lib/llvm-14/bin");
        if !llvm.is_dir() {
            return;
        }
        let scratch = Scratch::new(&std::env::temp_dir()).unwrap();
        let package = scratch.0.join("package");
        let output = scratch.0.join("out");
        let source = scratch.0.join("script.c");
        let executable = scratch.0.join("script");
        fs::create_dir(&package).unwrap();
        fs::create_dir(&output).unwrap();
        fs::write(
            &source,
            r#"
#include <errno.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <unistd.h>
int main(void) {
    if (socket(AF_INET, SOCK_STREAM, 0) != -1 || errno != EPERM) return 1;
    if (socket(AF_UNIX, SOCK_STREAM, 0) != -1 || errno != EPERM) return 2;
    if (fork() != -1 || errno != EPERM) return 3;
    if (syscall(SYS_getpid) != -1 || errno != EPERM) return 4;
    if (syscall(SYS_uname, 0) != -1 || errno != EPERM) return 5;
    if (syscall(SYS_getrandom, 0, 0, 0) != -1 || errno != EPERM) return 6;
    if (syscall(SYS_clock_gettime, 0, 0) != -1 || errno != EPERM) return 7;
    return 0;
}
"#,
        )
        .unwrap();
        assert!(Command::new(llvm.join("clang"))
            .arg("-fuse-ld=lld")
            .arg(&source)
            .arg("-o")
            .arg(&executable)
            .status()
            .unwrap()
            .success());
        let status = command(&executable, &package, &output, llvm, &BTreeSet::new())
            .unwrap()
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
    }
}
