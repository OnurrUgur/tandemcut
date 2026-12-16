//! `tandemcut render`, `render status` and `render cancel` (#19): a render as a job that other
//! shells, the MCP server and the app can follow and cancel through files next to the project
//! ([`tandemcut_render::jobs`]).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;
use tandemcut_core::Project;
use tandemcut_core::time::format_time;
use tandemcut_render::Engine;
use tandemcut_render::jobs::{self, Found, Hold, Job, Jobs, START_WAIT, StartError, State};

use crate::edit::{EXIT_CONFLICT, Failure, print_json};

/// A render that failed: its job's `error` says why.
pub const EXIT_RENDER_FAILED: u8 = 5;
/// A render that was cancelled.
pub const EXIT_CANCELLED: u8 = 6;

/// How long `render cancel` waits for the job to stop.
const CANCEL_WAIT: Duration = Duration::from_secs(15);
/// How often a foreground render prints its progress as text.
const TEXT_EVERY: Duration = Duration::from_secs(1);

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct RenderArgs {
    #[command(subcommand)]
    pub cmd: Option<RenderCmd>,
    #[command(flatten)]
    pub start: StartArgs,
}

#[derive(Debug, Args)]
pub struct StartArgs {
    /// The MP4 file to write; an existing one is replaced only when the render succeeds.
    /// Default: <name>.mp4 next to the project file.
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,
    /// Picture size: 1080p or 720p sets the shorter side and keeps the project's shape.
    /// Default: the project's own size.
    #[arg(long, value_enum)]
    pub preset: Option<SizePreset>,
    /// What composes the layers: gpu (Metal, Vulkan or DirectX 12) or cpu (the reference).
    /// Default: gpu when this computer has a GPU, else cpu.
    #[arg(long, value_enum)]
    pub engine: Option<EngineArg>,
    /// Start the render in the background, print its job ID and return. The render goes on
    /// when the terminal closes.
    #[arg(long)]
    pub detach: bool,
    /// Print the job's record as JSON: one line each time it changes, at most twice a second.
    #[arg(long)]
    pub json: bool,
    /// The project file. Default: the only *.tandem.json in the current folder.
    #[arg(long, value_name = "FILE")]
    pub project: Option<PathBuf>,
    /// Run job ID from its snapshot: the background process that --detach starts.
    #[arg(long, hide = true, value_name = "ID")]
    pub job: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum RenderCmd {
    /// Show where a render job is: state, percent, speed, time left, peak memory and output.
    #[command(
        after_help = "Examples:\n  tandemcut render status\n  tandemcut render status j19c1f2a3b4c00042 --json\n\nWithout an ID it shows the newest job. Exits with 0 whatever the job's state; 1 when there is no such job."
    )]
    Status {
        /// The job ID that `render --detach` printed. Default: the newest job.
        #[arg(value_name = "JOB")]
        id: Option<String>,
        /// Print the job's record as JSON.
        #[arg(long)]
        json: bool,
        /// The project file. Default: the only *.tandem.json in the current folder.
        #[arg(long, value_name = "FILE")]
        project: Option<PathBuf>,
    },
    /// Stop a render job. Nothing is written to its output; a file already there stays as it
    /// was.
    #[command(
        after_help = "Example:\n  tandemcut render cancel j19c1f2a3b4c00042\n\nWaits up to 15 seconds for the job to stop. Exits with 1 when the job had already ended or never started."
    )]
    Cancel {
        /// The job ID that `render --detach` printed.
        #[arg(value_name = "JOB")]
        id: String,
        /// Print the job's record as JSON.
        #[arg(long)]
        json: bool,
        /// The project file. Default: the only *.tandem.json in the current folder.
        #[arg(long, value_name = "FILE")]
        project: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EngineArg {
    Gpu,
    Cpu,
}

impl From<EngineArg> for Engine {
    fn from(engine: EngineArg) -> Engine {
        match engine {
            EngineArg::Gpu => Engine::Gpu,
            EngineArg::Cpu => Engine::Cpu,
        }
    }
}

/// The engine asked for, or the one this process renders on for `project` at `size`, with a note
/// when that is the CPU: for want of a GPU, a frame or picture too large for it, or a device that
/// does not start. Starts the GPU's device, so it is for the process that renders.
fn engine(
    asked: Option<EngineArg>,
    project: &Project,
    path: &Path,
    size: Option<(u32, u32)>,
    json: bool,
) -> Engine {
    if let Some(asked) = asked {
        return asked.into();
    }
    let (engine, note) = tandemcut_render::engine_here(project, folder(path), size);
    if let Some(note) = note
        && !json
    {
        eprintln!("note: {note}");
    }
    engine
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SizePreset {
    #[value(name = "1080p")]
    P1080,
    #[value(name = "720p")]
    P720,
}

pub fn render(args: RenderArgs, find: impl Fn() -> Result<PathBuf>) -> ExitCode {
    match args.cmd {
        Some(RenderCmd::Status { id, json, project }) => {
            report(status(id, project, find, json), json)
        }
        Some(RenderCmd::Cancel { id, json, project }) => {
            report(cancel(&id, project, find, json), json)
        }
        None => {
            let json = args.start.json;
            report(start(args.start, find), json)
        }
    }
}

fn report(result: Result<ExitCode>, json: bool) -> ExitCode {
    result.unwrap_or_else(|e| match e.downcast::<StartError>() {
        Ok(busy @ StartError::Busy(_)) => {
            let message = busy.to_string();
            if json {
                print_json(
                    &json!({"ok": false, "error": {"code": "RENDER_BUSY", "message": message}}),
                );
            } else {
                eprintln!("error: {message}");
            }
            ExitCode::from(EXIT_CONFLICT)
        }
        Ok(e) => Failure::input(e.into()).report(json),
        Err(e) => Failure::input(e).report(json),
    })
}

/// The project file, as an absolute path.
fn project_file(given: Option<PathBuf>, find: impl Fn() -> Result<PathBuf>) -> Result<PathBuf> {
    let path = given.map_or_else(find, Ok)?;
    let here = std::env::current_dir().context("cannot read the current folder")?;
    Ok(here.join(path))
}

fn read_project(path: &Path) -> Result<Project> {
    tandemcut_core::read_file(path).map_err(|e| match e {
        tandemcut_core::LoadError::Io { source, .. } => {
            anyhow::Error::new(source).context(format!("cannot read {}", path.display()))
        }
        e => anyhow::anyhow!("{}", e.to_issue()),
    })
}

fn folder(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new("/"))
}

/// The picture size for `preset`: its shorter side 1080 or 720, the other in the project's
/// proportion, both even. The project's own size without one.
fn size(project: &Project, preset: Option<SizePreset>) -> (u32, u32) {
    let (w, h) = (
        project.settings.width.max(2),
        project.settings.height.max(2),
    );
    let Some(preset) = preset else {
        return (w, h);
    };
    let short = match preset {
        SizePreset::P1080 => 1080.0,
        SizePreset::P720 => 720.0,
    };
    let scale = short / f64::from(w.min(h));
    let even = |side: u32| ((f64::from(side) * scale / 2.0).round() as u32 * 2).max(2);
    (even(w), even(h))
}

fn start(args: StartArgs, find: impl Fn() -> Result<PathBuf>) -> Result<ExitCode> {
    let path = project_file(args.project, find)?;
    let jobs = Jobs::of(&path);
    let here = std::env::current_dir().context("cannot read the current folder")?;
    let output = match args.output {
        Some(output) => here.join(output),
        None => {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let stem = name.strip_suffix(".tandem.json").unwrap_or(&name);
            folder(&path).join(format!("{stem}.mp4"))
        }
    };
    let mp4 = output
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
    if !mp4 {
        bail!(
            "{} does not end in .mp4: the render is written as an MP4",
            output.display()
        );
    }
    if let Some(id) = args.job {
        // The engine the user asked for, if any; otherwise this process chooses it.
        let asked = args.engine.map(Engine::from);
        return Ok(work(&jobs, &id, &path, &output, args.preset, asked));
    }
    let project = read_project(&path)?;
    let id = Jobs::new_id();
    if args.detach {
        // The process that renders chooses the engine, where the device starts.
        return detach(
            &jobs,
            &id,
            &project,
            &path,
            &output,
            args.preset,
            args.engine.map(Engine::from),
            args.json,
        );
    }
    let engine = engine(
        args.engine,
        &project,
        &path,
        Some(size(&project, args.preset)),
        args.json,
    );
    let hold = jobs.lock(&id)?;
    let job = jobs::queued(
        &id,
        &path,
        &project,
        &output,
        size(&project, args.preset),
        engine,
    );
    Ok(foreground(&jobs, hold, job, &project, &path, args.json))
}

/// Renders in this process, printing progress: as text on stderr about once a second, or as
/// one JSON record per line on stdout.
fn foreground(
    jobs: &Jobs,
    hold: Hold,
    job: Job,
    project: &Project,
    path: &Path,
    json: bool,
) -> ExitCode {
    let started = Instant::now();
    let mut printed: Option<Instant> = None;
    let job = jobs::run(jobs, hold, job, project, folder(path), |job| {
        if json {
            println!("{}", serde_json::to_string(job).unwrap_or_default());
            let _ = std::io::stdout().flush();
        } else if !job.state.ended()
            && job.frames > 0
            && printed.is_none_or(|p| p.elapsed() >= TEXT_EVERY)
        {
            printed = Some(Instant::now());
            eprintln!("{}", progress_line(job));
        }
    });
    if !json {
        for warning in &job.warnings {
            eprintln!("warning: {warning}");
        }
        match job.state {
            State::Done => println!(
                "Wrote {}: {} frames, {}x{} on the {}, in {:.1} s. Job {}.",
                job.output.display(),
                job.frames,
                job.width,
                job.height,
                job.engine.to_string().to_uppercase(),
                started.elapsed().as_secs_f64(),
                job.id
            ),
            _ => eprintln!("error: {}", describe(&job)),
        }
    }
    exit(&job)
}

/// Starts this command again in the background on job `id`, from a snapshot of `project`,
/// waits for it to start rendering, and prints the job. The background process takes the
/// project's render, so a busy project still exits 3 here.
#[allow(clippy::too_many_arguments)]
fn detach(
    jobs: &Jobs,
    id: &str,
    project: &Project,
    path: &Path,
    output: &Path,
    preset: Option<SizePreset>,
    asked: Option<Engine>,
    json: bool,
) -> Result<ExitCode> {
    let snapshot = jobs.snapshot(id);
    std::fs::create_dir_all(jobs.dir())
        .and_then(|()| std::fs::write(&snapshot, tandemcut_core::to_canonical_string(project)))
        .with_context(|| format!("cannot write {}", snapshot.display()))?;
    let exe = std::env::current_exe().context("cannot find the tandemcut program")?;
    let mut command = Command::new(exe);
    command
        .args(child_args(id, path, output, preset, asked))
        .current_dir(folder(path))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // A process group of its own: the terminal's hangup on close goes to the shell's groups,
    // not this one, and Ctrl-C in the terminal does not reach it either.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let child = command.spawn().map_err(|e| {
        let _ = std::fs::remove_file(&snapshot);
        anyhow::Error::new(e).context("cannot start the render process")
    })?;
    let Some(job) = started(jobs, id, child)? else {
        if json {
            // The record the job will write once it starts, so a caller learns its ID (#30).
            // With no engine asked for, the one the adapter points to: the job's process
            // records the one it renders on.
            let size = size(project, preset);
            let engine = asked.unwrap_or_else(|| {
                tandemcut_render::default_engine(project, folder(path), Some(size)).0
            });
            let queued = jobs::queued(id, path, project, output, size, engine);
            print_json(&serde_json::to_value(&queued)?);
        } else {
            println!(
                "Started job {id}; it has not begun rendering yet.\nFollow it: tandemcut render status {id}"
            );
        }
        return Ok(ExitCode::SUCCESS);
    };
    if json {
        print_json(&serde_json::to_value(&job)?);
    } else if job.state == State::Failed {
        eprintln!("error: {}", describe(&job));
    } else {
        println!(
            "Started job {id}: rendering rev {} to {} ({}x{}).\nFollow it: tandemcut render status {id}\nStop it:   tandemcut render cancel {id}",
            job.rev,
            job.output.display(),
            job.width,
            job.height
        );
    }
    Ok(exit(&job))
}

/// The arguments of the background process of job `id`: `--engine` only when the user asked for
/// one, so that otherwise the process that renders chooses it ([`work`]).
fn child_args(
    id: &str,
    path: &Path,
    output: &Path,
    preset: Option<SizePreset>,
    asked: Option<Engine>,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec![
        "render".into(),
        "--job".into(),
        id.into(),
        "--project".into(),
        path.into(),
        "--output".into(),
        output.into(),
    ];
    if let Some(engine) = asked {
        args.extend(["--engine".into(), engine.to_string().into()]);
    }
    if let Some(preset) = preset {
        args.extend([
            "--preset".into(),
            match preset {
                SizePreset::P1080 => "1080p",
                SizePreset::P720 => "720p",
            }
            .into(),
        ]);
    }
    args
}

/// Waits for the background process of job `id` to write its record, which it does once it
/// holds the project's render. `None` if it is still starting after [`START_WAIT`]. The
/// process is never waited for past that: it outlives this one.
fn started(jobs: &Jobs, id: &str, mut child: Child) -> Result<Option<Job>> {
    let deadline = Instant::now() + START_WAIT;
    loop {
        if let Ok(job) = jobs.read(id) {
            return Ok(Some(job));
        }
        if let Some(status) = child.try_wait()? {
            // It ended without writing a record: busy, or it could not start.
            if let Ok(job) = jobs.read(id) {
                return Ok(Some(job));
            }
            let _ = std::fs::remove_file(jobs.snapshot(id));
            if status.code() == Some(i32::from(EXIT_CONFLICT)) {
                return Err(StartError::Busy(jobs.holder()).into());
            }
            bail!("the background render stopped before it started ({status})");
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The background process of a detached job: takes the project's render and renders the
/// snapshot taken when the job was started. Exits 3 when the project is busy.
fn work(
    jobs: &Jobs,
    id: &str,
    path: &Path,
    output: &Path,
    preset: Option<SizePreset>,
    asked: Option<Engine>,
) -> ExitCode {
    let snapshot = jobs.snapshot(id);
    let hold = match jobs.lock(id) {
        Ok(hold) => hold,
        Err(e) => {
            let _ = std::fs::remove_file(&snapshot);
            return ExitCode::from(match e {
                StartError::Busy(_) => EXIT_CONFLICT,
                StartError::Io(_) => EXIT_RENDER_FAILED,
            });
        }
    };
    let Ok(project) = read_project(&snapshot) else {
        let _ = std::fs::remove_file(&snapshot);
        return ExitCode::from(EXIT_RENDER_FAILED);
    };
    let size = size(&project, preset);
    // Chosen here, where the render runs: no one reads this process's stderr, so a note on why
    // it is the CPU goes into the job's warnings.
    let (engine, note) = match asked {
        Some(engine) => (engine, None),
        None => tandemcut_render::engine_here(&project, folder(path), Some(size)),
    };
    let mut job = jobs::queued(id, path, &project, output, size, engine);
    job.warnings.extend(note);
    let job = jobs::run(jobs, hold, job, &project, folder(path), |_| {});
    exit(&job)
}

fn status(
    id: Option<String>,
    project: Option<PathBuf>,
    find: impl Fn() -> Result<PathBuf>,
    json: bool,
) -> Result<ExitCode> {
    let path = project_file(project, find)?;
    let jobs = Jobs::of(&path);
    // A job started with --detach can still be starting.
    let found = match id {
        Some(id) => jobs.find(&id)?,
        None => match jobs.newest() {
            Some(found) => found,
            None => bail!("{} has no render jobs yet", path.display()),
        },
    };
    let job = match found {
        Found::Record(job) => *job,
        Found::Starting(id) => {
            if json {
                print_json(&json!({"id": id, "state": State::Queued}));
            } else {
                println!(
                    "Job {id}: queued; it has not begun rendering yet. Ask again in a few seconds."
                );
            }
            return Ok(ExitCode::SUCCESS);
        }
        Found::NeverStarted(id) => {
            if json {
                print_json(
                    &json!({"id": id, "state": State::Failed, "error": jobs::NEVER_STARTED_ERROR}),
                );
            } else {
                println!(
                    "Job {id}: failed: {}. Nothing was rendered.",
                    jobs::NEVER_STARTED_ERROR
                );
            }
            return Ok(ExitCode::SUCCESS);
        }
    };
    if json {
        print_json(&serde_json::to_value(&job)?);
    } else {
        for warning in &job.warnings {
            eprintln!("warning: {warning}");
        }
        println!("{}", describe(&job));
        println!(
            "Rev {} at {}x{} on the {}, started {}{}.",
            job.rev,
            job.width,
            job.height,
            job.engine.to_string().to_uppercase(),
            job.started_at,
            job.ended_at
                .as_ref()
                .map(|t| format!(", ended {t}"))
                .unwrap_or_default()
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn cancel(
    id: &str,
    project: Option<PathBuf>,
    find: impl Fn() -> Result<PathBuf>,
    json: bool,
) -> Result<ExitCode> {
    let path = project_file(project, find)?;
    let jobs = Jobs::of(&path);
    let before = match jobs.find(id)? {
        Found::Record(job) => *job,
        // Asked to stop as it starts, so it renders nothing; one that never started is asked
        // too, in case it starts after all.
        found => match jobs.cancel(id) {
            // It wrote its record in the meantime: cancel it as a job that has one.
            Ok(job) => job,
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            Err(_) => {
                if let Found::NeverStarted(_) = found {
                    bail!(
                        "job {id} {}; there is nothing to cancel",
                        jobs::NEVER_STARTED_ERROR
                    );
                }
                if json {
                    print_json(&json!({"id": id, "state": State::Queued}));
                } else {
                    println!(
                        "Asked job {id} to stop: it has not begun rendering yet, and it stops as it starts, without rendering.\nCheck: tandemcut render status {id}"
                    );
                }
                return Ok(ExitCode::SUCCESS);
            }
        },
    };
    if before.state.ended() && before.error.as_deref() != Some(jobs::KILLED) {
        bail!(
            "job {id} has already ended ({}); there is nothing to cancel",
            before.state
        );
    }
    jobs.cancel(id)?;
    let job = jobs.wait(id, CANCEL_WAIT)?;
    if !job.state.ended() {
        bail!(
            "asked job {id} to stop, but it is still rendering after {} s ({:.1}%); check with `tandemcut render status {id}`",
            CANCEL_WAIT.as_secs(),
            job.percent
        );
    }
    if json {
        print_json(&serde_json::to_value(&job)?);
    } else {
        println!("{}", describe(&job));
    }
    Ok(ExitCode::SUCCESS)
}

/// One line on where `job` is.
fn describe(job: &Job) -> String {
    let id = &job.id;
    let output = job.output.display();
    match job.state {
        State::Queued => format!("Job {id}: queued, rendering to {output}."),
        State::Running => format!("Job {id}: {}", progress_line(job)),
        State::Done => format!(
            "Job {id}: done. Wrote {output}: {} frames{}.",
            job.frames,
            peak(job)
        ),
        State::Failed => format!(
            "Job {id}: failed: {}. Nothing was written to {output}.",
            job.error.as_deref().unwrap_or("no reason recorded")
        ),
        State::Cancelled => format!(
            "Job {id}: cancelled at {:.1}%. Nothing was written to {output}.",
            job.percent
        ),
    }
}

fn progress_line(job: &Job) -> String {
    let left = job
        .eta_s
        .map(|s| format!(", {} left", format_time(s.ceil())))
        .unwrap_or_default();
    format!(
        "rendering {}: {:.1}% ({} of {} frames), {:.1} fps{left}{}.",
        job.output.display(),
        job.percent,
        job.frame,
        job.frames,
        job.fps,
        peak(job)
    )
}

fn peak(job: &Job) -> String {
    job.peak_rss_mb
        .map(|mb| format!(", peak memory {mb:.0} MB"))
        .unwrap_or_default()
}

fn exit(job: &Job) -> ExitCode {
    match job.state {
        State::Done | State::Queued | State::Running => ExitCode::SUCCESS,
        State::Failed => ExitCode::from(EXIT_RENDER_FAILED),
        State::Cancelled => ExitCode::from(EXIT_CANCELLED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preset_sets_the_shorter_side() {
        let mut p = Project::new(tandemcut_core::Preset::Vertical, 30.0);
        assert_eq!(size(&p, None), (1080, 1920));
        assert_eq!(size(&p, Some(SizePreset::P720)), (720, 1280));
        assert_eq!(size(&p, Some(SizePreset::P1080)), (1080, 1920));
        p.settings.width = 1920;
        p.settings.height = 1080;
        assert_eq!(size(&p, Some(SizePreset::P720)), (1280, 720));
        p.settings.width = 1000;
        p.settings.height = 750;
        // 960 x 720, both even.
        assert_eq!(size(&p, Some(SizePreset::P720)), (960, 720));
    }

    #[test]
    fn a_detached_job_chooses_its_engine_where_it_renders_unless_one_was_asked_for() {
        let args = |asked| {
            child_args(
                "r_1",
                Path::new("/p/a.tandem.json"),
                Path::new("/p/a.mp4"),
                Some(SizePreset::P720),
                asked,
            )
            .into_iter()
            .map(|a| a.into_string().unwrap())
            .collect::<Vec<_>>()
            .join(" ")
        };
        assert_eq!(
            args(None),
            "render --job r_1 --project /p/a.tandem.json --output /p/a.mp4 --preset 720p"
        );
        assert_eq!(
            args(Some(Engine::Gpu)),
            "render --job r_1 --project /p/a.tandem.json --output /p/a.mp4 --engine gpu \
             --preset 720p"
        );
        assert_eq!(
            args(Some(Engine::Cpu)),
            "render --job r_1 --project /p/a.tandem.json --output /p/a.mp4 --engine cpu \
             --preset 720p"
        );
    }
}
