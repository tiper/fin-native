//! Trusted install-scoped storage IO shared by install-wide runners (`huds`, `update`).
//!
//! Files live under a candidate ladder (`plx_base::paths::{hud_candidates,update_check_dirs}`)
//! whose entries may sit inside world-writable directories (`/media/developer/temp` or `/tmp`).
//! Candidates flagged by [`plx_base::paths::install_dir_is_private`] are created owner-only
//! (`0o700`) and verified via `symlink_metadata` (not a symlink, owned by effective uid, no
//! group/world write bits) before any read, write, scan, or unlink. Reads use
//! `O_NOFOLLOW | O_NONBLOCK` and enforce strict byte limits to avoid blocking on swapped FIFOs or
//! memory exhaustion from oversized/modified files.

use std::io::Write;
use std::path::{Path, PathBuf};

/// Failure classes when reading an install-scoped file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadErr {
    Missing,
    TooLarge,
    Failed,
}

fn classify(error: &std::io::Error) -> ReadErr {
    if error.kind() == std::io::ErrorKind::NotFound {
        ReadErr::Missing
    } else {
        ReadErr::Failed
    }
}

/// Whether `root` is trusted for this process according to [`plx_base::paths::install_dir_is_private`].
pub(crate) fn root_is_trusted(root: &Path) -> bool {
    root_trusted_as(root, plx_base::paths::install_dir_is_private(root))
}

/// [`root_is_trusted`] for a root known to be `private` or not. A private root that does not
/// exist yet is trusted (there is nothing of a stranger's to read, and creating it checks it again
/// afterwards); one that exists must be a real directory of ours that no one else can write.
pub(crate) fn root_trusted_as(root: &Path, private: bool) -> bool {
    use std::os::unix::fs::MetadataExt;
    if !private {
        return true;
    }
    match std::fs::symlink_metadata(root) {
        Ok(meta) => meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o022 == 0,
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Whether a regular file (already confirmed non-symlink) under `root` is safe to trust.
/// Under a private root it must belong to our effective uid unless `allow_unowned` is set
/// (e.g. a user-copied HUD package under `drop/`).
pub(crate) fn file_is_trusted(root: &Path, allow_unowned: bool, meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    !plx_base::paths::install_dir_is_private(root)
        || allow_unowned
        || meta.uid() == unsafe { libc::geteuid() }
}

/// Read up to `max_bytes` from `path` under `root`, refusing untrusted roots/files, symlinks,
/// FIFOs, or files larger than `max_bytes`.
pub(crate) fn read_bounded(
    root: &Path,
    path: &Path,
    allow_unowned: bool,
    max_bytes: usize,
) -> Result<Vec<u8>, ReadErr> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    if !root_is_trusted(root) {
        return Err(ReadErr::Failed);
    }
    let meta = std::fs::symlink_metadata(path).map_err(|e| classify(&e))?;
    if !meta.is_file() || !file_is_trusted(root, allow_unowned, &meta) {
        return Err(ReadErr::Failed);
    }
    if meta.len() > max_bytes as u64 {
        return Err(ReadErr::TooLarge);
    }
    let mut bytes = Vec::new();
    // Never follow a link swapped in after the check, and never block on a FIFO swapped in for the file.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| classify(&e))?;
    if !file.metadata().map_err(|e| classify(&e))?.is_file() {
        return Err(ReadErr::Failed);
    }
    // One byte over the bound proves a file that grew after the check.
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| classify(&e))?;
    if bytes.len() > max_bytes {
        return Err(ReadErr::TooLarge);
    }
    Ok(bytes)
}

/// Ensure parent directories for `path` under `root` exist (owner-only `0o700` when `root` is
/// private) and verify root trust afterwards.
pub(crate) fn make_dirs(root: &Path, path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    if plx_base::paths::install_dir_is_private(root) {
        builder.mode(0o700);
    }
    builder.create(path.parent().unwrap_or(root))?;
    if root_is_trusted(root) {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the store's root is not ours",
        ))
    }
}

/// Create parent directories if needed and atomically write `bytes` to `path` via `<path>.tmp`,
/// `sync_all`, and `rename`. Cleans up `.tmp` on failure.
pub(crate) fn write_atomic(root: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    make_dirs(root, path)?;
    // One name per target, so a write that died leaves a file the next write overwrites.
    let mut temp = path.as_os_str().to_os_string();
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    // Do not follow a pre-planted symlink at `.tmp`; keep private roots owner-only on the file too.
    let mode = if plx_base::paths::install_dir_is_private(root) { 0o600 } else { 0o644 };
    let written = (|| {
        let _ = std::fs::remove_file(&temp);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

/// Unlink `path` only when `root` passes [`root_is_trusted`].
pub(crate) fn delete_if_trusted(root: &Path, path: &Path) {
    if root_is_trusted(root) {
        let _ = std::fs::remove_file(path);
    }
}
