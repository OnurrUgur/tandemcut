//! Undo, redo and history from the change log (D8, #24).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tandemcut_core::history;
use tandemcut_core::log::{self, Actor};
use tandemcut_core::ops::Op;
use tandemcut_core::{
    ActorFilter, ApplyError, Project, Selector, Session, read_file, to_canonical_string,
};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir =
            std::env::temp_dir().join(format!("tandemcut-undo-{name}-{}", std::process::id()));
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

fn agent() -> Actor {
    Actor::Agent("claude-code".into())
}

fn clip_field(path: &Path, id: &str, field: &str) -> Value {
    let mut value = serde_json::to_value(read_file(path).unwrap()).unwrap();
    tandemcut_core::canonical::normalize_numbers(&mut value);
    tandemcut_core::ops::read_path(&value, &format!("clips.{id}.{field}"))
}

fn by_agent() -> Selector {
    Selector::Last(Some(ActorFilter::Agent))
}

fn summaries(path: &Path) -> Vec<String> {
    history::read(path)
        .unwrap()
        .into_iter()
        .map(|c| {
            format!(
                "#{} {}{}",
                c.rev,
                c.summary,
                if c.undone { " [undone]" } else { "" }
            )
        })
        .collect()
}

#[test]
fn undo_an_agent_change_after_an_unrelated_human_change() {
    let dir = Scratch::new("unrelated");
    let path = dir.example();
    let mut claude = Session::open(&path, agent()).unwrap();
    let mut app = Session::open(&path, Actor::App).unwrap();
    claude
        .apply(
            vec![op(
                json!({"op": "trim_clip", "args": {"id": "c_1", "out": 10.9}}),
            )],
            0,
        )
        .unwrap();
    app.apply(
        vec![op(
            json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.5}}),
        )],
        0,
    )
    .unwrap();

    let mut person = Session::open(&path, Actor::Cli).unwrap();
    let undone = person.undo(by_agent()).unwrap();
    assert_eq!(undone.rev, 3);
    assert_eq!(clip_field(&path, "c_1", "out"), json!(11));
    assert_eq!(
        clip_field(&path, "c_3", "opacity"),
        json!(0.5),
        "the human change stays"
    );

    let log = records(&path);
    let undo = &log[2];
    assert_eq!(
        (undo.op.as_str(), undo.undoes, undo.base),
        ("trim_clip", Some(1), 2)
    );
    assert_eq!(undo.args, json!({"id": "c_1", "out": 11}));
    assert_eq!(
        Value::Object(undo.pre.clone()),
        json!({"clips.c_1.out": 10.9})
    );
    assert_eq!(
        summaries(&path),
        [
            "#1 trimmed c_1 (out 11 → 10.9) [undone]",
            "#2 changed c_3 (opacity 1 → 0.5)",
            "#3 undid #1: trimmed c_1 (out 10.9 → 11)",
        ]
    );
}

#[test]
fn undo_after_the_human_changed_the_same_field_is_a_conflict() {
    let dir = Scratch::new("same-field");
    let path = dir.example();
    let mut claude = Session::open(&path, agent()).unwrap();
    let mut app = Session::open(&path, Actor::App).unwrap();
    claude
        .apply(
            vec![op(
                json!({"op": "trim_clip", "args": {"id": "c_1", "out": 10.9}}),
            )],
            0,
        )
        .unwrap();
    app.apply(
        vec![op(
            json!({"op": "trim_clip", "args": {"id": "c_1", "out": 10.8}}),
        )],
        1,
    )
    .unwrap();
    let file_before = std::fs::read(&path).unwrap();
    let log_before = std::fs::read(log::log_path(&path)).unwrap();

    let err = Session::open(&path, Actor::Cli)
        .unwrap()
        .undo(by_agent())
        .unwrap_err();
    let ApplyError::Conflict(conflict) = &err else {
        panic!("expected a conflict, got {err}");
    };
    assert_eq!(conflict.mismatches[0].path, "clips.c_1.out");
    assert_eq!(conflict.mismatches[0].expected, json!(10.9));
    assert_eq!(conflict.mismatches[0].found, json!(10.8));
    assert_eq!(conflict.theirs.len(), 1);
    assert_eq!(conflict.theirs[0].by, "human:app");

    assert_eq!(
        std::fs::read(&path).unwrap(),
        file_before,
        "nothing changed"
    );
    assert_eq!(std::fs::read(log::log_path(&path)).unwrap(), log_before);
}

#[test]
fn undo_a_whole_agent_session_in_one_step() {
    let dir = Scratch::new("session");
    let path = dir.example();
    let rev0 = without_rev(read_file(&path).unwrap());
    let mut claude = Session::open(&path, agent()).unwrap();
    let mut app = Session::open(&path, Actor::App).unwrap();
    claude
        .apply(
            vec![op(
                json!({"op": "trim_clip", "args": {"id": "c_1", "out": 10.9}}),
            )],
            0,
        )
        .unwrap();
    app.apply(
        vec![op(
            json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.5}}),
        )],
        1,
    )
    .unwrap();
    claude
        .apply(
            vec![
                op(json!({"op": "remove_clip", "args": {"id": "c_3"}})),
                op(json!({"op": "add_marker", "args": {"marker": {"time": 2}}})),
            ],
            2,
        )
        .unwrap();
    claude
        .apply(
            vec![op(
                json!({"op": "trim_clip", "args": {"id": "c_1", "out": 10.75}}),
            )],
            4,
        )
        .unwrap();

    let session = claude.id().to_owned();
    let undone = Session::open(&path, Actor::Cli)
        .unwrap()
        .undo(Selector::Session(session))
        .unwrap();
    assert_eq!(undone.rev, 9);
    let log = records(&path);
    let undo: Vec<_> = log.iter().filter(|r| r.undoes.is_some()).collect();
    assert_eq!(undo.len(), 4);
    assert!(
        undo.iter().all(|r| r.batch == undo[0].batch),
        "one undo step"
    );
    assert_eq!(
        undo.iter().map(|r| r.undoes.unwrap()).collect::<Vec<_>>(),
        [5, 4, 3, 1],
        "newest first"
    );

    // Back to the start, except the human's change, which comes back with c_3.
    let now = without_rev(read_file(&path).unwrap());
    assert_eq!(clip_field(&path, "c_3", "opacity"), json!(0.5));
    assert_eq!(clip_field(&path, "c_1", "out"), json!(11));
    assert!(now.markers().iter().all(|m| m.id != "m_2"));
    let expected = to_canonical_string(&rev0).replace("\"opacity\": 1", "\"opacity\": 0.5");
    assert_eq!(to_canonical_string(&now), expected);
}

#[test]
fn a_session_that_undid_its_own_change_is_undone_as_a_whole() {
    let dir = Scratch::new("own-undo");
    let path = dir.example();
    let rev0 = without_rev(read_file(&path).unwrap());
    let mut claude = Session::open(&path, agent()).unwrap();
    claude
        .apply(
            vec![op(
                json!({"op": "trim_clip", "args": {"id": "c_1", "out": 10.9}}),
            )],
            0,
        )
        .unwrap();
    claude
        .apply(
            vec![op(
                json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.5}}),
            )],
            1,
        )
        .unwrap();
    claude.undo(Selector::Rev(1)).unwrap();
    let session = claude.id().to_owned();
    Session::open(&path, Actor::Cli)
        .unwrap()
        .undo(Selector::Session(session))
        .unwrap();
    assert_eq!(
        to_canonical_string(&without_rev(read_file(&path).unwrap())),
        to_canonical_string(&rev0)
    );
}

#[test]
fn undo_steps_back_and_redo_steps_forward() {
    let dir = Scratch::new("redo");
    let path = dir.example();
    let mut s = Session::open(&path, Actor::Cli).unwrap();
    s.apply(
        vec![op(
            json!({"op": "trim_clip", "args": {"id": "c_1", "out": 10.9}}),
        )],
        0,
    )
    .unwrap();
    s.apply(
        vec![op(
            json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.5}}),
        )],
        1,
    )
    .unwrap();

    s.undo(Selector::Last(None)).unwrap(); // takes back the opacity
    s.undo(Selector::Last(None)).unwrap(); // goes further back: the trim
    assert_eq!(clip_field(&path, "c_1", "out"), json!(11));
    assert_eq!(clip_field(&path, "c_3", "opacity"), json!(1));

    s.redo().unwrap(); // the trim again
    assert_eq!(clip_field(&path, "c_1", "out"), json!(10.9));
    assert_eq!(clip_field(&path, "c_3", "opacity"), json!(1));
    s.redo().unwrap(); // then the opacity
    assert_eq!(clip_field(&path, "c_3", "opacity"), json!(0.5));
    let err = s.redo().unwrap_err();
    assert!(matches!(err, ApplyError::NothingToUndo(_)), "{err}");

    // Undo after a redo takes back the redone change.
    s.undo(Selector::Last(None)).unwrap();
    assert_eq!(clip_field(&path, "c_3", "opacity"), json!(1));
    assert_eq!(
        summaries(&path),
        [
            "#1 trimmed c_1 (out 11 → 10.9)",
            "#2 changed c_3 (opacity 1 → 0.5) [undone]",
            "#3 undid #2: changed c_3 (opacity 0.5 → 1)",
            "#4 undid #1: trimmed c_1 (out 10.9 → 11) [undone]",
            "#5 redid #1: trimmed c_1 (out 11 → 10.9)",
            "#6 redid #2: changed c_3 (opacity 1 → 0.5) [undone]",
            "#7 undid #2: changed c_3 (opacity 0.5 → 1)",
        ]
    );
}

#[test]
fn redo_only_while_nothing_else_changed() {
    let dir = Scratch::new("redo-stale");
    let path = dir.example();
    let mut s = Session::open(&path, Actor::Cli).unwrap();
    s.apply(
        vec![op(
            json!({"op": "trim_clip", "args": {"id": "c_1", "out": 10.9}}),
        )],
        0,
    )
    .unwrap();
    s.undo(Selector::Last(None)).unwrap();
    s.apply(
        vec![op(
            json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.5}}),
        )],
        2,
    )
    .unwrap();
    let err = s.redo().unwrap_err();
    assert_eq!(
        err.to_string(),
        "nothing to redo: the project changed since the last undo"
    );
}

#[test]
fn a_batch_is_undone_whole_or_not_at_all() {
    let dir = Scratch::new("batch");
    let path = dir.example();
    let mut claude = Session::open(&path, agent()).unwrap();
    claude
        .apply(
            vec![
                op(json!({"op": "trim_clip", "args": {"id": "c_1", "out": 10.9}})),
                op(json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.5}})),
            ],
            0,
        )
        .unwrap();
    let batch = records(&path)[0].batch.clone().unwrap();
    Session::open(&path, Actor::App)
        .unwrap()
        .apply(
            vec![op(
                json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.8}}),
            )],
            2,
        )
        .unwrap();
    let file_before = std::fs::read(&path).unwrap();

    let err = Session::open(&path, Actor::Cli)
        .unwrap()
        .undo(Selector::Batch(batch.clone()))
        .unwrap_err();
    assert!(matches!(err, ApplyError::Conflict(_)), "{err}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        file_before,
        "not even the trim"
    );

    // Undoing the person's change first clears the way.
    let mut cli = Session::open(&path, Actor::Cli).unwrap();
    cli.undo(Selector::Last(Some(ActorFilter::Human))).unwrap();
    cli.undo(Selector::Batch(batch)).unwrap();
    assert_eq!(clip_field(&path, "c_1", "out"), json!(11));
    assert_eq!(clip_field(&path, "c_3", "opacity"), json!(1));
}

#[test]
fn removed_clips_come_back_under_their_own_id() {
    let dir = Scratch::new("restore");
    let path = dir.example();
    let mut s = Session::open(&path, agent()).unwrap();
    s.apply(
        vec![op(json!({"op": "remove_clip", "args": {"id": "c_3"}}))],
        0,
    )
    .unwrap();
    s.undo(Selector::Rev(1)).unwrap();
    assert_eq!(clip_field(&path, "c_3", "opacity"), json!(1));
    let err = s.undo(Selector::Rev(1)).unwrap_err();
    assert_eq!(err.to_string(), "that change was already undone");
    // Undoing the undo is a redo: the clip goes again.
    s.undo(Selector::Rev(2)).unwrap();
    assert_eq!(clip_field(&path, "c_3", "opacity"), Value::Null);
}

/// A direct edit is logged with its patch, so undo takes it back and redo puts it again, and it
/// no longer blocks undoing older changes that touch other things (#25).
#[test]
fn a_direct_edit_is_undone_and_redone() {
    let dir = Scratch::new("external");
    let path = dir.example();
    let mut s = Session::open(&path, agent()).unwrap();
    s.apply(
        vec![op(
            json!({"op": "trim_clip", "args": {"id": "c_1", "out": 10.9}}),
        )],
        0,
    )
    .unwrap();
    let before = read_file(&path).unwrap();
    let text = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\"opacity\": 1", "\"opacity\": 0.9");
    std::fs::write(&path, text).unwrap();

    let mut cli = Session::open(&path, Actor::Cli).unwrap();
    // Opening logs the direct edit as #2; undo takes it back exactly.
    assert_eq!(records(&path)[1].op, "external_edit");
    let undone = cli.undo(Selector::Last(None)).unwrap();
    assert_eq!(undone.rev, 3);
    assert_eq!(
        without_rev(read_file(&path).unwrap()),
        without_rev(before.clone())
    );
    let log = records(&path);
    assert_eq!((log[2].op.as_str(), log[2].undoes), ("patch", Some(2)));

    // Redo puts the edit back, by the same patch.
    cli.redo().unwrap();
    assert_eq!(clip_field(&path, "c_3", "opacity"), json!(0.9));

    // The agent's older trim touches something else, so it can still be undone.
    cli.undo(by_agent()).unwrap();
    assert_eq!(clip_field(&path, "c_1", "out"), json!(11));
    assert_eq!(clip_field(&path, "c_3", "opacity"), json!(0.9));
}

/// Undoing a direct edit expects the values it left; if something changed them since, the undo
/// is a conflict and nothing is written.
#[test]
fn undoing_a_direct_edit_conflicts_with_later_changes_to_the_same_values() {
    let dir = Scratch::new("external-conflict");
    let path = dir.example();
    Session::open(&path, Actor::Cli).unwrap();
    let text = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\"opacity\": 1", "\"opacity\": 0.9");
    std::fs::write(&path, text).unwrap();
    let mut s = Session::open(&path, Actor::Cli).unwrap();
    s.apply(
        vec![op(
            json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.5}}),
        )],
        1,
    )
    .unwrap();

    let err = s.undo(Selector::Rev(1)).unwrap_err();
    let ApplyError::Conflict(c) = &err else {
        panic!("expected a conflict, got {err}");
    };
    assert_eq!(c.mismatches[0].path, "/tracks/1/clips/0/opacity");
    assert_eq!(c.mismatches[0].expected, json!(0.9));
    assert_eq!(c.mismatches[0].found, json!(0.5));
    assert_eq!(clip_field(&path, "c_3", "opacity"), json!(0.5));
}

/// Without the copy of the last logged state, a direct edit is logged without a patch: it
/// cannot be undone, and it blocks undoing anything older that it may have touched.
#[test]
fn a_direct_edit_without_a_copy_cannot_be_undone() {
    let dir = Scratch::new("external-no-copy");
    let path = dir.example();
    let mut s = Session::open(&path, agent()).unwrap();
    s.apply(
        vec![op(
            json!({"op": "trim_clip", "args": {"id": "c_1", "out": 10.9}}),
        )],
        0,
    )
    .unwrap();
    std::fs::remove_file(log::last_path(&path)).unwrap();
    let text = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\"opacity\": 1", "\"opacity\": 0.9");
    std::fs::write(&path, text).unwrap();

    let mut cli = Session::open(&path, Actor::Cli).unwrap();
    let err = cli.undo(Selector::Last(None)).unwrap_err();
    assert_eq!(
        err.to_string(),
        "the newest change (#2) is a direct edit of the file made when no copy of the last saved state was kept, so it cannot be undone"
    );
    let err = cli.undo(by_agent()).unwrap_err();
    assert!(
        matches!(&err, ApplyError::Conflict(c) if c.external_edit),
        "{err}"
    );
    assert_eq!(clip_field(&path, "c_1", "out"), json!(10.9));
}

#[test]
fn nothing_to_undo() {
    let dir = Scratch::new("nothing");
    let path = dir.example();
    let mut s = Session::open(&path, Actor::Cli).unwrap();
    let err = s.undo(Selector::Last(None)).unwrap_err();
    assert_eq!(err.to_string(), "nothing to undo");
    let err = s.undo(by_agent()).unwrap_err();
    assert_eq!(err.to_string(), "nothing by that author to undo");
    let err = s.undo(Selector::Rev(9)).unwrap_err();
    assert_eq!(err.to_string(), "no change #9 in the log");
}
