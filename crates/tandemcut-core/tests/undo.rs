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

/// Writes `edit` applied to the file's JSON, as a person editing it by hand would.
fn hand_edit(path: &Path, edit: impl FnOnce(&mut Value)) {
    let mut value: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    edit(&mut value);
    std::fs::write(path, serde_json::to_string_pretty(&value).unwrap()).unwrap();
}

/// A direct edit names clips by their place in the list. Removing `c_1` by hand rewrites the
/// first clip into `c_2`; undoing that edit after a later change to `c_2` must not move the change
/// onto the clip that comes back (#57 review).
#[test]
fn undoing_a_direct_removal_does_not_move_a_later_change_to_another_clip() {
    let dir = Scratch::new("external-shift");
    let path = dir.example();
    Session::open(&path, Actor::Cli).unwrap();
    hand_edit(&path, |v| {
        let clips = v["tracks"][0]["clips"].as_array_mut().unwrap();
        clips.remove(0);
        clips[0].as_object_mut().unwrap().remove("transition_in");
    });
    let mut s = Session::open(&path, agent()).unwrap();
    s.apply(
        vec![op(
            json!({"op": "set_clip", "args": {"id": "c_2", "volume": 0.5}}),
        )],
        1,
    )
    .unwrap();
    let before = std::fs::read_to_string(&path).unwrap();

    let err = s.undo(Selector::Rev(1)).unwrap_err();
    assert!(matches!(err, ApplyError::Conflict(_)), "{err}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert_eq!(clip_field(&path, "c_2", "volume"), json!(0.5));
}

/// The same direct removal can still be undone when later changes are elsewhere; `c_1` comes back
/// as it was and `c_2` keeps what happened to it.
#[test]
fn undoing_a_direct_removal_after_an_unrelated_change() {
    let dir = Scratch::new("external-shift-ok");
    let path = dir.example();
    Session::open(&path, Actor::Cli).unwrap();
    let c1 = clip_field(&path, "c_1", "out");
    hand_edit(&path, |v| {
        let clips = v["tracks"][0]["clips"].as_array_mut().unwrap();
        clips.remove(0);
        clips[0].as_object_mut().unwrap().remove("transition_in");
    });
    let mut s = Session::open(&path, agent()).unwrap();
    s.apply(
        vec![op(
            json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.5}}),
        )],
        1,
    )
    .unwrap();
    s.undo(Selector::Rev(1)).unwrap();
    assert_eq!(clip_field(&path, "c_1", "out"), c1);
    assert_eq!(clip_field(&path, "c_2", "start"), json!(7.5));
    assert_eq!(clip_field(&path, "c_3", "opacity"), json!(0.5));
}

/// Undoes the direct edit logged as #1 and checks it is a conflict that writes nothing.
fn undo_of_the_edit_conflicts(s: &mut Session, path: &Path) {
    let before = std::fs::read_to_string(path).unwrap();
    let err = s.undo(Selector::Rev(1)).unwrap_err();
    assert!(matches!(err, ApplyError::Conflict(_)), "{err}");
    assert_eq!(std::fs::read_to_string(path).unwrap(), before);
}

/// A copy of clip `c_1` under another ID, later on the timeline.
fn talk_clip(id: &str, start: f64) -> Value {
    json!({"id": id, "asset": "a_talk", "start": start, "in": 3.2, "out": 11})
}

/// Two clips added at the end by hand: the patch's undo removes the same place twice, so the
/// second clip must be pinned too (#57 re-review).
#[test]
fn undoing_two_appended_clips_conflicts_with_a_later_change_to_the_second() {
    let dir = Scratch::new("external-append");
    let path = dir.example();
    Session::open(&path, Actor::Cli).unwrap();
    hand_edit(&path, |v| {
        let clips = v["tracks"][0]["clips"].as_array_mut().unwrap();
        clips.push(talk_clip("n_1", 30.0));
        clips.push(talk_clip("n_2", 40.0));
    });
    let mut s = Session::open(&path, agent()).unwrap();
    s.apply(
        vec![op(
            json!({"op": "set_clip", "args": {"id": "n_2", "volume": 0.5}}),
        )],
        1,
    )
    .unwrap();
    undo_of_the_edit_conflicts(&mut s, &path);
    assert_eq!(clip_field(&path, "n_2", "volume"), json!(0.5));
}

/// The same two appended clips can be undone when later changes are elsewhere.
#[test]
fn undoing_two_appended_clips_after_an_unrelated_change() {
    let dir = Scratch::new("external-append-ok");
    let path = dir.example();
    Session::open(&path, Actor::Cli).unwrap();
    hand_edit(&path, |v| {
        let clips = v["tracks"][0]["clips"].as_array_mut().unwrap();
        clips.push(talk_clip("n_1", 30.0));
        clips.push(talk_clip("n_2", 40.0));
    });
    let mut s = Session::open(&path, agent()).unwrap();
    s.apply(
        vec![op(
            json!({"op": "set_clip", "args": {"id": "c_5", "volume": 0.5}}),
        )],
        1,
    )
    .unwrap();
    s.undo(Selector::Rev(1)).unwrap();
    assert_eq!(clip_field(&path, "n_1", "start"), Value::Null);
    assert_eq!(clip_field(&path, "n_2", "start"), Value::Null);
    assert_eq!(clip_field(&path, "c_5", "volume"), json!(0.5));
}

/// Two clips put in front of a clip by hand shift it; a later change to it must not be lost.
#[test]
fn undoing_two_clips_inserted_in_front_conflicts_with_a_later_change_to_a_shifted_clip() {
    let dir = Scratch::new("external-front");
    let path = dir.example();
    Session::open(&path, Actor::Cli).unwrap();
    hand_edit(&path, |v| {
        let clips = v["tracks"][4]["clips"].as_array_mut().unwrap();
        for (k, id) in ["n_1", "n_2"].into_iter().enumerate() {
            let mut clip = clips[0].clone();
            clip["id"] = json!(id);
            clip["start"] = json!(30.0 + 20.0 * k as f64);
            clips.insert(k, clip);
        }
    });
    let mut s = Session::open(&path, agent()).unwrap();
    s.apply(
        vec![op(
            json!({"op": "set_clip", "args": {"id": "c_5", "volume": 0.5}}),
        )],
        1,
    )
    .unwrap();
    undo_of_the_edit_conflicts(&mut s, &path);
    assert_eq!(clip_field(&path, "c_5", "volume"), json!(0.5));
}

/// Two markers added by hand, one of them removed since: the undo is a conflict, not a patch
/// that fails to apply.
#[test]
fn undoing_two_added_markers_after_one_was_removed_is_a_conflict() {
    let dir = Scratch::new("external-markers");
    let path = dir.example();
    Session::open(&path, Actor::Cli).unwrap();
    hand_edit(&path, |v| {
        let markers = v["markers"].as_array_mut().unwrap();
        markers.push(json!({"id": "m_8", "time": 3}));
        markers.push(json!({"id": "m_9", "time": 5}));
    });
    let mut s = Session::open(&path, agent()).unwrap();
    s.apply(
        vec![op(json!({"op": "remove_marker", "args": {"id": "m_9"}}))],
        1,
    )
    .unwrap();
    undo_of_the_edit_conflicts(&mut s, &path);
}

/// A direct edit belongs to no session, so undoing the session that noticed it keeps it.
#[test]
fn undoing_a_session_keeps_a_direct_edit_it_noticed() {
    let dir = Scratch::new("external-session");
    let path = dir.example();
    Session::open(&path, Actor::Cli).unwrap();
    hand_edit(&path, |v| v["tracks"][0]["name"] = json!("Edited by hand"));
    let mut s = Session::open(&path, agent()).unwrap();
    s.apply(
        vec![op(
            json!({"op": "add_marker", "args": {"marker": {"time": 1}}}),
        )],
        1,
    )
    .unwrap();
    let log = records(&path);
    assert_eq!(
        (log[0].op.as_str(), log[0].session.as_deref()),
        ("external_edit", None)
    );

    let id = s.id().to_owned();
    s.undo(Selector::Session(id)).unwrap();
    let project = read_file(&path).unwrap();
    assert_eq!(project.tracks[0].name.as_deref(), Some("Edited by hand"));
    assert!(project.markers.iter().flatten().all(|m| m.time != 1.0));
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

#[test]
fn undoing_a_split_logs_real_operations() {
    let dir = Scratch::new("split");
    let path = dir.example();
    let rev0 = read_file(&path).unwrap();
    let mut s = Session::open(&path, Actor::Cli).unwrap();
    s.apply(
        vec![op(
            json!({"op": "split_clip", "args": {"id": "c_1", "at": 5, "new_id": "c_9"}}),
        )],
        0,
    )
    .unwrap();
    s.undo(Selector::Last(None)).unwrap();
    assert_eq!(
        to_canonical_string(&without_rev(read_file(&path).unwrap())),
        to_canonical_string(&without_rev(rev0))
    );
    let log = records(&path);
    let undo: Vec<(&str, Option<u64>)> =
        log[1..].iter().map(|r| (r.op.as_str(), r.undoes)).collect();
    assert_eq!(
        undo,
        [
            ("remove_clip", Some(1)),
            ("remove_clip", Some(1)),
            ("add_clip", Some(1))
        ]
    );
    assert!(summaries(&path)[1..].iter().all(|s| !s.contains("batch")));

    // Redo splits it again, and the split can be undone again.
    s.redo().unwrap();
    assert_eq!(clip_field(&path, "c_9", "start"), json!(5));
    s.undo(Selector::Last(None)).unwrap();
    assert_eq!(clip_field(&path, "c_9", "start"), Value::Null);
}

#[test]
fn redo_after_redo_has_nothing_to_redo() {
    let dir = Scratch::new("redo-twice");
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
    s.redo().unwrap();
    assert_eq!(s.redo().unwrap_err().to_string(), "nothing to redo");
}

#[test]
fn undo_of_a_cancelled_change_says_recovery_cancelled_it() {
    let dir = Scratch::new("aborted");
    let path = dir.example();
    // A logged change that never reached the JSON and would put a volume out of range: the next
    // open cancels it. Then a second one, cancelled by a second recovery.
    for rev in [1, 3] {
        let record: log::Record = serde_json::from_value(json!({
            "rev": rev, "base": rev - 1, "at": "2026-12-12T10:00:00.000Z", "by": "cli",
            "op": "set_clip", "args": {"id": "c_5", "volume": 5},
            "pre": {"clips.c_5.volume": 0.25}
        }))
        .unwrap();
        log::append(&log::log_path(&path), &[record]).unwrap();
        Session::open(&path, Actor::Cli).unwrap();
    }
    let log = records(&path);
    let aborted: Vec<&log::Record> = log.iter().filter(|r| r.op == "aborted").collect();
    assert_eq!(aborted.len(), 2);
    assert_ne!(
        aborted[0].batch, aborted[1].batch,
        "each recovery is a batch of its own"
    );

    let mut s = Session::open(&path, Actor::Cli).unwrap();
    assert_eq!(
        s.undo(Selector::Rev(1)).unwrap_err().to_string(),
        "#1 never took effect: recovery cancelled it after a crash"
    );
    assert_eq!(
        s.undo(Selector::Rev(2)).unwrap_err().to_string(),
        "#2 is recovery cancelling unfinished changes after a crash; there is nothing to undo"
    );
}

#[test]
fn last_in_session_skips_newer_changes_by_others_and_goes_further_back_each_time() {
    let dir = Scratch::new("last-in-session");
    let path = dir.example();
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
    // A second connection of the same agent, then the person, change things after it.
    let mut other = Session::open(&path, agent()).unwrap();
    other
        .apply(
            vec![op(
                json!({"op": "add_marker", "args": {"marker": {"time": 2}}}),
            )],
            2,
        )
        .unwrap();
    let mut person = Session::open(&path, Actor::App).unwrap();
    person
        .apply(
            vec![op(
                json!({"op": "set_clip", "args": {"id": "c_1", "volume": 0.8}}),
            )],
            3,
        )
        .unwrap();

    let id = claude.id().to_owned();
    claude.undo(Selector::LastInSession(id.clone())).unwrap();
    assert_eq!(clip_field(&path, "c_3", "opacity"), json!(1));
    claude.undo(Selector::LastInSession(id.clone())).unwrap();
    assert_eq!(clip_field(&path, "c_1", "out"), json!(11));
    assert_eq!(clip_field(&path, "c_1", "volume"), json!(0.8));
    assert!(
        read_file(&path)
            .unwrap()
            .markers()
            .iter()
            .any(|m| m.time == 2.0),
        "the other session's marker stays"
    );
    let Err(ApplyError::NothingToUndo(said)) = claude.undo(Selector::LastInSession(id)) else {
        panic!("a third undo has nothing left")
    };
    assert_eq!(
        said,
        "this session has changed nothing that is left to undo; to take back an earlier \
         session's changes, name its ID from history: undo {\"session\": …}"
    );
}
