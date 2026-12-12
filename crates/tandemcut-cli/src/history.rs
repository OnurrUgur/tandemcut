//! `tandemcut log`, `undo` and `redo`: the change log as history, and taking changes back (D8).

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Result, anyhow};
use clap::Args;
use serde_json::json;
use tandemcut_core::{ActorFilter, ApplyError, Change, Selector, Session, history};

use crate::edit::{Failure, hint_unsigned, open_session, print_json};

#[derive(Debug, Args)]
pub struct LogArgs {
    /// The project file. Default: the only *.tandem.json in the current folder.
    #[arg(long, value_name = "FILE")]
    pub project: Option<PathBuf>,
    /// Only changes by `agent` (any agent), `human` (human:app, the app), or one
    /// author such as `agent:claude-code` or `cli` (a command run without TANDEMCUT_ACTOR).
    #[arg(long, value_name = "WHO")]
    pub by: Option<ActorFilter>,
    /// How many of the newest changes to show.
    #[arg(long, value_name = "N", default_value_t = 20)]
    pub last: usize,
    /// Print the changes as a JSON array of {rev, at, by, session, batch, op, summary, undone}.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
#[group(skip)]
pub struct UndoArgs {
    /// The project file. Default: the only *.tandem.json in the current folder.
    #[arg(long, value_name = "FILE")]
    pub project: Option<PathBuf>,
    /// Undo the newest change by `agent`, `human`, or one author such as `agent:claude-code`.
    /// With --batch, --rev or --session it is a check instead: the undo only goes ahead when
    /// that author made the change.
    #[arg(long, value_name = "WHO")]
    pub by: Option<ActorFilter>,
    /// Undo one batch (one command), by the ID `tandemcut log --json` shows.
    #[arg(long, value_name = "ID", group = "which")]
    pub batch: Option<String>,
    /// Undo one change, by its number in `tandemcut log`.
    #[arg(long, value_name = "N", group = "which")]
    pub rev: Option<u64>,
    /// Undo everything one session (an agent connection, one CLI command) changed.
    #[arg(long, value_name = "ID", group = "which")]
    pub session: Option<String>,
    /// Print the result as JSON: {"ok", "rev", "undone": [changes]} or {"ok": false, "error"}.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RedoArgs {
    /// The project file. Default: the only *.tandem.json in the current folder.
    #[arg(long, value_name = "FILE")]
    pub project: Option<PathBuf>,
    /// Print the result as JSON: {"ok", "rev", "redone": [changes]} or {"ok": false, "error"}.
    #[arg(long)]
    pub json: bool,
}

/// `#18 12:04 agent:claude-code trimmed c_12 (out 10.2 → 9.4)`
fn line(c: &Change) -> String {
    let time = c.at.get(11..16).unwrap_or(&c.at);
    let undone = if c.undone { "  (undone)" } else { "" };
    format!("#{} {time} {} {}{undone}", c.rev, c.by, c.summary)
}

pub fn log(args: LogArgs, find: impl Fn() -> Result<PathBuf>) -> ExitCode {
    let path = match args.project.map_or_else(&find, Ok) {
        Ok(path) => path,
        Err(e) => return Failure::input(e).report(args.json),
    };
    let changes = match history::read(&path) {
        Ok(changes) => changes,
        Err(e) => return Failure::input(e.into()).report(args.json),
    };
    let logged_any = !changes.is_empty();
    let mut shown: Vec<Change> = changes
        .into_iter()
        .filter(|c| args.by.as_ref().is_none_or(|f| f.matches(&c.by)))
        .collect();
    let skip = shown.len().saturating_sub(args.last);
    shown.drain(..skip);
    if args.json {
        print_json(&json!(shown));
    } else if args.last == 0 {
        // Asked for none: print none (#59).
    } else if shown.is_empty() && args.by.is_some() && logged_any {
        println!("No changes by that author.");
    } else if shown.is_empty() {
        println!("No changes logged yet.");
    } else {
        for c in &shown {
            println!("{}", line(c));
        }
    }
    ExitCode::SUCCESS
}

pub fn undo(args: UndoArgs, find: impl Fn() -> Result<PathBuf>) -> ExitCode {
    let selector = match (args.batch, args.rev, args.session) {
        (Some(batch), _, _) => Selector::Batch(batch),
        (_, Some(rev), _) => Selector::Rev(rev),
        (_, _, Some(session)) => Selector::Session(session),
        _ => Selector::Last(args.by.clone()),
    };
    let project = match args.project.map_or_else(&find, Ok) {
        Ok(path) => path,
        Err(e) => return Failure::input(e).report(args.json),
    };
    // `--by` with another selector: every change it names must be by that author (#59).
    if let (Some(filter), false) = (&args.by, matches!(selector, Selector::Last(_))) {
        let changes = match history::read(&project) {
            Ok(changes) => changes,
            Err(e) => return Failure::input(e.into()).report(args.json),
        };
        let named = changes.iter().filter(|c| match &selector {
            Selector::Batch(id) => c.batch.as_deref() == Some(id.as_str()),
            Selector::Rev(rev) => c.rev == *rev,
            Selector::Session(id) => c.session.as_deref() == Some(id.as_str()),
            Selector::Last(_) | Selector::LastInSession(_) => false,
        });
        if let Some(other) = named.into_iter().find(|c| !filter.matches(&c.by)) {
            let wanted = match filter {
                ActorFilter::Agent => "agent",
                ActorFilter::Human => "human",
                ActorFilter::Exact(who) => who.as_str(),
            };
            return Failure::input(anyhow!(
                "rev {} is by {}, not {wanted}; nothing was undone",
                other.rev,
                other.by
            ))
            .report(args.json);
        }
    }
    take_back(Some(project), args.json, find, "Undid", "undone", |s| {
        s.undo(selector)
    })
}

pub fn redo(args: RedoArgs, find: impl Fn() -> Result<PathBuf>) -> ExitCode {
    take_back(
        args.project,
        args.json,
        find,
        "Redid",
        "redone",
        Session::redo,
    )
}

fn take_back(
    project: Option<PathBuf>,
    json: bool,
    find: impl Fn() -> Result<PathBuf>,
    verb: &str,
    key: &str,
    run: impl FnOnce(&mut Session) -> Result<tandemcut_core::Applied, ApplyError>,
) -> ExitCode {
    let result = (|| {
        let path = project.map_or_else(&find, Ok).map_err(Failure::input)?;
        let mut session = open_session(&path)?;
        let before = session.project().rev;
        let applied = run(&mut session).map_err(|e| match e {
            ApplyError::Conflict(c) => Failure::UndoConflict(c),
            ApplyError::Rejected {
                op_index,
                op,
                error,
            } if error.code != "TRACK_LOCKED" => Failure::UndoBlocked {
                op_index,
                op,
                error,
            },
            e => Failure::apply(e),
        })?;
        let log = tandemcut_core::log::read(&tandemcut_core::log::log_path(&path))
            .map_err(|e| Failure::input(anyhow!(e)))?;
        let taken: Vec<Change> = history::changes(&log)
            .into_iter()
            .filter(|c| c.rev > before)
            .collect();
        Ok::<_, Failure>((applied, taken))
    })();
    let (applied, taken) = match result {
        Ok(done) => done,
        Err(failure) => return failure.report(json),
    };
    if json {
        print_json(&json!({"ok": true, "rev": applied.rev, key: taken}));
        return ExitCode::SUCCESS;
    }
    hint_unsigned();
    if let [one] = taken.as_slice() {
        println!("{}. Now at rev {}.", capitalized(&one.summary), applied.rev);
    } else {
        println!(
            "{verb} {} changes in one step, now at rev {}:",
            taken.len(),
            applied.rev
        );
        for c in &taken {
            println!("  {}", c.summary);
        }
    }
    ExitCode::SUCCESS
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}
