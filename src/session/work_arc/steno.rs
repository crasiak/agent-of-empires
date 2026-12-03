//! The stenographer's derived arc: `<live>/<profile>/<harness>/<session>/derive/arc.json`,
//! written beside the session's record without a model call (attic CRA-1821).

use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::path::{Path, PathBuf};

const MAX_FILE_BYTES: u64 = 64 * 1024;
/// `state.json` is a handful of counters (about 1.5 KiB in practice); the same cap as the arc.
const MAX_STATE_BYTES: u64 = 64 * 1024;
const ARC_VERSION: u32 = 2;
const MAX_LINES_BYTES: usize = 2048;
const MAX_LINES_WORDS: usize = 120;

/// The four lines in display order; each is cited statements or "Unknown".
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArcLines {
    pub goal: String,
    pub recent: String,
    pub pending: String,
    pub notes: String,
}

impl ArcLines {
    fn validate(raw: serde_json::Value) -> Option<Self> {
        if raw.to_string().len() > MAX_LINES_BYTES {
            return None;
        }
        let lines: Self = serde_json::from_value(raw).ok()?;
        let fields = lines.labelled();
        let words: usize = fields
            .iter()
            .map(|(_, v)| v.split_whitespace().count())
            .sum();
        (words <= MAX_LINES_WORDS
            && fields
                .iter()
                .all(|(_, v)| !v.trim().is_empty() && !v.chars().any(|c| c.is_control())))
        .then_some(lines)
    }

    pub(crate) fn labelled(&self) -> [(&'static str, &str); 4] {
        [
            ("Goal", self.goal.as_str()),
            ("Recent", self.recent.as_str()),
            ("Pending", self.pending.as_str()),
            ("Notes", self.notes.as_str()),
        ]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StenoArc {
    pub lines: ArcLines,
    /// The record's own stamp, for example "covered through w31 (turns 301-310); reduced w1-w31".
    pub covered: String,
    /// When the file was written.
    pub at: DateTime<Utc>,
    /// The file's own `generated_at` stamp; `None` when absent or unparsable. It is tolerated
    /// rather than required so a bad stamp never rejects an otherwise valid arc.
    /// Kept in this struct so it is only reachable through [`arc`], for the conversation it
    /// was read for.
    pub generated_at: Option<DateTime<Utc>>,
    /// Covers every turn the record knows: the arc's last covered turn is at least the
    /// record's turn count. The transcript file's mtime says nothing here: Claude Code
    /// appends housekeeping records (`session-owner`, `mode`, `queue-operation`) to the
    /// `.jsonl` days after the last real turn (attic CRA-1822).
    pub current: bool,
    pub path: PathBuf,
}

/// A stamp this far ahead of `now` is treated as clock skew and reads "just now"; further
/// ahead it is not believable and no age is shown.
const FUTURE_SKEW_SECS: i64 = 60;

/// How long ago `generated_at` was at `now`, compactly: "just now" (under a minute, or up to
/// [`FUTURE_SKEW_SECS`] ahead), "N min ago", "N h ago", "N d ago". `None` when there is no stamp
/// or it lies further in the future than the skew allows.
pub(crate) fn humanize_age(
    generated_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<String> {
    let secs = now.signed_duration_since(generated_at?).num_seconds();
    if secs < -FUTURE_SKEW_SECS {
        return None;
    }
    Some(match secs {
        ..60 => "just now".to_string(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86400 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86400),
    })
}

impl StenoArc {
    /// The arc's age at `now` (the caller's clock, so it advances at render time).
    pub(crate) fn age(&self, now: DateTime<Utc>) -> Option<String> {
        humanize_age(self.generated_at, now)
    }

    pub(crate) fn status(&self) -> super::ArcStatus {
        if self.current {
            super::ArcStatus::Current
        } else {
            super::ArcStatus::Stale
        }
    }

    /// The record directory `derive/arc.json` sits in.
    fn record(&self) -> Option<&Path> {
        self.path.parent()?.parent()
    }

    /// The popup text for the cited windows, in order; an unreadable window says so.
    pub(crate) fn windows_text(&self, windows: &[u32]) -> String {
        let mut out = Vec::new();
        for &window in windows {
            match self.record().and_then(|record| read_window(record, window)) {
                Some(view) => out.push(view.text()),
                None => out.push(format!("w{window}: not readable in the record")),
            }
        }
        out.join("\n\n────────\n\n")
    }

    /// The record's events for the cited windows' turns, oldest first, from `events.jsonl`:
    /// the session as the stenographer normalised it, the same for every harness.
    pub(crate) fn transcript_text(&self, windows: &[u32]) -> String {
        use std::io::BufRead;
        let Some(record) = self.record() else {
            return "The record is not readable.".into();
        };
        let spans: Vec<_> = windows
            .iter()
            .filter_map(|&w| Some((w, read_window(record, w)?.turns?)))
            .collect();
        if spans.is_empty() {
            return "No turn range is recorded for these windows.".into();
        }
        let last_turn = spans.iter().map(|(_, (_, hi))| *hi).max().unwrap_or(0);
        let Ok(file) = std::fs::File::open(record.join("events.jsonl")) else {
            return "events.jsonl is not readable in the record.".into();
        };
        let mut out = String::new();
        let mut current = None;
        for line in std::io::BufReader::new(file).lines().map_while(Result::ok) {
            let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let Some(turn) = event["turn"].as_u64() else {
                continue;
            };
            if turn > last_turn {
                break;
            }
            let Some(&(window, _)) = spans
                .iter()
                .find(|(_, (lo, hi))| (*lo..=*hi).contains(&turn))
            else {
                continue;
            };
            if out.len() > MAX_TRANSCRIPT_BYTES {
                out.push_str(
                    "\n… later events left out; the full text is in the record's events.jsonl\n",
                );
                break;
            }
            if current != Some(window) {
                current = Some(window);
                let (lo, hi) = spans.iter().find(|(w, _)| *w == window).unwrap().1;
                out.push_str(&format!("\n── w{window} · turns {lo}-{hi} ──\n"));
            }
            let time = event["ts"]
                .as_str()
                .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
                .map(|ts| {
                    ts.with_timezone(&chrono::Local)
                        .format("%H:%M:%S")
                        .to_string()
                })
                .unwrap_or_else(|| "--:--:--".into());
            let kind = event["kind"].as_str().unwrap_or("event").replace('_', " ");
            let error = if event["is_error"].as_bool() == Some(true) {
                " (error)"
            } else {
                ""
            };
            let text = event["text"].as_str().unwrap_or("").trim();
            let shown: String = text.chars().take(MAX_EVENT_CHARS).collect();
            let more = text.chars().count().saturating_sub(MAX_EVENT_CHARS);
            out.push_str(&format!(
                "\n[{time}] turn {turn} · {kind}{error}\n{shown}\n"
            ));
            if more > 0 {
                out.push_str(&format!("… {more} more characters\n"));
            }
        }
        if out.is_empty() {
            return "No events are recorded for these turns.".into();
        }
        out.trim_start().to_string()
    }
}

const MAX_EVENT_CHARS: usize = 1500;
const MAX_TRANSCRIPT_BYTES: usize = 256 * 1024;

const MAX_WINDOW_BYTES: u64 = 512 * 1024;
/// Maximum windows expanded per citation range.
const MAX_CITED_WINDOWS: u32 = 50;

static CITE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    let one = r"w\d+(?:\s*[-–]\s*w?\d+)?";
    regex::Regex::new(&format!(r"\[\s*({one}(?:\s*,\s*{one})*)\s*\]")).unwrap()
});

/// The cites in `text`: each one's byte span and the windows it names, ranges expanded.
pub(crate) fn cite_spans(text: &str) -> Vec<(std::ops::Range<usize>, Vec<u32>)> {
    CITE.captures_iter(text)
        .map(|caps| {
            let mut windows = Vec::new();
            for part in caps[1].split(',') {
                let digits = |s: &str| s.trim().trim_start_matches('w').parse::<u32>().ok();
                let (lo, hi) = match part.split_once(['-', '–']) {
                    Some((a, b)) => (digits(a), digits(b)),
                    None => (digits(part), digits(part)),
                };
                if let (Some(lo), Some(hi)) = (lo, hi) {
                    let (lo, hi) = (lo.min(hi), lo.max(hi));
                    windows.extend(lo..=hi.min(lo.saturating_add(MAX_CITED_WINDOWS - 1)));
                }
            }
            windows.dedup();
            (caps.get(0).unwrap().range(), windows)
        })
        .collect()
}

/// One landed window of the record, as the stenographer wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowView {
    pub window: u32,
    pub turns: Option<(u64, u64)>,
    pub partial: bool,
    pub narrative: String,
    /// Checked statements under each heading, in the window's order.
    pub statements: Vec<(&'static str, Vec<String>)>,
    /// Statements left out because their check did not pass.
    pub unchecked: usize,
}

impl WindowView {
    fn text(&self) -> String {
        let turns = self
            .turns
            .map(|(a, b)| format!(" · turns {a}-{b}"))
            .unwrap_or_default();
        let partial = if self.partial { " (partial)" } else { "" };
        let mut out = format!("w{}{turns}{partial}\n\n{}\n", self.window, self.narrative);
        for (heading, items) in &self.statements {
            out.push_str(&format!("\n{heading}:\n"));
            for item in items {
                out.push_str(&format!("- {item}\n"));
            }
        }
        if self.unchecked > 0 {
            out.push_str(&format!(
                "\n{} statement(s) left out: their check did not pass.\n",
                self.unchecked
            ));
        }
        out
    }
}

pub(crate) fn read_window(record: &Path, window: u32) -> Option<WindowView> {
    let file = std::fs::File::open(record.join(format!("windows/{window:02}.json"))).ok()?;
    if file.metadata().ok()?.len() > MAX_WINDOW_BYTES {
        return None;
    }
    let doc: serde_json::Value = serde_json::from_reader(std::io::BufReader::new(file)).ok()?;
    if doc.get("window")?.as_u64()? != u64::from(window) {
        return None;
    }
    let turns = doc.get("turns").and_then(|t| {
        let t = t.as_array()?;
        Some((t.first()?.as_u64()?, t.last()?.as_u64()?))
    });
    let mut unchecked = 0;
    let mut statements = Vec::new();
    for (key, heading) in [
        ("intent", "Intent"),
        ("progress", "Progress"),
        ("decisions", "Decisions"),
        ("unresolved", "Unresolved"),
        ("next", "Next"),
    ] {
        let mut items = Vec::new();
        for st in doc["fields"][key].as_array().into_iter().flatten() {
            let text = st["text"].as_str().unwrap_or("").trim();
            let ok = st["verdicts"]
                .as_array()
                .is_some_and(|v| v.len() == 1 && v[0] == "ok");
            // "None." is how the model fills an empty field.
            if text.is_empty() || matches!(text.trim_end_matches('.'), "None" | "none" | "N/A") {
                continue;
            }
            if ok {
                items.push(text.to_string());
            } else {
                unchecked += 1;
            }
        }
        if !items.is_empty() {
            statements.push((heading, items));
        }
    }
    Some(WindowView {
        window,
        turns,
        partial: doc["partial"].as_bool().unwrap_or(false),
        narrative: doc["narrative"].as_str().unwrap_or("").trim().to_string(),
        statements,
        unchecked,
    })
}

#[derive(Deserialize)]
struct ArcFile {
    arc_version: u32,
    arc: serde_json::Value,
    covered: Covered,
    /// ISO 8601 with offset. Taken as any JSON value so a malformed stamp never rejects the file.
    #[serde(default)]
    generated_at: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Covered {
    text: String,
    session_id: Option<String>,
    /// `[first, last]` turn of the last window the arc covers.
    turns: Option<Vec<u64>>,
}

/// The keys of the record's `state.json` the arc's freshness depends on.
#[derive(Deserialize)]
struct RecordState {
    /// Real turns in the transcript at the last sweep (housekeeping records do not count).
    turns: Option<u64>,
}

/// The stenographer's harness directory for an AoE tool, wrapped tools (`claude-hr`) included.
const HARNESSES: [&str; 3] = ["claude", "pi", "codex"];

fn harness(tool: &str) -> Option<&'static str> {
    HARNESSES.into_iter().find(|name| {
        tool.strip_prefix(name)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
    })
}

/// One path segment the stenographer accepts as a session id; never `.` or `..`.
fn valid_session_id(id: &str) -> bool {
    id.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// Whether the session can have a record: a recorded harness and a native conversation id.
pub(crate) fn readable(session: &crate::session::Instance) -> bool {
    ArcKey::of(session).is_some()
}

/// The conversation an arc belongs to: the stenographer's harness directory and the native
/// conversation id. An arc read for one key is never shown for another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArcKey {
    harness: &'static str,
    session_id: String,
}

impl ArcKey {
    /// The key of the session's current conversation, when it can have a record.
    pub(crate) fn of(session: &crate::session::Instance) -> Option<Self> {
        let harness = harness(&session.tool)?;
        let session_id = session
            .agent_session_id
            .as_deref()
            .filter(|id| valid_session_id(id))?;
        Some(Self {
            harness,
            session_id: session_id.to_owned(),
        })
    }
}

/// One row's in-memory arc, tagged with the conversation it was read for. In memory only,
/// never persisted.
///
/// The invariant: whatever copies, reloads, merges or rewrites a row (a snapshot reload that
/// clones the local row and then overwrites `agent_session_id`, a successor binding, a restart,
/// an in-place mutation), an arc is only reachable through [`arc`], which returns it only
/// while its key equals the row's current [`ArcKey`]. A slot left over from another
/// conversation is therefore unshowable, not merely cleared somewhere: no caller has to
/// remember to drop it. The inner state is private to this module for that reason.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StenoSlot(Option<Cached>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Cached {
    key: ArcKey,
    /// The last good arc for `key`; `None` when the last lookup found no file.
    arc: Option<Box<StenoArc>>,
    /// The last lookup for `key` found a file it could not read or validate.
    read_failed: bool,
}

impl StenoSlot {
    fn for_key(&self, key: Option<&ArcKey>) -> Option<&Cached> {
        self.0.as_ref().filter(|cached| Some(&cached.key) == key)
    }
}

/// The arc to show for the session: only one read for its current conversation.
pub(crate) fn arc(session: &crate::session::Instance) -> Option<&StenoArc> {
    session
        .steno
        .for_key(ArcKey::of(session).as_ref())?
        .arc
        .as_deref()
}

/// The shown arc is the last good one, kept because the latest read of its file failed.
pub(crate) fn read_failed(session: &crate::session::Instance) -> bool {
    session
        .steno
        .for_key(ArcKey::of(session).as_ref())
        .is_some_and(|cached| cached.read_failed)
}

/// The session's current conversation has been looked up at least once. False for a row the
/// sweep has not reached, and for a row whose conversation id changed since its last lookup.
pub(crate) fn checked(session: &crate::session::Instance) -> bool {
    session
        .steno
        .for_key(ArcKey::of(session).as_ref())
        .is_some()
}

/// Looks the session's current conversation up under `root` and stores the result in its
/// slot. A file that exists but cannot be read keeps the last good arc for the same
/// conversation, marked stale and `read_failed` at once, so it is never called current after
/// a failed read; it stays until the file reads again or disappears (the band keeps its height
/// meanwhile). An arc for another conversation is never kept. True when the slot changed.
pub(crate) fn refresh(session: &mut crate::session::Instance, root: &Path) -> bool {
    refresh_with(session, |key| lookup(root, key.harness, &key.session_id))
}

/// [`refresh`] against a listing of the live root taken once for a pass over many rows.
pub(crate) fn refresh_listed(session: &mut crate::session::Instance, live: &LiveListing) -> bool {
    refresh_with(session, |key| live.lookup(key))
}

fn refresh_with(
    session: &mut crate::session::Instance,
    lookup: impl FnOnce(&ArcKey) -> Lookup,
) -> bool {
    let next = ArcKey::of(session).map(|key| {
        let kept = session
            .steno
            .for_key(Some(&key))
            .and_then(|c| c.arc.clone());
        match lookup(&key) {
            Lookup::Found(arc) => Cached {
                key,
                arc: Some(Box::new(arc)),
                read_failed: false,
            },
            Lookup::Gone => Cached {
                key,
                arc: None,
                read_failed: false,
            },
            Lookup::Unreadable => Cached {
                key,
                arc: kept.map(|mut arc| {
                    arc.current = false;
                    arc
                }),
                read_failed: true,
            },
        }
    });
    let changed = session.steno.0 != next;
    session.steno.0 = next;
    changed
}

/// Puts `arc` in the slot for the session's current conversation, as a successful read would.
#[cfg(test)]
pub(crate) fn set_for_test(session: &mut crate::session::Instance, arc: Option<StenoArc>) {
    session.steno.0 = ArcKey::of(session).map(|key| Cached {
        key,
        arc: arc.map(Box::new),
        read_failed: false,
    });
}

/// Puts `arc` in the slot as a failed read of the current conversation leaves it.
#[cfg(test)]
pub(crate) fn set_failed_for_test(session: &mut crate::session::Instance, arc: StenoArc) {
    session.steno.0 = ArcKey::of(session).map(|key| Cached {
        key,
        arc: Some(Box::new(arc)),
        read_failed: true,
    });
}

/// Opens `path` only if it is a regular file (a symlink to one is fine) of at most `cap`
/// bytes, and reads it whole. A FIFO, socket or device named like a record file would block
/// or stream forever in `open`/`read` on the UI thread, so it is refused: the path is
/// stat-ed first, opened non-blocking, and the opened descriptor checked again (a file swapped
/// in between is caught there). The read itself is capped too, in case the file grows.
fn read_capped(path: &Path, cap: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let regular = |meta: std::fs::Metadata| meta.is_file() && meta.len() <= cap;
    if !regular(std::fs::metadata(path).ok()?) {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    if !regular(file.metadata().ok()?) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(cap + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= cap).then_some(bytes)
}

pub(crate) fn live_root() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".local/share/steno-replay/live"))
}

/// What a lookup of the session's `derive/arc.json` found.
#[derive(Debug)]
pub(crate) enum Lookup {
    /// The newest file under any profile parsed and validated.
    Found(StenoArc),
    /// The newest file exists but could not be read or validated, for example mid-write.
    Unreadable,
    /// No profile has an arc file for the session.
    Gone,
}

/// The newest valid `derive/arc.json` for the session under any profile in `root`.
#[cfg(test)]
pub(crate) fn read(root: &Path, tool: &str, session_id: &str) -> Option<StenoArc> {
    match lookup(root, tool, session_id) {
        Lookup::Found(arc) => Some(arc),
        Lookup::Unreadable | Lookup::Gone => None,
    }
}

/// Like [`read`], but tells an unreadable file apart from an absent one, so a caller can keep
/// its last good arc across a transient failure and drop it only when the file is gone.
pub(crate) fn lookup(root: &Path, tool: &str, session_id: &str) -> Lookup {
    let Some(harness) = harness(tool) else {
        return Lookup::Gone;
    };
    if !valid_session_id(session_id) {
        return Lookup::Gone;
    }
    let Ok(profiles) = std::fs::read_dir(root) else {
        return Lookup::Gone;
    };
    newest(
        profiles
            .flatten()
            .map(|profile| profile.path().join(harness).join(session_id)),
        session_id,
    )
}

/// The newest of the candidate record directories by `derive/arc.json` mtime, loaded. Shared
/// by the per-row lookup and the listed one, so both pick the same record.
fn newest(records: impl Iterator<Item = PathBuf>, session_id: &str) -> Lookup {
    let newest = records
        .filter_map(|record| {
            let modified = std::fs::metadata(record.join("derive/arc.json"))
                .ok()?
                .modified()
                .ok()?;
            Some((DateTime::<Utc>::from(modified), record))
        })
        .max();
    match newest {
        None => Lookup::Gone,
        Some((at, record)) => {
            load(&record, session_id, at).map_or(Lookup::Unreadable, Lookup::Found)
        }
    }
}

/// The live root listed once: each profile folder and the conversation ids under each of
/// its harness folders. A pass over many rows resolves every row against it, so it costs one
/// listing of the root and of each profile's harness folders, then one `stat` per profile
/// that actually holds the row's id, instead of a root listing and a `stat` per profile for
/// every row. Resolves exactly as [`lookup`] would at the moment of listing.
pub(crate) struct LiveListing {
    profiles: Vec<(
        PathBuf,
        std::collections::HashMap<&'static str, std::collections::HashSet<std::ffi::OsString>>,
    )>,
}

impl LiveListing {
    /// Lists `root`. An unreadable or missing root lists as empty: every row resolves to
    /// `Gone`, as the per-row lookup does.
    pub(crate) fn list(root: &Path) -> Self {
        let profiles = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|profile| {
                let path = profile.path();
                let harnesses = HARNESSES
                    .into_iter()
                    .filter_map(|harness| {
                        let ids = std::fs::read_dir(path.join(harness))
                            .ok()?
                            .flatten()
                            .map(|entry| entry.file_name())
                            .collect();
                        Some((harness, ids))
                    })
                    .collect();
                (path, harnesses)
            })
            .collect();
        Self { profiles }
    }

    fn lookup(&self, key: &ArcKey) -> Lookup {
        let id = std::ffi::OsStr::new(&key.session_id);
        newest(
            self.profiles
                .iter()
                .filter(|(_, harnesses)| {
                    harnesses
                        .get(key.harness)
                        .is_some_and(|ids| ids.contains(id))
                })
                .map(|(profile, _)| profile.join(key.harness).join(&key.session_id)),
            &key.session_id,
        )
    }
}

fn load(record: &Path, session_id: &str, at: DateTime<Utc>) -> Option<StenoArc> {
    let path = record.join("derive/arc.json");
    let doc: ArcFile = serde_json::from_slice(&read_capped(&path, MAX_FILE_BYTES)?).ok()?;
    if doc.arc_version != ARC_VERSION
        || doc
            .covered
            .session_id
            .as_deref()
            .is_some_and(|id| id != session_id)
    {
        return None;
    }
    let lines = ArcLines::validate(doc.arc)?;
    let covered_through = doc
        .covered
        .turns
        .as_deref()
        .and_then(|turns| turns.last().copied());
    // An unreadable or oversized state.json only means freshness cannot be shown: not current.
    let recorded = read_capped(&record.join("state.json"), MAX_STATE_BYTES)
        .and_then(|raw| serde_json::from_slice::<RecordState>(&raw).ok())
        .and_then(|state| state.turns);
    Some(StenoArc {
        lines,
        covered: doc.covered.text,
        at,
        generated_at: doc
            .generated_at
            .as_ref()
            .and_then(|v| v.as_str())
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc)),
        current: matches!((covered_through, recorded), (Some(through), Some(turns)) if through >= turns),
        path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    const ARC: &str = r#"{"goal":"Ship the reducer [w5]","recent":"Ran the suite [w6]","pending":"Deploy [w6]","notes":"Unknown"}"#;

    /// A record whose `state.json` counts `turns` real turns, as the sweeper writes it.
    fn record(root: &Path, profile: &str, harness: &str, sid: &str, turns: u64) -> PathBuf {
        let record = root.join(profile).join(harness).join(sid);
        std::fs::create_dir_all(record.join("derive")).unwrap();
        set_turns(&record, turns);
        record
    }

    fn set_turns(record: &Path, turns: u64) {
        std::fs::write(
            record.join("state.json"),
            serde_json::json!({ "state_version": 1, "turns": turns, "windows_done": 5,
                                "transcript": record.join("t.jsonl") })
            .to_string(),
        )
        .unwrap();
    }

    fn write_arc(record: &Path, body: &str, modified: SystemTime) {
        let path = record.join("derive/arc.json");
        std::fs::write(&path, body).unwrap();
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }

    /// An arc covering turns 51-53 of `sid`.
    fn doc(sid: &str, arc: &str) -> String {
        format!(
            r#"{{"arc_version":2,"arc":{arc},"covered":{{"session_id":"{sid}","text":"covered through w6 (turns 51-53, partial); reduced w1-w6","window":6,"turns":[51,53],"partial":true}},"words":11}}"#
        )
    }

    #[test]
    fn reads_the_newest_record_and_compares_it_with_the_record_turns() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let now = SystemTime::now();
        let old = record(root, "work", "pi", "s1", 53);
        let new = record(root, "personal", "pi", "s1", 54);
        write_arc(&old, &doc("s1", ARC), now - Duration::from_secs(60));
        write_arc(
            &new,
            &doc("s1", &ARC.replace("Ship", "Land")),
            now - Duration::from_secs(5),
        );

        let stale = read(root, "pi-hr", "s1").unwrap();
        assert_eq!(stale.lines.goal, "Land the reducer [w5]");
        assert_eq!(stale.path, new.join("derive/arc.json"));
        assert!(stale.covered.starts_with("covered through w6"));
        assert_eq!(stale.status(), super::super::ArcStatus::Stale);
        assert!(
            !stale.current,
            "the record has a turn the arc does not cover"
        );

        set_turns(&new, 53);
        assert!(read(root, "pi", "s1").unwrap().current);
    }

    /// Claude Code appends housekeeping records to the transcript long after the last real
    /// turn. The sweeper reads it, keeps the turn count, and rewrites state.json; the arc
    /// still covers every real turn, so it is Current. A real turn makes it Stale.
    #[test]
    fn housekeeping_appended_to_the_transcript_does_not_make_the_arc_stale() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let record = record(root, "personal", "claude", "s1", 53);
        let transcript = record.join("t.jsonl");
        let turn = |role: &str, i: u64| {
            serde_json::json!({"type": role, "timestamp": format!("2026-11-23T12:0{}:00Z", i % 10),
                               "message": {"role": role, "content": "…"}})
            .to_string()
                + "\n"
        };
        let mut lines: String = (1..=53)
            .map(|i| turn(if i % 2 == 1 { "user" } else { "assistant" }, i))
            .collect();
        std::fs::write(&transcript, &lines).unwrap();
        let arc_at = SystemTime::now() - Duration::from_secs(3 * 24 * 3600);
        write_arc(&record, &doc("s1", ARC), arc_at);
        assert!(read(root, "claude", "s1").unwrap().current);

        // Three days later: housekeeping lines land, the transcript mtime moves, the
        // sweeper rewrites state.json with the same turn count.
        for kind in ["session-owner", "atis-latch", "mode", "queue-operation"] {
            lines.push_str(&(serde_json::json!({"type": kind}).to_string() + "\n"));
        }
        std::fs::write(&transcript, &lines).unwrap();
        set_turns(&record, 53);
        assert!(
            std::fs::metadata(&transcript).unwrap().modified().unwrap() > arc_at,
            "the transcript is newer than the arc"
        );
        let arc = read(root, "claude", "s1").unwrap();
        assert!(arc.current, "housekeeping records are not turns");
        assert_eq!(arc.status(), super::super::ArcStatus::Current);

        // A real turn the arc does not cover.
        lines.push_str(&turn("user", 54));
        std::fs::write(&transcript, &lines).unwrap();
        set_turns(&record, 54);
        assert!(!read(root, "claude", "s1").unwrap().current);

        // No turn count in the record: freshness cannot be shown.
        std::fs::write(record.join("state.json"), "{}").unwrap();
        assert!(!read(root, "claude", "s1").unwrap().current);
        std::fs::remove_file(record.join("state.json")).unwrap();
        assert!(!read(root, "claude", "s1").unwrap().current);
    }

    #[test]
    fn cites_expand_ranges_and_keep_their_spans() {
        let text = "Ship it [w1-w3, w6]; then [w9]. Not [x1] or [w].";
        let spans = cite_spans(text);
        assert_eq!(spans.len(), 2);
        assert_eq!(&text[spans[0].0.clone()], "[w1-w3, w6]");
        assert_eq!(spans[0].1, [1, 2, 3, 6]);
        assert_eq!(spans[1].1, [9]);
        assert_eq!(
            cite_spans("[w5-w1000]")[0].1.len(),
            MAX_CITED_WINDOWS as usize
        );
        for (text, expected) in [
            ("[w4294967295]", vec![u32::MAX]),
            ("[w4294967294-w4294967295]", vec![u32::MAX - 1, u32::MAX]),
            ("[w4294967295-w4294967294]", vec![u32::MAX - 1, u32::MAX]),
        ] {
            let spans = cite_spans(text);
            assert_eq!(spans.len(), 1, "{text}");
            assert_eq!(spans[0].1, expected, "{text}");
        }
    }

    #[test]
    fn a_window_popup_shows_the_narrative_and_only_checked_statements() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("personal/claude/s1");
        std::fs::create_dir_all(record.join("windows")).unwrap();
        std::fs::create_dir_all(record.join("derive")).unwrap();
        let ok = |t: &str| serde_json::json!({"text": t, "cites": [3], "verdicts": ["ok"]});
        std::fs::write(
            record.join("windows/07.json"),
            serde_json::json!({
                "window": 7, "turns": [61, 70], "partial": false,
                "narrative": "The assistant fixed the parser.",
                "fields": {
                    "intent": [ok("Fix the parser")],
                    "progress": [ok("Ran the suite"),
                                 {"text": "Merged it", "cites": [], "verdicts": ["uncited"]}],
                    "unresolved": [ok("None.")],
                    "next": [ok("Open the PR")]
                }
            })
            .to_string(),
        )
        .unwrap();
        let arc = StenoArc {
            lines: ArcLines {
                goal: "g [w7]".into(),
                recent: "r [w7]".into(),
                pending: "p [w7]".into(),
                notes: "Unknown".into(),
            },
            covered: String::new(),
            at: Utc::now(),
            generated_at: None,
            current: true,
            path: record.join("derive/arc.json"),
        };
        std::fs::write(
            record.join("events.jsonl"),
            [
                serde_json::json!({"rid": 1, "kind": "user", "text": "before", "turn": 60,
                                   "ts": "2026-11-21T10:00:00Z", "is_error": false}),
                serde_json::json!({"rid": 2, "kind": "user", "text": "fix the parser", "turn": 61,
                                   "ts": "2026-11-21T10:01:00Z", "is_error": false}),
                serde_json::json!({"rid": 3, "kind": "tool_result", "text": "x".repeat(2000),
                                   "turn": 62, "ts": "2026-11-21T10:02:00Z", "is_error": true}),
                serde_json::json!({"rid": 4, "kind": "assistant", "text": "after", "turn": 71,
                                   "ts": "2026-11-21T10:03:00Z", "is_error": false}),
            ]
            .iter()
            .map(|e| e.to_string() + "\n")
            .collect::<String>(),
        )
        .unwrap();
        let transcript = arc.transcript_text(&[7]);
        assert!(
            transcript.starts_with("── w7 · turns 61-70 ──"),
            "{transcript}"
        );
        assert!(
            transcript.contains("turn 61 · user\nfix the parser"),
            "{transcript}"
        );
        assert!(
            transcript.contains("turn 62 · tool result (error)"),
            "{transcript}"
        );
        assert!(transcript.contains("… 500 more characters"), "{transcript}");
        assert!(
            !transcript.contains("before") && !transcript.contains("after"),
            "{transcript}"
        );
        assert_eq!(
            arc.transcript_text(&[8]),
            "No turn range is recorded for these windows."
        );
        let text = arc.windows_text(&[7, 8]);
        assert!(
            text.starts_with("w7 · turns 61-70\n\nThe assistant fixed the parser."),
            "{text}"
        );
        assert!(text.contains("Progress:\n- Ran the suite\n"), "{text}");
        assert!(text.contains("Next:\n- Open the PR"), "{text}");
        assert!(
            !text.contains("Merged it") && !text.contains("Unresolved"),
            "{text}"
        );
        assert!(text.contains("1 statement(s) left out"), "{text}");
        assert!(text.ends_with("w8: not readable in the record"), "{text}");
    }

    /// A FIFO named like a record file would block `open` on the UI thread forever; it is
    /// refused at once. A symlink to a regular file still reads; an oversized state.json only
    /// costs the freshness, never the arc.
    #[cfg(unix)]
    #[test]
    fn only_regular_record_files_are_opened() {
        use nix::sys::stat::Mode;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let record = record(root, "personal", "claude", "s1", 53);
        let arc_path = record.join("derive/arc.json");
        nix::unistd::mkfifo(&arc_path, Mode::S_IRWXU).unwrap();
        assert!(matches!(lookup(root, "claude", "s1"), Lookup::Unreadable));

        std::fs::remove_file(&arc_path).unwrap();
        let real = dir.path().join("elsewhere.json");
        std::fs::write(&real, doc("s1", ARC)).unwrap();
        std::os::unix::fs::symlink(&real, &arc_path).unwrap();
        assert!(read(root, "claude", "s1").unwrap().current);

        std::fs::remove_file(record.join("state.json")).unwrap();
        nix::unistd::mkfifo(&record.join("state.json"), Mode::S_IRWXU).unwrap();
        let arc = read(root, "claude", "s1").unwrap();
        assert!(!arc.current, "freshness unknown: not current");

        std::fs::remove_file(record.join("state.json")).unwrap();
        std::fs::write(
            record.join("state.json"),
            format!(r#"{{"turns":53,"pad":"{}"}}"#, "x".repeat(70 * 1024)),
        )
        .unwrap();
        assert!(
            !read(root, "claude", "s1").unwrap().current,
            "oversized state.json"
        );

        std::fs::write(
            &real,
            format!("{}{}", doc("s1", ARC), " ".repeat(70 * 1024)),
        )
        .unwrap();
        assert!(
            matches!(lookup(root, "claude", "s1"), Lookup::Unreadable),
            "oversized arc"
        );
    }

    /// The slot is tagged with the conversation it was read for and shows nothing for any
    /// other, however the row came to carry it.
    #[test]
    fn a_slot_shows_its_arc_only_for_the_conversation_it_was_read_for() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let first = record(root, "personal", "claude", "s1", 53);
        write_arc(&first, &doc("s1", ARC), SystemTime::now());
        let mut session = crate::session::Instance::new("t", "/tmp/t");
        session.tool = "claude".into();
        session.agent_session_id = Some("s1".into());
        assert!(refresh(&mut session, root));
        assert!(arc(&session).is_some() && checked(&session));

        // A copy of the row moved to another conversation, as a reload would make it.
        let mut moved = session.clone();
        moved.agent_session_id = Some("s2".into());
        assert!(arc(&moved).is_none() && !checked(&moved) && !read_failed(&moved));
        // Another harness with the same id is another conversation too.
        let mut other_tool = session.clone();
        other_tool.tool = "pi".into();
        assert!(arc(&other_tool).is_none());
        // s2's file is unreadable: s1's arc is not kept for it.
        let second = record(root, "personal", "claude", "s2", 53);
        write_arc(&second, "{", SystemTime::now());
        assert!(refresh(&mut moved, root));
        assert!(arc(&moved).is_none() && read_failed(&moved));
        // No conversation id at all: nothing.
        moved.agent_session_id = None;
        assert!(arc(&moved).is_none());
        assert!(refresh(&mut moved, root));
        assert_eq!(moved.steno, StenoSlot::default());
    }

    /// A session row for `tool` in conversation `sid`.
    fn session(tool: &str, sid: &str) -> crate::session::Instance {
        let mut session = crate::session::Instance::new("t", "/tmp/t");
        session.tool = tool.into();
        session.agent_session_id = Some(sid.into());
        session
    }

    /// The listing taken once per pass resolves every row exactly as the per-row lookup does:
    /// the newest record across profiles, unreadable and missing files, files among the
    /// profile folders, other harnesses and wrapped tools.
    #[test]
    fn a_listed_pass_resolves_like_the_per_row_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let now = SystemTime::now();
        // The same id under two profiles: the newer arc wins, in both paths.
        let older = record(root, "work", "claude", "both", 53);
        let newer = record(root, "personal", "claude", "both", 53);
        write_arc(
            &older,
            &doc("both", &ARC.replace("Ship", "Old")),
            now - Duration::from_secs(90),
        );
        write_arc(
            &newer,
            &doc("both", &ARC.replace("Ship", "New")),
            now - Duration::from_secs(5),
        );
        // The older copy is the newer one for another id.
        let a = record(root, "work", "claude", "flip", 53);
        let b = record(root, "personal", "claude", "flip", 53);
        write_arc(
            &a,
            &doc("flip", &ARC.replace("Ship", "Work")),
            now - Duration::from_secs(5),
        );
        write_arc(
            &b,
            &doc("flip", &ARC.replace("Ship", "Personal")),
            now - Duration::from_secs(90),
        );
        // The newest copy is unreadable: Unreadable, not the older good one.
        let good = record(root, "work", "pi", "broken", 53);
        let bad = record(root, "personal", "pi", "broken", 53);
        write_arc(&good, &doc("broken", ARC), now - Duration::from_secs(90));
        write_arc(&bad, "{", now - Duration::from_secs(5));
        // A record directory without an arc, and an id with no record at all.
        record(root, "personal", "codex", "no-arc", 1);
        let single = record(root, "research", "codex", "single", 53);
        write_arc(&single, &doc("single", ARC), now);
        // Files beside the profile folders, as the real live root has.
        std::fs::write(root.join("sweep.json"), "{}").unwrap();
        std::fs::write(root.join("personal/notes.txt"), "x").unwrap();

        let live = LiveListing::list(root);
        for (tool, sid) in [
            ("claude", "both"),
            ("claude-hr", "both"),
            ("claude", "flip"),
            ("pi", "broken"),
            ("codex", "no-arc"),
            ("codex", "single"),
            ("claude", "single"),
            ("claude", "absent"),
        ] {
            let mut per_row = session(tool, sid);
            let mut listed = session(tool, sid);
            refresh(&mut per_row, root);
            refresh_listed(&mut listed, &live);
            assert_eq!(per_row.steno, listed.steno, "{tool} {sid}");
            let key = ArcKey::of(&listed).unwrap();
            assert_eq!(
                format!("{:?}", lookup(root, tool, sid)),
                format!("{:?}", live.lookup(&key)),
                "{tool} {sid}"
            );
        }
        assert_eq!(
            arc(&{
                let mut row = session("claude", "both");
                refresh_listed(&mut row, &live);
                row
            })
            .unwrap()
            .lines
            .goal,
            "New the reducer [w5]"
        );
        let mut flip = session("claude", "flip");
        refresh_listed(&mut flip, &live);
        assert_eq!(arc(&flip).unwrap().lines.goal, "Work the reducer [w5]");
        let mut broken = session("pi", "broken");
        refresh_listed(&mut broken, &live);
        assert!(read_failed(&broken) && arc(&broken).is_none());

        // A missing root lists as empty and resolves every row to Gone, as before.
        let missing = LiveListing::list(&root.join("missing"));
        let mut row = session("claude", "both");
        refresh_listed(&mut row, &missing);
        assert!(checked(&row) && arc(&row).is_none() && !read_failed(&row));
    }

    /// Times the pre-draw pass on a synthetic tree shaped like a real live root (24 profile
    /// folders, 219 records, files beside them) for 70 rows and for the 256-row cap. Run on
    /// Bender: `cargo test --lib prime_pass_timing -- --ignored --nocapture`.
    #[test]
    #[ignore = "timing, run by hand"]
    fn prime_pass_timing() {
        use std::time::Instant;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in ["sweep.json", "sweep.log", "triggers.jsonl", "qa.json"] {
            std::fs::write(root.join(name), "x").unwrap();
        }
        // Synthetic lines padded to about 2 KiB per arc.json, like the real files.
        let pad = "x".repeat(1500);
        let sids: Vec<String> = (0..219)
            .map(|i| format!("{i:08x}-0000-4000-8000-{i:012x}"))
            .collect();
        for (i, sid) in sids.iter().enumerate() {
            let harness = ["claude", "claude", "pi", "codex"][i % 4];
            let record = record(root, &format!("profile-{:02}", i % 24), harness, sid, 53);
            let body = doc(sid, ARC).replacen('{', &format!(r#"{{"pad":"{pad}","#), 1);
            write_arc(&record, &body, SystemTime::now());
        }
        let rows = |n: usize| -> Vec<crate::session::Instance> {
            (0..n)
                .map(|i| match sids.get(i) {
                    Some(sid) => session(["claude", "claude", "pi", "codex"][i % 4], sid),
                    None => session("claude", &format!("absent-{i}")),
                })
                .collect()
        };
        let time = |rows: &mut [crate::session::Instance], listed: bool| {
            let start = Instant::now();
            if listed {
                let live = LiveListing::list(root);
                for row in rows.iter_mut() {
                    refresh_listed(row, &live);
                }
            } else {
                for row in rows.iter_mut() {
                    refresh(row, root);
                }
            }
            start.elapsed()
        };
        for n in [70, 256] {
            let mut first = rows(n);
            let first_pass = time(&mut first, true);
            assert!(first.iter().take(n.min(219)).all(|row| arc(row).is_some()));
            let mut warm: Vec<_> = (0..9).map(|_| time(&mut rows(n), true)).collect();
            warm.sort();
            let mut per_row: Vec<_> = (0..9).map(|_| time(&mut rows(n), false)).collect();
            per_row.sort();
            eprintln!(
                "prime_pass_timing rows={n}: first pass {first_pass:?}; listed warm median {:?} (max {:?}); per-row warm median {:?}",
                warm[4], warm[8], per_row[4]
            );
        }
    }

    #[test]
    fn rejects_what_aoe_would_not_render() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let record = record(root, "personal", "claude", "s1", 53);
        let now = SystemTime::now();
        let words = vec!["word"; 121].join(" ");
        for (case, body) in [
            (
                "version",
                doc("s1", ARC).replace(r#""arc_version":2"#, r#""arc_version":1"#),
            ),
            ("foreign session", doc("s2", ARC)),
            (
                "extra field",
                doc("s1", &ARC.replace('}', r#","model":"x"}"#)),
            ),
            ("over 120 words", doc("s1", &ARC.replace("Unknown", &words))),
            ("blank line", doc("s1", &ARC.replace("Unknown", " "))),
            ("not json", "{".into()),
        ] {
            write_arc(&record, &body, now);
            assert!(read(root, "claude", "s1").is_none(), "{case}");
        }
        write_arc(&record, &doc("s1", ARC), now);
        assert!(read(root, "claude", "s1").is_some());
        for (tool, sid) in [
            ("gemini", "s1"),
            ("claude", ".."),
            ("claude", "a/b"),
            ("claudex", "s1"),
        ] {
            assert!(read(root, tool, sid).is_none(), "{tool} {sid}");
        }
    }

    fn doc_stamped(sid: &str, stamp: &str) -> String {
        doc(sid, ARC).replacen('{', &format!(r#"{{"generated_at":{stamp},"#), 1)
    }

    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn generated_at_is_parsed_with_its_offset_and_never_rejects_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let record = record(dir.path(), "personal", "claude", "s1", 53);
        let now = SystemTime::now();
        for (case, body, want) in [
            (
                "utc",
                doc_stamped("s1", r#""2026-11-30T16:30:39+00:00""#),
                Some(utc("2026-11-30T16:30:39Z")),
            ),
            (
                "offset",
                doc_stamped("s1", r#""2026-11-30T18:30:39.123456+02:00""#),
                Some(utc("2026-11-30T16:30:39.123456Z")),
            ),
            ("missing", doc("s1", ARC), None),
            ("unparsable", doc_stamped("s1", r#""yesterday""#), None),
            (
                "no offset",
                doc_stamped("s1", r#""2026-11-30T16:30:39""#),
                None,
            ),
            ("not a string", doc_stamped("s1", "12345"), None),
            ("null", doc_stamped("s1", "null"), None),
        ] {
            write_arc(&record, &body, now);
            let arc = read(dir.path(), "claude", "s1").unwrap_or_else(|| panic!("{case} loads"));
            assert_eq!(arc.generated_at, want, "{case}");
        }
    }

    #[test]
    fn age_buckets_and_future_stamps() {
        let now = utc("2026-12-01T12:00:00Z");
        let age = |secs: i64| humanize_age(Some(now - chrono::Duration::seconds(secs)), now);
        assert_eq!(humanize_age(None, now), None);
        for (secs, want) in [
            (0, "just now"),
            (59, "just now"),
            (60, "1 min ago"),
            (4 * 60 + 59, "4 min ago"),
            (3599, "59 min ago"),
            (3600, "1 h ago"),
            (86399, "23 h ago"),
            (86400, "1 d ago"),
            (3 * 86400 + 5, "3 d ago"),
            // A stamp slightly ahead of this clock is skew, not an error.
            (-1, "just now"),
            (-60, "just now"),
        ] {
            assert_eq!(age(secs).as_deref(), Some(want), "{secs}s");
        }
        // Beyond the skew the stamp is not believable: no age.
        assert_eq!(age(-61), None);
        assert_eq!(age(-86400), None);
    }
}
