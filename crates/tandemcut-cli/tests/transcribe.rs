//! `tandemcut transcribe` checks that need no speech model: the arguments it refuses. The
//! recognition itself is tested in the command's module with a stand-in recognizer.

use std::process::{Command, Output};

fn tandemcut(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .args(args)
        .output()
        .unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn transcribe_needs_a_clip_or_a_whole_track() {
    let out = tandemcut(&["transcribe"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("--clip"), "{}", stderr(&out));
    let out = tandemcut(&["transcribe", "--track", "t_1"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("--all"), "{}", stderr(&out));
    let out = tandemcut(&["transcribe", "--clip", "c_1", "--all"]);
    assert!(!out.status.success());
}

#[test]
fn transcribe_help_shows_examples() {
    let out = tandemcut(&["transcribe", "--help"]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("tandemcut transcribe"), "{text}");
    assert!(text.contains("--into"), "{text}");
}

/// A project with one talking clip on an audio track, in a fresh folder with an empty cache.
/// The clip's file, `talk.wav`, is made with the ffmpeg command when `with_file`; `None` (test
/// skipped) when that command is missing.
fn project_folder(name: &str, with_file: bool) -> Option<std::path::PathBuf> {
    let dir = std::env::temp_dir().join(format!(
        "tandemcut-cli-transcribe-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    if with_file {
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("sine=frequency=440:sample_rate=16000:duration=5")
            .arg(dir.join("talk.wav"))
            .status()
            .is_ok_and(|s| s.success());
        if !made {
            eprintln!("skipped: the ffmpeg command is not installed (macOS: brew install ffmpeg)");
            let _ = std::fs::remove_dir_all(&dir);
            return None;
        }
    }
    let project = serde_json::json!({
        "tandemcut": "0.1",
        "rev": 0,
        "settings": {"width": 1080, "height": 1920, "fps": 30, "sample_rate": 48000},
        "assets": [{"id": "a_talk", "kind": "audio", "path": "talk.wav"}],
        "tracks": [{"id": "t_1", "kind": "audio", "clips": [
            {"id": "c_1", "asset": "a_talk", "start": 0, "in": 0, "out": 5}
        ]}]
    });
    std::fs::write(dir.join("p.tandem.json"), project.to_string()).unwrap();
    Some(dir)
}

fn transcribe_in(dir: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .arg("transcribe")
        .args(args)
        .current_dir(dir)
        .env("TANDEMCUT_CACHE_DIR", dir.join("cache"))
        .output()
        .unwrap()
}

/// Nothing was downloaded: the models folder is empty or missing. (The probe cache may be
/// there.)
fn nothing_downloaded(dir: &std::path::Path) -> bool {
    std::fs::read_dir(dir.join("cache").join("models")).map_or(true, |mut d| d.next().is_none())
}

#[test]
fn a_wrong_clip_target_track_language_or_file_is_refused_before_any_download() {
    let Some(dir) = project_folder("refuse", true) else {
        return;
    };
    for (args, says) in [
        (&["--clip", "c_9"][..], "c_9"),
        (
            &["--clip", "c_1", "--into", "t_1"],
            "t_1 is not a subtitle track",
        ),
        (
            &["--clip", "c_1", "--language", "xx"],
            "xx is not a language",
        ),
    ] {
        let out = transcribe_in(&dir, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(stderr(&out).contains(says), "{args:?}: {}", stderr(&out));
    }
    std::fs::remove_file(dir.join("talk.wav")).unwrap();
    let out = transcribe_in(&dir, &["--clip", "c_1"]);
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(err.contains("talk.wav, which is missing"), "{err}");
    assert!(!err.contains("No such file"), "{err}");
    assert!(nothing_downloaded(&dir), "nothing may be downloaded");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cached_model_damaged_after_its_download_is_refused_with_the_fix() {
    let Some(dir) = project_folder("damaged", true) else {
        return;
    };
    let models = dir.join("cache").join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("ggml-small-q5_1.bin"), b"cut short").unwrap();
    let out = transcribe_in(&dir, &["--clip", "c_1"]);
    // As `tandemcut models list --check` exits for a changed file.
    assert_eq!(out.status.code(), Some(2));
    let err = stderr(&out);
    assert!(
        err.contains("tandemcut models download small --force"),
        "{err}"
    );
    assert!(
        !err.contains("Downloading"),
        "a damaged file is reported, not fetched: {err}"
    );
    let out = transcribe_in(&dir, &["--clip", "c_1", "--json"]);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["error"]["code"], "MODEL_CHANGED", "{json}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Transcribes a real clip with the real models, end to end. It downloads the default models
/// (about 200 MB) into the user cache on first run and takes a minute, so it runs only when
/// asked: `TANDEMCUT_TRANSCRIBE_FILE=<a file with speech> cargo test -p tandemcut-cli --test
/// transcribe -- --ignored`. `TANDEMCUT_TRANSCRIBE_SECONDS` sets how much of it the clip uses
/// (default 20).
#[test]
#[ignore = "downloads the speech models; set TANDEMCUT_TRANSCRIBE_FILE to a file with speech"]
fn a_real_clip_gets_captions_inside_its_range() {
    let file = std::path::PathBuf::from(
        std::env::var("TANDEMCUT_TRANSCRIBE_FILE")
            .expect("set TANDEMCUT_TRANSCRIBE_FILE to a file with speech"),
    );
    let file = std::fs::canonicalize(&file).expect("TANDEMCUT_TRANSCRIBE_FILE must exist");
    let seconds: f64 = std::env::var("TANDEMCUT_TRANSCRIBE_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20.0);
    /// Removes the folder when the test ends, failed or not.
    struct Remove(std::path::PathBuf);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let dir = std::env::temp_dir().join(format!(
        "tandemcut-cli-transcribe-real-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let _remove = Remove(dir.clone());
    // The clip starts at 3 s on the timeline and uses the source from 1 s on.
    let project = serde_json::json!({
        "tandemcut": "0.1",
        "rev": 0,
        "settings": {"width": 1080, "height": 1920, "fps": 30, "sample_rate": 48000},
        "assets": [{"id": "a_talk", "kind": "audio", "path": file}],
        "tracks": [{"id": "t_1", "kind": "audio", "clips": [
            {"id": "c_1", "asset": "a_talk", "start": 3, "in": 1, "out": 1.0 + seconds}
        ]}]
    });
    let path = dir.join("p.tandem.json");
    std::fs::write(&path, project.to_string()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .args(["transcribe", "--clip", "c_1"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let subs = written["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["kind"] == "subtitle")
        .expect("a subtitle track");
    let captions = subs["captions"].as_array().unwrap();
    assert!(!captions.is_empty(), "no captions: {}", stderr(&out));
    for c in captions {
        let (start, end) = (c["start"].as_f64().unwrap(), c["end"].as_f64().unwrap());
        assert!(start >= 3.0 && end <= 3.0 + seconds + 1e-9, "{c}");
        assert_eq!(c["clip"], "c_1");
        assert!(!c["text"].as_str().unwrap().trim().is_empty(), "{c}");
    }
}

/// Runs `tandemcut transcribe --job <id> --json` as the MCP server starts it, its output sent to
/// the job's `.transcribe.out`, and returns its exit code and the job's record.
fn run_job(dir: &std::path::Path, id: &str, args: &[&str]) -> (Option<i32>, serde_json::Value) {
    let jobs = dir.join(".p.tandem.jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    let out = std::fs::File::create(jobs.join(format!("{id}.transcribe.out"))).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .args(["transcribe", "--job", id, "--json"])
        .args(args)
        .current_dir(dir)
        .env("TANDEMCUT_CACHE_DIR", dir.join("cache"))
        .stdout(out)
        .status()
        .unwrap();
    let record = std::fs::read_to_string(jobs.join(format!("{id}.transcribe.json"))).unwrap();
    (status.code(), serde_json::from_str(&record).unwrap())
}

#[test]
fn a_job_ends_its_record_with_the_commands_result() {
    let Some(dir) = project_folder("job", true) else {
        return;
    };
    let (code, job) = run_job(&dir, "x1", &["--clip", "c_9"]);
    assert_eq!(code, Some(1));
    assert_eq!(job["state"], "failed", "{job}");
    assert_eq!(job["outcome"]["error"]["code"], "BAD_INPUT", "{job}");
    assert!(
        job["outcome"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("c_9"),
        "{job}"
    );
    assert!(job["ended_at"].is_string(), "{job}");
    // The record holds the absolute path the command resolved; on macOS the temp folder is
    // behind a link (/var is /private/var), so compare the two after resolving links.
    assert_eq!(
        std::fs::canonicalize(job["project"].as_str().unwrap()).unwrap(),
        std::fs::canonicalize(dir.join("p.tandem.json")).unwrap(),
        "{job}"
    );

    let models = dir.join("cache").join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("ggml-small-q5_1.bin"), b"cut short").unwrap();
    let (code, job) = run_job(&dir, "x2", &["--clip", "c_1"]);
    assert_eq!(code, Some(2));
    assert_eq!(job["state"], "failed", "{job}");
    assert_eq!(job["outcome"]["error"]["code"], "MODEL_CHANGED", "{job}");
    assert!(nothing_changed(&dir), "a failed job changes nothing");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The project still has only the track `project_folder` gave it: no captions were written.
fn nothing_changed(dir: &std::path::Path) -> bool {
    let text = std::fs::read_to_string(dir.join("p.tandem.json")).unwrap();
    let project: serde_json::Value = serde_json::from_str(&text).unwrap();
    project["tracks"].as_array().unwrap().len() == 1
}

#[test]
fn one_transcription_runs_per_project_at_a_time() {
    let Some(dir) = project_folder("busy", true) else {
        return;
    };
    let jobs = tandemcut_core::transcribe_job::TranscribeJobs::of(&dir.join("p.tandem.json"));
    let running = jobs.take("").unwrap();
    // A job: refused before it checks anything, ended with the reason.
    let (code, job) = run_job(&dir, "x1", &["--clip", "c_1"]);
    assert_eq!(code, Some(3));
    assert_eq!(job["state"], "failed", "{job}");
    assert_eq!(job["outcome"]["error"]["code"], "TRANSCRIBE_BUSY", "{job}");
    assert!(
        job["outcome"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("one transcription per project at a time"),
        "{job}"
    );
    // From a terminal too, a dry run included: it loads a model as well.
    let out = transcribe_in(&dir, &["--clip", "c_9"]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("is running"), "{}", stderr(&out));
    let out = transcribe_in(&dir, &["--clip", "c_9", "--dry-run", "--json"]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["error"]["code"], "TRANSCRIBE_BUSY", "{json}");
    drop(running);
    let out = transcribe_in(&dir, &["--clip", "c_9"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(nothing_changed(&dir));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_job_needs_json_output() {
    let Some(dir) = project_folder("job-json", false) else {
        return;
    };
    let out = transcribe_in(&dir, &["--clip", "c_1", "--job", "x1"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("give --json"), "{}", stderr(&out));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `tandemcut mcp` in `dir`, with an empty model cache there, after `initialize`: sends one
/// `tools/call` per call and returns its result.
struct Mcp {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    lines: std::io::Lines<std::io::BufReader<std::process::ChildStdout>>,
    next: u64,
}

impl Mcp {
    fn start(dir: &std::path::Path) -> Mcp {
        use std::io::BufRead;
        let mut child = Command::new(env!("CARGO_BIN_EXE_tandemcut"))
            .arg("mcp")
            .current_dir(dir)
            .env("TANDEMCUT_CACHE_DIR", dir.join("cache"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let mut mcp = Mcp {
            child,
            stdin,
            lines,
            next: 1,
        };
        mcp.request(
            "initialize",
            serde_json::json!({"protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "someone", "version": "1"}}),
        );
        mcp.send(serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        mcp
    }

    fn send(&mut self, message: serde_json::Value) {
        use std::io::Write;
        writeln!(self.stdin, "{message}").unwrap();
    }

    fn request(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
        let id = self.next;
        self.next += 1;
        self.send(
            serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        );
        loop {
            let line = self.lines.next().unwrap().unwrap();
            let message: serde_json::Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                return message["result"].clone();
            }
        }
    }

    fn call(&mut self, tool: &str, args: serde_json::Value) -> serde_json::Value {
        self.request(
            "tools/call",
            serde_json::json!({"name": tool, "arguments": args}),
        )
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn transcribe_over_mcp_runs_the_command_as_a_job_and_reports_its_failure() {
    let Some(dir) = project_folder("mcp", true) else {
        return;
    };
    let mut mcp = Mcp::start(&dir);
    // Before a read there is no base to check the captions against.
    let result = mcp.call("transcribe", serde_json::json!({"clip": "c_1"}));
    assert_eq!(
        result["structuredContent"]["error"]["code"], "READ_FIRST",
        "{result}"
    );
    let rev = mcp.call("summary", serde_json::json!({}))["structuredContent"]["rev"]
        .as_u64()
        .unwrap();

    // A clip that is not there is refused by the command's own checks, before any download,
    // and comes back as the tool's error.
    let result = mcp.call(
        "transcribe",
        serde_json::json!({"clip": "c_9", "base": rev}),
    );
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(
        result["structuredContent"]["error"]["code"], "BAD_INPUT",
        "{result}"
    );
    let job = result["structuredContent"]["error"]["job"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(job.starts_with('x'), "{result}");
    assert!(nothing_downloaded(&dir), "nothing may be downloaded");
    let status = mcp.call("transcribe_status", serde_json::json!({"job": job}));
    assert_eq!(
        status["structuredContent"]["error"]["code"], "BAD_INPUT",
        "{status}"
    );

    // A damaged model fails the job the same way the command exits.
    let models = dir.join("cache").join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("ggml-small-q5_1.bin"), b"cut short").unwrap();
    let result = mcp.call("transcribe", serde_json::json!({"clip": "c_1"}));
    assert_eq!(
        result["structuredContent"]["error"]["code"], "MODEL_CHANGED",
        "{result}"
    );
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("tandemcut models download small --force"),
        "{result}"
    );
    assert!(nothing_changed(&dir), "a failed job changes nothing");
    drop(mcp);
    let _ = std::fs::remove_dir_all(&dir);
}
