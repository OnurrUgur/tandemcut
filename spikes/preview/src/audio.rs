//! Audio: decode with FFmpeg, play with cpal. The audio clock is the master clock.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ffmpeg_next as ffmpeg;

/// What the speakers play at a given moment, in media seconds.
#[derive(Default)]
pub struct Clock {
    /// When the last callback ran, the media time of its first sample, and the output latency.
    state: Mutex<Option<(Instant, f64, f64)>>,
}

impl Clock {
    pub fn now(&self) -> Option<f64> {
        let (at, media, latency) = (*self.state.lock().unwrap())?;
        Some(media + at.elapsed().as_secs_f64() - latency)
    }
}

pub struct Audio {
    pub clock: Arc<Clock>,
    pub rate: u32,
    pub channels: u16,
    /// Media seconds where a beep starts, found in the decoded samples.
    pub beeps: Arc<Mutex<Vec<f64>>>,
    pub underruns: Arc<AtomicU64>,
    pub latency: Arc<Mutex<f64>>,
    queue: Arc<Mutex<VecDeque<f32>>>,
    playing: Arc<AtomicBool>,
    stream: cpal::Stream,
}

impl Audio {
    pub fn start(path: PathBuf) -> Result<Self> {
        let host = cpal::default_host();
        let device = host.default_output_device().context("no audio output")?;
        let config = device.default_output_config()?;
        let rate = config.sample_rate();
        let channels = config.channels();
        let queue = Arc::new(Mutex::new(VecDeque::<f32>::new()));
        let clock = Arc::new(Clock::default());
        let playing = Arc::new(AtomicBool::new(false));
        let underruns = Arc::new(AtomicU64::new(0));
        let latency = Arc::new(Mutex::new(0.0));
        let beeps = Arc::new(Mutex::new(Vec::new()));

        {
            let (queue, beeps) = (queue.clone(), beeps.clone());
            std::thread::Builder::new()
                .name("audio-decode".into())
                .spawn(move || {
                    if let Err(e) = decode(&path, rate, channels, &queue, &beeps) {
                        eprintln!("audio: {e:#}");
                    }
                })?;
        }

        let stream = {
            let (queue, clock, playing, underruns, latency) = (
                queue.clone(),
                clock.clone(),
                playing.clone(),
                underruns.clone(),
                latency.clone(),
            );
            let mut consumed: u64 = 0; // media samples per channel played so far
            let ch = usize::from(channels);
            device.build_output_stream(
                config.config(),
                move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                    let now = Instant::now();
                    if !playing.load(Ordering::Relaxed) {
                        data.fill(0.0);
                        return;
                    }
                    let ts = info.timestamp();
                    let lat = ts.playback.duration_since(ts.callback).as_secs_f64();
                    let start = consumed;
                    let mut q = queue.lock().unwrap();
                    let frames = data.len() / ch;
                    let have = q.len() / ch;
                    let take = frames.min(have);
                    for (i, s) in data.iter_mut().enumerate() {
                        *s = if i < take * ch {
                            q.pop_front().unwrap_or(0.0)
                        } else {
                            0.0
                        };
                    }
                    drop(q);
                    if take < frames {
                        underruns.fetch_add(1, Ordering::Relaxed);
                    }
                    consumed += take as u64;
                    *clock.state.lock().unwrap() = Some((now, start as f64 / f64::from(rate), lat));
                    *latency.lock().unwrap() = lat;
                },
                |e| eprintln!("cpal: {e}"),
                None,
            )?
        };
        stream.play()?;
        Ok(Self {
            clock,
            rate,
            channels,
            beeps,
            underruns,
            latency,
            queue,
            playing,
            stream,
        })
    }

    /// Seconds of audio decoded and waiting.
    pub fn buffered(&self) -> f64 {
        self.queue.lock().unwrap().len() as f64 / f64::from(self.channels) / f64::from(self.rate)
    }

    pub fn play(&self) {
        self.playing.store(true, Ordering::Relaxed);
    }

    pub fn stop(&self) {
        self.playing.store(false, Ordering::Relaxed);
        let _ = self.stream.pause();
    }
}

fn decode(
    path: &std::path::Path,
    rate: u32,
    channels: u16,
    queue: &Mutex<VecDeque<f32>>,
    beeps: &Mutex<Vec<f64>>,
) -> Result<()> {
    let mut input = ffmpeg::format::input(path)?;
    let stream = input
        .streams()
        .best(ffmpeg::media::Type::Audio)
        .context("no audio stream")?;
    let index = stream.index();
    let ctx = ffmpeg::codec::context::Context::from_parameters(stream.parameters())?;
    let mut decoder = ctx.decoder().audio()?;
    let mut resampler = ffmpeg::software::resampling::Context::get(
        decoder.format(),
        decoder.channel_layout(),
        decoder.rate(),
        ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed),
        ffmpeg::ChannelLayout::default(i32::from(channels)),
        rate,
    )?;
    let src_rate = f64::from(decoder.rate());
    let mut frame = ffmpeg::frame::Audio::empty();
    let mut out = ffmpeg::frame::Audio::empty();
    let mut decoded: u64 = 0; // source samples so far
    let mut quiet: u64 = u64::MAX / 2; // samples since the last loud one
    let max = (f64::from(rate) * f64::from(channels) * 0.5) as usize;
    loop {
        // A fresh packet each time: `av_read_frame` does not release what a reused packet holds,
        // so reusing one leaks every packet read (the video ones too).
        let mut packet = ffmpeg::Packet::empty();
        match packet.read(&mut input) {
            Ok(()) if packet.stream() == index => decoder.send_packet(&packet)?,
            Ok(()) => continue,
            Err(ffmpeg::Error::Eof) => return Ok(()),
            Err(e) => return Err(e.into()),
        }
        while decoder.receive_frame(&mut frame).is_ok() {
            // Beep onsets, from the first channel of the source samples.
            let first: &[f32] = if frame.is_planar() {
                frame.plane::<f32>(0)
            } else {
                &[]
            };
            for (i, s) in first.iter().enumerate() {
                if s.abs() > 0.1 {
                    if quiet > 4800 {
                        beeps
                            .lock()
                            .unwrap()
                            .push((decoded + i as u64) as f64 / src_rate);
                    }
                    quiet = 0;
                } else {
                    quiet += 1;
                }
            }
            decoded += frame.samples() as u64;
            resampler.run(&frame, &mut out)?;
            let n = out.samples() * usize::from(channels);
            let bytes = &out.data(0)[..n * 4];
            let samples = bytes
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            loop {
                let len = queue.lock().unwrap().len();
                if len < max {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            queue.lock().unwrap().extend(samples);
        }
    }
}
