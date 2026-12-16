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
//! - `render.lock`: the project's one render. The process that renders holds an OS lock on it
//!   for as long as it runs and writes its job ID into it. The lock goes when the process ends,
//!   however it ends, so a killed render never blocks the next. The file itself stays.
//!
//! A job whose record still says `queued` or `running` while no process holds the lock for it
//! was killed: [`Jobs::read`] reports it `failed` with an error saying so. Liveness comes from
//! the lock alone, never from the `pid` in the record, which is only there to read.
//!
//! Only the newest [`KEEP`] ended jobs are kept; older records go when a render starts.

use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tandemcut_core::Project;
use tandemcut_core::files::{self, LOCK_MAX, RECORD_MAX};
use tandemcut_media::Error;

use crate::render::{Engine, Progress, RenderOptions, STOPPED, render_until};

/// The longest a running job's record goes without being written again.
const WRITE_EVERY: Duration = Duration::from_millis(500);

/// How long a render tries for the project's lock before it is busy: long enough to ride out
/// another process looking at the lock.
const LOCK_WAIT: Duration = Duration::from_millis(500);

/// How many ended jobs are kept.
pub const KEEP: usize = 20;

/// How long `tandemcut render --detach` waits for its job to write its record before it answers
/// `queued`.
pub const START_WAIT: Duration = Duration::from_secs(15);

/// How long a job may go from its snapshot without writing its record before it counts as never
/// started: its process ended first. The CLI's [`START_WAIT`], and 30 s more.
pub const NEVER_STARTED: Duration = Duration::from_secs(45);

/// How old a snapshot or cancel file of a job that never wrote its record must be before
/// [`Jobs`] removes it: no job is still starting after this.
const ORPHAN_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Why a job counts as never started ([`Found::NeverStarted`]), after "job <id>".
pub const NEVER_STARTED_ERROR: &str = "never started: its process ended before it wrote its record";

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
    /// What composes the layers. A record from before engines (#22) rendered on the CPU.
    #[serde(default = "cpu")]
    pub engine: Engine,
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
    /// Damaged sources a finished render went on through, one line each (#106).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// A job looked up by ID, whether or not it has written its record yet.
#[derive(Debug, Clone, PartialEq)]
pub enum Found {
    /// Its record, as [`Jobs::read`] gives it.
    Record(Box<Job>),
    /// Started, with no record yet, for less than [`NEVER_STARTED`]: still starting.
    Starting(String),
    /// Started [`NEVER_STARTED`] ago or more and still without a record: its process ended
    /// before it began. Nothing was rendered.
    NeverStarted(String),
}

/// The job folder of one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Jobs {
    dir: PathBuf,
}

/// Why a job could not start.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    /// Another process holds the project's render: the job it runs, when its record can be
    /// read yet.
    #[error("{}", busy_message(.0.as_deref()))]
    Busy(Option<Box<Job>>),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

fn busy_message(holder: Option<&Job>) -> String {
    match holder {
        Some(job) => format!(
            "job {} is already rendering this project ({}, {:.0}%): one render per project at a time; wait for it or run `tandemcut render cancel {}`",
            job.id, job.state, job.percent, job.id
        ),
        None => "another render of this project is starting: one render per project at a time; see it with `tandemcut render status`".to_owned(),
    }
}

/// The project's one render, held by this process until it is dropped.
#[derive(Debug)]
pub struct Hold {
    _file: File,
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

    /// Takes the project's one render for job `id`, refusing while another process holds it.
    /// It is held until the returned [`Hold`] is dropped or this process ends.
    pub fn lock(&self, id: &str) -> Result<Hold, StartError> {
        fs::create_dir_all(&self.dir)?;
        let mut file = files::open_plain(
            &self.lock_file(),
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false),
        )?;
        let deadline = Instant::now() + LOCK_WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(TryLockError::WouldBlock) => return Err(StartError::Busy(self.holder())),
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
        }
        file.set_len(0)?;
        file.rewind()?;
        file.write_all(id.as_bytes())?;
        self.prune();
        Ok(Hold { _file: file })
    }

    /// The running job that holds the project's render. A render that has just taken the lock
    /// writes its record within moments, so this waits up to a second for it.
    pub fn holder(&self) -> Option<Box<Job>> {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let id = files::read_plain(&self.lock_file(), LOCK_MAX).unwrap_or_default();
            if let Ok(job) = self.read(id.trim())
                && !job.state.ended()
            {
                return Some(Box::new(job));
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Whether a process holds the project's render for job `id`.
    fn holds(&self, id: &str) -> bool {
        let Ok(mut file) =
            files::open_plain(&self.lock_file(), OpenOptions::new().read(true).write(true))
        else {
            return false;
        };
        match file.try_lock() {
            // No one holds it: let go at once.
            Ok(()) => false,
            Err(TryLockError::WouldBlock) => {
                let mut holder = String::new();
                (&mut file)
                    .take(LOCK_MAX)
                    .read_to_string(&mut holder)
                    .is_ok()
                    && holder.trim() == id
            }
            Err(TryLockError::Error(_)) => false,
        }
    }

    /// Removes the records of ended jobs beyond the newest [`KEEP`].
    fn prune(&self) {
        let ended: Vec<Job> = self
            .list()
            .into_iter()
            .filter(|j| j.state.ended())
            .collect();
        for job in ended.iter().rev().skip(KEEP) {
            let _ = fs::remove_file(self.record(&job.id));
            let _ = fs::remove_file(self.cancel_file(&job.id));
            let _ = fs::remove_file(self.snapshot(&job.id));
        }
        // A job whose process never wrote its record leaves its snapshot, and maybe a cancel,
        // behind: after a day no job is still starting.
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name
                .strip_suffix(".project.json")
                .or_else(|| name.strip_suffix(".cancel"))
            else {
                continue;
            };
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > ORPHAN_AGE);
            if old && check_id(id).is_ok() && !self.record(id).exists() {
                let _ = fs::remove_file(entry.path());
            }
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

    /// The record of job `id`, as it stands: a job that has not ended but that no process holds
    /// the render for is reported `failed`, with [`KILLED`].
    pub fn read(&self, id: &str) -> std::io::Result<Job> {
        check_id(id)?;
        // The jobs folder sits next to the project and can come with a cloned one, so a record
        // that is a device, a pipe or a huge file is refused before it is read.
        let text = files::read_plain(&self.record(id), RECORD_MAX).map_err(|e| {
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
        if !job.state.ended() && !self.holds(id) {
            job.state = State::Failed;
            job.error = Some(KILLED.into());
        }
        Ok(job)
    }

    /// Every job's record, oldest first. Unreadable records are left out.
    pub fn list(&self) -> Vec<Job> {
        self.ids()
            .iter()
            .filter_map(|id| self.read(id).ok())
            .collect()
    }

    /// The IDs of every job with a record or a snapshot, oldest first.
    fn ids(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut ids: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let id = name
                    .strip_suffix(".project.json")
                    .or_else(|| name.strip_suffix(".json"))?;
                (!id.contains('.') && !id.starts_with('.')).then(|| id.to_owned())
            })
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// Job `id`: its record, or, while it has none, whether it is still starting. A record
    /// written between the two looks is read, so a job that just began is never missing.
    pub fn find(&self, id: &str) -> std::io::Result<Found> {
        match self.read(id) {
            Err(e) if e.kind() == ErrorKind::NotFound => match self.starting_for(id) {
                Some(waited) if waited >= NEVER_STARTED => Ok(Found::NeverStarted(id.to_owned())),
                Some(_) => Ok(Found::Starting(id.to_owned())),
                None => self.read(id).map(|job| Found::Record(Box::new(job))),
            },
            read => read.map(|job| Found::Record(Box::new(job))),
        }
    }

    /// The newest job, one still starting included; `None` when there is none.
    pub fn newest(&self) -> Option<Found> {
        self.ids().iter().rev().find_map(|id| self.find(id).ok())
    }

    /// Asks job `id` to stop. Returns its record as it stands; one that has already ended is
    /// left as it is. One whose process is gone is recorded as cancelled here.
    ///
    /// A job whose process has not written its record yet, but whose snapshot is there, is
    /// asked all the same, so it ends as cancelled when it starts, never started or not: the
    /// answer is then the `NotFound` error of a job not yet started (#30).
    pub fn cancel(&self, id: &str) -> std::io::Result<Job> {
        let mut job = match self.find(id)? {
            Found::Record(job) => *job,
            Found::Starting(_) | Found::NeverStarted(_) => {
                fs::write(self.cancel_file(id), b"")?;
                return Err(std::io::Error::new(
                    ErrorKind::NotFound,
                    format!("job {id} has not started yet; it is asked to stop when it does"),
                ));
            }
        };
        if job.state.ended() {
            if job.error.as_deref() == Some(KILLED) {
                job.state = State::Cancelled;
                job.ended_at = Some(tandemcut_core::log::now());
                self.write(&job)?;
                let _ = fs::remove_file(self.snapshot(id));
                let _ = fs::remove_file(self.cancel_file(id));
            }
            return Ok(job);
        }
        fs::write(self.cancel_file(id), b"")?;
        Ok(job)
    }

    /// Whether job `id` was started and has not written its record yet: its snapshot is there.
    pub fn starting(&self, id: &str) -> bool {
        self.starting_for(id).is_some()
    }

    /// How long job `id` has been starting, from when its snapshot was written, while it has no
    /// record yet; `None` once it has one, or for no such job. A write time in the future (a
    /// clock set back, or another machine's clock on a shared folder) counts by how far ahead it
    /// is: a little skew still reads as starting, a clock far out reads as never started instead
    /// of queued until that time.
    pub fn starting_for(&self, id: &str) -> Option<Duration> {
        check_id(id).ok()?;
        if self.record(id).exists() {
            return None;
        }
        let written = fs::metadata(self.snapshot(id)).ok()?;
        if !written.is_file() {
            return None;
        }
        Some(
            written
                .modified()
                .ok()
                .map(|t| match t.elapsed() {
                    Ok(age) => age,
                    Err(ahead) => ahead.duration(),
                })
                .unwrap_or_default(),
        )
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
}

/// Refuses what is not a job ID, so no ID makes a path outside the jobs folder.
fn check_id(id: &str) -> std::io::Result<()> {
    if id.is_empty() || id.contains(['/', '\\', '.']) {
        return Err(std::io::Error::new(
            ErrorKind::NotFound,
            format!("{id:?} is not a job ID"),
        ));
    }
    Ok(())
}

fn cpu() -> Engine {
    Engine::Cpu
}

/// A new job's record, `queued`, for this process.
pub fn queued(
    id: &str,
    project_file: &Path,
    project: &Project,
    output: &Path,
    size: (u32, u32),
    engine: Engine,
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
        engine,
        project: project_file.to_owned(),
        rev: project.rev,
        pid: std::process::id(),
        started_at: tandemcut_core::log::now(),
        ended_at: None,
        error: None,
        warnings: Vec::new(),
    }
}

/// Runs job `job` in this process: renders `project` (asset paths relative to `base`) to the
/// job's output at its size, keeping its record up to date, and stops when the job is
/// cancelled. `each` sees the record every time it is written, and once more at the end.
/// `hold` is the project's render, taken for this job ([`Jobs::lock`]); it is let go of when
/// the job ends. Returns the final record.
pub fn run(
    jobs: &Jobs,
    hold: Hold,
    mut job: Job,
    project: &Project,
    base: &Path,
    mut each: impl FnMut(&Job),
) -> Job {
    job.pid = std::process::id();
    // Cancelled before it began (a cancel can come before the record does, #30).
    if jobs.cancel_asked(&job.id) {
        job.state = State::Cancelled;
        job.ended_at = Some(tandemcut_core::log::now());
        let _ = jobs.write(&job);
        let _ = fs::remove_file(jobs.cancel_file(&job.id));
        let _ = fs::remove_file(jobs.snapshot(&job.id));
        drop(hold);
        each(&job);
        return job;
    }
    job.state = State::Running;
    let _ = jobs.write(&job);
    each(&job);
    let options = RenderOptions {
        size: Some((job.width, job.height)),
        engine: Some(job.engine),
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
            job.warnings = rendered.warnings;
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
    drop(hold);
    each(&job);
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
    use std::sync::{Arc, Barrier};

    use super::*;

    /// A fresh folder, removed when the test ends.
    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp(name: &str) -> Temp {
        let dir =
            std::env::temp_dir().join(format!("tandemcut-jobs-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    fn job(id: &str, state: State) -> Job {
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
            engine: Engine::Cpu,
            project: "/x/film.tandem.json".into(),
            rev: 7,
            pid: std::process::id(),
            started_at: "2026-12-14T10:00:00Z".into(),
            ended_at: None,
            error: None,
            warnings: Vec::new(),
        }
    }

    #[test]
    fn a_record_names_its_engine_and_one_from_before_engines_rendered_on_the_cpu() {
        let job = Job {
            engine: Engine::Gpu,
            ..job("j1", State::Running)
        };
        let mut value = serde_json::to_value(&job).unwrap();
        assert_eq!(value["engine"], "gpu");
        value.as_object_mut().unwrap().remove("engine");
        let old: Job = serde_json::from_value(value).unwrap();
        assert_eq!(old.engine, Engine::Cpu);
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

    /// A record that is a link to a device, a pipe, a folder or a huge file is refused at once:
    /// reading `/dev/zero` would never end and a pipe would wait forever (#166 review).
    #[cfg(unix)]
    #[test]
    fn a_record_that_is_not_a_small_file_is_refused_without_reading_it() {
        let t = temp("not-files");
        let jobs = Jobs::of(&t.0.join("film.tandem.json"));
        jobs.write(&job("jgood", State::Done)).unwrap();
        let dir = jobs.dir().to_path_buf();
        std::os::unix::fs::symlink("/dev/zero", dir.join("jzero.json")).unwrap();
        fs::create_dir(dir.join("jdir.json")).unwrap();
        let big = File::create(dir.join("jbig.json")).unwrap();
        big.set_len(RECORD_MAX + 1).unwrap();
        let fifo = std::process::Command::new("mkfifo")
            .arg(dir.join("jfifo.json"))
            .status()
            .is_ok_and(|s| s.success());
        for id in ["jzero", "jdir", "jbig"]
            .into_iter()
            .chain(fifo.then_some("jfifo"))
        {
            let error = jobs.read(id).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData, "{id}");
        }
        let ids: Vec<String> = jobs.list().into_iter().map(|j| j.id).collect();
        assert_eq!(ids, ["jgood"]);
        assert_eq!(jobs.read("jnone").unwrap_err().kind(), ErrorKind::NotFound);
    }

    /// A `render.lock` that is a link is never opened: taking the lock truncates the file and
    /// writes the job's ID into it, which would land in whatever the link points to (#167).
    #[cfg(unix)]
    #[test]
    fn a_lock_that_is_a_link_is_refused_and_its_target_left_alone() {
        let t = temp("lock-link");
        let jobs = Jobs::of(&t.0.join("film.tandem.json"));
        fs::create_dir_all(jobs.dir()).unwrap();
        let target = t.0.join("someone-elses.txt");
        fs::write(&target, "keep me\n").unwrap();
        std::os::unix::fs::symlink(&target, jobs.lock_file()).unwrap();
        let Err(StartError::Io(error)) = jobs.lock("j1") else {
            panic!("the lock was taken through a link");
        };
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert!(!jobs.holds("j1"));
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep me\n");
    }

    /// A running job is alive while a process holds the render for it, whatever `pid` its
    /// record names.
    #[test]
    fn a_job_no_process_holds_reads_as_failed() {
        let t = temp("records");
        let jobs = Jobs::of(&t.0.join("film.tandem.json"));
        let hold = jobs.lock("j1").unwrap();
        let mine = job("j1", State::Running);
        jobs.write(&mine).unwrap();
        assert_eq!(jobs.read("j1").unwrap(), mine);

        // Not the holder: its pid is alive (this process), but it holds nothing.
        jobs.write(&job("j2", State::Running)).unwrap();
        let killed = jobs.read("j2").unwrap();
        assert_eq!(killed.state, State::Failed);
        assert_eq!(killed.error.as_deref(), Some(KILLED));

        drop(hold);
        assert_eq!(jobs.read("j1").unwrap().state, State::Failed);
        // An ended job stays as it was written.
        jobs.write(&job("j3", State::Done)).unwrap();
        assert_eq!(jobs.read("j3").unwrap().state, State::Done);

        let ids: Vec<String> = jobs.list().into_iter().map(|j| j.id).collect();
        assert_eq!(ids, ["j1", "j2", "j3"]);
        assert!(jobs.read("nope").is_err());
        assert!(jobs.read("../j1").is_err());
        let names: Vec<String> = fs::read_dir(jobs.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(names.iter().all(|n| !n.contains("part")), "{names:?}");
    }

    #[test]
    fn one_render_per_project() {
        let t = temp("lock");
        let jobs = Jobs::of(&t.0.join("film.tandem.json"));
        let hold = jobs.lock("j1").unwrap();
        // Before its record is written the holder is not named, but it is still busy.
        assert!(matches!(jobs.lock("j2"), Err(StartError::Busy(None))));
        jobs.write(&job("j1", State::Running)).unwrap();
        match jobs.lock("j2") {
            Err(StartError::Busy(Some(holder))) => assert_eq!(holder.id, "j1"),
            other => panic!("{other:?}"),
        }
        let message = StartError::Busy(None).to_string();
        assert!(message.contains("one render per project"), "{message}");
        drop(hold);
        // A lock file nobody holds is free, whatever it says.
        assert_eq!(
            fs::read_to_string(jobs.dir().join("render.lock")).unwrap(),
            "j1"
        );
        let hold = jobs.lock("j2").unwrap();
        assert_eq!(
            fs::read_to_string(jobs.dir().join("render.lock")).unwrap(),
            "j2"
        );
        drop(hold);
    }

    /// Renders that start together: exactly one gets the project.
    #[test]
    fn of_renders_started_together_one_runs() {
        let t = temp("race");
        let jobs = Jobs::of(&t.0.join("film.tandem.json"));
        let n = 8;
        let barrier = Arc::new(Barrier::new(n));
        let threads: Vec<_> = (0..n)
            .map(|i| {
                let (jobs, barrier) = (jobs.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    let id = format!("j{i}");
                    let hold = jobs.lock(&id).ok()?;
                    jobs.write(&job(&id, State::Running)).unwrap();
                    std::thread::sleep(LOCK_WAIT * 3);
                    drop(hold);
                    Some(id)
                })
            })
            .collect();
        let won: Vec<String> = threads
            .into_iter()
            .filter_map(|t| t.join().unwrap())
            .collect();
        assert_eq!(won.len(), 1, "{won:?}");
    }

    #[test]
    fn cancel_asks_a_running_job_and_closes_a_killed_one() {
        let t = temp("cancel");
        let jobs = Jobs::of(&t.0.join("film.tandem.json"));
        let hold = jobs.lock("j1").unwrap();
        jobs.write(&job("j1", State::Running)).unwrap();
        assert!(!jobs.cancel_asked("j1"));
        assert_eq!(jobs.cancel("j1").unwrap().state, State::Running);
        assert!(jobs.cancel_asked("j1"));

        // The process went without ending the job: cancel closes it, and leaves no flag.
        drop(hold);
        let cancelled = jobs.cancel("j1").unwrap();
        assert_eq!(cancelled.state, State::Cancelled);
        assert_eq!(jobs.read("j1").unwrap().state, State::Cancelled);
        assert!(!jobs.cancel_asked("j1"));

        jobs.write(&job("j4", State::Done)).unwrap();
        assert_eq!(jobs.cancel("j4").unwrap().state, State::Done);
        assert!(!jobs.cancel_asked("j4"));
    }

    #[test]
    fn files_of_jobs_that_never_started_go_after_a_day() {
        let t = temp("orphans");
        let jobs = Jobs::of(&t.0.join("film.tandem.json"));
        fs::create_dir_all(jobs.dir()).unwrap();
        let day_ago = SystemTime::now() - ORPHAN_AGE - Duration::from_secs(60);
        for id in ["j1", "j2"] {
            fs::write(jobs.snapshot(id), "{}").unwrap();
            fs::write(jobs.cancel_file(id), b"").unwrap();
        }
        for file in [jobs.snapshot("j1"), jobs.cancel_file("j1")] {
            File::options()
                .write(true)
                .open(file)
                .unwrap()
                .set_modified(day_ago)
                .unwrap();
        }
        assert!(jobs.starting_for("j1").unwrap() > ORPHAN_AGE);
        assert!(jobs.starting_for("j2").unwrap() < Duration::from_secs(60));
        drop(jobs.lock("j3").unwrap());
        assert!(!jobs.snapshot("j1").exists());
        assert!(!jobs.cancel_asked("j1"));
        // One that may still be starting stays.
        assert!(jobs.starting("j2"));
        assert!(jobs.cancel_asked("j2"));
    }

    #[test]
    fn a_job_cancelled_before_its_record_ends_cancelled_when_it_starts() {
        let t = temp("cancel-early");
        let jobs = Jobs::of(&t.0.join("film.tandem.json"));
        fs::create_dir_all(jobs.dir()).unwrap();
        // Nothing to ask for a job that was never started, nor for what is not an ID.
        assert!(jobs.cancel("j9").is_err());
        assert!(!jobs.cancel_asked("j9"));
        assert!(jobs.cancel("../j9").is_err());

        fs::write(jobs.snapshot("j9"), "{}").unwrap();
        assert!(jobs.starting("j9"));
        let e = jobs.cancel("j9").unwrap_err();
        assert_eq!(e.kind(), ErrorKind::NotFound);
        assert!(e.to_string().contains("not started yet"), "{e}");
        assert!(jobs.cancel_asked("j9"));

        let hold = jobs.lock("j9").unwrap();
        let project = Project::new(tandemcut_core::Preset::Horizontal, 30.0);
        let queued = queued(
            "j9",
            &t.0.join("film.tandem.json"),
            &project,
            &t.0.join("film.mp4"),
            (64, 36),
            Engine::Cpu,
        );
        let mut seen = Vec::new();
        let ended = run(&jobs, hold, queued, &project, &t.0, |j| seen.push(j.state));
        assert_eq!(ended.state, State::Cancelled);
        assert_eq!(seen, [State::Cancelled]);
        assert_eq!(jobs.read("j9").unwrap().state, State::Cancelled);
        assert!(!jobs.cancel_asked("j9"));
        assert!(!jobs.snapshot("j9").exists());
        assert!(!t.0.join("film.mp4").exists());
    }

    /// Sets when `file` was last written to `ago` before now.
    fn written_ago(file: &Path, ago: Duration) {
        File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(SystemTime::now() - ago)
            .unwrap();
    }

    #[test]
    fn a_snapshot_written_in_the_future_counts_by_how_far_ahead_it_is() {
        let t = temp("future");
        let jobs = Jobs::of(&t.0.join("film.tandem.json"));
        fs::create_dir_all(jobs.dir()).unwrap();
        for (id, ahead) in [("j1", Duration::from_secs(2)), ("j2", NEVER_STARTED * 10)] {
            fs::write(jobs.snapshot(id), "{}").unwrap();
            File::options()
                .write(true)
                .open(jobs.snapshot(id))
                .unwrap()
                .set_modified(SystemTime::now() + ahead)
                .unwrap();
        }
        // A little skew still reads as starting; a clock far out, as never started, not as
        // queued until that time.
        assert_eq!(jobs.find("j1").unwrap(), Found::Starting("j1".to_owned()));
        assert_eq!(
            jobs.find("j2").unwrap(),
            Found::NeverStarted("j2".to_owned())
        );
    }

    #[test]
    fn a_job_without_a_record_is_starting_until_the_cutoff() {
        let t = temp("find");
        let jobs = Jobs::of(&t.0.join("film.tandem.json"));
        assert!(jobs.newest().is_none());
        jobs.write(&job("j1", State::Done)).unwrap();
        assert_eq!(
            jobs.find("j1").unwrap(),
            Found::Record(Box::new(job("j1", State::Done)))
        );
        assert_eq!(jobs.find("j9").unwrap_err().kind(), ErrorKind::NotFound);
        assert!(jobs.find("../j1").is_err());

        // A newer job still starting is the newest, though `list` has only records.
        fs::write(jobs.snapshot("j2"), "{}").unwrap();
        assert_eq!(jobs.find("j2").unwrap(), Found::Starting("j2".into()));
        assert_eq!(jobs.newest(), Some(Found::Starting("j2".into())));
        assert_eq!(jobs.list().len(), 1);

        written_ago(&jobs.snapshot("j2"), NEVER_STARTED - Duration::from_secs(2));
        assert_eq!(jobs.find("j2").unwrap(), Found::Starting("j2".into()));
        written_ago(&jobs.snapshot("j2"), NEVER_STARTED + Duration::from_secs(1));
        assert_eq!(jobs.find("j2").unwrap(), Found::NeverStarted("j2".into()));
        assert_eq!(jobs.newest(), Some(Found::NeverStarted("j2".into())));
        // It is asked to stop all the same, should it start after all.
        assert_eq!(jobs.cancel("j2").unwrap_err().kind(), ErrorKind::NotFound);
        assert!(jobs.cancel_asked("j2"));

        // A running job keeps its snapshot: its record is what counts.
        jobs.write(&job("j3", State::Done)).unwrap();
        fs::write(jobs.snapshot("j3"), "{}").unwrap();
        assert_eq!(
            jobs.newest(),
            Some(Found::Record(Box::new(job("j3", State::Done))))
        );
    }

    /// A job that writes its record while it is looked up is found, never missing (#135).
    #[test]
    fn a_job_that_begins_while_it_is_looked_up_is_found() {
        let t = temp("find-race");
        let jobs = Jobs::of(&t.0.join("film.tandem.json"));
        fs::create_dir_all(jobs.dir()).unwrap();
        for i in 0..200 {
            let id = format!("j{i:03}");
            fs::write(jobs.snapshot(&id), "{}").unwrap();
            let writer = {
                let (jobs, id) = (jobs.clone(), id.clone());
                std::thread::spawn(move || {
                    jobs.write(&job(&id, State::Done)).unwrap();
                    let _ = fs::remove_file(jobs.snapshot(&id));
                })
            };
            loop {
                match jobs.find(&id) {
                    Ok(Found::Record(_)) => break,
                    Ok(Found::Starting(_)) => {}
                    other => panic!("{id}: {other:?}"),
                }
            }
            writer.join().unwrap();
        }
    }

    #[test]
    fn only_the_newest_ended_jobs_are_kept() {
        let t = temp("prune");
        let jobs = Jobs::of(&t.0.join("film.tandem.json"));
        for i in 0..KEEP + 5 {
            jobs.write(&job(&format!("j{i:03}"), State::Done)).unwrap();
        }
        drop(jobs.lock("j999").unwrap());
        let ids: Vec<String> = jobs.list().into_iter().map(|j| j.id).collect();
        assert_eq!(ids.len(), KEEP);
        assert_eq!(ids[0], "j005");
    }
}
