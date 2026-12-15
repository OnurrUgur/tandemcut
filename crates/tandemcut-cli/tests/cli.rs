//! Runs the real `tandemcut` binary in a scratch folder.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A fresh empty folder under the system temp dir, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("tandemcut-cli-{name}-{}", std::process::id()));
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

fn tandemcut(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn new_then_validate() {
    let dir = Scratch::new("new");
    let out = tandemcut(
        &dir.0,
        &["new", "film", "--preset", "square", "--fps", "25"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let text = std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap();
    // `$schema` comes first, so editors complete and check fields (#32).
    let schema_line = format!("{{\n  \"$schema\": \"{}\",\n", tandemcut_core::SCHEMA_URL);
    assert!(text.starts_with(&schema_line), "{text}");
    assert!(
        text.contains("\"width\": 1080,\n    \"height\": 1080"),
        "{text}"
    );
    assert!(text.contains("\"fps\": 25"), "{text}");
    assert!(text.ends_with("}\n"));

    // No file argument: finds the only project in the folder.
    let out = tandemcut(&dir.0, &["validate"]);
    assert!(out.status.success(), "{}", stdout(&out));
    assert!(stdout(&out).contains("film.tandem.json is valid."));

    let out = tandemcut(&dir.0, &["validate", "--json"]);
    assert!(out.status.success());
    assert_eq!(stdout(&out).trim(), "[]");

    // Refuses to overwrite, and leaves the file and the folder as they were.
    let out = tandemcut(&dir.0, &["new", "film"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("already exists"));
    assert_eq!(
        std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap(),
        text
    );
    let names: Vec<_> = std::fs::read_dir(&dir.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, ["film.tandem.json"], "no temporary file left behind");
}

#[test]
fn new_refuses_paths() {
    let dir = Scratch::new("new-paths");
    for name in ["../film", "sub/film", "sub\\film", "..", "."] {
        let out = tandemcut(&dir.0, &["new", name]);
        assert!(!out.status.success(), "{name}");
        assert!(
            stderr(&out).contains("not a plain name"),
            "{name}: {}",
            stderr(&out)
        );
    }
    assert!(!dir.0.parent().unwrap().join("film.tandem.json").exists());
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
}

#[test]
fn validate_reports_problems_with_exit_code_1() {
    let dir = Scratch::new("invalid");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tandemcut-core/tests/fixtures/invalid/clip-overlap.json");
    std::fs::copy(&fixture, dir.0.join("bad.tandem.json")).unwrap();

    let out = tandemcut(&dir.0, &["validate"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("$.tracks[0].clips[1].start: clip c_2 overlaps clip c_1"));
    assert!(stdout(&out).contains("has 1 problem."));

    let out = tandemcut(&dir.0, &["validate", "bad.tandem.json", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let issues: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(issues[0]["code"], "CLIP_OVERLAP");
    assert_eq!(issues[0]["path"], "$.tracks[0].clips[1].start");
}

#[test]
fn validate_needs_exactly_one_project() {
    let dir = Scratch::new("find");
    let out = tandemcut(&dir.0, &["validate"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("no *.tandem.json file in this folder"));

    tandemcut(&dir.0, &["new", "a"]);
    tandemcut(&dir.0, &["new", "b"]);
    let out = tandemcut(&dir.0, &["validate"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out)
            .contains("several project files in this folder (a.tandem.json, b.tandem.json)")
    );
}

#[test]
fn schema_matches_the_checked_in_file() {
    let dir = Scratch::new("schema");
    let out = tandemcut(&dir.0, &["schema"]);
    assert!(out.status.success());
    let file = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/tandemcut-0.1.schema.json"),
    )
    .unwrap();
    assert_eq!(stdout(&out), file);
}

#[test]
fn schema_url_points_at_the_checked_in_file() {
    let name = format!(
        "schema/tandemcut-{}.schema.json",
        tandemcut_core::FORMAT_VERSION
    );
    assert!(
        tandemcut_core::SCHEMA_URL.ends_with(&format!("/main/{name}")),
        "{}",
        tandemcut_core::SCHEMA_URL
    );
    assert!(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(&name)
            .exists()
    );
}

#[test]
fn completions_cover_commands_and_options() {
    let dir = Scratch::new("completions");
    for shell in ["bash", "zsh", "fish"] {
        let out = tandemcut(&dir.0, &["completions", shell]);
        assert!(out.status.success(), "{shell}: {}", stderr(&out));
        let script = stdout(&out);
        for word in ["clip", "split", "subs", "kind", "dry-run"] {
            assert!(script.contains(word), "{shell} completion lacks {word}");
        }
    }
    let out = tandemcut(&dir.0, &["completions", "tcsh"]);
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn help_has_examples() {
    let dir = Scratch::new("help");
    for cmd in ["new", "validate", "schema", "completions", "models"] {
        let out = tandemcut(&dir.0, &[cmd, "--help"]);
        assert!(stdout(&out).contains("Example"), "{cmd}: {}", stdout(&out));
    }
}

#[test]
fn mcp_serves_tools_over_stdio_and_logs_the_env_actor() {
    use std::io::{BufRead, BufReader, Write};

    let dir = Scratch::new("mcp");
    assert!(tandemcut(&dir.0, &["new", "film"]).status.success());
    let mut child = Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .arg("mcp")
        .current_dir(&dir.0)
        .env("TANDEMCUT_ACTOR", "agent:stdio-test")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut send = |message: serde_json::Value| writeln!(stdin, "{message}").unwrap();
    send(
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "someone", "version": "1"}}}),
    );
    send(serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    send(
        serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
        "name": "add_track", "arguments": {"track": {"kind": "text"}, "base": 0}}}),
    );
    let mut reply = |id: u64| loop {
        let line = lines.next().unwrap().unwrap();
        let message: serde_json::Value = serde_json::from_str(&line).unwrap();
        if message["id"] == id {
            return message;
        }
    };
    assert_eq!(reply(1)["result"]["serverInfo"]["name"], "tandemcut");
    let added = reply(2);
    assert_eq!(
        added["result"]["structuredContent"]["created_ids"][0],
        "t_1"
    );
    drop(stdin);
    assert!(child.wait().unwrap().success());
    let log = stdout(&tandemcut(&dir.0, &["log"]));
    assert!(log.contains("agent:stdio-test added track t_1"), "{log}");
}

#[test]
fn mcp_refuses_an_allowed_media_folder_that_does_not_exist() {
    let dir = Scratch::new("mcp-allow");
    let out = tandemcut(&dir.0, &["mcp", "--allow-media", "music"]);
    assert_eq!(out.status.code(), Some(1));
    let said = stderr(&out);
    assert!(said.contains("--allow-media"), "{said}");
    assert!(said.contains("no such folder"), "{said}");
}
