//! The parts of the engine that run without a model: VAD blocks, joining tokens into words, the
//! model lags, which models `load` takes. `a_real_model_transcribes_and_cancels` runs a real
//! model and is opt-in (see its comment).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};
use tandemcut_whisper::engine::{
    Engine, Error, Options, SAMPLE_RATE, Word, lag, speech_blocks, words_from_pieces,
};
use tandemcut_whisper::models::{self, CheckedModel, Model, Purpose, find};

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

/// A checked stand-in for a model: a few bytes on disk under a made-up model with their hash.
fn fake(dir: &Path, name: &'static str, purpose: Purpose) -> CheckedModel {
    let path = dir.join(name);
    std::fs::write(&path, name).unwrap();
    let sha256: String = Sha256::digest(name.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let model = Model {
        name,
        purpose,
        repo: "example/models",
        file: name,
        sha256: Box::leak(sha256.into_boxed_str()),
        bytes: name.len() as u64,
    };
    CheckedModel::verify(&model, &path).unwrap()
}

#[test]
fn load_refuses_models_in_the_wrong_place_before_reading_them() {
    // The fake files aren't models: each case must fail before whisper.cpp opens one, or the
    // process would abort.
    let dir = std::env::temp_dir().join(format!("tandemcut-engine-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let speech = fake(&dir, "small", Purpose::Speech);
    let vad = fake(&dir, "fake-vad", Purpose::Vad);
    let no_preset = fake(&dir, "tiny-test", Purpose::Speech);
    assert!(matches!(Engine::load(&vad, &vad), Err(Error::NotSpeech(n)) if n == "fake-vad"));
    assert!(matches!(Engine::load(&speech, &speech), Err(Error::NotVad(n)) if n == "small"));
    assert!(matches!(Engine::load(&no_preset, &vad), Err(Error::NoPreset(n)) if n == "tiny-test"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A 16 kHz mono 16-bit PCM WAV file's samples.
fn read_wav(path: &Path) -> Vec<f32> {
    let bytes = std::fs::read(path).unwrap();
    let help =
        "use a 16 kHz mono 16-bit WAV: ffmpeg -i in.mov -ar 16000 -ac 1 -c:a pcm_s16le out.wav";
    assert!(&bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE", "{help}");
    let mut at = 12;
    let mut format = None;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let len = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &bytes[at + 8..(at + 8 + len).min(bytes.len())];
        if id == b"fmt " {
            let field = |i: usize| u16::from_le_bytes([body[i], body[i + 1]]);
            let rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            format = Some((field(0), field(2), rate, field(14)));
        } else if id == b"data" {
            assert_eq!(format, Some((1, 1, SAMPLE_RATE, 16)), "{help}");
            return body
                .chunks_exact(2)
                .map(|s| f32::from(i16::from_le_bytes([s[0], s[1]])) / 32768.0)
                .collect();
        }
        at += 8 + len + len % 2;
    }
    panic!("no audio in {}: {help}", path.display());
}

/// Opt-in, with a real model: `TANDEMCUT_WHISPER_SPEECH=<16 kHz mono WAV with speech> cargo test
/// -p tandemcut-whisper --test engine -- --ignored --nocapture`. The models come from the cache
/// folder (`tandemcut models download small` and `silero-v5.1.2`) or `TANDEMCUT_WHISPER_MODELS`;
/// `TANDEMCUT_WHISPER_MODEL` picks another speech model. It prints the words to compare with the
/// spike's `whisper-spike --dtw <model> --vad-blocks` on the same file.
#[test]
#[ignore = "needs a model and a speech file; see the comment"]
fn a_real_model_transcribes_and_cancels() {
    let Some(speech_file) = std::env::var_os("TANDEMCUT_WHISPER_SPEECH").map(PathBuf::from) else {
        panic!("set TANDEMCUT_WHISPER_SPEECH to a 16 kHz mono WAV file with speech");
    };
    let dir = std::env::var_os("TANDEMCUT_WHISPER_MODELS")
        .map(PathBuf::from)
        .or_else(models::models_dir)
        .unwrap();
    let name = std::env::var("TANDEMCUT_WHISPER_MODEL").unwrap_or_else(|_| "small".into());
    let check = |name: &str| {
        let model = find(name).unwrap();
        CheckedModel::verify(model, &dir.join(model.file))
            .unwrap_or_else(|e| panic!("{name} in {}: {e}", dir.display()))
    };
    let mut engine = Engine::load(&check(&name), &check("silero-v5.1.2")).unwrap();
    let samples = read_wav(&speech_file);
    let length = samples.len() as f64 / f64::from(SAMPLE_RATE);

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let plain = engine
        .transcribe(&samples, SAMPLE_RATE, &Options::default(), move |f| {
            record.lock().unwrap().push(f);
        })
        .unwrap();
    for word in &plain.words {
        eprintln!("{:8.3}  {}", word.start, word.text);
    }
    eprintln!("language: {:?}", plain.language);
    assert!(
        !plain.words.is_empty(),
        "no words in {}",
        speech_file.display()
    );
    assert!(plain.language.is_some());
    assert!(plain.words.windows(2).all(|w| w[0].start <= w[1].start));
    assert!(
        plain
            .words
            .iter()
            .all(|w| (0.0..=length).contains(&w.start))
    );
    // The progress closure, and what it captured, is gone once the run ends.
    assert_eq!(Arc::strong_count(&seen), 1);
    let seen = seen.lock().unwrap();
    assert!(seen.windows(2).all(|f| f[0] <= f[1]), "{seen:?}");
    assert_eq!(seen.last(), Some(&1.0));

    // A cancel flag that is never set changes nothing (whisper-rs 0.16's abort callback bug).
    let flag = Arc::new(AtomicBool::new(false));
    let with_flag = Options {
        cancel: Some(Arc::clone(&flag)),
        ..Options::default()
    };
    let flagged = engine
        .transcribe(&samples, SAMPLE_RATE, &with_flag, |_| {})
        .unwrap();
    assert_eq!(flagged, plain);
    assert_eq!(Arc::strong_count(&flag), 2, "the run kept the flag alive");

    // Setting it during the run stops the run with Cancelled.
    let stop = Arc::clone(&flag);
    let stopped = engine.transcribe(&samples, SAMPLE_RATE, &with_flag, move |f| {
        if f > 0.0 {
            stop.store(true, Ordering::Relaxed);
        }
    });
    assert!(matches!(stopped, Err(Error::Cancelled)), "{stopped:?}");

    let wrong_rate = engine.transcribe(&samples, 44_100, &Options::default(), |_| {});
    assert!(matches!(wrong_rate, Err(Error::SampleRate(44_100))));
    let unknown = Options {
        language: Some("xx".into()),
        ..Options::default()
    };
    let unknown = engine.transcribe(&samples, SAMPLE_RATE, &unknown, |_| {});
    assert!(matches!(unknown, Err(Error::Language(_))));
}
