//! Private platform seam for trusted compiler execution. Public render APIs use
//! only portable paths, durations and byte buffers. Windows needs equivalent
//! ACL/reparse-point/no-replace-file primitives and a bounded Job Object backend;
//! it fails closed today. No Windows support/packaging claim is made here.
//! Linux deployment requires glibc >= 2.28 at LOAD TIME: files.rs imports the
//! renameat2 symbol directly. Older glibc may fail in the dynamic loader before
//! any runtime support check. Release packaging must validate this minimum;
//! do not present supported() as a load-safe guard for older distributions.

use std::path::Path;
use std::process::{Child, Command};

use super::{Result, files, require};

pub(crate) fn supported() -> Result<()> {
    files::supported()
}

pub(crate) fn validate_executable(bytes: &[u8]) -> Result<()> {
    supported()?;
    require(
        bytes.len() >= 64 && bytes[..7] == *b"\x7fELF\x02\x01\x01",
        "Invoice compiler must be a reviewed native 64-bit ELF executable, not a script",
    )?;
    let machine = u16::from_le_bytes([bytes[18], bytes[19]]);
    require(
        (cfg!(target_arch = "x86_64") && machine == 62)
            || (cfg!(target_arch = "aarch64") && machine == 183),
        "Invoice compiler architecture does not match this platform",
    )
}

/// Cleanup only successfully verified private work, never failed evidence or
/// an archive. No links are followed; recursion and entries are hard bounded.
pub(crate) fn remove_work(path: &Path, depth: usize) -> Result<()> {
    require(depth <= 4, "render work cleanup depth exceeded")?;
    files::private_directory(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    for name in files::names(path, 128)? {
        let child = path.join(name);
        let metadata = std::fs::symlink_metadata(&child)?;
        if metadata.is_dir() && !metadata.file_type().is_symlink() {
            remove_work(&child, depth + 1)?;
        } else {
            std::fs::remove_file(&child)?;
        }
    }
    std::fs::remove_dir(path)?;
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) struct ChildLimits {
    pub cpu_seconds: u64,
    pub memory_bytes: u64,
    pub file_bytes: u64,
}

pub(crate) fn seal_file(path: &Path, executable: bool) -> Result<()> {
    supported()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            path,
            std::fs::Permissions::from_mode(if executable { 0o500 } else { 0o400 }),
        )?;
    }
    std::fs::File::open(path)?.sync_all()?;
    Ok(())
}

pub(crate) fn seal_directory(path: &Path) -> Result<()> {
    seal_file(path, true)
}

pub(crate) fn require_sealed(path: &Path, executable: bool) -> Result<()> {
    supported()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = std::fs::symlink_metadata(path)?;
        require(
            !metadata.file_type().is_symlink()
                && metadata.permissions().mode() & 0o7777 == if executable { 0o500 } else { 0o400 },
            "frozen invoice input/archive permissions changed",
        )?;
    }
    Ok(())
}

pub(crate) fn configure(command: &mut Command, limits: ChildLimits) -> Result<()> {
    supported()?;
    #[cfg(all(
        target_os = "linux",
        target_env = "gnu",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        // SAFETY: the hook performs only scalar, async-signal-safe libc calls,
        // reads captured POD limits, and creates last_os_error on failure. No
        // allocation, environment access, formatting, locks or Rust destructors.
        unsafe {
            command.pre_exec(move || linux::limits(limits));
        }
    }
    Ok(())
}

pub(crate) fn terminate_and_reap(child: &mut Child) {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    linux::kill_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod linux {
    use super::ChildLimits;
    use std::ffi::{c_int, c_uint, c_ulong};

    // Linux UAPI asm-generic/resource.h and glibc ABI; isolated here rather
    // than leaking Linux handles/types into the UI or portable render API.
    #[repr(C)]
    struct Rlimit {
        current: c_ulong,
        maximum: c_ulong,
    }
    unsafe extern "C" {
        fn setrlimit(resource: c_uint, limits: *const Rlimit) -> c_int;
        fn umask(mask: c_uint) -> c_uint;
        fn kill(pid: c_int, signal: c_int) -> c_int;
    }
    pub(super) fn limits(limits: ChildLimits) -> std::io::Result<()> {
        for (kind, value) in [
            (0, limits.cpu_seconds),
            (1, limits.file_bytes),
            (4, 0),
            (7, 64),
            (9, limits.memory_bytes),
        ] {
            let limit = Rlimit {
                current: value as c_ulong,
                maximum: value as c_ulong,
            };
            // SAFETY: valid stack pointer and scalar ABI resource identifier.
            if unsafe { setrlimit(kind, &limit) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        // SAFETY: process-local scalar umask, no pointer or allocation.
        unsafe {
            umask(0o077);
        }
        Ok(())
    }
    pub(super) fn kill_group(id: u32) {
        if let Ok(id) = c_int::try_from(id) {
            // SAFETY: the child was spawned into its own group; SIGKILL=9.
            unsafe {
                kill(-id, 9);
            }
        }
    }
}
