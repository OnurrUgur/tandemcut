//! `tandemcut probe` and `tandemcut add` (#9), run as the real binary on the fixtures
//! `scripts/make-test-media.sh` makes. Without the `ffmpeg` command the fixtures cannot be made,
//! and these tests say so and pass.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

use serde_json::{Value, json};

/// The fixture folder, made once per test run; `None` when the `ffmpeg` command is missing.
fn fixtures() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let has_ffmpeg = Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !has_ffmpeg {
            eprintln!(
                "skipped: the ffmpeg command is not installed, so the test media cannot be made \
                 (macOS: brew install ffmpeg)"
            );
            return None;
        }
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-test-media");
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

/// A folder with an empty project `film.tandem.json`, a video track `t_1`, an audio track `t_2`,
/// the fixtures in `media/` and a probe cache of its own in `cache/`.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str, media: &Path) -> Scratch {
        let dir = std::env::temp_dir().join(format!("tandemcut-add-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("media")).unwrap();
        for entry in std::fs::read_dir(media).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), dir.join("media").join(entry.file_name())).unwrap();
        }
        let s = Scratch(dir);
        s.ok(&["new", "film"]);
        s.ok(&["track", "add", "--kind", "video"]);
        s.ok(&["track", "add", "--kind", "audio"]);
        s
    }

    fn run(&self, args: &[&str], actor: Option<&str>) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tandemcut"));
        cmd.args(args)
            .current_dir(&self.0)
            .env("TANDEMCUT_CACHE_DIR", self.0.join("cache"))
            .env_remove("TANDEMCUT_ACTOR")
            .env_remove("TANDEMCUT_SESSION");
        if let Some(a) = actor {
            cmd.env("TANDEMCUT_ACTOR", a);
        }
        cmd.output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args, None);
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn project(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.0.join("film.tandem.json")).unwrap())
            .unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn add_puts_files_on_a_track_through_logged_operations() {
    let Some(media) = fixtures() else { return };
    let s = Scratch::new("track", media);
    let out = s.run(
        &[
            "add",
            "media/video.mp4",
            "media/image.png",
            "--to-track",
            "t_1",
            "--json",
        ],
        Some("agent:test"),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let printed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        printed["created_ids"],
        json!(["a_video", "c_1", "a_image", "c_2"])
    );

    let project = s.project();
    assert_eq!(
        project["assets"],
        json!([
            {"id": "a_video", "kind": "video", "path": "media/video.mp4"},
            {"id": "a_image", "kind": "image", "path": "media/image.png"}
        ])
    );
    assert_eq!(
        project["tracks"][0]["clips"],
        json!([
            {"id": "c_1", "asset": "a_video", "start": 0, "in": 0, "out": 3},
            {"id": "c_2", "asset": "a_image", "start": 3, "duration": 5}
        ])
    );

    // One batch, signed by the agent.
    let log: Value = serde_json::from_str(&s.ok(&["log", "--json"])).unwrap();
    let added: Vec<&Value> = log.as_array().unwrap().iter().skip(2).collect();
    assert_eq!(added.len(), 4);
    assert!(added.iter().all(|r| r["by"] == "agent:test"));
    assert!(added.iter().all(|r| r["batch"] == added[0]["batch"]));
    let ops: Vec<&str> = added.iter().map(|r| r["op"].as_str().unwrap()).collect();
    assert_eq!(ops, ["add_asset", "add_clip", "add_asset", "add_clip"]);

    // One undo step takes all of it back.
    s.ok(&["undo"]);
    assert_eq!(s.project()["assets"], json!([]));
}

#[test]
fn add_names_assets_from_the_file_and_never_twice() {
    let Some(media) = fixtures() else { return };
    let s = Scratch::new("ids", media);
    assert_eq!(
        s.ok(&["add", "media/audio.wav"]),
        "Added asset a_audio (rev 3).\n"
    );
    assert_eq!(
        s.ok(&[
            "add",
            "media/audio.wav",
            "media/audio.m4a",
            "--to-track",
            "t_2",
            "--at",
            "1"
        ]),
        "Added assets a_audio_2, a_audio_3 and clips c_1, c_2 on t_2 (rev 7).\n"
    );
    let clips = &s.project()["tracks"][1]["clips"];
    assert_eq!(clips[0]["start"], json!(1));
    assert_eq!(clips[1]["start"], json!(3));

    // An ID removed from the project stays taken, because the log still names it.
    s.ok(&["undo"]);
    assert_eq!(
        s.ok(&["add", "media/audio.m4a", "--id", "music"]),
        "Added asset music (rev 12).\n"
    );
    assert_eq!(
        s.ok(&["add", "media/audio.m4a"]),
        "Added asset a_audio_4 (rev 13).\n"
    );
}

#[test]
fn add_refuses_what_cannot_go_on_the_track() {
    let Some(media) = fixtures() else { return };
    let s = Scratch::new("refuse", media);
    let out = s.run(&["add", "media/audio.wav", "--to-track", "t_1"], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "error: media/audio.wav is audio and t_1 is a video track; put it on an audio track\n"
    );
    let out = s.run(
        &["add", "media/video.mp4", "media/audio.wav", "--id", "x"],
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    let out = s.run(&["add", "media/missing.mp4"], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(s.project()["assets"], json!([]));
}

#[test]
fn probe_prints_the_info_and_the_second_read_comes_from_the_cache() {
    let Some(media) = fixtures() else { return };
    let s = Scratch::new("probe", media);
    assert_eq!(
        s.ok(&["probe", "media/video-rotated.mp4"]),
        "media/video-rotated.mp4: video\n  length 0:03.000\n  size 360x640 as shown (turned 90°)\n  frame rate 30 fps\n  video h264, yuv420p\n  audio aac, 2 channels, 48000 Hz\n"
    );
    let first: Value =
        serde_json::from_str(&s.ok(&["probe", "media/video.mp4", "--json"])).unwrap();
    assert_eq!(first["kind"], "video");
    assert_eq!(first["width"], 640);
    assert_eq!(first["has_audio"], true);
    let cached = std::fs::read_dir(s.0.join("cache/probe")).unwrap().count();
    assert_eq!(cached, 2, "one cache file for each probed file");
    let second: Value =
        serde_json::from_str(&s.ok(&["probe", "media/video.mp4", "--json"])).unwrap();
    assert_eq!(first, second);
    assert_eq!(
        std::fs::read_dir(s.0.join("cache/probe")).unwrap().count(),
        cached
    );
}

/// The notes in the scratch folder's preview cache, once there are `count` of them, waiting up
/// to 30 seconds for the background process that writes them.
fn preview_notes(s: &Scratch, count: usize) -> Vec<Value> {
    let dir = s.0.join("cache/preview");
    for _ in 0..300 {
        let notes: Vec<Value> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|e| e == "json"))
            .filter_map(|path| serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok())
            .collect();
        if notes.len() >= count {
            return notes;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("no preview note after 30 seconds in {}", dir.display());
}

#[test]
fn add_starts_the_preview_copies_of_videos_in_the_background() {
    let Some(media) = fixtures() else { return };
    let s = Scratch::new("preview", media);
    s.ok(&["add", "media/index-long-gop.mp4", "media/audio.wav"]);
    // The long-gap fixture is small, so its gap holds little decoding: the note says it needs
    // no copy (#122). The audio file gets no note at all.
    let notes = preview_notes(&s, 1);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(notes[0]["needed"], false);
    // A second add of the same file starts nothing new: its note is there.
    s.ok(&["add", "media/index-long-gop.mp4"]);
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(preview_notes(&s, 1).len(), 1);
}
