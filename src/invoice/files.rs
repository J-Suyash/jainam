//! Bounded private-file primitives for the headless invoice stores.
//!
//! Linux/glibc only for now. In particular, never replace an existing pathname
//! with ordinary `rename`: publication requires the kernel's no-replace flag.
//! Private roots protect against other users, not hostile code under this UID.
//! Ancestor/descriptor identity checks detect accidental replacement; this is
//! not a capability sandbox against a malicious same-user namespace mutator.
//! Deployment LOAD-TIME minimum: Linux/glibc >= 2.28 (renameat2 symbol). An older
//! glibc can fail to load the application before supported() runs; that function
//! is not a compatibility guard against the dynamic loader. See platform.rs.

use std::collections::BTreeSet;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{Result, require};

pub(crate) fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Serialization itself is bounded, not merely checked after an allocation.
pub(crate) fn json<T: Serialize>(value: &T, limit: usize) -> Result<Vec<u8>> {
    struct Bounded {
        bytes: Vec<u8>,
        limit: usize,
    }
    impl Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
                return Err(std::io::Error::other("invoice serialization exceeds limit"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut out = Bounded {
        bytes: vec![],
        limit,
    };
    serde_json::to_writer(&mut out, value)
        .map_err(|_| "invoice serialization failed or exceeds limit")?;
    Ok(out.bytes)
}

pub(crate) fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    // Deserializer errors may contain customer/identity/terms text. Never echo.
    serde_json::from_slice(bytes).map_err(|_| "invalid invoice record JSON".into())
}

pub(crate) fn supported() -> Result<()> {
    require(
        cfg!(all(
            target_os = "linux",
            target_env = "gnu",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )),
        "private invoice stores currently require supported Linux/glibc",
    )
}

pub(crate) fn absolute_directory(path: &Path) -> Result<()> {
    supported()?;
    require(path.is_absolute(), "invoice store path must be absolute")?;
    require(path.as_os_str().len() <= 4096, "invoice path exceeds limit")?;
    let mut current = PathBuf::new();
    let mut count = 0;
    for part in path.components() {
        require(
            matches!(part, Component::RootDir | Component::Normal(_)),
            "unsafe invoice path",
        )?;
        count += 1;
        require(count <= 64, "invoice path depth exceeds limit")?;
        current.push(part);
        let meta = fs::symlink_metadata(&current)?;
        require(
            meta.is_dir() && !meta.file_type().is_symlink(),
            "invoice directory contains a link or non-directory",
        )?;
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        {
            use std::os::unix::fs::MetadataExt;
            require(
                (meta.uid() == 0 || meta.uid() == linux::uid())
                    && (meta.mode() & 0o022 == 0 || (meta.uid() == 0 && meta.mode() & 0o1000 != 0)),
                "invoice path has an untrusted writable ancestor",
            )?;
        }
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod linux {
    use std::ffi::{CString, c_char, c_int, c_uint};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    // Linux UAPI/glibc declarations verified against installed fcntl.h,
    // linux/fs.h and stdio.h. No new dependency or PATH-resolved helper.
    unsafe extern "C" {
        fn geteuid() -> c_uint;
        fn renameat2(
            oldfd: c_int,
            old: *const c_char,
            newfd: c_int,
            new: *const c_char,
            flags: c_uint,
        ) -> c_int;
    }

    pub(super) fn uid() -> u32 {
        // SAFETY: geteuid has no arguments, pointers or preconditions.
        unsafe { geteuid() }
    }

    pub(super) fn rename_new(source: &Path, destination: &Path) -> std::io::Result<bool> {
        let old = CString::new(source.as_os_str().as_bytes())?;
        let new = CString::new(destination.as_os_str().as_bytes())?;
        // SAFETY: both NUL-terminated path buffers live through the call;
        // AT_FDCWD=-100 and RENAME_NOREPLACE=1 are the Linux ABI constants.
        let result = unsafe { renameat2(-100, old.as_ptr(), -100, new.as_ptr(), 1) };
        if result == 0 {
            Ok(true)
        } else {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                Ok(false)
            } else {
                // Unsupported filesystem/kernel fails closed. No rename fallback.
                Err(error)
            }
        }
    }
}

pub(crate) fn private_directory(path: &Path) -> Result<()> {
    absolute_directory(path)?;
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path)?;
        require(
            meta.uid() == linux::uid() && meta.mode() & 0o077 == 0,
            "invoice directory must be owned and private",
        )?;
    }
    Ok(())
}

pub(crate) fn create_private_directory(path: &Path) -> Result<()> {
    absolute_directory(path.parent().ok_or("invoice directory has no parent")?)?;
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    private_directory(path)?;
    sync_directory(path.parent().ok_or("invoice directory has no parent")?)
}

pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    absolute_directory(path)?;
    File::open(path)?.sync_all()?;
    Ok(())
}

fn regular(meta: &Metadata, limit: u64, private: bool) -> Result<()> {
    require(
        meta.is_file() && !meta.file_type().is_symlink(),
        "invoice file must be regular",
    )?;
    require(meta.len() <= limit, "invoice file exceeds limit")?;
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        use std::os::unix::fs::MetadataExt;
        require(meta.nlink() == 1, "invoice file must not have hard links")?;
        require(
            if private {
                meta.uid() == linux::uid() && meta.mode() & 0o077 == 0
            } else {
                (meta.uid() == 0 || meta.uid() == linux::uid()) && meta.mode() & 0o022 == 0
            },
            "invoice file ownership or permissions are unsafe",
        )?;
    }
    Ok(())
}

fn same_file(left: &Metadata, right: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        left.dev() == right.dev()
            && left.ino() == right.ino()
            && left.len() == right.len()
            && left.mtime() == right.mtime()
            && left.mtime_nsec() == right.mtime_nsec()
            && left.ctime() == right.ctime()
            && left.ctime_nsec() == right.ctime_nsec()
    }
    #[cfg(not(unix))]
    {
        let _ = (left, right);
        false
    }
}

pub(crate) fn read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    read_impl(path, limit, true)
}

/// Deployment inputs may be world-readable, but never group/world-writable,
/// linked, multiply linked, or under an untrusted writable ancestor.
pub(crate) fn read_deployment(path: &Path, limit: usize) -> Result<Vec<u8>> {
    read_impl(path, limit, false)
}

fn read_impl(path: &Path, limit: usize, private: bool) -> Result<Vec<u8>> {
    let parent = path.parent().ok_or("invoice file has no parent")?;
    if private {
        private_directory(parent)?;
    } else {
        absolute_directory(parent)?;
    }
    let before = fs::symlink_metadata(path)?;
    regular(&before, limit as u64, private)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Linux UAPI: O_NOFOLLOW=00400000, O_NONBLOCK=00004000.
        // The latter avoids blocking if a FIFO is swapped in before open.
        options.custom_flags(0o400000 | 0o4000);
    }
    let mut file = options.open(path)?;
    let opened = file.metadata()?;
    regular(&opened, limit as u64, private)?;
    require(
        same_file(&before, &opened),
        "invoice file changed during open",
    )?;
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    require(bytes.len() <= limit, "invoice file exceeds limit")?;
    let after = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    regular(&after, limit as u64, private)?;
    regular(&named, limit as u64, private)?;
    require(
        same_file(&opened, &after)
            && same_file(&after, &named)
            && after.len() == bytes.len() as u64,
        "invoice file changed during read",
    )?;
    if private {
        private_directory(parent)?;
    } else {
        absolute_directory(parent)?;
    }
    Ok(bytes)
}

pub(crate) fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    private_directory(path.parent().ok_or("invoice file has no parent")?)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    regular(&file.metadata()?, bytes.len() as u64, true)?;
    sync_directory(path.parent().ok_or("invoice file has no parent")?)
}

pub(crate) fn new_output(path: &Path) -> Result<File> {
    private_directory(path.parent().ok_or("invoice output has no parent")?)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}

pub(crate) fn check_file(path: &Path, limit: usize) -> Result<u64> {
    private_directory(path.parent().ok_or("invoice file has no parent")?)?;
    let metadata = fs::symlink_metadata(path)?;
    regular(&metadata, limit as u64, true)?;
    Ok(metadata.len())
}

/// Kernel-atomic no-overwrite publication. A false return means a competing
/// publisher won; callers must verify that existing record, never replace it.
pub(crate) fn publish(source: &Path, destination: &Path) -> Result<bool> {
    private_directory(source.parent().ok_or("invoice source has no parent")?)?;
    private_directory(
        destination
            .parent()
            .ok_or("invoice destination has no parent")?,
    )?;
    let meta = fs::symlink_metadata(source)?;
    require(
        !meta.file_type().is_symlink() && (meta.is_file() || meta.is_dir()),
        "unsafe publication source",
    )?;
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let published = linux::rename_new(source, destination)?;
        if published {
            sync_directory(
                destination
                    .parent()
                    .ok_or("invoice destination has no parent")?,
            )?;
            sync_directory(source.parent().ok_or("invoice source has no parent")?)?;
        }
        Ok(published)
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        Err("no supported no-replace invoice publication primitive".into())
    }
}

pub(crate) fn names(path: &Path, max: usize) -> Result<BTreeSet<String>> {
    private_directory(path)?;
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(path)? {
        require(names.len() < max, "invoice directory entry limit exceeded")?;
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| "non-UTF8 invoice path")?;
        require(
            !name.is_empty()
                && name.len() <= 128
                && Path::new(&name).components().count() == 1
                && matches!(
                    Path::new(&name).components().next(),
                    Some(Component::Normal(_))
                ),
            "unsafe invoice filename",
        )?;
        names.insert(name);
    }
    Ok(names)
}
