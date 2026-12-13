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

/// A project with one talking clip and one video track, in a fresh folder with an empty cache.
fn project_folder(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "tandemcut-cli-transcribe-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let project = serde_json::json!({
        "tandemcut": "0.1",
        "rev": 0,
        "settings": {"width": 1080, "height": 1920, "fps": 30, "sample_rate": 48000},
        "assets": [{"id": "a_talk", "kind": "video", "path": "talk.mov"}],
        "tracks": [{"id": "t_1", "kind": "video", "clips": [
            {"id": "c_1", "asset": "a_talk", "start": 0, "in": 0, "out": 5}
        ]}]
    });
    std::fs::write(dir.join("p.tandem.json"), project.to_string()).unwrap();
    dir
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

#[test]
fn a_wrong_clip_or_target_track_is_refused_before_any_download() {
    let dir = project_folder("refuse");
    let out = transcribe_in(&dir, &["--clip", "c_9"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("c_9"), "{}", stderr(&out));
    let out = transcribe_in(&dir, &["--clip", "c_1", "--into", "t_1"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("t_1"), "{}", stderr(&out));
    assert!(!dir.join("cache").exists(), "nothing may be downloaded");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cached_model_damaged_after_its_download_is_refused_with_the_fix() {
    let dir = project_folder("damaged");
    let models = dir.join("cache").join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("ggml-small-q5_1.bin"), b"cut short").unwrap();
    let out = transcribe_in(&dir, &["--clip", "c_1"]);
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("tandemcut models download small --force"),
        "{err}"
    );
    assert!(
        !err.contains("Downloading"),
        "a damaged file is reported, not fetched: {err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
