//! The parts of the engine that run without a model: VAD blocks, joining tokens into words, the
//! model lags. A real transcription needs a model and runs on the Mac.

use tandemcut_whisper::engine::{SAMPLE_RATE, Word, lag, speech_blocks, words_from_pieces};
use tandemcut_whisper::models::find;

fn seconds(samples: usize) -> f64 {
    samples as f64 / f64::from(SAMPLE_RATE)
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

fn blocks_in_seconds(spans: &[(f64, f64)], total: f64) -> Vec<(f64, f64)> {
    let samples = (total * f64::from(SAMPLE_RATE)) as usize;
    speech_blocks(spans, samples)
        .into_iter()
        .map(|b| (seconds(b.start), seconds(b.end)))
        .collect()
}

#[test]
fn spans_less_than_two_seconds_apart_are_one_padded_block() {
    let got = blocks_in_seconds(&[(1.0, 2.0), (3.9, 5.0), (8.0, 9.0)], 60.0);
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(close(got[0].0, 0.8) && close(got[0].1, 5.2), "{got:?}");
    assert!(close(got[1].0, 7.8) && close(got[1].1, 9.2), "{got:?}");
}

#[test]
fn spans_exactly_two_seconds_apart_stay_apart() {
    let got = blocks_in_seconds(&[(1.0, 2.0), (4.0, 5.0)], 60.0);
    assert_eq!(got.len(), 2, "{got:?}");
}

#[test]
fn blocks_stay_inside_the_audio() {
    let got = blocks_in_seconds(&[(0.05, 1.0), (9.0, 9.95)], 10.0);
    assert!(close(got[0].0, 0.0), "{got:?}");
    assert!(close(got[1].1, 10.0), "{got:?}");
    // A span past the end of the audio gives nothing.
    assert!(blocks_in_seconds(&[(12.0, 13.0)], 10.0).is_empty());
    assert!(blocks_in_seconds(&[], 10.0).is_empty());
}

#[test]
fn a_span_inside_the_one_before_is_merged_not_repeated() {
    // VAD can return one; the block must keep the longer end, or words would come twice.
    let got = blocks_in_seconds(&[(1.0, 6.0), (2.0, 3.0)], 60.0);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(close(got[0].0, 0.8) && close(got[0].1, 6.2), "{got:?}");
}

fn piece(text: &str, t_dtw: i64) -> (String, i64) {
    (text.to_owned(), t_dtw)
}

#[test]
fn tokens_join_into_words_at_their_first_tokens_dtw_time() {
    let words = words_from_pieces(
        [
            piece("[_BEG_]", 0),
            piece("<|en|>", 0),
            piece(" Hel", 120),
            piece("lo", 140),
            piece(" there", 180),
            piece(".", 210),
            piece(" lost", -1), // no DTW time
            piece("[_TT_50]", 250),
        ],
        10.0 - 0.145,
    );
    let got: Vec<(&str, f64)> = words.iter().map(|w| (w.text.as_str(), w.start)).collect();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!((got[0].0, got[1].0), ("Hello", "there."));
    assert!(
        close(got[0].1, 11.055) && close(got[1].1, 11.655),
        "{got:?}"
    );
    assert!(words.iter().all(|w| w.end.is_none()));
}

#[test]
fn the_first_token_starts_a_word_even_without_a_space_and_no_start_is_negative() {
    let words = words_from_pieces([piece("Merhaba", 5), piece(" dünya", 60)], -0.145);
    assert_eq!(
        words,
        [
            Word {
                text: "Merhaba".into(),
                start: 0.0,
                end: None
            },
            Word {
                text: "dünya".into(),
                start: 0.6 - 0.145,
                end: None
            },
        ]
    );
    assert!(words_from_pieces([piece(" ", 10)], 0.0).is_empty());
}

#[test]
fn each_speech_model_has_the_spikes_lag_and_vad_has_none() {
    let lag_of = |name: &str| lag(find(name).unwrap());
    assert_eq!(lag_of("base"), Some(0.155));
    assert_eq!(lag_of("small"), Some(0.145));
    assert_eq!(lag_of("medium"), Some(0.270));
    assert_eq!(lag_of("silero-v5.1.2"), None);
}
