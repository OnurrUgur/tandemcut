//! From recognized words to captions (#15): source times to timeline times, grouping rules, and
//! the `replace_captions` operation for one clip.

use serde_json::{Value, json};
use tandemcut_core::model::{Clip, Settings, Track, Word};
use tandemcut_core::ops::{self, Checks, Op};
use tandemcut_core::transcript::{Rules, SpokenWord, captions_op, group, on_timeline};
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
    let op = captions_op(&track, &c_2, &words, &before.settings).unwrap();
    let Op::ReplaceCaptions {
        from,
        to,
        ref captions,
        ..
    } = op
    else {
        panic!("{op:?}");
    };
    assert_eq!((from, to), (Some(7.5), Some(c_2.end().unwrap())));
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
    assert!(close(got[1].2, 8.0) && close(got[2].2, 10.0), "{got:?}");

    ops::apply(&mut value, &inverse, Checks::default()).unwrap();
    assert_eq!(to_canonical_string(&project(&value)), canonical_before);
}

#[test]
fn silence_clears_the_clips_range_and_a_clip_without_a_source_range_is_refused() {
    let before = project(&example());
    let track = find_track(&before, "t_subs").clone();
    let op = captions_op(&track, find_clip(&before, "c_2"), &[], &before.settings).unwrap();
    let Op::ReplaceCaptions { captions, .. } = op else {
        panic!()
    };
    assert_eq!(captions, json!([]));
    let title = find_clip(&before, "c_4");
    let error = captions_op(&track, title, &[], &before.settings).unwrap_err();
    assert_eq!(error.code, "BAD_ARGS");
}
