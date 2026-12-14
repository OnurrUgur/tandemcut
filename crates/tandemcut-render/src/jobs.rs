//! Render jobs (#19): a render that other processes can follow and cancel through files next to
//! the project, so the CLI, the MCP server (#30) and the app's export (#39) share one record.
//!
//! For `film.tandem.json` the jobs live in `.film.tandem.jobs/`:
//!
//! - `<id>.json`: the [`Job`], written whole to a temporary file and renamed, at most twice a
//!   second while it runs, so a reader never sees half a record.
//! - `<id>.project.json`: the project as it was when the job started. The render works on this
//!   snapshot, so edits made while it runs change nothing in it. Removed when the job ends.
//! - `<id>.cancel`: asks the job to stop. The job looks for it about ten times a second.
//! - `render.lock`: the ID of the job that holds the project's one render. A job that ended, or
//!   whose process no longer runs, holds nothing, so a killed render never blocks the next.
//!
//! A job whose process is gone while its record still says `queued` or `running` was killed:
//! [`Jobs::read`] reports it `failed` with an error saying so.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tandemcut_core::Project;
use tandemcut_media::Error;

use crate::render::{Progress, RenderOptions, STOPPED, render_until};
use crate::system;

/// The longest a running job's record goes without being written again.
const WRITE_EVERY: Duration = Duration::from_millis(500);

/// The error of a job whose process ended without saying how the render went.
pub const KILLED: &str = "the render process ended before the render finished (killed or crashed)";

/// Where a job is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Started, not rendering yet.
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl State {
    /// Whether the job has ended: done, failed or cancelled.
    pub fn ended(self) -> bool {
        matches!(self, State::Done | State::Failed | State::Cancelled)
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            State::Queued => "queued",
            State::Running => "running",
            State::Done => "done",
            State::Failed => "failed",
            State::Cancelled => "cancelled",
        })
    }
}

/// The record of one render job, as `<id>.json` holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub state: State,
    /// How much of the video is written, 0 to 100.
    pub percent: f64,
    /// Frames written, and in all.
    pub frame: u64,
    pub frames: u64,
    /// Frames written per second so far.
    pub fps: f64,
    /// Seconds left at that speed; `None` until a frame is written.
    pub eta_s: Option<f64>,
    /// The most memory the render process held, in MB; `None` where it cannot be read.
    pub peak_rss_mb: Option<f64>,
    /// The MP4 the job writes, as an absolute path. Nothing is there until it is done.
    pub output: PathBuf,
    /// Picture size.
    pub width: u32,
    pub height: u32,
    /// The project file, and the revision of it the job renders.
    pub project: PathBuf,
    pub rev: u64,
    /// The process that renders.
    pub pid: u32,
    /// UTC, `YYYY-MM-DDTHH:MM:SSZ`.
    pub started_at: String,
    pub ended_at: Option<String>,
    /// Why the job failed.
    pub error: Option<String>,
}

/// The job folder of one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Jobs {
    dir: PathBuf,
}

/// Why a job could not start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// Another job holds the project's render.
    #[error("job {} is already rendering this project ({}, {:.0}%): one render per project at a time; wait for it or run `tandemcut render cancel {}`", .0.id, .0.state, .0.percent, .0.id)]
    Busy(Box<Job>),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl Jobs {
    /// The jobs of `project_file`: `.film.tandem.jobs/` next to `film.tandem.json`.
    pub fn of(project_file: &Path) -> Jobs {
        let name = project_file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let stem = name.strip_suffix(".json").unwrap_or(&name);
        let folder = match project_file.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        Jobs {
            dir: folder.join(format!(".{stem}.jobs")),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn record(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// The snapshot of the project the job renders.
    pub fn snapshot(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.project.json"))
    }

    fn cancel_file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.cancel"))
    }

    fn lock_file(&self) -> PathBuf {
        self.dir.join("render.lock")
    }

    /// A new job ID: `j` and the start time in milliseconds, in hex, then this process's ID, so
    /// IDs sort by when their jobs started.
    pub fn new_id() -> String {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        format!("j{millis:011x}{:05x}", std::process::id() & 0xf_ffff)
    }

    /// Takes the project's one render for job `id`, refusing while another job holds it.
    /// A lock left by a job that ended or whose process is gone is taken over.
    pub fn lock(&self, id: &str) -> Result<(), StartError> {
        fs::create_dir_all(&self.dir)?;
        for _ in 0..3 {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(self.lock_file())
            {
                Ok(mut file) => {
                    file.write_all(id.as_bytes())?;
                    return Ok(());
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    let holder = fs::read_to_string(self.lock_file()).unwrap_or_default();
                    let holder = holder.trim();
                    if let Ok(job) = self.read(holder)
                        && !job.state.ended()
                    {
                        return Err(StartError::Busy(Box::new(job)));
                    }
                    // Ended, killed, unreadable or half written: no one holds it.
                    let _ = fs::remove_file(self.lock_file());
                }
                Err(e) => return Err(e.into()),
            }
        }
        Err(StartError::Io(std::io::Error::other(format!(
            "cannot take {}: other renders keep starting",
            self.lock_file().display()
        ))))
    }

    /// Lets go of the project's render, if job `id` holds it.
    pub fn unlock(&self, id: &str) {
        if fs::read_to_string(self.lock_file()).is_ok_and(|holder| holder.trim() == id) {
            let _ = fs::remove_file(self.lock_file());
        }
    }

    /// Writes a job's record whole: to a temporary file, then renamed onto the record.
    pub fn write(&self, job: &Job) -> std::io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let part = self
            .dir
            .join(format!(".{}.json.part-{}", job.id, std::process::id()));
        let mut text = serde_json::to_string_pretty(job).map_err(std::io::Error::other)?;
        text.push('\n');
        fs::write(&part, text)?;
        fs::rename(&part, self.record(&job.id)).inspect_err(|_| {
            let _ = fs::remove_file(&part);
        })
    }

    /// The record of job `id`, as it stands: a job that has not ended but whose process is gone
    /// is reported `failed`, with [`KILLED`].
    pub fn read(&self, id: &str) -> std::io::Result<Job> {
        if id.is_empty() || id.contains(['/', '\\', '.']) {
            return Err(std::io::Error::new(
                ErrorKind::NotFound,
                format!("{id:?} is not a job ID"),
            ));
        }
        let text = fs::read_to_string(self.record(id)).map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                std::io::Error::new(
                    ErrorKind::NotFound,
                    format!("there is no job {id} in {}", self.dir.display()),
                )
            } else {
                e
            }
        })?;
        let mut job: Job = serde_json::from_str(&text)
            .map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e))?;
        if !job.state.ended() && job.pid != std::process::id() && !system::process_alive(job.pid) {
            job.state = State::Failed;
            job.error = Some(KILLED.into());
        }
        Ok(job)
    }

    /// Every job's record, oldest first. Unreadable records are left out.
    pub fn list(&self) -> Vec<Job> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut ids: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let id = name.strip_suffix(".json")?;
                (!id.contains('.') && !id.starts_with('.')).then(|| id.to_owned())
            })
            .collect();
        ids.sort();
        ids.iter().filter_map(|id| self.read(id).ok()).collect()
    }

    /// Asks job `id` to stop. Returns its record as it stands; one that has already ended is
    /// left as it is. One whose process is gone is recorded as cancelled here.
    pub fn cancel(&self, id: &str) -> std::io::Result<Job> {
        let mut job = self.read(id)?;
        if job.state.ended() {
            if job.error.as_deref() == Some(KILLED) {
                job.state = State::Cancelled;
                job.ended_at = Some(tandemcut_core::log::now());
                self.write(&job)?;
                self.unlock(id);
                let _ = fs::remove_file(self.snapshot(id));
            }
            return Ok(job);
        }
        fs::write(self.cancel_file(id), b"")?;
        Ok(job)
    }

    /// Whether someone asked job `id` to stop.
    pub fn cancel_asked(&self, id: &str) -> bool {
        self.cancel_file(id).exists()
    }

    /// Waits up to `limit` for job `id` to end; returns its record as it stands then.
    pub fn wait(&self, id: &str, limit: Duration) -> std::io::Result<Job> {
        let started = Instant::now();
        loop {
            let job = self.read(id)?;
            if job.state.ended() || started.elapsed() >= limit {
                return Ok(job);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Waits up to `limit` for job `id` to leave `queued`.
    pub fn wait_started(&self, id: &str, limit: Duration) -> std::io::Result<Job> {
        let started = Instant::now();
        loop {
            let job = self.read(id)?;
            if job.state != State::Queued || started.elapsed() >= limit {
                return Ok(job);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// A new job's record, `queued`, for this process.
pub fn queued(
    id: &str,
    project_file: &Path,
    project: &Project,
    output: &Path,
    size: (u32, u32),
) -> Job {
    Job {
        id: id.to_owned(),
        state: State::Queued,
        percent: 0.0,
        frame: 0,
        frames: 0,
        fps: 0.0,
        eta_s: None,
        peak_rss_mb: None,
        output: output.to_owned(),
        width: size.0,
        height: size.1,
        project: project_file.to_owned(),
        rev: project.rev,
        pid: std::process::id(),
        started_at: tandemcut_core::log::now(),
        ended_at: None,
        error: None,
    }
}

/// Runs job `job` in this process: renders `project` (asset paths relative to `base`) to the
/// job's output at its size, keeping its record up to date, and stops when the job is
/// cancelled. `each` sees the record every time it is written, and once more at the end.
/// The job must hold the project's render ([`Jobs::lock`]); it lets go of it when it ends.
/// Returns the final record.
pub fn run(
    jobs: &Jobs,
    mut job: Job,
    project: &Project,
    base: &Path,
    mut each: impl FnMut(&Job),
) -> Job {
    job.state = State::Running;
    job.pid = std::process::id();
    let _ = jobs.write(&job);
    each(&job);
    let options = RenderOptions {
        size: Some((job.width, job.height)),
        ..RenderOptions::new(&job.output)
    };
    let stop = AtomicBool::new(false);
    let mut written = Instant::now();
    let result = render_until(project, base, &options, &stop, |p: &Progress| {
        job.frame = p.frame;
        job.frames = p.total;
        job.percent = if p.total == 0 {
            100.0
        } else {
            (p.frame as f64 * 100.0 / p.total as f64 * 10.0).round() / 10.0
        };
        job.fps = (p.fps * 10.0).round() / 10.0;
        job.eta_s = p.eta.map(|e| (e.as_secs_f64() * 10.0).round() / 10.0);
        job.peak_rss_mb = p.memory.map(|m| megabytes(m.peak));
        if jobs.cancel_asked(&job.id) {
            stop.store(true, Ordering::Relaxed);
        }
        if written.elapsed() >= WRITE_EVERY {
            written = Instant::now();
            let _ = jobs.write(&job);
            each(&job);
        }
    });
    match result {
        Ok(rendered) => {
            job.state = State::Done;
            job.frame = rendered.frames;
            job.frames = rendered.frames;
            job.percent = 100.0;
            job.eta_s = Some(0.0);
            if let Some(peak) = rendered.peak_memory {
                job.peak_rss_mb = Some(megabytes(peak));
            }
        }
        Err(e) if stop.load(Ordering::Relaxed) && is_stopped(&e) => {
            job.state = State::Cancelled;
            job.eta_s = None;
        }
        Err(e) => {
            job.state = State::Failed;
            job.eta_s = None;
            job.error = Some(e.to_string());
        }
    }
    job.ended_at = Some(tandemcut_core::log::now());
    let _ = jobs.write(&job);
    let _ = fs::remove_file(jobs.cancel_file(&job.id));
    let _ = fs::remove_file(jobs.snapshot(&job.id));
    jobs.unlock(&job.id);
    each(&job);
    job
}

/// Records job `job` as failed before it rendered anything, and lets go of the render.
pub fn fail(jobs: &Jobs, mut job: Job, error: impl fmt::Display) -> Job {
    job.state = State::Failed;
    job.error = Some(error.to_string());
    job.ended_at = Some(tandemcut_core::log::now());
    let _ = jobs.write(&job);
    let _ = fs::remove_file(jobs.snapshot(&job.id));
    jobs.unlock(&job.id);
    job
}

fn is_stopped(e: &Error) -> bool {
    e.to_string().ends_with(STOPPED)
}

fn megabytes(bytes: u64) -> f64 {
    (bytes as f64 / 1_048_576.0 * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tandemcut-jobs-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn job(id: &str, state: State, pid: u32) -> Job {
        Job {
            id: id.into(),
            state,
            percent: 12.5,
            frame: 1,
            frames: 8,
            fps: 30.0,
            eta_s: Some(1.0),
            peak_rss_mb: None,
            output: "/x/film.mp4".into(),
            width: 640,
            height: 360,
            project: "/x/film.tandem.json".into(),
            rev: 7,
            pid,
            started_at: "2026-12-14T10:00:00Z".into(),
            ended_at: None,
            error: None,
        }
    }

    /// A process ID that runs no process: a child that has exited and been waited for.
    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    #[test]
    fn the_folder_sits_next_to_the_project() {
        assert_eq!(
            Jobs::of(Path::new("/a/film.tandem.json")).dir(),
            Path::new("/a/.film.tandem.jobs")
        );
        assert_eq!(
            Jobs::of(Path::new("film.tandem.json")).dir(),
            Path::new("./.film.tandem.jobs")
        );
    }

    #[test]
    fn ids_sort_by_start() {
        let a = Jobs::new_id();
        std::thread::sleep(Duration::from_millis(3));
        let b = Jobs::new_id();
        assert!(a < b, "{a} {b}");
        assert!(a.starts_with('j') && a.len() == 17 && !a.contains('.'));
    }

    #[test]
    fn a_record_reads_back_and_a_killed_job_reads_as_failed() {
        let dir = temp("records");
        let jobs = Jobs::of(&dir.join("film.tandem.json"));
        let mine = job("j1", State::Running, std::process::id());
        jobs.write(&mine).unwrap();
        assert_eq!(jobs.read("j1").unwrap(), mine);

        jobs.write(&job("j2", State::Running, dead_pid())).unwrap();
        let killed = jobs.read("j2").unwrap();
        assert_eq!(killed.state, State::Failed);
        assert_eq!(killed.error.as_deref(), Some(KILLED));
        // An ended job stays as it was written, whoever wrote it.
        jobs.write(&job("j3", State::Done, dead_pid())).unwrap();
        assert_eq!(jobs.read("j3").unwrap().state, State::Done);

        let ids: Vec<String> = jobs.list().into_iter().map(|j| j.id).collect();
        assert_eq!(ids, ["j1", "j2", "j3"]);
        assert!(jobs.read("nope").is_err());
        assert!(jobs.read("../j1").is_err());
        // No part files are left.
        let names: Vec<String> = fs::read_dir(jobs.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(names.iter().all(|n| !n.contains("part")), "{names:?}");
    }

    #[test]
    fn one_render_per_project_and_a_killed_one_blocks_nothing() {
        let dir = temp("lock");
        let jobs = Jobs::of(&dir.join("film.tandem.json"));
        jobs.write(&job("j1", State::Running, std::process::id()))
            .unwrap();
        jobs.lock("j1").unwrap();
        match jobs.lock("j2") {
            Err(StartError::Busy(holder)) => assert_eq!(holder.id, "j1"),
            other => panic!("{other:?}"),
        }
        // Another job's unlock leaves the lock alone.
        jobs.unlock("j2");
        assert!(jobs.lock("j2").is_err());
        jobs.unlock("j1");
        jobs.lock("j2").unwrap();
        jobs.unlock("j2");

        // The holder was killed: its lock is taken over.
        jobs.write(&job("j3", State::Running, dead_pid())).unwrap();
        jobs.lock("j3").unwrap();
        jobs.lock("j4").unwrap();
        jobs.unlock("j4");
        // The holder ended without letting go.
        jobs.write(&job("j5", State::Done, std::process::id()))
            .unwrap();
        jobs.lock("j5").unwrap();
        jobs.lock("j6").unwrap();
    }

    #[test]
    fn cancel_asks_a_running_job_and_closes_a_killed_one() {
        let dir = temp("cancel");
        let jobs = Jobs::of(&dir.join("film.tandem.json"));
        jobs.write(&job("j1", State::Running, std::process::id()))
            .unwrap();
        assert!(!jobs.cancel_asked("j1"));
        assert_eq!(jobs.cancel("j1").unwrap().state, State::Running);
        assert!(jobs.cancel_asked("j1"));

        jobs.write(&job("j2", State::Running, dead_pid())).unwrap();
        jobs.lock("j2").unwrap();
        let cancelled = jobs.cancel("j2").unwrap();
        assert_eq!(cancelled.state, State::Cancelled);
        assert_eq!(jobs.read("j2").unwrap().state, State::Cancelled);
        assert!(!jobs.cancel_asked("j2"));
        jobs.lock("j3").unwrap();

        jobs.write(&job("j4", State::Done, std::process::id()))
            .unwrap();
        assert_eq!(jobs.cancel("j4").unwrap().state, State::Done);
        assert!(!jobs.cancel_asked("j4"));
    }
}
