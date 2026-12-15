//! Render over MCP (#30, D9). `render_start` runs `tandemcut render --detach` and returns the
//! job's ID; `render_status` and `render_cancel` read and stop the job through its record, the
//! same files the CLI and the app follow (#19). `render` is the same start, run as an MCP task
//! for a client that declares the tasks extension: the task follows the job's record, sends
//! progress notifications when the call asked for them, and ends with the job's result. A
//! client without tasks gets `render_start`'s answer from `render`, so every client can render.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use rmcp::model::{CallToolResult, ContentBlock, ProgressNotificationParam, ProgressToken};
use rmcp::service::{Peer, RoleServer};
use rmcp::task_manager::{TaskContext, TaskExit};
use serde_json::{Map, Value, json};
use tandemcut_render::jobs::{self, Job, Jobs, State as JobState};

use crate::{Args, Failure, Outcome, Reply, State, project_folder};

/// How often a render task reads its job's record: the record changes at most twice a second.
pub(crate) const POLL: Duration = Duration::from_millis(500);

/// How long a render task is kept: past any render, and a task is only a view of the job,
/// which goes on without it.
pub(crate) const TASK_TTL_MS: u64 = 24 * 60 * 60 * 1000;

/// How long `tandemcut render --detach` waits for its job to start before it answers `queued`.
const START_WAIT: Duration = Duration::from_secs(15);

/// How long a render task waits for its job's record, past the CLI's own wait for it, before
/// it takes the job as never started.
const NEVER_STARTED: Duration = Duration::from_secs(30);

/// How long `render_cancel` waits for the job to stop before saying it was asked to.
const CANCEL_WAIT: Duration = Duration::from_secs(3);

impl State {
    /// Starts a render of the project as it is on disk, in the background: `tandemcut render
    /// --detach --json`, so the job is the CLI's own and outlives this connection. Returns the
    /// job's record, as it stands once the job has started or after the command stopped
    /// waiting for it, and the project file whose jobs folder holds it.
    pub(crate) fn render_start(&mut self, args: &Args) -> Result<(Job, PathBuf), Failure> {
        let output = args.string("output")?;
        let preset = args.string("preset")?;
        if let Some(preset) = &preset
            && !matches!(preset.as_str(), "1080p" | "720p")
        {
            return Err(Failure::bad_input(
                "preset must be 1080p or 720p, or left out for the project's own size",
            ));
        }
        let path = std::path::absolute(self.path()?)
            .map_err(|e| Failure::new("ERROR", format!("cannot find the project file: {e}")))?;
        let (project, folder, _) = self.project_on_disk()?;
        self.check_assets(&project, &folder)?;
        // The output is a file the agent makes, written in the server's own folder only: an
        // --allow-media folder is for reading media, not for writing (#117, #30). Without
        // `output` it is the CLI's default, `<name>.mp4` next to the project, checked the same.
        let given = match output {
            Some(given) => given,
            None => default_output(&path),
        };
        if !given.to_ascii_lowercase().ends_with(".mp4") {
            return Err(Failure::bad_input(format!(
                "output must be an .mp4 file, not {given:?}"
            )));
        }
        let output = self.in_own_folder(&given)?;
        tandemcut_render::check_output(&project, &folder, &output)
            .map_err(|e| Failure::bad_input(e.to_string()))?;
        let Some(program) = self.program.clone() else {
            return Err(Failure::new(
                "UNAVAILABLE",
                "this server cannot render: start it with `tandemcut mcp`",
            ));
        };
        let mut command = std::process::Command::new(program);
        command
            .args(["render", "--detach", "--json", "--project"])
            .arg(&path)
            .current_dir(project_folder(&path)?)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        command.arg("--output").arg(&output);
        if let Some(preset) = &preset {
            command.args(["--preset", preset]);
        }
        let ran = command
            .output()
            .map_err(|e| Failure::new("ERROR", format!("cannot start the render process: {e}")))?;
        let printed = String::from_utf8_lossy(&ran.stdout);
        // `--json` prints one pretty JSON document; take the last one printed.
        let Some(value) = serde_json::Deserializer::from_str(&printed)
            .into_iter::<Value>()
            .map_while(Result::ok)
            .last()
        else {
            return Err(Failure::new(
                "ERROR",
                format!("the render did not start ({})", ran.status),
            ));
        };
        if let Value::Object(error) = &value["error"] {
            let code = error.get("code").and_then(Value::as_str).unwrap_or("ERROR");
            let code = if code == "RENDER_BUSY" {
                code
            } else {
                "RENDER_FAILED"
            };
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("the render did not start");
            return Err(Failure::new(code, message));
        }
        let job: Job = serde_json::from_value(value)
            .map_err(|e| Failure::new("ERROR", format!("cannot read the render job: {e}")))?;
        Ok((job, path))
    }

    /// Where a render job is.
    pub(crate) fn render_status(&mut self, args: &Args) -> Outcome {
        let jobs = self.render_jobs()?;
        let job = match args.string("job")? {
            Some(id) => match jobs.read(&id) {
                Ok(job) => job,
                // `render_start` can return a job that is still starting (#30).
                Err(_) if let Some(waited) = jobs.starting_for(&id) => {
                    return starting_reply(&id, waited);
                }
                Err(e) => return Err(Failure::new("NOT_FOUND", e.to_string())),
            },
            None => jobs.list().pop().ok_or_else(|| {
                Failure::new(
                    "NOT_FOUND",
                    "this project has no render jobs; start one with render_start",
                )
            })?,
        };
        status_reply(&job, None)
    }

    /// Asks a render job to stop and waits a moment for it to.
    pub(crate) fn render_cancel(&mut self, args: &Args) -> Outcome {
        let id = args
            .string("job")?
            .ok_or_else(|| Failure::bad_input("job is required: the ID render_start returned"))?;
        let jobs = self.render_jobs()?;
        let before = match jobs.read(&id) {
            Ok(job) => job,
            // A job still starting is asked to stop as it starts: it renders nothing.
            Err(_) if jobs.starting(&id) => {
                if let Err(e) = jobs.cancel(&id)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    return Err(Failure::new(
                        "ERROR",
                        format!("cannot cancel job {id}: {e}"),
                    ));
                }
                return Ok(Reply::new(format!(
                    "Asked render job {id} to stop: it has not started yet, and it stops as it \
                     starts, without rendering. Check with render_status {{\"job\": \"{id}\"}}."
                ))
                .with("job", json!(id))
                .with("state", json!(JobState::Queued)));
            }
            Err(e) => return Err(Failure::new("NOT_FOUND", e.to_string())),
        };
        if before.state.ended() && before.error.as_deref() != Some(jobs::KILLED) {
            return Err(Failure::new(
                "ENDED",
                format!(
                    "render job {id} has already ended ({}); there is nothing to cancel",
                    before.state
                ),
            ));
        }
        jobs.cancel(&id)
            .map_err(|e| Failure::new("ERROR", format!("cannot cancel job {id}: {e}")))?;
        let job = jobs
            .wait(&id, CANCEL_WAIT)
            .map_err(|e| Failure::new("ERROR", e.to_string()))?;
        if job.state.ended() {
            return status_reply(&job, None);
        }
        Ok(Reply::new(format!(
            "Asked render job {id} to stop; it is still finishing a frame. Check with \
             render_status {{\"job\": \"{id}\"}}."
        ))
        .with("job", json!(id))
        .with("state", json!(job.state)))
    }

    /// `given`, relative to the server's folder or absolute, with `.`, `..` and links resolved,
    /// when it is inside the server's own folder: where a render may write.
    fn in_own_folder(&self, given: &str) -> Result<PathBuf, Failure> {
        let dir = self
            .dir
            .canonicalize()
            .map_err(|e| Failure::new("ERROR", format!("cannot read the server's folder: {e}")))?;
        match crate::resolved(&self.dir.join(given)) {
            Some(path) if path.starts_with(&dir) => Ok(path),
            _ => Err(Failure::bad_input(format!(
                "output {given:?} is not inside the folder the server runs in ({}): a render \
                 writes only there, even when --allow-media lets the agent read media elsewhere",
                self.dir.display()
            ))),
        }
    }

    fn render_jobs(&self) -> Result<Jobs, Failure> {
        let path = std::path::absolute(self.path()?)
            .map_err(|e| Failure::new("ERROR", format!("cannot find the project file: {e}")))?;
        Ok(Jobs::of(&path))
    }
}

/// The reply for job `id`, which has been starting for `waited` with no record yet: still
/// starting, or, past the CLI's wait for it and [`NEVER_STARTED`] more, a job whose process
/// ended before it began, as a render task takes it.
fn starting_reply(id: &str, waited: Duration) -> Outcome {
    if waited >= START_WAIT + NEVER_STARTED {
        let mut failure = Failure::new(
            "RENDER_FAILED",
            format!(
                "render job {id} never started: its process ended before it wrote its record. \
                 Nothing was rendered."
            ),
        );
        if let Value::Object(error) = &mut failure.error {
            error.insert("job".into(), json!(id));
            error.insert("state".into(), json!(JobState::Failed));
        }
        return Err(failure);
    }
    Ok(Reply::new(format!(
        "Render job {id} is starting: its process has not begun the render yet. Follow it with \
         render_status {{\"job\": \"{id}\"}}; stop it with render_cancel."
    ))
    .with("job", json!(id))
    .with("state", json!(JobState::Queued)))
}

/// The reply for a render job as it stands: where it is while it runs, what it wrote when done,
/// and a tool error when it failed or was cancelled. `took` is how long it rendered, when known.
/// The data holds the job's whole record.
pub(crate) fn status_reply(job: &Job, took: Option<Duration>) -> Outcome {
    let id = &job.id;
    let output = job.output.display();
    let mut data = match serde_json::to_value(job) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    };
    data.insert("job".into(), json!(id));
    // A job read back from its record took as long as its record says.
    let took = took.or_else(|| {
        let started = tandemcut_core::log::parse_utc(&job.started_at)?;
        let ended = tandemcut_core::log::parse_utc(job.ended_at.as_deref()?)?;
        Some(Duration::from_secs(ended.checked_sub(started)?))
    });
    if let Some(took) = took {
        data.insert("render_s".into(), json!(round_tenth(took.as_secs_f64())));
    }
    let text = match job.state {
        JobState::Queued => format!(
            "Render job {id} is starting: rev {} to {output} ({}x{}). Follow it with \
             render_status {{\"job\": \"{id}\"}}; stop it with render_cancel.",
            job.rev, job.width, job.height
        ),
        JobState::Running => format!(
            "Render job {id} is running: {}. Follow it with render_status {{\"job\": \
             \"{id}\"}}; stop it with render_cancel.",
            progress(job)
        ),
        JobState::Done => {
            let took = took.map(took_words).unwrap_or_default();
            let memory = job
                .peak_rss_mb
                .map(|mb| format!(", peak memory {mb:.0} MB"))
                .unwrap_or_default();
            format!(
                "Render job {id} is done: wrote {output} ({} frames, {}x{}){took}{memory}.",
                job.frames, job.width, job.height
            )
        }
        JobState::Failed | JobState::Cancelled => {
            let why = match job.state {
                JobState::Cancelled => "was cancelled".to_owned(),
                _ => format!(
                    "failed: {}",
                    job.error.as_deref().unwrap_or("the render failed")
                ),
            };
            let code = match job.state {
                JobState::Cancelled => "RENDER_CANCELLED",
                _ => "RENDER_FAILED",
            };
            let message = format!(
                "Render job {id} {why}. Nothing was written to {output}; a file already there \
                 is as it was."
            );
            let mut error = data;
            error.insert("code".into(), json!(code));
            error.insert("message".into(), json!(message.clone()));
            return Err(Failure {
                text: message,
                error: Value::Object(error),
            });
        }
    };
    let mut reply = Reply::new(text + &crate::warning_lines(&job.warnings));
    reply.data = data;
    Ok(reply)
}

/// The CLI's default output for `project`: `<name>.mp4` next to it, as an absolute path.
fn default_output(project: &std::path::Path) -> String {
    let name = project
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = name.strip_suffix(".tandem.json").unwrap_or(&name);
    project
        .with_file_name(format!("{stem}.mp4"))
        .to_string_lossy()
        .into_owned()
}

/// A running job's progress in words: percent, frames, speed and time left.
fn progress(job: &Job) -> String {
    let mut line = format!(
        "{:.1}% (frame {} of {}), {:.0} fps",
        job.percent, job.frame, job.frames, job.fps
    );
    if let Some(eta) = job.eta_s {
        line.push_str(&format!(", about {} left", clock(eta)));
    }
    line
}

/// How long a render took, after "done": tenths of a second under a minute, a clock past it.
fn took_words(took: Duration) -> String {
    match took.as_secs_f64() {
        t if t < 1.0 => " in under a second".to_owned(),
        t if t < 60.0 => format!(" in {t:.1} s"),
        t => format!(" in {}", clock(t)),
    }
}

/// Seconds as people read a wait: `45 s` under a minute, `m:ss` under an hour, `h:mm:ss` past it.
fn clock(secs: f64) -> String {
    let secs = secs.max(0.0).round() as u64;
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{}:{:02}", secs / 60, secs % 60),
        _ => format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60),
    }
}

fn round_tenth(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// The tool result of an outcome, as `call_tool` builds it: text, and the same facts as
/// structured content.
pub(crate) fn tool_result(outcome: Outcome) -> CallToolResult {
    match outcome {
        Ok(reply) => {
            let mut result = CallToolResult::success(vec![ContentBlock::text(reply.text)]);
            let mut data = Map::new();
            data.insert("ok".into(), json!(true));
            data.extend(reply.data);
            result.structured_content = Some(Value::Object(data));
            result
        }
        Err(failure) => {
            let mut result = CallToolResult::error(vec![ContentBlock::text(failure.text)]);
            result.structured_content = Some(json!({"ok": false, "error": failure.error}));
            result
        }
    }
}

/// The work of a render task: follows job `job` of `project` until it ends, with the job's
/// progress as the task's status message and, when the call carried a progress token, as
/// progress notifications. A `tasks/cancel` cancels the job. Ends with the job's result.
pub(crate) async fn follow(
    job: Job,
    project: PathBuf,
    ctx: TaskContext,
    peer: Peer<RoleServer>,
    token: Option<ProgressToken>,
) -> Result<CallToolResult, TaskExit> {
    let started = Instant::now();
    let jobs = Jobs::of(&project);
    let id = job.id.clone();
    let mut last = job;
    let mut sent = -1.0_f64;
    let mut cancelled = false;
    loop {
        match read(&jobs, &id).await {
            Ok(job) => last = job,
            // The CLI gave up waiting for the job's process to write its record (#30): if it
            // still has not, that process died before it began.
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && started.elapsed() >= NEVER_STARTED =>
            {
                let _ = jobs.cancel(&id);
                if cancelled {
                    return Err(TaskExit::Cancelled);
                }
                ctx.set_status_message(format!("render job {id} never started"));
                return Ok(tool_result(Err(Failure::new(
                    "RENDER_FAILED",
                    format!(
                        "render job {id} never started: its process ended before it wrote its \
                         record. Nothing was written to {}.",
                        last.output.display()
                    ),
                ))));
            }
            Err(_) => {}
        }
        if last.state.ended() {
            break;
        }
        // A record without a frame count yet says nothing about progress.
        if last.state == JobState::Running && last.frames > 0 && !cancelled {
            ctx.set_status_message(progress(&last));
            if let Some(token) = &token {
                notify(&peer, token, &last, &mut sent).await;
            }
        }
        if cancelled {
            // The job stops at its next frame and records it: the task ends once it has.
            tokio::time::sleep(POLL).await;
            continue;
        }
        tokio::select! {
            () = ctx.cancelled() => {
                cancelled = true;
                let _ = jobs.cancel(&id);
            }
            () = tokio::time::sleep(POLL) => {}
        }
    }
    // Only a job that really was cancelled cancels the task: one that ended first, done or
    // failed, gives its own result, whenever the cancel came.
    if cancelled && last.state == JobState::Cancelled {
        return Err(TaskExit::Cancelled);
    }
    ctx.set_status_message(match last.state {
        JobState::Done => format!("done: wrote {}", last.output.display()),
        state => format!("{state}"),
    });
    if last.state == JobState::Done
        && let Some(token) = &token
    {
        notify(&peer, token, &last, &mut sent).await;
    }
    Ok(tool_result(status_reply(&last, Some(started.elapsed()))))
}

/// Sends `job`'s progress as a notification, when it has moved on since `sent`.
async fn notify(peer: &Peer<RoleServer>, token: &ProgressToken, job: &Job, sent: &mut f64) {
    if job.percent <= *sent {
        return;
    }
    *sent = job.percent;
    let message = match job.state {
        JobState::Done => format!("done: wrote {}", job.output.display()),
        _ => progress(job),
    };
    let note = ProgressNotificationParam::new(token.clone(), job.percent)
        .with_total(100.0)
        .with_message(message);
    let _ = peer.notify_progress(note).await;
}

/// Job `id`'s record, read off the async thread.
async fn read(jobs: &Jobs, id: &str) -> std::io::Result<Job> {
    let jobs = jobs.clone();
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || jobs.read(&id))
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(e)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_read_as_a_clock() {
        assert_eq!(clock(7.4), "7 s");
        assert_eq!(clock(59.6), "1:00");
        assert_eq!(clock(125.0), "2:05");
        assert_eq!(clock(7200.0), "2:00:00");
        assert_eq!(clock(-3.0), "0 s");
    }

    #[test]
    fn a_render_time_reads_by_its_length() {
        assert_eq!(took_words(Duration::ZERO), " in under a second");
        assert_eq!(took_words(Duration::from_millis(2500)), " in 2.5 s");
        assert_eq!(took_words(Duration::from_secs(7200)), " in 2:00:00");
    }
}
