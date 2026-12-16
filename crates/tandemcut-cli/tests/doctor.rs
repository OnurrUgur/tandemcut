//! `tandemcut doctor` reports each check, fails only on a failure, and writes nothing (#128).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use tandemcut_whisper::models;

/// A fresh empty folder under the system temp dir, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir =
            std::env::temp_dir().join(format!("tandemcut-doctor-{name}-{}", std::process::id()));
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

fn doctor(cache: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .arg("doctor")
        .args(args)
        .env("TANDEMCUT_CACHE_DIR", cache)
        .output()
        .unwrap()
}

fn report(cache: &Path) -> (Value, Output) {
    let out = doctor(cache, &["--json"]);
    let report = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
    (report, out)
}

fn check<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no check {name}: {report:#}"))
}

/// Every file under `dir`, so a test can tell nothing was written.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        if entry.file_type().unwrap().is_dir() {
            all.extend(files(&entry.path()));
        } else {
            all.push(entry.path());
        }
    }
    all.sort();
    all
}

#[test]
fn reports_every_check_and_exits_by_failures_alone() {
    let cache = Scratch::new("report");
    let (report, out) = report(&cache.0);
    let checks = report["checks"].as_array().unwrap();
    for name in [
        "system",
        "ffmpeg",
        "ffmpeg license",
        "decoders",
        "encoders",
        "muxers",
        "heic grids",
        "libass",
        "whisper.cpp",
        "model small",
        "cache",
        "preview copies",
        "disk space",
    ] {
        check(&report, name);
    }
    for c in checks {
        assert!(
            ["ok", "warn", "fail"].contains(&c["status"].as_str().unwrap()),
            "{c}"
        );
        if c["status"] != "ok" {
            assert!(
                c["fix"].is_string(),
                "a warning or failure says what to do: {c}"
            );
        }
    }
    let failed = checks.iter().any(|c| c["status"] == "fail");
    assert_eq!(report["ok"], !failed);
    assert_eq!(out.status.code(), Some(if failed { 1 } else { 0 }));
    assert_eq!(check(&report, "muxers")["status"], "ok");

    // A model transcribe needs that is not downloaded is a warning, one it may need later is
    // fine, and the empty cache is fine.
    let small = check(&report, "model small");
    assert_eq!(small["status"], "warn", "{small}");
    assert_eq!(small["fix"], "tandemcut models download small");
    assert_eq!(check(&report, "model base")["status"], "ok");
    assert_eq!(check(&report, "cache")["data"]["bytes"], 0);
    assert_eq!(check(&report, "preview copies")["status"], "ok");

    // It wrote nothing, not even a folder.
    assert_eq!(files(&cache.0), Vec::<PathBuf>::new());
    assert_eq!(std::fs::read_dir(&cache.0).unwrap().count(), 0);
}

#[test]
fn a_model_file_that_changed_fails() {
    let cache = Scratch::new("changed");
    let model = models::find(models::DEFAULT).unwrap();
    std::fs::create_dir_all(cache.0.join("models")).unwrap();
    std::fs::write(cache.0.join("models").join(model.file), "not the model").unwrap();
    let (report, out) = report(&cache.0);
    let small = check(&report, &format!("model {}", model.name));
    assert_eq!(small["status"], "fail", "{small}");
    assert!(
        small["detail"]
            .as_str()
            .unwrap()
            .contains("SHA-256 does not match"),
        "{small}"
    );
    assert_eq!(
        small["fix"],
        format!("tandemcut models download {} --force", model.name)
    );
    assert_eq!(report["ok"], false);
    assert_eq!(out.status.code(), Some(1));

    // The plain report says the same on one line, with what to do under it.
    let out = doctor(&cache.0, &[]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(&format!(
            "fail  model {}: downloaded, but the file changed since",
            model.name
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "\n      tandemcut models download {} --force\n",
            model.name
        )),
        "{text}"
    );
    assert_eq!(out.status.code(), Some(1));
}
