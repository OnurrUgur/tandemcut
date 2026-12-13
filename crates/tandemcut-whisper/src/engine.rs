//! Speech to text with word start times, the way the #11 spike settled it (D5,
//! `docs/spikes/whisper.md#decision`): our own VAD step finds the speech, each block of speech is
//! transcribed on its own, and a word starts at its first token's DTW time, minus the model's
//! fixed lag, plus the block's start.
//!
//! Nothing outside this module sees `whisper-rs`, so its insides can change without touching the
//! rest. Input is 16 kHz mono `f32` samples; times out are seconds from the first sample.

use std::cell::RefCell;
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use whisper_rs::{
    DtwMode, DtwModelPreset, DtwParameters, FullParams, SamplingStrategy, WhisperContext,
    WhisperContextParameters, WhisperState, WhisperVadContext, WhisperVadContextParams,
    WhisperVadParams,
};

use crate::models::Model;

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
    /// A whisper.cpp language code, or `None` to detect it.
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
    /// Loads `model` from `model_path` and the Silero VAD model from `vad_path`. On macOS
    /// whisper.cpp runs on Metal. Flash attention stays off: DTW needs it off.
    pub fn load(model: &Model, model_path: &Path, vad_path: &Path) -> Result<Engine, Error> {
        if model.purpose != crate::models::Purpose::Speech {
            return Err(Error::NotSpeech(model.name.to_owned()));
        }
        let (model_preset, lag) = timing(model)?;
        install_logging();
        let mut params = WhisperContextParameters::default();
        params.use_gpu(true);
        params.flash_attn(false);
        params.dtw_parameters(DtwParameters {
            mode: DtwMode::ModelPreset { model_preset },
            ..Default::default()
        });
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

    /// Transcribes `samples` (16 kHz mono). `progress` gets the fraction done, 0 to 1, as it
    /// rises. Words come back in time order.
    pub fn transcribe(
        &mut self,
        samples: &[f32],
        options: &Options,
        progress: impl FnMut(f64) + 'static,
    ) -> Result<Transcript, Error> {
        let segments = self
            .vad
            .segments_from_samples(WhisperVadParams::new(), samples)
            .map_err(|e| Error::Whisper(format!("running VAD: {e}")))?;
        let spans: Vec<(f64, f64)> = (0..segments.num_segments())
            .filter_map(|i| segments.get_segment(i))
            // VAD times are in centiseconds.
            .map(|s| (f64::from(s.start) / 100.0, f64::from(s.end) / 100.0))
            .collect();
        let blocks = speech_blocks(&spans, samples.len());
        let total: usize = blocks.iter().map(|b| b.len()).sum();
        let progress = Rc::new(RefCell::new(progress));
        let mut state = self
            .context
            .create_state()
            .map_err(|e| Error::Whisper(format!("creating the state: {e}")))?;
        let mut transcript = Transcript::default();
        let mut done = 0usize;
        for block in blocks {
            check(options)?;
            let params = params(options, done, block.len(), total, &progress);
            state
                .full(params, &samples[block.clone()])
                .map_err(|e| Error::Whisper(format!("transcribing: {e}")))?;
            check(options)?;
            let shift = block.start as f64 / f64::from(SAMPLE_RATE) - self.lag;
            let words: Vec<Word> = segments_pieces(&state)?
                .into_iter()
                .flat_map(|segment| words_from_pieces(segment, shift))
                .collect();
            if transcript.language.is_none() && !words.is_empty() {
                transcript.language =
                    whisper_rs::get_lang_str(state.full_lang_id_from_state()).map(str::to_owned);
            }
            transcript.words.extend(words);
            done += block.len();
        }
        (progress.borrow_mut())(1.0);
        transcript.words.sort_by(|a, b| a.start.total_cmp(&b.start));
        Ok(transcript)
    }
}

/// whisper.cpp's settings for one block: beam search, the language or `auto`, progress scaled to
/// the whole run, and the cancel flag.
fn params<'a>(
    options: &'a Options,
    done: usize,
    len: usize,
    total: usize,
    progress: &Rc<RefCell<impl FnMut(f64) + 'static>>,
) -> FullParams<'a, 'a> {
    let strategy = if options.beam > 1 {
        SamplingStrategy::BeamSearch {
            beam_size: options.beam,
            patience: -1.0,
        }
    } else {
        SamplingStrategy::Greedy { best_of: 1 }
    };
    let mut params = FullParams::new(strategy);
    params.set_n_threads(options.threads);
    params.set_language(Some(options.language.as_deref().unwrap_or("auto")));
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_special(false);
    params.set_print_timestamps(false);
    // `enable_vad` does nothing through `whisper-rs` (spike finding 1); VAD is ours.
    let progress = Rc::clone(progress);
    params.set_progress_callback_safe(move |percent: i32| {
        let block = f64::from(percent.clamp(0, 100)) / 100.0;
        (progress.borrow_mut())(fraction(done, len, total, block));
    });
    if let Some(cancel) = options.cancel.clone() {
        params.set_abort_callback_safe(move || cancel.load(Ordering::Relaxed));
    }
    params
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
    use super::fraction;

    #[test]
    fn progress_counts_every_block_by_its_length() {
        // Blocks of 100 and 300 samples: halfway through the second is 250 of 400.
        assert_eq!(fraction(0, 100, 400, 0.0), 0.0);
        assert_eq!(fraction(0, 100, 400, 1.0), 0.25);
        assert_eq!(fraction(100, 300, 400, 0.5), 0.625);
        assert_eq!(fraction(0, 0, 0, 0.3), 1.0);
    }
}
