//! `tandemcut summary` (#18), run as the real binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir =
            std::env::temp_dir().join(format!("tandemcut-summary-{name}-{}", std::process::id()));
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
        .env("TANDEMCUT_ACTOR", "agent:claude-code")
        .output()
        .unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = tandemcut(dir, args);
    assert!(
        out.status.success(),
        "{args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

const ASSETS: &str = r#"[
  {"op": "add_asset", "args": {"asset": {"id": "a_talk", "kind": "video", "path": "media/talk.mp4"}}},
  {"op": "add_asset", "args": {"asset": {"id": "a_logo", "kind": "image", "path": "media/logo.png"}}}
]"#;

const SRT: &str = "1\n00:00:00,200 --> 00:00:02,000\nBugün size uyku için üç\n\n2\n00:00:02,000 --> 00:00:04,500\nişe yarayan yöntemi anlatacağım\n";

/// A small project made through the CLI: a video and an image clip with gaps, a title, captions
/// and a marker.
fn sample(name: &str) -> Scratch {
    let dir = Scratch::new(name);
    let d = &dir.0;
    ok(d, &["new", "film", "--preset", "vertical"]);
    ok(d, &["track", "add", "--kind", "video", "--name", "Main"]);
    ok(d, &["track", "add", "--kind", "text"]);
    std::fs::write(d.join("assets.json"), ASSETS).unwrap();
    ok(d, &["apply", "assets.json"]);
    ok(
        d,
        &[
            "clip", "add", "--track", "t_1", "--asset", "a_talk", "--start", "0.5", "--in", "2",
            "--out", "12",
        ],
    );
    ok(
        d,
        &[
            "clip",
            "add",
            "--track",
            "t_1",
            "--asset",
            "a_logo",
            "--start",
            "12",
            "--duration",
            "3",
        ],
    );
    ok(
        d,
        &[
            "clip",
            "add",
            "--track",
            "t_2",
            "--text",
            "3 tips for better sleep, tested for a whole month",
            "--start",
            "0.5",
            "--duration",
            "2.5",
        ],
    );
    std::fs::write(d.join("s.srt"), SRT).unwrap();
    ok(d, &["subs", "import", "s.srt"]);
    ok(d, &["marker", "add", "--at", "5", "--label", "intro"]);
    dir
}

#[test]
fn text_snapshot() {
    let dir = sample("text");
    assert_eq!(
        ok(&dir.0, &["summary"]),
        "\
film.tandem.json: rev 10, 1080x1920, 30 fps, 0:15.000 long, 2 assets
t_1 video \"Main\": 2 clips
  c_1  video  0:00.500–0:10.500  media/talk.mp4 at 0:02.000–0:12.000
  c_2  image  0:12.000–0:15.000  media/logo.png
  gaps: 0:00.000–0:00.500, 0:10.500–0:12.000
t_2 text: 1 clip
  c_3  text   0:00.500–0:03.000  \"3 tips for better sleep, tested for a wh…\"
t_subs subtitle \"Subtitles\": 2 captions, 0:00.200–0:04.500, \"Bugün size uyku için üç işe yarayan yöntemi…\"
Markers: m_1 0:05.000 intro
Last changes:
  #5 agent:claude-code added clip c_1
  #6 agent:claude-code added clip c_2
  #7 agent:claude-code added text c_3
  #8–#9 agent:claude-code added track t_subs, and 1 more in the same command
  #10 agent:claude-code added marker m_1
"
    );
}

#[test]
fn json_snapshot() {
    let dir = sample("json");
    let mut v: Value = serde_json::from_str(&ok(&dir.0, &["summary", "--json"])).unwrap();
    // Times and session IDs change from run to run.
    for c in v["last_changes"].as_array_mut().unwrap() {
        let c = c.as_object_mut().unwrap();
        for key in ["at", "session", "batch"] {
            assert!(c.remove(key).is_some(), "{key}");
        }
    }
    assert_eq!(
        v,
        json!({
            "rev": 10, "width": 1080, "height": 1920, "fps": 30.0, "duration": 15.0, "assets": 2,
            "tracks": [
                {"id": "t_1", "kind": "video", "name": "Main",
                 "clips": [
                    {"id": "c_1", "kind": "video", "start": 0.5, "end": 10.5, "asset": "a_talk",
                     "path": "media/talk.mp4", "in": 2.0, "out": 12.0},
                    {"id": "c_2", "kind": "image", "start": 12.0, "end": 15.0, "asset": "a_logo",
                     "path": "media/logo.png"}],
                 "gaps": [{"start": 0.0, "end": 0.5}, {"start": 10.5, "end": 12.0}]},
                {"id": "t_2", "kind": "text",
                 "clips": [{"id": "c_3", "kind": "text", "start": 0.5, "end": 3.0,
                            "text": "3 tips for better sleep, tested for a whole month"}]},
                {"id": "t_subs", "kind": "subtitle", "name": "Subtitles",
                 "captions": {"count": 2, "start": 0.2, "end": 4.5,
                              "first_words": "Bugün size uyku için üç işe yarayan yöntemi…"}}
            ],
            "markers": [{"id": "m_1", "time": 5.0, "label": "intro"}],
            "last_changes": [
                {"rev": 5, "by": "agent:claude-code", "op": "add_clip", "summary": "added clip c_1", "changes": 1, "undone": false},
                {"rev": 6, "by": "agent:claude-code", "op": "add_clip", "summary": "added clip c_2", "changes": 1, "undone": false},
                {"rev": 7, "by": "agent:claude-code", "op": "add_text", "summary": "added text c_3", "changes": 1, "undone": false},
                {"rev": 9, "from": 8, "by": "agent:claude-code", "op": "add_track", "summary": "added track t_subs", "changes": 2, "undone": false},
                {"rev": 10, "by": "agent:claude-code", "op": "add_marker", "summary": "added marker m_1", "changes": 1, "undone": false}
            ]
        })
    );
}

/// A project with `n` back-to-back 2-second clips on one video track, written by hand (no log).
fn long_project(dir: &Path, n: usize) {
    let clips: Vec<Value> = (0..n)
        .map(|i| {
            json!({"id": format!("c_{}", i + 1), "asset": "a_talk", "start": i as f64 * 2.0,
                   "in": i as f64 * 2.0, "out": i as f64 * 2.0 + 2.0})
        })
        .collect();
    let project = json!({
        "tandemcut": "0.1", "rev": 0,
        "settings": {"width": 1920, "height": 1080, "fps": 30},
        "assets": [{"id": "a_talk", "kind": "video", "path": "talk.mp4"}],
        "tracks": [{"id": "t_1", "kind": "video", "clips": clips}]
    });
    std::fs::write(
        dir.join("long.tandem.json"),
        serde_json::to_string_pretty(&project).unwrap(),
    )
    .unwrap();
}

#[test]
fn fifty_clips_fit_in_sixty_lines() {
    let dir = Scratch::new("long");
    long_project(&dir.0, 50);
    let text = ok(&dir.0, &["summary"]);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.len() <= 60, "{} lines:\n{text}", lines.len());
    assert_eq!(lines[1], "t_1 video: 50 clips");
    assert!(
        text.contains(
            "  … 11 more clips, 0:40.000–1:02.000 (all of them: tandemcut summary --json)\n"
        ),
        "{text}"
    );
    assert!(text.contains("  c_50  video  1:38.000–1:40.000"), "{text}");
    assert!(text.ends_with("No changes logged yet.\n"), "{text}");

    let v: Value = serde_json::from_str(&ok(&dir.0, &["summary", "--json"])).unwrap();
    assert_eq!(v["tracks"][0]["clips"].as_array().unwrap().len(), 50);
}

/// The summary also reads a project that does not validate, and points at the overlap.
#[test]
fn overlaps_are_shown_even_in_an_invalid_file() {
    let dir = Scratch::new("overlap");
    long_project(&dir.0, 3);
    let path = dir.0.join("long.tandem.json");
    let text = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\"start\": 4.0", "\"start\": 3.5");
    std::fs::write(&path, text).unwrap();
    let out = ok(&dir.0, &["summary"]);
    assert!(
        out.contains("  overlap: c_2 and c_3 at 0:03.500–0:04.000\n"),
        "{out}"
    );
}

#[test]
fn an_unreadable_file_exits_with_1() {
    let dir = Scratch::new("broken");
    std::fs::write(dir.0.join("x.tandem.json"), "{ not json").unwrap();
    let out = tandemcut(&dir.0, &["summary"]);
    assert_eq!(out.status.code(), Some(1));
}

/// One `apply` of many operations is one undo step, and one line (#18).
#[test]
fn one_command_of_many_changes_is_one_line() {
    let dir = sample("batch");
    let markers: Vec<Value> = (0..20)
        .map(|i| json!({"op": "add_marker", "args": {"marker": {"time": 6 + i}}}))
        .collect();
    std::fs::write(
        dir.0.join("markers.json"),
        serde_json::to_string(&markers).unwrap(),
    )
    .unwrap();
    ok(&dir.0, &["apply", "markers.json"]);
    ok(&dir.0, &["undo", "--rev", "30"]);
    let text = ok(&dir.0, &["summary"]);
    let last: Vec<&str> = text.lines().skip_while(|l| *l != "Last changes:").collect();
    assert_eq!(
        last,
        [
            "Last changes:",
            "  #7 agent:claude-code added text c_3",
            "  #8–#9 agent:claude-code added track t_subs, and 1 more in the same command",
            "  #10 agent:claude-code added marker m_1",
            "  #11–#30 agent:claude-code added marker m_2, and 19 more in the same command  \
             (partly undone)",
            "  #31 agent:claude-code undid #30: removed marker m_21",
        ],
        "{text}"
    );
}

/// A hand edit that is not logged yet is named on the second line, and so is the first problem
/// when the edit makes the file invalid (#18). The summary itself logs nothing.
#[test]
fn a_hand_edit_not_logged_yet_is_named() {
    let dir = sample("hand-edit");
    let path = dir.0.join("film.tandem.json");
    let log = dir.0.join("film.tandem.log.jsonl");
    let clean = ok(&dir.0, &["summary"]);
    assert!(!clean.contains("by hand"), "{clean}");

    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("\"intro\"", "\"opening\"")).unwrap();
    let before = std::fs::read_to_string(&log).unwrap();
    let out = ok(&dir.0, &["summary"]);
    assert_eq!(
        out.lines().nth(1),
        Some("Edited by hand since rev 10, not logged yet: the next change logs it."),
        "{out}"
    );
    assert!(out.contains("Markers: m_1 0:05.000 opening"), "{out}");
    let v: Value = serde_json::from_str(&ok(&dir.0, &["summary", "--json"])).unwrap();
    assert_eq!(v["hand_edit"], json!({"since": 10}));

    std::fs::write(&path, text.replace("\"out\": 12", "\"out\": 1")).unwrap();
    let out = ok(&dir.0, &["summary"]);
    let second = out.lines().nth(1).unwrap();
    assert!(
        second.starts_with(
            "Edited by hand since rev 10 and invalid, so every change is refused until it is \
             fixed: $.tracks[0].clips[0]"
        ),
        "{out}"
    );
    assert_eq!(std::fs::read_to_string(&log).unwrap(), before);
}
