//! The edit commands (#14), run as the real binary: exact human and `--json` output of every
//! command, exit codes, conflicts between two writers, and the Demo 1 script end to end.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir =
            std::env::temp_dir().join(format!("tandemcut-edit-{name}-{}", std::process::id()));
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

fn log_lines(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("film.tandem.log.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Every command once, in an order that leaves something for the next. Each entry: arguments,
/// the human line, and the IDs `--json` reports as created.
const STEPS: &[(&[&str], &str, &[&str])] = &[
    (
        &[
            "clip", "add", "--track", "t_1", "--asset", "a_talk", "--in", "2", "--out", "0:14.5",
        ],
        "Added clip c_1 on t_1 at 0:00.000, 0:12.500 long",
        &["c_1"],
    ),
    (
        &[
            "clip",
            "add",
            "--track",
            "t_1",
            "--asset",
            "a_talk",
            "--in",
            "20",
            "--duration",
            "5",
        ],
        "Added clip c_2 on t_1 at 0:12.500, 0:05.000 long",
        &["c_2"],
    ),
    (
        &["clip", "split", "c_1", "--at", "6"],
        "Split clip c_1 at 0:06.000; the right part is c_3",
        &["c_3"],
    ),
    (
        &["clip", "trim", "c_3", "--out", "14"],
        "Trimmed clip c_3: out 0:14.000",
        &[],
    ),
    (
        &["clip", "move", "c_2", "--start", "0:20"],
        "Moved clip c_2 to 0:20.000",
        &[],
    ),
    (
        &[
            "clip",
            "set",
            "c_2",
            "--volume",
            "0.5",
            "--fade-out",
            "0.25",
        ],
        "Updated clip c_2: volume 0.5, fade_out 0:00.250",
        &[],
    ),
    (
        &["track", "add", "--kind", "text", "--name", "Titles"],
        "Added text track t_2",
        &["t_2"],
    ),
    (
        &[
            "clip",
            "add",
            "--track",
            "t_2",
            "--text",
            "Hello",
            "--start",
            "1",
            "--duration",
            "2",
        ],
        "Added text clip c_4 on t_2 at 0:01.000, 0:02.000 long",
        &["c_4"],
    ),
    (
        &["clip", "set", "c_4", "--text", "Hi", "--opacity", "0.8"],
        "Updated clip c_4: opacity 0.8, text \"Hi\"",
        &[],
    ),
    (
        &["marker", "add", "--at", "1:00", "--label", "end"],
        "Added marker m_1 at 1:00.000",
        &["m_1"],
    ),
    (&["marker", "rm", "m_1"], "Removed marker m_1", &[]),
    (&["clip", "rm", "c_4"], "Removed clip c_4", &[]),
    (
        &["track", "set", "t_2", "--name", "Words", "--locked"],
        "Updated track t_2: name \"Words\", locked true",
        &[],
    ),
    (
        &["track", "set", "t_2", "--locked", "false"],
        "Updated track t_2: locked false",
        &[],
    ),
    (&["track", "rm", "t_2"], "Removed track t_2", &[]),
];

#[test]
fn every_command_prints_one_human_line() {
    let dir = Scratch::project("human");
    let mut rev = 3;
    for (args, line, _) in STEPS {
        // A clip_set with two kinds of fields is two operations, so two revisions.
        rev += if args.contains(&"--text") && args.contains(&"set") {
            2
        } else {
            1
        };
        let out = ok(&dir.0, args);
        assert_eq!(out, format!("{line} (rev {rev}).\n"), "{args:?}");
    }
    assert_eq!(ok(&dir.0, &["validate"]), "film.tandem.json is valid.\n");
}

#[test]
fn every_command_prints_json_with_json() {
    let dir = Scratch::project("json");
    let mut rev = 3;
    for (args, _, ids) in STEPS {
        rev += if args.contains(&"--text") && args.contains(&"set") {
            2
        } else {
            1
        };
        let mut args = args.to_vec();
        args.push("--json");
        let out = tandemcut(&dir.0, &args);
        assert!(out.status.success(), "{args:?}: {}", stdout(&out));
        assert_eq!(
            json_out(&out),
            json!({"ok": true, "rev": rev, "changed": true, "created_ids": ids, "warnings": []}),
            "{args:?}"
        );
    }
}

#[test]
fn dry_run_prints_a_patch_and_writes_nothing() {
    let dir = Scratch::project("dry");
    ok(
        &dir.0,
        &[
            "clip", "add", "--track", "t_1", "--asset", "a_talk", "--out", "5",
        ],
    );
    let before = std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap();
    let log_before = log_lines(&dir.0).len();

    let out = ok(
        &dir.0,
        &["clip", "move", "c_1", "--start", "3", "--dry-run"],
    );
    assert_eq!(
        out,
        "Dry run, nothing written: Moved clip c_1 to 0:03.000 (would be rev 5).\n\
         [\n  {\n    \"op\": \"replace\",\n    \"path\": \"/tracks/0/clips/0/start\",\n    \"value\": 3\n  }\n]\n"
    );
    let out = tandemcut(
        &dir.0,
        &[
            "clip",
            "set",
            "c_1",
            "--volume",
            "0.5",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(
        json_out(&out),
        json!({
            "ok": true,
            "dry_run": true,
            "rev": 5,
            "created_ids": [],
            "patch": [{"op": "add", "path": "/tracks/0/clips/0/volume", "value": 0.5}],
            "warnings": [],
        })
    );
    assert_eq!(
        std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap(),
        before
    );
    assert_eq!(log_lines(&dir.0).len(), log_before);
}

#[test]
fn exit_codes_say_what_went_wrong() {
    let dir = Scratch::project("codes");
    ok(
        &dir.0,
        &[
            "clip", "add", "--track", "t_1", "--asset", "a_talk", "--out", "5",
        ],
    );

    // 1: invalid input, from clap, from our own checks and from the operation.
    for args in [
        &["clip", "trim"][..],
        &["clip", "add", "--track", "t_1"],
        &["clip", "trim", "c_99", "--out", "1"],
        &["clip", "move", "c_1", "--start", "soon"],
    ] {
        let out = tandemcut(&dir.0, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {}", stderr(&out));
    }
    let out = tandemcut(&dir.0, &["clip", "trim", "c_99", "--out", "1", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(json_out(&out)["error"]["code"], "NOT_FOUND");

    // 2: the result would not validate.
    let out = tandemcut(&dir.0, &["clip", "set", "c_1", "--volume", "5"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        stderr(&out),
        "error: the change would make the project invalid:\n  \
         $.tracks[0].clips[0].volume: volume must be between 0 and 2, got 5\n"
    );

    // 4: locked track.
    ok(&dir.0, &["track", "set", "t_1", "--locked"]);
    let out = tandemcut(&dir.0, &["clip", "rm", "c_1", "--json"]);
    assert_eq!(out.status.code(), Some(4));
    assert_eq!(
        json_out(&out),
        json!({"ok": false, "error": {
            "code": "TRACK_LOCKED",
            "message": "track t_1 is locked; unlock it first",
            "op_index": 0,
            "op": "remove_clip",
        }})
    );
    // Nothing was written by any failure.
    assert_eq!(ok(&dir.0, &["validate"]), "film.tandem.json is valid.\n");
}

#[test]
fn a_parallel_edit_of_the_same_field_exits_with_3_and_shows_it() {
    let dir = Scratch::project("conflict");
    ok(
        &dir.0,
        &[
            "clip", "add", "--track", "t_1", "--asset", "a_talk", "--out", "5",
        ],
    );
    // The agent reads rev 4. Meanwhile a person changes the volume.
    let read = ok(
        &dir.0,
        &["clip", "set", "c_1", "--opacity", "0.9", "--json"],
    );
    assert!(read.contains("\"rev\": 5"));
    let person = tandemcut_env(
        &dir.0,
        &["clip", "set", "c_1", "--volume", "0.8"],
        Some("human:app"),
    );
    assert!(person.status.success());

    // A change to another field still applies on top of rev 5.
    let out = tandemcut_env(
        &dir.0,
        &["clip", "set", "c_1", "--fade-in", "0.5", "--base", "5"],
        Some("agent:claude-code"),
    );
    assert!(out.status.success(), "{}", stderr(&out));

    // The same field conflicts, with the other side's change in the output.
    let out = tandemcut_env(
        &dir.0,
        &[
            "clip", "set", "c_1", "--volume", "0.2", "--base", "5", "--json",
        ],
        Some("agent:claude-code"),
    );
    assert_eq!(out.status.code(), Some(3));
    let v = json_out(&out);
    assert_eq!(v["error"]["code"], "CONFLICT");
    let c = &v["error"]["conflict"];
    assert_eq!(c["op"], "set_clip");
    assert_eq!(
        c["mismatches"],
        json!([{"path": "clips.c_1.volume", "expected": null, "found": 0.8}])
    );
    assert_eq!(c["theirs"][0]["by"], "human:app");
    assert_eq!(c["theirs"][0]["args"], json!({"id": "c_1", "volume": 0.8}));

    let out = tandemcut_env(
        &dir.0,
        &["clip", "set", "c_1", "--volume", "0.2", "--base", "5"],
        Some("agent:claude-code"),
    );
    assert_eq!(out.status.code(), Some(3));
    let err = stderr(&out);
    assert!(
        err.starts_with(
            "error: conflict: what this edit touches changed since your revision\n  \
             clips.c_1.volume: you read nothing, the file now has 0.8\n  \
             changed by human:app at rev 6: set_clip {\"id\":\"c_1\",\"volume\":0.8}\n"
        ),
        "{err}"
    );

    // The log names every author.
    let by: Vec<String> = log_lines(&dir.0)
        .iter()
        .map(|r| r["by"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(by.last().unwrap(), "agent:claude-code");
    assert!(by.contains(&"human:app".to_owned()));
}

#[test]
fn apply_takes_a_list_one_op_or_stdin_as_one_batch() {
    let dir = Scratch::project("apply");
    std::fs::write(
        dir.0.join("one.json"),
        r#"{"op": "add_marker", "args": {"marker": {"time": 2}}}"#,
    )
    .unwrap();
    assert_eq!(
        ok(&dir.0, &["apply", "one.json"]),
        "Applied 1 operation as one change (rev 4).\n"
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .args(["apply", "-", "--json"])
        .current_dir(&dir.0)
        .env_remove("TANDEMCUT_ACTOR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(
        child.stdin.as_mut().unwrap(),
        br#"{"ops": [
            {"op": "add_clip", "args": {"track": "t_1", "clip": {"asset": "a_talk", "start": 0, "in": 0, "out": 4}}},
            {"op": "add_marker", "args": {"marker": {"time": 4, "label": "end"}}}
        ]}"#,
    )
    .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        json_out(&out),
        json!({"ok": true, "rev": 6, "changed": true, "created_ids": ["c_1", "m_2"], "warnings": []})
    );
    let log = log_lines(&dir.0);
    let last_two = &log[log.len() - 2..];
    assert_eq!(last_two[0]["batch"], last_two[1]["batch"], "one undo step");

    // Whole numbers written as `2.0` are read as `2` (#53), here an index and a time.
    std::fs::write(
        dir.0.join("floats.json"),
        r#"{"op": "add_track", "args": {"track": {"kind": "audio"}, "index": 0.0}}"#,
    )
    .unwrap();
    ok(&dir.0, &["apply", "floats.json"]);
    let text = std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap();
    assert!(!text.contains(".0,") && !text.contains(".0\n"), "{text}");

    // A bad operation is invalid input and changes nothing.
    std::fs::write(dir.0.join("bad.json"), r#"[{"op": "explode"}]"#).unwrap();
    let out = tandemcut(&dir.0, &["apply", "bad.json"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).starts_with("error: operation 0: "),
        "{}",
        stderr(&out)
    );
}

#[test]
fn project_option_and_actor_variable() {
    let dir = Scratch::project("project-option");
    let elsewhere = Scratch::new("elsewhere");
    let file = dir.0.join("film.tandem.json");
    let out = tandemcut_env(
        &elsewhere.0,
        &[
            "marker",
            "add",
            "--at",
            "3",
            "--project",
            file.to_str().unwrap(),
        ],
        Some("agent:claude-code"),
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(log_lines(&dir.0).last().unwrap()["by"], "agent:claude-code");

    let out = tandemcut_env(&dir.0, &["marker", "add", "--at", "3"], Some("robot"));
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("TANDEMCUT_ACTOR"));

    let out = tandemcut(&elsewhere.0, &["marker", "add", "--at", "3", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(json_out(&out)["error"]["code"], "BAD_INPUT");
}

#[test]
fn every_help_shows_an_example() {
    let dir = Scratch::new("help");
    for cmd in [
        &["clip", "add"][..],
        &["clip", "trim"],
        &["clip", "split"],
        &["clip", "move"],
        &["clip", "rm"],
        &["clip", "set"],
        &["text", "add"],
        &["text", "set"],
        &["track", "add"],
        &["track", "rm"],
        &["track", "set"],
        &["marker", "add"],
        &["marker", "rm"],
        &["subs", "import"],
        &["subs", "export"],
        &["subs", "style"],
        &["apply"],
        &["settings"],
    ] {
        let mut args = cmd.to_vec();
        args.push("--help");
        let help = ok(&dir.0, &args);
        assert!(
            help.contains("\n  tandemcut "),
            "{cmd:?} has no example:\n{help}"
        );
        // Every option says what it does, on its line or the next (#59).
        let mut short = cmd.to_vec();
        short.push("-h");
        let help = ok(&dir.0, &short);
        let lines: Vec<&str> = help.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            let flag = line.trim_start();
            if !flag.starts_with('-') || line.len() == flag.len() {
                continue;
            }
            let explained = flag.contains("  ")
                || lines.get(i + 1).is_some_and(|next| {
                    let text = next.trim_start();
                    !text.is_empty()
                        && !text.starts_with('-')
                        && next.len() - text.len() > line.len() - flag.len()
                });
            assert!(explained, "{cmd:?}: {flag} has no help text:\n{help}");
        }
    }
}

#[test]
fn demo1_script_builds_a_project_from_scratch() {
    let dir = Scratch::new("demo1");
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/demo1-cli.sh");
    let out = Command::new("sh")
        .arg(script)
        .arg(dir.0.join("demo"))
        .env("TANDEMCUT", env!("CARGO_BIN_EXE_tandemcut"))
        .env_remove("TANDEMCUT_ACTOR")
        .env_remove("TANDEMCUT_SESSION")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).ends_with("demo.tandem.json is valid.\n"));
    let built = std::fs::read_to_string(dir.0.join("demo/demo.tandem.json")).unwrap();

    let project: Value = serde_json::from_str(
        &std::fs::read_to_string(dir.0.join("demo/demo.tandem.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        project["tracks"][0]["clips"],
        json!([
            {"id": "c_take", "asset": "a_talk", "start": 0, "in": 3, "out": 15.4},
            {"id": "c_after", "asset": "a_talk", "start": 12.4, "in": 18, "out": 40}
        ])
    );
    assert_eq!(project["tracks"][1]["locked"], true);
    assert_eq!(project["tracks"][2]["clips"][0]["volume"], 0.3);
    let log = std::fs::read_to_string(dir.0.join("demo/demo.tandem.log.jsonl")).unwrap();
    assert!(
        log.lines()
            .all(|l| l.contains("\"by\":\"agent:demo-script\"")
                && l.contains("\"session\":\"demo1\""))
    );

    // One command takes the whole demo back (#55), and redo brings it back.
    let demo = dir.0.join("demo");
    let out = tandemcut(&demo, &["undo", "--session", "demo1"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let undone: Value =
        serde_json::from_str(&std::fs::read_to_string(demo.join("demo.tandem.json")).unwrap())
            .unwrap();
    assert_eq!(undone["tracks"], json!([]));
    assert_eq!(undone["assets"], json!([]));
    ok(&demo, &["redo"]);
    let content = |text: &str| {
        let mut v: Value = serde_json::from_str(text).unwrap();
        v.as_object_mut().unwrap().remove("rev");
        v.as_object_mut().unwrap().remove("head");
        v
    };
    let redone = std::fs::read_to_string(demo.join("demo.tandem.json")).unwrap();
    assert_eq!(content(&redone), content(&built));
}

#[test]
fn srt_import_then_export_gives_the_same_file() {
    let dir = Scratch::project("srt");
    let clean = "1\n00:00:01,000 --> 00:00:02,500\nHello there\n\n\
                 2\n00:00:03,000 --> 00:00:05,250\nTwo lines\nof text\n\n";
    std::fs::write(dir.0.join("in.srt"), clean).unwrap();
    assert_eq!(
        ok(&dir.0, &["subs", "import", "in.srt"]),
        "Imported 2 subtitles from in.srt into t_subs (rev 5).\n"
    );
    assert_eq!(
        ok(&dir.0, &["subs", "export", "out.srt"]),
        "Wrote 2 subtitles from t_subs to out.srt.\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.0.join("out.srt")).unwrap(),
        clean
    );

    // Importing again replaces the captions, in one change, with the offset applied.
    let out = tandemcut(
        &dir.0,
        &["subs", "import", "in.srt", "--offset", "1", "--json"],
    );
    assert_eq!(
        json_out(&out),
        json!({"ok": true, "rev": 6, "changed": true, "created_ids": ["s_3", "s_4"], "warnings": []})
    );
    let project: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap())
            .unwrap();
    assert_eq!(
        project["tracks"][1]["captions"],
        json!([
            {"id": "s_3", "start": 2, "end": 3.5, "text": "Hello there"},
            {"id": "s_4", "start": 4, "end": 6.25, "text": "Two lines\nof text"}
        ])
    );
    assert!(project["tracks"][1]["captions"][0].get("words").is_none());

    std::fs::write(dir.0.join("bad.srt"), "1\nsoon\nHi\n").unwrap();
    let out = tandemcut(&dir.0, &["subs", "import", "bad.srt"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("line 1"), "{}", stderr(&out));
}

/// An image clip is added with `--duration` and gets no `in`/`out` (#52); `--in` or `--out` on
/// an image, or no `--duration`, is refused before anything is written.
#[test]
fn image_clips_take_a_duration() {
    let dir = Scratch::project("image");
    std::fs::write(
        dir.0.join("logo.json"),
        r#"[{"op": "add_asset", "args": {"asset": {"id": "a_logo", "kind": "image", "path": "media/logo.png"}}}]"#,
    )
    .unwrap();
    ok(&dir.0, &["apply", "logo.json"]);

    for args in [
        &[
            "clip",
            "add",
            "--track",
            "t_1",
            "--asset",
            "a_logo",
            "--in",
            "0",
            "--duration",
            "3",
        ][..],
        &[
            "clip", "add", "--track", "t_1", "--asset", "a_logo", "--out", "3",
        ],
        &["clip", "add", "--track", "t_1", "--asset", "a_logo"],
    ] {
        let out = tandemcut(&dir.0, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {}", stderr(&out));
    }

    assert_eq!(
        ok(
            &dir.0,
            &[
                "clip",
                "add",
                "--track",
                "t_1",
                "--asset",
                "a_logo",
                "--duration",
                "3"
            ]
        ),
        "Added clip c_1 on t_1 at 0:00.000, 0:03.000 long (rev 5).\n"
    );
    let file: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap())
            .unwrap();
    assert_eq!(
        file["tracks"][0]["clips"][0],
        json!({"id": "c_1", "asset": "a_logo", "start": 0, "duration": 3})
    );
    assert_eq!(
        ok(&dir.0, &["clip", "trim", "c_1", "--duration", "2"]),
        "Trimmed clip c_1: duration 0:02.000 (rev 6).\n"
    );
}

/// `settings --preset` changes the size through `set_settings`, and `clip set --framing` picks
/// fill or fit; captions keep their place because positions are proportions (#29).
#[test]
fn settings_preset_and_framing() {
    let dir = Scratch::project("preset");
    ok(
        &dir.0,
        &[
            "clip", "add", "--track", "t_1", "--asset", "a_talk", "--in", "0", "--out", "4",
        ],
    );
    std::fs::write(
        dir.0.join("s.srt"),
        "1\n00:00:00,000 --> 00:00:02,000\nHello there\n",
    )
    .unwrap();
    ok(&dir.0, &["subs", "import", "s.srt"]);

    assert_eq!(
        ok(&dir.0, &["settings", "--preset", "vertical"]),
        "Updated settings: 1080x1920 (rev 7).\n"
    );
    assert_eq!(
        ok(&dir.0, &["clip", "set", "c_1", "--framing", "fit"]),
        "Updated clip c_1: framing \"fit\" (rev 8).\n"
    );
    assert_eq!(ok(&dir.0, &["validate"]), "film.tandem.json is valid.\n");
    let file: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap())
            .unwrap();
    assert_eq!(file["settings"]["width"], 1080);
    assert_eq!(file["settings"]["height"], 1920);
    assert_eq!(file["tracks"][0]["clips"][0]["framing"], "fit");

    // Undo takes the size back as one step.
    ok(&dir.0, &["undo", "--rev", "7"]);
    let file: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap())
            .unwrap();
    assert_eq!(file["settings"]["width"], 1920);

    let out = tandemcut(&dir.0, &["settings"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let out = tandemcut(
        &dir.0,
        &["clip", "set", "c_1", "--set", "framing=\"stretch\""],
    );
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
}

#[test]
fn a_save_from_an_older_revision_keeps_later_changes_or_says_what_clashed() {
    let dir = Scratch::project("stale-save");
    let file = dir.0.join("film.tandem.json");
    // An editor opens the file at rev 3, then the agent changes the frame rate.
    let opened: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let fps = opened["settings"]["fps"].clone();
    tandemcut_env(
        &dir.0,
        &["settings", "--fps", "25"],
        Some("agent:claude-code"),
    );

    // The person saves a change to something else: the agent's frame rate stays (#58).
    let mut save = opened.clone();
    save["settings"]["background"] = json!("#202020");
    std::fs::write(&file, serde_json::to_string_pretty(&save).unwrap()).unwrap();
    ok(&dir.0, &["marker", "add", "--at", "1"]);
    let now: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(now["settings"]["fps"], json!(25));
    assert_eq!(now["settings"]["background"], json!("#202020"));

    // A save that changes the frame rate the agent changed is a conflict, and nothing is logged.
    let before = log_lines(&dir.0).len();
    let mut save = opened;
    save["settings"]["fps"] = json!(24);
    std::fs::write(&file, serde_json::to_string_pretty(&save).unwrap()).unwrap();
    let out = tandemcut(&dir.0, &["marker", "add", "--at", "2"]);
    assert_eq!(out.status.code(), Some(3));
    let err = stderr(&out);
    assert!(
        err.starts_with(&format!(
            "error: conflict: the file was saved from an older revision and changes what was \
             changed since\n  settings.fps: {fps} in the revision it was opened at, 25 now\n  \
             changed by agent:claude-code at rev 4: "
        )),
        "{err}"
    );
    assert!(err.contains("Reload the file in your editor"), "{err}");
    assert!(err.contains("kept next to it as .film."), "{err}");
    assert!(!err.contains("<name>"), "{err}");
    assert_eq!(log_lines(&dir.0).len(), before);
}

/// A stale save with no `.last` copy next to the file never cancels a logged change (#66): the
/// command stops, says how to get out, and the change is kept once the hand edit is taken back.
#[test]
fn a_stale_save_without_a_last_copy_stops_and_keeps_the_logged_change() {
    let dir = Scratch::project("stale-no-last");
    let file = dir.0.join("film.tandem.json");
    let opened = std::fs::read_to_string(&file).unwrap();
    tandemcut_env(
        &dir.0,
        &["settings", "--fps", "25"],
        Some("agent:claude-code"),
    );
    std::fs::remove_file(dir.0.join(".film.tandem.last")).unwrap();

    let mut save: Value = serde_json::from_str(&opened).unwrap();
    save["settings"]["background"] = json!("#202020");
    std::fs::write(&file, serde_json::to_string_pretty(&save).unwrap()).unwrap();
    let before = log_lines(&dir.0);
    let out = tandemcut(&dir.0, &["marker", "add", "--at", "1"]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(
        err.contains("No copy of the newest version was found"),
        "{err}"
    );
    assert!(err.contains("so the file is revision 3 again"), "{err}");
    assert_eq!(log_lines(&dir.0), before);

    std::fs::write(&file, &opened).unwrap();
    ok(&dir.0, &["marker", "add", "--at", "1"]);
    let now: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(now["settings"]["fps"], json!(25));
    let ops: Vec<Value> = log_lines(&dir.0)
        .into_iter()
        .map(|l| l["op"].clone())
        .collect();
    assert!(!ops.contains(&json!("aborted")), "{ops:?}");
}

#[test]
fn setting_what_is_already_there_logs_nothing() {
    let dir = Scratch::project("noop");
    assert_eq!(
        ok(&dir.0, &["settings", "--fps", "25"]),
        "Updated settings: 25 fps (rev 4).\n"
    );
    let logged = log_lines(&dir.0).len();
    assert_eq!(
        ok(&dir.0, &["settings", "--fps", "25"]),
        "Nothing changed: it is already that way. Nothing was logged (rev 4).\n"
    );
    ok(
        &dir.0,
        &[
            "clip", "add", "--track", "t_1", "--asset", "a_talk", "--out", "5",
        ],
    );
    ok(&dir.0, &["clip", "set", "c_1", "--volume", "0.3"]);
    let again = json_out(&tandemcut(
        &dir.0,
        &["clip", "set", "c_1", "--volume", "0.3", "--json"],
    ));
    assert_eq!(
        again,
        json!({"ok": true, "rev": 6, "changed": false, "created_ids": [], "warnings": []})
    );
    assert_eq!(log_lines(&dir.0).len(), logged + 2);
    // So undo takes back the real change, not an empty step.
    assert_eq!(
        ok(&dir.0, &["undo"]),
        "Undid #6: changed c_1 (volume 0.3 → none). Now at rev 7.\n"
    );
}

#[test]
fn subtitles_can_be_shifted_earlier() {
    let dir = Scratch::project("subs-offset");
    std::fs::write(
        dir.0.join("talk.srt"),
        "1\n00:00:02,000 --> 00:00:03,500\nHello\n\n2\n00:00:05,000 --> 00:00:06,000\nAgain\n",
    )
    .unwrap();
    ok(&dir.0, &["subs", "import", "talk.srt", "--offset", "-1.5"]);
    let file: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap())
            .unwrap();
    let starts: Vec<f64> = file["tracks"][1]["captions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["start"].as_f64().unwrap())
        .collect();
    assert_eq!(starts, [0.5, 3.5]);

    let out = tandemcut(&dir.0, &["subs", "import", "talk.srt", "--offset", "-2.5"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr(&out),
        "error: --offset -0:02.500 would move cue 1 (at 0:02.000) before the start of the timeline\n"
    );

    // A negative offset in minutes and seconds, without `=`.
    ok(&dir.0, &["subs", "import", "talk.srt", "--offset", "-0:02"]);
    let file: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap())
            .unwrap();
    assert_eq!(file["tracks"][1]["captions"][0]["start"], json!(0));
}

#[test]
fn image_and_text_clips_are_trimmed_with_duration() {
    let dir = Scratch::project("trim-image");
    std::fs::write(
        dir.0.join("logo.json"),
        r#"[{"op": "add_asset", "args": {"asset": {"id": "a_logo", "kind": "image", "path": "media/logo.png"}}}]"#,
    )
    .unwrap();
    ok(&dir.0, &["apply", "logo.json"]);
    ok(
        &dir.0,
        &[
            "clip",
            "add",
            "--track",
            "t_1",
            "--asset",
            "a_logo",
            "--duration",
            "3",
        ],
    );
    let out = tandemcut(&dir.0, &["clip", "trim", "c_1", "--out", "2"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr(&out),
        "error: c_1 is an image clip: it has no --in or --out; give --duration\n"
    );
    ok(&dir.0, &["clip", "trim", "c_1", "--duration", "2"]);
}

#[test]
fn the_schema_lists_the_framings() {
    let schema: Value = serde_json::from_str(&ok(Path::new("."), &["schema"])).unwrap();
    let text = schema.to_string();
    assert!(
        text.contains(r#""enum":["fill","fit",null]"#),
        "framing is not an enum"
    );
}

#[test]
fn an_empty_srt_is_refused_unless_allowed() {
    let dir = Scratch::project("empty-srt");
    std::fs::write(
        dir.0.join("talk.srt"),
        "1\n00:00:01,000 --> 00:00:02,000\nHi\n",
    )
    .unwrap();
    ok(&dir.0, &["subs", "import", "talk.srt"]);
    std::fs::write(dir.0.join("empty.srt"), "").unwrap();
    let out = tandemcut(&dir.0, &["subs", "import", "empty.srt"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr(&out),
        "error: empty.srt has no subtitles; importing it would remove every caption from the track. Give --allow-empty if that is what you want\n"
    );
    ok(&dir.0, &["subs", "import", "empty.srt", "--allow-empty"]);
}

/// `subs style` sets a preset sized to the project and keeps the font; `subs export x.ass` writes
/// the style and one event per spoken word, with that word in the highlight color (#31).
#[test]
fn caption_presets_and_ass_export() {
    let dir = Scratch::project("ass");
    std::fs::write(
        dir.0.join("in.srt"),
        "1\n00:00:01,000 --> 00:00:02,000\nHi {there}\n\n",
    )
    .unwrap();
    ok(&dir.0, &["subs", "import", "in.srt"]);
    std::fs::write(
        dir.0.join("words.json"),
        r#"{"op": "set_caption", "args": {"id": "s_1", "words": [
            {"text": "Hi", "start": 1.0, "end": 1.4},
            {"text": "{there}", "start": 1.5, "end": 1.9}]}}"#,
    )
    .unwrap();
    ok(&dir.0, &["apply", "words.json"]);
    std::fs::write(
        dir.0.join("font.json"),
        r#"[{"op": "add_asset", "args": {"asset": {"id": "a_font", "kind": "font", "path": "fonts/Inter-Bold.ttf"}}},
           {"op": "set_track", "args": {"id": "t_subs", "style": {"font": "a_font"}}}]"#,
    )
    .unwrap();
    ok(&dir.0, &["apply", "font.json"]);

    assert_eq!(
        ok(&dir.0, &["subs", "style", "--preset", "bold-highlight"]),
        "Styled track t_subs with the bold-highlight preset (rev 9).\n"
    );
    let project: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap())
            .unwrap();
    // A horizontal project is 1080 high: sizes are scaled from the 1920-high design.
    assert_eq!(
        project["tracks"][1]["style"],
        json!({"font": "a_font", "size": 47, "color": "#FFFFFF", "highlight": "#FFD400",
               "outline": 4, "y": 0.72, "uppercase": true, "max_chars": 16})
    );

    assert_eq!(
        ok(&dir.0, &["subs", "export", "out.ass"]),
        "Wrote 1 subtitle from t_subs to out.ass.\n"
    );
    let ass = std::fs::read_to_string(dir.0.join("out.ass")).unwrap();
    assert!(ass.contains("PlayResX: 1920\nPlayResY: 1080\n"), "{ass}");
    assert!(
        ass.contains("Style: Default,Inter-Bold,47,&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,4,0,5,"),
        "{ass}"
    );
    let events: Vec<&str> = ass.lines().filter(|l| l.starts_with("Dialogue:")).collect();
    assert_eq!(
        events,
        [
            "Dialogue: 0,0:00:01.00,0:00:01.50,Default,,0,0,0,,{\\an5\\pos(960,777.6)}{\\1c&H00D4FF&}HI{\\r} (THERE)",
            "Dialogue: 0,0:00:01.50,0:00:02.00,Default,,0,0,0,,{\\an5\\pos(960,777.6)}HI {\\1c&H00D4FF&}(THERE){\\r}",
        ]
    );

    // The boxed preset draws the box with the outline: ASS border style 3.
    ok(&dir.0, &["subs", "style", "--preset", "boxed"]);
    ok(&dir.0, &["subs", "export", "out.ass"]);
    let ass = std::fs::read_to_string(dir.0.join("out.ass")).unwrap();
    assert!(
        ass.contains(",&H4C000000,&H00000000,0,0,0,0,100,100,0,0,3,10,0,5,"),
        "{ass}"
    );

    // Turkish captions: the capital of i is İ.
    std::fs::write(
        dir.0.join("tr.json"),
        r#"{"op": "set_track", "args": {"id": "t_subs", "language": "tr"}}"#,
    )
    .unwrap();
    ok(&dir.0, &["apply", "tr.json"]);
    ok(&dir.0, &["subs", "style", "--preset", "bold-highlight"]);
    ok(&dir.0, &["subs", "export", "out.ass"]);
    let ass = std::fs::read_to_string(dir.0.join("out.ass")).unwrap();
    assert!(ass.contains("}Hİ{\\r} (THERE)"), "{ass}");

    // A style or a language belongs to subtitle tracks only.
    let video = project["tracks"][0]["id"].as_str().unwrap().to_owned();
    for field in [r#""style": {"uppercase": true}"#, r#""language": "tr""#] {
        std::fs::write(
            dir.0.join("wrong.json"),
            format!(r#"{{"op": "set_track", "args": {{"id": "{video}", {field}}}}}"#),
        )
        .unwrap();
        let out = tandemcut(&dir.0, &["apply", "wrong.json"]);
        assert!(!out.status.success());
        assert!(
            stderr(&out).contains("only subtitle tracks have a"),
            "{}",
            stderr(&out)
        );
    }
}

#[test]
fn text_add_makes_the_title_track_and_text_set_keeps_what_it_leaves_out() {
    let dir = Scratch::project("text");
    assert_eq!(
        ok(
            &dir.0,
            &[
                "text",
                "add",
                "3 tips for\\nfaster edits",
                "--at",
                "0.5",
                "--duration",
                "2.5",
                "--size",
                "72",
                "--color",
                "#FFD400",
                "--y",
                "0.15",
                "--fade",
                "both",
            ],
        ),
        "Added text c_1 on t_text (new text track t_text) at 0:00.500, 0:02.500 long (rev 5).\n"
    );
    // The next one follows on the same track.
    assert_eq!(
        ok(&dir.0, &["text", "add", "Day two", "--duration", "1"]),
        "Added text c_2 on t_text at 0:03.000, 0:01.000 long (rev 6).\n"
    );
    ok(
        &dir.0,
        &["text", "set", "c_1", "--x", "0.25", "--outline", "3"],
    );
    ok(&dir.0, &["text", "set", "c_1", "--family", "Helvetica"]);
    let project: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap())
            .unwrap();
    let track = &project["tracks"][1];
    assert_eq!(track["id"], "t_text");
    assert_eq!(track["kind"], "text");
    assert_eq!(
        track["clips"][0],
        json!({
            "id": "c_1",
            "start": 0.5,
            "duration": 2.5,
            "text": "3 tips for\nfaster edits",
            "style": {"family": "Helvetica", "size": 72, "color": "#FFD400", "outline": 3},
            "position": {"x": 0.25, "y": 0.15},
            "animation": {"in": "fade", "out": "fade"},
        })
    );
    ok(&dir.0, &["validate"]);

    let out = tandemcut(&dir.0, &["text", "set", "c_1"]);
    assert_eq!(out.status.code(), Some(1));
    let out = tandemcut(&dir.0, &["text", "set", "c_9", "--size", "3"]);
    assert_eq!(stderr(&out), "error: no text clip with ID c_9\n");
    ok(&dir.0, &["track", "add", "--kind", "text"]);
    let out = tandemcut(&dir.0, &["text", "add", "x", "--duration", "1"]);
    assert_eq!(
        stderr(&out),
        "error: several text tracks (t_text, t_2); choose one with --track\n"
    );
}

/// `text set --x` keeps the title where `transform` draws it on the other axis: `position`,
/// else the transform's x and y, else the middle, the order titles are drawn in.
#[test]
fn text_set_keeps_the_axis_it_is_not_given() {
    let dir = Scratch::project("text-axis");
    ok(&dir.0, &["text", "add", "Placed", "--duration", "2"]);
    ok(
        &dir.0,
        &[
            "clip",
            "set",
            "c_1",
            "--set",
            r#"transform={"x":0.2,"y":0.8}"#,
        ],
    );
    ok(&dir.0, &["text", "set", "c_1", "--x", "0.6"]);
    let project: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap())
            .unwrap();
    assert_eq!(
        project["tracks"][1]["clips"][0]["position"],
        json!({"x": 0.6, "y": 0.8})
    );
    ok(&dir.0, &["text", "set", "c_1", "--y", "0.1"]);
    let project: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap())
            .unwrap();
    assert_eq!(
        project["tracks"][1]["clips"][0]["position"],
        json!({"x": 0.6, "y": 0.1})
    );
    // With no position yet, --y keeps the x its transform gives.
    ok(
        &dir.0,
        &["text", "add", "Moved", "--at", "3", "--duration", "2"],
    );
    ok(
        &dir.0,
        &[
            "clip",
            "set",
            "c_2",
            "--set",
            r#"transform={"x":0.3,"y":0.7}"#,
        ],
    );
    ok(&dir.0, &["text", "set", "c_2", "--y", "0.4"]);
    let project: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap())
            .unwrap();
    assert_eq!(
        project["tracks"][1]["clips"][1]["position"],
        json!({"x": 0.3, "y": 0.4})
    );
}

/// The clips of the first track as (id, start, transition seconds), from the project file.
fn starts_and_transitions(dir: &Path) -> Vec<(String, f64, Option<f64>)> {
    let project: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("film.tandem.json")).unwrap())
            .unwrap();
    project["tracks"][0]["clips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["id"].as_str().unwrap().to_owned(),
                c["start"].as_f64().unwrap(),
                c["transition_in"]["duration"].as_f64(),
            )
        })
        .collect()
}

#[test]
fn a_transition_moves_the_clip_to_overlap_the_one_before_it() {
    let dir = Scratch::project("transition");
    for args in [
        &["--out", "4"][..],
        &["--in", "4", "--out", "8", "--start", "4"],
        &["--in", "8", "--out", "10", "--start", "8"],
    ] {
        let mut add = vec!["clip", "add", "--track", "t_1", "--asset", "a_talk"];
        add.extend(args);
        ok(&dir.0, &add);
    }
    // What `clip set` says, without the revision.
    let set = |transition: &str| {
        let said = ok(&dir.0, &["clip", "set", "c_2", "--transition", transition]);
        said.split(" (rev ").next().unwrap().to_owned()
    };
    assert_eq!(
        set("fade:0.5"),
        "Updated clip c_2: transition_in fade 0:00.500; moved it to 0:03.500 to overlap clip c_1 \
         by 0:00.500, which leaves 0:00.500 empty before clip c_3"
    );
    let s = |id: &str| id.to_owned();
    assert_eq!(
        starts_and_transitions(&dir.0),
        [
            (s("c_1"), 0.0, None),
            (s("c_2"), 3.5, Some(0.5)),
            (s("c_3"), 8.0, None)
        ]
    );
    // One undo takes the move and the transition back together.
    ok(&dir.0, &["undo"]);
    assert_eq!(starts_and_transitions(&dir.0)[1], (s("c_2"), 4.0, None));
    set("fade:0.5");
    // Shorter: the clip moves later; none: it starts where the clip before it ends.
    assert_eq!(
        set("fade:0.25"),
        "Updated clip c_2: transition_in fade 0:00.250; moved it to 0:03.750 to overlap clip c_1 \
         by 0:00.250"
    );
    assert_eq!(
        set("none"),
        "Updated clip c_2: transition_in none; moved it to 0:04.000, where clip c_1 ends"
    );
    assert_eq!(starts_and_transitions(&dir.0)[1], (s("c_2"), 4.0, None));

    let refused = |id: &str, transition: &str| {
        let out = tandemcut(&dir.0, &["clip", "set", id, "--transition", transition]);
        assert!(!out.status.success());
        stderr(&out)
    };
    assert_eq!(
        refused("c_1", "fade:1"),
        "error: clip c_1 is the first on track t_1; a transition fades from the clip before it\n"
    );
    assert_eq!(
        refused("c_2", "fade:9"),
        "error: clip c_1 lasts 0:04.000, so a transition from it must be shorter than that\n"
    );
    assert!(refused("c_2", "fade:4").contains("must be shorter than that"));
    // The start is rounded to the microsecond: 4 - 3.999 is 0.001, not 0.0009999999999998899.
    set("fade:3.999");
    assert_eq!(
        starts_and_transitions(&dir.0)[1],
        (s("c_2"), 0.001, Some(3.999))
    );
    assert!(refused("c_2", "wipe:1").contains("use fade:SECONDS, for example fade:0.5, or none"));
}

/// `subs style` keeps a font installed on the computer, by family, as it keeps a font asset
/// (#157).
#[test]
fn a_caption_preset_keeps_the_font_family() {
    let dir = Scratch::project("subs-family");
    std::fs::write(
        dir.0.join("in.srt"),
        "1\n00:00:01,000 --> 00:00:02,000\nHi\n\n",
    )
    .unwrap();
    ok(&dir.0, &["subs", "import", "in.srt"]);
    std::fs::write(
        dir.0.join("family.json"),
        r#"{"op": "set_track", "args": {"id": "t_subs", "style": {"family": "Helvetica"}}}"#,
    )
    .unwrap();
    ok(&dir.0, &["apply", "family.json"]);
    ok(&dir.0, &["subs", "style", "--preset", "clean"]);
    let project: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.0.join("film.tandem.json")).unwrap())
            .unwrap();
    assert_eq!(
        project["tracks"][1]["style"],
        json!({"family": "Helvetica", "size": 36, "color": "#FFFFFF", "outline": 2,
               "y": 0.8, "max_chars": 32})
    );
}

/// A text clip's caption-only style fields: the edit goes through, with a warning that names
/// the field, and `validate` lists them as warnings, not problems (#150).
#[test]
fn caption_only_style_fields_on_a_title_warn() {
    let dir = Scratch::project("unused-style");
    ok(&dir.0, &["track", "add", "--kind", "text"]);
    std::fs::write(
        dir.0.join("title.json"),
        r#"{"op": "add_text", "args": {"track": "t_2", "clip": {"id": "c_title", "text": "Hi",
            "start": 0, "duration": 2, "style": {"size": 96, "y": 0.15}}}}"#,
    )
    .unwrap();
    let agent = Some("agent:claude-code");
    let out = tandemcut_env(&dir.0, &["apply", "title.json"], agent);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        stderr(&out),
        "warning: $.tracks[1].clips[0].style.y: text clip c_title: style.y is for subtitle \
         tracks and does nothing here; place the title with position\n"
    );
    // Any edit of the title says so again, even one that leaves its style alone; --json lists it.
    let out = tandemcut(
        &dir.0,
        &["text", "set", "c_title", "--size", "80", "--json"],
    );
    let warnings = &json_out(&out)["warnings"];
    assert_eq!(warnings.as_array().map(Vec::len), Some(1), "{warnings}");
    assert_eq!(warnings[0]["code"], "UNUSED_FIELD");
    // Another edit does not.
    let out = tandemcut_env(&dir.0, &["settings", "--background", "#101014"], agent);
    assert_eq!(stderr(&out), "");
    // A split names both halves: each keeps the style.
    let out = tandemcut(&dir.0, &["clip", "split", "c_title", "--at", "1", "--json"]);
    let warnings = &json_out(&out)["warnings"];
    let paths: Vec<&str> = warnings
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        [
            "$.tracks[1].clips[0].style.y",
            "$.tracks[1].clips[1].style.y"
        ],
        "{warnings}"
    );

    let out = tandemcut(&dir.0, &["validate"]);
    assert!(out.status.success());
    assert_eq!(stdout(&out), "film.tandem.json is valid.\n");
    assert!(
        stderr(&out).starts_with("warning: $.tracks[1].clips[0].style.y: ")
            && stderr(&out).contains("warning: $.tracks[1].clips[1].style.y: "),
        "{}",
        stderr(&out)
    );
    let out = tandemcut(&dir.0, &["validate", "--json"]);
    assert_eq!(json_out(&out), json!([]));
}

/// A project folder can come from someone else. A log that is a link is never written through
/// (the edit is refused and the file it points to stays as it was), and a project that is
/// `/dev/zero` or a pipe is refused at once instead of read forever (#167).
#[cfg(unix)]
#[test]
fn planted_links_devices_and_pipes_are_refused() {
    let dir = Scratch::project("planted");
    let d = &dir.0;
    let log = d.join("film.tandem.log.jsonl");
    // The link points to a copy of the real log, so reading it works and only the write is left
    // to refuse.
    let target = d.join("elsewhere.jsonl");
    std::fs::rename(&log, &target).unwrap();
    let kept = std::fs::read_to_string(&target).unwrap();
    std::os::unix::fs::symlink(&target, &log).unwrap();
    let before = std::fs::read(d.join("film.tandem.json")).unwrap();
    let out = tandemcut(d, &["marker", "add", "--at", "1"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("not a regular file"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), kept);
    assert_eq!(std::fs::read(d.join("film.tandem.json")).unwrap(), before);

    let started = std::time::Instant::now();
    let out = tandemcut(d, &["summary", "--project", "/dev/zero"]);
    assert!(!out.status.success());
    let pipe = d.join("pipe.tandem.json");
    if Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .is_ok_and(|s| s.success())
    {
        let out = tandemcut(d, &["summary", "--project", pipe.to_str().unwrap()]);
        assert!(!out.status.success());
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}
