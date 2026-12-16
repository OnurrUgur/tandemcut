//! Transcription jobs (#26): `tandemcut transcribe` run in the background, so the MCP server can
//! start one and an agent can follow it. A first transcription downloads its models and then
//! runs for minutes, longer than a client waits for one tool call.
//!
//! They live next to the render jobs, in `.film.tandem.jobs/` for `film.tandem.json`, under names
//! the render jobs pass over:
//!
//! - `<id>.transcribe.json`: the [`TranscribeJob`], written whole to a temporary file and
//!   renamed, so a reader never sees half a record.
//! - `<id>.transcribe.out`: what the command prints, its `--json` result. The process that
//!   starts the job sends the command's output there; the job copies it into its record as
//!   [`TranscribeJob::outcome`] when it ends.
//! - `<id>.transcribe.lock`: held with an OS lock by the process that transcribes for as long as
//!   it runs. A job whose record has not ended while no process holds its lock was killed:
//!   [`TranscribeJobs::read`] reports it failed with [`KILLED`].
//!
//! - `transcribe.lock`: the project's one transcription (#118), held with an OS lock by the
//!   process that transcribes, a job or a `tandemcut transcribe` run from a terminal, which
//!   writes its job ID there. Each transcription loads its own speech model, so they run one at
//!   a time, as renders do: [`TranscribeJobs::take`] refuses while another holds it.
//!
//! Only the newest [`KEEP`] ended jobs are kept; older ones go when a job starts.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::files;

/// How many ended jobs are kept.
pub const KEEP: usize = 20;

/// The error code and message of a job whose process ended without saying how it went.
pub const KILLED_CODE: &str = "KILLED";
pub const KILLED: &str = "the transcribe process ended before it finished (killed or crashed)";

/// The step a job is on before its checks have passed.
pub const CHECKING: &str = "checking the clips and their media";

/// Where a job is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Running,
    /// The captions are written: [`TranscribeJob::outcome`] is the command's result.
    Done,
    /// Nothing was changed: [`TranscribeJob::outcome`] holds the error.
    Failed,
}

/// The record of one transcription job, as `<id>.transcribe.json` holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscribeJob {
    pub id: String,
    pub state: State,
    /// What it is doing, in words: `downloading model small`, `recognizing c_2 (1 of 3)`.
    pub step: String,
    /// How far the step is, 0 to 100; `None` for a step that is not measured.
    pub percent: Option<f64>,
    /// The project file, as an absolute path.
    pub project: PathBuf,
    /// The process that transcribes.
    pub pid: u32,
    /// UTC, `YYYY-MM-DDTHH:MM:SSZ`.
    pub started_at: String,
    pub ended_at: Option<String>,
    /// Once ended, what `tandemcut transcribe --json` printed: `{"ok": true, "rev", ...}`, or
    /// `{"ok": false, "error": {"code", "message", ...}}`.
    pub outcome: Option<Value>,
}

impl TranscribeJob {
    /// A job that has just started, on [`CHECKING`].
    pub fn started(id: &str, project: &Path) -> TranscribeJob {
        TranscribeJob {
            id: id.to_owned(),
            state: State::Running,
            step: CHECKING.to_owned(),
            percent: None,
            project: project.to_owned(),
            pid: std::process::id(),
            started_at: crate::log::now(),
            ended_at: None,
            outcome: None,
        }
    }

    /// Ends the job with `outcome`, the command's `--json` result: done when it says `ok`.
    pub fn end(&mut self, outcome: Value) {
        self.state = if outcome["ok"] == true {
            State::Done
        } else {
            State::Failed
        };
        self.percent = None;
        self.step = match self.state {
            State::Done => "done",
            _ => "failed",
        }
        .to_owned();
        self.ended_at = Some(crate::log::now());
        self.outcome = Some(outcome);
    }

    pub fn ended(&self) -> bool {
        self.state != State::Running
    }
}

/// The transcription jobs of one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscribeJobs {
    dir: PathBuf,
}

/// The lock of a running job, held until it is dropped or the process ends.
#[derive(Debug)]
pub struct Hold {
    _file: File,
}

impl TranscribeJobs {
    /// The jobs of `project_file`: `.film.tandem.jobs/` next to `film.tandem.json`, the folder
    /// the render jobs use.
    pub fn of(project_file: &Path) -> TranscribeJobs {
        let name = project_file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let stem = name.strip_suffix(".json").unwrap_or(&name);
        let folder = match project_file.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        TranscribeJobs {
            dir: folder.join(format!(".{stem}.jobs")),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// A new job ID: `x` and the start time in milliseconds, in hex, then this process's ID, so
    /// IDs sort by when their jobs started.
    pub fn new_id() -> String {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        format!("x{millis:011x}{:05x}", std::process::id() & 0xf_ffff)
    }

    fn record(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.transcribe.json"))
    }

    /// Where the command's output goes.
    pub fn output(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.transcribe.out"))
    }

    fn lock_file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.transcribe.lock"))
    }

    /// Takes the lock of job `id` for this process, and removes the oldest ended jobs.
    pub fn hold(&self, id: &str) -> io::Result<Hold> {
        check_id(id)?;
        fs::create_dir_all(&self.dir)?;
        let file = files::open_plain(
            &self.lock_file(id),
            OpenOptions::new().write(true).create(true).truncate(false),
        )?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    ErrorKind::AlreadyExists,
                    format!("job {id} is already running"),
                ));
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
        self.prune();
        Ok(Hold { _file: file })
    }

    /// Takes the project's one transcription for `holder`, the job ID, or empty for a
    /// transcription run from a terminal. While another process holds it, this is refused with
    /// [`ErrorKind::WouldBlock`] and a message that names the job running, when it is one.
    pub fn take(&self, holder: &str) -> io::Result<Hold> {
        fs::create_dir_all(&self.dir)?;
        let mut file = files::open_plain(
            &self.dir.join("transcribe.lock"),
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false),
        )?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let mut running = String::new();
                let _ = (&mut file)
                    .take(files::LOCK_MAX)
                    .read_to_string(&mut running);
                return Err(io::Error::new(
                    ErrorKind::WouldBlock,
                    self.busy_message(running.trim()),
                ));
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
        file.set_len(0)?;
        file.rewind()?;
        file.write_all(holder.as_bytes())?;
        Ok(Hold { _file: file })
    }

    fn busy_message(&self, running: &str) -> String {
        const ONE: &str = "one transcription per project at a time";
        match self.read(running) {
            Ok(job) if !job.ended() => format!(
                "job {} is already transcribing this project ({}): {ONE}; wait for it to end, and follow it with transcribe_status",
                job.id, job.step
            ),
            _ => format!(
                "another transcription of this project is running (`tandemcut transcribe` from a terminal): {ONE}; wait for it to end"
            ),
        }
    }

    /// Whether a process holds the lock of job `id`.
    fn held(&self, id: &str) -> bool {
        let Ok(file) = files::open_plain(&self.lock_file(id), OpenOptions::new().write(true))
        else {
            return false;
        };
        matches!(file.try_lock(), Err(TryLockError::WouldBlock))
    }

    /// Writes a job's record whole: to a temporary file, then renamed onto the record.
    pub fn write(&self, job: &TranscribeJob) -> io::Result<()> {
        check_id(&job.id)?;
        fs::create_dir_all(&self.dir)?;
        let part = self.dir.join(format!(
            ".{}.transcribe.json.part-{}",
            job.id,
            std::process::id()
        ));
        let mut text = serde_json::to_string_pretty(job).map_err(io::Error::other)?;
        text.push('\n');
        fs::write(&part, text)?;
        fs::rename(&part, self.record(&job.id)).inspect_err(|_| {
            let _ = fs::remove_file(&part);
        })
    }

    /// The record of job `id`, as it stands: a job that has not ended but whose lock no process
    /// holds is reported failed, with [`KILLED`].
    pub fn read(&self, id: &str) -> io::Result<TranscribeJob> {
        check_id(id)?;
        let text = files::read_plain(&self.record(id), files::RECORD_MAX).map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                io::Error::new(
                    ErrorKind::NotFound,
                    format!("there is no transcription job {id}"),
                )
            } else {
                e
            }
        })?;
        let mut job: TranscribeJob = serde_json::from_str(&text).map_err(|e| {
            io::Error::new(
                ErrorKind::InvalidData,
                format!("the record of job {id} cannot be read: {e}"),
            )
        })?;
        // Read the record again after looking at the lock: the job may have ended in between,
        // letting go of its lock just after writing its last record.
        if !job.ended() && !self.held(id) {
            if let Ok(again) = files::read_plain(&self.record(id), files::RECORD_MAX)
                && let Ok(again) = serde_json::from_str::<TranscribeJob>(&again)
                && again.ended()
            {
                return Ok(again);
            }
            job.end(json!({"ok": false, "error": {"code": KILLED_CODE, "message": KILLED}}));
        }
        Ok(job)
    }

    /// Every job, oldest first.
    pub fn list(&self) -> Vec<TranscribeJob> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut ids: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let id = name.strip_suffix(".transcribe.json")?;
                check_id(id).is_ok().then(|| id.to_owned())
            })
            .collect();
        ids.sort();
        ids.iter().filter_map(|id| self.read(id).ok()).collect()
    }

    /// Removes the files of ended jobs beyond the newest [`KEEP`].
    fn prune(&self) {
        let ended: Vec<TranscribeJob> = self.list().into_iter().filter(|j| j.ended()).collect();
        for job in ended.iter().rev().skip(KEEP) {
            let _ = fs::remove_file(self.record(&job.id));
            let _ = fs::remove_file(self.output(&job.id));
            let _ = fs::remove_file(self.lock_file(&job.id));
        }
    }
}

/// A job ID names files, so it is one plain name.
fn check_id(id: &str) -> io::Result<()> {
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(io::Error::new(
            ErrorKind::NotFound,
            format!("{id:?} is not a transcription job ID"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!(
            "tandemcut-transcribe-job-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    /// The jobs folder can come with a cloned project: a record that is a link to `/dev/zero`, a
    /// pipe or a huge file is refused at once and left out of the list, and a lock that is a
    /// link is never opened, so nothing is written through it (#167).
    #[cfg(unix)]
    #[test]
    fn planted_records_and_locks_are_refused_without_hanging() {
        let t = temp("planted");
        let project = t.0.join("film.tandem.json");
        let jobs = TranscribeJobs::of(&project);
        let mut done = TranscribeJob::started("x1", &project);
        done.end(json!({"ok": true}));
        jobs.write(&done).unwrap();
        std::os::unix::fs::symlink("/dev/zero", jobs.record("xzero")).unwrap();
        File::create(jobs.record("xbig"))
            .unwrap()
            .set_len(files::RECORD_MAX + 1)
            .unwrap();
        let fifo = std::process::Command::new("mkfifo")
            .arg(jobs.record("xpipe"))
            .status()
            .is_ok_and(|s| s.success());
        for id in ["xzero", "xbig"].into_iter().chain(fifo.then_some("xpipe")) {
            assert_eq!(
                jobs.read(id).unwrap_err().kind(),
                ErrorKind::InvalidData,
                "{id}"
            );
        }
        let ids: Vec<String> = jobs.list().into_iter().map(|j| j.id).collect();
        assert_eq!(ids, ["x1"]);

        let target = t.0.join("someone-elses.txt");
        fs::write(&target, "keep me\n").unwrap();
        std::os::unix::fs::symlink(&target, jobs.dir.join("transcribe.lock")).unwrap();
        std::os::unix::fs::symlink(&target, jobs.lock_file("x3")).unwrap();
        assert_eq!(jobs.take("x3").unwrap_err().kind(), ErrorKind::InvalidData);
        assert_eq!(jobs.hold("x3").unwrap_err().kind(), ErrorKind::InvalidData);
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep me\n");
    }

    #[test]
    fn one_transcription_runs_per_project_at_a_time() {
        let t = temp("one");
        let jobs = TranscribeJobs::of(&t.0.join("film.tandem.json"));
        let _job = jobs.hold("x1").unwrap();
        jobs.write(&TranscribeJob::started("x1", &t.0.join("film.tandem.json")))
            .unwrap();
        let running = jobs.take("x1").unwrap();
        let e = jobs.take("x2").unwrap_err();
        assert_eq!(e.kind(), ErrorKind::WouldBlock);
        assert!(
            e.to_string().starts_with(&format!(
                "job x1 is already transcribing this project ({CHECKING})"
            )),
            "{e}"
        );
        drop(running);
        let terminal = jobs.take("").unwrap();
        let e = jobs.take("x3").unwrap_err();
        assert!(
            e.to_string()
                .starts_with("another transcription of this project is running"),
            "{e}"
        );
        drop(terminal);
        jobs.take("x3").unwrap();
    }

    #[test]
    fn the_folder_is_the_render_jobs_folder() {
        let jobs = TranscribeJobs::of(Path::new("dir/film.tandem.json"));
        assert_eq!(jobs.dir(), Path::new("dir/.film.tandem.jobs"));
        assert_eq!(
            jobs.output("x1"),
            Path::new("dir/.film.tandem.jobs/x1.transcribe.out")
        );
        let id = TranscribeJobs::new_id();
        assert!(id.starts_with('x') && check_id(&id).is_ok(), "{id}");
    }

    #[test]
    fn a_held_job_reads_as_written_and_ends_with_its_outcome() {
        let t = temp("held");
        let jobs = TranscribeJobs::of(&t.0.join("film.tandem.json"));
        let hold = jobs.hold("x1").unwrap();
        let mut job = TranscribeJob::started("x1", &t.0.join("film.tandem.json"));
        jobs.write(&job).unwrap();
        assert_eq!(jobs.read("x1").unwrap(), job);
        assert_eq!(jobs.read("x1").unwrap().step, CHECKING);
        // A second process cannot run the same job.
        assert_eq!(
            jobs.hold("x1").unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        job.end(json!({"ok": true, "rev": 4}));
        jobs.write(&job).unwrap();
        drop(hold);
        let read = jobs.read("x1").unwrap();
        assert_eq!(read.state, State::Done);
        assert_eq!(read.outcome.unwrap()["rev"], 4);
    }

    #[test]
    fn a_job_no_process_holds_reads_as_killed() {
        let t = temp("killed");
        let jobs = TranscribeJobs::of(&t.0.join("film.tandem.json"));
        jobs.write(&TranscribeJob::started("x1", &t.0.join("film.tandem.json")))
            .unwrap();
        let job = jobs.read("x1").unwrap();
        assert_eq!(job.state, State::Failed);
        assert_eq!(job.outcome.unwrap()["error"]["code"], KILLED_CODE);
    }

    #[test]
    fn a_failed_outcome_fails_the_job() {
        let mut job = TranscribeJob::started("x1", Path::new("film.tandem.json"));
        job.end(json!({"ok": false, "error": {"code": "BAD_INPUT", "message": "no clip c_9"}}));
        assert_eq!(job.state, State::Failed);
        assert!(job.ended_at.is_some());
    }

    #[test]
    fn ids_that_name_other_files_are_refused() {
        let jobs = TranscribeJobs::of(Path::new("film.tandem.json"));
        for id in ["", "../x", "x.y", "x/y"] {
            assert_eq!(
                jobs.read(id).unwrap_err().kind(),
                ErrorKind::NotFound,
                "{id}"
            );
        }
        assert!(
            jobs.read("x9")
                .unwrap_err()
                .to_string()
                .contains("no transcription job x9")
        );
    }

    #[test]
    fn only_the_newest_ended_jobs_are_kept_and_render_records_stay() {
        let t = temp("prune");
        let project = t.0.join("film.tandem.json");
        let jobs = TranscribeJobs::of(&project);
        fs::create_dir_all(jobs.dir()).unwrap();
        fs::write(jobs.dir().join("j1.json"), "{}").unwrap();
        for n in 0..KEEP + 3 {
            let mut job = TranscribeJob::started(&format!("x{n:03}"), &project);
            job.end(json!({"ok": true}));
            jobs.write(&job).unwrap();
        }
        let _hold = jobs.hold("x999").unwrap();
        let left = jobs.list();
        assert_eq!(left.len(), KEEP);
        assert_eq!(left[0].id, "x003");
        assert!(jobs.dir().join("j1.json").exists());
    }
}
