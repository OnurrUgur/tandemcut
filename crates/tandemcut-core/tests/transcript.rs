//! From recognized words to captions (#15): source times to timeline times, grouping rules, and
//! the `replace_captions` operation for one clip.

use serde_json::{Value, json};
use tandemcut_core::model::{Caption, Clip, Settings, Track, Word};
use tandemcut_core::ops::{self, Checks, Op};
use tandemcut_core::transcript::{
    Rules, SpokenWord, captions_op, group, is_left_over, left_over_into, on_timeline, owner,
};
use tandemcut_core::{Project, to_canonical_string, validate};

/// The example project from docs/project-format.md: vertical, with `c_2` at 7.5–19.7 on the
/// timeline (source 14.5–26.7) and caption `s_1` at 0.4–2.1 on `t_subs`.
fn example() -> Value {
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/project-format.md"
    ))
    .unwrap();
    let start = doc.find("```json\n").unwrap() + 8;
    let end = start + doc[start..].find("\n```").unwrap();
    serde_json::from_str(&doc[start..end]).unwrap()
}

fn project(value: &Value) -> Project {
    serde_json::from_value(value.clone()).unwrap()
}

fn find_track<'a>(project: &'a Project, id: &str) -> &'a Track {
    project.tracks.iter().find(|t| t.id == id).unwrap()
}

/// The track whose clips hold `id`.
fn clip_track<'a>(project: &'a Project, id: &str) -> &'a Track {
    project
        .tracks
        .iter()
        .find(|t| t.clips().iter().any(|c| c.id == id))
        .unwrap()
}

fn find_clip<'a>(project: &'a Project, id: &str) -> &'a Clip {
    project
        .tracks
        .iter()
        .flat_map(|t| t.clips())
        .find(|c| c.id == id)
        .unwrap()
}

fn clip(start: f64, source_in: f64, out: f64) -> Clip {
    serde_json::from_value(
        json!({"id": "c_t", "asset": "a_t", "start": start, "in": source_in, "out": out}),
    )
    .unwrap()
}

fn spoken(text: &str, start: f64, end: f64) -> SpokenWord {
    SpokenWord {
        text: text.to_owned(),
        start,
        end: Some(end),
    }
}

fn word(text: &str, start: f64, end: f64) -> Word {
    serde_json::from_value(json!({"text": text, "start": start, "end": end})).unwrap()
}

fn rules(max_chars: usize) -> Rules {
    Rules {
        max_chars,
        max_lines: 2,
        min_duration: 1.0,
        max_duration: 3.5,
        max_pause: 0.3,
        uppercase: false,
        language: None,
    }
}

fn texts(captions: &[tandemcut_core::Caption]) -> Vec<&str> {
    captions.iter().map(|c| c.text.as_str()).collect()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[test]
fn no_words_give_no_captions() {
    assert!(on_timeline(&[], &clip(0.0, 0.0, 5.0)).is_empty());
    assert!(group(&[], &rules(32), 5.0).is_empty());
    let whitespace = [spoken("  ", 1.0, 1.2)];
    assert!(on_timeline(&whitespace, &clip(0.0, 0.0, 5.0)).is_empty());
}

#[test]
fn source_times_map_to_the_timeline_and_cut_parts_are_dropped() {
    // The clip uses source 5–9 and starts at 10 on the timeline.
    let words = [
        spoken("before", 4.0, 4.5),
        spoken("one", 6.0, 6.4),
        spoken("two", 8.0, 8.3),
        spoken("after", 9.2, 9.6),
    ];
    let timed = on_timeline(&words, &clip(10.0, 5.0, 9.0));
    let got: Vec<(&str, f64, f64)> = timed
        .iter()
        .map(|w| (w.text.as_str(), w.start, w.end))
        .collect();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[0].0, "one");
    assert!(close(got[0].1, 11.0) && close(got[0].2, 11.4), "{got:?}");
    assert_eq!(got[1].0, "two");
    assert!(close(got[1].1, 13.0) && close(got[1].2, 13.3), "{got:?}");
}

#[test]
fn a_word_cut_by_the_clip_edge_is_kept_by_its_middle_and_clamped() {
    let words = [
        spoken("starts", 4.8, 5.4),  // middle 5.1: inside, start clamped to `in`
        spoken("ends", 8.8, 9.1),    // middle 8.95: inside, end clamped to `out`
        spoken("mostly", 8.95, 9.5), // middle 9.225: outside
    ];
    let timed = on_timeline(&words, &clip(10.0, 5.0, 9.0));
    assert_eq!(timed.len(), 2, "{timed:?}");
    assert!(
        close(timed[0].start, 10.0) && close(timed[0].end, 10.4),
        "{timed:?}"
    );
    assert_eq!(timed[1].text, "ends");
    assert!(close(timed[1].start, 13.8), "{timed:?}");
    // The end of "ends" is cut by the next word's start before it is clamped to the clip.
    assert!(close(timed[1].end, 13.95), "{timed:?}");
}

#[test]
fn words_never_run_into_the_next_and_missing_ends_are_estimated() {
    let words = [
        SpokenWord {
            text: " Merhaba".into(),
            start: 1.0,
            end: None,
        },
        spoken(",", 1.4, 1.45),
        SpokenWord {
            text: "dünya".into(),
            start: 1.5,
            end: None,
        },
        spoken("son", 3.0, 3.6),
        spoken("kelime", 3.5, 4.0),
    ];
    let timed = on_timeline(&words, &clip(0.0, 0.0, 10.0));
    let got: Vec<(&str, f64, f64)> = timed
        .iter()
        .map(|w| (w.text.as_str(), w.start, w.end))
        .collect();
    // Punctuation on its own joins the word before it; text is trimmed.
    assert_eq!(got[0].0, "Merhaba,");
    // "Merhaba" alone would last 7 × 80 ms; the comma's end (1.45) is later, and is kept.
    assert!(close(got[0].2, 1.45), "{got:?}");
    // "dünya" has no end: 5 characters × 80 ms = 0.4 s.
    assert!(close(got[1].1, 1.5) && close(got[1].2, 1.9), "{got:?}");
    // "son" ends at 3.6 but "kelime" starts at 3.5.
    assert!(close(got[2].2, 3.5), "{got:?}");
    let project_words = serde_json::to_value(&timed).unwrap();
    assert!(project_words[0].get("extra").is_none(), "{project_words}");
}

#[test]
fn a_pause_of_exactly_300_ms_does_not_break_a_caption_but_a_longer_one_does() {
    let words = [
        word("bir", 1.0, 1.2),
        word("iki", 1.5, 1.7),  // 300 ms after "bir"
        word("üç", 2.001, 2.2), // 301 ms after "iki"
    ];
    let captions = group(&words, &rules(32), 10.0);
    assert_eq!(texts(&captions), ["bir iki", "üç"]);
}

#[test]
fn a_sentence_ends_a_caption_and_a_short_one_is_held_up_to_the_next() {
    let words = [
        word("Hi.", 1.0, 1.2),
        word("I", 1.4, 1.5),
        word("cut", 1.5, 1.8),
        word("videos.", 1.8, 2.2),
        word("\"Really?\"", 2.3, 2.6),
        word("Yes", 2.6, 2.8),
    ];
    let captions = group(&words, &rules(32), 3.0);
    assert_eq!(
        texts(&captions),
        ["Hi.", "I cut videos.", "\"Really?\"", "Yes"]
    );
    // Held up to the next caption's start, not the whole second.
    assert!(close(captions[0].end, 1.4), "{:?}", captions[0]);
    // Held to `until`, not past it.
    assert!(close(captions[3].end, 3.0), "{:?}", captions[3]);
    // Words stay on their caption and inside it.
    for c in &captions {
        let words = c.words.as_ref().unwrap();
        assert!(words[0].start >= c.start && words.last().unwrap().end <= c.end);
    }
}

#[test]
fn a_short_caption_lasts_a_second_when_there_is_room() {
    let captions = group(&[word("Merhaba.", 1.0, 1.3)], &rules(32), 10.0);
    assert!(close(captions[0].end, 2.0), "{:?}", captions[0]);
}

#[test]
fn a_comma_ends_a_caption_only_after_it_has_lasted_a_second() {
    let words = [
        word("Well,", 1.0, 1.3),
        word("then", 1.3, 1.6),
        word("today,", 1.6, 2.0),
        word("we", 2.0, 2.2),
    ];
    let captions = group(&words, &rules(32), 10.0);
    assert_eq!(texts(&captions), ["Well, then today,", "we"]);
}

#[test]
fn a_caption_lasts_at_most_three_and_a_half_seconds() {
    let words: Vec<Word> = (0..10)
        .map(|i| word("söz", f64::from(i) * 0.4, f64::from(i) * 0.4 + 0.4))
        .collect();
    let captions = group(&words, &rules(32), 10.0);
    // Eight words end at 3.2 s; the ninth would end at 3.6 s.
    assert_eq!(captions[0].words.as_ref().unwrap().len(), 8);
    assert_eq!(captions.len(), 2);
    assert!(captions.iter().all(|c| c.end - c.start <= 3.5 + 1e-9));
}

/// Fifteen four-letter words, 0.2 s each: 74 characters in 3 seconds.
fn fifteen_words() -> Vec<Word> {
    (0..15)
        .map(|i| word("abcd", f64::from(i) * 0.2, f64::from(i) * 0.2 + 0.2))
        .collect()
}

#[test]
fn vertical_video_gets_two_lines_of_32_characters_and_horizontal_two_of_42() {
    let settings = |w: u32, h: u32| -> Settings {
        serde_json::from_value(json!({"width": w, "height": h, "fps": 30})).unwrap()
    };
    let track: Track = serde_json::from_value(json!({"id": "t_subs", "kind": "subtitle"})).unwrap();
    let vertical = Rules::for_track(&track, &settings(1080, 1920));
    let horizontal = Rules::for_track(&track, &settings(1920, 1080));
    assert_eq!(vertical.max_chars, 32);
    assert_eq!(
        Rules::for_track(&track, &settings(1080, 1080)).max_chars,
        32
    );
    assert_eq!(horizontal.max_chars, 42);

    // 6 words fit a 32-character line (29 characters), 8 a 42-character one (39).
    let captions = group(&fifteen_words(), &vertical, 10.0);
    assert_eq!(captions.len(), 2);
    assert_eq!(captions[0].words.as_ref().unwrap().len(), 12);
    assert_eq!(captions[0].text.lines().count(), 2);
    assert!(captions[0].text.lines().all(|l| l.chars().count() <= 32));
    let captions = group(&fifteen_words(), &horizontal, 10.0);
    assert_eq!(captions.len(), 1);
    assert_eq!(captions[0].text.lines().count(), 2);

    // A track's own line length wins.
    let styled: Track = serde_json::from_value(
        json!({"id": "t_subs", "kind": "subtitle", "style": {"max_chars": 16}}),
    )
    .unwrap();
    assert_eq!(
        Rules::for_track(&styled, &settings(1920, 1080)).max_chars,
        16
    );
}

#[test]
fn turkish_letters_count_as_characters_not_bytes() {
    // "ağaç ağaç" is 9 characters and 13 bytes.
    let words = [word("ağaç", 1.0, 1.3), word("ağaç", 1.3, 1.6)];
    let one_line = Rules {
        max_lines: 1,
        ..rules(9)
    };
    assert_eq!(texts(&group(&words, &one_line, 10.0)), ["ağaç ağaç"]);
}

#[test]
fn a_word_longer_than_a_line_gets_a_line_of_its_own() {
    let long = "Donaudampfschifffahrtsgesellschaftskapitän"; // 42 characters
    let words = [
        word("bu", 0.0, 0.2),
        word("bir", 0.2, 0.4),
        word(long, 0.4, 1.4),
        word("oldu", 1.4, 1.6),
        word(long, 1.6, 2.6),
    ];
    let captions = group(&words, &rules(32), 10.0);
    assert_eq!(
        texts(&captions),
        [format!("bu bir\n{long}"), format!("oldu\n{long}")]
    );
    let alone = group(&[word(long, 0.0, 1.0)], &rules(32), 10.0);
    assert_eq!(texts(&alone), [long]);
}

#[test]
fn words_that_start_together_stay_in_one_caption() {
    let words = [word("Hi.", 1.0, 1.0), word("There", 1.0, 1.3)];
    let captions = group(&words, &rules(32), 10.0);
    assert_eq!(texts(&captions), ["Hi. There"]);
    assert!(captions[0].end > captions[0].start);
}

#[test]
fn the_operation_replaces_only_the_clips_range_and_validates() {
    let mut value = example();
    let before = project(&value);
    let track = find_track(&before, "t_subs").clone();
    let c_2 = find_clip(&before, "c_2").clone();
    // Source 14.5–26.7 is timeline 7.5–19.7.
    let words = [
        spoken("cut", 14.0, 14.4), // cut away
        spoken("Here", 15.0, 15.3),
        spoken("we", 15.3, 15.5),
        spoken("go.", 15.5, 15.9),
        spoken("Next", 17.0, 17.4),
        spoken("part", 17.4, 17.8),
    ];
    let op = captions_op(&track, clip_track(&before, "c_2"), &c_2, &words, &before)
        .unwrap()
        .unwrap();
    let Op::ReplaceCaptions {
        from,
        to,
        ref captions,
        ref clip,
        ..
    } = op
    else {
        panic!("{op:?}");
    };
    // c_2 starts at 7.5, but c_1 runs to 7.8 and owns the overlap.
    assert_eq!((from, to), (Some(7.8), Some(c_2.end().unwrap())));
    // The operation depends on c_2's place, and each caption names it.
    assert_eq!(clip.as_deref(), Some("c_2"));
    assert!(
        captions
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c.get("id").is_none())
    );

    let mut op = op;
    let mut next = 2;
    ops::new_id_slots(&mut op, &mut |prefix, slot| {
        if slot.is_none() {
            *slot = Some(format!("{prefix}_{next}"));
            next += 1;
        }
    });
    let canonical_before = to_canonical_string(&before);
    let inverse = ops::apply(&mut value, &op, Checks::default()).unwrap();
    let after = project(&value);
    assert!(validate(&after).is_empty(), "{:?}", validate(&after));
    let captions = find_track(&after, "t_subs").captions();
    let got: Vec<(&str, &str, f64)> = captions
        .iter()
        .map(|c| (c.id.as_str(), c.text.as_str(), c.start))
        .collect();
    assert_eq!(got.len(), 3, "{got:?}");
    assert_eq!(got[0].0, "s_1"); // outside the clip: untouched
    assert_eq!((got[1].1, got[2].1), ("Here we go.", "Next part"));
    assert_eq!(captions[0].clip, None);
    assert!(
        captions[1..]
            .iter()
            .all(|c| c.clip.as_deref() == Some("c_2"))
    );
    assert!(close(got[1].2, 8.0) && close(got[2].2, 10.0), "{got:?}");

    ops::apply(&mut value, &inverse, Checks::default()).unwrap();
    assert_eq!(to_canonical_string(&project(&value)), canonical_before);
}

#[test]
fn silence_clears_the_clips_range_and_a_clip_without_a_source_range_is_refused() {
    let before = project(&example());
    let track = find_track(&before, "t_subs").clone();
    let op = captions_op(
        &track,
        clip_track(&before, "c_2"),
        find_clip(&before, "c_2"),
        &[],
        &before,
    )
    .unwrap()
    .unwrap();
    let Op::ReplaceCaptions { captions, .. } = op else {
        panic!()
    };
    assert_eq!(captions, json!([]));
    let title = find_clip(&before, "c_4");
    let error = captions_op(&track, clip_track(&before, "c_4"), title, &[], &before).unwrap_err();
    assert_eq!(error.code, "BAD_ARGS");
}

/// Applies `op` with fresh caption IDs (`s_{next}`) and returns its inverse.
fn apply_with_ids(value: &mut serde_json::Value, op: Op, next: &mut u32) -> Op {
    let mut op = op;
    ops::new_id_slots(&mut op, &mut |prefix, slot| {
        if slot.is_none() {
            *slot = Some(format!("{prefix}_{next}"));
            *next += 1;
        }
    });
    ops::apply(value, &op, Checks::default()).unwrap()
}

fn range(op: &Op) -> (Option<f64>, Option<f64>) {
    let Op::ReplaceCaptions { from, to, .. } = op else {
        panic!("{op:?}");
    };
    (*from, *to)
}

#[test]
fn where_clips_overlap_the_earlier_clips_caption_owns_the_overlap() {
    // c_1 is timeline 0–7.8 (source 3.2–11), c_2 is 7.5–19.7 (source 14.5–26.7), fading in.
    let mut value = example();
    let mut next = 2;
    let before = project(&value);
    let track = find_track(&before, "t_subs").clone();
    let c_1 = find_clip(&before, "c_1").clone();
    let first = [spoken("Last", 10.4, 10.7), spoken("words.", 10.7, 11.0)];
    let op = captions_op(&track, clip_track(&before, "c_1"), &c_1, &first, &before)
        .unwrap()
        .unwrap();
    apply_with_ids(&mut value, op, &mut next);
    let middle = project(&value);
    let kept = find_track(&middle, "t_subs")
        .captions()
        .last()
        .unwrap()
        .clone();
    assert_eq!(
        (kept.text.as_str(), kept.start, kept.end),
        ("Last words.", 7.2, 7.8)
    );

    let track = find_track(&middle, "t_subs").clone();
    let c_2 = find_clip(&middle, "c_2").clone();
    let second = [
        spoken("Fade", 14.5, 14.7), // timeline 7.5–7.7: its middle is under the caption above
        spoken("Hello", 14.8, 15.1),
        spoken("there.", 15.1, 15.4),
    ];
    let op = captions_op(&track, clip_track(&middle, "c_2"), &c_2, &second, &middle)
        .unwrap()
        .unwrap();
    assert_eq!(range(&op), (Some(7.8), Some(c_2.end().unwrap())));
    apply_with_ids(&mut value, op, &mut next);
    let after = project(&value);
    let problems = validate(&after);
    assert!(problems.is_empty(), "{problems:?}");
    let captions = find_track(&after, "t_subs").captions();
    assert!(captions.contains(&kept), "{captions:?}");
    assert_eq!(texts(captions), ["Last words.", "Hello there."]);
    assert!(close(captions[1].start, 7.8), "{captions:?}");
}

#[test]
fn a_caption_that_runs_into_the_clip_is_kept_and_a_covered_clip_gives_no_operation() {
    let mut value = example();
    // A hand-made caption from 7.0 to 9.0 runs 1.5 s into c_2, which starts at 7.5.
    value["tracks"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|t| t["id"] == "t_subs")
        .unwrap()["captions"] = json!([{"id": "s_1", "start": 7.0, "end": 9.0, "text": "Mine"}]);
    let before = project(&value);
    let track = find_track(&before, "t_subs").clone();
    let c_2 = find_clip(&before, "c_2").clone();
    let words = [
        spoken("under", 15.6, 15.9), // timeline 8.6–8.9: before 9.0, dropped
        spoken("after", 16.0, 16.4), // timeline 9.0–9.4
    ];
    let op = captions_op(&track, clip_track(&before, "c_2"), &c_2, &words, &before)
        .unwrap()
        .unwrap();
    assert_eq!(range(&op).0, Some(9.0));
    let mut next = 2;
    apply_with_ids(&mut value, op, &mut next);
    let after = project(&value);
    assert!(validate(&after).is_empty(), "{:?}", validate(&after));
    assert_eq!(
        texts(find_track(&after, "t_subs").captions()),
        ["Mine", "after"]
    );

    // A caption that lasts past the clip leaves nothing to transcribe.
    let mut covered = track.clone();
    covered.captions.as_mut().unwrap()[0].end = 30.0;
    assert_eq!(
        captions_op(&covered, clip_track(&before, "c_2"), &c_2, &words, &before).unwrap(),
        None
    );
}

#[test]
fn a_caption_left_over_from_a_moved_clip_does_not_keep_new_captions_out() {
    let mut value = example();
    // Two captions transcribed from c_1, which now ends at 7.8: the one at 7.0 is still c_1's,
    // but c_1 no longer plays at 7.8, so the one there is left over (c_1 was trimmed).
    let subs = value["tracks"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|t| t["id"] == "t_subs")
        .unwrap();
    subs["captions"] = json!([
        {"id": "s_1", "start": 7.0, "end": 7.8, "text": "Still c_1", "clip": "c_1"},
        {"id": "s_2", "start": 7.8, "end": 9.0, "text": "Moved", "clip": "c_1"}
    ]);
    let before = project(&value);
    let track = find_track(&before, "t_subs").clone();
    let [kept, moved] = track.captions() else {
        panic!()
    };
    assert_eq!(owner(&before, kept).map(|c| c.id.as_str()), Some("c_1"));
    assert!(!is_left_over(&before, kept));
    assert!(is_left_over(&before, moved));
    let c_2 = find_clip(&before, "c_2").clone();
    let op = captions_op(&track, clip_track(&before, "c_2"), &c_2, &[], &before)
        .unwrap()
        .unwrap();
    // The range starts where c_1 ends, not past the left-over caption.
    assert_eq!(range(&op).0, Some(7.8));
    // It starts at 7.8 itself, so the operation replaces it; one that started earlier would be
    // removed by itself.
    assert!(left_over_into(&track, &before, 7.8).is_empty());
    let ids: Vec<&str> = left_over_into(&track, &before, 8.0)
        .iter()
        .map(|c| c.id.as_str())
        .collect();
    assert_eq!(ids, ["s_2"]);
    // A caption made by hand belongs to no clip and is never left over.
    let mut typed = moved.clone();
    typed.clip = None;
    assert!(owner(&before, &typed).is_none() && !is_left_over(&before, &typed));
}

#[test]
fn words_come_out_in_time_order_whatever_order_they_arrive_in() {
    let words = on_timeline(
        &[spoken("two", 2.0, 2.2), spoken("one", 1.0, 1.2)],
        &clip(0.0, 0.0, 10.0),
    );
    let got: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    assert_eq!(got, ["one", "two"]);
}

#[test]
fn a_word_whose_middle_is_exactly_at_the_out_point_is_dropped() {
    let words = on_timeline(
        &[spoken("in", 10.0, 10.5), spoken("edge", 10.5, 11.5)],
        &clip(0.0, 0.0, 11.0),
    );
    let got: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    assert_eq!(got, ["in"]);
}

#[test]
fn an_ellipsis_ends_a_caption_like_a_full_stop() {
    let words = [word("Wait…", 0.0, 0.3), word("what", 0.3, 0.6)];
    assert_eq!(texts(&group(&words, &rules(32), 10.0)), ["Wait…", "what"]);
}

#[test]
fn an_opening_quote_or_bracket_joins_the_word_after_it() {
    let words = on_timeline(
        &[
            spoken("He", 1.0, 1.2),
            spoken("said", 1.2, 1.4),
            spoken("“", 1.4, 1.45),
            spoken("hi", 1.45, 1.6),
            spoken("”", 1.6, 1.65),
            spoken("(", 1.7, 1.75),
        ],
        &clip(0.0, 0.0, 10.0),
    );
    let got: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    // A closing mark joins the word before; an opening one with nothing after it is dropped.
    assert_eq!(got, ["He", "said", "“hi”"]);
    assert!(close(words[2].start, 1.4));
}

#[test]
fn lines_are_measured_in_the_capitals_the_track_shows() {
    // "Straße gut" fits 10 characters, but it is shown as "STRASSE GUT", which does not.
    let words = [word("Straße", 0.0, 0.4), word("gut", 0.4, 0.7)];
    assert_eq!(texts(&group(&words, &rules(10), 10.0)), ["Straße gut"]);
    let capitals = Rules {
        uppercase: true,
        language: Some("de".into()),
        ..rules(10)
    };
    assert_eq!(texts(&group(&words, &capitals, 10.0)), ["Straße\ngut"]);
}

#[test]
fn a_straight_quote_closes_when_one_is_open() {
    let words = on_timeline(
        &[
            spoken("said", 1.0, 1.2),
            spoken("\"", 1.2, 1.25),
            spoken("hi", 1.25, 1.4),
            spoken("\"", 1.4, 1.45),
            spoken("and", 1.5, 1.7),
            spoken("\"", 1.7, 1.75),
            spoken("bye", 1.75, 1.9),
            spoken("\"", 1.9, 1.95),
        ],
        &clip(0.0, 0.0, 10.0),
    );
    let got: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
    assert_eq!(got, ["said", "\"hi\"", "and", "\"bye\""]);
}

/// Sets the captions on `t_subs` of the example project.
fn with_captions(captions: serde_json::Value) -> serde_json::Value {
    let mut value = example();
    value["tracks"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|t| t["id"] == "t_subs")
        .unwrap()["captions"] = captions;
    value
}

#[test]
fn captions_inside_the_overlap_stay_with_the_earlier_clip() {
    // c_1 ends at 7.8 and c_2 starts at 7.5; both kept captions start inside the overlap.
    for kept in [
        json!([{"id": "s_1", "start": 7.6, "end": 7.8, "text": "Late"}]),
        json!([
            {"id": "s_1", "start": 6.0, "end": 7.5, "text": "Before"},
            {"id": "s_2", "start": 7.5, "end": 7.8, "text": "Late"}
        ]),
    ] {
        let mut value = with_captions(kept.clone());
        let before = project(&value);
        let track = find_track(&before, "t_subs").clone();
        let c_2 = find_clip(&before, "c_2").clone();
        let words = [spoken("Hello", 15.0, 15.3), spoken("there.", 15.3, 15.6)];
        let op = captions_op(&track, clip_track(&before, "c_2"), &c_2, &words, &before)
            .unwrap()
            .unwrap();
        assert_eq!(range(&op).0, Some(7.8));
        let mut next = 3;
        apply_with_ids(&mut value, op, &mut next);
        let after = project(&value);
        assert!(validate(&after).is_empty(), "{:?}", validate(&after));
        let captions = find_track(&after, "t_subs").captions();
        let mut expected: Vec<&str> = kept
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["text"].as_str().unwrap())
            .collect();
        expected.push("Hello there.");
        assert_eq!(texts(captions), expected);
    }
}

#[test]
fn a_left_over_caption_that_starts_before_the_clip_does_not_move_its_range() {
    // c_1 ends at 7.8 and c_2 starts at 7.5: c_2's range starts at 7.8. A caption from 7.6 to
    // 9.0 of a clip since removed is left over, so it does not move the range past 9.0; it is
    // one to remove.
    let value = with_captions(json!([
        {"id": "s_1", "start": 7.6, "end": 9.0, "text": "Moved", "clip": "c_gone"}
    ]));
    let before = project(&value);
    let track = find_track(&before, "t_subs").clone();
    let c_2 = find_clip(&before, "c_2").clone();
    let words = [spoken("Hello", 15.0, 15.3)];
    let op = captions_op(&track, clip_track(&before, "c_2"), &c_2, &words, &before)
        .unwrap()
        .unwrap();
    assert_eq!(range(&op).0, Some(7.8));
    // Typed by hand, the same caption is kept and the range starts past it.
    let mut typed = track.clone();
    typed.captions.as_mut().unwrap()[0].clip = None;
    let op = captions_op(&typed, clip_track(&before, "c_2"), &c_2, &words, &before)
        .unwrap()
        .unwrap();
    assert_eq!(range(&op).0, Some(9.0));
}

/// A small fixed-seed generator, so the random test needs no dependency and is repeatable.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A whole number of milliseconds in `[low, high)`, as seconds.
    fn seconds(&mut self, low: f64, high: f64) -> f64 {
        let ms = ((high - low) * 1000.0) as u64;
        low + (self.next() % ms.max(1)) as f64 / 1000.0
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[(self.next() % items.len() as u64) as usize]
    }
}

/// Transcribes `c_2` into random captions, after `c_1` (sometimes fading into it), with
/// captions made by hand, ones of clips that still play under them and ones left over from
/// moved or removed clips. Whatever the layout, the result validates (so no two captions
/// overlap and no text shows twice), every caption that is kept stays as it was, no left-over
/// caption runs into the new ones, the new captions stay inside the clip and name it, and the
/// inverse gives back the file exactly.
#[test]
fn transcribing_into_random_captions_keeps_what_it_should_and_never_doubles_text() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    for round in 0..5_000 {
        let c_1_end = random.seconds(2.0, 10.0);
        let fade = if random.next().is_multiple_of(2) {
            random.seconds(0.1, 1.0)
        } else {
            0.0
        };
        let c_2_start = if fade > 0.0 {
            c_1_end - fade
        } else {
            c_1_end + random.seconds(0.0, 3.0)
        };
        let c_2_length = random.seconds(1.0, 10.0);
        let mut c_2 = json!({"id": "c_2", "asset": "a_v", "start": c_2_start, "in": 20.0, "out": 20.0 + c_2_length});
        if fade > 0.0 {
            c_2["transition_in"] = json!({"type": "fade", "duration": fade});
        }
        let mut captions = Vec::new();
        let mut at = random.seconds(0.0, 1.0);
        while at < c_2_start + c_2_length + 3.0 {
            let end = at + random.seconds(0.2, 3.0);
            let mut caption = json!({"id": format!("s_{}", captions.len() + 1), "start": at, "end": end, "text": "x"});
            match random.pick(&["hand", "c_1", "c_2", "c_far", "c_gone"]) {
                "hand" => {}
                clip => caption["clip"] = json!(clip),
            }
            captions.push(caption);
            at = end + random.seconds(0.0, 2.0);
        }
        let mut value = json!({
            "tandemcut": "0.1",
            "rev": 0,
            "settings": {"width": 1080, "height": 1920, "fps": 30, "sample_rate": 48000},
            "assets": [{"id": "a_v", "kind": "video", "path": "v.mp4"}],
            "tracks": [
                {"id": "t_1", "kind": "video", "clips": [
                    {"id": "c_1", "asset": "a_v", "start": 0.0, "in": 0.0, "out": c_1_end},
                    c_2
                ]},
                {"id": "t_far", "kind": "video", "clips": [
                    {"id": "c_far", "asset": "a_v", "start": 100.0, "in": 0.0, "out": 5.0}
                ]},
                {"id": "t_subs", "kind": "subtitle", "captions": captions}
            ]
        });
        let before = project(&value);
        assert!(
            validate(&before).is_empty(),
            "round {round}: {:?}",
            validate(&before)
        );
        let track = find_track(&before, "t_subs").clone();
        let clip = find_clip(&before, "c_2").clone();
        let words: Vec<SpokenWord> = (0..(random.next() % 30))
            .map(|_| {
                let start = random.seconds(19.0, 21.0 + c_2_length);
                spoken("w", start, start + random.seconds(0.05, 0.8))
            })
            .collect();
        let Some(op) =
            captions_op(&track, find_track(&before, "t_1"), &clip, &words, &before).unwrap()
        else {
            continue;
        };
        let (Some(from), Some(to)) = range(&op) else {
            panic!("round {round}: {op:?}")
        };
        let removed: Vec<String> = left_over_into(&track, &before, from)
            .iter()
            .map(|c| c.id.clone())
            .collect();
        let kept: Vec<Caption> = track
            .captions()
            .iter()
            .filter(|c| !(c.start >= from && c.start < to) && !removed.contains(&c.id))
            .cloned()
            .collect();
        assert!(
            kept.iter()
                .filter(|c| c.start < from && c.end > from)
                .all(|c| !is_left_over(&before, c)),
            "round {round}: a left-over caption runs into the range"
        );

        let canonical_before = to_canonical_string(&before);
        let mut next = 1000;
        let mut inverses = Vec::new();
        for id in &removed {
            let remove = Op::RemoveCaption {
                id: id.clone(),
                prune: false,
            };
            inverses.push(ops::apply(&mut value, &remove, Checks::default()).unwrap());
        }
        inverses.push(apply_with_ids(&mut value, op, &mut next));
        let after = project(&value);
        let problems = validate(&after);
        assert!(problems.is_empty(), "round {round}: {problems:?}");
        let now = find_track(&after, "t_subs").captions();
        for caption in &kept {
            assert!(now.contains(caption), "round {round}: lost {caption:?}");
        }
        for caption in now.iter().filter(|c| !kept.contains(c)) {
            assert_eq!(caption.clip.as_deref(), Some("c_2"), "round {round}");
            assert!(
                caption.start >= from - 1e-9 && caption.end <= to + 1e-9,
                "round {round}: {caption:?} is outside {from}–{to}"
            );
        }

        for inverse in inverses.iter().rev() {
            ops::apply(&mut value, inverse, Checks::default()).unwrap();
        }
        assert_eq!(
            to_canonical_string(&project(&value)),
            canonical_before,
            "round {round}"
        );
    }
}
