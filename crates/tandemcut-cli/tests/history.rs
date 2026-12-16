//! `tandemcut log`, `undo` and `redo` (#24), run as the real binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir =
            std::env::temp_dir().join(format!("tandemcut-history-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    /// An empty horizontal project with two assets and one video track `t_1`, at rev 3.
    fn project(name: &str) -> Scratch {
        let dir = Scratch::new(name);
        ok(&dir.0, &["new", "film", "--preset", "horizontal"]);
        ok(
            &dir.0,
            &["track", "add", "--kind", "video", "--name", "Main"],
        );
        std::fs::write(dir.0.join("assets.json"), ASSETS).unwrap();
        ok(&dir.0, &["apply", "assets.json"]);
        dir
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const ASSETS: &str = r#"[
  {"op": "add_asset", "args": {"asset": {"id": "a_talk", "kind": "video", "path": "media/talk.mp4"}}},
  {"op": "add_asset", "args": {"asset": {"id": "a_music", "kind": "audio", "path": "media/music.mp3"}}}
]"#;

fn tandemcut_env(dir: &Path, args: &[&str], actor: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tandemcut"));
    cmd.args(args)
        .current_dir(dir)
        .env_remove("TANDEMCUT_ACTOR");
    if let Some(a) = actor {
        cmd.env("TANDEMCUT_ACTOR", a);
    }
    cmd.output().unwrap()
}

fn tandemcut(dir: &Path, args: &[&str]) -> Output {
    tandemcut_env(dir, args, None)
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = tandemcut(dir, args);
    assert!(
        out.status.success(),
        "{args:?}: {}{}",
        stdout(&out),
        stderr(&out)
    );
    stdout(&out)
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn json_out(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}{}", stdout(o), stderr(o)))
}

const AGENT: Option<&str> = Some("agent:claude-code");

/// `tandemcut log` without the times, which change from run to run.
fn log_without_times(dir: &Path) -> Vec<String> {
    ok(dir, &["log"])
        .lines()
        .map(|line| {
            let mut parts = line.splitn(3, ' ');
            let (rev, _time, rest) = (parts.next().unwrap(), parts.next(), parts.next().unwrap());
            format!("{rev} {rest}")
        })
        .collect()
}

#[test]
fn undo_an_agent_change_then_redo_it() {
    let dir = Scratch::project("undo");
    let out = tandemcut_env(
        &dir.0,
        &[
            "clip", "add", "--track", "t_1", "--asset", "a_talk", "--in", "0", "--out", "10",
        ],
        AGENT,
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let out = tandemcut_env(&dir.0, &["clip", "trim", "c_1", "--out", "8"], AGENT);
    assert!(out.status.success(), "{}", stderr(&out));
    ok(&dir.0, &["marker", "add", "--at", "1", "--label", "intro"]);

    assert_eq!(
        ok(&dir.0, &["undo", "--by", "agent"]),
        "Undid #5: trimmed c_1 (out 8 → 10). Now at rev 7.\n"
    );
    assert_eq!(
        ok(&dir.0, &["redo"]),
        "Redid #5: trimmed c_1 (out 10 → 8). Now at rev 8.\n"
    );
    assert_eq!(
        log_without_times(&dir.0)[3..],
        [
            "#4 agent:claude-code added clip c_1",
            "#5 agent:claude-code trimmed c_1 (out 10 → 8)",
            "#6 cli added marker m_1",
            "#7 cli undid #5: trimmed c_1 (out 8 → 10)  (undone)",
            "#8 cli redid #5: trimmed c_1 (out 10 → 8)",
        ]
    );
    let only_agent = ok(&dir.0, &["log", "--by", "agent:claude-code", "--last", "1"]);
    assert!(
        only_agent.ends_with("agent:claude-code trimmed c_1 (out 10 → 8)\n"),
        "{only_agent}"
    );
}

#[test]
fn undo_after_a_later_change_to_the_same_field_exits_with_3() {
    let dir = Scratch::project("conflict");
    tandemcut_env(
        &dir.0,
        &[
            "clip", "add", "--track", "t_1", "--asset", "a_talk", "--in", "0", "--out", "10",
        ],
        AGENT,
    );
    tandemcut_env(&dir.0, &["clip", "set", "c_1", "--opacity", "0.5"], AGENT);
    ok(&dir.0, &["clip", "set", "c_1", "--opacity", "0.8"]);
    let before = std::fs::read(dir.0.join("film.tandem.json")).unwrap();

    let out = tandemcut(&dir.0, &["undo", "--by", "agent"]);
    assert_eq!(out.status.code(), Some(3));
    let err = stderr(&out);
    assert!(
        err.starts_with("error: conflict: a later change touched the same things\n"),
        "{err}"
    );
    assert!(
        err.contains("  clips.c_1.opacity: undo expects 0.5, the file now has 0.8\n"),
        "{err}"
    );
    assert!(
        err.ends_with("Nothing was changed. Undo #6 first, or keep both.\n"),
        "{err}"
    );
    assert_eq!(
        std::fs::read(dir.0.join("film.tandem.json")).unwrap(),
        before
    );

    let out = tandemcut(&dir.0, &["undo", "--by", "agent", "--json"]);
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(json_out(&out)["error"]["code"], "CONFLICT");
}

#[test]
fn undo_a_whole_agent_session() {
    let dir = Scratch::project("session");
    // An agent connection is one session; `apply` runs it as one CLI process here.
    std::fs::write(
        dir.0.join("ops.json"),
        r#"[{"op": "add_marker", "args": {"marker": {"time": 1}}}, {"op": "add_marker", "args": {"marker": {"time": 2}}}]"#,
    )
    .unwrap();
    let out = tandemcut_env(&dir.0, &["apply", "ops.json"], AGENT);
    assert!(out.status.success(), "{}", stderr(&out));
    let log = json_out(&tandemcut(&dir.0, &["log", "--json", "--last", "1"]));
    let session = log[0]["session"].as_str().unwrap().to_owned();

    let out = tandemcut(&dir.0, &["undo", "--session", &session, "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let result = json_out(&out);
    assert_eq!(result["ok"], true);
    assert_eq!(result["rev"], 7);
    let undone: Vec<&str> = result["undone"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["summary"].as_str().unwrap())
        .collect();
    assert_eq!(
        undone,
        [
            "undid #5: removed marker m_2",
            "undid #4: removed marker m_1"
        ]
    );

    let out = tandemcut(&dir.0, &["undo", "--session", &session]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr(&out),
        "error: that change was already undone
"
    );
}

/// A hand edit of the JSON is logged by the next command as one direct edit, and `undo` puts the
/// file back exactly (#25).
#[test]
fn a_hand_edit_is_logged_and_can_be_undone() {
    let dir = Scratch::project("hand-edit");
    let file = dir.0.join("film.tandem.json");
    let before = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, before.replace("\"Main\"", "\"Interview\"")).unwrap();

    // Any command that opens the project logs the edit first; `undo` then takes it back.
    assert_eq!(
        ok(&dir.0, &["undo"]),
        "Undid #4: edited the file directly (1 change). Now at rev 5.\n"
    );
    assert_eq!(
        log_without_times(&dir.0)[3..],
        [
            "#4 external edited the file directly (1 change)  (undone)",
            "#5 cli undid #4: edited the file directly (1 change)",
        ]
    );
    let after = std::fs::read_to_string(&file).unwrap();
    let rev = |text: &str| -> Value {
        let mut v: Value = serde_json::from_str(text).unwrap();
        v.as_object_mut().unwrap().remove("rev");
        v.as_object_mut().unwrap().remove("head");
        v
    };
    assert_eq!(rev(&after), rev(&before));
    assert!(after.contains("\"name\": \"Main\""), "{after}");
}

/// A hand edit that breaks the project is reported with its problems and exit code 2; nothing is
/// logged or written until it is fixed.
#[test]
fn an_invalid_hand_edit_exits_with_2() {
    let dir = Scratch::project("hand-edit-invalid");
    let file = dir.0.join("film.tandem.json");
    let before = std::fs::read_to_string(&file).unwrap();
    let broken = before.replace("\"fps\": 30", "\"fps\": -1");
    assert_ne!(broken, before);
    std::fs::write(&file, &broken).unwrap();

    let out = tandemcut(&dir.0, &["marker", "add", "--at", "1", "--label", "intro"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(
        stderr(&out).starts_with(
            "error: the file was edited directly and is now invalid; fix it, then try again:\n"
        ),
        "{}",
        stderr(&out)
    );
    assert!(stderr(&out).contains("fps"), "{}", stderr(&out));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);
    let json = json_out(&tandemcut(
        &dir.0,
        &["marker", "add", "--at", "1", "--label", "intro", "--json"],
    ));
    assert_eq!(json["error"]["code"], "EDITED_INVALID");

    std::fs::write(&file, &before).unwrap();
    ok(&dir.0, &["marker", "add", "--at", "1", "--label", "intro"]);
}

/// A hand edit of a locked track exits with 4 at the next command, names the track and what
/// changed, logs nothing and leaves the file as it is; unlocking by hand still works (#104).
#[test]
fn a_hand_edit_of_a_locked_track_exits_with_4() {
    let dir = Scratch::project("hand-edit-locked");
    let file = dir.0.join("film.tandem.json");
    ok(&dir.0, &["track", "set", "t_1", "--locked", "true"]);
    let before = std::fs::read_to_string(&file).unwrap();
    let edited = before.replace("\"Main\"", "\"Interview\"");
    assert_ne!(edited, before);
    std::fs::write(&file, &edited).unwrap();

    let logged = log_without_times(&dir.0);
    let out = tandemcut(&dir.0, &["marker", "add", "--at", "1", "--label", "intro"]);
    assert_eq!(out.status.code(), Some(4), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("the file was edited directly and changes locked track t_1 (name)"),
        "{}",
        stderr(&out)
    );
    let json = json_out(&tandemcut(
        &dir.0,
        &["marker", "add", "--at", "1", "--label", "intro", "--json"],
    ));
    assert_eq!(json["error"]["code"], "TRACK_LOCKED");
    assert_eq!(json["error"]["op"], "external_edit");
    assert_eq!(log_without_times(&dir.0), logged);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), edited);
    let summary = ok(&dir.0, &["summary"]);
    assert!(summary.contains("locked track t_1"), "{summary}");
    assert!(
        summary.contains("and every change is refused") && !summary.contains("invalid"),
        "a lock refusal is not called invalid: {summary}"
    );
    let summary: Value = serde_json::from_str(&ok(&dir.0, &["summary", "--json"])).unwrap();
    assert_eq!(summary["hand_edit"]["code"], "TRACK_LOCKED");

    // Unlocked in the same edit, the change is taken in.
    std::fs::write(
        &file,
        edited.replace("\"locked\": true", "\"locked\": false"),
    )
    .unwrap();
    ok(&dir.0, &["marker", "add", "--at", "1", "--label", "intro"]);
    let project: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(project["tracks"][0]["name"], "Interview");
    assert_eq!(project["tracks"][0]["locked"], false);
}

/// A hand edit that gives a field the wrong type is an invalid hand edit too: exit 2, not 1.
#[test]
fn a_hand_edit_with_a_wrong_type_exits_with_2() {
    let dir = Scratch::project("hand-edit-type");
    let file = dir.0.join("film.tandem.json");
    let before = std::fs::read_to_string(&file).unwrap();
    let broken = before.replace("\"fps\": 30", "\"fps\": \"thirty\"");
    assert_ne!(broken, before);
    std::fs::write(&file, &broken).unwrap();

    let out = tandemcut(&dir.0, &["marker", "add", "--at", "1", "--json"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert_eq!(json_out(&out)["error"]["code"], "EDITED_INVALID");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);
}

/// Undoing the session that noticed a hand edit keeps the hand edit (#57 review).
#[test]
fn undo_session_keeps_a_hand_edit() {
    let dir = Scratch::project("hand-edit-session");
    let file = dir.0.join("film.tandem.json");
    let before = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, before.replace("\"Main\"", "\"Edited by hand\"")).unwrap();
    let out = json_out(&tandemcut(
        &dir.0,
        &["marker", "add", "--at", "1", "--json"],
    ));
    assert_eq!(out["ok"], true, "{out}");
    let session = log_session_of_last(&dir.0);

    ok(&dir.0, &["undo", "--session", &session]);
    let after = std::fs::read_to_string(&file).unwrap();
    assert!(after.contains("\"Edited by hand\""), "{after}");
    assert!(!after.contains("\"markers\""), "{after}");
}

/// The session of the newest record in the log.
fn log_session_of_last(dir: &Path) -> String {
    let text = std::fs::read_to_string(dir.join("film.tandem.log.jsonl")).unwrap();
    let last: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
    last["session"].as_str().unwrap().to_owned()
}

#[test]
fn nothing_to_undo_or_redo_exits_with_1() {
    let dir = Scratch::new("nothing");
    ok(&dir.0, &["new", "film"]);
    let out = tandemcut(&dir.0, &["undo"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stderr(&out), "error: nothing to undo\n");
    let out = tandemcut(&dir.0, &["redo", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(json_out(&out)["error"]["code"], "NOTHING_TO_UNDO");
    assert_eq!(ok(&dir.0, &["log"]), "No changes logged yet.\n");
    let out = tandemcut(&dir.0, &["undo", "--rev", "1", "--by", "agent"]);
    assert_eq!(out.status.code(), Some(1), "one selector at a time");
}

#[test]
fn help_shows_examples() {
    let dir = Scratch::new("help");
    for cmd in ["log", "undo", "redo"] {
        let out = tandemcut(&dir.0, &[cmd, "--help"]);
        assert!(stdout(&out).contains("Example"), "{cmd}: {}", stdout(&out));
    }
}

fn session_of(dir: &Path, rev: u64) -> String {
    let log = json_out(&tandemcut(dir, &["log", "--json"]));
    log.as_array()
        .unwrap()
        .iter()
        .find(|c| c["rev"] == rev)
        .and_then(|c| c["session"].as_str())
        .unwrap()
        .to_owned()
}

#[test]
fn by_is_a_check_with_rev_batch_and_session() {
    let dir = Scratch::project("by-check");
    tandemcut_env(&dir.0, &["marker", "add", "--at", "1"], Some("agent:x"));
    ok(&dir.0, &["marker", "add", "--at", "2"]);

    let out = tandemcut(&dir.0, &["undo", "--by", "agent", "--rev", "5"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr(&out),
        "error: rev 5 is by cli, not agent; nothing was undone\n"
    );
    let session = session_of(&dir.0, 5);
    let out = tandemcut(&dir.0, &["undo", "--by", "agent", "--session", &session]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let log = json_out(&tandemcut(&dir.0, &["log", "--json"]));
    let batch = log[log.as_array().unwrap().len() - 1]["batch"]
        .as_str()
        .unwrap()
        .to_owned();
    let out = tandemcut(&dir.0, &["undo", "--by", "agent", "--batch", &batch]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));

    assert_eq!(
        ok(&dir.0, &["undo", "--by", "agent", "--rev", "4"]),
        "Undid #4: removed marker m_1. Now at rev 6.\n"
    );
}

#[test]
fn a_session_undo_that_conflicts_names_the_later_change() {
    let dir = Scratch::project("session-conflict");
    tandemcut_env(
        &dir.0,
        &[
            "clip", "add", "--track", "t_1", "--asset", "a_talk", "--out", "5",
        ],
        Some("agent:x"),
    );
    ok(&dir.0, &["clip", "set", "c_1", "--volume", "0.5"]);
    let session = session_of(&dir.0, 4);
    let out = tandemcut(&dir.0, &["undo", "--session", &session]);
    assert_eq!(out.status.code(), Some(3));
    assert!(
        stderr(&out).ends_with("Nothing was changed. Undo #5 first, or keep both.\n"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn an_undo_that_later_content_depends_on_exits_with_3() {
    let dir = Scratch::project("depends");
    ok(
        &dir.0,
        &["track", "add", "--kind", "audio", "--name", "Music"],
    );
    ok(
        &dir.0,
        &[
            "clip", "add", "--track", "t_2", "--asset", "a_music", "--out", "3",
        ],
    );
    let out = tandemcut(&dir.0, &["undo", "--rev", "3"]);
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(
        stderr(&out),
        "error: conflict: asset a_music is still used by clip c_1\n\
         Nothing was changed. Remove or undo what depends on it first, or keep both.\n"
    );
}

#[test]
fn log_last_0_prints_nothing_and_settings_show_their_values() {
    let dir = Scratch::project("log-last");
    assert_eq!(ok(&dir.0, &["log", "--last", "0"]), "");
    assert_eq!(
        ok(&dir.0, &["log", "--by", "agent"]),
        "No changes by that author.\n"
    );
    ok(
        &dir.0,
        &["settings", "--fps", "25", "--background", "#101010"],
    );
    let last = ok(&dir.0, &["log", "--last", "1"]);
    assert!(
        last.ends_with(
            "cli changed settings (fps 30 → 25, background \"#000000\" → \"#101010\")\n"
        ),
        "{last}"
    );
}

fn with_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tandemcut"));
    cmd.args(args)
        .current_dir(dir)
        .env_remove("TANDEMCUT_ACTOR")
        .env_remove("TANDEMCUT_SESSION");
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

/// The agent flow of Demo 1 (#55): an agent edits the JSON with its own tools, then goes on
/// with the CLI.
#[test]
fn after_a_hand_edit_the_next_command_needs_no_base() {
    let dir = Scratch::project("hand-then-cli");
    let file = dir.0.join("film.tandem.json");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("\"fps\": 30", "\"fps\": 24")).unwrap();

    // Without --base the hand edit is logged first and the command builds on it.
    let out = with_env(
        &dir.0,
        &["marker", "add", "--at", "2"],
        &[("TANDEMCUT_ACTOR", "agent:x")],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        log_without_times(&dir.0)[3..],
        [
            "#4 external edited the file directly (1 change)",
            "#5 agent:x added marker m_1"
        ]
    );

    // With an explicit older --base, a change to what the hand edit touched is a conflict.
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("\"fps\": 24", "\"fps\": 25")).unwrap();
    let out = with_env(&dir.0, &["settings", "--fps", "60", "--base", "5"], &[]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
}

#[test]
fn a_hand_edit_is_nobody_s_change_for_undo_by() {
    let dir = Scratch::project("hand-author");
    let agent = [("TANDEMCUT_ACTOR", "agent:x")];
    with_env(&dir.0, &["marker", "add", "--at", "1"], &agent);
    let file = dir.0.join("film.tandem.json");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("\"Main\"", "\"Interview\"")).unwrap();

    // The agent's command notices the edit; it is logged as `external`, and undoing the agent's
    // newest change skips it.
    let out = with_env(&dir.0, &["undo", "--by", "agent"], &agent);
    assert_eq!(
        stdout(&out),
        "Undid #4: removed marker m_1. Now at rev 6.\n",
        "{}",
        stderr(&out)
    );
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("\"Interview\"")
    );
}

#[test]
fn tandemcut_session_makes_several_commands_one_session() {
    let dir = Scratch::project("one-session");
    let env = [
        ("TANDEMCUT_ACTOR", "agent:x"),
        ("TANDEMCUT_SESSION", "task-42"),
    ];
    with_env(&dir.0, &["marker", "add", "--at", "1"], &env);
    with_env(&dir.0, &["marker", "add", "--at", "2"], &env);
    let out = with_env(&dir.0, &["undo", "--session", "task-42"], &[]);
    assert_eq!(
        stdout(&out),
        "Undid 2 changes in one step, now at rev 7:\n  undid #5: removed marker m_2\n  undid #4: removed marker m_1\n",
        "{}",
        stderr(&out)
    );

    let out = with_env(
        &dir.0,
        &["marker", "add", "--at", "3"],
        &[("TANDEMCUT_SESSION", "two words")],
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr(&out),
        "error: TANDEMCUT_SESSION: \"two words\" is not a session ID: use 1 to 64 characters without spaces\n"
    );

    // `this` names the connection's own session in an MCP undo, so no session takes it (#142).
    let out = with_env(
        &dir.0,
        &["marker", "add", "--at", "3"],
        &[("TANDEMCUT_SESSION", "this")],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("\"this\" is not a session ID"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn an_unsigned_command_is_neither_human_nor_agent() {
    let dir = Scratch::project("unsigned");
    let out = with_env(&dir.0, &["marker", "add", "--at", "1"], &[]);
    assert_eq!(
        stderr(&out),
        "note: logged as cli; an agent sets TANDEMCUT_ACTOR (for example agent:claude-code), the app human:app\n"
    );
    let signed = with_env(
        &dir.0,
        &["marker", "add", "--at", "2"],
        &[("TANDEMCUT_ACTOR", "human:app")],
    );
    assert_eq!(stderr(&signed), "");

    let human = ok(&dir.0, &["log", "--by", "human"]);
    assert!(human.ends_with("human:app added marker m_2\n"), "{human}");
    assert_eq!(human.lines().count(), 1, "{human}");
    let out = with_env(&dir.0, &["undo", "--by", "agent"], &[]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(ok(&dir.0, &["log", "--by", "cli"]).contains("cli added marker m_1"));
}

/// A change that stopped after its log write, then a save from an editor buffer opened before
/// it: the next command keeps every logged change and the person's edit, and the edit is logged
/// with a patch that undo can take back (#70).
#[test]
fn a_stale_save_after_a_crash_keeps_every_logged_change() {
    let dir = Scratch::project("stale-after-crash");
    let out = tandemcut_env(
        &dir.0,
        &[
            "clip", "add", "--track", "t_1", "--asset", "a_talk", "--in", "0", "--out", "10",
        ],
        AGENT,
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let file = dir.0.join("film.tandem.json");
    let last = dir.0.join(".film.tandem.last");
    let buffer = std::fs::read_to_string(&file).unwrap();
    let out = tandemcut_env(&dir.0, &["clip", "set", "c_1", "--volume", "0.9"], AGENT);
    assert!(out.status.success(), "{}", stderr(&out));
    let (file_5, last_5) = (std::fs::read(&file).unwrap(), std::fs::read(&last).unwrap());
    let out = tandemcut_env(&dir.0, &["clip", "set", "c_1", "--opacity", "0.8"], AGENT);
    assert!(out.status.success(), "{}", stderr(&out));
    // As if rev 6 stopped after its log write, then the person saves the old buffer.
    std::fs::write(&file, file_5).unwrap();
    std::fs::write(&last, last_5).unwrap();
    std::fs::write(&file, buffer.replace("\"Main\"", "\"Interview\"")).unwrap();

    ok(&dir.0, &["marker", "add", "--at", "1", "--label", "intro"]);
    let project: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let clip = &project["tracks"][0]["clips"][0];
    assert_eq!(project["tracks"][0]["name"], "Interview");
    assert_eq!(clip["volume"], 0.9);
    assert_eq!(clip["opacity"], 0.8);
    assert_eq!(
        log_without_times(&dir.0)[4..],
        [
            "#5 agent:claude-code changed c_1 (volume none → 0.9)",
            "#6 agent:claude-code changed c_1 (opacity none → 0.8)",
            "#7 external edited the file directly (1 change)",
            "#8 cli added marker m_1",
        ]
    );

    // Undo takes back the marker, then the hand edit, and keeps both logged changes.
    ok(&dir.0, &["undo"]);
    ok(&dir.0, &["undo"]);
    let project: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(project["tracks"][0]["name"], "Main");
    assert_eq!(project["tracks"][0]["clips"][0]["opacity"], 0.8);
}

/// The same with a hand edit as the change that stopped after its log write: it is applied again
/// from its patch, so the copy of the last state never claims a change it lacks (#70).
#[test]
fn a_stale_save_after_a_crashed_hand_edit_keeps_the_hand_edit() {
    let dir = Scratch::project("stale-after-crashed-hand-edit");
    let file = dir.0.join("film.tandem.json");
    let last = dir.0.join(".film.tandem.last");
    let buffer = std::fs::read_to_string(&file).unwrap();
    ok(&dir.0, &["marker", "add", "--at", "1", "--label", "intro"]);
    let (file_at, last_at) = (std::fs::read(&file).unwrap(), std::fs::read(&last).unwrap());
    let edited = String::from_utf8(file_at.clone())
        .unwrap()
        .replace("\"intro\"", "\"HANDLABEL\"");
    std::fs::write(&file, edited).unwrap();
    // The next command logs the hand edit before its own change.
    ok(&dir.0, &["marker", "add", "--at", "2", "--label", "outro"]);
    let logged = log_without_times(&dir.0);
    let edit = logged.iter().position(|l| l.contains("external")).unwrap();
    // As if logging the hand edit stopped after its log write: drop the records after it, put
    // the file and the copy back, then the person saves a buffer opened before the marker.
    let log_path = dir.0.join("film.tandem.log.jsonl");
    let lines: Vec<String> = std::fs::read_to_string(&log_path)
        .unwrap()
        .lines()
        .take(edit + 1)
        .map(str::to_owned)
        .collect();
    std::fs::write(&log_path, lines.join("\n") + "\n").unwrap();
    std::fs::write(&last, last_at).unwrap();
    std::fs::write(&file, buffer.replace("\"Main\"", "\"Interview\"")).unwrap();

    ok(&dir.0, &["marker", "add", "--at", "3", "--label", "end"]);
    let project: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(project["tracks"][0]["name"], "Interview");
    assert_eq!(project["markers"][0]["label"], "HANDLABEL");

    // Taking back every change after the marker leaves the hand edit's own undo to do real work.
    ok(&dir.0, &["undo"]);
    ok(&dir.0, &["undo"]);
    ok(&dir.0, &["undo"]);
    let project: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(project["markers"][0]["label"], "intro");
}

/// Without `.last`, an old buffer saved with its `rev` raised by hand is a conflict that says
/// which revision the file was opened at. Following its advice (take the edit back, set `rev`
/// back) brings the file up to date, and the edit can then be made again (#72).
#[test]
fn a_stale_save_with_a_raised_rev_names_the_way_back() {
    let dir = Scratch::project("stale-raised-rev");
    let out = tandemcut_env(
        &dir.0,
        &[
            "clip", "add", "--track", "t_1", "--asset", "a_talk", "--in", "0", "--out", "10",
        ],
        AGENT,
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let file = dir.0.join("film.tandem.json");
    let buffer = std::fs::read_to_string(&file).unwrap();
    let rev = |text: &str| {
        serde_json::from_str::<Value>(text).unwrap()["rev"]
            .as_u64()
            .unwrap()
    };
    let opened_at = rev(&buffer);
    let out = tandemcut_env(&dir.0, &["clip", "set", "c_1", "--volume", "0.9"], AGENT);
    assert!(out.status.success(), "{}", stderr(&out));
    let newest = rev(&std::fs::read_to_string(&file).unwrap());
    std::fs::remove_file(dir.0.join(".film.tandem.last")).unwrap();
    let raised = buffer.replace("\"Main\"", "\"Interview\"").replace(
        &format!("\"rev\": {opened_at},"),
        &format!("\"rev\": {newest},"),
    );
    assert_ne!(raised, buffer.replace("\"Main\"", "\"Interview\""));
    std::fs::write(&file, &raised).unwrap();

    // `summary` already names the conflict the next change gives (#110).
    let summary: Value = serde_json::from_str(&ok(&dir.0, &["summary", "--json"])).unwrap();
    assert_eq!(summary["hand_edit"]["code"], "CONFLICT", "{summary}");
    assert!(
        summary["hand_edit"]["problem"]
            .as_str()
            .unwrap()
            .contains(&format!("opened at revision {opened_at}")),
        "{summary}"
    );

    let out = tandemcut(&dir.0, &["marker", "add", "--at", "1"]);
    assert_eq!(out.status.code(), Some(3), "{}", stdout(&out));
    let err = stderr(&out);
    assert!(
        err.starts_with(&format!(
            "error: conflict: the file was opened at revision {opened_at}, but its rev says {newest}, and the project changed since\n"
        )),
        "{err}"
    );
    assert!(
        err.contains(&format!("set \"rev\" to {opened_at} again")),
        "{err}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), raised);

    // As the message says: take the edit back and set `rev` back, then run any command.
    std::fs::write(&file, &buffer).unwrap();
    ok(&dir.0, &["marker", "add", "--at", "1"]);
    let project: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(project["tracks"][0]["clips"][0]["volume"], 0.9);
    // Then make the edit again.
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("\"Main\"", "\"Interview\"")).unwrap();
    ok(&dir.0, &["marker", "add", "--at", "2"]);
    let project: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(project["tracks"][0]["name"], "Interview");
    assert_eq!(project["tracks"][0]["clips"][0]["volume"], 0.9);
}
