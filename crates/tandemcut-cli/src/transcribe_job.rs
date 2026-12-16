//! `tandemcut transcribe --job <id>`: the background process of a transcription job that the
//! MCP server starts (#26). It holds the job's lock, writes how far it is into the job's record
//! ([`tandemcut_core::transcribe_job`]) at most twice a second, and when it ends copies its own
//! `--json` result, which the starting process sent to the job's `.transcribe.out` file, into
//! the record.

use std::cell::{Cell, RefCell};
use std::io::Write as _;
use std::path::Path;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::anyhow;
use serde_json::{Value, json};
use tandemcut_core::files;
use tandemcut_core::transcribe_job::{Hold, TranscribeJob, TranscribeJobs};
use tandemcut_whisper::models::Model;

use crate::edit::{EditOpts, Failure};

/// The longest a step's percent goes unwritten while it moves.
const WRITE_EVERY: Duration = Duration::from_millis(500);

/// Where a transcription says how far it is: on the terminal, or in its job's record.
#[derive(Clone, Default)]
pub(crate) enum Progress {
    #[default]
    Terminal,
    Job(Rc<JobRun>),
}

impl Progress {
    /// A model download starts.
    pub(crate) fn download_starts(&self, model: &Model) {
        match self {
            Progress::Terminal => eprintln!(
                "Downloading the {} model ({} MB) from {}",
                model.name,
                crate::models::megabytes(model),
                model.url()
            ),
            Progress::Job(run) => run.step(downloading(model), Some(0.0)),
        }
    }

    /// `bytes` of a model are downloaded; `shown` is the whole percent shown so far.
    pub(crate) fn downloaded(&self, model: &Model, bytes: u64, shown: &mut u64) {
        match self {
            Progress::Terminal => *shown = crate::models::report(model, bytes, *shown),
            Progress::Job(run) => {
                let percent = (bytes * 100 / model.bytes.max(1)).min(99);
                if percent > *shown {
                    *shown = percent;
                    run.step(downloading(model), Some(percent as f64));
                }
            }
        }
    }

    /// A model download has ended.
    pub(crate) fn download_ends(&self) {
        if let Progress::Terminal = self {
            eprintln!();
        }
    }

    /// The models are loading into the speech engine.
    pub(crate) fn loading(&self) {
        if let Progress::Job(run) = self {
            run.step("loading the speech model".to_owned(), None);
        }
    }

    /// Recognition of `clip`, the `place`th of `of` clips, is `done` (0 to 1) through its
    /// current chunk; `shown` is the whole percent shown so far.
    pub(crate) fn recognizing(
        &self,
        clip: &str,
        place: (usize, usize),
        done: f64,
        shown: &mut i64,
    ) {
        let percent = (done * 100.0) as i64;
        if percent <= *shown {
            return;
        }
        *shown = percent;
        match self {
            Progress::Terminal => eprint!("\r  {clip}: {percent:>3}%"),
            Progress::Job(run) => {
                let (n, of) = place;
                let step = if of > 1 {
                    format!("recognizing the speech in {clip} ({n} of {of})")
                } else {
                    format!("recognizing the speech in {clip}")
                };
                run.step(step, Some(percent as f64));
            }
        }
    }

    /// A chunk's recognition has ended.
    pub(crate) fn recognized(&self) {
        if let Progress::Terminal = self {
            eprintln!();
        }
    }

    /// The captions are being written to the project.
    pub(crate) fn writing(&self) {
        if let Progress::Job(run) = self {
            run.step("writing the captions".to_owned(), None);
        }
    }

    /// The line that says what the change did, for the job's result.
    pub(crate) fn summary(&self, line: String) {
        if let Progress::Job(run) = self {
            *run.summary.borrow_mut() = Some(line);
        }
    }
}

fn downloading(model: &Model) -> String {
    format!(
        "downloading the {} model ({} MB)",
        model.name,
        crate::models::megabytes(model)
    )
}

/// The running job of this process.
pub(crate) struct JobRun {
    jobs: TranscribeJobs,
    job: RefCell<TranscribeJob>,
    written: Cell<Instant>,
    summary: RefCell<Option<String>>,
    _hold: Hold,
}

impl JobRun {
    /// Writes the step, at once when it is a new step, at most every [`WRITE_EVERY`] when only
    /// its percent moved. A record that cannot be written is left as it was: the transcription
    /// goes on, and the job's result is written when it ends.
    fn step(&self, step: String, percent: Option<f64>) {
        let mut job = self.job.borrow_mut();
        let new = job.step != step;
        if !new && job.percent == percent {
            return;
        }
        job.step = step;
        job.percent = percent;
        if new || self.written.get().elapsed() >= WRITE_EVERY {
            let _ = self.jobs.write(&job);
            self.written.set(Instant::now());
        }
    }
}

/// Takes the project's one transcription for `holder` (a job ID, or empty from a terminal),
/// refused with `TRANSCRIBE_BUSY` while another runs.
pub(crate) fn take(path: &Path, holder: &str) -> Result<Hold, Failure> {
    TranscribeJobs::of(path).take(holder).map_err(|e| {
        if e.kind() == std::io::ErrorKind::WouldBlock {
            Failure::TranscribeBusy(e.to_string())
        } else {
            Failure::input(anyhow!("cannot start the transcription: {e}"))
        }
    })
}

/// Runs `transcribe` as job `id` of the project at `path`: takes the job's lock, writes the
/// record, and when `transcribe` returns, ends the record with the result it printed.
pub(crate) fn run(
    id: &str,
    path: &Path,
    opts: &EditOpts,
    transcribe: impl FnOnce(&Progress) -> Result<ExitCode, Failure>,
) -> Result<ExitCode, Failure> {
    if !opts.json || opts.dry_run {
        return Err(Failure::input(anyhow!(
            "--job runs a transcription job for the MCP server; give --json, and no --dry-run"
        )));
    }
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let jobs = TranscribeJobs::of(&absolute);
    let hold = jobs
        .hold(id)
        .map_err(|e| Failure::input(anyhow!("cannot run job {id}: {e}")))?;
    let job = TranscribeJob::started(id, &absolute);
    jobs.write(&job)
        .map_err(|e| Failure::input(anyhow!("cannot write the record of job {id}: {e}")))?;
    let run = Rc::new(JobRun {
        jobs: jobs.clone(),
        job: RefCell::new(job),
        written: Cell::new(Instant::now()),
        summary: RefCell::new(None),
        _hold: hold,
    });
    let progress = Progress::Job(Rc::clone(&run));
    let code = match take(&absolute, id).and_then(|_running| transcribe(&progress)) {
        Ok(code) => code,
        Err(failure) => failure.report(true),
    };
    let _ = std::io::stdout().flush();
    let mut outcome = files::read_plain(&jobs.output(id), files::OUTPUT_MAX)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or_else(|| {
            json!({"ok": false, "error": {
                "code": "ERROR",
                "message": format!("the result of job {id} could not be read from {}", jobs.output(id).display()),
            }})
        });
    if let (Some(line), Some(fields)) = (run.summary.borrow().clone(), outcome.as_object_mut())
        && fields.get("ok") == Some(&Value::Bool(true))
    {
        fields.insert("summary".into(), json!(line));
    }
    let mut job = run.job.borrow().clone();
    job.end(outcome);
    let _ = jobs.write(&job);
    Ok(code)
}
