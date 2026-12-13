//! The audio mixer (#23): every audible clip of a project summed into one stereo stream, pulled
//! block by block and seekable to any sample, so export and the app's preview play the same
//! sound.
//!
//! - **Sources** are audio clips and the audio of video clips, on tracks that are not muted. Each
//!   is decoded and resampled to the project's rate by [`AudioDecoder`]; a video without audio
//!   adds nothing.
//! - **Boundaries are sample positions**: a clip plays from sample `round(start × rate)` to
//!   `round(end × rate)`, and timeline sample `n` is source time `in + (n − first) / rate`.
//! - **Gain**: clip `volume` (0 to 2, linear), `fade_in` and `fade_out` on an equal-power curve
//!   (`sin(π/2 · x)`). A fade in starts from 0 on the clip's first sample; a fade out reaches 0 at
//!   the clip's end, one sample after its last, so a fade out and a fade in over the same samples
//!   keep the power exactly. A music clip plays once; there is no automatic loop.
//! - **Transitions**: a clip with `transition_in` starts while the previous clip on its track still
//!   plays. Over that overlap the two crossfade on the same curve, as their pictures blend.
//! - **Soft clipper**: the sum passes a soft clipper, so it never goes past full scale. It has no
//!   memory, so a seek gives exactly the samples a straight run gives; above its knee it bends the
//!   wave, which a look-ahead limiter would not (a later step).

use std::collections::VecDeque;
use std::f64::consts::FRAC_PI_2;
use std::path::{Path, PathBuf};

use tandemcut_core::{AssetKind, Project, TrackKind};
use tandemcut_media::{AudioBlock, AudioDecoder, Error};

/// Sample rate when the project sets none.
pub const DEFAULT_SAMPLE_RATE: u32 = 48_000;

/// Sample frames in each block [`Mixer::mix`] hands out.
pub const BLOCK_FRAMES: usize = 1024;

/// Where the soft clipper starts to bend the signal: below this level it changes nothing.
const KNEE: f32 = 0.9;

/// Sums a project's audio. Built once from a project; build a new one after an edit.
pub struct Mixer {
    rate: u32,
    sources: Vec<Source>,
    /// The next timeline sample [`Mixer::fill`] writes.
    position: i64,
}

/// One clip's audio.
struct Source {
    path: PathBuf,
    /// First and one-past-last timeline sample.
    first: i64,
    end: i64,
    /// Source time of the clip's first sample, in seconds.
    source_in: f64,
    volume: f32,
    fade_in: i64,
    fade_out: i64,
    decoder: Option<AudioDecoder>,
    /// The file has no audio.
    silent: bool,
    /// Decoded samples, interleaved stereo, starting at timeline sample `next`.
    buffer: VecDeque<f32>,
    /// The timeline sample the decoder is at, or `None` when it must seek first.
    next: Option<i64>,
    /// The source ran out before the clip did; the rest is silence.
    ended: bool,
}

impl Mixer {
    /// A mixer for `project`, whose asset paths are relative to `base` (the project's folder).
    /// Files are opened when they are first needed, so a missing file is reported by
    /// [`Mixer::fill`].
    pub fn new(project: &Project, base: &Path) -> Mixer {
        let rate = project
            .settings
            .sample_rate
            .unwrap_or(DEFAULT_SAMPLE_RATE)
            .max(1);
        let sample = |t: f64| (t * f64::from(rate)).round() as i64;
        let mut sources = Vec::new();
        for track in &project.tracks {
            if !matches!(track.kind, TrackKind::Video | TrackKind::Audio) || track.is_muted() {
                continue;
            }
            // This track's sources so far, by start, for the crossfade of a transition.
            let first_of_track = sources.len();
            let mut clips: Vec<_> = track.clips().iter().collect();
            clips.sort_by(|a, b| a.start.total_cmp(&b.start));
            for clip in clips {
                // A transition blends this clip with the previous one on the track: both
                // crossfade over the samples they share.
                let mut cross = clip
                    .transition_in
                    .as_ref()
                    .map_or(0, |t| sample(t.duration.max(0.0)));
                if cross > 0 {
                    let first = sample(clip.start);
                    let previous = sources[first_of_track..]
                        .iter_mut()
                        .filter(|s: &&mut Source| s.first < first && s.end > first)
                        .max_by_key(|s| s.first);
                    if let Some(previous) = previous {
                        cross = cross.min(previous.end - first);
                        previous.fade_out = previous
                            .fade_out
                            .max(cross)
                            .min(previous.end - previous.first);
                    }
                }
                let Some(asset) = clip.asset.as_deref().and_then(|id| project.asset(id)) else {
                    continue;
                };
                if !matches!(asset.kind, AssetKind::Video | AssetKind::Audio) {
                    continue;
                }
                let (Some(length), Some(clip_end)) = (clip.length(), clip.end()) else {
                    continue;
                };
                let (first, end) = (sample(clip.start), sample(clip_end));
                if end <= first || length <= 0.0 {
                    continue;
                }
                let samples = end - first;
                sources.push(Source {
                    path: base.join(&asset.path),
                    first,
                    end,
                    source_in: clip.source_in.unwrap_or(0.0),
                    volume: clip.volume().clamp(0.0, 2.0) as f32,
                    fade_in: sample(clip.fade_in.unwrap_or(0.0).max(0.0))
                        .max(cross)
                        .min(samples),
                    fade_out: sample(clip.fade_out.unwrap_or(0.0).max(0.0)).min(samples),
                    decoder: None,
                    silent: false,
                    buffer: VecDeque::new(),
                    next: None,
                    ended: false,
                });
            }
        }
        Mixer {
            rate,
            sources,
            position: 0,
        }
    }

    /// Samples per second of the output.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Where the last clip ends, in seconds: the length of the mix.
    pub fn duration(&self) -> f64 {
        let end = self.sources.iter().map(|s| s.end).max().unwrap_or(0);
        end as f64 / f64::from(self.rate)
    }

    /// Moves to `t` seconds, rounded to the nearest sample.
    pub fn seek(&mut self, t: f64) {
        self.position = (t * f64::from(self.rate)).round() as i64;
    }

    /// Where the next sample plays, in seconds.
    pub fn position(&self) -> f64 {
        self.position as f64 / f64::from(self.rate)
    }

    /// Writes the next `out.len() / 2` sample frames (interleaved left, right) and moves on.
    pub fn fill(&mut self, out: &mut [f32]) -> Result<(), Error> {
        out.fill(0.0);
        let frames = out.len() / 2;
        let from = self.position;
        for source in &mut self.sources {
            if source.end <= from {
                // Done with this clip until a seek back: let its file go.
                source.close();
                continue;
            }
            source
                .add_to(&mut out[..frames * 2], from, self.rate)
                .map_err(|e| Error::Media(format!("the source {}: {e}", source.path.display())))?;
        }
        for x in out.iter_mut() {
            *x = soft_clip(*x);
        }
        self.position += frames as i64;
        Ok(())
    }

    /// The mix from `from` to `to` seconds, in blocks of [`BLOCK_FRAMES`] (the last one shorter).
    pub fn mix(&mut self, from: f64, to: f64) -> Blocks<'_> {
        self.seek(from);
        let end = (to * f64::from(self.rate)).round() as i64;
        Blocks { mixer: self, end }
    }
}

/// Blocks of a mix; see [`Mixer::mix`].
pub struct Blocks<'a> {
    mixer: &'a mut Mixer,
    end: i64,
}

impl Iterator for Blocks<'_> {
    type Item = Result<AudioBlock, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        let left = self.end - self.mixer.position;
        if left <= 0 {
            return None;
        }
        let frames = (left as usize).min(BLOCK_FRAMES);
        let start = self.mixer.position();
        let mut samples = vec![0.0; frames * 2];
        Some(
            self.mixer
                .fill(&mut samples)
                .map(|()| AudioBlock { start, samples }),
        )
    }
}

impl Source {
    /// Adds this clip's samples for timeline samples `from..from + out.len() / 2` into `out`.
    fn add_to(&mut self, out: &mut [f32], from: i64, rate: u32) -> Result<(), Error> {
        let to = from + (out.len() / 2) as i64;
        let (a, b) = (from.max(self.first), to.min(self.end));
        if a >= b || self.silent {
            return Ok(());
        }
        if self.next != Some(a) {
            let decoder = match &mut self.decoder {
                Some(d) => d,
                None => match AudioDecoder::open(&self.path, rate) {
                    Ok(d) => self.decoder.insert(d),
                    Err(Error::NoAudio(_)) => {
                        self.silent = true;
                        return Ok(());
                    }
                    Err(e) => return Err(e),
                },
            };
            decoder.seek(self.source_in + (a - self.first) as f64 / f64::from(rate))?;
            self.buffer.clear();
            self.ended = false;
            self.next = Some(a);
        }
        let need = (b - a) as usize * 2;
        while self.buffer.len() < need && !self.ended {
            let decoder = self.decoder.as_mut().expect("opened before the first seek");
            match decoder.next_block()? {
                Some(block) => self.buffer.extend(block.samples),
                None => self.ended = true,
            }
        }
        for n in a..b {
            let gain = self.gain(n);
            let i = (n - from) as usize * 2;
            out[i] += self.buffer.pop_front().unwrap_or(0.0) * gain;
            out[i + 1] += self.buffer.pop_front().unwrap_or(0.0) * gain;
        }
        self.next = Some(b);
        Ok(())
    }

    /// Volume times the fades at timeline sample `n`.
    fn gain(&self, n: i64) -> f32 {
        let mut gain = f64::from(self.volume);
        if n - self.first < self.fade_in {
            gain *= equal_power((n - self.first) as f64 / self.fade_in as f64);
        }
        // Counted to the clip's end, so it is 0 there and matches a fade in over the same samples.
        let left = self.end - n;
        if left <= self.fade_out {
            gain *= equal_power(left as f64 / self.fade_out as f64);
        }
        gain as f32
    }

    fn close(&mut self) {
        self.decoder = None;
        self.buffer = VecDeque::new();
        self.next = None;
    }
}

/// The equal-power fade curve: 0 at `x = 0`, 1 at `x = 1`, and a constant total power when a fade
/// out (`1 − x`) meets a fade in (`x`).
pub fn equal_power(x: f64) -> f64 {
    (x.clamp(0.0, 1.0) * FRAC_PI_2).sin()
}

/// The soft clipper: unchanged up to [`KNEE`], then bent smoothly towards full scale, which it
/// never passes.
pub fn soft_clip(x: f32) -> f32 {
    let size = x.abs();
    if size <= KNEE {
        return x;
    }
    let room = 1.0 - KNEE;
    (KNEE + room * ((size - KNEE) / room).tanh()).copysign(x)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_soft_clipper_leaves_quiet_sound_alone_and_never_passes_full_scale() {
        assert_eq!(soft_clip(0.5), 0.5);
        assert_eq!(soft_clip(-0.9), -0.9);
        for x in [0.95_f32, 1.0, 1.5, 3.0, 100.0] {
            assert!(soft_clip(x) <= 1.0, "{x}");
            assert!(soft_clip(x) > KNEE);
            assert_eq!(soft_clip(-x), -soft_clip(x));
        }
        assert!(soft_clip(1.2) > soft_clip(1.0));
    }

    #[test]
    fn equal_power_fades_keep_the_total_power() {
        for i in 0..=10 {
            let x = f64::from(i) / 10.0;
            let power = equal_power(x).powi(2) + equal_power(1.0 - x).powi(2);
            assert!((power - 1.0).abs() < 1e-12);
        }
    }
}
