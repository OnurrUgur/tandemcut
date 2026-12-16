//! Reading the change log as history, and choosing what undo and redo take back (D8).
//!
//! Undo writes the stored inverse of each change as new records that carry `undoes: <rev>`. Redo
//! is the undo of an undo record, so the log never needs rewriting:
//!
//! - A record is **cancelled** when it was aborted after a crash, or a later live record undoes it.
//! - A record's **depth** is 0 for an ordinary change, and one more than its target's for a record
//!   that undoes another. An odd depth takes something back (an undo); an even depth applies
//!   something (an edit, or a redo).

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::Value;

use crate::log::{ABORTED, EXTERNAL_EDIT, Record};

/// Whose changes to look at: `agent` (any agent), `human` (`human:app`, the app), or one
/// exact author such as `agent:claude-code`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActorFilter {
    Agent,
    Human,
    Exact(String),
}

impl ActorFilter {
    pub fn matches(&self, by: &str) -> bool {
        match self {
            ActorFilter::Agent => by.starts_with("agent:"),
            // `cli` is a command run without TANDEMCUT_ACTOR: it may be a person or an agent
            // that forgot to sign, so neither filter claims it (#55).
            ActorFilter::Human => by.starts_with("human:"),
            ActorFilter::Exact(actor) => by == actor,
        }
    }
}

impl std::str::FromStr for ActorFilter {
    type Err = String;

    fn from_str(s: &str) -> Result<ActorFilter, String> {
        match s {
            "agent" => Ok(ActorFilter::Agent),
            "human" => Ok(ActorFilter::Human),
            _ => s
                .parse::<crate::Actor>()
                .map(|actor| ActorFilter::Exact(actor.to_string()))
                .map_err(|_| {
                    format!(
                        "unknown author {s:?}; use agent, human, cli, human:app or agent:<name>"
                    )
                }),
        }
    }
}

/// What to undo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    /// The newest change, as a whole batch (one command), optionally only by these authors.
    /// Undo records are skipped, so undoing again goes further back.
    Last(Option<ActorFilter>),
    /// One batch, by its ID in the log.
    Batch(String),
    /// One change, by its revision.
    Rev(u64),
    /// Everything a session (one CLI command, one agent connection, one app run) changed.
    Session(String),
    /// The newest change one session made, as a whole batch, however many changes others made
    /// after it. Undo records are skipped, so undoing again goes further back. For an agent's
    /// plain `undo`, which must never take back the person's newer work (#63).
    LastInSession(String),
}

/// One change in the log, in plain words.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Change {
    pub rev: u64,
    pub at: String,
    pub by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
    pub op: String,
    /// For example `trimmed c_12 (out 10.2 → 9.4)` or `undid #18: trimmed c_12 (out 9.4 → 10.2)`.
    pub summary: String,
    /// Taken back by a later undo, or cancelled after a crash.
    pub undone: bool,
}

/// The changes logged for a project file, oldest first.
pub fn read(project: &std::path::Path) -> std::io::Result<Vec<Change>> {
    Ok(changes(&crate::log::read(&crate::log::log_path(project))?))
}

/// The log as a list of changes, oldest first.
pub fn changes(log: &[Record]) -> Vec<Change> {
    let view = View::new(log);
    log.iter()
        .map(|r| Change {
            rev: r.rev,
            at: r.at.clone(),
            by: r.by.clone(),
            session: r.session.clone(),
            batch: r.batch.clone(),
            op: r.op.clone(),
            summary: view.summary(r),
            undone: view.cancelled.contains(&r.rev),
        })
        .collect()
}

/// What the log says about each record: what is cancelled, how deep each undo goes.
pub(crate) struct View<'a> {
    log: &'a [Record],
    by_rev: HashMap<u64, &'a Record>,
    pub(crate) cancelled: HashSet<u64>,
    /// The revisions that recovery cancelled after a crash (`aborted` records).
    aborted: HashSet<u64>,
}

impl<'a> View<'a> {
    pub(crate) fn new(log: &'a [Record]) -> View<'a> {
        let by_rev: HashMap<u64, &Record> = log.iter().map(|r| (r.rev, r)).collect();
        let aborted: HashSet<u64> = log
            .iter()
            .filter(|r| r.op == ABORTED)
            .flat_map(|r| r.args["revs"].as_array().cloned().unwrap_or_default())
            .filter_map(|v| v.as_u64())
            .collect();
        let mut cancelled = aborted.clone();
        // Newest first: a record only cancels its target while it is live itself.
        let mut newest_first: Vec<&Record> = log.iter().collect();
        newest_first.sort_by_key(|r| std::cmp::Reverse(r.rev));
        for record in newest_first {
            if let Some(target) = record.undoes
                && !cancelled.contains(&record.rev)
            {
                cancelled.insert(target);
            }
        }
        View {
            log,
            by_rev,
            cancelled,
            aborted,
        }
    }

    fn depth(&self, record: &Record) -> u32 {
        let mut depth = 0;
        let mut current = record;
        while let Some(target) = current.undoes.and_then(|t| self.by_rev.get(&t)) {
            depth += 1;
            current = target;
        }
        depth
    }

    fn is_undo(&self, record: &Record) -> bool {
        self.depth(record) % 2 == 1
    }

    /// Can be taken back: live, and has a stored inverse. A direct edit has one when it was
    /// logged with its patch (#25).
    fn undoable(&self, record: &Record) -> bool {
        record.inv.is_some() && record.op != ABORTED && !self.cancelled.contains(&record.rev)
    }

    /// Batches, newest first, each with its records newest first.
    fn batches(&self) -> Vec<Vec<&'a Record>> {
        let mut out: Vec<Vec<&Record>> = Vec::new();
        let mut index: HashMap<&str, usize> = HashMap::new();
        let mut newest_first: Vec<&Record> = self.log.iter().collect();
        newest_first.sort_by_key(|r| std::cmp::Reverse(r.rev));
        for record in newest_first {
            match record.batch.as_deref() {
                Some(batch) => match index.get(batch) {
                    Some(&i) => out[i].push(record),
                    None => {
                        index.insert(batch, out.len());
                        out.push(vec![record]);
                    }
                },
                None => out.push(vec![record]),
            }
        }
        out
    }

    /// The records an undo takes back, newest first.
    pub(crate) fn undo_targets(&self, selector: &Selector) -> Result<Vec<&'a Record>, String> {
        let targets: Vec<&Record> = match selector {
            Selector::Last(_) | Selector::LastInSession(_) => {
                let wanted = |r: &Record| match selector {
                    Selector::Last(filter) => filter.as_ref().is_none_or(|f| f.matches(&r.by)),
                    Selector::LastInSession(id) => r.session.as_deref() == Some(id.as_str()),
                    _ => false,
                };
                let batch = self.batches().into_iter().find(|batch| {
                    batch.iter().any(|r| {
                        wanted(r)
                            && !self.cancelled.contains(&r.rev)
                            && r.op != ABORTED
                            && (r.op == EXTERNAL_EDIT || !self.is_undo(r))
                    })
                });
                let Some(batch) = batch else {
                    return Err(match selector {
                        Selector::Last(Some(_)) => "nothing by that author to undo".to_owned(),
                        Selector::LastInSession(_) => {
                            "this session has changed nothing that is left to undo; to take back \
                             an earlier session's changes, name its ID from history: undo \
                             {\"session\": …}"
                                .to_owned()
                        }
                        _ => "nothing to undo".to_owned(),
                    });
                };
                if batch
                    .iter()
                    .any(|r| r.op == EXTERNAL_EDIT && r.inv.is_none())
                {
                    return Err(format!(
                        "the newest change (#{}) is a direct edit of the file made when no copy of the last saved state was kept, so it cannot be undone",
                        batch[0].rev
                    ));
                }
                batch.into_iter().filter(|r| self.undoable(r)).collect()
            }
            Selector::Batch(id) => {
                let all: Vec<&Record> = self
                    .log
                    .iter()
                    .rev()
                    .filter(|r| r.batch.as_deref() == Some(id.as_str()))
                    .collect();
                if all.is_empty() {
                    return Err(format!("no batch {id} in the log"));
                }
                all.into_iter().filter(|r| self.undoable(r)).collect()
            }
            Selector::Rev(rev) => {
                let Some(&record) = self.by_rev.get(rev) else {
                    return Err(format!("no change #{rev} in the log"));
                };
                if record.op == EXTERNAL_EDIT && record.inv.is_none() {
                    return Err(format!(
                        "#{rev} is a direct edit of the file made when no copy of the last saved state was kept, so it cannot be undone"
                    ));
                }
                if record.op == ABORTED {
                    return Err(format!(
                        "#{rev} is recovery cancelling unfinished changes after a crash; there is nothing to undo"
                    ));
                }
                if self.aborted.contains(rev) {
                    return Err(format!(
                        "#{rev} never took effect: recovery cancelled it after a crash"
                    ));
                }
                if self.undoable(record) {
                    vec![record]
                } else {
                    Vec::new()
                }
            }
            Selector::Session(id) => {
                let all: Vec<&Record> = self
                    .log
                    .iter()
                    .rev()
                    .filter(|r| r.session.as_deref() == Some(id.as_str()))
                    .collect();
                if all.is_empty() {
                    return Err(format!("no session {id} in the log"));
                }
                let revs: HashSet<u64> = all.iter().map(|r| r.rev).collect();
                // An undo of something the same session did cancels out with it: skip both.
                all.into_iter()
                    .filter(|r| self.undoable(r))
                    .filter(|r| r.undoes.is_none_or(|t| !revs.contains(&t)))
                    .collect()
            }
        };
        if targets.is_empty() {
            return Err("that change was already undone".to_owned());
        }
        Ok(targets)
    }

    /// The records a redo takes back: the newest undo that is still in effect, as long as
    /// nothing but undo and redo happened after it.
    pub(crate) fn redo_targets(&self) -> Result<Vec<&'a Record>, String> {
        let mut passed_undo_or_redo = false;
        for batch in self.batches() {
            let live: Vec<&Record> = batch
                .iter()
                .copied()
                .filter(|r| !self.cancelled.contains(&r.rev) && r.op != ABORTED)
                .collect();
            if batch.iter().all(|r| r.op == ABORTED) {
                continue;
            }
            if batch.iter().any(|r| r.undoes.is_none()) {
                // Only an undo that is still in effect further back makes this a change since
                // the last undo; after a redo, or with no undo at all, there is simply nothing.
                let undo_still_in_effect = !passed_undo_or_redo
                    && self.log.iter().any(|r| {
                        r.undoes.is_some() && !self.cancelled.contains(&r.rev) && self.is_undo(r)
                    });
                return Err(if undo_still_in_effect {
                    "nothing to redo: the project changed since the last undo".to_owned()
                } else {
                    "nothing to redo".to_owned()
                });
            }
            passed_undo_or_redo = true;
            if live.is_empty() {
                continue;
            }
            if live.iter().all(|r| self.is_undo(r)) {
                return Ok(live);
            }
        }
        Err("nothing to redo".to_owned())
    }

    /// One change in plain words.
    fn summary(&self, record: &Record) -> String {
        if let Some(target) = record.undoes.and_then(|t| self.by_rev.get(&t)) {
            let verb = if self.is_undo(record) {
                "undid"
            } else {
                "redid"
            };
            // Undo and redo name the original change, not the undo or redo they reverse.
            let mut original = *target;
            while let Some(next) = original.undoes.and_then(|t| self.by_rev.get(&t)) {
                original = next;
            }
            let original = original.rev;
            return format!("{verb} #{original}: {}", describe(record));
        }
        describe(record)
    }
}

/// `trimmed c_12 (out 10.2 → 9.4)`, from the operation, its arguments and `pre`.
fn describe(record: &Record) -> String {
    let args = &record.args;
    let verb = match record.op.as_str() {
        // A direct edit, or the patch that undoes or redoes one.
        EXTERNAL_EDIT | "patch" => {
            return match args["patch"].as_array().map(Vec::len) {
                Some(1) => "edited the file directly (1 change)".to_owned(),
                Some(n) => format!("edited the file directly ({n} changes)"),
                None => "edited the file directly".to_owned(),
            };
        }
        ABORTED => {
            let revs: Vec<String> = args["revs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| format!("#{v}"))
                .collect();
            return format!("cancelled unfinished changes {}", revs.join(", "));
        }
        "add_asset" => "added asset",
        "remove_asset" => "removed asset",
        "add_track" => "added track",
        "remove_track" => "removed track",
        "set_track" => "changed track",
        "add_clip" => "added clip",
        "remove_clip" => "removed clip",
        "move_clip" => "moved",
        "trim_clip" => "trimmed",
        "split_clip" => "split",
        "set_clip" => "changed",
        "add_text" => "added text",
        "set_text" => "changed text",
        "add_caption" => "added caption",
        "set_caption" => "changed caption",
        "remove_caption" => "removed caption",
        "replace_captions" => "replaced the captions on",
        "set_settings" => "changed settings",
        "add_marker" => "added marker",
        "remove_marker" => "removed marker",
        other => other,
    };
    let id = args["id"]
        .as_str()
        .or_else(|| {
            ["clip", "track", "asset", "caption", "marker"]
                .iter()
                .find_map(|k| args[*k]["id"].as_str())
        })
        .or_else(|| args["track"].as_str());
    let mut text = match id {
        Some(id) => format!("{verb} {id}"),
        None => verb.to_owned(),
    };
    if record.op == "split_clip"
        && let (Some(at), Some(new_id)) = (args["at"].as_f64(), args["new_id"].as_str())
    {
        text.push_str(&format!(" at {} into {new_id}", short(&Value::from(at))));
    }
    if record.op == "replace_captions"
        && let (Some(from), Some(to)) = (args.get("from"), args.get("to"))
    {
        text.push_str(&format!(" from {} to {}", short(from), short(to)));
    }
    let changes: Vec<String> = record
        .pre
        .iter()
        .filter_map(|(path, old)| {
            // `clips.c_1.volume`, or `settings.fps`.
            let field = match path.strip_prefix("settings.") {
                Some(field) => field,
                None => path.splitn(3, '.').nth(2)?,
            };
            let new = args.get(field)?;
            (is_plain(old) && is_plain(new))
                .then(|| format!("{field} {} → {}", short(old), short(new)))
        })
        .collect();
    if !changes.is_empty() {
        text.push_str(&format!(" ({})", changes.join(", ")));
    }
    text
}

fn is_plain(value: &Value) -> bool {
    !value.is_array() && !value.is_object()
}

fn short(value: &Value) -> String {
    match value {
        Value::Null => "none".to_owned(),
        Value::String(s) if s.chars().count() > 30 => {
            format!("\"{}…\"", s.chars().take(29).collect::<String>())
        }
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", f as i64),
            _ => n.to_string(),
        },
        other => other.to_string(),
    }
}
