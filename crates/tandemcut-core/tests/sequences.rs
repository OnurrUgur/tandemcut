//! Generated edit sequences (#129). Two authors in four sessions edit, undo and redo the same
//! project, sometimes from an old revision, and after every step the core's promises must hold:
//!
//! 1. the project validates;
//! 2. a refused step changes nothing, neither the file nor the log;
//! 3. undoing every change, newest first, gets back the starting project byte for byte;
//! 4. undo then redo of the newest change is a no-op;
//! 5. a track locked before and after a step is not changed by it;
//! 6. the log replayed from the start gives the file.
//!
//! `PROPTEST_CASES` sets how many sequences the default run tries (32 when unset, about 15 seconds);
//! `many_generated_sequences_keep_the_promises` runs 1,000 and is ignored by default:
//! `cargo test -p tandemcut-core --test sequences -- --ignored`. A failing sequence is shrunk and
//! printed; it then gets a test of its own at the end of this file, written as [`Step`]s.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use proptest::prelude::*;
use proptest::test_runner::{Config, TestCaseError, TestRunner};
use serde_json::{Value, json};
use tandemcut_core::canonical::normalize_numbers;
use tandemcut_core::log::{self, Actor, Record};
use tandemcut_core::ops::{self, Checks, Op};
use tandemcut_core::{
    ActorFilter, Project, Selector, Session, read_file, to_canonical_string, validate,
};

/// One editor action, written against whatever the project holds when it runs: `clip`, `track`
/// and `caption` pick one of the IDs there by position, so a shrunk sequence still means
/// something when earlier steps are dropped.
#[derive(Debug, Clone)]
enum Step {
    /// One batch of operations by session `who`, from `stale` revisions back.
    Edit {
        who: usize,
        stale: u64,
        ops: Vec<Edit>,
    },
    Undo {
        who: usize,
        what: Undo,
    },
    Redo {
        who: usize,
    },
}

#[derive(Debug, Clone)]
enum Edit {
    /// A media clip on the main, B-roll or music track: start and length in half seconds.
    AddClip {
        track: usize,
        start: u8,
        len: u8,
    },
    AddText {
        start: u8,
        len: u8,
    },
    /// Moves the clip's end by `delta` quarter seconds.
    Trim {
        clip: usize,
        delta: i8,
    },
    /// Cuts the clip `quarter` quarters of the way in (0 and 4 are refused: not inside it).
    Split {
        clip: usize,
        quarter: u8,
    },
    /// A new start in half seconds, and with `other_track` the other video track.
    Move {
        clip: usize,
        start: u8,
        other_track: bool,
    },
    RemoveClip {
        clip: usize,
    },
    AddCaption {
        start: u8,
        len: u8,
    },
    SetCaption {
        caption: usize,
        text: u8,
    },
    RemoveCaption {
        caption: usize,
    },
    /// `locked` or `muted` on any track.
    SetTrack {
        track: usize,
        lock: bool,
        on: bool,
    },
}

#[derive(Debug, Clone)]
enum Undo {
    /// `Last`, by anyone, by agents or by people.
    Last(u8),
    /// The change `back` revisions before the newest.
    Rev(u64),
    /// Everything session `of` changed.
    Session(usize),
    /// The newest batch of session `of`.
    LastInSession(usize),
}

/// The four sessions: a person in two app windows, an agent on two connections.
const SESSIONS: [(&str, bool); 4] = [("h1", false), ("h2", false), ("a1", true), ("a2", true)];

fn edit() -> impl Strategy<Value = Edit> {
    prop_oneof![
        3 => (0..3usize, 0..80u8, 1..9u8).prop_map(|(track, start, len)| Edit::AddClip { track, start, len }),
        1 => (0..80u8, 1..9u8).prop_map(|(start, len)| Edit::AddText { start, len }),
        3 => (any::<usize>(), -8..8i8).prop_map(|(clip, delta)| Edit::Trim { clip, delta }),
        2 => (any::<usize>(), 0..5u8).prop_map(|(clip, quarter)| Edit::Split { clip, quarter }),
        2 => (any::<usize>(), 0..80u8, any::<bool>()).prop_map(|(clip, start, other_track)| Edit::Move { clip, start, other_track }),
        2 => any::<usize>().prop_map(|clip| Edit::RemoveClip { clip }),
        2 => (0..80u8, 1..9u8).prop_map(|(start, len)| Edit::AddCaption { start, len }),
        1 => (any::<usize>(), any::<u8>()).prop_map(|(caption, text)| Edit::SetCaption { caption, text }),
        1 => any::<usize>().prop_map(|caption| Edit::RemoveCaption { caption }),
        2 => (any::<usize>(), any::<bool>(), any::<bool>()).prop_map(|(track, lock, on)| Edit::SetTrack { track, lock, on }),
    ]
}

fn undo() -> impl Strategy<Value = Undo> {
    prop_oneof![
        (0..3u8).prop_map(Undo::Last),
        (0..6u64).prop_map(Undo::Rev),
        (0..4usize).prop_map(Undo::Session),
        (0..4usize).prop_map(Undo::LastInSession),
    ]
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => (0..4usize, prop_oneof![4 => Just(0u64), 1 => 1..4u64], prop::collection::vec(edit(), 1..4))
            .prop_map(|(who, stale, ops)| Step::Edit { who, stale, ops }),
        2 => (0..4usize, undo()).prop_map(|(who, what)| Step::Undo { who, what }),
        1 => (0..4usize).prop_map(|who| Step::Redo { who }),
    ]
}

struct Scratch(PathBuf);

impl Scratch {
    /// A new folder each time, so tests running side by side never share one.
    fn new(name: &str) -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tandemcut-sequences-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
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

/// The example project from docs/project-format.md at revision 0.
fn example() -> Project {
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
    project
}

/// The project as canonical JSON, without `rev` and `head`, which every write moves on.
fn content(project: &Project) -> String {
    let mut project = project.clone();
    project.rev = 0;
    project.head = None;
    to_canonical_string(&project)
}

fn json_of(path: &Path) -> Value {
    let mut value = serde_json::to_value(read_file(path).unwrap()).unwrap();
    normalize_numbers(&mut value);
    value
}

/// The project file and the log, as bytes.
fn files(path: &Path) -> (Vec<u8>, Vec<u8>) {
    (
        std::fs::read(path).unwrap(),
        std::fs::read(log::log_path(path)).unwrap_or_default(),
    )
}

fn copy_dir(from: &Path, to: &Path) {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
}

fn tracks(project: &Value) -> Vec<Value> {
    project["tracks"].as_array().cloned().unwrap_or_default()
}

/// Every clip, as (track ID, clip), in file order.
fn clips(project: &Value) -> Vec<(String, Value)> {
    tracks(project)
        .iter()
        .flat_map(|t| {
            let id = t["id"].as_str().unwrap_or_default().to_owned();
            t["clips"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(move |c| (id.clone(), c))
        })
        .collect()
}

fn captions(project: &Value) -> Vec<Value> {
    tracks(project)
        .iter()
        .flat_map(|t| t["captions"].as_array().cloned().unwrap_or_default())
        .collect()
}

fn pick<T: Clone>(items: &[T], at: usize) -> Option<T> {
    (!items.is_empty()).then(|| items[at % items.len()].clone())
}

fn num(value: &Value, field: &str) -> f64 {
    value[field].as_f64().unwrap_or_default()
}

fn half(n: u8) -> f64 {
    f64::from(n) * 0.5
}

fn op(value: Value) -> Op {
    serde_json::from_value(value).unwrap()
}

/// The operation `edit` makes on `project`, or None when there is nothing for it to act on.
fn to_op(edit: &Edit, project: &Value, n: usize) -> Option<Op> {
    Some(match *edit {
        Edit::AddClip { track, start, len } => {
            let (track, asset) = [
                ("t_main", "a_talk"),
                ("t_overlay", "a_broll"),
                ("t_music", "a_music"),
            ][track];
            op(json!({"op": "add_clip", "args": {"track": track, "clip": {
                "asset": asset, "start": half(start), "in": 0, "out": half(len)
            }}}))
        }
        Edit::AddText { start, len } => op(
            json!({"op": "add_text", "args": {"track": "t_text", "clip": {
                "start": half(start), "duration": half(len), "text": format!("title {n}")
            }}}),
        ),
        Edit::Trim { clip, delta } => {
            let (_, clip) = pick(&clips(project), clip)?;
            let field = if clip.get("out").is_some() {
                "out"
            } else {
                "duration"
            };
            let to = num(&clip, field) + f64::from(delta) * 0.25;
            op(json!({"op": "trim_clip", "args": {"id": clip["id"], field: to}}))
        }
        Edit::Split { clip, quarter } => {
            let (_, clip) = pick(&clips(project), clip)?;
            let length = match clip.get("duration") {
                Some(d) => d.as_f64().unwrap_or_default(),
                None => num(&clip, "out") - num(&clip, "in"),
            };
            let at = num(&clip, "start") + length * f64::from(quarter) / 4.0;
            op(json!({"op": "split_clip", "args": {"id": clip["id"], "at": at}}))
        }
        Edit::Move {
            clip,
            start,
            other_track,
        } => {
            let (track, clip) = pick(&clips(project), clip)?;
            let mut args = json!({"id": clip["id"], "start": half(start)});
            if other_track {
                let to = match track.as_str() {
                    "t_main" => "t_overlay",
                    "t_overlay" => "t_main",
                    other => other,
                };
                args["track"] = json!(to);
            }
            op(json!({"op": "move_clip", "args": args}))
        }
        Edit::RemoveClip { clip } => {
            let (_, clip) = pick(&clips(project), clip)?;
            op(json!({"op": "remove_clip", "args": {"id": clip["id"]}}))
        }
        Edit::AddCaption { start, len } => op(
            json!({"op": "add_caption", "args": {"track": "t_subs", "caption": {
                "start": half(start), "end": half(start) + half(len), "text": format!("line {n}")
            }}}),
        ),
        Edit::SetCaption { caption, text } => {
            let caption = pick(&captions(project), caption)?;
            op(
                json!({"op": "set_caption", "args": {"id": caption["id"], "text": format!("words {text}")}}),
            )
        }
        Edit::RemoveCaption { caption } => {
            let caption = pick(&captions(project), caption)?;
            op(json!({"op": "remove_caption", "args": {"id": caption["id"]}}))
        }
        Edit::SetTrack { track, lock, on } => {
            let track = pick(&tracks(project), track)?;
            let field = if lock { "locked" } else { "muted" };
            op(json!({"op": "set_track", "args": {"id": track["id"], field: on}}))
        }
    })
}

/// A shared project and its sessions.
struct World {
    scratch: Scratch,
    path: PathBuf,
    sessions: Vec<Session>,
    start: Project,
    steps: usize,
}

impl World {
    fn new(name: &str) -> World {
        let scratch = Scratch::new(name);
        let path = scratch.0.join("work").join("film.tandem.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let start = example();
        assert!(validate(&start).is_empty(), "the example must validate");
        tandemcut_core::write_file(&path, &start).unwrap();
        let sessions = SESSIONS
            .iter()
            .map(|(id, agent)| {
                let actor = if *agent {
                    Actor::Agent("test".into())
                } else {
                    Actor::App
                };
                let mut session = Session::open(&path, actor).unwrap();
                session.set_id(id).unwrap();
                session
            })
            .collect();
        World {
            scratch,
            path,
            sessions,
            start,
            steps: 0,
        }
    }

    /// Runs one step, then checks the promises. `Err` describes the first broken one.
    fn run(&mut self, step: &Step) -> Result<(), String> {
        self.steps += 1;
        let before_files = files(&self.path);
        let before = json_of(&self.path);
        let result = match step {
            Step::Edit { who, stale, ops } => {
                let ops: Vec<Op> = ops
                    .iter()
                    .enumerate()
                    .filter_map(|(i, e)| to_op(e, &before, self.steps * 10 + i))
                    .collect();
                if ops.is_empty() {
                    return Ok(());
                }
                let rev = before["rev"].as_u64().unwrap_or_default();
                self.sessions[*who].apply(ops, rev.saturating_sub(*stale))
            }
            Step::Undo { who, what } => {
                let selector = match *what {
                    Undo::Last(0) => Selector::Last(None),
                    Undo::Last(1) => Selector::Last(Some(ActorFilter::Agent)),
                    Undo::Last(_) => Selector::Last(Some(ActorFilter::Human)),
                    Undo::Rev(back) => {
                        let rev = before["rev"].as_u64().unwrap_or_default();
                        Selector::Rev(rev.saturating_sub(back).max(1))
                    }
                    Undo::Session(of) => Selector::Session(SESSIONS[of].0.into()),
                    Undo::LastInSession(of) => Selector::LastInSession(SESSIONS[of].0.into()),
                };
                self.sessions[*who].undo(selector)
            }
            Step::Redo { who } => self.sessions[*who].redo(),
        };
        let after = read_file(&self.path).unwrap();
        if result.is_err() {
            if files(&self.path) != before_files {
                return Err(format!(
                    "2: the refused step changed the file or the log: {result:?}"
                ));
            }
            return Ok(());
        }
        let issues = validate(&after);
        if !issues.is_empty() {
            return Err(format!("1: the project no longer validates: {issues:?}"));
        }
        self.locked_tracks_kept(&before, &json_of(&self.path))?;
        self.log_replays_to_the_file(&after)?;
        self.undo_redo_is_a_no_op(&after)?;
        Ok(())
    }

    /// Promise 5.
    fn locked_tracks_kept(&self, before: &Value, after: &Value) -> Result<(), String> {
        let locked = |t: &Value| t.get("locked") == Some(&Value::Bool(true));
        for track in tracks(before).iter().filter(|t| locked(t)) {
            let now = tracks(after).into_iter().find(|t| t["id"] == track["id"]);
            match now {
                Some(now) if locked(&now) && &now != track => {
                    return Err(format!(
                        "5: locked track {} changed: {track} became {now}",
                        track["id"]
                    ));
                }
                None => return Err(format!("5: locked track {} is gone", track["id"])),
                _ => {}
            }
        }
        Ok(())
    }

    /// Promise 6: every logged operation applied in order to the starting project.
    fn log_replays_to_the_file(&self, file: &Project) -> Result<(), String> {
        let records = log::read(&log::log_path(&self.path)).unwrap();
        let mut state = serde_json::to_value(&self.start).unwrap();
        for record in &records {
            let op = Op::from_parts(&record.op, &record.args)
                .map_err(|e| format!("6: rev {} has no operation: {e}", record.rev))?;
            ops::apply(&mut state, &op, Checks { locks: false })
                .map_err(|e| format!("6: rev {} does not replay: {e}", record.rev))?;
        }
        normalize_numbers(&mut state);
        let replayed: Project = serde_json::from_value(state).unwrap();
        if content(&replayed) != content(file) {
            return Err(format!(
                "6: the log replays to\n{}\nbut the file is\n{}",
                content(&replayed),
                content(file)
            ));
        }
        if records.last().map(|r| r.rev).unwrap_or_default() != file.rev {
            return Err(format!(
                "6: the file is at rev {} but the log is not",
                file.rev
            ));
        }
        Ok(())
    }

    /// A session of its own on a copy of the project folder, so checks leave the real log alone.
    fn copy(&self, name: &str) -> (PathBuf, Session) {
        let dir = self.scratch.0.join(name);
        copy_dir(self.path.parent().unwrap(), &dir);
        let path = dir.join("film.tandem.json");
        let mut session = Session::open(&path, Actor::Cli).unwrap();
        session.set_id("check").unwrap();
        (path, session)
    }

    /// Promise 4, on a copy, when the newest batch is an edit. (Undoing an undo is a redo, after
    /// which there is nothing to redo.)
    fn undo_redo_is_a_no_op(&self, now: &Project) -> Result<(), String> {
        let records = log::read(&log::log_path(&self.path)).unwrap();
        let Some(newest) = records.last() else {
            return Ok(());
        };
        if newest.undoes.is_some() {
            return Ok(());
        }
        let Some(batch) = newest.batch.clone() else {
            return Ok(());
        };
        let (path, mut session) = self.copy("undo-redo");
        session
            .undo(Selector::Batch(batch.clone()))
            .map_err(|e| format!("4: the newest batch {batch} does not undo: {e:?}"))?;
        session
            .redo()
            .map_err(|e| format!("4: undoing the newest batch {batch} does not redo: {e:?}"))?;
        let back = read_file(&path).unwrap();
        if content(&back) != content(now) {
            return Err(format!(
                "4: undo then redo of {batch} gave\n{}\ninstead of\n{}",
                content(&back),
                content(now)
            ));
        }
        Ok(())
    }

    /// Promise 3, on a copy: every batch undone, newest first.
    fn undo_everything(&self) -> Result<(), String> {
        let (path, mut session) = self.copy("undo-all");
        for batch in batches(&self.path).into_iter().rev() {
            session
                .undo(Selector::Batch(batch.clone()))
                .map_err(|e| format!("3: batch {batch} does not undo: {e:?}"))?;
        }
        let back = read_file(&path).unwrap();
        if content(&back) != content(&self.start) {
            return Err(format!(
                "3: undoing everything gave\n{}\ninstead of\n{}",
                content(&back),
                content(&self.start)
            ));
        }
        Ok(())
    }
}

/// The batches in the log, oldest first.
fn batches(path: &Path) -> Vec<String> {
    let records: Vec<Record> = log::read(&log::log_path(path)).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    for record in records {
        if let Some(batch) = record.batch
            && out.last() != Some(&batch)
        {
            out.push(batch);
        }
    }
    out
}

/// Runs `steps` in a fresh world and checks every promise.
fn check(name: &str, steps: &[Step]) -> Result<(), String> {
    let mut world = World::new(name);
    for (i, step) in steps.iter().enumerate() {
        world
            .run(step)
            .map_err(|e| format!("step {} ({step:?}): {e}", i + 1))?;
    }
    world.undo_everything()
}

fn run_cases(cases: u32) {
    let mut config = Config::with_cases(cases);
    // Failures are kept as tests in this file, not as seed files next to it.
    config.failure_persistence = None;
    let mut runner = TestRunner::new(config);
    let result = runner.run(&prop::collection::vec(step(), 1..=40), |steps| {
        check("generated", &steps).map_err(TestCaseError::fail)
    });
    if let Err(e) = result {
        panic!("{e}");
    }
}

#[test]
fn generated_sequences_keep_the_promises() {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(32);
    run_cases(cases);
}

#[test]
#[ignore = "several minutes; run it after changing the session or the operations"]
fn many_generated_sequences_keep_the_promises() {
    run_cases(1000);
}
