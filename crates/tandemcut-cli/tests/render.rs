//! `tandemcut render`, `render status` and `render cancel` (#19), run as the real binary. The
//! tests that need a render to succeed run on macOS only, where the encoder is; the rest use
//! renders that fail and job records written by hand.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Scratch {
    fn jobs(&self) -> PathBuf {
        self.0.join(".film.tandem.jobs")
    }
}

/// A folder with `film.tandem.json`: 640 × 360 at 30 fps, `seconds` of captions in the DejaVu
/// font the libass bindings test with, and the `extra` assets.
fn project(name: &str, seconds: u32, extra: Value) -> Scratch {
    let dir = std::env::temp_dir().join(format!("tandemcut-render-{name}-{}", std::process::id()));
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

fn tandemcut(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn json_of(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(out)))
}

/// The files in the project's folder, the jobs folder left out.
fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != ".film.tandem.jobs" && n != "fonts")
        .collect();
    names.sort();
    names
}

/// A job record as `render` writes it.
fn record(id: &str, state: &str, pid: u32, error: Option<&str>) -> Value {
    json!({
        "id": id, "state": state, "percent": 40.0, "frame": 24, "frames": 60, "fps": 12.0,
        "eta_s": 3.0, "peak_rss_mb": 80.0, "output": "/tmp/film.mp4", "width": 640,
        "height": 360, "project": "/tmp/film.tandem.json", "rev": 4, "pid": pid,
        "started_at": "2026-12-14T10:00:00Z", "ended_at": null, "error": error
    })
}

fn write_record(p: &Scratch, job: &Value) {
    std::fs::create_dir_all(p.jobs()).unwrap();
    let id = job["id"].as_str().unwrap();
    std::fs::write(
        p.jobs().join(format!("{id}.json")),
        serde_json::to_string(job).unwrap(),
    )
    .unwrap();
}

/// The pid of a process that has ended.
fn dead_pid() -> u32 {
    let mut child = Command::new("true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

#[test]
fn a_failed_render_leaves_no_mp4_and_says_why() {
    let p = broken("failed");
    let out = tandemcut(&p.0, &["render"]);
    assert_eq!(out.status.code(), Some(5), "{}", text(&out));
    let said = text(&out);
    assert!(said.contains("failed"), "{said}");
    assert!(said.contains("gone.mp4"), "{said}");
    assert!(said.contains("Nothing was written to"), "{said}");
    assert_eq!(files(&p.0), ["film.tandem.json"]);

    let out = tandemcut(&p.0, &["render", "status", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    let job = json_of(&out);
    assert_eq!(job["state"], "failed");
    assert_eq!(job["rev"], 4);
    assert!(job["error"].as_str().unwrap().contains("gone.mp4"));
    assert!(job["ended_at"].is_string());
    // The current folder, as the binary reads it: on macOS the temp folder sits behind a link.
    let here = p.0.canonicalize().unwrap();
    assert_eq!(
        job["output"].as_str().unwrap(),
        here.join("film.mp4").to_str().unwrap()
    );

    // It let go of the project: the next render is not turned away.
    let out = tandemcut(&p.0, &["render", "--json", "-o", "other.mp4"]);
    assert_eq!(out.status.code(), Some(5));
    let last: Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).lines().last().unwrap()).unwrap();
    assert_eq!(last["state"], "failed");
    assert!(last["output"].as_str().unwrap().ends_with("/other.mp4"));
    assert_eq!(files(&p.0), ["film.tandem.json"]);
}

#[test]
fn a_detached_render_that_fails_reads_as_failed() {
    let p = broken("detached-failed");
    let out = tandemcut(&p.0, &["render", "--detach", "--json"]);
    let job = json_of(&out);
    let id = job["id"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + Duration::from_secs(20);
    let job = loop {
        let out = tandemcut(&p.0, &["render", "status", &id, "--json"]);
        assert!(out.status.success(), "{}", text(&out));
        let job = json_of(&out);
        if job["state"] != "queued" && job["state"] != "running" {
            break job;
        }
        assert!(Instant::now() < deadline, "still {job}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(job["state"], "failed", "{job}");
    assert!(job["error"].as_str().unwrap().contains("gone.mp4"));
    assert_ne!(job["pid"].as_u64(), Some(u64::from(std::process::id())));
    // The snapshot it rendered from is cleaned up with it.
    assert!(!p.jobs().join(format!("{id}.project.json")).exists());
    assert_eq!(files(&p.0), ["film.tandem.json"]);
}

/// Holds the project's render the way a render process does: an OS lock on `render.lock`,
/// with the job's ID in it.
fn hold(p: &Scratch, id: &str) -> std::fs::File {
    use std::io::Write as _;
    std::fs::create_dir_all(p.jobs()).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(p.jobs().join("render.lock"))
        .unwrap();
    file.try_lock().unwrap();
    file.write_all(id.as_bytes()).unwrap();
    file
}

#[test]
fn one_render_per_project() {
    let p = project("busy", 2, Value::Null);
    let lock = hold(&p, "j0000000000100001");
    write_record(&p, &record("j0000000000100001", "running", 1, None));

    for args in [&["render", "--json"][..], &["render", "--detach", "--json"]] {
        let out = tandemcut(&p.0, args);
        assert_eq!(out.status.code(), Some(3), "{args:?}: {}", text(&out));
        let error = json_of(&out);
        assert_eq!(error["ok"], false);
        assert_eq!(error["error"]["code"], "RENDER_BUSY");
        let message = error["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("tandemcut render cancel j0000000000100001"),
            "{message}"
        );
    }
    let out = tandemcut(&p.0, &["render", "status", "--json"]);
    assert_eq!(json_of(&out)["state"], "running");
    // The detached render that was turned away left nothing behind.
    let mut left: Vec<String> = std::fs::read_dir(p.jobs())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["j0000000000100001.json", "render.lock"]);

    // Once no process holds the lock, the job reads as killed and blocks nothing, whatever
    // the lock file and the record's pid say (pid 1 is always alive).
    drop(lock);
    let out = tandemcut(&p.0, &["render", "status", "--json"]);
    assert_eq!(json_of(&out)["state"], "failed");
    let out = tandemcut(&p.0, &["render"]);
    assert_ne!(out.status.code(), Some(3), "{}", text(&out));

    let out = tandemcut(&p.0, &["render", "-o", "x.mov"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        text(&out).contains("does not end in .mp4"),
        "{}",
        text(&out)
    );
}

#[test]
fn status_shows_the_newest_job_and_cancel_closes_a_killed_one() {
    let p = project("status", 2, Value::Null);
    let out = tandemcut(&p.0, &["render", "status"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out).contains("has no render jobs yet"),
        "{}",
        text(&out)
    );

    let mut done = record("j0000000000100001", "done", dead_pid(), None);
    done["percent"] = json!(100.0);
    done["ended_at"] = json!("2026-12-14T10:01:00Z");
    write_record(&p, &done);
    write_record(
        &p,
        &record("j0000000000200001", "running", dead_pid(), None),
    );

    // The newest job was killed: it reads as failed.
    let out = tandemcut(&p.0, &["render", "status", "--json"]);
    let job = json_of(&out);
    assert_eq!(job["id"], "j0000000000200001");
    assert_eq!(job["state"], "failed");
    assert!(job["error"].as_str().unwrap().contains("killed or crashed"));

    let out = tandemcut(&p.0, &["render", "status", "j0000000000100001"]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Job j0000000000100001: done. Wrote /tmp/film.mp4: 60 frames, peak memory 80 MB.\n\
         Rev 4 at 640x360 on the CPU, started 2026-12-14T10:00:00Z, ended 2026-12-14T10:01:00Z.\n"
    );

    let out = tandemcut(&p.0, &["render", "status", "j9"]);
    assert_eq!(out.status.code(), Some(1));
    let out = tandemcut(&p.0, &["render", "status", "../film"]);
    assert_eq!(out.status.code(), Some(1));

    let out = tandemcut(&p.0, &["render", "cancel", "j0000000000100001"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out).contains("has already ended (done)"),
        "{}",
        text(&out)
    );

    let out = tandemcut(&p.0, &["render", "cancel", "j0000000000200001", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(json_of(&out)["state"], "cancelled");
    let out = tandemcut(&p.0, &["render", "status", "j0000000000200001"]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).lines().next().unwrap(),
        "Job j0000000000200001: cancelled at 40.0%. Nothing was written to /tmp/film.mp4."
    );
}

/// A job started with --detach whose process has not written its record yet: only its
/// snapshot is there (#135).
#[test]
fn a_job_still_starting_is_queued_until_it_never_started() {
    let p = project("starting", 2, Value::Null);
    let mut done = record("j0000000000100001", "done", dead_pid(), None);
    done["ended_at"] = json!("2026-12-14T10:01:00Z");
    write_record(&p, &done);
    let id = "j0000000000200001";
    let snapshot = p.jobs().join(format!("{id}.project.json"));
    std::fs::write(&snapshot, "{}").unwrap();

    let out = tandemcut(&p.0, &["render", "status", id]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains(&format!("Job {id}: queued")),
        "{}",
        text(&out)
    );
    // Without an ID the newest job is the one still starting.
    let out = tandemcut(&p.0, &["render", "status", "--json"]);
    assert_eq!(json_of(&out), json!({"id": id, "state": "queued"}));

    let out = tandemcut(&p.0, &["render", "cancel", id]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("stops as it starts"), "{}", text(&out));
    let cancel = p.jobs().join(format!("{id}.cancel"));
    assert!(cancel.exists(), "the cancel waits for the job");

    // Past the cutoff (the CLI's 15 s wait and 30 s more) it never started.
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(46);
    std::fs::File::options()
        .write(true)
        .open(&snapshot)
        .unwrap()
        .set_modified(long_ago)
        .unwrap();
    let out = tandemcut(&p.0, &["render", "status", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    let job = json_of(&out);
    assert_eq!(job["id"], id);
    assert_eq!(job["state"], "failed");
    assert!(job["error"].as_str().unwrap().contains("never started"));
    let out = tandemcut(&p.0, &["render", "status", id]);
    assert!(text(&out).contains("never started"), "{}", text(&out));

    std::fs::remove_file(&cancel).unwrap();
    let out = tandemcut(&p.0, &["render", "cancel", id]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out).contains("never started") && text(&out).contains("nothing to cancel"),
        "{}",
        text(&out)
    );
    assert!(
        cancel.exists(),
        "it is asked to stop should it start after all"
    );
}

/// Renders that succeed need the macOS encoder.
#[cfg(target_os = "macos")]
mod on_macos {
    use super::*;

    #[test]
    fn a_render_writes_the_mp4_and_its_progress() {
        let p = project("foreground", 2, Value::Null);
        let out = tandemcut(&p.0, &["render", "--json", "--preset", "720p"]);
        assert!(out.status.success(), "{}", text(&out));
        let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["state"], "running");
        let last = lines.last().unwrap();
        assert_eq!(last["state"], "done");
        assert_eq!(last["percent"], 100.0);
        assert_eq!(last["frames"], 60);
        assert_eq!(
            (last["width"].clone(), last["height"].clone()),
            (json!(1280), json!(720))
        );
        assert!(last["peak_rss_mb"].as_f64().unwrap() > 0.0);
        assert_eq!(files(&p.0), ["film.mp4", "film.tandem.json"]);

        let out = tandemcut(&p.0, &["render", "-o", "again.mp4"]);
        assert!(out.status.success(), "{}", text(&out));
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(said.starts_with("Wrote "), "{said}");
        assert!(said.contains("again.mp4: 60 frames, 640x360"), "{said}");

        // The CPU when asked for; the record says which engine composed the layers.
        let out = tandemcut(
            &p.0,
            &["render", "-o", "cpu.mp4", "--engine", "cpu", "--json"],
        );
        assert!(out.status.success(), "{}", text(&out));
        let last: Value =
            serde_json::from_str(String::from_utf8_lossy(&out.stdout).lines().last().unwrap())
                .unwrap();
        assert_eq!(last["engine"], "cpu");
        // The GPU when asked for: where there is none, the job fails and says what to do.
        let out = tandemcut(&p.0, &["render", "-o", "gpu.mp4", "--engine", "gpu"]);
        if tandemcut_render::gpu_adapter().is_err() {
            assert_eq!(out.status.code(), Some(5), "{}", text(&out));
            assert!(text(&out).contains("use --engine cpu"), "{}", text(&out));
        } else {
            assert!(out.status.success(), "{}", text(&out));
            assert!(text(&out).contains("on the GPU"), "{}", text(&out));
        }
    }

    /// The background render sits in a process group of its own, so closing the terminal does
    /// not end it, and it renders the project as it was when it started.
    #[test]
    fn a_detached_render_runs_on_its_own_from_a_snapshot() {
        let p = project("detached", 3, Value::Null);
        let out = tandemcut(&p.0, &["render", "--detach"]);
        assert!(out.status.success(), "{}", text(&out));
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        let id = said
            .strip_prefix("Started job ")
            .and_then(|s| s.split(':').next())
            .unwrap_or_else(|| panic!("{said}"))
            .to_owned();
        assert!(
            said.contains(&format!("tandemcut render status {id}")),
            "{said}"
        );

        // An edit after the start changes nothing in the render: the last caption now ends
        // at 10 s, which would make 300 frames.
        let path = p.0.join("film.tandem.json");
        let text = std::fs::read_to_string(&path).unwrap();
        let edited = text.replace("\"end\": 3.0", "\"end\": 10.0");
        assert_ne!(edited, text);
        std::fs::write(&path, edited).unwrap();

        let deadline = Instant::now() + Duration::from_secs(60);
        let mut group_checked = false;
        let job = loop {
            let job = json_of(&tandemcut(&p.0, &["render", "status", &id, "--json"]));
            if job["state"] == "running" && !group_checked {
                let pid = job["pid"].as_u64().unwrap().to_string();
                let group = |pid: &str| {
                    let out = Command::new("ps")
                        .args(["-o", "pgid=", "-p", pid])
                        .output()
                        .unwrap();
                    String::from_utf8_lossy(&out.stdout).trim().to_owned()
                };
                let theirs = group(&pid);
                if !theirs.is_empty() {
                    assert_eq!(theirs, pid, "the render leads its own process group");
                    assert_ne!(theirs, group(&std::process::id().to_string()));
                    group_checked = true;
                }
            }
            if job["state"] == "done" || job["state"] == "failed" {
                break job;
            }
            assert!(Instant::now() < deadline, "still {job}");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(job["state"], "done", "{job}");
        assert_eq!(job["rev"], 4);
        assert_eq!(job["frames"], 90);
        assert!(p.0.join("film.mp4").exists());
    }

    /// Renders started together: exactly one runs, the others are busy.
    #[test]
    fn of_renders_started_together_one_runs() {
        let p = project("together", 60, Value::Null);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let (dir, barrier) = (p.0.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    tandemcut(&dir, &["render", "--json"]).status.code()
                })
            })
            .collect();
        let mut codes: Vec<Option<i32>> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        codes.sort();
        assert_eq!(codes, [Some(0), Some(3), Some(3), Some(3)]);
        assert_eq!(files(&p.0), ["film.mp4", "film.tandem.json"]);
    }

    #[test]
    fn a_cancelled_render_writes_nothing() {
        let p = project("cancel", 900, Value::Null);
        let out = tandemcut(&p.0, &["render", "--detach", "--json"]);
        let job = json_of(&out);
        assert_eq!(job["state"], "running", "{job}");
        let id = job["id"].as_str().unwrap().to_owned();
        std::thread::sleep(Duration::from_millis(500));

        let out = tandemcut(&p.0, &["render", "cancel", &id]);
        assert!(out.status.success(), "{}", text(&out));
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(said.contains(&format!("Job {id}: cancelled at")), "{said}");
        assert_eq!(files(&p.0), ["film.tandem.json"]);
        // It let go of the project.
        drop(hold(&p, "j_next"));

        let out = tandemcut(&p.0, &["render", "cancel", &id]);
        assert_eq!(out.status.code(), Some(1));
    }
}
