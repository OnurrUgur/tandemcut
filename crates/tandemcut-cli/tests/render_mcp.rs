//! Render over MCP (#30): `tandemcut mcp`, run as the real binary, starts `tandemcut render` as
//! a job (`render_start`, `render_status`, `render_cancel`), and runs `render` as an MCP task for
//! a client that declares the tasks extension. Renders that succeed need the macOS encoder, so
//! those tests run on macOS only; the rest use a render that fails on every machine.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct Scratch(PathBuf);

impl Drop for Scratch {
    /// Asks every job the test started to stop, and waits for them a little, so that no render
    /// goes on writing in a folder that is gone, even after a test failed.
    fn drop(&mut self) {
        let jobs = self.0.join(".film.tandem.jobs");
        let records = || -> Vec<(String, Value)> {
            std::fs::read_dir(&jobs)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let id = name.strip_suffix(".json")?;
                    if id.ends_with(".project") {
                        return None;
                    }
                    let job = serde_json::from_str(&std::fs::read_to_string(e.path()).ok()?);
                    Some((id.to_owned(), job.ok()?))
                })
                .collect()
        };
        let running = |job: &Value| matches!(job["state"].as_str(), Some("queued" | "running"));
        for (id, job) in records() {
            if running(&job) {
                let _ = std::fs::write(jobs.join(format!("{id}.cancel")), b"");
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while records().iter().any(|(_, job)| running(job)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A folder with `film.tandem.json`: 640 × 360 at 30 fps, `seconds` of captions in the DejaVu
/// font the libass bindings test with, and the `extra` assets and tracks.
fn project(name: &str, seconds: u32, extra: Value) -> Scratch {
    let dir = std::env::temp_dir().join(format!(
        "tandemcut-render-mcp-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("fonts")).unwrap();
    let font =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../tandemcut-ass/tests/fonts/DejaVuSans.ttf");
    std::fs::copy(font, dir.join("fonts/DejaVuSans.ttf")).unwrap();
    let captions: Vec<Value> = (0..seconds)
        .map(|s| {
            json!({"id": format!("s_{s}"), "start": f64::from(s), "end": f64::from(s + 1),
                   "text": format!("Saniye {s}")})
        })
        .collect();
    let mut assets = vec![json!({"id": "a_font", "kind": "font", "path": "fonts/DejaVuSans.ttf"})];
    let mut tracks = vec![json!({"id": "t_s", "kind": "subtitle",
                    "style": {"font": "a_font", "size": 48, "color": "#FFFFFF"},
                    "captions": captions})];
    if let Value::Object(extra) = extra {
        assets.extend(extra["assets"].as_array().cloned().unwrap_or_default());
        tracks.extend(extra["tracks"].as_array().cloned().unwrap_or_default());
    }
    let project = json!({
        "tandemcut": "0.1",
        "rev": 4,
        "head": "0000000000000000",
        "settings": {"width": 640, "height": 360, "fps": 30.0, "background": "#203040"},
        "assets": assets,
        "tracks": tracks
    });
    std::fs::write(
        dir.join("film.tandem.json"),
        serde_json::to_string_pretty(&project).unwrap(),
    )
    .unwrap();
    Scratch(dir)
}

/// A project whose video clip's file is missing, so its render fails on every machine.
fn broken(name: &str) -> Scratch {
    project(
        name,
        2,
        json!({
            "assets": [{"id": "a_gone", "kind": "video", "path": "media/gone.mp4"}],
            "tracks": [{"id": "t_v", "kind": "video", "clips": [
                {"id": "c_1", "asset": "a_gone", "start": 0.0, "in": 0.0, "out": 2.0}
            ]}]
        }),
    )
}

/// The files in the project's folder, the jobs and fonts folders left out.
fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != ".film.tandem.jobs" && n != "fonts")
        .collect();
    names.sort();
    names
}

/// `tandemcut mcp` in `dir`, after `initialize`, as a client that does or does not declare MCP
/// tasks. Notifications that arrive while it waits for an answer are kept in `notes`.
struct Mcp {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    /// The server's output, a line at a time, read on a thread of its own so that a server that
    /// says nothing fails the test instead of hanging it.
    lines: std::sync::mpsc::Receiver<String>,
    next: u64,
    notes: Vec<Value>,
}

impl Mcp {
    fn start(dir: &Path, tasks: bool) -> Mcp {
        use std::io::BufRead;
        let mut child = Command::new(env!("CARGO_BIN_EXE_tandemcut"))
            .arg("mcp")
            .current_dir(dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = std::io::BufReader::new(child.stdout.take().unwrap());
        let (send, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        let mut mcp = Mcp {
            child,
            stdin,
            lines,
            next: 1,
            notes: Vec::new(),
        };
        let capabilities = if tasks {
            json!({"extensions": {"io.modelcontextprotocol/tasks": {}}})
        } else {
            json!({})
        };
        let init = mcp.request(
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": capabilities,
                "clientInfo": {"name": "someone", "version": "1"}}),
        );
        assert!(
            init["capabilities"]["extensions"]["io.modelcontextprotocol/tasks"].is_object(),
            "the server offers tasks: {init}"
        );
        mcp.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        mcp
    }

    fn send(&mut self, message: Value) {
        use std::io::Write;
        writeln!(self.stdin, "{message}").unwrap();
    }

    /// Sends a request and returns its answer: the result, or the error as `{"error": ...}`.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let line = self
                .lines
                .recv_timeout(Duration::from_secs(60))
                .unwrap_or_else(|e| panic!("no answer to {method}: {e}"));
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                if message.get("error").is_some() {
                    return json!({"error": message["error"]});
                }
                return message["result"].clone();
            }
            if message.get("method").is_some() {
                self.notes.push(message);
            }
        }
    }

    fn call(&mut self, tool: &str, args: Value) -> Value {
        self.request("tools/call", json!({"name": tool, "arguments": args}))
    }

    /// Polls job `id` with `render_status` until it ends; returns that last answer.
    fn ended(&mut self, id: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let status = self.call("render_status", json!({"job": id}));
            let state = &status["structuredContent"];
            let state = if state["ok"] == true {
                &state["state"]
            } else {
                &state["error"]["state"]
            };
            if !matches!(state.as_str(), Some("queued" | "running")) {
                return status;
            }
            assert!(Instant::now() < deadline, "still {status}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Polls task `id` with `tasks/get` until it ends; returns its last state.
    fn finished_task(&mut self, id: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let task = self.request("tasks/get", json!({"taskId": id}));
            let status = task["status"].as_str().unwrap_or_else(|| panic!("{task}"));
            if matches!(status, "completed" | "failed" | "cancelled") {
                return task;
            }
            assert!(Instant::now() < deadline, "still {task}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The job ID in a tool result of `render`, `render_start` or `render_status`, whether it is a
/// success or a tool error.
fn job_of(result: &Value) -> String {
    let data = &result["structuredContent"];
    let job = if data["ok"] == true {
        &data["job"]
    } else {
        &data["error"]["job"]
    };
    job.as_str()
        .unwrap_or_else(|| panic!("no job in {result}"))
        .to_owned()
}

fn text(result: &Value) -> String {
    result["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn render_over_mcp_runs_a_job_that_the_agent_follows() {
    let p = broken("job");
    let mut mcp = Mcp::start(&p.0, false);

    let started = mcp.call("render_start", json!({}));
    let id = job_of(&started);
    let status = mcp.ended(&id);
    let error = &status["structuredContent"]["error"];
    assert_eq!(error["code"], "RENDER_FAILED", "{status}");
    assert_eq!(error["state"], "failed");
    assert!(
        error["message"].as_str().unwrap().contains("gone.mp4"),
        "{status}"
    );
    assert!(text(&status).contains(&format!("Render job {id} failed")));
    assert_eq!(files(&p.0), ["film.tandem.json"]);
    // The newest job without an ID.
    assert_eq!(job_of(&mcp.call("render_status", json!({}))), id);

    let result = mcp.call("render_cancel", json!({"job": id}));
    assert_eq!(result["isError"], true);
    assert_eq!(result["structuredContent"]["error"]["code"], "ENDED");

    // Without MCP tasks, `render` starts a job as `render_start` does.
    let again = mcp.call("render", json!({"output": "other.mp4", "preset": "720p"}));
    let second = job_of(&again);
    assert_ne!(second, id, "{again}");
    let failed = mcp.ended(&second);
    assert_eq!(
        failed["structuredContent"]["error"]["code"], "RENDER_FAILED",
        "{failed}"
    );

    for (args, says) in [
        (json!({"output": "../out.mp4"}), "not inside the folder"),
        (json!({"output": "film.mov"}), "must be an .mp4 file"),
        (json!({"preset": "4k"}), "preset must be 1080p or 720p"),
    ] {
        let result = mcp.call("render_start", args.clone());
        assert_eq!(
            result["structuredContent"]["error"]["code"], "BAD_INPUT",
            "{args}: {result}"
        );
        assert!(text(&result).contains(says), "{args}: {result}");
    }
    let result = mcp.call("render_status", json!({"job": "../x"}));
    assert_eq!(result["structuredContent"]["error"]["code"], "NOT_FOUND");
}

#[test]
fn render_over_mcp_is_a_task_for_a_client_with_tasks() {
    let p = broken("task");
    let mut mcp = Mcp::start(&p.0, true);
    let created = mcp.call("render", json!({}));
    assert_eq!(created["resultType"], "task", "{created}");
    let id = created["taskId"].as_str().unwrap().to_owned();
    let task = mcp.finished_task(&id);
    // A render that fails is a tool error inside a completed task, as a tool call's would be.
    assert_eq!(task["status"], "completed", "{task}");
    let result = &task["result"];
    assert_eq!(result["isError"], true, "{task}");
    let error = &result["structuredContent"]["error"];
    assert_eq!(error["code"], "RENDER_FAILED");
    assert!(error["message"].as_str().unwrap().contains("gone.mp4"));
    // The job is the same one `render_status` shows.
    let status = mcp.call("render_status", json!({}));
    assert_eq!(job_of(&status), error["job"].as_str().unwrap());

    // A render that cannot start is the tool's own error at once, not a task.
    let result = mcp.call("render", json!({"output": "/elsewhere/out.mp4"}));
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(result["structuredContent"]["error"]["code"], "BAD_INPUT");
}

/// Renders that succeed need the macOS encoder.
#[cfg(target_os = "macos")]
mod on_macos {
    use super::*;

    #[test]
    fn a_render_task_sends_progress_and_ends_with_the_file() {
        let p = project("progress", 4, Value::Null);
        let mut mcp = Mcp::start(&p.0, true);
        let created = mcp.request(
            "tools/call",
            json!({"name": "render", "arguments": {"output": "film.mp4"},
                   "_meta": {"progressToken": "r1"}}),
        );
        assert_eq!(created["resultType"], "task", "{created}");
        let task = mcp.finished_task(created["taskId"].as_str().unwrap());
        assert_eq!(task["status"], "completed", "{task}");
        let data = &task["result"]["structuredContent"];
        assert_eq!(data["ok"], true, "{task}");
        assert_eq!(data["state"], "done");
        assert_eq!(data["frames"], 120);
        assert!(data["peak_rss_mb"].as_f64().unwrap() > 0.0);
        assert!(data["render_s"].as_f64().is_some());
        assert!(data["output"].as_str().unwrap().ends_with("film.mp4"));
        assert_eq!(files(&p.0), ["film.mp4", "film.tandem.json"]);
        let progress: Vec<f64> = mcp
            .notes
            .iter()
            .filter(|n| n["method"] == "notifications/progress")
            .map(|n| {
                assert_eq!(n["params"]["progressToken"], "r1");
                n["params"]["progress"].as_f64().unwrap()
            })
            .collect();
        assert!(!progress.is_empty(), "no progress among {:?}", mcp.notes);
        assert!(progress.windows(2).all(|w| w[0] < w[1]), "{progress:?}");
    }

    #[test]
    fn cancelling_a_render_task_stops_the_job() {
        let p = project("cancel", 900, Value::Null);
        let mut mcp = Mcp::start(&p.0, true);
        let created = mcp.call("render", json!({}));
        let id = created["taskId"].as_str().unwrap().to_owned();
        std::thread::sleep(Duration::from_millis(800));
        let ack = mcp.request("tasks/cancel", json!({"taskId": id}));
        assert!(ack.get("error").is_none(), "{ack}");
        let task = mcp.finished_task(&id);
        assert_eq!(task["status"], "cancelled", "{task}");
        let status = mcp.call("render_status", json!({}));
        assert_eq!(
            status["structuredContent"]["error"]["code"],
            "RENDER_CANCELLED"
        );
        assert_eq!(files(&p.0), ["film.tandem.json"]);
    }

    #[test]
    fn render_cancel_stops_a_job_started_over_mcp() {
        let p = project("cancel-job", 900, Value::Null);
        let mut mcp = Mcp::start(&p.0, false);
        let id = job_of(&mcp.call("render_start", json!({})));
        std::thread::sleep(Duration::from_millis(800));
        let result = mcp.call("render_cancel", json!({"job": id}));
        let code = &result["structuredContent"]["error"]["code"];
        // It stops at its next frame: within the wait, or soon after.
        if result["isError"] != true {
            assert!(text(&result).contains("Asked render job"), "{result}");
        } else {
            assert_eq!(code, "RENDER_CANCELLED", "{result}");
        }
        assert_eq!(files(&p.0), ["film.tandem.json"]);
    }

    /// A cancel that reaches a render task after its job wrote `done` ends the task with the
    /// job's result: the file was written, so the render is not cancelled.
    #[test]
    fn a_cancel_after_the_job_is_done_leaves_the_task_completed() {
        let p = project("done-cancel", 1, Value::Null);
        let mut mcp = Mcp::start(&p.0, true);
        let created = mcp.call("render", json!({"output": "film.mp4"}));
        let id = created["taskId"].as_str().unwrap().to_owned();
        // The task reads the record twice a second: cancel as soon as it says `done`.
        let jobs = p.0.join(".film.tandem.jobs");
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let done = std::fs::read_dir(&jobs)
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    name.ends_with(".json")
                        && !name.ends_with(".project.json")
                        && std::fs::read_to_string(e.path())
                            .ok()
                            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                            .is_some_and(|job| job["state"] == "done")
                });
            if done {
                break;
            }
            assert!(Instant::now() < deadline, "the job never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
        // The task may have ended already, which refuses the cancel: either way it is complete.
        mcp.request("tasks/cancel", json!({"taskId": id}));
        let task = mcp.finished_task(&id);
        assert_eq!(task["status"], "completed", "{task}");
        assert_eq!(
            task["result"]["structuredContent"]["state"], "done",
            "{task}"
        );
        assert_eq!(files(&p.0), ["film.mp4", "film.tandem.json"]);
    }
}
