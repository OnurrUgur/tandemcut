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
