//! Spike for issue #11: whisper.cpp word timestamps, speed and memory, through `whisper-rs`.
//!
//! whisper-spike <model.bin> <audio.wav> <out.json> [--lang auto|en|tr|...] [--vad <vad-model.bin>]
//!               [--beam N] [--threads N] [--no-gpu] [--no-flash]
//!
//! The audio must be 16 kHz mono WAV (`ffmpeg -i in -ar 16000 -ac 1 -c:a pcm_s16le out.wav`).
//! The JSON holds one entry per word (start and end in seconds), the time to load the model and
//! to transcribe, the real-time factor and the process's peak physical footprint.

use std::time::Instant;

use anyhow::{Context, bail};
use serde_json::json;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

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
}

fn args() -> anyhow::Result<Args> {
    let mut it = std::env::args().skip(1);
    let usage = "whisper-spike <model.bin> <audio.wav> <out.json> [--lang L] [--vad M] [--beam N] [--threads N] [--no-gpu] [--no-flash]";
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
    };
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--lang" => a.lang = it.next().context("--lang needs a value")?,
            "--vad" => a.vad = Some(it.next().context("--vad needs a model path")?),
            "--beam" => a.beam = it.next().context("--beam needs a number")?.parse()?,
            "--threads" => a.threads = it.next().context("--threads needs a number")?.parse()?,
            "--no-gpu" => a.gpu = false,
            "--no-flash" => a.flash = false,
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

fn main() -> anyhow::Result<()> {
    let a = args()?;
    whisper_rs::install_logging_hooks();
    let samples = read_wav(&a.audio)?;
    let duration = samples.len() as f64 / 16_000.0;

    let t0 = Instant::now();
    let mut cparams = WhisperContextParameters::default();
    cparams.use_gpu(a.gpu);
    // whisper-cli turns flash attention on by default; do the same so the engines compare.
    cparams.flash_attn(a.flash);
    let ctx = WhisperContext::new_with_params(&a.model, cparams).context("loading the model")?;
    let mut state = ctx.create_state().context("creating the state")?;
    let load_ms = t0.elapsed().as_secs_f64() * 1000.0;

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
    params.set_token_timestamps(true);
    params.set_split_on_word(true);
    params.set_max_len(1);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_special(false);
    params.set_print_timestamps(false);
    if let Some(vad) = &a.vad {
        // whisper-rs refuses `enable_vad` before a model path is set. Note that this has no effect:
        // whisper.cpp applies VAD only in `whisper_full`, and `WhisperState::full` calls
        // `whisper_full_with_state` (see docs/spikes/whisper.md, finding 1).
        params.set_vad_model_path(Some(vad));
        params.enable_vad(true);
    }

    let (cpu0, t1) = (cpu_seconds(), Instant::now());
    state.full(params, &samples).context("transcribing")?;
    let transcribe_s = t1.elapsed().as_secs_f64();
    let cpu = cpu_seconds() - cpu0;

    let mut words = Vec::new();
    let mut text = String::new();
    for seg in state.as_iter() {
        let w = seg.to_str_lossy()?.to_string();
        text.push_str(&w);
        let w = w.trim();
        if w.is_empty() {
            continue;
        }
        // whisper.cpp timestamps are in units of 10 ms.
        words.push(json!({
            "word": w,
            "start": seg.start_timestamp() as f64 / 100.0,
            "end": seg.end_timestamp() as f64 / 100.0,
        }));
    }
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
