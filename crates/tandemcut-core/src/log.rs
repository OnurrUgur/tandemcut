//! The change log `film.tandem.log.jsonl` (D7): one JSON record per line, appended, never
//! rewritten.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The log name for an outside edit of the JSON, detected by its content hash.
pub const EXTERNAL_EDIT: &str = "external_edit";
/// The log name for a record that cancels records a crashed writer left behind.
pub const ABORTED: &str = "aborted";

/// Who made a change: `human:app`, `agent:<name>` or `cli`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Actor {
    App,
    Agent(String),
    Cli,
}

impl std::str::FromStr for Actor {
    type Err = String;

    /// Parses the form written in the log: `cli`, `human:app` or `agent:<name>`.
    fn from_str(s: &str) -> Result<Actor, String> {
        match s {
            "cli" => Ok(Actor::Cli),
            "human:app" => Ok(Actor::App),
            _ => match s.strip_prefix("agent:") {
                Some(name)
                    if !name.is_empty()
                        && name
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) =>
                {
                    Ok(Actor::Agent(name.to_owned()))
                }
                _ => Err(format!(
                    "unknown author {s:?}; use `cli`, `human:app` or `agent:<name>` (letters, digits, - _ .)"
                )),
            },
        }
    }
}

impl std::fmt::Display for Actor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Actor::App => f.write_str("human:app"),
            Actor::Agent(name) => write!(f, "agent:{name}"),
            Actor::Cli => f.write_str("cli"),
        }
    }
}

/// One line of the log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// The project revision this change produced.
    pub rev: u64,
    /// The revision the writer had read when it made the change.
    pub base: u64,
    /// UTC time, such as `2026-12-12T10:04:11Z`.
    pub at: String,
    pub by: String,
    /// The session that made the change. None for a direct edit of the file (`external_edit`):
    /// it is a person's, not the session's that noticed it, so undo by session leaves it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Operations of one command share a batch; undo takes back a whole batch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
    pub op: String,
    #[serde(default)]
    pub args: Value,
    /// What the operation expected to find, `path → value`.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub pre: Map<String, Value>,
    /// The operation that undoes this one, `{"op", "args"}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inv: Option<Value>,
    /// Set on a record written by undo: the revision it takes back. A redo is an undo of such a
    /// record (D8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undoes: Option<u64>,
    /// The content hash of the project once this record's change is made, the `head` the file
    /// then carries. Set on the last record of each batch (the file is only written there), so
    /// a stale save can be told apart from a hand edit even when `.last` is missing (#72). Logs
    /// from before #72 have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

/// The log file next to a project: `film.tandem.json` → `film.tandem.log.jsonl`.
pub fn log_path(project: &Path) -> std::path::PathBuf {
    sibling(project, |stem| format!("{stem}.log.jsonl"))
}

/// The lock file next to a project: `film.tandem.json` → `.film.tandem.lock`.
pub fn lock_path(project: &Path) -> std::path::PathBuf {
    sibling(project, |stem| format!(".{stem}.lock"))
}

/// The file writers queue at for the lock next to a project: `film.tandem.json` →
/// `.film.tandem.turn`. Whoever waits for the lock holds it, so the writer that just let go
/// cannot take the lock again before them (#115).
pub fn turn_path(project: &Path) -> std::path::PathBuf {
    sibling(project, |stem| format!(".{stem}.turn"))
}

/// The copy of the last logged state next to a project: `film.tandem.json` →
/// `.film.tandem.last`. Written with every logged change, so a direct edit of the JSON can be
/// diffed against it and logged as an undoable `external_edit` (#25).
pub fn last_path(project: &Path) -> std::path::PathBuf {
    sibling(project, |stem| format!(".{stem}.last"))
}

fn sibling(project: &Path, name: impl Fn(&str) -> String) -> std::path::PathBuf {
    let file = project
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = file.strip_suffix(".json").unwrap_or(&file);
    project.with_file_name(name(stem))
}

/// Reads every complete record. A last line without a newline is a write that was cut off and is
/// ignored; any other unreadable line is an error.
pub fn read(path: &Path) -> io::Result<Vec<Record>> {
    let text = match crate::files::read_plain(path, crate::files::LOG_MAX) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let complete = match text.rfind('\n') {
        Some(end) => &text[..=end],
        None => "",
    };
    complete
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(n, line)| {
            serde_json::from_str(line).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{} line {}: {e}", path.display(), n + 1),
                )
            })
        })
        .collect()
}

/// Appends records and flushes them to disk. A cut-off last line from a crashed writer is
/// dropped first, so the log stays one record per line.
pub fn append(path: &Path, records: &[Record]) -> io::Result<()> {
    let mut file = crate::files::open_plain(
        path,
        OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false),
    )?;
    let mut text = Vec::new();
    file.read_to_end(&mut text)?;
    let keep = text.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    if keep < text.len() {
        file.set_len(keep as u64)?;
    }
    file.seek(SeekFrom::Start(keep as u64))?;
    let mut out = String::new();
    for record in records {
        out.push_str(&serde_json::to_string(record).map_err(io::Error::other)?);
        out.push('\n');
    }
    file.write_all(out.as_bytes())?;
    file.sync_all()?;
    sync_dir(path);
    Ok(())
}

/// Makes a new file's directory entry durable. Best effort: not every platform allows it.
pub(crate) fn sync_dir(path: &Path) {
    if let Some(dir) = path.parent() {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
    }
}

/// The current UTC time as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format_utc(secs)
}

/// Formats seconds since 1970 as a UTC timestamp.
pub fn format_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

/// Reads a timestamp [`format_utc`] wrote back as seconds since 1970; `None` for any other text.
pub fn parse_utc(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() != 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'Z'
    {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<u64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, min, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || min > 59 || sec > 59 {
        return None;
    }
    let days = u64::try_from(days_from_civil(y as i64, m as u32, d as u32)).ok()?;
    Some(days * 86_400 + h * 3600 + min * 60 + sec)
}

/// A calendar date to days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from(if m > 2 { m - 3 } else { m + 9 });
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Days since 1970-01-01 to a calendar date (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_dates() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(format_utc(1_797_069_851), "2026-12-12T10:04:11Z");
    }

    #[test]
    fn utc_dates_read_back() {
        for secs in [0, 951_782_400, 1_797_069_851, 4_102_444_799] {
            assert_eq!(parse_utc(&format_utc(secs)), Some(secs));
        }
        assert_eq!(parse_utc("2026-12-12 10:04:11Z"), None);
        assert_eq!(parse_utc("2026-13-12T10:04:11Z"), None);
        assert_eq!(parse_utc("soon"), None);
    }

    #[test]
    fn sibling_names() {
        let p = Path::new("dir/film.tandem.json");
        assert_eq!(log_path(p), Path::new("dir/film.tandem.log.jsonl"));
        assert_eq!(lock_path(p), Path::new("dir/.film.tandem.lock"));
        assert_eq!(turn_path(p), Path::new("dir/.film.tandem.turn"));
    }
}
