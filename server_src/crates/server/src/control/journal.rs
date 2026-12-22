//! The action journal (`.DOC/new/server-interface-plan.md`, Приложение А,
//! А.2 item 6; section 6.3: a journal covers everything that changes
//! something). The door and the tick loop both write here, `audit` reads
//! from here.
//!
//! One action, one line, JSON — time, source, command, outcome — appended
//! to the file next to the config (`control.action_log_file` renames it, the
//! directory stays the config's own). The in-memory ring holds the same
//! lines because a file tail is a bad shape for a control answer: `audit`
//! wants the LAST N actions, oldest first, without a disk read racing an
//! append.
//!
//! A file that stops accepting writes never stops the journal: the ring
//! keeps recording, the first failure says so once, and every later append
//! attempt stays silent instead of spamming a full disk. `audit` reports
//! the broken state — a control answer that looked healthy while nothing
//! was being written would be a lie of exactly the kind the config rules
//! refuse.

use super::clock::format_now;
use anyhow::Context;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tracing::warn;

/// The tail `audit` reads from and the ring keeps: recent actions, capped.
/// A journal is an operational record, not an archive — the file carries
/// the whole history, the ring only what a scan can see at a glance.
/// №755: ×4 — the scan window grows with the volume the panel now sees.
pub const RING_CAP: usize = 2048;

/// One journal file is capped at this size before it is rotated to
/// `<file>.1`. A journal is an operational record, not an archive: without a
/// cap it grows for the life of the deployment and every append costs more.
pub const DEFAULT_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// One journaled action. `ts` is UTC wall time (`…T…Z`), `source` is the
/// door (`"door"`) or the tick loop (`"loop"`), `command` is the command
/// line with its visible arguments, `outcome` is what happened. No secret
/// ever belongs in any of these — the control token and the №700 key are
/// never arguments a door receives in the first place.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub ts: String,
    pub source: String,
    pub command: String,
    pub outcome: String,
}

#[derive(Debug)]
struct Inner {
    /// The append handle; `None` from the first failed write on — the disk
    /// said a thing the retries are not entitled to keep saying.
    file: Mutex<Option<File>>,
    ring: Mutex<Vec<Entry>>,
    file_failed: AtomicBool,
    /// The live file's path, so rotation can rename and reopen it.
    path: PathBuf,
    /// Rotate before a write that would cross this size.
    max_bytes: u64,
}

/// A cloneable handle; the door and the loop each hold one over the same
/// file and the same ring.
#[derive(Clone)]
pub struct ActionJournal {
    inner: Arc<Inner>,
}

impl ActionJournal {
    /// Opens (or creates) the journal file in append mode. A failure is a
    /// hard stop at wiring time, the way a config the server cannot read
    /// is: a door that mutates the match without a journal would be acting
    /// outside the plan's own contract for stage 2.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        Self::open_with_limit(path, DEFAULT_MAX_BYTES)
    }

    /// [`Self::open`] with an explicit rotation cap; tests use a tiny one.
    fn open_with_limit(path: &Path, max_bytes: u64) -> anyhow::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("opening the action journal {}", path.display()))?;
        Ok(Self {
            inner: Arc::new(Inner {
                file: Mutex::new(Some(file)),
                ring: Mutex::new(Vec::new()),
                file_failed: AtomicBool::new(false),
                path: path.to_path_buf(),
                max_bytes,
            }),
        })
    }

    /// Records one action: the ring takes it immediately, the file gets one
    /// flushed append per line so an operator reading the file mid-run sees
    /// what has happened, not what will happen.
    pub fn record(&self, source: &str, command: &str, outcome: &str) {
        let entry = Entry {
            ts: format_now(),
            source: source.into(),
            command: command.into(),
            outcome: outcome.into(),
        };
        {
            let mut ring = self.inner.ring.lock();
            ring.push(entry.clone());
            if ring.len() > RING_CAP {
                let excess = ring.len() - RING_CAP;
                ring.drain(..excess);
            }
        }
        self.append(&entry);
    }

    fn append(&self, entry: &Entry) {
        if self.inner.file_failed.load(Ordering::Relaxed) {
            return;
        }
        let line = match serde_json::to_string(entry) {
            Ok(line) => line,
            Err(_) => "{}".to_string(),
        };
        let mut guard = self.inner.file.lock();
        let line = format!("{line}\n");
        let would_exceed = guard.as_ref().is_some_and(|file| {
            file.metadata()
                .map(|meta| meta.len().saturating_add(line.len() as u64) > self.inner.max_bytes)
                .unwrap_or(false)
        });
        if would_exceed {
            if let Err(error) = self.rotate(&mut guard) {
                if guard.is_none() {
                    // The reopen failed too: there is no file left to append
                    // to. Flagging the journal is what makes `audit` answer
                    // `file_broken: true` instead of pretending the line was
                    // written.
                    self.inner.file_failed.store(true, Ordering::Relaxed);
                    warn!(
                        "action journal: rotation failed ({error}) and the file could not be \
                         reopened; actions keep the ring only"
                    );
                    return;
                }
                warn!("action journal: rotation failed ({error}); continuing on the same file");
            }
        }
        let Some(file) = guard.as_mut() else {
            // No handle even though no rotation was attempted: the journal is
            // broken, and the caller must be able to see that.
            self.inner.file_failed.store(true, Ordering::Relaxed);
            warn!(
                source = entry.source,
                command = entry.command,
                "action journal: no file handle; the action stays in the ring"
            );
            return;
        };
        let written = file.write_all(line.as_bytes()).and_then(|()| file.flush());
        if written.is_err() {
            self.inner.file_failed.store(true, Ordering::Relaxed);
            *guard = None;
            warn!(
                source = entry.source,
                command = entry.command,
                "action journal: the file stopped accepting writes; actions keep the ring only"
            );
        }
    }

    /// Move the live file to `<file>.1` and reopen a fresh one.
    ///
    /// The live handle is ALWAYS reopened, even when the rename fails: a
    /// failed rotation must not also stop the journal. The rename's own
    /// result is returned so the caller can say what happened.
    fn rotate(&self, guard: &mut Option<File>) -> std::io::Result<()> {
        *guard = None;
        let rotated = PathBuf::from(format!("{}.1", self.inner.path.display()));
        let renamed = (|| -> std::io::Result<()> {
            if rotated.exists() {
                std::fs::remove_file(&rotated)?;
            }
            std::fs::rename(&self.inner.path, &rotated)
        })();
        let fresh = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.inner.path)?;
        *guard = Some(fresh);
        renamed
    }

    /// The last `tail` actions, oldest first. `audit` asks for this; a larger
    /// tail than the ring holds returns the whole ring.
    pub fn snapshot_tail(&self, tail: usize) -> Vec<Entry> {
        let ring = self.inner.ring.lock();
        let skipping = ring.len().saturating_sub(tail);
        ring[skipping..].to_vec()
    }

    /// Whether the file stopped accepting writes — `audit` reports it, so an
    /// operator reading the tail is not lied to about where those lines are.
    pub fn file_failed(&self) -> bool {
        self.inner.file_failed.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod journal_tests {
    use super::*;
    use crate::config::MatchConfig;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "rfs_server_journal_tests_{}_{}",
            name,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock is before epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).expect("temp dir is creatable");
        base
    }

    #[test]
    fn the_journal_rotates_at_its_size_cap() {
        let dir = temp_dir("rotate");
        let path = dir.join("journal.jsonl");
        // A tiny cap: every line is ~100 bytes, so ten entries force several
        // rotations. The exact count is deliberately not asserted.
        let journal = ActionJournal::open_with_limit(&path, 150).expect("the journal opens");
        for i in 0..10 {
            journal.record("door", &format!("entry-{i}"), "queued");
        }

        let rotated = std::path::PathBuf::from(format!("{}.1", path.display()));
        assert!(rotated.exists(), "the capped journal must rotate");
        let history = std::fs::read_to_string(&rotated).expect("the rotated file is readable");
        let current = std::fs::read_to_string(&path).expect("the live file is readable");
        assert!(!history.is_empty(), "rotation must keep the older lines");
        assert!(
            !current.contains("entry-0"),
            "the oldest lines must have rotated away: {current}"
        );
        assert!(
            current.contains("entry-9"),
            "the newest line must be in the live file: {current}"
        );
        assert!(!journal.file_failed(), "rotation is not a write failure");
    }

    /// Rotation moves the FILE, never the in-memory ring: `audit` answers
    /// from the ring, and if a rotation reset it the last actions would
    /// vanish from the operator's view exactly when the file got big.
    #[test]
    fn a_rotation_keeps_the_ring_intact() {
        let dir = temp_dir("rotate_ring");
        let path = dir.join("journal_ring_rotation.jsonl");
        let journal = ActionJournal::open_with_limit(&path, 150).expect("the journal opens");
        for i in 0..10 {
            journal.record("door", &format!("entry-{i}"), "queued");
        }
        assert!(!journal.file_failed(), "rotation is not a write failure");
        let tail = journal.snapshot_tail(10);
        assert_eq!(tail.len(), 10, "the ring must keep every recent action");
        assert_eq!(tail[9].command, "entry-9", "the newest action is last");
        assert_eq!(tail[0].command, "entry-0", "the ring stays oldest first");
    }

    /// A journal with no file handle must say it is broken. The old append
    /// returned silently, so `audit` reported `file_broken: false` while
    /// nothing was being written anywhere.
    #[test]
    fn a_lost_file_handle_marks_the_journal_broken() {
        let path = temp_dir("lost_handle").join("journal.jsonl");
        let journal = ActionJournal::open(&path).expect("the journal opens");
        // The state a failed rotation leaves behind: no handle to append to.
        *journal.inner.file.lock() = None;

        journal.record("door", "after the failure", "queued");

        assert!(
            journal.file_failed(),
            "a journal that cannot write must report itself broken"
        );
        let tail = journal.snapshot_tail(1);
        assert_eq!(
            tail[0].command, "after the failure",
            "the ring still keeps the action for the in-memory audit"
        );
    }

    #[test]
    fn one_action_is_one_line_the_operations_scanner_can_read() {
        let path = temp_dir("one_line").join("journal_one_line.jsonl");
        let _ = std::fs::remove_file(&path);
        let journal = ActionJournal::open(&path).expect("the journal opens");
        journal.record("door", "kick 7", "queued");
        journal.record("loop", "kick 7", "reason delivered and kicked");

        let text = std::fs::read_to_string(&path).expect("the file is readable");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "one action, one line, in write order");
        let first: Entry =
            serde_json::from_str(lines[0]).expect("a journal line is the JSON shape");
        assert_eq!(first.source, "door");
        assert_eq!(first.command, "kick 7");
        assert_eq!(first.outcome, "queued");
        assert_eq!(first.ts.len(), "2026-11-04T12:34:56.123Z".len());
        assert!(first.ts.ends_with('Z'), "the stamp carries its timezone");
    }

    #[test]
    fn the_ring_serves_the_last_actions_oldest_first() {
        let path = temp_dir("ring").join("journal_ring.jsonl");
        let _ = std::fs::remove_file(&path);
        let journal = ActionJournal::open(&path).expect("the journal opens");
        for i in 0..(RING_CAP + 10) {
            journal.record("door", &format!("cmd {i}"), "queued");
        }
        let tail = journal.snapshot_tail(5);
        assert_eq!(tail.len(), 5);
        assert_eq!(tail[0].command, format!("cmd {}", RING_CAP + 5));
        assert_eq!(tail[4].command, format!("cmd {}", RING_CAP + 9));
        // The oldest entries exceeding the cap are gone from the ring.
        assert!(journal.snapshot_tail(RING_CAP + 10).len() <= RING_CAP);
    }

    /// The config's own rule: the default names no journal, so the loader
    /// resolves the built-in name. (The full defaults-are-valid rule lives
    /// in config's own test suite — validate is module-private there.)
    #[test]
    fn the_default_config_accepts_an_unnamed_journal() {
        let config = MatchConfig::default();
        assert_eq!(config.control.action_log_file, None);
    }
}
