//! Spike for issue #11: whisper.cpp word timestamps, speed and memory, through `whisper-rs`.
//!
//! whisper-spike <model.bin> <audio.wav> <out.json> [--lang auto|en|tr|...] [--vad <vad-model.bin>]
//!               [--beam N] [--threads N] [--no-gpu] [--no-flash]
//!               [--dtw base|small|medium] [--vad-blocks <vad-model.bin>]
//!
//! `--dtw` takes each word's start from its first token's DTW time (flash attention is then off,
//! as whisper.cpp requires). `--vad-blocks` runs whisper.cpp's VAD here, merges speech segments
//! less than 2 s apart into blocks padded by 0.2 s, transcribes each block on its own and adds
//! the block's start: the pipeline docs/spikes/whisper.md recommends.
//!
//! The audio must be 16 kHz mono WAV (`ffmpeg -i in -ar 16000 -ac 1 -c:a pcm_s16le out.wav`).
//! The JSON holds one entry per word (start and end in seconds), the time to load the model and
//! to transcribe, the real-time factor and the process's peak physical footprint.

use std::time::Instant;

use anyhow::{Context, bail};
use serde_json::json;
use whisper_rs::{
    DtwMode, DtwModelPreset, DtwParameters, FullParams, SamplingStrategy, WhisperContext,
    WhisperContextParameters, WhisperState, WhisperVadContext, WhisperVadContextParams,
    WhisperVadParams,
};

struct Args {
    model: String,
    audio: String,
    out: String,
    lang: String,
    vad: Option<String>,
    beam: i32,
    threads: i32,
    gpu: bool,
    flash: bool,
    dtw: Option<String>,
    vad_blocks: Option<String>,
}

fn args() -> anyhow::Result<Args> {
    let mut it = std::env::args().skip(1);
    let usage = "whisper-spike <model.bin> <audio.wav> <out.json> [--lang L] [--vad M] [--beam N] [--threads N] [--no-gpu] [--no-flash] [--dtw M] [--vad-blocks M]";
    let (Some(model), Some(audio), Some(out)) = (it.next(), it.next(), it.next()) else {
        bail!("usage: {usage}");
    };
    let mut a = Args {
        model,
        audio,
        out,
        lang: "auto".into(),
        vad: None,
        beam: 5,
        threads: 4,
        gpu: true,
        flash: true,
        dtw: None,
        vad_blocks: None,
    };
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--lang" => a.lang = it.next().context("--lang needs a value")?,
            "--vad" => a.vad = Some(it.next().context("--vad needs a model path")?),
            "--beam" => a.beam = it.next().context("--beam needs a number")?.parse()?,
            "--threads" => a.threads = it.next().context("--threads needs a number")?.parse()?,
            "--no-gpu" => a.gpu = false,
            "--no-flash" => a.flash = false,
            "--dtw" => a.dtw = Some(it.next().context("--dtw needs base, small or medium")?),
            "--vad-blocks" => {
                a.vad_blocks = Some(it.next().context("--vad-blocks needs a VAD model path")?)
            }
            other => bail!("unknown argument {other}\nusage: {usage}"),
        }
    }
    Ok(a)
}

/// Current and lifetime-peak physical footprint of this process, in bytes.
fn footprint() -> (u64, u64) {
    // SAFETY: proc_pid_rusage fills a rusage_info_v4 for our own pid.
    let mut r: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V4,
            (&mut r as *mut libc::rusage_info_v4).cast(),
        )
    };
    if ok == 0 {
        (r.ri_phys_footprint, r.ri_lifetime_max_phys_footprint)
    } else {
        (0, 0)
    }
}

fn cpu_seconds() -> f64 {
    // SAFETY: getrusage fills the struct for this process.
    let mut r: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut r) };
    let t = |tv: libc::timeval| tv.tv_sec as f64 + tv.tv_usec as f64 / 1e6;
    t(r.ru_utime) + t(r.ru_stime)
}

fn read_wav(path: &str) -> anyhow::Result<Vec<f32>> {
    let mut reader = hound::WavReader::open(path).with_context(|| format!("opening {path}"))?;
    let spec = reader.spec();
    if spec.sample_rate != 16_000 || spec.channels != 1 {
        bail!(
            "{path} is {} Hz, {} channel(s); convert it: ffmpeg -i in -ar 16000 -ac 1 -c:a pcm_s16le out.wav",
            spec.sample_rate,
            spec.channels
        );
    }
    match spec.sample_format {
        hound::SampleFormat::Int => {
            let scale = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| Ok(s? as f32 / scale))
                .collect()
        }
        hound::SampleFormat::Float => reader.samples::<f32>().map(|s| Ok(s?)).collect(),
    }
}

/// Runs whisper.cpp's VAD and returns blocks of speech as sample ranges: segments less than
/// 2 s apart are merged, and each block is padded by 0.2 s on both sides.
fn speech_blocks(vad_model: &str, samples: &[f32]) -> anyhow::Result<Vec<(usize, usize)>> {
    const RATE: f32 = 16_000.0;
    let mut vad = WhisperVadContext::new(vad_model, WhisperVadContextParams::new())
        .map_err(|e| anyhow::anyhow!("loading the VAD model: {e:?}"))?;
    let segments = vad
        .segments_from_samples(WhisperVadParams::new(), samples)
        .map_err(|e| anyhow::anyhow!("running VAD: {e:?}"))?;
    let mut spans: Vec<(f32, f32)> = Vec::new();
    for i in 0..segments.num_segments() {
        let Some(seg) = segments.get_segment(i) else {
            continue;
        };
        // VAD times are in centiseconds.
        let (start, end) = (seg.start / 100.0, seg.end / 100.0);
        match spans.last_mut() {
            Some(last) if start - last.1 < 2.0 => last.1 = end,
            _ => spans.push((start, end)),
        }
    }
    let n = samples.len();
    Ok(spans
        .into_iter()
        .map(|(s, e)| {
            let from = (((s - 0.2) * RATE).max(0.0) as usize).min(n);
            let to = (((e + 0.2) * RATE) as usize).min(n);
            (from, to)
        })
        .filter(|(from, to)| to > from)
        .collect())
}

/// Appends the words of the last `full` run. With DTW, a word starts at its first token's DTW
/// time; otherwise each segment is one word (`max_len` 1, split on word).
fn collect(
    state: &WhisperState,
    dtw: bool,
    offset: f64,
    words: &mut Vec<serde_json::Value>,
    text: &mut String,
) -> anyhow::Result<()> {
    for seg in state.as_iter() {
        let segment_text = seg.to_str_lossy()?.to_string();
        text.push_str(&segment_text);
        if !dtw {
            let w = segment_text.trim();
            if !w.is_empty() {
                // whisper.cpp timestamps are in units of 10 ms.
                words.push(json!({
                    "word": w,
                    "start": seg.start_timestamp() as f64 / 100.0 + offset,
                    "end": seg.end_timestamp() as f64 / 100.0 + offset,
                }));
            }
            continue;
        }
        let mut current: Option<(String, f64)> = None;
        for i in 0..seg.n_tokens() {
            let Some(token) = seg.get_token(i) else {
                continue;
            };
            let piece = token.to_str_lossy()?.to_string();
            let t_dtw = token.token_data().t_dtw;
            if piece.starts_with("[_") || piece.starts_with("<|") || t_dtw < 0 {
                continue;
            }
            let start = t_dtw as f64 / 100.0 + offset;
            if piece.starts_with(' ') || current.is_none() {
                if let Some((w, s)) = current.take() {
                    words.push(json!({"word": w.trim(), "start": s}));
                }
                current = Some((piece, start));
            } else if let Some((w, _)) = current.as_mut() {
                w.push_str(&piece);
            }
        }
        if let Some((w, s)) = current
            && !w.trim().is_empty()
        {
            words.push(json!({"word": w.trim(), "start": s}));
        }
    }
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let a = args()?;
    whisper_rs::install_logging_hooks();
    let samples = read_wav(&a.audio)?;
    let duration = samples.len() as f64 / 16_000.0;

    let t0 = Instant::now();
    let mut cparams = WhisperContextParameters::default();
    cparams.use_gpu(a.gpu);
    // whisper-cli turns flash attention on by default; do the same so the engines compare.
    // DTW needs it off: whisper.cpp only logs a warning and drops DTW otherwise.
    cparams.flash_attn(a.flash && a.dtw.is_none());
    if let Some(m) = &a.dtw {
        let model_preset = match m.as_str() {
            "base" => DtwModelPreset::Base,
            "small" => DtwModelPreset::Small,
            "medium" => DtwModelPreset::Medium,
            other => bail!("no DTW preset for {other}"),
        };
        cparams.dtw_parameters(DtwParameters {
            mode: DtwMode::ModelPreset { model_preset },
            ..Default::default()
        });
    }
    let ctx = WhisperContext::new_with_params(&a.model, cparams).context("loading the model")?;
    let mut state = ctx.create_state().context("creating the state")?;
    let load_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let make_params = || {
        let strategy = if a.beam > 1 {
            SamplingStrategy::BeamSearch {
                beam_size: a.beam,
                patience: -1.0,
            }
        } else {
            SamplingStrategy::Greedy { best_of: 1 }
        };
        let mut params = FullParams::new(strategy);
        params.set_n_threads(a.threads);
        params.set_language(Some(&a.lang));
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_special(false);
        params.set_print_timestamps(false);
        if a.dtw.is_none() {
            params.set_token_timestamps(true);
            params.set_split_on_word(true);
            params.set_max_len(1);
        }
        if let Some(vad) = &a.vad {
            // whisper-rs refuses `enable_vad` before a model path is set. Note that this has no
            // effect: whisper.cpp applies VAD only in `whisper_full`, and `WhisperState::full`
            // calls `whisper_full_with_state` (see docs/spikes/whisper.md, finding 1).
            params.set_vad_model_path(Some(vad));
            params.enable_vad(true);
        }
        params
    };

    let (cpu0, t1) = (cpu_seconds(), Instant::now());
    // Blocks of speech as (first sample, end sample); without --vad-blocks, the whole file.
    let blocks = match &a.vad_blocks {
        Some(vad) => speech_blocks(vad, &samples)?,
        None => vec![(0, samples.len())],
    };
    let mut words = Vec::new();
    let mut text = String::new();
    for &(from, to) in &blocks {
        state
            .full(make_params(), &samples[from..to])
            .context("transcribing")?;
        let offset = from as f64 / 16_000.0;
        collect(&state, a.dtw.is_some(), offset, &mut words, &mut text)?;
    }
    let transcribe_s = t1.elapsed().as_secs_f64();
    let cpu = cpu_seconds() - cpu0;
    let lang = whisper_rs::get_lang_str(state.full_lang_id_from_state()).unwrap_or("?");
    let (_, peak) = footprint();

    let out = json!({
        "engine": "whisper-rs 0.16.0 (whisper.cpp 1.8.3)",
        "model": a.model,
        "audio": a.audio,
        "audio_seconds": duration,
        "language_asked": a.lang,
        "language": lang,
        "vad": a.vad.is_some(),
        "vad_blocks": blocks.len(),
        "dtw": a.dtw,
        "beam": a.beam,
        "threads": a.threads,
        "gpu": a.gpu,
        "flash_attn": a.flash,
        "load_ms": load_ms,
        "transcribe_s": transcribe_s,
        "real_time_factor": transcribe_s / duration,
        "cpu_percent_of_one_core": cpu / transcribe_s * 100.0,
        "peak_footprint_mb": peak as f64 / 1_048_576.0,
        "words": words,
        "text": text.trim(),
    });
    std::fs::write(&a.out, serde_json::to_string_pretty(&out)?)?;
    println!(
        "{} {:.1}s audio: {:.2}s ({:.3}x real time), peak {:.0} MB, {} words, language {}",
        a.model.rsplit('/').next().unwrap_or(&a.model),
        duration,
        transcribe_s,
        transcribe_s / duration,
        peak as f64 / 1_048_576.0,
        words.len(),
        lang
    );
    Ok(())
}
