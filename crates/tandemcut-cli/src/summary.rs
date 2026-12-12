//! `tandemcut summary`: what is in the project, in a few dozen lines an agent can read before it
//! plans an edit (#18).

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::Args;
use tandemcut_core::history;
use tandemcut_core::summary::{Summary, summarize};

use crate::edit::{Failure, print_json};

#[derive(Debug, Args)]
pub struct SummaryArgs {
    /// The project file. Default: the only *.tandem.json in the current folder.
    #[arg(long, value_name = "FILE")]
    pub project: Option<PathBuf>,
    /// Print every clip as JSON (times in seconds) instead of the short text.
    #[arg(long)]
    pub json: bool,
}

pub fn summary(args: SummaryArgs, find: impl Fn() -> Result<PathBuf>) -> ExitCode {
    match build(args.project, find) {
        Ok((path, s)) => {
            if args.json {
                print_json(&serde_json::to_value(&s).expect("a summary always serializes"));
            } else {
                print!(
                    "{}",
                    tandemcut_core::summary::text(
                        &path.display().to_string(),
                        &s,
                        "tandemcut summary --json"
                    )
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => Failure::input(e).report(args.json),
    }
}

fn build(
    project: Option<PathBuf>,
    find: impl Fn() -> Result<PathBuf>,
) -> Result<(PathBuf, Summary)> {
    let path = project.map_or_else(find, Ok)?;
    let file = tandemcut_core::read_file(&path).map_err(|e| match e {
        tandemcut_core::LoadError::Io { source, .. } => {
            anyhow::Error::new(source).context(format!("cannot read {}", path.display()))
        }
        e => anyhow::anyhow!("{}", e.to_issue()),
    })?;
    let changes = history::read(&path).with_context(|| "cannot read the change log")?;
    let mut s = summarize(&file, &changes);
    s.hand_edit = tandemcut_core::unlogged_edit(&path, &file)
        .with_context(|| "cannot read the change log")?;
    Ok((path, s))
}
