//! `.srt` reading and writing (#17): every tolerance case, and a clean round trip.

use tandemcut_core::srt::{Cue, parse, write};

fn cue(start: f64, end: f64, text: &str) -> Cue {
    Cue {
        start,
        end,
        text: text.to_owned(),
    }
}

const CLEAN: &str = "1\n00:00:01,000 --> 00:00:02,500\nHello there\n\n\
                     2\n00:01:03,040 --> 00:01:05,250\nTwo lines\nof text\n\n";

#[test]
fn a_clean_file_round_trips_byte_for_byte() {
    let cues = parse(CLEAN).unwrap();
    assert_eq!(
        cues,
        [
            cue(1.0, 2.5, "Hello there"),
            cue(63.04, 65.25, "Two lines\nof text")
        ]
    );
    assert_eq!(write(&cues), CLEAN);
}

#[test]
fn byte_order_mark() {
    assert_eq!(
        parse(&format!("\u{feff}{CLEAN}")).unwrap(),
        parse(CLEAN).unwrap()
    );
}

#[test]
fn crlf_line_ends() {
    assert_eq!(
        parse(&CLEAN.replace('\n', "\r\n")).unwrap(),
        parse(CLEAN).unwrap()
    );
}

#[test]
fn missing_final_blank_line() {
    assert_eq!(parse(CLEAN.trim_end()).unwrap(), parse(CLEAN).unwrap());
    assert_eq!(
        parse("1\n00:00:01,000 --> 00:00:02,000\nLast").unwrap(),
        [cue(1.0, 2.0, "Last")]
    );
}

#[test]
fn dot_before_milliseconds() {
    assert_eq!(
        parse(&CLEAN.replace(',', ".")).unwrap(),
        parse(CLEAN).unwrap()
    );
}

#[test]
fn html_tags_are_removed() {
    let input = "1\n00:00:01,000 --> 00:00:02,000\n<i>Quiet</i> <b>please</b>\n<font color=\"#ff0\">now</font>, 1 < 2\n";
    assert_eq!(
        parse(input).unwrap(),
        [cue(1.0, 2.0, "Quiet please\nnow, 1 < 2")]
    );
}

#[test]
fn multi_line_text_is_kept() {
    let input = "1\n00:00:01,000 --> 00:00:02,000\none\ntwo\nthree\n";
    assert_eq!(parse(input).unwrap(), [cue(1.0, 2.0, "one\ntwo\nthree")]);
}

#[test]
fn extra_blank_lines_position_hints_and_missing_numbers() {
    let input = "\n\n1\n00:00:01,000 --> 00:00:02,000 X1:100 X2:200 Y1:10 Y2:20\nA\n\n\n\
                 00:00:03,000 --> 00:00:04,000\nB\n";
    assert_eq!(
        parse(input).unwrap(),
        [cue(1.0, 2.0, "A"), cue(3.0, 4.0, "B")]
    );
}

#[test]
fn errors_name_the_line() {
    let err = parse("1\n00:00:01,000 -> 00:00:02,000\nA\n").unwrap_err();
    assert_eq!(err.line, 1);
    let err = parse("1\n00:00:01,000 --> 2 seconds\nA\n").unwrap_err();
    assert_eq!(err.line, 2);
    assert!(err.to_string().contains("\"2\" is not a time"), "{err}");
}
