//! A file-size ratchet for production Rust sources.
//!
//! # Why this test exists
//!
//! The 2026-12 architecture audit found the client and server carried by a
//! handful of gigantic files: `net/server.rs` near 10 000 lines,
//! `rhi/backend/vulkan/device.rs` over 6 000, `main.rs` with a single
//! `run()` of ~2 500 lines. Every one of them is a place where a change
//! cannot be reviewed, a bug cannot be localised, and a test cannot isolate
//! a unit. The cost is paid on every edit, not once.
//!
//! Rewriting those files is a long, risky job. What can be done today is
//! stopping the situation from getting worse: this test refuses a NEW file
//! over the cap and refuses growth of the exception list. It is a ratchet,
//! not a wish list -- it does not demand splitting today's offenders, only
//! that the next subsystem does not become the sixteenth monolith.
//!
//! # Allowlist
//!
//! Every entry is a promise to revisit, with a reason and a target. When a
//! file drops under the cap its entry must be deleted (the test fails on a
//! stale entry). The list has a hard ceiling so it cannot become a dumping
//! ground.
//!
//! Scope: production code only (`src/` and `server_src/crates/`). Test
//! files, the `Tool` workspace and examples are deliberately out of scope --
//! a long test file is a different (smaller) problem than a long module.

use std::fs;
use std::path::{Path, PathBuf};

/// Maximum lines for a production source file.
const MAX_LINES: usize = 2_000;

/// The exception list may never grow past this many entries.
const MAX_ALLOWLISTED: usize = 20;

struct KnownMonolith {
    path: &'static str,
    reason: &'static str,
    target: &'static str,
}

/// Files over the cap at the time the ratchet was introduced (2026-12-20).
///
/// Empty since 2026-12-22: every offender was split. An entry is added only
/// for a file that cannot be split yet, with a reason and a target; the cap
/// itself applies to every production file from now on.
const KNOWN: &[KnownMonolith] = &[];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Every production `.rs` under the given roots, relative to the repo root
/// with forward slashes, sorted.
fn production_sources(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for base in ["src", "server_src/crates"] {
        collect_rust_files(&root.join(base), root, &mut out);
    }
    out.sort();
    out
}

fn collect_rust_files(dir: &Path, root: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name == "target") {
                continue;
            }
            collect_rust_files(&path, root, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
}

fn line_count(root: &Path, rel: &str) -> usize {
    fs::read_to_string(root.join(rel))
        .unwrap_or_else(|e| panic!("{rel} is listed but unreadable: {e}"))
        .lines()
        .count()
}

/// No production file may cross the cap unless it is a known, recorded
/// offender.
#[test]
fn no_new_source_file_crosses_the_size_cap() {
    let root = repo_root();
    let known: Vec<&str> = KNOWN.iter().map(|k| k.path).collect();
    let mut breaches = Vec::new();

    for rel in production_sources(&root) {
        let lines = line_count(&root, &rel);
        if lines > MAX_LINES && !known.contains(&rel.as_str()) {
            breaches.push(format!("{rel}: {lines} lines"));
        }
    }

    assert!(
        breaches.is_empty(),
        "new source files over the {MAX_LINES}-line cap. Split them, or record \
         them in KNOWN with a reason and a target:\n  - {}",
        breaches.join("\n  - ")
    );
}

/// Every exception must still be an exception: a file that dropped under the
/// cap, or disappeared, means the entry has rotted and must be removed.
#[test]
fn the_monolith_allowlist_has_not_rotted() {
    let root = repo_root();
    let sources = production_sources(&root);
    let mut stale = Vec::new();

    for entry in KNOWN {
        if !sources.iter().any(|s| s == entry.path) {
            stale.push(format!("{} no longer exists -- drop the entry", entry.path));
            continue;
        }
        let lines = line_count(&root, entry.path);
        if lines <= MAX_LINES {
            stale.push(format!(
                "{} is {lines} lines, under the cap -- drop the entry",
                entry.path
            ));
        }
    }

    assert!(
        stale.is_empty(),
        "the monolith allowlist has rotted:\n  - {}",
        stale.join("\n  - ")
    );
}

/// The allowlist is a debt register, not a dumping ground.
#[test]
fn the_monolith_allowlist_stays_bounded() {
    assert!(
        KNOWN.len() <= MAX_ALLOWLISTED,
        "{} files are allowlisted as monoliths (ceiling {MAX_ALLOWLISTED}). \
         Split or delete some before adding more.",
        KNOWN.len()
    );
    for entry in KNOWN {
        assert!(
            !entry.reason.is_empty() && !entry.target.is_empty(),
            "{} is allowlisted without a reason and a target",
            entry.path
        );
    }
}
