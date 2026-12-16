//! Demo 2 rehearsed (#125): the #33 scenario played call by call over MCP, the way an agent
//! would: a 45-second vertical video from three clips and a music file, with highlighted
//! captions, a title and music at 20% that fades out, rendered to MP4; then the person undoes the
//! title from the CLI. `tandemcut mcp` runs as the real binary, because its render tool starts
//! `tandemcut render`. The render needs the macOS encoder, so that step runs on macOS only. What
//! each step gave, and what an agent would trip over, is in `docs/demos/demo-2-rehearsal.md`.
//!
//! The media comes from `scripts/make-test-media.sh`; without the `ffmpeg` command this test says
//! so and passes.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// The fixture folder, made once per test run; `None` when the `ffmpeg` command is missing.
fn fixtures() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        if !has("ffmpeg") || !has("ffprobe") {
            eprintln!(
                "skipped: the ffmpeg or ffprobe command is not installed, so the test media \
                 cannot be made or measured (macOS: brew install ffmpeg)"
            );
            return None;
        }
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("demo2-test-media");
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/make-test-media.sh");
        let out = Command::new("sh").arg(&script).arg(&dir).output().unwrap();
        assert!(
            out.status.success(),
            "make-test-media.sh failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Some(dir)
    })
    .as_deref()
}

fn has(command: &str) -> bool {
    Command::new(command)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// The scenario's folder: the three clips and the music in `media/`, as a person would hand them
/// to the agent.
struct Scratch(PathBuf);

impl Scratch {
    fn new(media: &Path) -> Scratch {
        let dir = std::env::temp_dir().join(format!("tandemcut-demo2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("media")).unwrap();
        for name in [
            "demo-clip-1.mp4",
            "demo-clip-2.mp4",
            "demo-clip-3.mp4",
            "demo-music.m4a",
        ] {
            std::fs::copy(media.join(name), dir.join("media").join(name)).unwrap();
        }
        Scratch(dir)
    }

    /// Runs the CLI as the person does, in the folder: their changes are logged as `cli`.
    fn person(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_tandemcut"))
            .args(args)
            .current_dir(&self.0)
            .env_remove("TANDEMCUT_ACTOR")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "tandemcut {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

impl Drop for Scratch {
    /// Asks a render the test started to stop, and waits for it a little, so that nothing goes
    /// on writing in a folder that is gone, even after a failed step.
    fn drop(&mut self) {
        let jobs = self.0.join(".demo.tandem.jobs");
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

/// `tandemcut mcp` in a folder, after `initialize`, as a client without MCP tasks: the way Claude
/// Code connects.
struct Mcp {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    lines: std::sync::mpsc::Receiver<String>,
    next: u64,
}

impl Mcp {
    fn start(dir: &Path) -> Mcp {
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
        };
        mcp.request(
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "claude-code", "version": "1"}}),
        );
        mcp.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        mcp
    }

    fn send(&mut self, message: Value) {
        use std::io::Write;
        writeln!(self.stdin, "{message}").unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let line = self
                .lines
                .recv_timeout(Duration::from_secs(120))
                .unwrap_or_else(|e| panic!("no answer to {method}: {e}"));
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                assert!(message.get("error").is_none(), "{method}: {message}");
                return message["result"].clone();
            }
        }
    }

    /// Calls a tool that must succeed, and returns its result.
    fn ok(&mut self, tool: &str, args: Value) -> Value {
        let result = self.request("tools/call", json!({"name": tool, "arguments": args}));
        assert_ne!(result["isError"], true, "{tool} {args}: {result}");
        result
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn text(result: &Value) -> String {
    result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The JPEG a picture tool returned, still in base64.
fn jpeg(result: &Value) -> &str {
    result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["type"] == "image")
        .and_then(|c| {
            assert_eq!(c["mimeType"], "image/jpeg", "{c}");
            c["data"].as_str()
        })
        .unwrap_or_else(|| panic!("no picture in {result}"))
}

/// The gray levels of a picture or of a video's frame at `at`, scaled to `w` × `h`, through the
/// `ffmpeg` command.
fn gray(file: &Path, at: Option<f64>, w: u32, h: u32) -> Vec<u8> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
    if let Some(at) = at {
        cmd.args(["-ss", &at.to_string()]);
    }
    let out = cmd
        .arg("-i")
        .arg(file)
        .args(["-frames:v", "1", "-vf", &format!("scale={w}:{h}")])
        .args(["-f", "rawvideo", "-pix_fmt", "gray", "-"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout.len(), (w * h) as usize);
    out.stdout
}

/// Mean absolute difference of two gray pictures of width `w` over rows `rows`.
fn difference(a: &[u8], b: &[u8], w: usize, rows: std::ops::Range<usize>) -> f64 {
    let (a, b) = (
        &a[rows.start * w..rows.end * w],
        &b[rows.start * w..rows.end * w],
    );
    let sum: u64 = a
        .iter()
        .zip(b)
        .map(|(x, y)| u64::from(x.abs_diff(*y)))
        .sum();
    sum as f64 / a.len() as f64
}

/// A track of the project, by its ID.
fn track<'a>(project: &'a Value, id: &str) -> &'a Value {
    project["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id)
        .unwrap_or_else(|| panic!("no track {id}"))
}

/// The clips' IDs on a track, in timeline order, with their (start, end).
fn clips(project: &Value, track_id: &str) -> Vec<(String, f64, f64)> {
    let track = track(project, track_id);
    let mut clips: Vec<(String, f64, f64)> = track["clips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            let start = c["start"].as_f64().unwrap();
            let len = c["out"].as_f64().unwrap() - c["in"].as_f64().unwrap();
            (c["id"].as_str().unwrap().to_owned(), start, start + len)
        })
        .collect();
    clips.sort_by(|a, b| a.1.total_cmp(&b.1));
    clips
}

fn project_of(mcp: &mut Mcp) -> Value {
    serde_json::from_str(&text(&mcp.ok("get_project", json!({})))).unwrap()
}

/// The words of a caption, a word a third of a second, from `start`.
fn caption(start: f64, words: &str) -> Value {
    let words: Vec<Value> = words
        .split(' ')
        .enumerate()
        .map(|(i, w)| {
            let at = start + i as f64 / 3.0;
            json!({"text": w, "start": at, "end": at + 1.0 / 3.0})
        })
        .collect();
    let end = words.last().unwrap()["end"].as_f64().unwrap();
    let text = words
        .iter()
        .map(|w| w["text"].as_str().unwrap())
        .collect::<Vec<_>>()
        .join(" ");
    json!({"start": start, "end": end, "text": text, "words": words})
}

#[test]
fn demo_2_plays_end_to_end_over_mcp() {
    let Some(media) = fixtures() else { return };
    let p = Scratch::new(media);
    let mut mcp = Mcp::start(&p.0);

    // 1. A vertical project.
    let created = mcp.ok(
        "new_project",
        json!({"name": "demo", "preset": "vertical", "fps": 30}),
    );
    assert!(text(&created).contains("1080x1920"), "{created}");
    mcp.ok("set_settings", json!({"background": "#101014"}));

    // 2. The clips and the music, each on a track of its own kind.
    mcp.ok(
        "add_track",
        json!({"track": {"id": "t_main", "kind": "video"}}),
    );
    mcp.ok(
        "add_track",
        json!({"track": {"id": "t_music", "kind": "audio"}}),
    );
    let added = mcp.ok(
        "add_media",
        json!({"files": ["media/demo-clip-1.mp4", "media/demo-clip-2.mp4",
                         "media/demo-clip-3.mp4"], "track": "t_main"}),
    );
    // The reply already says how long each clip is (#151): the cut can be planned from it.
    let lengths: Vec<f64> = added["structuredContent"]["added"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["length"].as_f64())
        .collect();
    assert_eq!(lengths.len(), 3, "{added}");
    assert!(lengths.iter().all(|l| (l - 18.0).abs() < 0.1), "{added}");
    assert!(
        text(&added).contains("c_1 0:00.000–0:18."),
        "{}",
        text(&added)
    );
    mcp.ok(
        "add_media",
        json!({"files": ["media/demo-music.m4a"], "track": "t_music"}),
    );
    let project = project_of(&mut mcp);
    let placed = clips(&project, "t_main");
    assert_eq!(placed.len(), 3, "{project}");
    for (i, (_, start, end)) in placed.iter().enumerate() {
        assert!((start - 18.0 * i as f64).abs() < 0.05, "{placed:?}");
        assert!((end - start - 18.0).abs() < 0.1, "{placed:?}");
    }
    let [(c1, ..), (c2, ..), (c3, ..)] = &placed[..] else {
        unreachable!()
    };
    let (c1, c2, c3) = (c1.clone(), c2.clone(), c3.clone());
    let music = clips(&project, "t_music")[0].0.clone();

    // 3. The best 15 s of each clip, the third before the second: 45 s. One batch, so that the
    // moves never overlap in between.
    mcp.ok(
        "apply_batch",
        json!({"ops": [
            {"op": "trim_clip", "args": {"id": c1, "in": 1.5, "out": 16.5}},
            {"op": "trim_clip", "args": {"id": c2, "in": 2.0, "out": 17.0}},
            {"op": "trim_clip", "args": {"id": c3, "in": 0.0, "out": 15.0}},
            {"op": "move_clip", "args": {"id": c2, "start": 30.0}},
            {"op": "move_clip", "args": {"id": c3, "start": 15.0}},
            {"op": "trim_clip", "args": {"id": music, "in": 0.0, "out": 45.0}}
        ]}),
    );
    let project = project_of(&mut mcp);
    let order: Vec<(String, f64, f64)> = clips(&project, "t_main");
    assert_eq!(
        order.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
        [c1.as_str(), c3.as_str(), c2.as_str()],
        "{order:?}"
    );
    assert!((order[2].2 - 45.0).abs() < 0.01, "{order:?}");

    // 4. Captions with word times, in the bold-highlight look, by the preset's name.
    mcp.ok(
        "add_track",
        json!({"track": {"id": "t_subs", "kind": "subtitle"}}),
    );
    mcp.ok(
        "style_captions",
        json!({"track": "t_subs", "preset": "bold-highlight"}),
    );
    let captions = vec![
        caption(0.5, "three places in one day"),
        caption(15.5, "the bars mean the signal is fine"),
        caption(30.5, "and this is where it ends"),
    ];
    mcp.ok(
        "replace_captions",
        json!({"track": "t_subs", "captions": captions}),
    );
    let project = project_of(&mut mcp);
    let subs = track(&project, "t_subs");
    assert_eq!(subs["captions"].as_array().unwrap().len(), 3, "{subs}");
    assert_eq!(subs["style"]["highlight"], "#FFD400", "{subs}");
    assert_eq!(subs["style"]["max_chars"], 16, "{subs}");
    assert_eq!(subs["style"]["size"], 84, "{subs}");

    // 5. The title, on a text track above the clips.
    mcp.ok(
        "add_track",
        json!({"track": {"id": "t_title", "kind": "text"}}),
    );
    let titled = mcp.ok(
        "add_text",
        json!({"track": "t_title", "clip": {"id": "c_title", "text": "One day, three places",
            "start": 0, "duration": 4, "style": {"size": 110, "outline": 6},
            "position": {"x": 0.5, "y": 0.15}}}),
    );
    let title_rev = titled["structuredContent"]["rev"].as_u64().unwrap();

    // 6. Music at 20%, fading out over the last 3 s.
    mcp.ok(
        "set_clip",
        json!({"id": music, "volume": 0.2, "fade_out": 3.0}),
    );

    let project = project_of(&mut mcp);
    let music_clip = &track(&project, "t_music")["clips"][0];
    assert_eq!(music_clip["volume"], 0.2, "{music_clip}");
    assert_eq!(music_clip["fade_out"], 3.0, "{music_clip}");
    assert!(
        (clips(&project, "t_music")[0].2 - 45.0).abs() < 0.01,
        "{music_clip}"
    );

    let summary = text(&mcp.ok("summary", json!({})));
    assert!(summary.contains("0:45.000 long"), "{summary}");
    assert!(summary.contains("t_subs subtitle: 3 captions"), "{summary}");
    assert!(summary.contains("One day, three places"), "{summary}");

    // 7. Looking at the edit.
    let sheet = mcp.ok("contact_sheet", json!({"n": 9}));
    assert!(jpeg(&sheet).len() > 1000, "{sheet}");
    let frame = mcp.ok("preview_frame", json!({"time": 1.0}));
    assert!(jpeg(&frame).len() > 1000, "{frame}");
    assert!(text(&frame).contains("at 0:01.000"), "{frame}");

    // The person's view of the title's frame, before the undo.
    p.person(&[
        "frame",
        "--at",
        "1",
        "--width",
        "270",
        "-o",
        "with-title.jpg",
    ]);

    // 8. The render, over the MCP render tools.
    #[cfg(target_os = "macos")]
    let rendered = {
        let started = mcp.ok(
            "render_start",
            json!({"output": "demo.mp4", "preset": "1080p"}),
        );
        let job = started["structuredContent"]["job"]
            .as_str()
            .unwrap()
            .to_owned();
        let deadline = Instant::now() + Duration::from_secs(600);
        loop {
            let status = mcp.request(
                "tools/call",
                json!({"name": "render_status", "arguments": {"job": job}}),
            );
            assert_ne!(status["isError"], true, "{status}");
            let state = status["structuredContent"]["state"].as_str().unwrap();
            if state == "done" {
                break;
            }
            assert!(matches!(state, "queued" | "running"), "{status}");
            assert!(
                Instant::now() < deadline,
                "the render takes too long: {status}"
            );
            std::thread::sleep(Duration::from_millis(500));
        }
        let out = p.0.join("demo.mp4");
        let size = std::fs::metadata(&out).unwrap().len();
        assert!(size > 100_000, "{size} bytes");
        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration",
                "-of",
                "csv=p=0",
            ])
            .arg(&out)
            .output()
            .unwrap();
        let length: f64 = String::from_utf8_lossy(&probe.stdout)
            .trim()
            .parse()
            .unwrap();
        assert!((length - 45.0).abs() < 0.2, "{length} s");
        out
    };
    // 9. The person undoes the title from the CLI; the agent sees it gone.
    let undone = p.person(&["undo", "--rev", &title_rev.to_string()]);
    assert!(
        undone.contains(&format!("Undid #{title_rev}: removed clip c_title")),
        "{undone}"
    );
    let summary = text(&mcp.ok("summary", json!({})));
    assert!(!summary.contains("One day, three places"), "{summary}");
    let history = text(&mcp.ok("history", json!({"last": 3})));
    assert!(
        history.contains(&format!("cli undid #{title_rev}")),
        "{history}"
    );
    p.person(&[
        "frame",
        "--at",
        "1",
        "--width",
        "270",
        "-o",
        "without-title.jpg",
    ]);

    // The title shows in the frame where it was, and is gone after the undo: the top fifth of the
    // picture changes, the bottom half (the clip, and the first caption, the same in both) does
    // not.
    let (w, h) = (270, 480);
    let with = gray(&p.0.join("with-title.jpg"), None, w, h);
    let without = gray(&p.0.join("without-title.jpg"), None, w, h);
    let wu = w as usize;
    assert!(
        difference(&with, &without, wu, 40..110) > 5.0,
        "the title shows"
    );
    assert!(
        difference(&with, &without, wu, 240..480) < 2.0,
        "only the title changed"
    );

    // And the rendered file has it, at the same place.
    #[cfg(target_os = "macos")]
    {
        let frame = gray(&rendered, Some(1.0), w, h);
        let near_with = difference(&frame, &with, wu, 40..110);
        let near_without = difference(&frame, &without, wu, 40..110);
        assert!(
            near_with < near_without,
            "the render has the title: {near_with} vs {near_without}"
        );
    }
}
