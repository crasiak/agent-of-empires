//! Status file I/O for hooks-based agent status detection.
//!
//! Public reader/writer surface that delegates to `dir_guard` for every
//! file operation. The four readers (`read_hook_status`, `read_hook_session_id`,
//! `read_hook_urgent`, `cleanup_hook_status_dir`) and `hook_status_dir` are
//! the stable contract; their internals all ride `*at`-anchored I/O on a
//! verified host base directory (`/tmp/aoe-hooks-<euid>`).

use std::os::fd::AsFd;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;

use crate::session::Status;

use super::dir_guard;

/// Maximum age before a sidecar `session_id` file is considered stale.
pub(crate) const SESSION_ID_SIDECAR_MAX_AGE: Duration = Duration::from_secs(5 * 60);

/// Cap used when reading a status file. The legitimate values are short
/// tokens; an attacker-planted larger payload is irrelevant either way.
const STATUS_FILE_READ_CAP: usize = 64;
const SESSION_ID_FILE_MAX_PAYLOAD: usize = crate::session::capture::MAX_SESSION_ID_LEN + 1;
const SESSION_ID_FILE_READ_CAP: usize = SESSION_ID_FILE_MAX_PAYLOAD + 1;
const ATTENTION_FILE_READ_CAP: usize = 16 * 1024;
/// Room for a full summary of four-byte characters; the rest is never read.
const ATTENTION_SUMMARY_READ_CAP: usize = 1024;
const ATTENTION_SUMMARY_MAX_CHARS: usize = 200;
const ATTENTION_SUMMARY_FALLBACK: &str = "Waiting for your answer";

/// `<host base>/<instance_id>`. The base is the per-user directory
/// `/tmp/aoe-hooks-<euid>` resolved by `dir_guard::hook_base_path()`.
/// `Err` if `instance_id` fails `validate_instance_id`.
///
/// The path is informational (tests); production I/O goes
/// through `dir_guard` and never path-joins. The sandbox bind-mount source is
/// `dir_guard::ensure_instance_dir_path`, canonically resolved since #3240,
/// so on symlinked prefixes it spells differently from this lexical value.
pub fn hook_status_dir(instance_id: &str) -> Result<PathBuf> {
    crate::session::validate_instance_id(instance_id)?;
    Ok(dir_guard::hook_base_path().join(instance_id))
}

/// Read the hook-written status file for the given instance.
///
/// Returns `None` if the file doesn't exist, the symlink is forbidden, or
/// initialization of the per-user base failed (squatted or wrong-mode dir).
pub fn read_hook_status(instance_id: &str) -> Option<Status> {
    let dir = dir_guard::open_instance_dir_read_only(instance_id).ok()??;
    let bytes = dir_guard::read_file_at(dir.as_fd(), "status", STATUS_FILE_READ_CAP).ok()??;
    parse_status(&bytes)
}

/// Only a status emitted for this launch and conversation can establish readiness.
pub(crate) fn read_hook_status_for_launch(
    instance_id: &str,
    source: &str,
    session_id: &str,
) -> Option<Status> {
    dir_guard::validate_session_source(source).ok()?;
    if !crate::session::capture::is_valid_session_id(session_id) {
        return None;
    }
    let mut leaf = [0; 43];
    leaf[..7].copy_from_slice(b"status.");
    leaf[7..].copy_from_slice(source.as_bytes());
    let leaf = std::str::from_utf8(&leaf).ok()?;
    let dir = dir_guard::open_instance_dir_read_only(instance_id).ok()??;
    let bytes = dir_guard::read_file_at(
        dir.as_fd(),
        leaf,
        crate::session::capture::MAX_SESSION_ID_LEN + 1 + STATUS_FILE_READ_CAP,
    )
    .ok()??;
    let (observed_session, status) = std::str::from_utf8(&bytes).ok()?.split_once('|')?;
    (observed_session == session_id).then(|| parse_status(status.as_bytes()))?
}

/// The hook status and its file mtime from one directory open. The mtime is
/// `None` when it cannot be read.
pub fn read_hook_observation(instance_id: &str) -> Option<(Status, Option<std::time::SystemTime>)> {
    let dir = dir_guard::open_instance_dir_read_only(instance_id).ok()??;
    let bytes = dir_guard::read_file_at(dir.as_fd(), "status", STATUS_FILE_READ_CAP).ok()??;
    let status = parse_status(&bytes)?;
    let modified = dir_guard::metadata_at(dir.as_fd(), "status")
        .ok()
        .flatten()
        .and_then(|meta| meta.modified().ok());
    Some((status, modified))
}

/// Time since the hook status file was last written, i.e. how long the current
/// value has been standing.
///
/// The running-mapped hooks (`PreToolUse`, `UserPromptSubmit`, `ElicitationResult`)
/// rewrite the file on every fire, so a fresh mtime means the last write is
/// recent. The detection manifests' hook freshness bounds use this to tell a
/// genuinely fresh `running` (a turn that just started, spinner not yet
/// rendered) from a stale one that a missed idle hook left standing after the
/// turn ended.
///
/// Returns `None` when the file is absent or its mtime can't be read.
pub fn read_hook_status_age(instance_id: &str) -> Option<std::time::Duration> {
    let dir = dir_guard::open_instance_dir_read_only(instance_id).ok()??;
    let meta = dir_guard::metadata_at(dir.as_fd(), "status").ok()??;
    meta.modified().ok()?.elapsed().ok()
}

pub(crate) fn parse_status(bytes: &[u8]) -> Option<Status> {
    let trimmed = std::str::from_utf8(bytes).ok()?.trim();
    match trimmed {
        "running" => Some(Status::Running),
        "waiting" => Some(Status::Waiting),
        "idle" => Some(Status::Idle),
        "error" => Some(Status::Error),
        other => {
            tracing::warn!(target: "hooks.status", "Unexpected hook status value: {:?}", other);
            None
        }
    }
}

/// Read the transcript path a Pi pane published beside its `session_id`.
///
/// Pi indexes sessions by the cwd they started in, so a managed worktree that
/// moves leaves the transcript behind: the id alone would resolve to nothing
/// in the new directory and `--session-id` would create an empty conversation
/// under it. The absolute path still resolves. Absent, unreadable, oversized,
/// or relative values give `None`; no age check, since a path does not go
/// stale the way a fresh-conversation id does.
pub fn read_hook_session_path(instance_id: &str) -> Option<String> {
    let dir = dir_guard::open_instance_dir_read_only(instance_id).ok()??;
    let bytes =
        dir_guard::read_file_at(dir.as_fd(), "session_path", SESSION_PATH_FILE_READ_CAP).ok()??;
    let path = std::str::from_utf8(&bytes).ok()?.trim().to_string();
    (path.starts_with('/') && !path.contains('\n')).then_some(path)
}

/// Cap on the published transcript path, generous next to `PATH_MAX` and far
/// below anything worth reading into memory.
const SESSION_PATH_FILE_READ_CAP: usize = 8 * 1024;

/// Whether a `session_id` sidecar exists for this instance, whatever its age.
///
/// [`read_hook_session_id`] answers "is there a fresh id to adopt"; this
/// answers "does this pane publish its own id at all", which stays true while
/// a pane sits idle for longer than `SESSION_ID_SIDECAR_MAX_AGE`.
pub fn session_id_sidecar_exists(instance_id: &str) -> bool {
    (|| {
        let dir = dir_guard::open_instance_dir_read_only(instance_id).ok()??;
        dir_guard::metadata_at(dir.as_fd(), "session_id").ok()?
    })()
    .is_some()
}

/// Read an opaque native session ID from the hook-written sidecar.
///
/// Returns `None` when the file is absent, malformed, too large, or older than
/// `SESSION_ID_SIDECAR_MAX_AGE`.
pub fn read_hook_session_id(instance_id: &str) -> Option<String> {
    read_hook_session_id_within(instance_id, "session_id", Some(SESSION_ID_SIDECAR_MAX_AGE))
}

/// [`read_hook_session_id`] without the freshness window.
///
/// The window exists so a resume does not adopt an id from some earlier run,
/// which matters when the sidecar competes with other evidence. It has no
/// place in a final flush at stop: the pane published that id, nothing else
/// will, and the instance directory is about to be deleted. An idle pane whose
/// `/new` is older than the window would otherwise lose it.
pub fn read_hook_session_id_any_age(instance_id: &str) -> Option<String> {
    read_hook_session_id_within(instance_id, "session_id", None)
}

pub(crate) fn read_hook_sidecar_at(
    instance_id: &str,
    directory: &std::path::Path,
    leaf: &str,
    cap: usize,
    max_age: Option<std::time::Duration>,
) -> Option<Vec<u8>> {
    let dir = dir_guard::open_recorded_instance_dir(instance_id, directory).ok()??;
    let metadata = dir_guard::metadata_at(dir.as_fd(), leaf).ok()??;
    if metadata.len() > cap as u64 {
        return None;
    }
    if let Some(age) = max_age {
        if metadata.modified().ok()?.elapsed().ok()? > age {
            return None;
        }
    }
    let bytes = dir_guard::read_file_at(dir.as_fd(), leaf, cap.saturating_add(1)).ok()??;
    (bytes.len() <= cap).then_some(bytes)
}

pub(crate) fn read_hook_session_id_within(
    instance_id: &str,
    leaf: &str,
    max_age: Option<std::time::Duration>,
) -> Option<String> {
    let dir = dir_guard::open_instance_dir_read_only(instance_id).ok()??;
    let meta = dir_guard::metadata_at(dir.as_fd(), leaf).ok()??;
    // The one extra byte permits a conventional trailing newline. Checking the
    // metadata before the bounded read prevents a longer valid prefix from
    // being accepted as a different, truncated identity.
    if meta.len() > SESSION_ID_FILE_MAX_PAYLOAD as u64 {
        return None;
    }
    if let Some(max_age) = max_age {
        let mtime = meta.modified().ok()?;
        if mtime.elapsed().ok()? > max_age {
            return None;
        }
    }
    let bytes = dir_guard::read_file_at(dir.as_fd(), leaf, SESSION_ID_FILE_READ_CAP).ok()??;
    // Recheck the opened file, not only the earlier path metadata: the hook
    // writer publishes by atomic rename, so the leaf can change between them.
    if bytes.len() > SESSION_ID_FILE_MAX_PAYLOAD {
        return None;
    }
    let id = std::str::from_utf8(&bytes).ok()?.trim().to_string();
    crate::session::capture::is_valid_session_id(&id).then_some(id)
}

/// The status in an instance's recorded hook directory, and how long it has stood.
pub(crate) fn read_hook_observation_from(
    source: &crate::session::SessionSidecarSource,
    instance_id: &str,
) -> Option<(Status, Option<Duration>)> {
    let (bytes, modified) = source.read_prefix(instance_id, "status", STATUS_FILE_READ_CAP)?;
    Some((parse_status(&bytes)?, modified.elapsed().ok()))
}

/// [`read_hook_observation`] from an instance's recorded hook directory, with the write time.
pub(crate) fn read_hook_stamp_from(
    source: &crate::session::SessionSidecarSource,
    instance_id: &str,
) -> Option<(Status, std::time::SystemTime)> {
    let (bytes, modified) = source.read_prefix(instance_id, "status", STATUS_FILE_READ_CAP)?;
    Some((parse_status(&bytes)?, modified))
}

/// [`read_hook_attention`] from an instance's recorded hook directory.
pub(crate) fn read_hook_attention_from(
    source: &crate::session::SessionSidecarSource,
    instance_id: &str,
) -> Option<HookAttention> {
    if read_hook_observation_from(source, instance_id)?.0 != Status::Waiting {
        return None;
    }
    let (bytes, since) =
        source.read_prefix(instance_id, "attention", ATTENTION_SUMMARY_READ_CAP)?;
    Some(HookAttention {
        summary: sanitize_attention_summary(&bytes),
        since,
    })
}

pub(crate) fn read_hook_sidecar_prefix_at(
    instance_id: &str,
    directory: &std::path::Path,
    leaf: &str,
    cap: usize,
) -> Option<(Vec<u8>, std::time::SystemTime)> {
    let dir = dir_guard::open_recorded_instance_dir(instance_id, directory).ok()??;
    let modified = dir_guard::metadata_at(dir.as_fd(), leaf)
        .ok()??
        .modified()
        .ok()?;
    let bytes = dir_guard::read_file_at(dir.as_fd(), leaf, cap).ok()??;
    Some((bytes, modified))
}

/// What a waiting agent is asking, from the hook-written `attention` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookAttention {
    /// One line of at most 200 characters, with no control characters.
    pub summary: String,
    /// The file's mtime: when the agent started waiting.
    pub since: std::time::SystemTime,
}

/// The `attention` summary, present only while the hook status is `waiting`.
///
/// The file is sanitized whatever wrote it: invalid UTF-8 is replaced,
/// controls and whitespace runs collapse to one space, and the result is
/// capped at 200 characters, falling back to a fixed summary when empty.
pub fn read_hook_attention(instance_id: &str) -> Option<HookAttention> {
    if read_hook_status(instance_id)? != Status::Waiting {
        return None;
    }
    let dir = dir_guard::open_instance_dir_read_only(instance_id).ok()??;
    let since = dir_guard::metadata_at(dir.as_fd(), "attention")
        .ok()??
        .modified()
        .ok()?;
    let bytes =
        dir_guard::read_file_at(dir.as_fd(), "attention", ATTENTION_SUMMARY_READ_CAP).ok()??;
    Some(HookAttention {
        summary: sanitize_attention_summary(&bytes),
        since,
    })
}

/// Unicode format characters (category Cf): bidi overrides and isolates,
/// zero-width characters, BOM and tags. They are invisible but can disguise
/// the text a model asks the user, so the summary drops them.
fn is_format_char(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

pub(crate) fn sanitize_attention_summary(bytes: &[u8]) -> String {
    let text: String = String::from_utf8_lossy(bytes)
        .chars()
        .filter(|&c| !is_format_char(c))
        .collect();
    let line = text
        .split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let capped: String = line.chars().take(ATTENTION_SUMMARY_MAX_CHARS).collect();
    match capped.trim_end() {
        "" => ATTENTION_SUMMARY_FALLBACK.to_string(),
        summary => summary.to_string(),
    }
}

/// Read the urgent flag from the hook-written `attention.json`.
///
/// See the `attention-urgent` cx-script for the writer contract: `urgent`
/// boolean plus optional `urgent_expires_at` epoch seconds.
pub fn read_hook_urgent(instance_id: &str) -> bool {
    let Ok(Some(dir)) = dir_guard::open_instance_dir_read_only(instance_id) else {
        return false;
    };
    let Ok(Some(bytes)) =
        dir_guard::read_file_at(dir.as_fd(), "attention.json", ATTENTION_FILE_READ_CAP)
    else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    if !value
        .get("urgent")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return false;
    }
    if let Some(exp) = value.get("urgent_expires_at").and_then(|v| v.as_i64()) {
        let now = crate::util::now_secs() as i64;
        if now > exp {
            return false;
        }
    }
    true
}

/// Remove the `status` and `attention` a previous run left, keeping the
/// directory and its identity sidecars. A launch calls this before the agent
/// starts: Claude writes no status on `SessionStart`, so a `waiting` from a
/// crashed pane would otherwise outlive the restart.
pub fn clear_hook_status(instance_id: &str) {
    if let Err(e) = dir_guard::unlink_leaves_via_guard(instance_id, &["status", "attention"]) {
        tracing::warn!(target: "hooks.status",
            "Failed to clear hook status for {}: {}", instance_id, e);
    }
}

/// Remove the hook status directory for a given instance (cleanup on stop/delete).
/// Symlink-safe via `dir_guard::remove_instance_dir` (`unlinkat` walk).
pub fn cleanup_hook_status_dir(instance_id: &str) {
    if let Ok(staged) = super::declared_sandbox_dir(instance_id) {
        if let Err(e) = std::fs::remove_dir_all(&staged) {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(target: "hooks.status",
                    "Failed to remove staged sandbox config {}: {}", staged.display(), e);
            }
        }
    }
    if let Err(e) = dir_guard::remove_instance_dir(instance_id) {
        tracing::warn!(target: "hooks.status",
            "Failed to cleanup hook status dir for {}: {}", instance_id, e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::test_support::BaseGuard;
    use std::os::fd::AsFd;
    use std::time::Duration;

    fn write_status_via_guard(instance_id: &str, content: &str) {
        let dir = dir_guard::open_instance_dir(instance_id).unwrap();
        dir_guard::write_short(dir.as_fd(), "status", content.as_bytes()).unwrap();
    }

    /// Every status token the hook snippets write, a trailing newline, an
    /// unrecognised token, and no file at all.
    #[test]
    #[serial_test::serial(hook_base)]
    fn read_hook_status_maps_only_the_known_tokens() {
        let (_g, _, _tmp) = BaseGuard::ready();
        let cases = [
            ("read_running", Some("running"), Some(Status::Running)),
            ("read_waiting", Some("waiting"), Some(Status::Waiting)),
            ("read_idle", Some("idle"), Some(Status::Idle)),
            ("read_err", Some("error"), Some(Status::Error)),
            ("read_nl", Some("waiting\n"), Some(Status::Waiting)),
            ("read_unexpected", Some("something_else"), None),
            ("read_absent", None, None),
        ];
        for (id, written, expected) in cases {
            if let Some(content) = written {
                write_status_via_guard(id, content);
            }
            assert_eq!(read_hook_status(id), expected, "{id}");
        }
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn test_read_hook_status_age_fresh_after_write() {
        let (_g, _, _tmp) = BaseGuard::ready();
        write_status_via_guard("age_fresh", "running");
        let age = read_hook_status_age("age_fresh").expect("age present after write");
        assert!(
            age < Duration::from_secs(5),
            "just-written status should be fresh, got {age:?}"
        );
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn test_read_hook_status_age_none_when_absent() {
        let (_g, _, _tmp) = BaseGuard::ready();
        assert_eq!(read_hook_status_age("age_absent_instance"), None);
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn clear_hook_status_keeps_identity_and_never_follows_links() {
        let (_g, base, tmp) = BaseGuard::ready();
        let decoy = tmp.path().join("decoy");
        std::fs::write(&decoy, "waiting").unwrap();
        for (id, linked) in [("clear_files", false), ("clear_links", true)] {
            let dir = dir_guard::open_instance_dir(id).unwrap();
            for leaf in ["status", "attention"] {
                if linked {
                    std::os::unix::fs::symlink(&decoy, base.join(id).join(leaf)).unwrap();
                } else {
                    dir_guard::write_short(dir.as_fd(), leaf, b"waiting").unwrap();
                }
            }
            dir_guard::write_short(dir.as_fd(), "session_id", b"sid").unwrap();
            dir_guard::write_short(dir.as_fd(), "session_path", b"/p").unwrap();

            clear_hook_status(id);
            let mut left: Vec<_> = std::fs::read_dir(base.join(id))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            left.sort();
            assert_eq!(left, ["session_id", "session_path"], "{id}");
        }
        assert_eq!(std::fs::read_to_string(&decoy).unwrap(), "waiting");
        clear_hook_status("clear_absent");
        clear_hook_status("../escape");
        assert!(!base.join("clear_absent").exists());
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn test_cleanup_existing_dir() {
        let (_g, base, _tmp) = BaseGuard::ready();
        write_status_via_guard("cleanup_existing", "running");
        let dir = base.join("cleanup_existing");
        assert!(dir.exists());
        cleanup_hook_status_dir("cleanup_existing");
        assert!(!dir.exists());
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn test_ensure_instance_dir_path_resolves_symlinked_prefix() {
        // #3240: podman machine shares host paths under their real
        // paths (/private, not /tmp) inside the VM, so the bind-mount source
        // handed to the runtime must be canonically resolved.
        use tempfile::TempDir;
        let cases = [
            ("symlinked base prefix resolves to the real path", true),
            (
                "already-real base prefix is passed through unchanged",
                false,
            ),
        ];
        for (label, symlinked) in cases {
            let tmp = TempDir::new().unwrap();
            let real_parent = tmp.path().join("real-parent");
            std::fs::create_dir(&real_parent).unwrap();
            let base = if symlinked {
                let link_parent = tmp.path().join("via-symlink");
                std::os::unix::fs::symlink(&real_parent, &link_parent).unwrap();
                link_parent.join("aoe-hooks")
            } else {
                real_parent.join("aoe-hooks")
            };
            let _g = BaseGuard::with_base(base.clone());
            let got = crate::hooks::ensure_instance_dir_path("pathres")
                .expect("instance dir must verify-and-create");
            let want = std::fs::canonicalize(&base).unwrap().join("pathres");
            assert_eq!(got, want, "{label}");
        }
    }

    fn write_attention_json(instance_id: &str, body: &str) {
        let dir = dir_guard::open_instance_dir(instance_id).unwrap();
        dir_guard::write_short(dir.as_fd(), "attention.json", body.as_bytes()).unwrap();
    }

    /// The flag holds only while it is set and unexpired; an absent or
    /// unparseable `attention.json` reads as not urgent.
    #[test]
    #[serial_test::serial(hook_base)]
    fn read_hook_urgent_holds_only_for_a_live_flag() {
        let (_g, _, _tmp) = BaseGuard::ready();
        let future = format!(
            r#"{{"urgent":true,"urgent_expires_at":{}}}"#,
            crate::util::now_secs() + 3600
        );
        let cases = [
            (
                "urgent_true",
                Some(r#"{"urgent":true,"urgent_reason":"x"}"#),
                true,
            ),
            ("urgent_future", Some(future.as_str()), true),
            ("urgent_missing", Some(r#"{"tier":0}"#), false),
            ("urgent_bad_json", Some("{ this is not json"), false),
            (
                "urgent_expired",
                Some(r#"{"urgent":true,"urgent_expires_at":1}"#),
                false,
            ),
            ("urgent_no_file", None, false),
        ];
        for (id, body, expected) in cases {
            if let Some(body) = body {
                write_attention_json(id, body);
            }
            assert_eq!(read_hook_urgent(id), expected, "{id}");
        }
    }

    /// The summary is read only under a `waiting` status, dated by the file's
    /// mtime, and always sanitized: whatever wrote it, the result is one line
    /// of at most 200 characters with no controls.
    #[test]
    #[serial_test::serial(hook_base)]
    fn read_hook_attention_is_gated_on_waiting_and_always_sanitized() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let mut hostile = b"  Deploy\x00now?\r\n\x1b[31m\t\xff\xfe".to_vec();
        hostile.extend_from_slice("\u{85}\u{2028}é".repeat(300).as_bytes());
        hostile.extend_from_slice(&[b'z'; 4096]);
        let disguised = "Ship \u{202e}gnp.exe\u{2066} now\u{200b}?\u{feff}\u{e0041}";
        let cases: [(&str, &str, Option<&[u8]>, Option<String>); 8] = [
            (
                "att_format",
                "waiting",
                Some(disguised.as_bytes()),
                Some("Ship gnp.exe now?".into()),
            ),
            (
                "att_plain",
                "waiting",
                Some(b"Ship it?"),
                Some("Ship it?".into()),
            ),
            ("att_absent", "waiting", None, None),
            ("att_running", "running", Some(b"Ship it?"), None),
            ("att_idle", "idle", Some(b"Ship it?"), None),
            (
                "att_empty",
                "waiting",
                Some(b" \n\t\x07 "),
                Some("Waiting for your answer".into()),
            ),
            (
                "att_collapsed",
                "waiting",
                Some(b"a \n\n  b\x7fc"),
                Some("a b c".into()),
            ),
            (
                "att_hostile",
                "waiting",
                Some(&hostile),
                Some(
                    format!("Deploy now? [31m \u{fffd}\u{fffd} {}", "é ".repeat(300))
                        .chars()
                        .take(200)
                        .collect::<String>()
                        .trim_end()
                        .to_string(),
                ),
            ),
        ];
        for (id, status, attention, expected) in cases {
            write_status_via_guard(id, status);
            if let Some(bytes) = attention {
                let dir = dir_guard::open_instance_dir(id).unwrap();
                dir_guard::write_short(dir.as_fd(), "attention", bytes).unwrap();
            }
            let got = read_hook_attention(id);
            assert_eq!(got.as_ref().map(|a| a.summary.clone()), expected, "{id}");
            if let Some(got) = got {
                assert!(got.summary.chars().count() <= 200, "{id}");
                assert!(!got.summary.chars().any(char::is_control), "{id}");
                assert!(!got.summary.chars().any(is_format_char), "{id}");
                let mtime = std::fs::metadata(base.join(id).join("attention"))
                    .unwrap()
                    .modified()
                    .unwrap();
                assert_eq!(got.since, mtime, "{id}");
            }
        }
    }

    /// A sandboxed Pi's files are read through the anchored sandbox store: no
    /// symlink anywhere on the path, regular files only, bounded, and parsed
    /// and sanitized exactly like the host's.
    #[test]
    fn sandbox_hook_files_read_through_the_anchored_store() {
        use crate::session::SessionSidecarSource;
        let tmp = tempfile::TempDir::new().unwrap();
        let store = tmp.path().join("store");
        let id = "sbx_pi";
        let dir = store.join("aoe-session").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let source = SessionSidecarSource::SandboxDir(dir.clone());
        let observe = || read_hook_observation_from(&source, id);

        assert_eq!(observe(), None, "no status file");
        for (written, expected) in [
            ("running", Some(Status::Running)),
            ("waiting\n", Some(Status::Waiting)),
            ("idle", Some(Status::Idle)),
            ("bogus", None),
        ] {
            std::fs::write(dir.join("status"), written).unwrap();
            assert_eq!(observe().map(|(status, _)| status), expected, "{written:?}");
        }
        std::fs::write(dir.join("status"), "waiting").unwrap();
        let (_, age) = observe().unwrap();
        assert!(
            age.is_some_and(|age| age < Duration::from_secs(5)),
            "{age:?}"
        );

        assert_eq!(
            read_hook_attention_from(&source, id),
            None,
            "no attention file"
        );
        let mut hostile = "Ship \u{202e}it\u{2066}\n\tnow?".as_bytes().to_vec();
        hostile.extend_from_slice(&[b'z'; 8192]);
        std::fs::write(dir.join("attention"), &hostile).unwrap();
        let attention = read_hook_attention_from(&source, id).expect("attention while waiting");
        assert!(
            attention.summary.starts_with("Ship it now?zzz"),
            "{}",
            attention.summary
        );
        assert_eq!(
            attention.summary.chars().count(),
            200,
            "an oversized file is read capped"
        );
        let mtime = std::fs::metadata(dir.join("attention"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(attention.since, mtime);
        std::fs::write(dir.join("status"), "running").unwrap();
        assert_eq!(
            read_hook_attention_from(&source, id),
            None,
            "attention is gated on waiting"
        );

        let other = SessionSidecarSource::SandboxDir(store.join("aoe-session").join("other"));
        assert_eq!(
            read_hook_observation_from(&other, id),
            None,
            "a source for another id"
        );

        std::fs::write(tmp.path().join("decoy"), "waiting").unwrap();
        std::fs::remove_file(dir.join("status")).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("decoy"), dir.join("status")).unwrap();
        assert_eq!(observe(), None, "a symlinked status leaf");
        std::fs::remove_file(dir.join("status")).unwrap();
        std::fs::create_dir(dir.join("status")).unwrap();
        assert_eq!(observe(), None, "a status that is not a regular file");
        std::fs::remove_dir(dir.join("status")).unwrap();

        let foreign = tmp.path().join("foreign");
        std::fs::create_dir_all(foreign.join(id)).unwrap();
        std::fs::write(foreign.join(id).join("status"), "waiting").unwrap();
        std::fs::remove_dir_all(store.join("aoe-session")).unwrap();
        std::os::unix::fs::symlink(&foreign, store.join("aoe-session")).unwrap();
        assert_eq!(observe(), None, "a symlinked aoe-session ancestor");
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn a_recorded_host_hook_dir_reads_the_same_way() {
        let (_g, base, _tmp) = BaseGuard::ready();
        write_status_via_guard("host_rec", "waiting");
        let dir = dir_guard::open_instance_dir("host_rec").unwrap();
        dir_guard::write_short(dir.as_fd(), "attention", b"Ship\nit?").unwrap();
        let source = crate::session::SessionSidecarSource::HostHooks(base.join("host_rec"));
        let (status, age) = read_hook_observation_from(&source, "host_rec").unwrap();
        assert_eq!(status, Status::Waiting);
        assert!(age.is_some());
        assert_eq!(
            read_hook_attention_from(&source, "host_rec").map(|a| a.summary),
            Some("Ship it?".to_string())
        );
        assert_eq!(read_hook_observation_from(&source, "other"), None);
    }

    fn write_session_id_sidecar(instance_id: &str, content: &str) {
        let dir = dir_guard::open_instance_dir(instance_id).unwrap();
        dir_guard::write_atomic(dir.as_fd(), "session_id", content.as_bytes()).unwrap();
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn test_read_hook_session_id() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let maximum = "x".repeat(crate::session::capture::MAX_SESSION_ID_LEN);
        let too_long = "x".repeat(crate::session::capture::MAX_SESSION_ID_LEN + 1);
        let oversized_with_whitespace = format!("{maximum}  ");
        // Past the old 128-byte read window, so a truncated prefix would pass (#3678).
        let untruncated = format!("{}suffix", "x".repeat(128));
        let cases: [(&str, Option<String>, Option<&str>); 9] = [
            ("sid_fresh", Some(uuid.into()), Some(uuid)),
            ("sid_absent", None, None),
            ("sid_trim", Some(format!("{uuid}\n")), Some(uuid)),
            (
                "sid_opaque",
                Some("conversation_opaque.123".into()),
                Some("conversation_opaque.123"),
            ),
            ("sid_maximum", Some(maximum.clone()), Some(maximum.as_str())),
            ("sid_too_long", Some(too_long), None),
            ("sid_oversized_ws", Some(oversized_with_whitespace), None),
            (
                "sid_no_truncation",
                Some(untruncated.clone()),
                Some(untruncated.as_str()),
            ),
            ("sid_garbage", Some("unsafe id;".into()), None),
        ];
        for (id, written, expected) in cases {
            if let Some(content) = written {
                write_session_id_sidecar(id, &content);
            }
            assert_eq!(read_hook_session_id(id).as_deref(), expected, "{id}");
        }

        write_session_id_sidecar("sid_stale", uuid);
        let stale = std::time::SystemTime::now() - Duration::from_secs(10 * 60);
        std::fs::File::options()
            .write(true)
            .open(base.join("sid_stale").join("session_id"))
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(stale))
            .unwrap();
        assert_eq!(read_hook_session_id("sid_stale"), None);
    }

    #[test]
    #[serial_test::serial(hook_base)]
    fn unsafe_ids_never_reach_the_filesystem() {
        let (_g, base, _tmp) = BaseGuard::ready();
        let escape = base.join("..").join("etc_probe");
        std::fs::create_dir_all(&escape).unwrap();
        std::fs::write(escape.join("status"), "running").unwrap();
        for id in ["../etc_probe", "", "foo/bar"] {
            assert!(hook_status_dir(id).is_err(), "{id:?}");
            assert_eq!(read_hook_status(id), None, "{id:?}");
            assert_eq!(read_hook_session_id(id), None, "{id:?}");
            assert!(!read_hook_urgent(id), "{id:?}");
            cleanup_hook_status_dir(id);
        }
        assert!(escape.join("status").exists(), "cleanup must not escape");
        std::fs::remove_dir_all(&escape).unwrap();
    }
}
