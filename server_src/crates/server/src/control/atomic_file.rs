//! Atomic replacement for the control door's small state files.
//!
//! A crash in the middle of a plain `fs::write` leaves a truncated file, and
//! the ban list is the file that decides who may reconnect. The write goes to
//! a uniquely named temp file in the same directory, is flushed to disk, and
//! is then renamed over the target: a failed write leaves the old file
//! untouched instead of half-replacing it.
//!
//! The token file keeps its own writer because it also sets private
//! permissions from the moment the temp file exists; this helper is the plain
//! form for the files that do not carry a secret.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }

    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("state");
    let temp = path.with_file_name(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));

    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        replace_file(&temp, path)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Replace `path` with `temp` in one step.
///
/// `std::fs::rename` already replaces an existing file on both platforms
/// (Windows' `MoveFileEx` with `MOVEFILE_REPLACE_EXISTING`, Unix's `rename`),
/// so the target is never absent. Removing it first, as this used to do,
/// opened exactly that window: a crash between remove and rename left no ban
/// list, and the next load created an empty one, silently lifting every ban.
fn replace_file(temp: &Path, path: &Path) -> std::io::Result<()> {
    fs::rename(temp, path)
}

#[cfg(test)]
mod atomic_file_tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "rfs_atomic_file_tests_{}_{}",
            name,
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock is before epoch")
                .as_nanos()
        ));
        fs::create_dir_all(&base).expect("temp dir is creatable");
        base
    }

    #[test]
    fn a_write_replaces_the_old_content_and_leaves_no_temp_file() {
        let dir = temp_dir("replace");
        let path = dir.join("state.json");
        write_atomic(&path, b"first").expect("first write");
        write_atomic(&path, b"second").expect("second write");
        assert_eq!(fs::read(&path).expect("readable"), b"second");

        let leftovers: Vec<String> = fs::read_dir(&dir)
            .expect("readable dir")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left: {leftovers:?}");
    }

    /// A failed replace must leave the target exactly as it was. The old
    /// remove-then-rename deleted it first, so any rename error cost the file
    /// (and the ban list it held).
    #[test]
    fn a_failed_replace_keeps_the_target() {
        let dir = temp_dir("failed_replace");
        let target = dir.join("state.json");
        fs::write(&target, b"old").expect("the target writes");
        let missing_temp = dir.join("not-there.tmp");

        assert!(replace_file(&missing_temp, &target).is_err());
        assert_eq!(
            fs::read(&target).expect("the target must still exist"),
            b"old",
            "a failed replace must not have deleted the target first"
        );
    }

    #[test]
    fn a_refused_target_writes_nothing() {
        let dir = temp_dir("refused");
        let blocker = dir.join("blocker");
        fs::write(&blocker, b"not a directory").expect("blocker writable");
        let path = blocker.join("state.json");
        assert!(write_atomic(&path, b"new").is_err());
        assert!(!path.exists(), "a refused write created the target");
    }
}
