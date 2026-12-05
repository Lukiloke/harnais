//! Atomic file replacement: write a sibling temp file, then rename it over the
//! target, so a crash can never leave a half-written document behind.
//!
//! Both writers used to carry their own copy of this logic (one streaming JSON
//! into the temp file, one writing a `String`), with different durability
//! rules and slightly different error messages. The rules are explicit here.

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

/// Replacement policy for files written with [`write_atomic`].
#[derive(Clone, Copy, Debug)]
pub struct Options;

impl Options {
    /// Require the file contents to reach the device before replacement.
    pub const STRICT: Self = Self;
}

/// Replaces `target` with `bytes`, atomically and durably where asked.
pub fn write_atomic(target: &Path, bytes: &[u8], _options: Options) -> Result<()> {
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
        if cfg!(unix) {
            if let Some(parent) = target
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                fs::File::open(parent)
                    .and_then(|directory| directory.sync_all())
                    .with_context(|| format!("could not sync directory {}", parent.display()))?;
            }
        }
        drop(file);
        fs::rename(&temp, target)
            .with_context(|| format!("could not replace {}", target.display()))?;
        Ok(())
    })();
    if write.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write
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
        write_atomic(&target, b"new", Options::STRICT).unwrap();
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
        let error = write_atomic(&target, b"x", Options::STRICT).unwrap_err();
        assert!(error.to_string().contains("could not create"), "{error}");
        assert!(
            !target.exists(),
            "failed atomic writes must not leave the target behind"
        );
        let _ = fs::remove_dir_all(dir);
    }
}
