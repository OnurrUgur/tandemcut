//! The write protocol: log, lock, conflicts, outside edits, crash recovery, and two real
//! processes editing one file at the same time.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tandemcut_core::log::{self, Actor};
use tandemcut_core::ops::{self, Checks, Op};
use tandemcut_core::session::LOCK_TIMEOUT;
use tandemcut_core::{
    ActorFilter, ApplyError, Conflict, Project, Selector, Session, read_file, to_canonical_string,
};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir =
            std::env::temp_dir().join(format!("tandemcut-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    /// Writes the example project from docs/project-format.md at revision 0.
    fn example(&self) -> PathBuf {
        let doc = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/project-format.md"
        ))
        .unwrap();
        let start = doc.find("```json\n").unwrap() + 8;
        let end = start + doc[start..].find("\n```").unwrap();
        let mut project: Project = serde_json::from_str(&doc[start..end]).unwrap();
        project.rev = 0;
        project.head = Some(tandemcut_core::content_hash(&project));
        let path = self.0.join("film.tandem.json");
        tandemcut_core::write_file(&path, &project).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn op(value: Value) -> Op {
    serde_json::from_value(value).unwrap()
}

fn without_rev(mut p: Project) -> Project {
    p.rev = 0;
    p.head = None;
    p
}

fn records(path: &Path) -> Vec<log::Record> {
    log::read(&log::log_path(path)).unwrap()
}

#[test]
fn apply_logs_one_record_per_operation() {
    let dir = Scratch::new("basic");
    let path = dir.example();
    let mut s = Session::open(&path, Actor::Agent("claude-code".into())).unwrap();
    let applied = s
        .apply(
            vec![
                op(json!({"op": "trim_clip", "args": {"id": "c_1", "out": 10.9}})),
                op(json!({"op": "add_clip", "args": {"track": "t_overlay", "clip": {"asset": "a_broll", "start": 12, "in": 0, "out": 1}}})),
                op(json!({"op": "add_marker", "args": {"marker": {"time": 2}}})),
            ],
            0,
        )
        .unwrap();
    assert_eq!(applied.rev, 3);
    // IDs continue after the highest number in use: c_1..c_5 and m_1 exist.
    assert_eq!(applied.created_ids, ["c_6", "m_2"]);

    let file = read_file(&path).unwrap();
    assert_eq!(file.rev, 3);
    assert_eq!(
        file.head.as_deref(),
        Some(tandemcut_core::content_hash(&file).as_str())
    );
    let log = records(&path);
    assert_eq!(log.len(), 3);
    let first = &log[0];
    assert_eq!((first.rev, first.base), (1, 0));
    assert_eq!(first.by, "agent:claude-code");
    assert_eq!(first.op, "trim_clip");
    assert_eq!(first.args, json!({"id": "c_1", "out": 10.9}));
    assert_eq!(
        Value::Object(first.pre.clone()),
        json!({"clips.c_1.out": 11})
    );
    assert_eq!(
        first.inv,
        Some(json!({"op": "trim_clip", "args": {"id": "c_1", "out": 11}}))
    );
    assert!(
        log.iter()
            .all(|r| r.batch == log[0].batch && r.session.as_deref() == Some(s.id()))
    );
    let line = std::fs::read_to_string(log::log_path(&path)).unwrap();
    assert!(line.starts_with(r#"{"rev":1,"base":0,"at":""#), "{line}");

    // The lock file sits next to the project.
    assert!(log::lock_path(&path).exists());
}

#[test]
fn an_operation_that_changes_nothing_is_not_logged() {
    let dir = Scratch::new("noop");
    let path = dir.example();
    let mut s = Session::open(&path, Actor::Cli).unwrap();
    let out = s.project().tracks[0].clips.as_ref().unwrap()[0].source_out;
    let written = std::fs::read(&path).unwrap();

    // Trimming to where the clip already ends: nothing logged, nothing written (#59).
    let applied = s
        .apply(
            vec![op(
                json!({"op": "trim_clip", "args": {"id": "c_1", "out": out}}),
            )],
            0,
        )
        .unwrap();
    assert_eq!((applied.rev, applied.changed), (0, 0));
    assert!(records(&path).is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), written);

    // In a batch, only the operations that change something are logged.
    let applied = s
        .apply(
            vec![
                op(json!({"op": "trim_clip", "args": {"id": "c_1", "out": out}})),
                op(json!({"op": "add_marker", "args": {"marker": {"time": 2}}})),
            ],
            0,
        )
        .unwrap();
    assert_eq!((applied.rev, applied.changed), (1, 1));
    let log = records(&path);
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].op, "add_marker");
}

#[test]
fn same_field_is_a_conflict_other_fields_merge() {
    let dir = Scratch::new("conflict");
    let path = dir.example();
    let mut app = Session::open(&path, Actor::App).unwrap();
    let mut agent = Session::open(&path, Actor::Agent("claude-code".into())).unwrap();

    app.apply(
        vec![op(
            json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.5}}),
        )],
        0,
    )
    .unwrap();

    // The agent still works from revision 0.
    let err = agent
        .apply(
            vec![op(
                json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.8}}),
            )],
            0,
        )
        .unwrap_err();
    let ApplyError::Conflict(conflict) = err else {
        panic!("expected a conflict, got {err}");
    };
    assert_eq!(conflict.op, "set_clip");
    assert_eq!(conflict.mismatches[0].path, "clips.c_3.opacity");
    assert_eq!(conflict.mismatches[0].expected, json!(1));
    assert_eq!(conflict.mismatches[0].found, json!(0.5));
    assert_eq!(conflict.theirs.len(), 1);
    assert_eq!(conflict.theirs[0].by, "human:app");
    assert_eq!(
        read_file(&path).unwrap().rev,
        1,
        "a conflict writes nothing"
    );

    // A different field of the same clip, from the same old revision, still applies.
    let applied = agent
        .apply(
            vec![op(
                json!({"op": "set_clip", "args": {"id": "c_3", "fade_in": 0.2}}),
            )],
            0,
        )
        .unwrap();
    assert_eq!(applied.rev, 2);
    let file = read_file(&path).unwrap();
    let clip = &file.tracks[1].clips()[0];
    assert_eq!((clip.opacity, clip.fade_in), (Some(0.5), Some(0.2)));

    // Removing a clip someone else changed is a conflict too.
    let err = agent.apply(
        vec![op(json!({"op": "remove_clip", "args": {"id": "c_3"}}))],
        0,
    );
    assert!(matches!(err, Err(ApplyError::Conflict(_))));
}

#[test]
fn ids_are_never_reused() {
    let dir = Scratch::new("ids");
    let path = dir.example();
    let rev0 = read_file(&path).unwrap();
    let mut s = Session::open(&path, Actor::Cli).unwrap();
    s.apply(
        vec![op(json!({"op": "remove_clip", "args": {"id": "c_3"}}))],
        0,
    )
    .unwrap();
    let err = s
        .apply(
            vec![op(json!({"op": "add_clip", "args": {"track": "t_overlay", "clip": {"id": "c_3", "asset": "a_broll", "start": 4, "in": 0, "out": 1}}}))],
            1,
        )
        .unwrap_err();
    assert!(
        matches!(&err, ApplyError::Rejected { error, .. } if error.code == "ID_REUSED"),
        "{err}"
    );
    let err = s
        .apply(
            vec![op(
                json!({"op": "add_marker", "args": {"marker": {"id": "m 2", "time": 1}}}),
            )],
            1,
        )
        .unwrap_err();
    assert!(
        matches!(&err, ApplyError::Rejected { error, .. } if error.code == "BAD_ID"),
        "{err}"
    );

    // Undo brings the clip back under its own ID: the stored inverse, applied as a new change.
    let undone = s.undo(Selector::Rev(1)).unwrap();
    assert!(undone.created_ids.is_empty(), "undo creates nothing new");
    let restored = without_rev(read_file(&path).unwrap());
    assert_eq!(
        to_canonical_string(&restored),
        to_canonical_string(&without_rev(rev0))
    );
    assert!(restored.tracks[1].clips().iter().any(|c| c.id == "c_3"));
}

#[test]
fn changes_that_break_the_project_are_refused() {
    let dir = Scratch::new("invalid");
    let path = dir.example();
    let mut s = Session::open(&path, Actor::Cli).unwrap();
    // c_2 would overlap c_1 by more than its transition.
    let err = s
        .apply(
            vec![op(
                json!({"op": "move_clip", "args": {"id": "c_2", "start": 2}}),
            )],
            0,
        )
        .unwrap_err();
    assert!(matches!(err, ApplyError::Invalid(_)), "{err}");
    assert!(records(&path).is_empty());
    assert_eq!(read_file(&path).unwrap().rev, 0);
}

#[test]
fn direct_edits_are_logged_with_their_patch() {
    let dir = Scratch::new("external");
    let path = dir.example();
    let mut s = Session::open(&path, Actor::Cli).unwrap();
    assert!(log::last_path(&path).exists(), "a clean open keeps a copy");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("\"Main\"", "\"Talking head\"")).unwrap();

    // The hand edit is logged with its patch. A change made before it was seen still applies,
    // because it does not touch what the edit changed.
    let applied = s
        .apply(
            vec![op(
                json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.5}}),
            )],
            0,
        )
        .unwrap();
    assert_eq!(applied.rev, 2);
    let log = records(&path);
    assert_eq!(log.len(), 2);
    assert_eq!((log[0].rev, log[0].base), (1, 0));
    assert_eq!(log[0].op, "external_edit");
    assert_eq!(log[0].by, "external");
    assert_eq!(
        log[0].args,
        json!({"patch": [{"op": "replace", "path": "/tracks/0/name", "value": "Talking head"}]})
    );
    assert_eq!(
        log[0].inv,
        Some(json!({"op": "patch", "args": {"patch": [
            {"op": "replace", "path": "/tracks/0/name", "value": "Main"}
        ]}}))
    );
    assert_eq!(log[1].op, "set_clip");
    let file = read_file(&path).unwrap();
    assert_eq!(file.tracks[0].name.as_deref(), Some("Talking head"));
    assert_eq!(file.tracks[1].clips()[0].opacity, Some(0.5));
    assert_eq!(read_file(&log::last_path(&path)).unwrap(), file);
}

/// Without the copy of the last logged state, a direct edit is logged without a patch: it
/// cannot be undone, and anything made before it conflicts (the behaviour before #25).
#[test]
fn a_direct_edit_without_a_copy_is_logged_without_a_patch() {
    let dir = Scratch::new("external-no-copy");
    let path = dir.example();
    let mut s = Session::open(&path, Actor::Cli).unwrap();
    std::fs::remove_file(log::last_path(&path)).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("\"Main\"", "\"Talking head\"")).unwrap();
    let set_opacity = || {
        vec![op(
            json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.5}}),
        )]
    };

    let Err(ApplyError::Conflict(c)) = s.apply(set_opacity(), 0) else {
        panic!("a change made before an unpatched hand edit must conflict");
    };
    assert!(c.external_edit);
    assert_eq!(c.theirs.len(), 1);
    let log = records(&path);
    assert_eq!(log.len(), 1);
    assert_eq!(
        (log[0].op.as_str(), &log[0].args),
        ("external_edit", &json!({}))
    );
    assert!(log[0].inv.is_none());

    // After reading the file again, editing continues, and the copy is back.
    let base = s.reload().unwrap().rev;
    assert_eq!(base, 1);
    assert_eq!(s.apply(set_opacity(), base).unwrap().rev, 2);
    assert!(log::last_path(&path).exists());
}

/// The case from the review of PR #49: an agent read revision 0, a person changed a volume by
/// hand, then the agent set the same volume. The hand edit must survive.
#[test]
fn a_stale_change_never_overwrites_a_hand_edit() {
    let dir = Scratch::new("hand-edit");
    let path = dir.example();
    let mut agent = Session::open(&path, Actor::Agent("claude".into())).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("\"volume\": 0.25", "\"volume\": 0.9")).unwrap();

    let result = agent.apply(
        vec![op(
            json!({"op": "set_clip", "args": {"id": "c_5", "volume": 0.1}}),
        )],
        0,
    );
    let Err(ApplyError::Conflict(c)) = result else {
        panic!("expected a conflict, got {result:?}");
    };
    assert!(!c.external_edit, "the patch lets the normal check run");
    assert_eq!(c.mismatches.len(), 1);
    assert_eq!(c.mismatches[0].path, "clips.c_5.volume");
    assert_eq!(c.mismatches[0].expected, json!(0.25));
    assert_eq!(c.mismatches[0].found, json!(0.9));
    assert_eq!(c.theirs[0].op, "external_edit");
    let file = read_file(&path).unwrap();
    assert_eq!(file.tracks[4].clips()[0].volume, Some(0.9));
    assert_eq!(file.rev, 1);
}

/// A hand edit that breaks the project is refused: nothing is logged or written, and the file
/// keeps the edit so it can be fixed.
#[test]
fn an_invalid_hand_edit_is_refused() {
    let dir = Scratch::new("hand-edit-invalid");
    let path = dir.example();
    Session::open(&path, Actor::Cli).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let broken = text.replace("\"volume\": 0.25", "\"volume\": 5");
    std::fs::write(&path, &broken).unwrap();

    let err = Session::open(&path, Actor::Cli).err().expect("refused");
    let ApplyError::EditedInvalid(issues) = &err else {
        panic!("expected EditedInvalid, got {err}");
    };
    assert_eq!(issues[0].code, "OUT_OF_RANGE");
    assert!(
        err.to_string()
            .starts_with("the file was edited directly and is now invalid")
    );
    assert!(records(&path).is_empty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);

    // Fixed by hand, it is logged as one edit.
    std::fs::write(&path, text.replace("\"volume\": 0.25", "\"volume\": 0.5")).unwrap();
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().rev, 1);
    assert_eq!(records(&path)[0].op, "external_edit");
}

/// A hand edit that gives a field the wrong type (`"start": "1:02"`) is an invalid hand edit too,
/// not an unreadable file.
#[test]
fn a_hand_edit_with_a_wrong_type_is_refused_as_invalid() {
    let dir = Scratch::new("hand-edit-type");
    let path = dir.example();
    Session::open(&path, Actor::Cli).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let broken = text.replace("\"volume\": 0.25", "\"volume\": \"loud\"");
    assert_ne!(broken, text);
    std::fs::write(&path, &broken).unwrap();

    let err = Session::open(&path, Actor::Cli).err().expect("refused");
    let ApplyError::EditedInvalid(issues) = &err else {
        panic!("expected EditedInvalid, got {err}");
    };
    assert_eq!(issues[0].code, "BAD_SHAPE");
    assert!(issues[0].path.contains("volume"), "{}", issues[0]);
    assert!(records(&path).is_empty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
}

/// After a crash, an invalid hand edit cancels the crashed change once; opening again while the
/// file is still refused adds nothing to the log.
#[test]
fn a_crash_then_an_invalid_hand_edit_is_cancelled_once() {
    let dir = Scratch::new("abort-invalid");
    let path = dir.example();
    assert!(!spawn_child("crash", &path, &[]).wait().unwrap().success());
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("\"volume\": 0.25", "\"volume\": 5")).unwrap();

    for _ in 0..3 {
        let err = Session::open(&path, Actor::Cli).err().expect("refused");
        assert!(matches!(err, ApplyError::EditedInvalid(_)), "{err}");
    }
    let ops: Vec<String> = records(&path).into_iter().map(|r| r.op).collect();
    assert_eq!(ops, ["set_clip", "aborted"]);

    std::fs::write(&path, text.replace("\"volume\": 0.25", "\"volume\": 0.9")).unwrap();
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().tracks[4].clips()[0].volume, Some(0.9));
    let ops: Vec<String> = records(&path).into_iter().map(|r| r.op).collect();
    assert_eq!(ops, ["set_clip", "aborted", "external_edit"]);
}

/// A file written before the width rule changed (#53) keeps its old layout and `head` until the
/// next change; it is not taken for a hand edit.
#[test]
fn a_file_in_the_layout_before_53_is_not_a_hand_edit() {
    let dir = Scratch::new("legacy-layout");
    let path = dir.example();
    let mut project = read_file(&path).unwrap();
    project.markers = Some(vec![
        serde_json::from_value(json!({"id": "m_1", "time": 1, "label": "ş".repeat(40)})).unwrap(),
    ]);
    let legacy = tandemcut_core::canonical::legacy_file_for_tests(&project);
    project.head = None;
    assert_ne!(
        legacy,
        tandemcut_core::to_canonical_string(&project),
        "the layouts differ"
    );
    std::fs::write(&path, &legacy).unwrap();

    let mut s = Session::open(&path, Actor::Cli).unwrap();
    assert!(records(&path).is_empty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), legacy);

    // The next change writes the current layout.
    s.apply(
        vec![op(
            json!({"op": "set_clip", "args": {"id": "c_5", "volume": 0.5}}),
        )],
        0,
    )
    .unwrap();
    let written = read_file(&path).unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        tandemcut_core::to_canonical_string(&written)
    );
    assert_eq!(records(&path).len(), 1);
}

/// Changing only the layout of the file, or its `rev`, logs nothing.
#[test]
fn a_formatting_only_edit_logs_nothing() {
    let dir = Scratch::new("hand-edit-format");
    let path = dir.example();
    let canonical = {
        Session::open(&path, Actor::Cli).unwrap();
        std::fs::read_to_string(&path).unwrap()
    };
    let value: Value = serde_json::from_str(&canonical).unwrap();
    let mut squashed = serde_json::to_string(&value).unwrap();
    squashed = squashed.replace("\"rev\":0", "\"rev\":7");
    std::fs::write(&path, &squashed).unwrap();

    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().rev, 0);
    assert!(records(&path).is_empty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), canonical);
}

/// An ID that one direct edit created and a later one removed is in neither the file nor any
/// operation, but it is in their patches, so it is never handed out again.
#[test]
fn ids_from_direct_edits_are_never_reused() {
    let dir = Scratch::new("hand-edit-ids");
    let path = dir.example();
    let mut s = Session::open(&path, Actor::Cli).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    // Rename c_5 to c_42 by hand, then rename it back.
    std::fs::write(&path, text.replace("\"c_5\"", "\"c_42\"")).unwrap();
    s.reload().unwrap();
    Session::open(&path, Actor::Cli).unwrap();
    let renamed = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, renamed.replace("\"c_42\"", "\"c_5\"")).unwrap();
    Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(records(&path).len(), 2);

    let base = s.reload().unwrap().rev;
    let applied = s
        .apply(
            vec![op(
                json!({"op": "add_clip", "args": {"track": "t_music", "clip": {
                    "asset": "a_music", "start": 60, "in": 0, "out": 1
                }}}),
            )],
            base,
        )
        .unwrap();
    assert_eq!(applied.created_ids, ["c_43"]);
}

/// Callers cannot send a raw patch; it only takes back a direct edit.
#[test]
fn callers_cannot_send_a_patch() {
    let dir = Scratch::new("raw-patch");
    let path = dir.example();
    let mut s = Session::open(&path, Actor::Cli).unwrap();
    let err = s
        .apply(
            vec![op(json!({"op": "patch", "args": {"patch": [
                {"op": "replace", "path": "/tracks/0/name", "value": "x"}
            ]}}))],
            0,
        )
        .unwrap_err();
    assert!(matches!(&err, ApplyError::Rejected { error, .. } if error.code == "BAD_ARGS"));
}

#[test]
fn a_stale_base_is_rebuilt_from_the_log() {
    let dir = Scratch::new("rebuild");
    let path = dir.example();
    let mut a = Session::open(&path, Actor::App).unwrap();
    let mut b = Session::open(&path, Actor::Cli).unwrap();
    // A splits c_5 and moves the marker; B, still at revision 0, sets c_1's volume.
    a.apply(
        vec![
            op(json!({"op": "split_clip", "args": {"id": "c_5", "at": 10}})),
            op(json!({"op": "remove_marker", "args": {"id": "m_1"}})),
        ],
        0,
    )
    .unwrap();
    b.apply(
        vec![op(
            json!({"op": "set_clip", "args": {"id": "c_1", "volume": 0.5}}),
        )],
        0,
    )
    .unwrap();
    // B's add of the old marker conflicts: A removed it.
    let err = b.apply(
        vec![op(json!({"op": "remove_marker", "args": {"id": "m_1"}}))],
        0,
    );
    assert!(matches!(err, Err(ApplyError::Conflict(_))));
    assert_eq!(read_file(&path).unwrap().rev, 3);
}

// ---- other processes -------------------------------------------------------------------------

const CHILD_ENV: &str = "TANDEMCUT_TEST_CHILD";

/// Runs this test binary again as a child process that does one job (see `child`).
fn spawn_child(job: &str, path: &Path, extra: &[(&str, String)]) -> std::process::Child {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["child", "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, job)
        .env("TANDEMCUT_TEST_FILE", path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (k, v) in extra {
        cmd.env(k, v);
    }
    cmd.spawn().unwrap()
}

/// The child side. Does nothing when run as a normal test.
#[test]
fn child() {
    let Ok(job) = std::env::var(CHILD_ENV) else {
        return;
    };
    let path = PathBuf::from(std::env::var("TANDEMCUT_TEST_FILE").unwrap());
    match job.as_str() {
        "crash" => {
            let mut s = Session::open(&path, Actor::Cli).unwrap();
            s.crash_after_log_for_tests();
            let _ = s.apply(
                vec![op(
                    json!({"op": "set_clip", "args": {"id": "c_5", "volume": 0.5}}),
                )],
                0,
            );
            unreachable!("the session ends the process after writing the log");
        }
        "crash-absorb" => {
            // A hand edit, noticed by the next change; the process ends once the edit is logged.
            let mut s = Session::open(&path, Actor::Cli).unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            std::fs::write(&path, text.replace("\"Main\"", "\"Talking head\"")).unwrap();
            s.crash_after_log_for_tests();
            let _ = s.apply(
                vec![op(
                    json!({"op": "set_clip", "args": {"id": "c_5", "volume": 0.5}}),
                )],
                0,
            );
            unreachable!("the session ends the process after logging the hand edit");
        }
        "greedy" => {
            // Reads the project again and again, keeping the lock 20 ms each time and taking it
            // again the moment it lets go.
            let mut s = Session::open(&path, Actor::Cli).unwrap();
            s.hold_lock_for_tests(Duration::from_millis(20));
            let stop = path.with_extension("stop");
            std::fs::write(path.with_extension("ready"), "").unwrap();
            while !stop.exists() {
                s.reload().unwrap();
            }
        }
        "worker" => {
            let name = std::env::var("TANDEMCUT_TEST_NAME").unwrap();
            let secs: f64 = std::env::var("TANDEMCUT_TEST_SECS")
                .unwrap()
                .parse()
                .unwrap();
            worker(&path, &name, Duration::from_secs_f64(secs));
        }
        other => panic!("unknown child job {other}"),
    }
}

/// Edits the same few fields as the other worker, sometimes from a stale read. For every change
/// that goes through it prints what it read itself before deciding the change, at its own
/// revision (`read <rev> <path> <value>`), then its tally: `applied <n> conflicts <n> session
/// <id> undos <n>`. With `TANDEMCUT_TEST_UNDO` set it also undoes and redoes its own changes.
/// `TANDEMCUT_TEST_BROKEN_PRE` names a path to leave out of every `pre`, to break D7 on purpose.
fn worker(path: &Path, name: &str, time: Duration) {
    let mut s = Session::open(path, Actor::Agent(name.into())).unwrap();
    both_ready(path, name);
    let broken = std::env::var("TANDEMCUT_TEST_BROKEN_PRE").ok();
    if let Some(broken) = &broken {
        s.drop_pre_for_tests(broken);
    }
    // With a broken `pre`, every step sets c_5's volume and none undoes, so the stale write the
    // check must catch happens within the time even on a slow machine.
    let undoer = std::env::var("TANDEMCUT_TEST_UNDO").is_ok() && broken.is_none();
    let (mut applied, mut conflicts, mut undos, mut n) = (0u64, 0u64, 0u64, 0u64);
    let mut seed = u64::from(std::process::id());
    let mut rand = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut reads = String::new();
    // Past `time`, both go on until the run has an undo and a clash, which a short run under
    // load can miss by luck, for at most 20 s more. With a broken `pre` nobody undoes, so the
    // time alone decides. Either worker marks what it saw with a file, as `both_ready` does.
    let dir = path.parent().unwrap();
    let (undone, clashed) = (dir.join("seen-undo"), dir.join("seen-clash"));
    let end = Instant::now() + time;
    let give_up = end + Duration::from_secs(20);
    loop {
        let now = Instant::now();
        if now >= give_up
            || (now >= end && (broken.is_some() || (undone.exists() && clashed.exists())))
        {
            break;
        }
        n += 1;
        let base = s.project().rev;
        if rand() % 3 == 0 {
            std::thread::sleep(Duration::from_millis(rand() % 3));
        }
        let value = (rand() % 100) as f64 / 100.0;
        // The operation, and the field it changes, which the worker reads from its own view.
        let pick = if broken.is_some() { 1 } else { rand() % 4 };
        let (op, depends_on) = match pick {
            0 => (
                json!({"op": "set_clip", "args": {"id": "c_3", "opacity": value}}),
                "clips.c_3.opacity",
            ),
            1 => (
                json!({"op": "set_clip", "args": {"id": "c_5", "volume": value}}),
                "clips.c_5.volume",
            ),
            // c_1 must keep overlapping c_2, whose transition_in needs it (7.5 to 7.8 s).
            2 => (
                json!({"op": "trim_clip", "args": {"id": "c_1", "out": 10.75 + value / 4.0}}),
                "clips.c_1.out",
            ),
            _ => (
                json!({"op": "set_track", "args": {"id": "t_music", "name": format!("{name} {n}")}}),
                "tracks.t_music.name",
            ),
        };
        // Now and then take back this worker's newest change, or redo it (#56).
        if undoer && rand() % 5 == 0 {
            let result = if rand() % 2 == 0 {
                s.undo(Selector::Last(Some(ActorFilter::Exact(format!(
                    "agent:{name}"
                )))))
            } else {
                s.redo()
            };
            match result {
                Ok(_) => {
                    undos += 1;
                    if undos == 1 {
                        std::fs::write(&undone, "").unwrap();
                    }
                }
                Err(ApplyError::Conflict(_) | ApplyError::NothingToUndo(_)) => {
                    s.reload().unwrap();
                }
                Err(e) => panic!("{name}: {e}"),
            }
            continue;
        }
        let seen = ops::read_path(&serde_json::to_value(s.project()).unwrap(), depends_on);
        match s.apply(vec![self::op(op)], base) {
            // Setting what is already there logs nothing (#59): no change, no reading.
            Ok(done) if done.changed == 0 => {}
            Ok(done) => {
                applied += 1;
                reads.push_str(&format!("read {} {depends_on} {seen}\n", done.rev));
            }
            Err(ApplyError::Conflict(_)) => {
                conflicts += 1;
                if conflicts == 1 {
                    std::fs::write(&clashed, "").unwrap();
                }
                s.reload().unwrap();
            }
            Err(e) => panic!("{name}: {e}"),
        }
        // Read fresh most of the time; keep a stale view now and then to cause clashes.
        if rand() % 4 != 0 {
            s.reload().unwrap();
        }
    }
    print!("{reads}");
    println!(
        "applied {applied} conflicts {conflicts} session {} undos {undos}",
        s.id()
    );
}

/// A writer waiting for the lock gets it soon even while another process takes it again the
/// moment it lets go, as an editor does that writes and then reads back (#115).
#[test]
fn a_waiting_writer_gets_its_turn() {
    let dir = Scratch::new("turn");
    let path = dir.example();
    let mut child = spawn_child("greedy", &path, &[]);
    let started = Instant::now();
    while !path.with_extension("ready").exists() {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the reader never started"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let t0 = Instant::now();
    let mut s = Session::open(&path, Actor::Cli).expect("the lock came free in time");
    let mut waits = vec![t0.elapsed()];
    for _ in 0..10 {
        // Leave the lock to the other process for a while, as an editor between two changes.
        std::thread::sleep(Duration::from_millis(30));
        let t0 = Instant::now();
        s.reload().expect("the lock came free in time");
        waits.push(t0.elapsed());
    }
    std::fs::write(path.with_extension("stop"), "").unwrap();
    assert!(child.wait().unwrap().success());
    // With the turn file a wait lasts at most one 20 ms read (2 to 25 ms measured); without it
    // the reader keeps taking the lock back and the waits run to hundreds of ms. A median under
    // 100 ms, five reads, tells the two apart while a stall in one wait cannot fail the test;
    // the longest wait only has to stay well inside the 5 s after which a writer gives up.
    let mut sorted = waits.clone();
    sorted.sort();
    let median = sorted[sorted.len() / 2];
    assert!(
        median < Duration::from_millis(100),
        "the median wait for the lock was {median:?}: {waits:?}"
    );
    let longest = sorted[sorted.len() - 1];
    assert!(
        longest < LOCK_TIMEOUT / 2,
        "waited {longest:?} for the lock: {waits:?}"
    );
}

/// Says this worker is ready and waits for the other one, so the two edit at the same time for
/// the whole run however long either took to start (#115).
fn both_ready(path: &Path, name: &str) {
    let dir = path.parent().unwrap();
    std::fs::write(dir.join(format!("ready-{name}")), "").unwrap();
    let started = Instant::now();
    loop {
        let ready = std::fs::read_dir(dir)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .is_ok_and(|e| e.file_name().to_string_lossy().starts_with("ready-"))
            })
            .count();
        if ready == 2 {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the other worker never started"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_crash_between_log_and_json_is_finished_on_open() {
    let dir = Scratch::new("crash");
    let path = dir.example();
    let status = spawn_child("crash", &path, &[]).wait().unwrap();
    assert!(!status.success());
    assert_eq!(read_file(&path).unwrap().rev, 0, "the JSON was not written");
    assert_eq!(records(&path).len(), 1, "the log was");

    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().rev, 1);
    assert_eq!(s.project().tracks[4].clips()[0].volume, Some(0.5));
    assert_eq!(read_file(&path).unwrap().rev, 1);
}

#[test]
fn a_crashed_change_that_no_longer_fits_is_aborted() {
    let dir = Scratch::new("abort");
    let path = dir.example();
    assert!(!spawn_child("crash", &path, &[]).wait().unwrap().success());
    // Before anyone reopens, a person edits the same field by hand.
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("\"volume\": 0.25", "\"volume\": 0.9")).unwrap();

    let copy_head = file_head(&log::last_path(&path));
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().tracks[4].clips()[0].volume, Some(0.9));
    let log = records(&path);
    assert_eq!(log.len(), 3);
    assert_eq!(log[1].op, "aborted");
    assert_eq!(log[1].args, json!({"revs": [1]}));
    // The log is back at the copy's state, the one the hand edit started from (#72).
    assert_eq!(log[1].head.as_deref(), Some(copy_head.as_str()));
    assert_eq!(log[2].op, "external_edit");
    assert_eq!(s.project().rev, 3);
}

#[test]
fn a_crashed_change_is_re_applied_only_if_the_file_was_not_touched() {
    let dir = Scratch::new("abort-other-field");
    let path = dir.example();
    assert!(!spawn_child("crash", &path, &[]).wait().unwrap().success());
    // The hand edit is on another field, but the logged change was made against a file that no
    // longer exists, so it is cancelled rather than replayed over the edit.
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("\"Main\"", "\"Talking head\"")).unwrap();

    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().tracks[0].name.as_deref(), Some("Talking head"));
    assert_eq!(s.project().tracks[4].clips()[0].volume, Some(0.25));
    let ops: Vec<String> = records(&path).into_iter().map(|r| r.op).collect();
    assert_eq!(ops, ["set_clip", "aborted", "external_edit"]);
}

#[test]
fn a_logged_change_that_would_break_the_project_is_not_recovered() {
    let dir = Scratch::new("bad-recovery");
    let path = dir.example();
    // A log record that never reached the JSON and would put a volume out of range.
    let record: log::Record = serde_json::from_value(json!({
        "rev": 1, "base": 0, "at": "2026-12-12T10:00:00.000Z", "by": "cli",
        "op": "set_clip", "args": {"id": "c_5", "volume": 5},
        "pre": {"clips.c_5.volume": 0.25}
    }))
    .unwrap();
    log::append(&log::log_path(&path), &[record]).unwrap();

    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().tracks[4].clips()[0].volume, Some(0.25));
    let log = records(&path);
    assert_eq!(log[1].op, "aborted");
    assert!(tandemcut_core::validate(s.project()).is_empty());
}

#[test]
fn session_ids_are_long_enough_never_to_repeat() {
    let dir = Scratch::new("session-ids");
    let path = dir.example();
    let a = Session::open(&path, Actor::Cli).unwrap();
    let b = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(a.id().len(), 17, "s + 16 hex characters");
    assert_ne!(a.id(), b.id());
}

fn stress_secs() -> f64 {
    std::env::var("TANDEMCUT_STRESS_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3.0)
}

/// What a stress run found.
struct Stress {
    applied: u64,
    conflicts: u64,
    /// Undo and redo calls that went through.
    undos: u64,
    /// Changes that went through although a value the worker read had changed before they were
    /// applied: a stale overwrite (D7). One line each, with the record and both values.
    stale: Vec<String>,
}

/// Two worker processes edit one file for `secs` seconds, or longer until one has undone something
/// and one has clashed (see `worker`); `extra` goes to both. Checks the log and the file, then
/// compares each worker's own reading with the state just before its change was applied. That
/// reading does not come from the session, so a wrong or missing `pre` in an operation shows up
/// here (#50).
fn stress(name: &str, secs: f64, extra: &[(&str, String)]) -> Stress {
    let dir = Scratch::new(name);
    let path = dir.example();
    let start = std::fs::read_to_string(&path).unwrap();

    let children: Vec<_> = ["one", "two"]
        .iter()
        .map(|name| {
            let mut env = vec![
                ("TANDEMCUT_TEST_NAME", (*name).to_owned()),
                ("TANDEMCUT_TEST_SECS", secs.to_string()),
            ];
            env.extend(extra.iter().cloned());
            // One worker undoes and redoes its own changes while the other edits.
            if *name == "two" {
                env.push(("TANDEMCUT_TEST_UNDO", "1".to_owned()));
            }
            (*name, spawn_child("worker", &path, &env))
        })
        .collect();
    let mut tallies = Vec::new();
    let mut reads: std::collections::HashMap<u64, (String, Value)> = Default::default();
    for (worker, child) in children {
        let out = child.wait_with_output().unwrap();
        // A killed worker prints nothing, so name it and say how it ended.
        assert!(
            out.status.success(),
            "worker {worker} ({}) failed: {}\n{}",
            if worker == "two" {
                "the undoer"
            } else {
                "the editor"
            },
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8(out.stdout).unwrap();
        // libtest may print its own text on the same line, so look for our lines anywhere.
        let mut rest = text.as_str();
        while let Some(at) = rest.find("read ") {
            let line = rest[at..].lines().next().unwrap();
            let mut parts = line.splitn(4, ' ');
            let (_, rev, field, value) = (
                parts.next(),
                parts.next().unwrap(),
                parts.next().unwrap(),
                parts.next().unwrap(),
            );
            let value: Value = serde_json::from_str(value).unwrap();
            reads.insert(rev.parse().unwrap(), (field.to_owned(), value));
            rest = &rest[at + line.len()..];
        }
        let at = text.find("applied ").expect("the worker printed its tally");
        let line = text[at..].lines().next().unwrap().to_owned();
        let parts: Vec<&str> = line.split_whitespace().collect();
        tallies.push((
            parts[1].parse::<u64>().unwrap(),
            parts[3].parse::<u64>().unwrap(),
            parts[5].to_owned(),
            parts[7].parse::<u64>().unwrap(),
        ));
    }

    let log = records(&path);
    let file = read_file(&path).unwrap();
    // Revisions are 1..n without gaps, and the file is at the last one.
    assert!(log.iter().enumerate().all(|(i, r)| r.rev == i as u64 + 1));
    assert_eq!(file.rev, log.len() as u64);
    // No lost change: every change a worker was told succeeded is in the log, and nothing else.
    for (applied, _, session, undos) in &tallies {
        let mine = || {
            log.iter()
                .filter(move |r| r.session.as_deref() == Some(session.as_str()))
        };
        let logged = mine().filter(|r| r.undoes.is_none()).count() as u64;
        assert_eq!(logged, *applied, "worker {session}");
        let undo_batches: std::collections::HashSet<_> = mine()
            .filter(|r| r.undoes.is_some())
            .map(|r| r.batch.clone())
            .collect();
        assert_eq!(undo_batches.len() as u64, *undos, "worker {session}");
    }
    let edits = log.iter().filter(|r| r.undoes.is_none()).count();
    assert_eq!(reads.len(), edits, "a reading for every change");
    // Replay the log from the start. Before each change, the values its `pre` names and the
    // value its worker read must both be what the file held then.
    let mut state: Value = serde_json::from_str(&start).unwrap();
    let mut stale = Vec::new();
    for record in &log {
        for (path, expected) in &record.pre {
            assert!(
                ops::same_value(expected, &ops::read_path(&state, path)),
                "rev {} applied over a change it did not see at {path}",
                record.rev
            );
        }
        // An undo or redo has no reading of its own: its `pre` is what it expected.
        if let Some((field, seen)) = reads.get(&record.rev)
            && let before = ops::read_path(&state, field)
            && !ops::same_value(seen, &before)
        {
            stale.push(format!(
                "rev {} ({} {}): the worker read {field} = {seen}, but it was {before}",
                record.rev, record.op, record.args
            ));
        }
        let op = Op::from_parts(&record.op, &record.args).unwrap();
        ops::apply(&mut state, &op, Checks::default()).unwrap();
    }
    // Every logged change made it into the JSON.
    let mut replayed: Project = serde_json::from_value(state).unwrap();
    replayed.rev = file.rev;
    replayed.head = file.head.clone();
    assert_eq!(to_canonical_string(&replayed), to_canonical_string(&file));

    Stress {
        applied: tallies.iter().map(|t| t.0).sum(),
        conflicts: tallies.iter().map(|t| t.1).sum(),
        undos: tallies.iter().map(|t| t.3).sum(),
        stale,
    }
}

#[test]
fn two_processes_edit_one_file() {
    let secs = stress_secs();
    let run = stress("stress", secs, &[]);
    eprintln!(
        "{secs} s: {} changes applied, {} undos and redos, {} conflicts reported",
        run.applied, run.undos, run.conflicts
    );
    assert!(
        run.applied > 0 && run.conflicts > 0,
        "the test did not create any clash"
    );
    assert!(run.undos > 0, "the test did not undo or redo anything");
    assert!(
        run.stale.is_empty(),
        "stale changes got through:\n{}",
        run.stale.join("\n")
    );
}

/// The check above can fail: with `volume` left out of `set_clip`'s `pre`, a change made from a
/// stale read of the volume goes through, and the workers' own readings show it.
#[test]
fn the_stress_test_catches_a_missing_pre() {
    let run = stress(
        "stress-broken",
        stress_secs().min(2.0),
        &[("TANDEMCUT_TEST_BROKEN_PRE", "clips.c_5.volume".to_owned())],
    );
    assert!(
        run.stale
            .iter()
            .any(|line| line.contains("clips.c_5.volume")),
        "a set_clip without volume in its pre was not caught ({} changes, {} conflicts)",
        run.applied,
        run.conflicts
    );
}

/// A conflict lists the other side's change even when it names the same thing another way:
/// a caption inside a track's caption list (#51).
#[test]
fn theirs_lists_changes_to_the_track_that_holds_the_thing() {
    let rejected = |path: &Path, first: Value, second: Value| -> Conflict {
        let mut app = Session::open(path, Actor::App).unwrap();
        let mut agent = Session::open(path, Actor::Agent("claude-code".into())).unwrap();
        let base = app.project().rev;
        app.apply(vec![op(first)], base).unwrap();
        match agent.apply(vec![op(second)], base) {
            Err(ApplyError::Conflict(c)) => c,
            other => panic!("expected a conflict, got {other:?}"),
        }
    };

    // Their replace_captions, our set_caption.
    let dir = Scratch::new("theirs-captions");
    let path = dir.example();
    let c = rejected(
        &path,
        json!({"op": "replace_captions", "args": {"track": "t_subs", "captions": [
            {"id": "s_9", "start": 0, "end": 1, "text": "new"}]}}),
        json!({"op": "set_caption", "args": {"id": "s_1", "text": "fixed"}}),
    );
    assert_eq!(c.mismatches[0].path, "captions.s_1.text");
    assert_eq!(c.theirs.len(), 1, "{:?}", c.theirs);
    assert_eq!(c.theirs[0].op, "replace_captions");

    // And the other way round: their set_caption, our replace_captions.
    let dir = Scratch::new("theirs-captions-2");
    let path = dir.example();
    let c = rejected(
        &path,
        json!({"op": "set_caption", "args": {"id": "s_1", "text": "fixed"}}),
        json!({"op": "replace_captions", "args": {"track": "t_subs", "captions": []}}),
    );
    assert_eq!(c.mismatches[0].path, "tracks.t_subs.captions");
    assert_eq!(c.theirs.len(), 1, "{:?}", c.theirs);
    assert_eq!(c.theirs[0].op, "set_caption");

    // A track is removed only once it is empty, so its clips conflict through remove_clip.
    // Their remove_clip, our clip edit.
    let dir = Scratch::new("theirs-clip");
    let path = dir.example();
    let c = rejected(
        &path,
        json!({"op": "remove_clip", "args": {"id": "c_3"}}),
        json!({"op": "trim_clip", "args": {"id": "c_3", "out": 2}}),
    );
    assert_eq!(c.theirs.len(), 1, "{:?}", c.theirs);
    assert_eq!(c.theirs[0].op, "remove_clip");
}

/// A `replace_captions` that names the clip it was transcribed from also depends on that clip's
/// place (#15): a trim or move of the clip while it was being transcribed conflicts, so captions
/// are never written for times the clip no longer covers; an edit to another clip goes through.
#[test]
fn a_transcription_conflicts_with_a_trim_of_its_clip() {
    let replace = json!({"op": "replace_captions", "args": {"track": "t_subs", "from": 0,
        "to": 7.8, "clip": "c_1",
        "captions": [{"start": 1, "end": 2, "text": "Hello", "clip": "c_1"}]}});
    for (name, theirs, conflicts) in [
        (
            "transcribe-trim",
            json!({"op": "trim_clip", "args": {"id": "c_1", "in": 3.4, "out": 11.2}}),
            true,
        ),
        (
            "transcribe-start",
            json!({"op": "trim_clip", "args": {"id": "c_1", "start": 0.1, "in": 3.3}}),
            true,
        ),
        (
            "transcribe-other",
            json!({"op": "set_clip", "args": {"id": "c_5", "volume": 0.5}}),
            false,
        ),
    ] {
        let dir = Scratch::new(name);
        let path = dir.example();
        let mut agent = Session::open(&path, Actor::Agent("claude-code".into())).unwrap();
        let base = agent.project().rev;
        let mut app = Session::open(&path, Actor::App).unwrap();
        app.apply(vec![op(theirs)], base).unwrap();
        match agent.apply(vec![op(replace.clone())], base) {
            Err(ApplyError::Conflict(c)) if conflicts => {
                assert!(
                    c.mismatches[0].path.starts_with("clips.c_1."),
                    "{name}: {c:?}"
                );
            }
            Ok(_) if !conflicts => {}
            other => panic!("{name}: {other:?}"),
        }
    }
    // A clip that is not in the project is refused.
    let dir = Scratch::new("transcribe-no-clip");
    let path = dir.example();
    let mut agent = Session::open(&path, Actor::Agent("claude-code".into())).unwrap();
    let base = agent.project().rev;
    let mut missing = replace.clone();
    missing["args"]["clip"] = json!("c_99");
    assert!(agent.apply(vec![op(missing)], base).is_err());
}

/// A `replace_captions` with a range depends only on the captions that start in that range
/// (#15): a stale one conflicts with an edit or an added caption inside the range, and goes
/// through over an edit outside it.
#[test]
fn a_ranged_caption_replace_conflicts_only_inside_its_range() {
    let three = json!({"op": "replace_captions", "args": {"track": "t_subs", "captions": [
        {"id": "s_a", "start": 0, "end": 1, "text": "one"},
        {"id": "s_b", "start": 2, "end": 3, "text": "two"},
        {"id": "s_c", "start": 4, "end": 5, "text": "three"}]}});
    let ranged = json!({"op": "replace_captions", "args": {"track": "t_subs", "from": 1.5, "to": 4,
        "captions": [{"id": "s_x", "start": 2, "end": 3, "text": "two again"}]}});
    // Theirs lands first, at the base the agent read; then the agent's ranged replace.
    let run = |name: &str, theirs: Value| -> (PathBuf, Scratch, Result<(), ApplyError>) {
        let dir = Scratch::new(name);
        let path = dir.example();
        let mut app = Session::open(&path, Actor::App).unwrap();
        let base = app.project().rev;
        app.apply(vec![op(three.clone())], base).unwrap();
        let mut agent = Session::open(&path, Actor::Agent("claude-code".into())).unwrap();
        let base = agent.project().rev;
        app.apply(vec![op(theirs)], base).unwrap();
        let result = agent.apply(vec![op(ranged.clone())], base).map(|_| ());
        (path, dir, result)
    };
    let ids = |path: &Path| -> Vec<String> {
        let project = serde_json::to_value(read_file(path).unwrap()).unwrap();
        ops::read_path(&project, "tracks.t_subs")["captions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap().to_owned())
            .collect()
    };

    // Inside the range: their edit to s_b, and a caption they added at 3.2.
    for (name, theirs, their_op) in [
        (
            "ranged-edit-inside",
            json!({"op": "set_caption", "args": {"id": "s_b", "text": "fixed"}}),
            "set_caption",
        ),
        (
            "ranged-add-inside",
            json!({"op": "add_caption", "args": {"track": "t_subs", "index": 2, "caption":
                {"id": "s_n", "start": 3.2, "end": 3.8, "text": "theirs"}}}),
            "add_caption",
        ),
        (
            "ranged-overlapping-range",
            json!({"op": "replace_captions", "args": {"track": "t_subs", "from": 3, "to": 4.5,
                "captions": [{"id": "s_m", "start": 3.2, "end": 3.8, "text": "theirs"}]}}),
            "replace_captions",
        ),
    ] {
        let (_, _dir, result) = run(name, theirs);
        match result {
            Err(ApplyError::Conflict(c)) => {
                assert_eq!(c.mismatches[0].path, "tracks.t_subs.captions@1.5..4");
                assert_eq!(c.theirs.len(), 1, "{name}: {:?}", c.theirs);
                assert_eq!(c.theirs[0].op, their_op, "{name}");
            }
            other => panic!("{name}: expected a conflict, got {other:?}"),
        }
    }

    // Outside the range: their edits to s_a and s_c stay, and the agent's replace goes through.
    let (path, _dir, result) = run(
        "ranged-edit-outside",
        json!({"op": "set_caption", "args": {"id": "s_c", "text": "fixed"}}),
    );
    result.unwrap();
    assert_eq!(ids(&path), ["s_a", "s_x", "s_c"]);
    let project = serde_json::to_value(read_file(&path).unwrap()).unwrap();
    assert_eq!(
        ops::read_path(&project, "captions.s_c.text"),
        json!("fixed")
    );

    // Undo and redo of the ranged replace are exact, and leave their edit alone.
    let mut agent = Session::open(&path, Actor::Agent("claude-code".into())).unwrap();
    agent
        .undo(Selector::Last(Some(ActorFilter::Agent)))
        .unwrap();
    assert_eq!(ids(&path), ["s_a", "s_b", "s_c"]);
    agent.redo().unwrap();
    assert_eq!(ids(&path), ["s_a", "s_x", "s_c"]);
    let summaries: Vec<String> = tandemcut_core::history::read(&path)
        .unwrap()
        .into_iter()
        .map(|c| c.summary)
        .collect();
    assert!(
        summaries
            .iter()
            .any(|s| s == "replaced the captions on t_subs from 1.5 to 4"),
        "{summaries:?}"
    );
    let project = serde_json::to_value(read_file(&path).unwrap()).unwrap();
    assert_eq!(
        ops::read_path(&project, "captions.s_c.text"),
        json!("fixed")
    );
}

/// A person opens the file in a text editor, the agent changes it, then the person saves their
/// older buffer (#58).
fn stale_buffer_save(name: &str, edit: impl FnOnce(String) -> String) -> (Scratch, PathBuf) {
    stale_save_after(
        name,
        json!({"op": "set_clip", "args": {"id": "c_5", "volume": 0.9}}),
        edit,
    )
}

/// [`stale_buffer_save`], with the agent's change `agent_op`.
fn stale_save_after(
    name: &str,
    agent_op: Value,
    edit: impl FnOnce(String) -> String,
) -> (Scratch, PathBuf) {
    let dir = Scratch::new(name);
    let path = dir.example();
    let buffer = std::fs::read_to_string(&path).unwrap();
    let mut agent = Session::open(&path, Actor::Agent("claude-code".into())).unwrap();
    agent.apply(vec![op(agent_op)], 0).unwrap();
    std::fs::write(&path, edit(buffer)).unwrap();
    (dir, path)
}

/// The buffer as an editor's format-on-save would write it: same content, other layout.
fn reformatted(text: &str) -> String {
    let value: Value = serde_json::from_str(text).unwrap();
    serde_json::to_string(&value).unwrap()
}

#[test]
fn a_stale_buffer_that_was_only_reformatted_keeps_the_newest_state() {
    let (_dir, path) = stale_buffer_save("stale-reformatted", |text| reformatted(&text));
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().tracks[4].clips()[0].volume, Some(0.9));
    assert_eq!(s.project().rev, 1);
    assert_eq!(records(&path).len(), 1, "nothing is logged");
}

#[test]
fn a_stale_buffer_without_head_is_merged_from_its_rev() {
    let (_dir, path) = stale_buffer_save("stale-no-head", |text| {
        let mut value: Value = serde_json::from_str(&text).unwrap();
        value.as_object_mut().unwrap().remove("head");
        serde_json::to_string(&value)
            .unwrap()
            .replace("\"Main\"", "\"Talking head\"")
    });
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().tracks[0].name.as_deref(), Some("Talking head"));
    assert_eq!(s.project().tracks[4].clips()[0].volume, Some(0.9));
}

#[test]
fn a_stale_buffer_whose_starting_state_is_unknown_is_a_conflict() {
    let (_dir, path) = stale_buffer_save("stale-unknown-head", |text| {
        let mut value: Value = serde_json::from_str(&text).unwrap();
        value["head"] = json!("0000000000000000");
        serde_json::to_string(&value).unwrap()
    });
    let saved = std::fs::read_to_string(&path).unwrap();
    let Err(ApplyError::Conflict(conflict)) = Session::open(&path, Actor::Cli) else {
        panic!("expected a conflict");
    };
    assert_eq!(conflict.mismatches[0].path, "rev");
    assert_eq!(conflict.mismatches[0].expected, json!(0));
    assert_eq!(conflict.mismatches[0].found, json!(1));
    assert_eq!(conflict.theirs.len(), 1);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    assert_eq!(records(&path).len(), 1);
}

/// The log keeps `1.0` where the file has `1`; that is no change.
#[test]
fn whole_numbers_in_the_log_do_not_make_a_false_conflict() {
    let (_dir, path) = stale_save_after(
        "stale-whole-numbers",
        json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.8}}),
        |text| text.replace("\"#000000\"", "\"#101010\""),
    );
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().settings.background.as_deref(), Some("#101010"));
    assert_eq!(s.project().tracks[1].clips()[0].opacity, Some(0.8));
}

#[test]
fn a_second_save_of_the_same_stale_buffer_keeps_the_first_edit() {
    let (_dir, path) = stale_buffer_save("stale-twice", |text| {
        text.replace("\"#000000\"", "\"#101010\"")
    });
    let buffer = std::fs::read_to_string(&path).unwrap();
    Session::open(&path, Actor::Cli).unwrap();
    std::fs::write(&path, buffer.replace("\"fps\": 30", "\"fps\": 25")).unwrap();
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().settings.background.as_deref(), Some("#101010"));
    assert_eq!(s.project().settings.fps, 25.0);
    assert_eq!(s.project().tracks[4].clips()[0].volume, Some(0.9));
    let log = records(&path);
    assert_eq!(log.len(), 3);
    assert_eq!(
        log[2].args,
        json!({"patch": [{"op": "replace", "path": "/settings/fps", "value": 25}]})
    );
}

/// Removing c_2 changes the list that holds c_1; the conflict names c_1 and the removal.
#[test]
fn a_stale_edit_in_a_list_that_changed_names_the_clip() {
    let (_dir, path) = stale_save_after(
        "stale-shifted",
        json!({"op": "remove_clip", "args": {"id": "c_2"}}),
        |text| text.replace("\"in\": 3.2", "\"in\": 3.5"),
    );
    let Err(ApplyError::Conflict(conflict)) = Session::open(&path, Actor::Cli) else {
        panic!("expected a conflict");
    };
    assert_eq!(conflict.mismatches[0].path, "clips.c_1.in");
    assert_eq!(conflict.mismatches[0].expected, json!(3.2));
    assert_eq!(conflict.theirs.len(), 1);
    assert_eq!(conflict.theirs[0].op, "remove_clip");
}

#[test]
fn a_save_from_a_stale_buffer_keeps_the_agent_change() {
    let (_dir, path) = stale_buffer_save("stale-buffer", |text| {
        text.replace("\"Main\"", "\"Talking head\"")
    });
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().tracks[0].name.as_deref(), Some("Talking head"));
    assert_eq!(s.project().tracks[4].clips()[0].volume, Some(0.9));
    let log = records(&path);
    assert_eq!(log.len(), 2);
    assert_eq!(log[1].op, "external_edit");
    assert_eq!(
        log[1].args,
        json!({"patch": [{"op": "replace", "path": "/tracks/0/name", "value": "Talking head"}]})
    );
}

#[test]
fn a_save_from_a_stale_buffer_that_changes_the_same_thing_is_a_conflict() {
    let (_dir, path) = stale_buffer_save("stale-buffer-conflict", |text| {
        text.replace("\"volume\": 0.25", "\"volume\": 0.5")
    });
    let saved = std::fs::read_to_string(&path).unwrap();
    let err = Session::open(&path, Actor::Cli).err().expect("a conflict");
    let ApplyError::Conflict(conflict) = err else {
        panic!("expected a conflict, got {err}");
    };
    assert_eq!(conflict.mismatches[0].path, "clips.c_5.volume");
    assert_eq!(conflict.mismatches[0].expected, json!(0.25));
    assert_eq!(conflict.mismatches[0].found, json!(0.9));
    let theirs: Vec<u64> = conflict.theirs.iter().map(|r| r.rev).collect();
    assert_eq!(theirs, [1]);
    // Nothing was written: the file is the person's save, and the log has only the agent's change.
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    assert_eq!(records(&path).len(), 1);
}

#[test]
fn undoing_a_hand_edit_names_the_later_change_to_the_same_clip() {
    let dir = Scratch::new("undo-hand-theirs");
    let path = dir.example();
    // The first open keeps a copy of the state, so the hand edit is logged with its patch.
    Session::open(&path, Actor::Cli).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("\"volume\": 0.25", "\"volume\": 0.4")).unwrap();
    let mut s = Session::open(&path, Actor::Cli).unwrap();
    assert!(
        records(&path)[0].inv.is_some(),
        "the hand edit can be undone"
    );
    s.apply(
        vec![op(
            json!({"op": "set_clip", "args": {"id": "c_5", "volume": 0.6}}),
        )],
        1,
    )
    .unwrap();
    let Err(ApplyError::Conflict(conflict)) = s.undo(Selector::Rev(1)) else {
        panic!("expected a conflict");
    };
    let theirs: Vec<(u64, &str)> = conflict
        .theirs
        .iter()
        .map(|r| (r.rev, r.op.as_str()))
        .collect();
    assert_eq!(theirs, [(2, "set_clip")]);
}

#[test]
fn a_crash_while_logging_a_hand_edit_logs_it_once() {
    let dir = Scratch::new("crash-absorb");
    let path = dir.example();
    assert!(
        !spawn_child("crash-absorb", &path, &[])
            .wait()
            .unwrap()
            .success()
    );
    assert_eq!(records(&path).len(), 1, "the hand edit was logged");

    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().rev, 1);
    assert_eq!(s.project().tracks[0].name.as_deref(), Some("Talking head"));
    let ops: Vec<String> = records(&path).into_iter().map(|r| r.op).collect();
    assert_eq!(ops, ["external_edit"]);
    assert_eq!(read_file(&path).unwrap().rev, 1);
}

/// #66: without `.last`, a stale buffer saved over a finished change must not make recovery
/// cancel that change. It is a conflict; taking the hand edit back lets recovery add the change.
#[test]
fn a_stale_save_without_a_last_copy_never_cancels_the_logged_change() {
    let dir = Scratch::new("stale-no-last");
    let path = dir.example();
    let buffer = std::fs::read_to_string(&path).unwrap();
    let mut agent = Session::open(&path, Actor::Agent("claude-code".into())).unwrap();
    agent
        .apply(
            vec![op(
                json!({"op": "set_clip", "args": {"id": "c_5", "volume": 0.9}}),
            )],
            0,
        )
        .unwrap();
    std::fs::remove_file(log::last_path(&path)).unwrap();
    let saved = buffer.replace("\"#000000\"", "\"#112233\"");
    std::fs::write(&path, &saved).unwrap();

    let Err(ApplyError::Conflict(conflict)) = Session::open(&path, Actor::Cli) else {
        panic!("expected a conflict");
    };
    assert_eq!(conflict.op, log::EXTERNAL_EDIT);
    assert_eq!(conflict.mismatches[0].path, "rev");
    assert_eq!(conflict.mismatches[0].expected, json!(0));
    assert_eq!(conflict.mismatches[0].found, json!(1));
    assert_eq!(conflict.theirs.len(), 1);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
    assert_eq!(records(&path).len(), 1, "nothing is logged or cancelled");

    // The person takes the hand edit back: the file is revision 0 again, and the change returns.
    std::fs::write(&path, &buffer).unwrap();
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().rev, 1);
    assert_eq!(s.project().tracks[4].clips()[0].volume, Some(0.9));
    assert_eq!(records(&path).len(), 1);
}

/// Two logged changes, a crash after the second was logged (the file and `.last` stay at the
/// first), then the person saves an editor buffer opened before both. The next open keeps both
/// logged changes and the person's edit, and logs the edit with a patch that undo can use (#70).
#[test]
fn a_stale_save_after_a_crash_keeps_every_logged_change() {
    let dir = Scratch::new("stale-after-crash");
    let path = dir.example();
    let last_path = log::last_path(&path);
    let buffer = std::fs::read_to_string(&path).unwrap();
    let mut agent = Session::open(&path, Actor::Agent("claude-code".into())).unwrap();
    agent
        .apply(
            vec![op(
                json!({"op": "set_clip", "args": {"id": "c_5", "volume": 0.9}}),
            )],
            0,
        )
        .unwrap();
    let file_1 = std::fs::read(&path).unwrap();
    let last_1 = std::fs::read(&last_path).unwrap();
    agent
        .apply(
            vec![op(
                json!({"op": "set_clip", "args": {"id": "c_5", "fade_in": 0.5}}),
            )],
            1,
        )
        .unwrap();
    drop(agent);
    // As if the second change crashed after its log write.
    std::fs::write(&path, &file_1).unwrap();
    std::fs::write(&last_path, &last_1).unwrap();
    std::fs::write(&path, buffer.replace("\"Main\"", "\"Talking head\"")).unwrap();

    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().tracks[0].name.as_deref(), Some("Talking head"));
    let clip = &s.project().tracks[4].clips()[0];
    assert_eq!(clip.volume, Some(0.9));
    assert_eq!(clip.fade_in, Some(0.5));
    let log = records(&path);
    assert_eq!(log.len(), 3, "{log:?}");
    assert_eq!(log[2].op, "external_edit");
    assert_eq!(
        log[2].args,
        json!({"patch": [{"op": "replace", "path": "/tracks/0/name", "value": "Talking head"}]})
    );
}

#[test]
fn a_stale_save_after_a_crashed_hand_edit_keeps_the_hand_edit() {
    let dir = Scratch::new("stale-after-crashed-hand-edit");
    let path = dir.example();
    let last_path = log::last_path(&path);
    let buffer = std::fs::read_to_string(&path).unwrap();
    let mut agent = Session::open(&path, Actor::Agent("claude-code".into())).unwrap();
    agent
        .apply(
            vec![op(
                json!({"op": "set_clip", "args": {"id": "c_5", "volume": 0.9}}),
            )],
            0,
        )
        .unwrap();
    drop(agent);
    let file_1 = std::fs::read(&path).unwrap();
    let last_1 = std::fs::read(&last_path).unwrap();
    let edited = String::from_utf8(file_1.clone())
        .unwrap()
        .replace("second point", "HANDLABEL");
    std::fs::write(&path, edited).unwrap();
    Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(records(&path)[1].op, "external_edit");
    // As if logging the hand edit crashed after its log write, then an old buffer is saved.
    std::fs::write(&path, &file_1).unwrap();
    std::fs::write(&last_path, &last_1).unwrap();
    std::fs::write(&path, buffer.replace("#000000", "#112233")).unwrap();

    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(
        s.project().markers.as_ref().unwrap()[0].label.as_deref(),
        Some("HANDLABEL")
    );
    assert_eq!(s.project().settings.background.as_deref(), Some("#112233"));
    assert_eq!(s.project().tracks[4].clips()[0].volume, Some(0.9));
    let log = records(&path);
    assert_eq!(log.len(), 3, "{log:?}");
    assert_eq!(log[2].op, "external_edit");
    let last: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&last_path).unwrap()).unwrap();
    assert_eq!(last["markers"][0]["label"], "HANDLABEL");
}

/// The `head` a project file carries, as written.
fn file_head(path: &Path) -> String {
    let value: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    value["head"].as_str().unwrap().to_owned()
}

/// Every write logs the `head` the file then carries, on the last record of its batch: changes,
/// undo and logged hand edits alike (#72).
#[test]
fn each_batch_logs_the_head_the_file_carries() {
    let dir = Scratch::new("heads");
    let path = dir.example();
    let mut agent = Session::open(&path, Actor::Agent("claude-code".into())).unwrap();
    agent
        .apply(
            vec![
                op(json!({"op": "set_clip", "args": {"id": "c_5", "volume": 0.9}})),
                op(json!({"op": "set_clip", "args": {"id": "c_5", "fade_in": 0.5}})),
            ],
            0,
        )
        .unwrap();
    let log = records(&path);
    assert_eq!(log[0].head, None);
    assert_eq!(log[1].head.as_deref(), Some(file_head(&path).as_str()));

    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("\"Main\"", "\"Talking head\"")).unwrap();
    drop(Session::open(&path, Actor::Cli).unwrap());
    let log = records(&path);
    assert_eq!(log[2].op, "external_edit");
    assert_eq!(log[2].head.as_deref(), Some(file_head(&path).as_str()));
}

/// `.last` missing and a buffer opened before the agent's second change saved with `rev` raised
/// by hand to the newest: the logged heads show it started from an older state, so it is a
/// conflict and nothing is written. Taking the edit back (the old `rev` included) lets the next
/// open add the logged change to it (#72).
#[test]
fn without_last_a_stale_save_with_a_raised_rev_is_a_conflict() {
    let dir = Scratch::new("stale-raised-rev");
    let path = dir.example();
    let mut agent = Session::open(&path, Actor::Agent("claude-code".into())).unwrap();
    agent
        .apply(
            vec![op(
                json!({"op": "set_clip", "args": {"id": "c_5", "volume": 0.9}}),
            )],
            0,
        )
        .unwrap();
    let buffer = std::fs::read_to_string(&path).unwrap();
    agent
        .apply(
            vec![op(
                json!({"op": "set_clip", "args": {"id": "c_5", "fade_in": 0.5}}),
            )],
            1,
        )
        .unwrap();
    drop(agent);
    std::fs::remove_file(log::last_path(&path)).unwrap();
    let edited = buffer
        .replace("\"Main\"", "\"Talking head\"")
        .replace("\"rev\": 1,", "\"rev\": 2,");
    assert_ne!(edited, buffer.replace("\"Main\"", "\"Talking head\""));
    std::fs::write(&path, &edited).unwrap();
    let logged = std::fs::read(log::log_path(&path)).unwrap();

    // `summary` says what the next change does: a conflict, naming the revision to go back to
    // (#110).
    let project = read_file(&path).unwrap();
    let pending = tandemcut_core::unlogged_edit(&path, &project)
        .unwrap()
        .expect("a hand edit");
    let err = Session::open(&path, Actor::Cli).err().expect("a conflict");
    assert_eq!(pending.code, Some("CONFLICT"));
    assert_eq!(pending.problem.as_deref(), Some(err.to_string().as_str()));
    let ApplyError::Conflict(conflict) = err else {
        panic!("expected a conflict, got {err}");
    };
    assert_eq!(conflict.op, "external_edit");
    assert_eq!(conflict.mismatches[0].path, "head");
    assert_eq!(conflict.mismatches[0].expected, json!(1));
    assert_eq!(conflict.mismatches[0].found, json!(2));
    assert_eq!(conflict.theirs.len(), 1);
    assert_eq!(conflict.theirs[0].rev, 2);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
    assert_eq!(std::fs::read(log::log_path(&path)).unwrap(), logged);
    assert!(!log::last_path(&path).exists());

    // The person takes the edit back: the buffer as it was, at rev 1.
    std::fs::write(&path, &buffer).unwrap();
    let s = Session::open(&path, Actor::Cli).unwrap();
    let clip = &s.project().tracks[4].clips()[0];
    assert_eq!((clip.volume, clip.fade_in), (Some(0.9), Some(0.5)));
    assert_eq!(s.project().rev, 2);
}

/// A fresh clone has no `.last`: a hand edit of the newest state is still logged, without a
/// patch, as before (#72).
#[test]
fn without_last_a_hand_edit_of_the_newest_state_is_logged() {
    let (_dir, path) = stale_save_after(
        "fresh-clone-edit",
        json!({"op": "set_clip", "args": {"id": "c_5", "volume": 0.9}}),
        |text| text,
    );
    // The file is the agent's newest state; the person edits that.
    drop(Session::open(&path, Actor::Cli).unwrap());
    std::fs::remove_file(log::last_path(&path)).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("\"Main\"", "\"Talking head\"")).unwrap();
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().tracks[0].name.as_deref(), Some("Talking head"));
    assert_eq!(s.project().tracks[4].clips()[0].volume, Some(0.9));
    let log = records(&path);
    assert_eq!(log.last().unwrap().op, "external_edit");
    assert_eq!(log.last().unwrap().args, json!({}));
}

/// A log written before #72 has no heads: it still loads, and a stale save without `.last` is
/// handled as before (logged without a patch).
#[test]
fn a_log_without_heads_still_works() {
    let (_dir, path) = stale_buffer_save("old-log", |text| {
        text.replace("\"Main\"", "\"Talking head\"")
            .replace("\"rev\": 0", "\"rev\": 1")
    });
    std::fs::remove_file(log::last_path(&path)).unwrap();
    let log_path = log::log_path(&path);
    let old: String = std::fs::read_to_string(&log_path)
        .unwrap()
        .lines()
        .map(|line| {
            let mut v: Value = serde_json::from_str(line).unwrap();
            v.as_object_mut().unwrap().remove("head");
            format!("{}\n", serde_json::to_string(&v).unwrap())
        })
        .collect();
    assert!(!old.contains("\"head\""));
    std::fs::write(&log_path, old).unwrap();
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().tracks[0].name.as_deref(), Some("Talking head"));
    let log = records(&path);
    assert_eq!(log.len(), 2);
    assert_eq!(log[1].op, "external_edit");
}

/// An `aborted` record carries the head of the state the log went back to, which an earlier
/// record already names. The conflict points to that earlier revision, the one that can be set
/// back, and leaves the cancelled change out of the list (#72).
#[test]
fn without_last_the_conflict_never_names_an_aborted_revision() {
    let dir = Scratch::new("stale-raised-rev-aborted");
    let path = dir.example();
    let mut agent = Session::open(&path, Actor::Agent("claude-code".into())).unwrap();
    agent
        .apply(
            vec![op(
                json!({"op": "set_clip", "args": {"id": "c_5", "fade_in": 0.5}}),
            )],
            0,
        )
        .unwrap();
    drop(agent);
    let buffer = std::fs::read_to_string(&path).unwrap();
    // Rev 2 stops after its log write; then the person edits the rev 1 file by hand.
    assert!(!spawn_child("crash", &path, &[]).wait().unwrap().success());
    std::fs::write(&path, buffer.replace("\"Main\"", "\"Talking head\"")).unwrap();
    let mut s = Session::open(&path, Actor::Cli).unwrap();
    s.apply(
        vec![op(
            json!({"op": "add_marker", "args": {"marker": {"time": 1.0}}}),
        )],
        4,
    )
    .unwrap();
    drop(s);
    let ops: Vec<String> = records(&path).into_iter().map(|r| r.op).collect();
    assert_eq!(
        ops,
        [
            "set_clip",
            "set_clip",
            "aborted",
            "external_edit",
            "add_marker"
        ]
    );
    std::fs::remove_file(log::last_path(&path)).unwrap();
    std::fs::write(&path, buffer.replace("\"rev\": 1,", "\"rev\": 5,")).unwrap();

    let err = Session::open(&path, Actor::Cli).err().expect("a conflict");
    let ApplyError::Conflict(conflict) = err else {
        panic!("expected a conflict, got {err}");
    };
    assert_eq!(conflict.mismatches[0].path, "head");
    assert_eq!(conflict.mismatches[0].expected, json!(1));
    let theirs: Vec<u64> = conflict.theirs.iter().map(|r| r.rev).collect();
    assert_eq!(theirs, [4, 5]);

    // Setting `rev` back to the named revision brings every logged change in.
    std::fs::write(&path, &buffer).unwrap();
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().rev, 5);
    assert_eq!(s.project().tracks[0].name.as_deref(), Some("Talking head"));
    assert_eq!(s.project().markers.as_ref().map(Vec::len), Some(2));
}

/// Changes the file by hand: `edit` gets the project as JSON; `head` is left as it was, so the
/// next open sees a direct edit.
fn hand_edit(path: &Path, edit: impl FnOnce(&mut Value)) {
    let mut value: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    edit(&mut value);
    std::fs::write(path, serde_json::to_string_pretty(&value).unwrap()).unwrap();
}

fn track<'a>(value: &'a mut Value, id: &str) -> &'a mut Value {
    value["tracks"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|t| t["id"] == id)
        .unwrap()
}

/// The example with its subtitle, overlay and text tracks locked through a logged change.
fn locked_example(dir: &Scratch) -> PathBuf {
    let path = dir.example();
    let mut s = Session::open(&path, Actor::Cli).unwrap();
    let lock = |id: &str| op(json!({"op": "set_track", "args": {"id": id, "locked": true}}));
    s.apply(vec![lock("t_subs"), lock("t_overlay"), lock("t_text")], 0)
        .unwrap();
    path
}

fn refused_as_locked(path: &Path) -> String {
    let err = Session::open(path, Actor::Cli).err().expect("refused");
    let ApplyError::Rejected { op, error, .. } = &err else {
        panic!("expected a locked-track refusal, got {err}");
    };
    assert_eq!((op.as_str(), error.code), ("external_edit", "TRACK_LOCKED"));
    error.message.clone()
}

/// A hand edit of a caption, a clip or a text on a locked track is refused like a command:
/// nothing is logged and the file keeps the edit (#104).
#[test]
fn a_hand_edit_of_a_locked_track_is_refused() {
    type Edit = fn(&mut Value);
    let edits: [(&str, Edit); 4] = [
        ("captions.s_1.text", |v| {
            track(v, "t_subs")["captions"][0]["text"] = json!("changed by hand");
        }),
        ("clips.c_3.opacity", |v| {
            track(v, "t_overlay")["clips"][0]["opacity"] = json!(0.5);
        }),
        ("clips.c_4.text", |v| {
            track(v, "t_text")["clips"][0]["text"] = json!("changed by hand");
        }),
        ("removed", |v| {
            let tracks = v["tracks"].as_array_mut().unwrap();
            tracks.retain(|t| t["id"] != "t_subs");
        }),
    ];
    for (field, edit) in edits {
        let dir = Scratch::new("hand-edit-locked");
        let path = locked_example(&dir);
        hand_edit(&path, edit);
        let edited = std::fs::read_to_string(&path).unwrap();
        let message = refused_as_locked(&path);
        assert!(message.contains(field), "{field}: {message}");
        assert!(message.starts_with("the file was edited directly and changes locked track t_"));
        // Refused again, and still nothing logged or written.
        refused_as_locked(&path);
        assert!(records(&path).iter().all(|r| r.op != "external_edit"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
        // `summary` says so without logging anything.
        let project = read_file(&path).unwrap();
        let pending = tandemcut_core::unlogged_edit(&path, &project)
            .unwrap()
            .unwrap();
        assert!(pending.problem.unwrap().contains(field));
    }
}

/// Locking and unlocking by hand still work, and a track unlocked in the same edit that changes
/// it may change, as with `set_track` then an edit in one `apply` (#104).
#[test]
fn locking_and_unlocking_by_hand_still_work() {
    let dir = Scratch::new("hand-edit-unlock");
    let path = locked_example(&dir);
    hand_edit(&path, |v| {
        track(v, "t_subs")["locked"] = json!(false);
        track(v, "t_main")["locked"] = json!(true);
    });
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert!(!s.project().tracks[3].is_locked());
    assert!(s.project().tracks[0].is_locked());
    assert_eq!(records(&path).last().unwrap().op, "external_edit");

    hand_edit(&path, |v| {
        let overlay = track(v, "t_overlay");
        overlay["locked"] = json!(false);
        overlay["clips"][0]["opacity"] = json!(0.5);
    });
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().tracks[1].clips()[0].opacity, Some(0.5));
    assert_eq!(records(&path).last().unwrap().op, "external_edit");
}

/// An edit of a locked and an unlocked track at once is refused whole; with the locked part
/// taken out, the rest is logged (#104).
#[test]
fn a_hand_edit_of_a_locked_and_an_unlocked_track_is_refused_whole() {
    let dir = Scratch::new("hand-edit-mixed");
    let path = locked_example(&dir);
    let logged = records(&path).len();
    let caption = read_file(&path).unwrap().tracks[3].captions()[0]
        .text
        .clone();
    hand_edit(&path, |v| {
        track(v, "t_main")["name"] = json!("Talking head");
        track(v, "t_subs")["captions"][0]["text"] = json!("changed by hand");
    });
    let message = refused_as_locked(&path);
    assert!(message.contains("t_subs (captions.s_1.text)"), "{message}");
    assert_eq!(records(&path).len(), logged);

    hand_edit(&path, |v| {
        track(v, "t_subs")["captions"][0]["text"] = json!(caption);
    });
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().tracks[0].name.as_deref(), Some("Talking head"));
    let log = records(&path);
    assert_eq!(log.len(), logged + 1);
    assert_eq!(
        log.last().unwrap().args,
        json!({"patch": [{"op": "replace", "path": "/tracks/0/name", "value": "Talking head"}]})
    );
}

/// A buffer opened on the locked example, then the agent's `agent_ops`, then the buffer saved
/// with `edit`: the save is merged onto the newest state before the lock check (#58, #104).
fn locked_stale_save(
    name: &str,
    agent_ops: Vec<Value>,
    edit: impl FnOnce(&mut Value),
) -> (Scratch, PathBuf) {
    let dir = Scratch::new(name);
    let path = locked_example(&dir);
    let buffer = std::fs::read_to_string(&path).unwrap();
    let mut agent = Session::open(&path, Actor::Agent("claude-code".into())).unwrap();
    let rev = agent.project().rev;
    agent
        .apply(agent_ops.into_iter().map(op).collect(), rev)
        .unwrap();
    let mut value: Value = serde_json::from_str(&buffer).unwrap();
    edit(&mut value);
    std::fs::write(&path, serde_json::to_string_pretty(&value).unwrap()).unwrap();
    (dir, path)
}

/// The buffer's own edit touches only an unlocked track, while the agent changed a locked one
/// since: `summary` and the next change both take the edit in (#104).
#[test]
fn a_stale_save_that_leaves_locked_tracks_alone_is_taken_in() {
    let (_dir, path) = locked_stale_save(
        "stale-locked-untouched",
        vec![
            json!({"op": "set_track", "args": {"id": "t_overlay", "locked": false}}),
            json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.5}}),
            json!({"op": "set_track", "args": {"id": "t_overlay", "locked": true}}),
        ],
        |v| track(v, "t_main")["name"] = json!("Talking head"),
    );
    let project = read_file(&path).unwrap();
    let pending = tandemcut_core::unlogged_edit(&path, &project)
        .unwrap()
        .expect("a hand edit");
    assert_eq!((pending.problem, pending.code), (None, None));
    let s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(s.project().tracks[0].name.as_deref(), Some("Talking head"));
    assert_eq!(records(&path).last().unwrap().op, "external_edit");
}

/// The buffer's own edit changes a track the agent locked since: `summary` and the next change
/// both refuse it (#104).
#[test]
fn a_stale_save_that_changes_a_track_locked_since_is_refused() {
    let (_dir, path) = locked_stale_save(
        "stale-locked-since",
        vec![json!({"op": "set_track", "args": {"id": "t_main", "locked": true}})],
        |v| track(v, "t_main")["name"] = json!("Talking head"),
    );
    let project = read_file(&path).unwrap();
    let pending = tandemcut_core::unlogged_edit(&path, &project)
        .unwrap()
        .expect("a hand edit");
    assert_eq!(pending.code, Some("TRACK_LOCKED"));
    assert!(
        pending.problem.unwrap().contains("t_main (name)"),
        "the summary names the track"
    );
    let logged = records(&path).len();
    let message = refused_as_locked(&path);
    assert!(message.contains("t_main (name)"), "{message}");
    assert!(
        message.contains("copying .film.tandem.last over the file"),
        "{message}"
    );
    assert_eq!(records(&path).len(), logged);
}

/// A stale save that clashes with a newer change is named as the conflict the next change
/// gives, not as an edit waiting to be logged (#58).
#[test]
fn a_stale_save_that_clashes_is_named_as_a_conflict() {
    let (_dir, path) = stale_buffer_save("stale-buffer-conflict-summary", |text| {
        text.replace("\"volume\": 0.25", "\"volume\": 0.5")
    });
    let project = read_file(&path).unwrap();
    let pending = tandemcut_core::unlogged_edit(&path, &project)
        .unwrap()
        .expect("a hand edit");
    assert_eq!(pending.code, Some("CONFLICT"));
    assert!(pending.problem.unwrap().contains("c_5"));
    assert!(matches!(
        Session::open(&path, Actor::Cli),
        Err(ApplyError::Conflict(_))
    ));
}
