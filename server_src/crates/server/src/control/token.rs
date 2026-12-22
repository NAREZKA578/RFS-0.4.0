//! The control door's own token, kept in a file the server generates on first
//! start (plan section 5, Решение №2). The rules that hold:
//!
//! 1. The token is NOT the players' `auth_token` — different doors, different
//!    keys (the plan says this in the same breath as the generation: the
//!    operator copies neither of them, both just exist next to the config).
//! 2. The log tells that a token file exists and where; the token itself is
//!    never logged and never appears in a response. The socket-level test
//!    (`server.rs`) holds the grep half of this; this module's job is simply
//!    to never produce a string worth preferring to a log.
//! 3. An existing file is honoured, not regenerated — a regeneration would
//!    silently break every tool that read the last one. A file that cannot be
//!    read back as a usable token is refused with its path named, the same
//!    way a broken config is refused (config.rs: "nothing here guesses").
//!
//! SEC-02/03/04 (2026-12): the old "hash of clocks and pid" generator is gone.
//! The token now comes straight from the OS CSPRNG, is written atomically with
//! `0600` permissions (`0700` for directories this module creates), and can be
//! rotated in a running server (`rotate_token_file`) without a restart.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// The token file's JSON envelope. A struct, not a bare string: the next
/// field the door needs (a created-at stamp, a rotated marker) joins without
/// a format change, and the file is grep-identifiable as belonging here.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct TokenFile {
    token: String,
    /// Seconds since the epoch when the token was written. Documentation for
    /// the operator, not a machine check — age does not invalidate anything.
    #[serde(default)]
    created_unix_s: u64,
}

/// The token file's name when the config gives none: next to the config
/// file, the way the plan says the first start leaves it. A const here and
/// not inline at both callers — the server writes it and `ctl` reads it, and
/// the two must not drift apart.
pub const DEFAULT_TOKEN_FILE_NAME: &str = "control_token.json";

/// The minimum usable token: 32 hex characters = 128 bits. A generated token
/// is 64; the floor exists so a hand-edited file cannot silently regress the
/// door to a three-character password.
pub const MIN_TOKEN_LEN: usize = 32;

/// The generated token's length in hex characters (32 bytes of entropy).
const TOKEN_BYTES: usize = 32;
const TOKEN_HEX_LEN: usize = TOKEN_BYTES * 2;

/// Reads the token file, or creates it on first start. Either way the answer
/// is the token to demand at the hello. The log line this path emits names
/// the file, nothing else.
pub fn ensure_token_file(path: &Path) -> Result<String> {
    if path.exists() {
        let parsed = read_token_file(path)?;
        // SEC-03: an old file written by a build without perms hardening is
        // tightened on every start. The operator's token value is unchanged.
        tighten_file_permissions(path)?;
        return Ok(parsed.token);
    }
    let token = generate_token();
    write_token_file(
        path,
        &TokenFile {
            token: token.clone(),
            created_unix_s: unix_seconds(),
        },
    )?;
    // The one log line the door emits about the token: where the file lives,
    // never what it holds.
    tracing::info!(
        "control: token file ready at {} (first start; give it to ctl only)",
        path.display()
    );
    Ok(token)
}

/// SEC-04/CTRL-05: replace the live token with fresh CSPRNG output and leave
/// the new value in the file. The caller (control server) swaps its in-memory
/// copy with the returned string *after* this succeeds; a failed write leaves
/// the old token valid, so a partial rotation can never lock the operator out.
pub fn rotate_token_file(path: &Path) -> Result<String> {
    let token = generate_token();
    write_token_file(
        path,
        &TokenFile {
            token: token.clone(),
            created_unix_s: unix_seconds(),
        },
    )?;
    tracing::info!(
        "control: token rotated at {}; the previous value is no longer accepted",
        path.display()
    );
    Ok(token)
}

/// SEC-04/CTRL-05: rotate the file and the live value as ONE step.
///
/// The write lock is taken before the file is touched. Two concurrent
/// rotations that write first and publish later can interleave as
/// `write A, write B, publish B, publish A`: the file holds B while the door
/// demands A, and every client reading the file is locked out until the next
/// rotation or restart. Holding the lock across the whole operation makes
/// the file and the live value agree at every observable point.
pub fn rotate_live_token(live: &parking_lot::RwLock<String>, path: &Path) -> Result<String> {
    let mut guard = live.write();
    let token = rotate_token_file(path)?;
    *guard = token.clone();
    Ok(token)
}

fn read_token_file(path: &Path) -> Result<TokenFile> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("reading the control token from {}", path.display()))?;
    let parsed: TokenFile = serde_json::from_str(&text)
        .with_context(|| format!("parsing the control token file {}", path.display()))?;
    validate_token(&parsed.token, path)?;
    Ok(parsed)
}

fn validate_token(token: &str, path: &Path) -> Result<()> {
    if token.len() < MIN_TOKEN_LEN || !token.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!(
            "the control token in {} is shorter than {MIN_TOKEN_LEN} hex characters or not hex",
            path.display()
        );
    }
    Ok(())
}

/// SEC-02: 32 bytes straight from the operating system's CSPRNG, hex encoded.
/// No clocks, no process id, no hash-state mixing — those were the old
/// generator's ingredients, and none of them is a secret.
fn generate_token() -> String {
    let mut bytes = [0u8; TOKEN_BYTES];
    // `getrandom` fills the whole buffer or returns an error; a short read is
    // not acceptable for a key. A panic here is deliberate: starting a server
    // with a predictable control token is worse than not starting it.
    getrandom::getrandom(&mut bytes).expect("the OS CSPRNG must supply the control token");
    let mut out = String::with_capacity(TOKEN_HEX_LEN);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    debug_assert_eq!(out.len(), TOKEN_HEX_LEN);
    out
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Atomic, private write: temp file in the same directory, restrictive mode
/// from the moment it is created, then a rename. Nobody ever observes a
/// half-written token file, and no archive step can pick up the temp file
/// because it is removed on every failure path.
fn write_token_file(path: &Path, file: &TokenFile) -> Result<()> {
    validate_token(&file.token, path)?;
    let text = serde_json::to_string_pretty(file).context("serializing the token file")?;

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
            // Only directories created here are tightened. chmod-ing an
            // existing config directory would break unrelated files the
            // operator owns.
            set_dir_private(parent)?;
        }
    }

    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("the control token path must name a file")?;
    let temp = path.with_file_name(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));

    let write_result = (|| -> Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut handle = options
            .open(&temp)
            .with_context(|| format!("creating {}", temp.display()))?;
        handle
            .write_all(text.as_bytes())
            .with_context(|| format!("writing {}", temp.display()))?;
        handle
            .sync_all()
            .with_context(|| format!("flushing {}", temp.display()))?;
        drop(handle);
        set_file_private(&temp)?;

        // `fs::rename` replaces an existing target on both platforms
        // (Windows: MoveFileEx with MOVEFILE_REPLACE_EXISTING; Unix: rename).
        // The old remove-then-rename split it into two steps: a failed second
        // rename left no token file at all, and a crash in between lost it
        // (the same class as №344). A failed replace now keeps the old file.
        replace_token_file(&temp, path)?;
        set_file_private(path)?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write_result
}

/// Replace the old token with the finished temp file in one step.
fn replace_token_file(temp: &Path, path: &Path) -> Result<()> {
    fs::rename(temp, path).with_context(|| format!("replacing {}", path.display()))
}

#[cfg(unix)]
fn set_file_private(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("restricting permissions on {}", path.display()))
}

#[cfg(unix)]
fn set_dir_private(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("restricting permissions on {}", path.display()))
}

/// Restrict the token file to its owner on Windows.
///
/// Windows has no "0600": the equivalent is an explicit DACL that grants the
/// current user full control and removes inheritance. `icacls` is the OS's own
/// tool for exactly that, so no extra crate and no hand-rolled SID/ACL
/// plumbing is needed. A failure is an error, not a warning: the README
/// promises the token is private, and a token any local user can read lets
/// them drive the control door.
#[cfg(windows)]
fn set_file_private(path: &Path) -> Result<()> {
    restrict_acl(path, &format!("{user}:F", user = current_user()?))
}

#[cfg(windows)]
fn set_dir_private(path: &Path) -> Result<()> {
    restrict_acl(path, &format!("{user}:(OI)(CI)F", user = current_user()?))
}

#[cfg(windows)]
fn current_user() -> Result<String> {
    std::env::var("USERNAME").context("USERNAME is not set, so no DACL can name its owner")
}

#[cfg(windows)]
fn restrict_acl(path: &Path, grant: &str) -> Result<()> {
    let status = std::process::Command::new("icacls")
        .arg(path)
        .arg("/inheritance:r")
        .arg("/grant:r")
        .arg(grant)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .with_context(|| format!("running icacls on {}", path.display()))?;
    if !status.success() {
        bail!(
            "icacls could not restrict the ACL of {} (exit {status})",
            path.display()
        );
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn set_file_private(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn set_dir_private(_path: &Path) -> Result<()> {
    Ok(())
}

/// Tighten a token file written by an older build. Never change its value.
fn tighten_file_permissions(path: &Path) -> Result<()> {
    set_file_private(path)
}

#[cfg(test)]
mod token_tests {
    use super::*;

    fn temp_file(name: &str) -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "rfs_control_token_tests_{}_{}",
            name,
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock is before epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).expect("temp dir is creatable");
        base.join("control_token.json")
    }

    #[test]
    fn the_token_is_32_bytes_of_csprng_entropy_as_hex() {
        let token = generate_token();
        assert_eq!(token.len(), TOKEN_HEX_LEN);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        // Two tokens from the same process, a moment apart, differ: a fixed
        // output would be a file every install leaves next to its config
        // queued for guesswork.
        let other = generate_token();
        assert_ne!(token, other, "the OS CSPRNG must move between calls");
    }

    #[test]
    fn a_first_start_writes_the_file_and_the_second_reads_it_back() {
        let path = temp_file("first");
        let token = ensure_token_file(&path).expect("first start creates the file");
        assert!(
            path.exists(),
            "the first start must leave a file to give to ctl"
        );
        let again = ensure_token_file(&path).expect("an existing file is honoured");
        assert_eq!(
            token, again,
            "regenerating behind an operator's copy would break the copy"
        );
    }

    #[test]
    fn a_broken_token_file_is_refused_with_its_path() {
        let dir = std::env::temp_dir().join(format!(
            "rfs_control_token_tests_broken_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir is creatable");
        let path = dir.join("control_token.json");
        std::fs::write(&path, "not json at all").expect("fixture file is writable");
        let err = ensure_token_file(&path).expect_err("unparseable token file must refuse");
        assert!(
            format!("{err:#}").contains(&path.to_string_lossy().to_string()),
            "the refusal must name the file: {err:#}"
        );
    }

    #[test]
    fn a_short_or_non_hex_token_file_is_refused() {
        let dir = std::env::temp_dir().join(format!(
            "rfs_control_token_tests_short_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir is creatable");
        let path = dir.join("control_token.json");
        std::fs::write(&path, r#"{"token":"abcdef"}"#).expect("fixture file is writable");
        assert!(
            ensure_token_file(&path).is_err(),
            "a six-character token must not silently become the door's key"
        );
    }

    #[test]
    fn rotation_replaces_the_token_and_leaves_no_temp_files() {
        let path = temp_file("rotate");
        let old = ensure_token_file(&path).expect("first start creates the file");
        let new = rotate_token_file(&path).expect("rotation rewrites the file");
        assert_ne!(new, old, "a rotated token must be a different secret");
        assert_eq!(
            ensure_token_file(&path).expect("the new file is readable"),
            new,
            "the new token must be the one the server now demands"
        );
        let dir = path.parent().expect("the token file has a directory");
        let leftovers: Vec<_> = fs::read_dir(dir)
            .expect("the directory is readable")
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no temp token files may be left behind"
        );
    }

    /// The replace is one step: when the rename cannot happen, the old token
    /// file must still be there. The old remove-then-rename deleted it first,
    /// so any second-step failure cost the file (and the door its key).
    #[test]
    fn a_failed_token_replace_keeps_the_old_file() {
        let path = temp_file("failed_replace");
        std::fs::write(&path, b"old token").expect("the fixture file is writable");
        let missing = path.with_file_name("not-there.tmp");

        replace_token_file(&missing, &path).expect_err("a missing source cannot replace");

        assert_eq!(
            std::fs::read(&path).expect("the old token file must still exist"),
            b"old token",
            "a failed replace deleted the token file"
        );
    }

    /// A rotation is one step: while the live value's write lock is held the
    /// file must not move at all. The old order (write the file, then publish
    /// the value) fails here: the file changes while the door still demands
    /// the old token, and a second rotation can publish the older value last.
    #[test]
    fn a_rotation_waits_for_the_live_lock_before_touching_the_file() {
        let path = temp_file("concurrent");
        let old = ensure_token_file(&path).expect("the fixture token is written");
        let live = std::sync::Arc::new(parking_lot::RwLock::new(old.clone()));
        let guard = live.write();

        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let thread_live = live.clone();
        let thread_path = path.clone();
        let handle = std::thread::spawn(move || {
            started_tx.send(()).expect("the test is listening");
            rotate_live_token(&thread_live, &thread_path)
        });
        started_rx.recv().expect("the rotation started");

        std::thread::sleep(std::time::Duration::from_millis(750));
        assert_eq!(
            read_token_file(&path).expect("the file is readable").token,
            old,
            "the file was rewritten before the live value could be published"
        );

        drop(guard);
        let new = handle
            .join()
            .expect("the rotation thread finishes")
            .expect("rotation succeeds");
        assert_eq!(*live.read(), new, "the live value is the rotated one");
        assert_eq!(
            read_token_file(&path).expect("the file is readable").token,
            new,
            "the file and the live value must name the same secret"
        );
    }

    #[test]
    fn a_refused_rotation_leaves_the_live_token_unchanged() {
        let path = temp_file("failed");
        let dir = path.parent().expect("the fixture has a directory");
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"not a directory").expect("the blocker is writable");
        let path = blocker.join("control_token.json");

        let old = "a".repeat(TOKEN_HEX_LEN);
        let live = parking_lot::RwLock::new(old.clone());
        assert!(
            rotate_live_token(&live, &path).is_err(),
            "a token under a file cannot be written"
        );
        assert_eq!(
            *live.read(),
            old,
            "a failed rotation must not change what the door accepts"
        );
    }

    /// The token file's envelope is a struct so a future field can join; an
    /// older reader must keep reading a newer file, like the config's rule.
    #[test]
    fn a_token_file_with_an_unknown_field_still_loads() {
        let path = temp_file("forward");
        let known = "b".repeat(TOKEN_HEX_LEN);
        std::fs::write(
            &path,
            format!(r#"{{"token":"{known}","created_unix_s":0,"future_field":true}}"#),
        )
        .expect("the fixture file is writable");
        assert_eq!(
            ensure_token_file(&path).expect("an unknown field is not a format break"),
            known
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_token_file_and_its_directory_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_file("perms");
        let _ = ensure_token_file(&path).expect("first start creates the file");
        let mode = fs::metadata(&path)
            .expect("the file exists")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "the token must be readable only by its owner");
        let parent = path.parent().expect("the token file has a directory");
        let dir_mode = fs::metadata(parent)
            .expect("the directory exists")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "a token directory must be private");
    }

    /// The Windows half of the same promise: exactly one ACE, owned by the
    /// caller, and no inherited one.
    ///
    /// Probed through `Get-Acl`'s structured fields rather than `icacls`
    /// text: `icacls` prints the principal name in the console code page, so
    /// matching the user name as a Rust string fails on a non-ASCII account
    /// even when the ACL is exactly right. `IsInherited` and `FileSystemRights`
    /// are ASCII tokens and carry the whole contract.
    #[cfg(windows)]
    fn acl_aces(path: &Path) -> Vec<String> {
        let script = format!(
            "(Get-Acl -LiteralPath '{p}').Access | ForEach-Object {{ \
             \"$($_.IdentityReference.Value)|$($_.IsInherited)|$($_.FileSystemRights)\" }}",
            p = path.display()
        );
        let output = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output()
            .expect("powershell runs");
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| line.contains('|'))
            .map(str::to_string)
            .collect()
    }

    /// Both halves of the Windows promise: the file, and the directory this
    /// writer creates for it. The directory is nested under an existing temp
    /// root and does not exist beforehand, so `set_dir_private` is the only
    /// thing that could have tightened it.
    #[cfg(windows)]
    #[test]
    fn the_token_file_and_its_created_directory_acl_name_only_their_owner() {
        let root = temp_file("acl");
        let dir = root
            .parent()
            .expect("the temp path has a parent")
            .join("nested");
        let path = dir.join("control_token.json");
        ensure_token_file(&path).expect("first start creates the directory and file");

        for (what, checked) in [("file", path.as_path()), ("directory", dir.as_path())] {
            let aces = acl_aces(checked);
            assert_eq!(
                aces.len(),
                1,
                "the {what} must keep exactly one ACE, got {aces:?}"
            );
            assert!(
                aces[0].ends_with("|False|FullControl"),
                "the {what}'s one ACE must be a non-inherited full-control grant: {aces:?}"
            );
        }
    }
}
