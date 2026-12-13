//! `tandemcut models` against a scratch cache folder. No network: nothing here downloads.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A fresh empty folder under the system temp dir, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!(
            "tandemcut-cli-models-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs `tandemcut models <args>` with the cache under `cache`.
fn models(cache: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .arg("models")
        .args(args)
        .env("TANDEMCUT_CACHE_DIR", cache)
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn list_shows_every_model_in_the_cache_folder() {
    let cache = Scratch::new("list");
    let out = models(&cache.0, &["list"]);
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(
        text.contains(&cache.0.join("models").display().to_string()),
        "{text}"
    );
    for name in ["base", "small", "medium", "silero-v5.1.2"] {
        assert!(text.contains(name), "{name} missing: {text}");
    }
    assert!(text.contains("not downloaded, default"), "{text}");
}

#[test]
fn list_json_names_the_folder_files_and_hashes() {
    let cache = Scratch::new("json");
    let out = models(&cache.0, &["list", "--json"]);
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(
        v["folder"].as_str().unwrap(),
        cache.0.join("models").to_str().unwrap()
    );
    let list = v["models"].as_array().unwrap();
    assert_eq!(list.len(), 4);
    let small = list.iter().find(|m| m["name"] == "small").unwrap();
    assert_eq!(small["default"], true);
    assert_eq!(small["downloaded"], false);
    assert_eq!(small["file"], "ggml-small-q5_1.bin");
    assert_eq!(small["sha256"].as_str().unwrap().len(), 64);
    assert!(small.get("hash_ok").is_none());
}

#[test]
fn list_check_flags_a_file_that_does_not_match_with_exit_code_2() {
    let cache = Scratch::new("check");
    let dir = cache.0.join("models");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("ggml-base-q5_1.bin"), b"not the model").unwrap();

    let plain = models(&cache.0, &["list"]);
    assert!(plain.status.success());
    assert!(stdout(&plain).contains("downloaded"));

    let out = models(&cache.0, &["list", "--check", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    let base = v["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "base")
        .unwrap();
    assert_eq!(base["downloaded"], true);
    assert_eq!(base["hash_ok"], false);
}

#[test]
fn download_refuses_an_unknown_model_with_exit_code_1() {
    let cache = Scratch::new("unknown");
    let out = models(&cache.0, &["download", "huge"]);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no model called \"huge\""), "{err}");
    assert!(!cache.0.join("models").exists());
}

#[test]
fn download_keeps_a_file_already_there() {
    let cache = Scratch::new("present");
    let dir = cache.0.join("models");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("ggml-small-q5_1.bin"), b"placeholder").unwrap();
    let out = models(&cache.0, &["download", "small"]);
    assert!(out.status.success());
    assert!(
        stdout(&out).contains("already downloaded"),
        "{}",
        stdout(&out)
    );
}
