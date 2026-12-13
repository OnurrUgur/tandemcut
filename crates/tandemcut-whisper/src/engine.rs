//! Speech to text with word start times, the way the #11 spike settled it (D5,
//! `docs/spikes/whisper.md#decision`): our own VAD step finds the speech, each block of speech is
//! transcribed on its own, and a word starts at its first token's DTW time, minus the model's
//! fixed lag, plus the block's start.
//!
//! Nothing outside this module sees `whisper-rs`, so its insides can change without touching the
//! rest. Input is 16 kHz mono `f32` samples; times out are seconds from the first sample.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use whisper_rs::{
    DtwMode, DtwModelPreset, DtwParameters, FullParams, SamplingStrategy, WhisperContext,
    WhisperContextParameters, WhisperState, WhisperVadContext, WhisperVadContextParams,
    WhisperVadParams,
};

use crate::models::{CheckedModel, Model, Purpose};

/// The sample rate whisper.cpp takes.
pub const SAMPLE_RATE: u32 = 16_000;

/// VAD segments closer than this are one block, so a short breath doesn't split a sentence.
const MERGE_GAP: f64 = 2.0;
/// Each block is widened by this much on both sides, so the first and last word aren't clipped.
const PAD: f64 = 0.2;

/// One recognized word. whisper.cpp's DTW gives a start time only, so `end` is `None`: caption
/// grouping estimates it, which keeps the pauses between words that it breaks captions at.
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    /// Seconds from the first sample.
    pub start: f64,
    pub end: Option<f64>,
}

/// What one run found.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Transcript {
    /// The language whisper.cpp used, as its code (`en`, `tr`), from the first block with speech;
    /// `None` when nothing was said.
    pub language: Option<String>,
    pub words: Vec<Word>,
}

/// How to transcribe.
#[derive(Debug, Clone)]
pub struct Options {
    /// A whisper.cpp language code (`en`, `tr`), or `None` (or `auto`) to detect it. An unknown
    /// code is refused with [`Error::Language`].
    pub language: Option<String>,
    pub threads: i32,
    /// Beam search width; the spike used 5.
    pub beam: i32,
    /// Set to stop a run; it then ends with [`Error::Cancelled`].
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            language: None,
            threads: 4,
            beam: 5,
            cancel: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0} has no DTW timing preset; use base, small or medium")]
    NoPreset(String),
    #[error("{0} is a VAD model, not a speech model")]
    NotSpeech(String),
    #[error("{0} is a speech model, not a VAD model")]
    NotVad(String),
    #[error("whisper.cpp takes {SAMPLE_RATE} Hz samples, not {0} Hz; resample first")]
    SampleRate(u32),
    #[error("{0:?} is not a language whisper.cpp knows; use a code like en or tr, or auto")]
    Language(String),
    #[error("loading {what} from {path}: {message}")]
    Load {
        what: &'static str,
        path: String,
        message: String,
    },
    #[error("{0}")]
    Whisper(String),
    #[error("transcription was stopped")]
    Cancelled,
}

/// The DTW preset and the fixed lag the spike measured for each speech model, in seconds. The
/// lags are starting values until the maintainer's real recordings refine them (#11).
fn timing(model: &Model) -> Result<(DtwModelPreset, f64), Error> {
    match model.name {
        "base" => Ok((DtwModelPreset::Base, 0.155)),
        "small" => Ok((DtwModelPreset::Small, 0.145)),
        "medium" => Ok((DtwModelPreset::Medium, 0.270)),
        other => Err(Error::NoPreset(other.to_owned())),
    }
}

/// The lag taken off every word start for `model`, in seconds.
pub fn lag(model: &Model) -> Option<f64> {
    timing(model).ok().map(|(_, lag)| lag)
}

/// A loaded speech model and VAD model.
pub struct Engine {
    context: WhisperContext,
    vad: WhisperVadContext,
    lag: f64,
}

impl Engine {
    /// Loads a speech model and the Silero VAD model. Both must be checked files: whisper.cpp
    /// aborts the process, rather than failing, on some truncated or mismatched ones. On macOS
    /// whisper.cpp runs on Metal.
    pub fn load(speech: &CheckedModel, vad: &CheckedModel) -> Result<Engine, Error> {
        let model = speech.model();
        if model.purpose != Purpose::Speech {
            return Err(Error::NotSpeech(model.name.to_owned()));
        }
        if vad.model().purpose != Purpose::Vad {
            return Err(Error::NotVad(vad.model().name.to_owned()));
        }
        let (model_preset, lag) = timing(model)?;
        let (model_path, vad_path) = (speech.path(), vad.path());
        install_logging();
        let params = context_params(model_preset);
        let context =
            WhisperContext::new_with_params(model_path, params).map_err(|e| Error::Load {
                what: "the speech model",
                path: model_path.display().to_string(),
                message: e.to_string(),
            })?;
        let vad =
            WhisperVadContext::new(&vad_path.to_string_lossy(), WhisperVadContextParams::new())
                .map_err(|e| Error::Load {
                    what: "the VAD model",
                    path: vad_path.display().to_string(),
                    message: e.to_string(),
                })?;
        Ok(Engine { context, vad, lag })
    }

    /// Transcribes `samples`, mono at `sample_rate`, which must be [`SAMPLE_RATE`]. `progress`
    /// gets the fraction done, 0 to 1, as it rises. Words come back in time order.
    ///
    /// whisper-rs never frees the callbacks set on its parameters, so each run leaves one small
    /// allocation behind. The callbacks hold only weak references, so `progress`, and whatever
    /// it captured, is dropped when this returns, and the cancel flag isn't kept alive.
    pub fn transcribe<P: FnMut(f64) + 'static>(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        options: &Options,
        progress: P,
    ) -> Result<Transcript, Error> {
        if sample_rate != SAMPLE_RATE {
            return Err(Error::SampleRate(sample_rate));
        }
        let language = language_param(options)?;
        let segments = self
            .vad
            .segments_from_samples(WhisperVadParams::new(), samples)
            .map_err(|e| Error::Whisper(format!("running VAD: {e}")))?;
        let spans: Vec<(f64, f64)> = (0..segments.num_segments())
            .filter_map(|i| segments.get_segment(i))
            .map(|s| vad_seconds(s.start, s.end))
            .collect();
        let blocks = speech_blocks(&spans, samples.len());
        let total: usize = blocks.iter().map(|b| b.len()).sum();
        let run = Rc::new(RefCell::new(Run {
            progress,
            done: 0,
            len: 0,
            total,
        }));
        // Built once for the whole run, so its callbacks leak once (see above).
        let params = params(options, language, Rc::downgrade(&run));
        let mut state = self
            .context
            .create_state()
            .map_err(|e| Error::Whisper(format!("creating the state: {e}")))?;
        let mut transcript = Transcript::default();
        for block in blocks {
            check(options)?;
            run.borrow_mut().len = block.len();
            state
                .full(params.clone(), &samples[block.clone()])
                .map_err(|e| match check(options) {
                    // whisper.cpp reports an abort as a plain error code.
                    Err(cancelled) => cancelled,
                    Ok(()) => Error::Whisper(format!("transcribing: {e}")),
                })?;
            check(options)?;
            let shift = block_shift(block.start, self.lag);
            let words: Vec<Word> = segments_pieces(&state)?
                .into_iter()
                .flat_map(|segment| words_from_pieces(segment, shift))
                .collect();
            if transcript.language.is_none() && !words.is_empty() {
                transcript.language =
                    whisper_rs::get_lang_str(state.full_lang_id_from_state()).map(str::to_owned);
            }
            transcript.words.extend(words);
            run.borrow_mut().done += block.len();
        }
        (run.borrow_mut().progress)(1.0);
        transcript.words.sort_by(|a, b| a.start.total_cmp(&b.start));
        Ok(transcript)
    }
}

/// What the progress callback needs: the caller's closure and where the run is.
struct Run<P> {
    progress: P,
    /// Samples in the blocks already done.
    done: usize,
    /// Samples in the block running now.
    len: usize,
    total: usize,
}

/// The context settings the spike decided: GPU (Metal) on, flash attention off because DTW
/// needs it off, and DTW with the model's preset.
fn context_params(model_preset: DtwModelPreset) -> WhisperContextParameters<'static> {
    let mut params = WhisperContextParameters::default();
    params.use_gpu(true);
    params.flash_attn(false);
    params.dtw_parameters(DtwParameters {
        mode: DtwMode::ModelPreset { model_preset },
        ..Default::default()
    });
    params
}

/// Whether whisper.cpp knows `code` (`en`, `tr`, ...), so a caller can refuse an unknown one
/// before loading a model. Needs no model. Looked up in whisper.cpp's list rather than with
/// its lookup, which prints a line for an unknown code.
pub fn known_language(code: &str) -> bool {
    (0..=whisper_rs::get_lang_max_id()).any(|id| whisper_rs::get_lang_str(id) == Some(code))
}

/// The language to give whisper.cpp: the code asked for, or `auto`. An unknown code is refused,
/// since whisper.cpp would quietly detect one instead.
fn language_param(options: &Options) -> Result<&str, Error> {
    match options.language.as_deref() {
        None | Some("auto" | "") => Ok("auto"),
        Some(code) if known_language(code) => Ok(code),
        Some(code) => Err(Error::Language(code.to_owned())),
    }
}

/// A VAD segment's start and end, which whisper.cpp gives in centiseconds, in seconds.
fn vad_seconds(start: f32, end: f32) -> (f64, f64) {
    (f64::from(start) / 100.0, f64::from(end) / 100.0)
}

/// What to add to a word's DTW time in a block starting at sample `block_start`: the block's
/// start, minus the model's lag (DTW times come late by about that much).
fn block_shift(block_start: usize, lag: f64) -> f64 {
    block_start as f64 / f64::from(SAMPLE_RATE) - lag
}

/// whisper.cpp's settings for every block: beam search, the language, progress scaled to the
/// whole run, and the cancel flag.
fn params<'a, P: FnMut(f64) + 'static>(
    options: &Options,
    language: &'a str,
    run: Weak<RefCell<Run<P>>>,
) -> FullParams<'a, 'a> {
    let mut params = FullParams::new(strategy(options));
    params.set_n_threads(options.threads);
    params.set_language(Some(language));
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_special(false);
    params.set_print_timestamps(false);
    // `enable_vad` does nothing through `whisper-rs` (spike finding 1); VAD is ours.
    params.set_progress_callback_safe(move |percent: i32| {
        if let Some(run) = run.upgrade() {
            let mut run = run.borrow_mut();
            let block = f64::from(percent.clamp(0, 100)) / 100.0;
            let done = fraction(run.done, run.len, run.total, block);
            (run.progress)(done);
        }
    });
    if let Some(cancel) = &options.cancel {
        let cancel = Arc::downgrade(cancel);
        // Boxed on purpose: whisper-rs 0.16's `set_abort_callback_safe` registers its trampoline
        // for the closure's own type but stores it as `Box<dyn FnMut() -> bool>`, so with a bare
        // closure whisper.cpp calls through the wrong type and every run fails (code -6). With
        // the closure already a `Box<dyn ..>`, the two types are the same and the call is sound.
        let abort: Box<dyn FnMut() -> bool> =
            Box::new(move || cancel.upgrade().is_some_and(|c| c.load(Ordering::Relaxed)));
        params.set_abort_callback_safe(abort);
    }
    params
}

/// Beam search of `options.beam` (5 by default, as the spike), or greedy for a width of 1.
fn strategy(options: &Options) -> SamplingStrategy {
    if options.beam > 1 {
        SamplingStrategy::BeamSearch {
            beam_size: options.beam,
            patience: -1.0,
        }
    } else {
        SamplingStrategy::Greedy { best_of: 1 }
    }
}

fn check(options: &Options) -> Result<(), Error> {
    match &options.cancel {
        Some(cancel) if cancel.load(Ordering::Relaxed) => Err(Error::Cancelled),
        _ => Ok(()),
    }
}

/// The share of all speech done once `block` (0 to 1) of a block of `len` samples is, after
/// `done` samples of earlier blocks, out of `total`.
fn fraction(done: usize, len: usize, total: usize, block: f64) -> f64 {
    if total == 0 {
        return 1.0;
    }
    ((done as f64 + block * len as f64) / total as f64).clamp(0.0, 1.0)
}

/// The tokens of the last run, one list per segment, as text and DTW time in centiseconds. A word
/// never spans two segments.
fn segments_pieces(state: &WhisperState) -> Result<Vec<Vec<(String, i64)>>, Error> {
    let mut segments = Vec::new();
    for segment in state.as_iter() {
        let mut pieces = Vec::new();
        for i in 0..segment.n_tokens() {
            let Some(token) = segment.get_token(i) else {
                continue;
            };
            let text = token
                .to_str_lossy()
                .map_err(|e| Error::Whisper(format!("reading a token: {e}")))?;
            pieces.push((text.into_owned(), token.token_data().t_dtw));
        }
        segments.push(pieces);
    }
    Ok(segments)
}

/// Turns VAD spans (seconds) into blocks of sample indexes: spans less than 2 s apart are
/// merged, each block is padded by 0.2 s on both sides and kept within `samples`. Spans must be
/// in time order, as VAD gives them.
pub fn speech_blocks(spans: &[(f64, f64)], samples: usize) -> Vec<Range<usize>> {
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for &(start, end) in spans {
        match merged.last_mut() {
            Some(last) if start - last.1 < MERGE_GAP => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    let rate = f64::from(SAMPLE_RATE);
    let mut blocks = Vec::new();
    for (start, end) in merged {
        let from = (((start - PAD) * rate).max(0.0) as usize).min(samples);
        let to = (((end + PAD) * rate).max(0.0) as usize).min(samples);
        // Unmerged spans are at least 2 s apart, so padded blocks never overlap.
        if to > from {
            blocks.push(from..to);
        }
    }
    blocks
}

/// Joins the tokens of one segment into words. A token that starts with a space starts a word; the others join the
/// word before. Special tokens (`[_BEG_]`, `<|en|>`) and tokens without a DTW time are skipped. A
/// word starts at its first token's DTW time (centiseconds) plus `shift` seconds, never before 0.
pub fn words_from_pieces(pieces: impl IntoIterator<Item = (String, i64)>, shift: f64) -> Vec<Word> {
    fn finish(current: Option<(String, f64)>, words: &mut Vec<Word>) {
        if let Some((text, start)) = current {
            let text = text.trim();
            if !text.is_empty() {
                words.push(Word {
                    text: text.to_owned(),
                    start,
                    end: None,
                });
            }
        }
    }
    let mut words: Vec<Word> = Vec::new();
    let mut current: Option<(String, f64)> = None;
    for (piece, t_dtw) in pieces {
        if piece.starts_with("[_") || piece.starts_with("<|") || t_dtw < 0 {
            continue;
        }
        let start = (t_dtw as f64 / 100.0 + shift).max(0.0);
        match current.as_mut() {
            Some((text, _)) if !piece.starts_with(' ') => text.push_str(&piece),
            _ => {
                finish(current.take(), &mut words);
                current = Some((piece, start));
            }
        }
    }
    finish(current, &mut words);
    words
}

/// Sends whisper.cpp's and GGML's log lines to `tracing` (spike decision 5), once.
fn install_logging() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(whisper_rs::install_logging_hooks);
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Weak;

    use super::{
        Options, Run, SamplingStrategy, block_shift, context_params, fraction, language_param,
        params, strategy, vad_seconds,
    };
    use whisper_rs::{DtwMode, DtwModelPreset};

    #[test]
    fn the_settings_are_the_spikes() {
        let options = Options::default();
        assert_eq!((options.threads, options.beam), (4, 5));
        assert!(matches!(
            strategy(&options),
            SamplingStrategy::BeamSearch { beam_size: 5, .. }
        ));
        // whisper-rs has no getters for FullParams; its Debug output shows whisper.cpp's struct.
        let threads = |options: &Options| {
            let run = Weak::<RefCell<Run<fn(f64)>>>::new();
            let shown = format!("{:?}", params(options, "en", run));
            shown.contains(&format!("n_threads: {},", options.threads))
        };
        assert!(threads(&options));
        assert!(threads(&Options {
            threads: 2,
            ..Options::default()
        }));
        let params = context_params(DtwModelPreset::Small);
        assert!(!params.flash_attn, "DTW needs flash attention off");
        assert!(params.use_gpu);
        assert!(matches!(
            params.dtw_parameters.mode,
            DtwMode::ModelPreset {
                model_preset: DtwModelPreset::Small
            }
        ));
    }

    #[test]
    fn a_language_is_a_known_code_or_auto() {
        let with = |language: Option<&str>| Options {
            language: language.map(str::to_owned),
            ..Options::default()
        };
        assert_eq!(language_param(&with(None)).unwrap(), "auto");
        assert_eq!(language_param(&with(Some("auto"))).unwrap(), "auto");
        assert_eq!(language_param(&with(Some("tr"))).unwrap(), "tr");
        assert!(language_param(&with(Some("xx"))).is_err());
    }

    #[test]
    fn vad_centiseconds_and_the_lag_become_seconds() {
        assert_eq!(vad_seconds(150.0, 275.0), (1.5, 2.75));
        // A block 2 s in, with small's 145 ms lag: DTW time 0 is 1.855 s.
        assert!((block_shift(32_000, 0.145) - 1.855).abs() < 1e-9);
        assert_eq!(block_shift(0, 0.0), 0.0);
    }

    #[test]
    fn progress_counts_every_block_by_its_length() {
        // Blocks of 100 and 300 samples: halfway through the second is 250 of 400.
        assert_eq!(fraction(0, 100, 400, 0.0), 0.0);
        assert_eq!(fraction(0, 100, 400, 1.0), 0.25);
        assert_eq!(fraction(100, 300, 400, 0.5), 0.625);
        assert_eq!(fraction(0, 0, 0, 0.3), 1.0);
    }
}
