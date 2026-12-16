//! The write protocol (D7): every editor changes a project through a [`Session`], which takes the
//! lock, checks what each operation expects against the file on disk, appends the log and writes
//! the JSON. A stale change becomes a [`Conflict`], never a silent overwrite.

use std::collections::{BTreeSet, HashSet};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::canonical::normalize_numbers;
use crate::canonical::{head_matches, head_names};
use crate::history::{Selector, View};
use crate::log::{self, ABORTED, Actor, EXTERNAL_EDIT, Record};
use crate::ops::{self, Checks, Op, OpError};
use crate::validate::all_ids;
use crate::{Issue, LoadError, Project, content_hash, read_file, validate, write_file};

/// How long a writer waits for the lock before giving up.
pub const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

/// The result of a successful [`Session::apply`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Applied {
    /// The project revision after the change.
    pub rev: u64,
    /// IDs of everything the operations created, in order, including IDs filled in for the caller.
    pub created_ids: Vec<String>,
    /// How many operations changed something. An edit that sets what is already there is not
    /// logged (#59); when none changed anything, nothing is written and `rev` stays.
    pub changed: usize,
}

/// An operation found the file changed under it: something it depends on is not what it was at
/// the caller's revision. With `op` `external_edit`, the operation is a hand edit saved from an
/// older revision (an editor buffer opened before a later change) that changes the same things
/// (#58): `expected` is the value at that revision, `found` the newest logged one.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Conflict {
    /// Position of the operation in the list passed to `apply`.
    pub op_index: usize,
    pub op: String,
    pub mismatches: Vec<Mismatch>,
    /// Someone edited the JSON directly since the caller's revision while no copy of the last
    /// logged state was kept, so that edit has no stored patch and nothing the caller read can
    /// be checked against it: every operation that depends on existing content conflicts, and
    /// `mismatches` may be empty. Read the project again and retry. A direct edit logged with
    /// its patch is checked like any other change and never sets this.
    pub external_edit: bool,
    /// The other side's logged changes since the caller's revision that touched the same things.
    pub theirs: Vec<Record>,
}

/// One value an operation expected and what the file holds now (`null` when it is gone).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Mismatch {
    pub path: String,
    pub expected: Value,
    pub found: Value,
}

#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error("conflict in {}: {}", .0.op, conflict_reason(.0))]
    Conflict(Conflict),
    #[error("operation {op_index} ({op}): {error}")]
    Rejected {
        op_index: usize,
        op: String,
        error: OpError,
    },
    #[error("the change would make the project invalid: {}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    Invalid(Vec<Issue>),
    /// The JSON was edited directly and the edit leaves problems the last logged state did not
    /// have. Nothing is logged or written until the file is fixed (#25).
    #[error("the file was edited directly and is now invalid; fix it, then try again: {}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    EditedInvalid(Vec<Issue>),
    #[error("revision {base_rev} cannot be rebuilt from the log; read the project again")]
    BaseUnavailable { base_rev: u64 },
    /// `undo` or `redo` found nothing it can take back.
    #[error("{0}")]
    NothingToUndo(String),
    #[error("another editor held the project for more than {} s", LOCK_TIMEOUT.as_secs())]
    LockTimeout,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Load(#[from] LoadError),
}

fn conflict_reason(c: &Conflict) -> String {
    if c.op == EXTERNAL_EDIT
        && let [m] = c.mismatches.as_slice()
    {
        // The two stale saves whose starting state is known only by its revision number.
        match m.path.as_str() {
            "head" => {
                return format!(
                    "the file was opened at revision {} but its rev says {}, and the project \
                     changed since; set rev back to {} without your edit, then make the edit again",
                    m.expected, m.found, m.expected
                );
            }
            "rev" => {
                return format!(
                    "the file was saved from revision {}, which the log cannot rebuild, and the \
                     project changed since",
                    m.expected
                );
            }
            _ => {}
        }
    }
    if c.op == EXTERNAL_EDIT {
        let paths: Vec<&str> = c.mismatches.iter().map(|m| m.path.as_str()).collect();
        format!(
            "the file was saved from an older revision and changes {}, which changed since",
            paths.join(", ")
        )
    } else if c.external_edit {
        "the file was edited directly since your revision; read it again".to_owned()
    } else {
        let paths: Vec<&str> = c.mismatches.iter().map(|m| m.path.as_str()).collect();
        format!("{} changed since your revision", paths.join(", "))
    }
}

/// How [`Session::apply_with`] runs.
#[derive(Debug, Clone, Copy, Default)]
struct Mode {
    /// Write nothing; return what would be written.
    dry: bool,
}

/// What [`Session::apply_with`] is asked to do.
enum Request {
    /// New operations, made against revision `base_rev`.
    Ops {
        ops: Vec<Op>,
        base_rev: u64,
    },
    /// Stored inverses of records chosen under the lock.
    Undo(Selector),
    Redo,
}

/// One editor's connection to a project file.
pub struct Session {
    path: PathBuf,
    actor: Actor,
    id: String,
    project: Project,
    crash_after_log: bool,
    drop_pre: Option<String>,
    hold_lock: Option<Duration>,
}

impl Session {
    /// Opens a project for editing. Finishes or cancels changes a crashed writer left in the log.
    pub fn open(path: impl AsRef<Path>, actor: Actor) -> Result<Session, ApplyError> {
        let path = path.as_ref().to_owned();
        let mut session = Session {
            id: new_token("s", &path),
            path,
            actor,
            project: Project::new(crate::Preset::Horizontal, 30.0),
            crash_after_log: false,
            drop_pre: None,
            hold_lock: None,
        };
        let _lock = session.lock()?;
        let mut project = session.recover()?;
        let mut history = log::read(&log::log_path(&session.path))?;
        session.absorb_outside_edit(&mut project, &mut history, false)?;
        session.project = project;
        Ok(session)
    }

    /// The project as of the last read or write.
    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// This session's ID in the log.
    /// Logs this session's changes under `id` instead of a fresh one, so several connections
    /// (for example one CLI run per command) form one session that `undo --session` takes back
    /// together (#55). Empty IDs, whitespace and IDs over 64 characters are refused, and so is
    /// `this`, which `undo {"session": "this"}` over MCP reads as the connection's own session.
    pub fn set_id(&mut self, id: &str) -> Result<(), String> {
        if id == "this" {
            return Err(
                "\"this\" is not a session ID: undo {\"session\": \"this\"} means the \
                 connection's own session over MCP, so pick another name"
                    .to_owned(),
            );
        }
        if id.is_empty()
            || id.chars().count() > 64
            || id.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(format!(
                "{id:?} is not a session ID: use 1 to 64 characters without spaces"
            ));
        }
        self.id = id.to_owned();
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Every ID the project uses or the log shows was ever used. IDs are never reused, so a
    /// caller that picks its own IDs (`tandemcut add` names assets after their files) avoids all
    /// of these.
    pub fn taken_ids(&self) -> Result<HashSet<String>, ApplyError> {
        let history = log::read(&log::log_path(&self.path))?;
        Ok(used_ids(&self.project, &history))
    }

    /// Reads the project from disk again.
    pub fn reload(&mut self) -> Result<&Project, ApplyError> {
        let _lock = self.lock()?;
        self.project = self.recover()?;
        if let Some(hold) = self.hold_lock {
            // Busy, not asleep: a sleeping holder would wake on the same timer tick as a
            // waiter's own sleep, which hides the race the hook is for.
            let start = Instant::now();
            while start.elapsed() < hold {
                std::hint::spin_loop();
            }
        }
        Ok(&self.project)
    }

    /// Applies operations made against revision `base_rev`, as one batch (one undo step).
    ///
    /// If the file moved on since `base_rev`, each operation still applies when what it depends
    /// on is unchanged; otherwise the whole call fails with a [`Conflict`] and nothing is written.
    /// IDs the operations leave out are filled in (`c_7`, ...) and returned in `created_ids`.
    pub fn apply(&mut self, ops: Vec<Op>, base_rev: u64) -> Result<Applied, ApplyError> {
        self.apply_with(Request::Ops { ops, base_rev }, Mode::default())
            .map(|(applied, _)| applied)
    }

    /// Takes back logged changes by writing their stored inverses as new records, which carry
    /// `undoes` (D8). A batch or a whole session is taken back in one go or not at all. If
    /// anything changed the same things since, the undo is a [`Conflict`] and nothing is written.
    pub fn undo(&mut self, selector: Selector) -> Result<Applied, ApplyError> {
        self.apply_with(Request::Undo(selector), Mode::default())
            .map(|(applied, _)| applied)
    }

    /// Takes back the newest undo, as long as nothing but undo and redo happened since.
    pub fn redo(&mut self) -> Result<Applied, ApplyError> {
        self.apply_with(Request::Redo, Mode::default())
            .map(|(applied, _)| applied)
    }

    /// Runs [`apply`](Self::apply) without writing anything: returns what it would produce, or
    /// the same error. For `--dry-run`.
    pub fn preview(
        &mut self,
        ops: Vec<Op>,
        base_rev: u64,
    ) -> Result<(Applied, Project), ApplyError> {
        self.apply_with(Request::Ops { ops, base_rev }, Mode { dry: true })
    }

    /// Test hook: end the process right after the log is written, before the JSON is.
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn crash_after_log_for_tests(&mut self) {
        self.crash_after_log = true;
    }

    /// Test hook: leave `path` out of every operation's `pre`, as a broken operation would, so
    /// the stress test can show it catches stale changes that get through (#50).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn drop_pre_for_tests(&mut self, path: &str) {
        self.drop_pre = Some(path.to_owned());
    }

    /// Test hook: keep the lock for `hold` longer on every reload, like a slow disk would, so a
    /// test can take it back the moment it lets go and see whether a waiting writer gets in (#115).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn hold_lock_for_tests(&mut self, hold: Duration) {
        self.hold_lock = Some(hold);
    }

    fn apply_with(
        &mut self,
        request: Request,
        mode: Mode,
    ) -> Result<(Applied, Project), ApplyError> {
        let _lock = self.lock()?;
        let mut current = if mode.dry {
            self.read_current()?
        } else {
            self.recover()?
        };
        let mut history = log::read(&log::log_path(&self.path))?;
        let mut records = Vec::new();
        let at = log::now();
        let batch = new_token("b", &self.path);

        // 1. A content hash that does not match means someone edited the JSON directly. It is a
        //    change of its own, in a batch of its own.
        self.absorb_outside_edit(&mut current, &mut history, mode.dry)?;
        if !mode.dry {
            self.project = current.clone();
        }

        let current_value = to_value(&current);
        let (ops, pres, created_ids, since, base, undoes) = match request {
            Request::Ops { ops, base_rev } => {
                if base_rev > current.rev {
                    return Err(rejected(
                        0,
                        "",
                        OpError {
                            code: "BAD_BASE",
                            message: format!(
                                "revision {base_rev} is newer than the project (revision {})",
                                current.rev
                            ),
                        },
                    ));
                }

                // 2. Fill in missing IDs; refuse IDs that were ever used.
                let mut ops: Vec<Op> = ops.into_iter().flat_map(flatten).collect();
                if let Some(i) = ops.iter().position(|op| matches!(op, Op::Patch { .. })) {
                    return Err(rejected(
                        i,
                        "patch",
                        OpError::new(
                            "BAD_ARGS",
                            "patch only takes back a direct edit; use the named operations",
                        ),
                    ));
                }
                let used = used_ids(&current, &history);
                let created_ids = assign_ids(&mut ops, &used, false)?;

                // 3. What each operation depended on, read at the caller's revision.
                let mut base = if base_rev == current.rev {
                    current_value.clone()
                } else {
                    rebuild(&current_value, &history, base_rev)
                        .ok_or(ApplyError::BaseUnavailable { base_rev })?
                };
                let mut pres = Vec::with_capacity(ops.len());
                for (i, op) in ops.iter().enumerate() {
                    let mut pre = ops::pre(&base, op);
                    if let Some(path) = &self.drop_pre {
                        pre.remove(path);
                    }
                    pres.push(pre);
                    ops::apply(&mut base, op, Checks::default())
                        .map_err(|e| rejected(i, &op.name(), e))?;
                }
                let undoes = vec![None; ops.len()];
                (ops, pres, created_ids, base_rev, base_rev, undoes)
            }
            Request::Undo(_) | Request::Redo => {
                // 2-3. The stored inverses, newest first. Each one expects what its record
                //      produced, read at that record's revision (D8).
                let view = View::new(&history);
                let targets = match &request {
                    Request::Undo(selector) => view.undo_targets(selector),
                    _ => view.redo_targets(),
                }
                .map_err(ApplyError::NothingToUndo)?;
                let wanted: HashSet<u64> = targets.iter().map(|r| r.rev).collect();
                let since = targets.iter().map(|r| r.rev).min().unwrap_or(current.rev) - 1;
                let mut found = std::collections::HashMap::new();
                rebuild_with(&current_value, &history, since, |state, record| {
                    if wanted.contains(&record.rev) {
                        found.insert(record.rev, inverse_steps(state, inverse_of(record)?)?);
                    }
                    Some(())
                })
                .ok_or(ApplyError::BaseUnavailable { base_rev: since })?;
                let mut ops = Vec::new();
                let mut pres = Vec::new();
                let mut undoes = Vec::new();
                for record in &targets {
                    let steps = found
                        .remove(&record.rev)
                        .ok_or(ApplyError::BaseUnavailable { base_rev: since })?;
                    for (pre, op) in steps {
                        ops.push(op);
                        pres.push(pre);
                        undoes.push(Some(record.rev));
                    }
                }
                // Undo only brings back IDs the log already holds: nothing new is created.
                assign_ids(&mut ops, &used_ids(&current, &history), true)?;
                (ops, pres, Vec::new(), since, current.rev, undoes)
            }
        };
        let base_rev = since;

        // 4. Check each expectation against the file as it is, then apply. A direct edit logged
        //    without a patch since the caller's revision cannot be undone to rebuild what the
        //    caller saw, so any operation that depends on existing content conflicts with it.
        let external: Vec<Record> = history
            .iter()
            .filter(|r| r.rev > base_rev && r.op == EXTERNAL_EDIT && r.inv.is_none())
            .cloned()
            .collect();
        let targets: HashSet<u64> = undoes.iter().flatten().copied().collect();
        let mut state = current_value;
        let mut rev = current.rev;
        for (i, ((op, pre), undoes)) in ops.iter().zip(pres).zip(undoes).enumerate() {
            if !external.is_empty() && !pre.is_empty() {
                return Err(ApplyError::Conflict(Conflict {
                    op_index: i,
                    op: op.name(),
                    mismatches: Vec::new(),
                    external_edit: true,
                    theirs: external,
                }));
            }
            let mismatches: Vec<Mismatch> = pre
                .iter()
                .filter_map(|(path, expected)| {
                    let found = ops::read_path(&state, path);
                    (!ops::same_value(expected, &found)).then(|| Mismatch {
                        path: path.clone(),
                        expected: expected.clone(),
                        found,
                    })
                })
                .collect();
            if !mismatches.is_empty() {
                let theirs = history
                    .iter()
                    .filter(|r| {
                        r.rev > base_rev
                            && !targets.contains(&r.rev)
                            && touches(r, &mismatches, &state)
                    })
                    .cloned()
                    .collect();
                return Err(ApplyError::Conflict(Conflict {
                    op_index: i,
                    op: op.name(),
                    mismatches,
                    external_edit: false,
                    theirs,
                }));
            }
            // An edit that sets what is already there changes nothing: it gets no record, so it
            // is no undo step of its own (#59). Undo and redo always log what they took back.
            let before = undoes.is_none().then(|| state.clone());
            let inverse = ops::apply(&mut state, op, Checks::default())
                .map_err(|e| rejected(i, &op.name(), e))?;
            if before.is_some_and(|b| ops::same_value(&b, &state)) {
                continue;
            }
            rev += 1;
            let mut record = self.record(rev, base, &at, &batch, &op.name(), op.args());
            record.pre = pre;
            record.undoes = undoes;
            let mut inv = serde_json::to_value(&inverse).map_err(std::io::Error::other)?;
            normalize_numbers(&mut inv);
            record.inv = Some(inv);
            records.push(record);
        }

        // 5. Validate: refuse problems the change introduces (old ones do not block edits).
        normalize_numbers(&mut state);
        let mut next: Project = serde_json::from_value(state)
            .map_err(|e| ApplyError::Invalid(vec![Issue::new("$", "BAD_SHAPE", e.to_string())]))?;
        let new_issues = new_issues(&current, &next);
        if !new_issues.is_empty() {
            return Err(ApplyError::Invalid(new_issues));
        }

        next.rev = rev;
        let applied = Applied {
            rev,
            created_ids,
            changed: records.len(),
        };
        if records.is_empty() && !mode.dry {
            return Ok((applied, current));
        }
        if mode.dry {
            next.head = Some(content_hash(&next));
            return Ok((applied, next));
        }

        // 6. Log first, then the JSON: a crash in between is repaired on the next open.
        if let Some(last) = records.last_mut() {
            last.head = Some(content_hash(&next));
        }
        log::append(&log::log_path(&self.path), &records)?;
        if self.crash_after_log {
            std::process::abort();
        }
        self.write(&mut next)?;
        self.project = next.clone();
        Ok((applied, next))
    }

    /// Reads the JSON. A file TandemCut has written before (it has a log or a copy of the last
    /// saved state) that no longer reads as a project was edited by hand: a wrong type, say
    /// `"start": "1:02"`, or broken JSON. That is [`ApplyError::EditedInvalid`], like any other
    /// invalid hand edit.
    fn read_current(&self) -> Result<Project, ApplyError> {
        read_file(&self.path).map_err(|e| match e {
            LoadError::Invalid(issue)
                if log::log_path(&self.path).exists() || log::last_path(&self.path).exists() =>
            {
                ApplyError::EditedInvalid(vec![issue])
            }
            e => e.into(),
        })
    }

    /// Reads the JSON and finishes what a crashed writer left: log records past the file's
    /// revision are applied again if what they expected still holds, otherwise cancelled with an
    /// `aborted` record. Call with the lock held.
    fn recover(&mut self) -> Result<Project, ApplyError> {
        let mut project = self.read_current()?;
        let log_path = log::log_path(&self.path);
        let history = log::read(&log_path)?;
        // Records already cancelled stay cancelled: while the file is refused (an invalid hand
        // edit after a crash), every open would otherwise cancel them again.
        let aborted = aborted_revs(&history);
        let pending: Vec<&Record> = history
            .iter()
            .filter(|r| r.rev > project.rev && r.op != ABORTED && !aborted.contains(&r.rev))
            .collect();
        if pending.is_empty() {
            return Ok(project);
        }
        let last = history.iter().map(|r| r.rev).max().unwrap_or(project.rev);
        // The copy of the last written state is newer than the file: someone put an older file
        // back (an editor buffer, or git) after it was written. The caller merges or logs it as
        // a direct edit. If a writer also stopped after logging, the copy is behind the log too:
        // finish that change on the copy first, so the merge starts from every logged change
        // (#70).
        if let Ok(copy) = read_file(&log::last_path(&self.path))
            && copy.rev > project.rev
        {
            if copy.rev < last {
                self.finish_on_copy(copy, &pending, last)?;
            }
            return Ok(project);
        }
        let revs: Vec<u64> = pending.iter().map(|r| r.rev).collect();
        let at = log::now();

        // A direct edit was logged and the writer stopped before rewriting the JSON: the file is
        // that edit. Finish it, rather than cancel it and log the same edit again (#58).
        if let [record] = pending.as_slice()
            && record.op == EXTERNAL_EDIT
            && let Ok(last_copy) = read_file(&log::last_path(&self.path))
            && is_the_logged_edit(record, &last_copy, &project)
        {
            project.rev = record.rev;
            self.write(&mut project)?;
            return Ok(project);
        }

        // Edited by hand and older than the log, with no copy of the last written state. A crash
        // before the file was written, then a hand edit, looks the same as an editor buffer
        // opened before the logged changes and saved after them; cancelling them would silently
        // undo finished work (#66). Nothing is written until the person sorts it out.
        if !head_matches(&project) && read_file(&log::last_path(&self.path)).is_err() {
            return Err(ApplyError::Conflict(Conflict {
                op_index: 0,
                op: EXTERNAL_EDIT.to_owned(),
                mismatches: vec![Mismatch {
                    path: "rev".to_owned(),
                    expected: json!(project.rev),
                    found: json!(last),
                }],
                external_edit: false,
                theirs: pending.into_iter().cloned().collect(),
            }));
        }

        // The JSON was edited by hand after the crash (the copy of the last written state is the
        // file's own revision): the logged change was made against a file that no longer exists.
        // Cancel it; the caller then logs the hand edit. Never re-apply over it.
        if !head_matches(&project) {
            let mut aborted = self.record(
                last + 1,
                project.rev,
                &at,
                &new_token("b", &self.path),
                ABORTED,
                json!({ "revs": revs }),
            );
            // The log is back at the copy's state, the one the hand edit started from (#72).
            aborted.head = read_file(&log::last_path(&self.path))
                .ok()
                .map(|copy| content_hash(&copy));
            log::append(&log_path, &[aborted])?;
            return Ok(project);
        }

        let next = replay(&project, &pending).filter(|next| new_issues(&project, next).is_empty());
        match next {
            Some(mut next) => {
                next.rev = last;
                self.write(&mut next)?;
                Ok(next)
            }
            None => {
                let mut record = self.record(
                    last + 1,
                    project.rev,
                    &at,
                    &new_token("b", &self.path),
                    ABORTED,
                    json!({ "revs": revs }),
                );
                project.rev = last + 1;
                record.head = Some(content_hash(&project));
                log::append(&log_path, &[record])?;
                self.write(&mut project)?;
                Ok(project)
            }
        }
    }

    /// Finishes a crashed change on the copy of the last written state alone, leaving the file
    /// (a person's save) for the caller to merge: the logged records past the copy are applied
    /// to it again if what they expected still holds (a direct edit from its patch), otherwise
    /// cancelled with an `aborted` record, so the copy never claims a change it lacks. Call with
    /// the lock held.
    fn finish_on_copy(
        &self,
        mut copy: Project,
        pending: &[&Record],
        last: u64,
    ) -> Result<(), ApplyError> {
        let past: Vec<&Record> = pending
            .iter()
            .copied()
            .filter(|r| r.rev > copy.rev)
            .collect();
        let next = replay(&copy, &past).filter(|next| new_issues(&copy, next).is_empty());
        let last_path = log::last_path(&self.path);
        match next {
            Some(mut next) => {
                next.rev = last;
                next.head = Some(content_hash(&next));
                write_file(&last_path, &next)?;
            }
            None => {
                let revs: Vec<u64> = past.iter().map(|r| r.rev).collect();
                let mut record = self.record(
                    last + 1,
                    copy.rev,
                    &log::now(),
                    &new_token("b", &self.path),
                    ABORTED,
                    json!({ "revs": revs }),
                );
                copy.rev = last + 1;
                copy.head = Some(content_hash(&copy));
                record.head.clone_from(&copy.head);
                log::append(&log::log_path(&self.path), &[record])?;
                write_file(&last_path, &copy)?;
            }
        }
        Ok(())
    }

    fn write(&self, project: &mut Project) -> Result<(), ApplyError> {
        project.head = Some(content_hash(project));
        write_file(&self.path, project)?;
        write_file(&log::last_path(&self.path), project)?;
        Ok(())
    }

    /// Logs a direct edit of the JSON as one `external_edit`, in a batch of its own, by
    /// `external`. A direct edit shows as a `head` that does not match the content, or as a file
    /// older than the log (a stale editor buffer, merged as below). The record carries the JSON Patch from the last
    /// logged state (`.last`) to the file, and its inverse, so the edit can be undone and older
    /// revisions rebuilt (#25). An edit that changed only formatting or `rev` logs nothing. An
    /// edit that leaves new validation problems is refused and nothing is written. Without a
    /// usable `.last` the edit is logged without a patch. Call with the lock held.
    fn absorb_outside_edit(
        &mut self,
        current: &mut Project,
        history: &mut Vec<Record>,
        dry: bool,
    ) -> Result<(), ApplyError> {
        let last_path = log::last_path(&self.path);
        let last = read_file(&last_path).ok();
        let logged_rev = history.last().map_or(0, |r| r.rev);
        if last.is_none()
            && let Some(conflict) = stale_by_heads(current, history)
        {
            return Err(ApplyError::Conflict(conflict));
        }
        let clean = head_matches(current);
        if clean && current.rev >= logged_rev {
            // Keep the copy current: projects from before it existed, or a write that stopped
            // between the file and the copy.
            if !dry && last.as_ref().is_none_or(|last| last != current) {
                write_file(&last_path, current)?;
            }
            return Ok(());
        }
        // A save from an editor buffer opened at an older revision: only the person's own edit is
        // kept, put on top of the newest state (#58).
        if let Some(last) = &last
            && let Some(merged) = merge_if_stale(current, last, history)?
        {
            *current = merged;
        }
        if let Some(last) = &last
            && content(last) == content(current)
        {
            // Only formatting or `rev` changed: put the logged revision back, log nothing.
            current.rev = logged_rev.max(last.rev);
            if !dry {
                self.write(current)?;
            }
            return Ok(());
        }
        // `.last` must be the state the edit started from: the one the file's `head` names, or
        // the newest logged state. Otherwise the diff would be wrong.
        let last =
            last.filter(|last| head_names(current.head.as_deref(), last) || last.rev == logged_rev);
        let (args, inv) = match &last {
            Some(last) => {
                let issues = new_issues(last, current);
                if !issues.is_empty() {
                    return Err(ApplyError::EditedInvalid(issues));
                }
                let (before, after) = (content(last), content(current));
                if let Some(change) = ops::locked_track_change(&before, &after) {
                    return Err(locked_edit(&change, &last_path));
                }
                let patch = json_patch::diff(&before, &after);
                let inverse = json_patch::diff(&after, &before);
                (
                    json!({ "patch": patch }),
                    Some(json!({ "op": "patch", "args": { "patch": inverse } })),
                )
            }
            None => (json!({}), None),
        };
        let rev = logged_rev.max(current.rev) + 1;
        let batch = new_token("b", &self.path);
        let mut record = self.record(rev, rev - 1, &log::now(), &batch, EXTERNAL_EDIT, args);
        // Not part of the session that noticed it: undo by session never takes a person's edit.
        record.by = "external".to_owned();
        record.session = None;
        record.inv = inv.map(|mut inv| {
            normalize_numbers(&mut inv);
            inv
        });
        let mut written = current.clone();
        written.rev = rev;
        record.head = Some(content_hash(&written));
        if !dry {
            log::append(&log::log_path(&self.path), std::slice::from_ref(&record))?;
            if self.crash_after_log {
                std::process::abort();
            }
        }
        history.push(record);
        current.rev = rev;
        if !dry {
            self.write(current)?;
        }
        Ok(())
    }

    fn record(
        &self,
        rev: u64,
        base: u64,
        at: &str,
        batch: &str,
        op: &str,
        mut args: Value,
    ) -> Record {
        normalize_numbers(&mut args);
        Record {
            rev,
            base,
            at: at.to_owned(),
            by: self.actor.to_string(),
            session: Some(self.id.clone()),
            batch: Some(batch.to_owned()),
            op: op.to_owned(),
            args,
            pre: Map::new(),
            inv: None,
            undoes: None,
            head: None,
        }
    }

    /// Takes the project lock, waiting up to [`LOCK_TIMEOUT`].
    ///
    /// Writers queue at the turn file first: whoever waits for the lock holds it until they have
    /// the lock, so a writer that lets go of the lock cannot take it straight back past them. OS
    /// locks are not handed to waiters in order, and a writer that writes and then reads back
    /// takes the lock again within microseconds, so without the queue a waiting writer could
    /// miss its turn for seconds under load and give up (#115). With three or more writers, the
    /// ones waiting for the turn are not served in order either; that is fine, since the writer
    /// that just let go no longer has a head start. An older tandemcut that takes the lock
    /// directly is still kept out by the lock itself; it only skips the queue.
    fn lock(&self) -> Result<File, ApplyError> {
        let open = |path: PathBuf| {
            OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path)
        };
        let deadline = Instant::now() + LOCK_TIMEOUT;
        let turn = open(log::turn_path(&self.path))?;
        wait_for_lock(&turn, deadline)?;
        let lock = open(log::lock_path(&self.path))?;
        wait_for_lock(&lock, deadline)?;
        drop(turn);
        Ok(lock)
    }
}

/// Takes an OS lock on `file`, trying every 2 ms until `deadline`.
fn wait_for_lock(file: &File, deadline: Instant) -> Result<(), ApplyError> {
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(TryLockError::WouldBlock) => return Err(ApplyError::LockTimeout),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

/// Whether `record`, a logged direct edit, turns `last` (the state before it) into `file`.
fn is_the_logged_edit(record: &Record, last: &Project, file: &Project) -> bool {
    let Ok(patch) = serde_json::from_value::<json_patch::Patch>(record.args["patch"].clone())
    else {
        return false;
    };
    let mut after = content(last);
    json_patch::patch(&mut after, &patch).is_ok() && ops::same_value(&after, &content(file))
}

/// The logged state that `head` names, with its revision: the state some record produced, or
/// the start of the log. `None` when it names none of them.
fn named_state(newest: &Value, history: &[Record], head: &str) -> Option<(u64, Value)> {
    let names = |state: &Value, rev: u64| {
        let mut state = state.clone();
        state["rev"] = json!(rev);
        serde_json::from_value::<Project>(state)
            .is_ok_and(|project| head_names(Some(head), &project))
    };
    let mut found = None;
    let start = rebuild_with(newest, history, 0, |state, record| {
        if found.is_none() && names(state, record.rev) {
            found = Some((record.rev, state.clone()));
        }
        Some(())
    });
    if found.is_some() {
        return found;
    }
    start
        .filter(|start| names(start, 0))
        .map(|start| (0, start))
}

/// What the next write takes in from a save made from an editor buffer opened at an older
/// revision: its `head` still names that revision, or, without a `head`, its `rev` is below the
/// log's. Diffing it against the newest state would silently take back everything logged since,
/// so only the person's own edit is kept, put on top of `last`, and only if it does not touch
/// what changed since (#58). A stale buffer with no edit of its own (only reformatted, say)
/// keeps the newest state. One whose starting state cannot be found is a conflict: putting an
/// old state back is what undo is for, never a silent revert (D7). None when `current` is not
/// such a save, so it is taken as it is.
fn merge_if_stale(
    current: &Project,
    last: &Project,
    history: &[Record],
) -> Result<Option<Project>, ApplyError> {
    let logged_rev = history.last().map_or(0, |r| r.rev);
    let clean = head_matches(current);
    if last.rev != logged_rev
        || head_names(current.head.as_deref(), last)
        || (clean && current.rev >= logged_rev)
    {
        return Ok(None);
    }
    let newest = to_value(last);
    let base = match current.head.as_deref() {
        Some(head) => named_state(&newest, history, head),
        None if current.rev < logged_rev => {
            rebuild(&newest, history, current.rev).map(|state| (current.rev, state))
        }
        None => None,
    };
    match base {
        Some((rev, base)) => merge_stale_edit(&base, rev, last, current, history).map(Some),
        None if current.rev < logged_rev => Err(ApplyError::Conflict(Conflict {
            op_index: 0,
            op: EXTERNAL_EDIT.to_owned(),
            mismatches: vec![Mismatch {
                path: "rev".to_owned(),
                expected: json!(current.rev),
                found: json!(logged_rev),
            }],
            external_edit: false,
            theirs: history
                .iter()
                .filter(|r| r.rev > current.rev && r.op != ABORTED)
                .cloned()
                .collect(),
        })),
        // Saved at the newest revision with a `head` that names nothing: an ordinary hand edit of
        // the newest state.
        None => Ok(None),
    }
}

/// A hand edit saved from a stale buffer, made against `base` (the state at revision `rev`), put
/// on top of `last`, the newest logged state. Refused as a [`Conflict`] when the edit touches
/// anything logged since `rev`; nothing is written then.
fn merge_stale_edit(
    base: &Value,
    rev: u64,
    last: &Project,
    current: &Project,
    history: &[Record],
) -> Result<Project, ApplyError> {
    let strip = |value: &Value| {
        let mut value = value.clone();
        if let Some(map) = value.as_object_mut() {
            map.remove("rev");
            map.remove("head");
        }
        value
    };
    // Both sides in one number form: the log's `0.0` is the file's `0`.
    let base = serde_json::from_value::<Project>(base.clone())
        .map(|project| content(&project))
        .unwrap_or_else(|_| {
            let mut base = strip(base);
            normalize_numbers(&mut base);
            base
        });
    let (newest, theirs_now, mine_now) = (content(last), to_value(last), content(current));
    let edit = json_patch::diff(&base, &mine_now);
    let since = json_patch::diff(&base, &newest);
    // Each step of a patch with the places it changes. Adding or removing an element shifts the
    // rest of its list, so the whole list counts as changed.
    let places = |patch: &json_patch::Patch| -> Vec<(Value, Vec<String>)> {
        serde_json::to_value(patch)
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .map(|step| {
                let op = step["op"].as_str().unwrap_or("").to_owned();
                let pointers = ["path", "from"]
                    .into_iter()
                    .filter_map(|key| {
                        let pointer = step.get(key)?.as_str()?.to_owned();
                        let last_segment = pointer.rsplit('/').next().unwrap_or("");
                        let shifts = matches!(op.as_str(), "add" | "remove" | "move")
                            && (last_segment == "-" || last_segment.parse::<usize>().is_ok());
                        Some(match (shifts, pointer.rfind('/')) {
                            (true, Some(at)) => pointer[..at].to_owned(),
                            _ => pointer,
                        })
                    })
                    .collect();
                (step, pointers)
            })
            .collect()
    };
    let theirs: Vec<String> = places(&since).into_iter().flat_map(|(_, p)| p).collect();
    let mine_steps = places(&edit);
    let overlap = |a: &str, b: &str| {
        a == b
            || a.strip_prefix(b).is_some_and(|r| r.starts_with('/'))
            || b.strip_prefix(a).is_some_and(|r| r.starts_with('/'))
    };
    // A place both sides changed to the same value is no conflict: the newest state already has
    // the person's edit there, as after a second save of the same buffer.
    let agreed = |p: &str| match (newest.pointer(p), mine_now.pointer(p)) {
        (Some(a), Some(b)) => ops::same_value(a, b),
        (None, None) => true,
        _ => false,
    };
    // Paths are named by IDs as the person's copy had them: a pointer's index may name another
    // element, or none, in the newest state.
    let named = |p: &str| {
        ops::pointer_to_path(&base, p)
            .or_else(|| ops::pointer_to_path(&theirs_now, p))
            .unwrap_or_else(|| p.to_owned())
    };
    let mut seen = HashSet::new();
    let mismatches: Vec<Mismatch> = mine_steps
        .iter()
        .flat_map(|(_, pointers)| pointers)
        .filter(|p| theirs.iter().any(|t| overlap(p, t)) && !agreed(p))
        .filter(|p| seen.insert((*p).clone()))
        .map(|p| {
            let path = named(p);
            let found = if path.starts_with('/') {
                newest.pointer(p).cloned().unwrap_or(Value::Null)
            } else {
                ops::read_path(&theirs_now, &path)
            };
            Mismatch {
                path,
                expected: base.pointer(p).cloned().unwrap_or(Value::Null),
                found,
            }
        })
        .collect();
    let mine: Vec<String> = mine_steps.iter().flat_map(|(_, p)| p.clone()).collect();
    // Steps whose places the newest state already agrees on are left out of the merge.
    let edit: json_patch::Patch = serde_json::from_value(Value::Array(
        mine_steps
            .iter()
            .filter(|(_, pointers)| {
                !pointers
                    .iter()
                    .all(|p| theirs.iter().any(|t| overlap(p, t)) && agreed(p))
            })
            .map(|(step, _)| step.clone())
            .collect(),
    ))
    .expect("steps of a patch make a patch");
    let conflict = |mismatches: Vec<Mismatch>| {
        let since: Vec<&Record> = history
            .iter()
            .filter(|r| r.rev > rev && r.op != ABORTED)
            .collect();
        let touching: Vec<Record> = since
            .iter()
            .filter(|r| touches(r, &mismatches, &theirs_now))
            .map(|r| (*r).clone())
            .collect();
        // A change that only shifted a list (a clip removed before the person's) touches none of
        // the paths; name every change since rather than none.
        let theirs = if touching.is_empty() {
            since.into_iter().cloned().collect()
        } else {
            touching
        };
        ApplyError::Conflict(Conflict {
            op_index: 0,
            op: EXTERNAL_EDIT.to_owned(),
            mismatches,
            external_edit: false,
            theirs,
        })
    };
    if !mismatches.is_empty() {
        return Err(conflict(mismatches));
    }
    let mut merged = newest;
    json_patch::patch(&mut merged, &edit).map_err(|_| {
        let all = mine
            .iter()
            .map(|p| Mismatch {
                path: named(p),
                expected: base.pointer(p).cloned().unwrap_or(Value::Null),
                found: Value::Null,
            })
            .collect();
        conflict(all)
    })?;
    merged["rev"] = json!(last.rev);
    let mut merged: Project = serde_json::from_value(merged).map_err(|e| {
        ApplyError::EditedInvalid(vec![Issue::new("$", "BAD_SHAPE", e.to_string())])
    })?;
    merged.head = current.head.clone();
    Ok(merged)
}

/// An edit of the file made outside TandemCut that is not in the log yet (#18).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HandEdit {
    /// The revision the file says it was edited from.
    pub since: u64,
    /// Why the next change would refuse the edit, if it would: a problem the edit leaves that
    /// the logged state did not have, a change to a locked track (#104), or, for a save from an
    /// older buffer, a clash with what changed since (#58). While there is one, every change is
    /// refused until the file is fixed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// The error code that refusal gives: `EDITED_INVALID`, `TRACK_LOCKED` or `CONFLICT`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
}

/// Whether `project`, read from `path`, holds a hand edit the next change will log (or refuse),
/// without logging or writing anything. A file TandemCut has never written (no log and no copy
/// of the last written state) has none: it is the person's own starting point. It is judged as
/// the next change judges it, a save from an older buffer after it is merged onto the newest
/// state (#58), so the answer is the one that change gives.
pub fn unlogged_edit(path: &Path, project: &Project) -> std::io::Result<Option<HandEdit>> {
    let last_path = log::last_path(path);
    let last = read_file(&last_path).ok();
    // Only formatting or `rev` changed: the next change logs nothing either.
    if head_matches(project)
        || last
            .as_ref()
            .is_some_and(|last| content(last) == content(project))
    {
        return Ok(None);
    }
    let history = log::read(&log::log_path(path))?;
    if last.is_none() && history.is_empty() {
        return Ok(None);
    }
    let refused = |problem: String, code| {
        Ok(Some(HandEdit {
            since: project.rev,
            problem: Some(problem),
            code: Some(code),
        }))
    };
    let unrefused = HandEdit {
        since: project.rev,
        problem: None,
        code: None,
    };
    let Some(last) = last else {
        // Without `.last`, a save from an older buffer is found by its `head`, as the next
        // change finds it (#72, #110).
        if let Some(conflict) = stale_by_heads(project, &history) {
            return refused(ApplyError::Conflict(conflict).to_string(), "CONFLICT");
        }
        return match validate(project).first() {
            Some(issue) => refused(issue.to_string(), "EDITED_INVALID"),
            None => Ok(Some(unrefused)),
        };
    };
    let edited = match merge_if_stale(project, &last, &history) {
        Ok(merged) => merged,
        Err(ApplyError::EditedInvalid(issues)) => {
            return match issues.first() {
                Some(issue) => refused(issue.to_string(), "EDITED_INVALID"),
                None => Ok(None),
            };
        }
        Err(e @ ApplyError::Conflict(_)) => return refused(e.to_string(), "CONFLICT"),
        Err(_) => None,
    };
    let edited = edited.as_ref().unwrap_or(project);
    // A stale buffer with no edit of its own keeps the newest state: nothing to log.
    if content(&last) == content(edited) {
        return Ok(None);
    }
    if let Some(issue) = new_issues(&last, edited).first() {
        return refused(issue.to_string(), "EDITED_INVALID");
    }
    // Compared only with the state the edit started from, as the next change compares it.
    let logged_rev = history.last().map_or(0, |r| r.rev);
    if (head_names(project.head.as_deref(), &last) || last.rev == logged_rev)
        && let Some(change) = ops::locked_track_change(&content(&last), &content(edited))
    {
        return refused(locked_edit_message(&change, &last_path), "TRACK_LOCKED");
    }
    Ok(Some(unrefused))
}

/// Without `.last`, the log's `head`s tell a save from an older buffer apart from a hand edit
/// of the newest state (#72): the file's `head` names an older record's state, not the newest.
/// Its starting state is known, but the newest is not, so nothing can be merged: a conflict
/// that names the revision to go back to. None for an edit of the newest state, a `head` no
/// record names, or a log from before #72 (its newest record has no `head`).
fn stale_by_heads(current: &Project, history: &[Record]) -> Option<Conflict> {
    let newest = history.last()?;
    let newest_head = newest.head.as_deref()?;
    let head = current.head.as_deref()?;
    if head == newest_head {
        return None;
    }
    // An `aborted` record carries the head of the state the log went back to, which an earlier
    // record names with its own revision: only that revision can be set back.
    let started = history
        .iter()
        .rev()
        .find(|r| r.op != ABORTED && r.head.as_deref() == Some(head))?;
    let cancelled = aborted_revs(history);
    Some(Conflict {
        op_index: 0,
        op: EXTERNAL_EDIT.to_owned(),
        // `head` names the revision the file was opened at; `rev` is what the file says.
        mismatches: vec![Mismatch {
            path: "head".to_owned(),
            expected: json!(started.rev),
            found: json!(current.rev),
        }],
        external_edit: false,
        theirs: history
            .iter()
            .filter(|r| r.rev > started.rev && r.op != ABORTED && !cancelled.contains(&r.rev))
            .cloned()
            .collect(),
    })
}

/// `project` with the logged `records` applied again, or None if one no longer fits: what it
/// expected does not hold, or it fails. A direct edit is applied again from its patch, and fails
/// when the patch does not apply; one logged without a patch cannot be repeated and is skipped,
/// as are cancellations.
fn replay(project: &Project, records: &[&Record]) -> Option<Project> {
    let mut state = to_value(project);
    for record in records {
        if record.op == ABORTED {
            continue;
        }
        if record.op == EXTERNAL_EDIT {
            let Some(patch) = record.args.get("patch").and_then(Value::as_array) else {
                continue;
            };
            let op = Op::Patch {
                patch: patch.clone(),
            };
            ops::apply(&mut state, &op, Checks { locks: false }).ok()?;
            continue;
        }
        let holds = record
            .pre
            .iter()
            .all(|(path, v)| ops::same_value(v, &ops::read_path(&state, path)));
        let applied = holds
            && Op::from_parts(&record.op, &record.args)
                .ok()
                .is_some_and(|op| ops::apply(&mut state, &op, Checks::default()).is_ok());
        if !applied {
            return None;
        }
    }
    normalize_numbers(&mut state);
    serde_json::from_value::<Project>(state).ok()
}

/// Problems in `next` that `before` did not have. Old problems do not block edits.
fn new_issues(before: &Project, next: &Project) -> Vec<Issue> {
    let known: HashSet<(&str, String)> = validate(before)
        .into_iter()
        .map(|i| (i.code, i.message))
        .collect();
    validate(next)
        .into_iter()
        .filter(|i| !known.contains(&(i.code, i.message.clone())))
        .collect()
}

/// Rebuilds the project as it was at `base_rev` by undoing later log records. Outside edits
/// logged without a patch cannot be undone and are taken as part of the current file. `None` if
/// an undo fails.
fn rebuild(current: &Value, history: &[Record], base_rev: u64) -> Option<Value> {
    rebuild_with(current, history, base_rev, |_, _| Some(()))
}

/// [`rebuild`], calling `visit` with the state each record produced, newest first, just before
/// that record is undone.
fn rebuild_with(
    current: &Value,
    history: &[Record],
    base_rev: u64,
    mut visit: impl FnMut(&Value, &Record) -> Option<()>,
) -> Option<Value> {
    let aborted = aborted_revs(history);
    let mut state = current.clone();
    for record in history.iter().rev().filter(|r| r.rev > base_rev) {
        if (record.op == EXTERNAL_EDIT && record.inv.is_none())
            || record.op == ABORTED
            || aborted.contains(&record.rev)
        {
            continue;
        }
        visit(&state, record)?;
        let op = inverse_of(record)?;
        ops::apply(&mut state, &op, Checks { locks: false }).ok()?;
    }
    Some(state)
}

/// The revisions that `aborted` records cancelled.
fn aborted_revs(history: &[Record]) -> HashSet<u64> {
    history
        .iter()
        .filter(|r| r.op == ABORTED)
        .flat_map(|r| r.args["revs"].as_array().cloned().unwrap_or_default())
        .filter_map(|v| v.as_u64())
        .collect()
}

fn inverse_of(record: &Record) -> Option<Op> {
    serde_json::from_value(record.inv.clone()?).ok()
}

/// The steps of an inverse, each with what it expects, read at `state` (the state the record it
/// takes back produced). An inverse that is a batch, such as the join that takes back
/// `split_clip`, becomes its separate operations, so every record names a real operation (D8).
fn inverse_steps(state: &Value, inverse: Op) -> Option<Vec<(Map<String, Value>, Op)>> {
    let steps = flatten(inverse);
    if steps.len() == 1 {
        return Some(
            steps
                .into_iter()
                .map(|op| (ops::pre(state, &op), op))
                .collect(),
        );
    }
    let mut state = state.clone();
    let mut out = Vec::with_capacity(steps.len());
    for op in steps {
        out.push((ops::pre(&state, &op), op.clone()));
        ops::apply(&mut state, &op, Checks { locks: false }).ok()?;
    }
    Some(out)
}

/// Whether a log record touched any of the mismatched paths.
///
/// Operations name the same thing in two ways: one clip or caption (`clips.c_1.volume`,
/// `captions.s_1`) or the track that holds it (`tracks.t_main` for `remove_track`,
/// `tracks.t_subs.captions` for `replace_captions`). A path on a track covers every clip and
/// caption whose ID appears in its values, before or after the change, so `theirs` lists the
/// change in either direction (#51).
///
/// A patch names things by JSON Pointer (`/tracks/0/clips/1/volume`); both sides are read as
/// named paths in `state` first, so a patch and a named operation on the same clip meet (#58).
fn touches(record: &Record, mismatches: &[Mismatch], state: &Value) -> bool {
    if record.op == EXTERNAL_EDIT {
        return true;
    }
    let named = |path: &str| {
        if path.starts_with('/') {
            ops::pointer_to_path(state, path).unwrap_or_else(|| path.to_owned())
        } else {
            path.to_owned()
        }
    };
    let mismatched: Vec<String> = mismatches.iter().map(|m| named(&m.path)).collect();
    record.pre.iter().any(|(path, before)| {
        let path = named(path);
        mismatches.iter().zip(&mismatched).any(|(m, m_path)| {
            ops::paths_overlap(&path, m_path)
                || covers(&path, &[before, &record.args], m_path)
                || covers(m_path, &[&m.expected, &m.found], &path)
        })
    })
}

/// Whether `container`, a path on a whole track or one of its lists, holds the clip or caption
/// that `item` is about. `values` are what the container held (and, for a record, its
/// arguments), searched for the item's ID.
fn covers(container: &str, values: &[&Value], item: &str) -> bool {
    if !container.starts_with("tracks.") {
        return false;
    }
    let mut parts = item.split('.');
    let (Some("clips" | "captions"), Some(id)) = (parts.next(), parts.next()) else {
        return false;
    };
    fn holds(value: &Value, id: &str) -> bool {
        match value {
            Value::Object(map) => {
                map.get("id").and_then(Value::as_str) == Some(id)
                    || map.values().any(|v| holds(v, id))
            }
            Value::Array(items) => items.iter().any(|v| holds(v, id)),
            _ => false,
        }
    }
    values.iter().any(|v| holds(v, id))
}

/// Every ID in the project and every ID the log ever mentioned.
fn used_ids(project: &Project, history: &[Record]) -> HashSet<String> {
    fn collect(value: &Value, out: &mut HashSet<String>) {
        match value {
            Value::Object(map) => {
                // A patch step that sets an ID: `{"op": "replace", "path": ".../id", "value": "c_7"}`.
                if let (Some(path), Some(id)) = (
                    map.get("path").and_then(Value::as_str),
                    map.get("value").and_then(Value::as_str),
                ) && path.ends_with("/id")
                {
                    out.insert(id.to_owned());
                }
                for (key, v) in map {
                    if (key == "id" || key == "new_id")
                        && let Some(s) = v.as_str()
                    {
                        out.insert(s.to_owned());
                    }
                    collect(v, out);
                }
            }
            Value::Array(items) => items.iter().for_each(|v| collect(v, out)),
            _ => {}
        }
    }
    let mut ids: HashSet<String> = all_ids(project).into_iter().map(str::to_owned).collect();
    for record in history {
        collect(&record.args, &mut ids);
        if let Some(inv) = &record.inv {
            collect(inv, &mut ids);
        }
    }
    ids
}

/// Fills in missing IDs as `<prefix>_<n>`, above every number used so far, and checks IDs the
/// caller chose. Returns every created ID.
fn assign_ids(
    ops: &mut [Op],
    used: &HashSet<String>,
    restoring: bool,
) -> Result<Vec<String>, ApplyError> {
    let mut taken: BTreeSet<String> = used.iter().cloned().collect();
    let mut created = Vec::new();
    let mut error = None;
    for (i, op) in ops.iter_mut().enumerate() {
        let name = op.name();
        ops::new_id_slots(op, &mut |prefix, slot| {
            if error.is_some() {
                return;
            }
            match slot {
                Some(id) => {
                    let bad_chars = id.is_empty()
                        || !id
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
                    if bad_chars {
                        error = Some(rejected(
                            i,
                            &name,
                            OpError {
                                code: "BAD_ID",
                                message: format!("id `{id}` may only use letters, digits, _ and -"),
                            },
                        ));
                    } else if taken.contains(id.as_str()) && !restoring {
                        error = Some(rejected(
                            i,
                            &name,
                            OpError {
                                code: "ID_REUSED",
                                message: format!(
                                    "id {id} is already used or was used before; IDs are never reused"
                                ),
                            },
                        ));
                    } else {
                        taken.insert(id.clone());
                        created.push(id.clone());
                    }
                }
                None => {
                    let next = taken
                        .iter()
                        .filter_map(|id| {
                            id.strip_prefix(prefix)?
                                .strip_prefix('_')?
                                .parse::<u64>()
                                .ok()
                        })
                        .max()
                        .unwrap_or(0)
                        + 1;
                    let id = format!("{prefix}_{next}");
                    taken.insert(id.clone());
                    created.push(id.clone());
                    *slot = Some(id);
                }
            }
        });
    }
    match error {
        Some(e) => Err(e),
        None => Ok(created),
    }
}

/// Top-level batches become separate operations, each with its own log record and revision.
fn flatten(op: Op) -> Vec<Op> {
    match op {
        Op::Batch { ops } => ops.into_iter().flat_map(flatten).collect(),
        op => vec![op],
    }
}

fn rejected(op_index: usize, op: &str, error: OpError) -> ApplyError {
    ApplyError::Rejected {
        op_index,
        op: op.to_owned(),
        error,
    }
}

/// A direct edit that changes a locked track is refused like a command would be (exit 4), and
/// the file keeps the edit so the person can fix or undo it (#104).
fn locked_edit(change: &ops::LockedChange, last: &Path) -> ApplyError {
    ApplyError::Rejected {
        op_index: 0,
        op: EXTERNAL_EDIT.to_owned(),
        error: OpError::new("TRACK_LOCKED", locked_edit_message(change, last)),
    }
}

/// `last` is the copy of the last logged state, named so the person knows it puts the file back.
fn locked_edit_message(change: &ops::LockedChange, last: &Path) -> String {
    let copy = last
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    format!(
        "the file was edited directly and changes locked track {} ({}); take that part of the \
         edit out of the file, or unlock the track in the same edit, then try again (copying \
         {copy} over the file puts back the last logged state, without any of the edit)",
        change.track,
        change.fields.join(", ")
    )
}

/// What a direct edit is compared on: the project without `rev` and `head`.
fn content(project: &Project) -> Value {
    let mut value = to_value(project);
    if let Some(map) = value.as_object_mut() {
        map.remove("rev");
        map.remove("head");
    }
    value
}

fn to_value(project: &Project) -> Value {
    let mut value = serde_json::to_value(project).expect("a project always serializes to JSON");
    normalize_numbers(&mut value);
    value
}

fn new_token(prefix: &str, path: &Path) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let seed = format!("{}:{}:{nanos}:{n}", std::process::id(), path.display());
    let digest = Sha256::digest(seed.as_bytes());
    // 16 hex characters: every CLI command is a session of its own, and undo by session (#24)
    // must never mix two of them up.
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("{prefix}{hex}")
}
