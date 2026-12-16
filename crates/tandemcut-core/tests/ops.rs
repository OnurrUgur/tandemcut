//! Every edit operation: what it depends on (`pre`), what it does, and that its inverse restores
//! the file byte for byte. Also: locked tracks refuse every operation.

use serde_json::{Value, json};
use tandemcut_core::ops::{self, Checks, Op};
use tandemcut_core::{Project, to_canonical_string, validate};

/// The example project from docs/project-format.md, plus an unused asset, a track without clips
/// and a locked track with one clip.
fn base() -> Value {
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/project-format.md"
    ))
    .unwrap();
    let start = doc.find("```json\n").unwrap() + 8;
    let end = start + doc[start..].find("\n```").unwrap();
    let mut value: Value = serde_json::from_str(&doc[start..end]).unwrap();
    for op in [
        json!({"op": "add_asset", "args": {"asset": {"id": "a_spare", "kind": "image", "path": "logo.png"}}}),
        json!({"op": "add_track", "args": {"track": {"id": "t_empty", "kind": "video", "name": "Empty"}}}),
        json!({"op": "add_track", "args": {"track": {"id": "t_locked", "kind": "video"}}}),
        json!({"op": "add_clip", "args": {"track": "t_locked", "clip": {"id": "c_9", "asset": "a_broll", "start": 0, "in": 0, "out": 1}}}),
        json!({"op": "set_track", "args": {"id": "t_locked", "locked": true}}),
    ] {
        let op: Op = serde_json::from_value(op).unwrap();
        ops::apply(&mut value, &op, Checks::default()).unwrap();
    }
    assert!(validate(&project(&value)).is_empty());
    value
}

fn project(value: &Value) -> Project {
    serde_json::from_value(value.clone()).unwrap()
}

fn canonical(value: &Value) -> String {
    to_canonical_string(&project(value))
}

fn op(value: Value) -> Op {
    serde_json::from_value(value).unwrap()
}

/// Applies `op` to `start`, checks `pre`, validity and that the inverse restores `start`.
fn round_trip(start: &Value, op: &Op, expected_pre: &[&str]) -> Value {
    let pre = ops::pre(start, op);
    let keys: Vec<&str> = pre.keys().map(String::as_str).collect();
    assert_eq!(keys, expected_pre, "pre of {op:?}");
    for (path, value) in &pre {
        assert_eq!(&ops::read_path(start, path), value);
    }

    let mut after = start.clone();
    let inverse = ops::apply(&mut after, op, Checks::default())
        .unwrap_or_else(|e| panic!("{op:?} failed: {e}"));
    assert_ne!(
        canonical(&after),
        canonical(start),
        "{op:?} changed nothing"
    );
    let issues = validate(&project(&after));
    assert!(issues.is_empty(), "{op:?} left problems: {issues:?}");

    // The inverse survives the trip through the log.
    let logged: Op = serde_json::from_value(serde_json::to_value(&inverse).unwrap()).unwrap();
    let mut undone = after.clone();
    ops::apply(&mut undone, &logged, Checks::default()).unwrap();
    assert_eq!(
        canonical(&undone),
        canonical(start),
        "inverse of {op:?} is not exact"
    );
    after
}

#[test]
fn every_operation_round_trips() {
    let b = base();
    let cases: Vec<(Value, Vec<&str>)> = vec![
        (
            json!({"op": "add_asset", "args": {"asset": {"id": "a_new", "kind": "audio", "path": "x.wav"}}}),
            vec!["assets.a_new"],
        ),
        (
            json!({"op": "remove_asset", "args": {"id": "a_spare"}}),
            vec!["assets.a_spare"],
        ),
        (
            json!({"op": "add_track", "args": {"track": {"id": "t_new", "kind": "audio"}, "index": 0}}),
            vec!["tracks.t_new"],
        ),
        (
            json!({"op": "remove_track", "args": {"id": "t_empty"}}),
            vec!["tracks.t_empty"],
        ),
        (
            json!({"op": "set_track", "args": {"id": "t_main", "name": "Talk", "muted": true}}),
            vec!["tracks.t_main.name", "tracks.t_main.muted"],
        ),
        (
            json!({"op": "add_clip", "args": {"track": "t_empty", "clip": {"id": "c_new", "asset": "a_broll", "start": 2, "in": 0, "out": 1}}}),
            vec!["clips.c_new"],
        ),
        (
            json!({"op": "add_clip", "args": {"track": "t_main", "clip": {"id": "c_end", "asset": "a_broll", "start": 30, "in": 0, "out": 1}}}),
            vec!["clips.c_end"],
        ),
        (
            json!({"op": "remove_clip", "args": {"id": "c_3"}}),
            vec!["clips.c_3"],
        ),
        (
            json!({"op": "move_clip", "args": {"id": "c_3", "start": 10}}),
            vec!["clips.c_3.start"],
        ),
        (
            json!({"op": "move_clip", "args": {"id": "c_3", "track": "t_empty"}}),
            vec!["clips.c_3.track"],
        ),
        (
            json!({"op": "move_clip", "args": {"id": "c_3", "start": 12, "track": "t_empty"}}),
            vec!["clips.c_3.start", "clips.c_3.track"],
        ),
        (
            json!({"op": "trim_clip", "args": {"id": "c_1", "out": 10.8}}),
            vec!["clips.c_1.out"],
        ),
        (
            json!({"op": "trim_clip", "args": {"id": "c_4", "start": 0.6, "duration": 2}}),
            vec!["clips.c_4.start", "clips.c_4.duration"],
        ),
        (
            json!({"op": "split_clip", "args": {"id": "c_5", "at": 10, "new_id": "c_5b"}}),
            vec!["clips.c_5", "clips.c_5b"],
        ),
        (
            json!({"op": "split_clip", "args": {"id": "c_4", "at": 1.5, "new_id": "c_4b"}}),
            vec!["clips.c_4", "clips.c_4b"],
        ),
        (
            json!({"op": "set_clip", "args": {"id": "c_3", "opacity": 0.5, "fade_in": 0.2}}),
            vec!["clips.c_3.opacity", "clips.c_3.fade_in"],
        ),
        (
            json!({"op": "set_clip", "args": {"id": "c_5", "volume": null, "transform": null}}),
            vec!["clips.c_5.volume", "clips.c_5.transform"],
        ),
        (
            json!({"op": "set_clip", "args": {"id": "c_3", "transform": {"scale": 0.5, "x": 0.25}}}),
            vec!["clips.c_3.transform"],
        ),
        (
            json!({"op": "add_text", "args": {"track": "t_text", "clip": {"id": "c_title", "start": 5, "duration": 1, "text": "Hi"}}}),
            vec!["clips.c_title"],
        ),
        (
            json!({"op": "set_text", "args": {"id": "c_4", "text": "Two tips", "position": {"x": 0.5, "y": 0.5}}}),
            vec!["clips.c_4.text", "clips.c_4.position"],
        ),
        (
            json!({"op": "add_caption", "args": {"track": "t_subs", "caption": {"id": "s_2", "start": 3, "end": 4, "text": "Next"}}}),
            vec!["captions.s_2"],
        ),
        (
            json!({"op": "set_caption", "args": {"id": "s_1", "text": "Here is how", "words": null}}),
            vec!["captions.s_1.text", "captions.s_1.words"],
        ),
        (
            json!({"op": "remove_caption", "args": {"id": "s_1"}}),
            vec!["captions.s_1"],
        ),
        (
            json!({"op": "replace_captions", "args": {"track": "t_subs", "captions": [{"id": "s_9", "start": 0, "end": 1, "text": "New"}]}}),
            vec!["tracks.t_subs.captions"],
        ),
        (
            json!({"op": "replace_captions", "args": {"track": "t_subs", "captions": null}}),
            vec!["tracks.t_subs.captions"],
        ),
        (
            json!({"op": "replace_captions", "args": {"track": "t_subs", "from": 0, "to": 3, "captions": [{"id": "s_9", "start": 0, "end": 1, "text": "New"}]}}),
            vec!["tracks.t_subs.captions@0..3"],
        ),
        (
            json!({"op": "set_settings", "args": {"fps": 25, "background": null}}),
            vec!["settings.fps", "settings.background"],
        ),
        (
            json!({"op": "add_marker", "args": {"marker": {"id": "m_2", "time": 3}}}),
            vec!["markers.m_2"],
        ),
        (
            json!({"op": "remove_marker", "args": {"id": "m_1"}}),
            vec!["markers.m_1"],
        ),
        (
            json!({"op": "batch", "args": {"ops": [
                {"op": "set_clip", "args": {"id": "c_3", "opacity": 0.5}},
                {"op": "move_clip", "args": {"id": "c_3", "start": 9}}
            ]}}),
            vec!["clips.c_3.opacity", "clips.c_3.start"],
        ),
    ];
    let mut names = std::collections::BTreeSet::new();
    for (value, pre) in cases {
        let op = op(value);
        names.insert(op.name());
        round_trip(&b, &op, &pre);
    }
    let all = [
        "add_asset",
        "remove_asset",
        "add_track",
        "remove_track",
        "set_track",
        "add_clip",
        "remove_clip",
        "move_clip",
        "trim_clip",
        "split_clip",
        "set_clip",
        "add_text",
        "set_text",
        "add_caption",
        "set_caption",
        "remove_caption",
        "replace_captions",
        "set_settings",
        "add_marker",
        "remove_marker",
        "batch",
    ];
    assert_eq!(names, all.into_iter().map(str::to_owned).collect());
}

#[test]
fn lists_an_operation_created_are_removed_by_its_inverse() {
    let mut b = base();
    b.as_object_mut().unwrap().shift_remove("markers");
    let after = round_trip(
        &b,
        &op(json!({"op": "add_marker", "args": {"marker": {"id": "m_2", "time": 3}}})),
        &["markers.m_2"],
    );
    assert!(after.get("markers").is_some());

    // Moving the only clip of a track into a track without clips, and back.
    let after = round_trip(
        &b,
        &op(json!({"op": "move_clip", "args": {"id": "c_3", "track": "t_empty", "start": 1}})),
        &["clips.c_3.start", "clips.c_3.track"],
    );
    assert_eq!(after["tracks"][1]["clips"], json!([]));
}

#[test]
fn split_keeps_fades_at_the_outer_ends() {
    let mut v = base();
    ops::apply(
        &mut v,
        &op(json!({"op": "split_clip", "args": {"id": "c_5", "at": 10, "new_id": "c_5b"}})),
        Checks::default(),
    )
    .unwrap();
    let left = ops::read_path(&v, "clips.c_5");
    let right = ops::read_path(&v, "clips.c_5b");
    assert_eq!(left["out"], json!(10.0));
    assert_eq!(right["in"], json!(10.0));
    assert_eq!(right["start"], json!(10.0));
    assert_eq!(right["out"], json!(19.7));
    assert!(left.get("fade_out").is_none() && left.get("fade_in").is_some());
    assert!(right.get("fade_in").is_none() && right.get("fade_out").is_some());

    let err = ops::apply(
        &mut v,
        &op(json!({"op": "split_clip", "args": {"id": "c_5", "at": 30, "new_id": "c_x"}})),
        Checks::default(),
    )
    .unwrap_err();
    assert_eq!(err.code, "BAD_ARGS");
}

#[test]
fn locked_tracks_refuse_every_operation() {
    let mut b = base();
    // Lock the subtitle track too, so caption operations are covered.
    ops::apply(
        &mut b,
        &op(json!({"op": "set_track", "args": {"id": "t_subs", "locked": true}})),
        Checks::default(),
    )
    .unwrap();
    let refused = [
        json!({"op": "remove_track", "args": {"id": "t_locked"}}),
        json!({"op": "set_track", "args": {"id": "t_locked", "name": "Mine"}}),
        json!({"op": "set_track", "args": {"id": "t_locked", "name": "Mine", "locked": false}}),
        json!({"op": "add_clip", "args": {"track": "t_locked", "clip": {"id": "c_x", "asset": "a_broll", "start": 5, "in": 0, "out": 1}}}),
        json!({"op": "remove_clip", "args": {"id": "c_9"}}),
        json!({"op": "move_clip", "args": {"id": "c_9", "start": 3}}),
        json!({"op": "move_clip", "args": {"id": "c_9", "track": "t_empty"}}),
        json!({"op": "move_clip", "args": {"id": "c_3", "track": "t_locked"}}),
        json!({"op": "trim_clip", "args": {"id": "c_9", "out": 0.5}}),
        json!({"op": "split_clip", "args": {"id": "c_9", "at": 0.5, "new_id": "c_x"}}),
        json!({"op": "set_clip", "args": {"id": "c_9", "opacity": 0.5}}),
        json!({"op": "add_caption", "args": {"track": "t_subs", "caption": {"id": "s_x", "start": 5, "end": 6, "text": "x"}}}),
        json!({"op": "set_caption", "args": {"id": "s_1", "text": "x"}}),
        json!({"op": "remove_caption", "args": {"id": "s_1"}}),
        json!({"op": "replace_captions", "args": {"track": "t_subs", "captions": []}}),
        json!({"op": "batch", "args": {"ops": [{"op": "remove_clip", "args": {"id": "c_9"}}]}}),
    ];
    for value in refused {
        let mut v = b.clone();
        let err = ops::apply(&mut v, &op(value.clone()), Checks::default()).unwrap_err();
        assert_eq!(err.code, "TRACK_LOCKED", "{value}");
    }

    // Text tracks too.
    let mut t = base();
    ops::apply(
        &mut t,
        &op(json!({"op": "set_track", "args": {"id": "t_text", "locked": true}})),
        Checks::default(),
    )
    .unwrap();
    for value in [
        json!({"op": "add_text", "args": {"track": "t_text", "clip": {"id": "c_x", "start": 5, "duration": 1, "text": "x"}}}),
        json!({"op": "set_text", "args": {"id": "c_4", "text": "x"}}),
    ] {
        let err = ops::apply(&mut t.clone(), &op(value.clone()), Checks::default()).unwrap_err();
        assert_eq!(err.code, "TRACK_LOCKED", "{value}");
    }

    // Unlocking is the one change allowed.
    round_trip(
        &b,
        &op(json!({"op": "set_track", "args": {"id": "t_locked", "locked": false}})),
        &["tracks.t_locked.locked"],
    );
}

#[test]
fn refusals_name_the_reason() {
    let b = base();
    let cases = [
        (
            json!({"op": "remove_asset", "args": {"id": "a_talk"}}),
            "ASSET_IN_USE",
        ),
        (
            json!({"op": "remove_asset", "args": {"id": "a_font"}}),
            "ASSET_IN_USE",
        ),
        (
            json!({"op": "remove_track", "args": {"id": "t_main"}}),
            "TRACK_NOT_EMPTY",
        ),
        (
            json!({"op": "remove_clip", "args": {"id": "c_404"}}),
            "NOT_FOUND",
        ),
        (
            json!({"op": "add_track", "args": {"track": {"id": "t_main", "kind": "video"}}}),
            "ID_EXISTS",
        ),
        (
            json!({"op": "set_clip", "args": {"id": "c_3", "asset": "a_talk"}}),
            "BAD_FIELD",
        ),
        (json!({"op": "set_clip", "args": {"id": "c_3"}}), "BAD_ARGS"),
        (
            json!({"op": "set_text", "args": {"id": "c_3", "text": "x"}}),
            "WRONG_TARGET",
        ),
        (
            json!({"op": "add_text", "args": {"track": "t_main", "clip": {"id": "c_x", "start": 40, "duration": 1, "text": "x"}}}),
            "WRONG_TRACK",
        ),
        (
            json!({"op": "move_clip", "args": {"id": "c_3"}}),
            "BAD_ARGS",
        ),
        (
            json!({"op": "add_track", "args": {"track": {"id": "t_x", "kind": "video", "clips": [{"id": "c_x"}]}}}),
            "BAD_ARGS",
        ),
    ];
    for (value, code) in cases {
        let err = ops::apply(&mut b.clone(), &op(value.clone()), Checks::default()).unwrap_err();
        assert_eq!(err.code, code, "{value}");
    }
}

/// A kind that starts with a vowel takes "an": "an audio track", "an asset" (#170).
#[test]
fn refusals_put_the_right_article_before_a_kind() {
    let b = base();
    let cases = [
        (
            json!({"op": "set_track", "args": {"id": "t_music", "style": {"uppercase": true}}}),
            "t_music is an audio track",
        ),
        (
            json!({"op": "add_asset", "args": {"asset": {"id": "a_talk", "kind": "video", "path": "x.mov"}}}),
            "an asset with id a_talk already exists",
        ),
        (
            json!({"op": "add_track", "args": {"track": {"id": "t_main", "kind": "video"}}}),
            "a track with id t_main already exists",
        ),
        (
            json!({"op": "add_text", "args": {"track": "t_music", "clip": {"id": "c_x", "start": 40, "duration": 1, "text": "x"}}}),
            "t_music is an audio track",
        ),
    ];
    for (value, expected) in cases {
        let err = ops::apply(&mut b.clone(), &op(value.clone()), Checks::default()).unwrap_err();
        assert!(err.message.contains(expected), "{value}: {}", err.message);
        assert!(!err.message.contains("a a"), "{}", err.message);
    }

    // A style font that names an image asset.
    let mut wrong = b.clone();
    wrong["tracks"][2]["clips"][0]["style"]["font"] = json!("a_spare");
    let messages: Vec<String> = validate(&project(&wrong))
        .into_iter()
        .map(|i| i.message)
        .collect();
    assert!(
        messages
            .iter()
            .any(|m| m == "style font \"a_spare\" is an image asset, not a font"),
        "{messages:?}"
    );
}

#[test]
fn ops_serialize_as_in_the_log() {
    let o = op(json!({"op": "trim_clip", "args": {"id": "c12", "out": 9.4}}));
    assert_eq!(o.name(), "trim_clip");
    assert_eq!(o.args(), json!({"id": "c12", "out": 9.4}));
    assert_eq!(
        Op::from_parts("trim_clip", &json!({"id": "c12", "out": 9.4})).unwrap(),
        o
    );
}

#[test]
fn path_rules() {
    assert!(ops::paths_overlap("clips.c_1", "clips.c_1.out"));
    assert!(ops::paths_overlap("clips.c_1.out", "clips.c_1.out"));
    assert!(!ops::paths_overlap("clips.c_1", "clips.c_10"));
    assert!(!ops::paths_overlap("clips.c_1.in", "clips.c_1.out"));
    assert!(ops::paths_overlap(
        "tracks.t_subs.captions",
        "tracks.t_subs.captions@2..5"
    ));
    assert!(!ops::paths_overlap(
        "tracks.t_subs.caption",
        "tracks.t_subs.captions@2..5"
    ));
    // Two ranges on one track overlap when they share a moment; touching ranges do not.
    assert!(ops::paths_overlap(
        "tracks.t_subs.captions@2.5..4.5",
        "tracks.t_subs.captions@1.5..3.2"
    ));
    assert!(!ops::paths_overlap(
        "tracks.t_subs.captions@1.5..3",
        "tracks.t_subs.captions@3..4"
    ));
    assert!(!ops::paths_overlap(
        "tracks.t_subs.captions@1..5",
        "tracks.t_other.captions@1..5"
    ));
    assert!(ops::same_value(&json!(1), &json!(1.0)));
    assert!(ops::same_value(
        &json!({"a": [1, 2.5]}),
        &json!({"a": [1.0, 2.5]})
    ));
    let b = base();
    assert_eq!(ops::read_path(&b, "clips.c_3.track"), json!("t_overlay"));
    assert_eq!(ops::read_path(&b, "clips.c_3.volume"), Value::Null);
    assert_eq!(ops::read_path(&b, "settings.fps"), json!(30));
    assert_eq!(ops::read_path(&b, "captions.s_1.end"), json!(2.1));
}

/// Image clips are timed with `start` + `duration` (#52): trim and split work on `duration`,
/// never add `in` or `out`, and both undo exactly.
#[test]
fn image_clips_trim_and_split_by_duration() {
    let mut v = base();
    ops::apply(
        &mut v,
        &op(json!({"op": "add_clip", "args": {"track": "t_empty", "clip": {"id": "c_img", "asset": "a_spare", "start": 0, "duration": 4}}})),
        Checks::default(),
    )
    .unwrap();
    assert!(validate(&project(&v)).is_empty());

    let trimmed = round_trip(
        &v,
        &op(json!({"op": "trim_clip", "args": {"id": "c_img", "duration": 3}})),
        &["clips.c_img.duration"],
    );
    assert_eq!(ops::read_path(&trimmed, "clips.c_img.duration"), json!(3));

    let split = round_trip(
        &v,
        &op(json!({"op": "split_clip", "args": {"id": "c_img", "at": 1.5, "new_id": "c_img2"}})),
        &["clips.c_img", "clips.c_img2"],
    );
    let left = ops::read_path(&split, "clips.c_img");
    let right = ops::read_path(&split, "clips.c_img2");
    assert_eq!(left["duration"], json!(1.5));
    assert_eq!(right["start"], json!(1.5));
    assert_eq!(right["duration"], json!(2.5));
    for clip in [&left, &right] {
        assert!(clip.get("in").is_none() && clip.get("out").is_none());
    }

    // An image has no source time, so trimming `in` is refused as a validation problem.
    let mut bad = v.clone();
    ops::apply(
        &mut bad,
        &op(json!({"op": "trim_clip", "args": {"id": "c_img", "in": 1}})),
        Checks::default(),
    )
    .unwrap();
    assert!(
        validate(&project(&bad))
            .iter()
            .any(|i| i.code == "WRONG_FIELD")
    );
}

/// Three captions at 0–1, 2–3 and 4–5 on `t_subs`.
fn three_captions() -> Value {
    let mut v = base();
    let set = op(
        json!({"op": "replace_captions", "args": {"track": "t_subs", "captions": [
            {"id": "s_a", "start": 0, "end": 1, "text": "one"},
            {"id": "s_b", "start": 2, "end": 3, "text": "two"},
            {"id": "s_c", "start": 4, "end": 5, "text": "three"}
        ]}}),
    );
    ops::apply(&mut v, &set, Checks::default()).unwrap();
    v
}

fn caption_ids(v: &Value) -> Vec<String> {
    ops::read_path(v, "tracks.t_subs")["captions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| c["id"].as_str().unwrap().to_owned())
        .collect()
}

/// With `from` and `to`, `replace_captions` changes only the captions that start in the range,
/// so re-transcribing one clip leaves the rest of the track alone (#15).
#[test]
fn a_ranged_replace_keeps_the_captions_outside_the_range() {
    let v = three_captions();
    let after = round_trip(
        &v,
        &op(
            json!({"op": "replace_captions", "args": {"track": "t_subs", "from": 1.5, "to": 4,
            "captions": [
                {"id": "s_x", "start": 1.5, "end": 2.5, "text": "two a"},
                {"id": "s_y", "start": 2.5, "end": 3.5, "text": "two b"}
            ]}}),
        ),
        &["tracks.t_subs.captions@1.5..4"],
    );
    assert_eq!(caption_ids(&after), ["s_a", "s_x", "s_y", "s_c"]);
    assert_eq!(
        ops::read_path(&after, "captions.s_c"),
        ops::read_path(&v, "captions.s_c")
    );

    // A caption that starts at `to` is outside; one that starts at `from` is inside.
    let after = round_trip(
        &v,
        &op(
            json!({"op": "replace_captions", "args": {"track": "t_subs", "from": 2, "to": 4,
            "captions": null}}),
        ),
        &["tracks.t_subs.captions@2..4"],
    );
    assert_eq!(caption_ids(&after), ["s_a", "s_c"]);

    // An empty range gets its new captions in order.
    let after = round_trip(
        &v,
        &op(
            json!({"op": "replace_captions", "args": {"track": "t_subs", "from": 1, "to": 2,
            "captions": [{"id": "s_x", "start": 1.2, "end": 1.8, "text": "between"}]}}),
        ),
        &["tracks.t_subs.captions@1..2"],
    );
    assert_eq!(caption_ids(&after), ["s_a", "s_x", "s_b", "s_c"]);
}

/// Undo of a ranged replace is exact whether the track had a list, an empty list or none.
#[test]
fn a_ranged_replace_undoes_exactly_with_or_without_a_list() {
    let mut empty = base();
    ops::apply(
        &mut empty,
        &op(json!({"op": "replace_captions", "args": {"track": "t_subs", "captions": []}})),
        Checks::default(),
    )
    .unwrap();
    let mut absent = base();
    ops::apply(
        &mut absent,
        &op(json!({"op": "replace_captions", "args": {"track": "t_subs", "captions": null}})),
        Checks::default(),
    )
    .unwrap();
    let new = json!({"op": "replace_captions", "args": {"track": "t_subs", "from": 0, "to": 5,
        "captions": [{"id": "s_x", "start": 1, "end": 2, "text": "new"}]}});
    for start in [&empty, &absent] {
        let after = round_trip(start, &op(new.clone()), &["tracks.t_subs.captions@0..5"]);
        assert_eq!(caption_ids(&after), ["s_x"]);
    }

    // Removing every caption of a list through a range drops the list, and undo brings it back.
    let v = three_captions();
    let after = round_trip(
        &v,
        &op(
            json!({"op": "replace_captions", "args": {"track": "t_subs", "from": 0, "to": 10,
            "captions": null}}),
        ),
        &["tracks.t_subs.captions@0..10"],
    );
    assert!(
        ops::read_path(&after, "tracks.t_subs")
            .get("captions")
            .is_none()
    );
}

#[test]
fn a_ranged_replace_refuses_captions_outside_the_range_and_bad_ranges() {
    let v = three_captions();
    let refused = [
        // Starts before the range.
        json!({"track": "t_subs", "from": 2, "to": 4, "captions": [{"start": 1.9, "end": 2.5, "text": "x"}]}),
        // Starts at `to`.
        json!({"track": "t_subs", "from": 2, "to": 4, "captions": [{"start": 4, "end": 4.5, "text": "x"}]}),
        // No start.
        json!({"track": "t_subs", "from": 2, "to": 4, "captions": [{"end": 2.5, "text": "x"}]}),
        // One end of the range only.
        json!({"track": "t_subs", "from": 2, "captions": []}),
        json!({"track": "t_subs", "to": 4, "captions": []}),
        // An empty or backwards range.
        json!({"track": "t_subs", "from": 4, "to": 4, "captions": []}),
        json!({"track": "t_subs", "from": 4, "to": 2, "captions": []}),
        json!({"track": "t_subs", "from": -5, "to": 0.5, "captions": null}),
        json!({"track": "t_subs", "from": -5, "to": -1, "captions": []}),
    ];
    for args in refused {
        let mut after = v.clone();
        let o = Op::from_parts("replace_captions", &args).unwrap();
        let err = ops::apply(&mut after, &o, Checks::default()).unwrap_err();
        assert_eq!(err.code, "BAD_ARGS", "{args}");
        assert_eq!(canonical(&after), canonical(&v), "{args} changed the file");
    }
}

/// An operation without a range is logged exactly as before ranges existed, so old logs replay.
#[test]
fn a_replace_without_a_range_is_written_as_before() {
    let o = op(json!({"op": "replace_captions", "args": {"track": "t_subs", "captions": []}}));
    assert_eq!(
        serde_json::to_value(&o).unwrap(),
        json!({"op": "replace_captions", "args": {"track": "t_subs", "captions": []}})
    );
    let mut v = three_captions();
    let inverse = ops::apply(&mut v, &o, Checks::default()).unwrap();
    assert!(
        serde_json::to_value(&inverse).unwrap()["args"]
            .get("from")
            .is_none()
    );
}
