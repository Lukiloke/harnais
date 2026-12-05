//! Atomic file replacement: write a sibling temp file, sync it, then rename it
//! over the target and sync its parent directory so the rename is durable.
//!
//! Temporary names are unique per write, and both session autosaves and user
//! exports share the same replace behavior.

use anyhow::{Context, Result};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Replaces `target` with `bytes` atomically and durably where supported.
pub fn write_atomic(target: &Path, bytes: &[u8]) -> Result<()> {
    let temp = temp_path(target);
    let write = (|| -> Result<()> {
        let mut open = OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.mode(0o600);
        }
        let mut file = open
            .open(&temp)
            .with_context(|| format!("could not create {}", temp.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("could not write {}", temp.display()))?;
        file.flush()
            .with_context(|| format!("could not write {}", temp.display()))?;
        file.sync_all()
            .with_context(|| format!("could not sync {}", temp.display()))?;
        drop(file);
        fs::rename(&temp, target)
            .with_context(|| format!("could not replace {}", target.display()))?;
        sync_parent(target)?;
        Ok(())
    })();
    if write.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write
}

/// Persist directory-entry changes on Unix; Windows does not expose directory
/// syncing through `std::fs::File`.
fn sync_parent(target: &Path) -> Result<()> {
    #[cfg(not(unix))]
    let _ = target;
    #[cfg(unix)]
    if let Some(parent) = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::File::open(parent)
            .and_then(|directory| directory.sync_all())
            .with_context(|| format!("could not sync directory {}", parent.display()))?;
    }
    Ok(())
}

/// A unique sibling temp name: the target's stem, the PID, a counter, and a
/// clock nonce, so a stale temp from a previous process that reused the PID
/// cannot make `create_new` fail.
fn temp_path(target: &Path) -> PathBuf {
    let directory = target.parent().unwrap_or_else(|| Path::new("."));
    let stem = target
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session".to_owned());
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    directory.join(format!(
        ".tmp-{stem}-{}-{counter}-{nonce}.json",
        process::id()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_files(dir: &Path) -> usize {
        fs::read_dir(dir)
            .map(|entries| {
                entries
                    .filter_map(std::result::Result::ok)
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with(".tmp-"))
                    .count()
            })
            .unwrap_or(0)
    }

    #[test]
    fn replaces_the_target_and_leaves_no_temp_file() {
        let dir = crate::test_support::temp_dir("atomic");
        let target = dir.join("config.json");
        fs::write(&target, "old").unwrap();
        write_atomic(&target, b"new").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
        assert_eq!(temp_files(&dir), 0);
        let metadata = fs::metadata(&target).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        }
        #[cfg(windows)]
        {
            assert!(!metadata.permissions().readonly());
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_directory_is_reported_and_leaves_nothing_behind() {
        let dir = crate::test_support::temp_dir("atomic-missing");
        let target = dir.join("absent").join("config.json");
        let error = write_atomic(&target, b"x").unwrap_err();
        assert!(error.to_string().contains("could not create"), "{error}");
        assert!(
            !target.exists(),
            "failed atomic writes must not leave the target behind"
        );
        let _ = fs::remove_dir_all(dir);
    }
}
