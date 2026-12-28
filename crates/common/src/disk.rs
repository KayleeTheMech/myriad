//! The data directory: its free space, so a filling disk shows on the maintainer dashboard before
//! it is full, and durable file writes.

use std::path::Path;

use crate::signing;

/// Writes `bytes` to a temporary file beside `path`, syncs it, renames it over `path` and syncs
/// the directory, so readers see the old or the new content, never a part, and the rename
/// survives a power loss. Readable by the owner only: these files hold user names, login MACs,
/// local tags and votes, which only the writing service reads.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("no file name"))?
        .to_string_lossy();
    let temporary = path.with_file_name(format!(".{name}.{}.tmp", signing::nonce()));
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&temporary)?;
        std::io::Write::write_all(&mut file, bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written?;
    sync_parent(path)
}

/// Syncs the directory holding `path`, which makes a file created or renamed there durable.
/// Directories cannot be opened for syncing outside Unix; there this does nothing.
pub fn sync_parent(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        std::fs::File::open(parent)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Free bytes of the file system holding `dir` that a non-root process may use; `None` where
/// that cannot be read (not Unix, or the directory is missing).
#[cfg(unix)]
pub fn free_bytes(dir: &Path) -> Option<u64> {
    let stat = rustix::fs::statvfs(dir).ok()?;
    Some(stat.f_bavail.saturating_mul(stat.f_frsize))
}

#[cfg(not(unix))]
pub fn free_bytes(_dir: &Path) -> Option<u64> {
    None
}

/// `MYRIAD_DISK_WARN_BYTES` unset: below this many free bytes the dashboard warns.
pub const DEFAULT_WARN_BYTES: u64 = 2_000_000_000;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_directory_has_free_space_and_a_missing_one_has_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(free_bytes(dir.path()).is_some_and(|free| free > 0));
        assert_eq!(free_bytes(&dir.path().join("missing")), None);
    }

    #[cfg(unix)]
    #[test]
    fn atomically_written_files_are_readable_by_the_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("myriad-atomic-{}", signing::nonce()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("users.json");
        write_atomic(&path, b"{}").unwrap();
        write_atomic(&path, b"{\"a\":1}").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"a\":1}");
        let files = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(files, 1, "a temporary file is left");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
