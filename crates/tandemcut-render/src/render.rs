//! The streaming render (#12): a project's picture tracks and its sound, to an MP4. Layers are
//! composed on the GPU or on the CPU, which stays the reference the GPU is tested against (D3).
//!
//! Stages, each on its own thread at QoS "utility" and joined by queues of a few frames, so
//! nothing holds the whole video (D10):
//!
//! 1. **Decode**: for output frame `n` at time `t`, the clip showing there on each video track,
//!    and its frame showing at source time `in + (t − start)`. Each clip decodes straight through
//!    ([`Hardware::Ranges`]: on VideoToolbox where it can), with two decoders of its own per
//!    track, taken in turn by its clips, so several clips decode at once, the two of a
//!    transition too; only a cut seeks. Video decodes to NV12, images to RGBA,
//!    which keeps their alpha.
//! 2. **Compose**: the layers, bottom track first, on the background colour ([`crate::compose`], #22):
//!    each placed by its framing ([`Framing`]: `fill` crops the edges, `fit` shows bars) and its
//!    transform, and blended by its opacity and alpha, on the [`Engine`] the render runs on: the
//!    GPU ([`crate::gpu`], up to three frames in flight) or the CPU reference. A frame whose only
//!    layer is a video clip with no transform and opacity 1 takes the single-clip path instead,
//!    on either engine, when that puts the picture exactly where composing would
//!    ([`framer_places_exactly`]): the frame scaled onto the output size in NV12 ([`Framer`]),
//!    with no blending. Then the captions of the subtitle tracks are drawn on top with libass
//!    ([`Overlay`], #16), on the CPU.
//! 3. **Mix**: the project's sound, from the [`Mixer`].
//! 4. **Write**: H.264 on VideoToolbox and AAC, to MP4 with the index first ([`Mp4Writer`]).
//!
//! At most `min(4, cores / 2)` threads work, and at least two: with fewer than four, mix runs
//! on the writer's thread, and with fewer than three, compose runs on the decoder's. The CPU
//! engine splits a frame's rows over that many threads again, at the compose thread's priority,
//! while it composes that frame. The software decoder, which VideoToolbox leaves the seeks to,
//! decodes on the decode thread itself: threads FFmpeg starts would run at default QoS, as macOS
//! gives a new thread default QoS whatever its creator's.
//!
//! Clips and captions start and end on the output's frame grid ([`frame_of`]): each covers
//! frames `round(start × fps)` up to, not including, `round(end × fps)`. Where clips on one track
//! overlap, the later one shows from its start; with a transition into it, both show while they
//! overlap and cross-fade (#28, D19). A fade weighs a clip's opacity on a straight line on the
//! frame clock, from 0 at its start and to 0 at its end, so a fade shows what is below it. A
//! video clip with no transform, opacity 1 and `fill`, and no fade at that frame, covers the
//! whole frame, so the tracks below it are neither decoded nor drawn there.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tandemcut_core::{AssetKind, Project, TrackKind};
use tandemcut_media::{
    EncodeOptions, Error, Framer, Framing, Hardware, Mp4Writer, PixelFormat, Preview, VideoDecoder,
    VideoFrame, VideoOptions, Yuv, default_threads,
};

use crate::audio::{BLOCK_FRAMES, DEFAULT_SAMPLE_RATE, Mixer};
use crate::captions::{Overlay, Subtitles};
use crate::compose::{Compositor, Layer, Look, framer_places_exactly};
use crate::gpu::GpuCompositor;
use crate::system::{self, Memory};

/// Frames each queue between two stages holds.
const QUEUE: usize = 4;

/// Mixer blocks the sound queue holds: about a third of a second.
const SOUND_QUEUE: usize = 16;

/// How often the progress callback is called at most.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// Two times closer than this are the same: far less than any frame.
const SAME_TIME: f64 = 1e-6;

/// What to render.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderOptions {
    /// The MP4 file to write; an existing one is replaced.
    pub output: PathBuf,
    /// Picture size, both even. The project's when `None`.
    pub size: Option<(u32, u32)>,
    /// The part of the timeline to render, `(from, to)` in seconds. All of it when `None`: from 0
    /// to the end of the last clip on the video and audio tracks, or of the last caption.
    pub range: Option<(f64, f64)>,
    /// What composes the layers. [`default_engine`] when `None`.
    pub engine: Option<Engine>,
}

impl RenderOptions {
    /// The whole project at its own size, to `output`, on the default engine.
    pub fn new(output: impl Into<PathBuf>) -> RenderOptions {
        RenderOptions {
            output: output.into(),
            size: None,
            range: None,
            engine: None,
        }
    }
}

/// What composes a frame's layers (D3). Both follow the rule of [`crate::compose`] and give the
/// same frames to PSNR ≥ 40 dB; captions, and a lone plain video frame the framer places exactly
/// ([`framer_places_exactly`]), are drawn the same way on both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    /// wgpu: Metal on macOS, Vulkan or DirectX 12 elsewhere.
    Gpu,
    /// The CPU reference.
    Cpu,
}

impl std::fmt::Display for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Engine::Gpu => "gpu",
            Engine::Cpu => "cpu",
        })
    }
}

/// The engine a render of `project` at `size` (its own when `None`) takes when none is asked
/// for, and why when that is the CPU. The GPU when this computer has a hardware GPU adapter and
/// every frame and picture of the render fits in it; the CPU otherwise, also beside a software
/// adapter such as lavapipe, which is no faster. The first call looks for the GPU adapter, once
/// per process, and starts no device on it; with a GPU, it reads the size of each picture on
/// the timeline from its file.
pub fn default_engine(
    project: &Project,
    base: &Path,
    size: Option<(u32, u32)>,
) -> (Engine, Option<String>) {
    if !crate::gpu::has_hardware_gpu() {
        return (
            Engine::Cpu,
            Some("no GPU found; composing the layers on the CPU".to_string()),
        );
    }
    match gpu_refuses(project, base, size) {
        Some(why) => (
            Engine::Cpu,
            Some(format!("{why}; composing the layers on the CPU")),
        ),
        None => (Engine::Gpu, None),
    }
}

/// The engine a render with no engine asked for uses in this process, and why when that is the
/// CPU: [`default_engine`], then the CPU when the GPU's device does not start here. Starts the
/// device, so it is for the process that renders, not one that only starts a job.
pub fn engine_here(
    project: &Project,
    base: &Path,
    size: Option<(u32, u32)>,
) -> (Engine, Option<String>) {
    falls_back(default_engine(project, base, size), || {
        crate::gpu::shared().map(|_| ())
    })
}

/// `chosen`, or the CPU with why when it is the GPU and `start` finds that its device does
/// not start.
fn falls_back(
    chosen: (Engine, Option<String>),
    start: impl FnOnce() -> Result<(), String>,
) -> (Engine, Option<String>) {
    match chosen {
        (Engine::Gpu, _) => match start() {
            Ok(()) => (Engine::Gpu, None),
            Err(why) => (
                Engine::Cpu,
                Some(format!("{why}; composing the layers on the CPU")),
            ),
        },
        cpu => cpu,
    }
}

/// Why the process's GPU cannot compose `project` at `size`: there is none, or the frame or a
/// picture on the timeline is too large for it. Checked before anything is decoded, so a long
/// render does not fail at the first frame of a large image, and on the adapter alone, with no
/// device started. A file whose size cannot be read, or reads as 0 a side (a file named `.png`
/// that is not one), is left to fail as it is decoded, with why.
fn gpu_refuses(project: &Project, base: &Path, size: Option<(u32, u32)>) -> Option<String> {
    let gpu = match crate::gpu::adapter() {
        Ok(adapter) => &adapter.capacity,
        Err(why) => return Some(why),
    };
    let (width, height) = size.unwrap_or((project.settings.width, project.settings.height));
    if let Err(why) = gpu.frame_fits(width, height) {
        return Some(why);
    }
    let mut seen = std::collections::HashSet::new();
    for track in project.tracks.iter().filter(|t| t.kind == TrackKind::Video) {
        for (_, _, shown) in picture_clips(project, base, track, 0) {
            if !seen.insert(shown.path.clone()) {
                continue;
            }
            let Ok(probed) = tandemcut_media::probe_cached(&shown.path) else {
                continue;
            };
            if let (Some(w @ 1..), Some(h @ 1..)) = (probed.info.width, probed.info.height)
                && let Err(why) = gpu.picture_fits(w, h)
            {
                return Some(shown.in_file(Error::Media(why)).to_string());
            }
        }
    }
    None
}

/// How far a render is, for the progress callback.
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    /// Frames written.
    pub frame: u64,
    /// Frames in all.
    pub total: u64,
    /// Frames written per second so far.
    pub fps: f64,
    /// Time left at that speed; `None` until a frame is written.
    pub eta: Option<Duration>,
    /// Memory of the process now; `None` where it cannot be read.
    pub memory: Option<Memory>,
}

/// What a finished render did.
#[derive(Debug, Clone, PartialEq)]
pub struct Rendered {
    pub frames: u64,
    /// Seconds of video written.
    pub duration: f64,
    pub elapsed: Duration,
    /// The most memory the process held, by the end. `None` where it cannot be read.
    pub peak_memory: Option<u64>,
    /// Damaged sources the render went on through, one line each ([`Damage`]).
    pub warnings: Vec<String>,
    /// What composed the layers.
    pub engine: Engine,
}

/// Renders `project` (asset paths relative to `base`) to an MP4. `progress` is called on the
/// calling thread, about ten times a second and once at the end.
///
/// The render writes to a hidden file next to the output and renames it onto the output only
/// when it succeeds. So a render that fails leaves a file already at the output as it was, and
/// one that is killed leaves only the hidden `.<name>.part-…` file, which the next render to
/// that output removes. An output that is one of the project's own files is refused.
pub fn render(
    project: &Project,
    base: &Path,
    options: &RenderOptions,
    progress: impl FnMut(&Progress),
) -> Result<Rendered, Error> {
    render_until(project, base, options, &AtomicBool::new(false), progress)
}

/// What a render stopped by [`render_until`]'s `stop` fails with.
pub const STOPPED: &str = "the render was stopped before it finished";

/// [`render`], stopping when `stop` turns true: the writer looks at it before each frame, so
/// the render ends within a frame or two and fails with [`STOPPED`], leaving no output, like any
/// failed render. `progress` may set it.
pub fn render_until(
    project: &Project,
    base: &Path,
    options: &RenderOptions,
    stop: &AtomicBool,
    mut progress: impl FnMut(&Progress),
) -> Result<Rendered, Error> {
    let plan = Plan::new(project, base, options)?;
    let part = part_file(project, base, &options.output)?;
    let started = Instant::now();
    let output = &options.output;
    let damage = Damage::default();
    let result = run(
        project,
        base,
        output,
        &part,
        &plan,
        &damage,
        started,
        stop,
        &mut progress,
    )
    .and_then(|()| {
        std::fs::rename(&part, output).map_err(|e| in_file("the output", output, e.into()))
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result?;
    Ok(Rendered {
        frames: plan.frames,
        duration: plan.frames as f64 / plan.fps,
        elapsed: started.elapsed(),
        peak_memory: system::memory().map(|m| m.peak),
        warnings: damage.warnings(base),
        engine: plan.engine,
    })
}

/// Refuses an output the render cannot write: not a file in a folder that exists, or any of
/// the project's files, under any path to it (hard links and `..` included): writing it would
/// destroy the source while the render reads it. The render checks it again as it starts; a
/// caller such as the MCP server checks it first, to refuse before starting a job (#30).
pub fn check_output(project: &Project, base: &Path, output: &Path) -> Result<(), Error> {
    output_folder(project, base, output).map(|_| ())
}

/// The output's folder and file name, once [`check_output`] allows it.
fn output_folder<'a>(
    project: &Project,
    base: &Path,
    output: &'a Path,
) -> Result<(&'a Path, &'a std::ffi::OsStr), Error> {
    let refuse = |why: String| {
        Err(Error::Media(format!(
            "cannot write the output {}: {why}",
            output.display()
        )))
    };
    let Some(name) = output.file_name() else {
        return refuse("it is not a file name".into());
    };
    let folder = match output.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    if !folder.is_dir() {
        return refuse(format!("the folder {} does not exist", folder.display()));
    }
    if let Ok(existing) = std::fs::metadata(output) {
        if existing.is_dir() {
            return refuse("it is a folder".into());
        }
        for asset in &project.assets {
            let source = base.join(&asset.path);
            if std::fs::metadata(&source).is_ok_and(|s| same_file(&s, &existing, &source, output)) {
                return refuse(format!(
                    "it is the project's source {} (asset {})",
                    source.display(),
                    asset.id
                ));
            }
        }
    }
    Ok((folder, name))
}

/// Where the render writes until it is done: `.<name>.part-<pid>-<n>` in the output's folder,
/// so the rename at the end stays on one disk. Refuses what [`check_output`] refuses.
pub(crate) fn part_file(project: &Project, base: &Path, output: &Path) -> Result<PathBuf, Error> {
    let (folder, name) = output_folder(project, base, output)?;
    let mut prefix = OsString::from(".");
    prefix.push(name);
    prefix.push(".part-");
    remove_stale_parts(folder, &prefix);
    static RENDERS: AtomicU64 = AtomicU64::new(0);
    let mut part = prefix;
    part.push(format!(
        "{}-{}",
        std::process::id(),
        RENDERS.fetch_add(1, Ordering::Relaxed)
    ));
    Ok(folder.join(part))
}

/// Removes what renders to this output left in `folder` when they were killed: files named
/// `prefix` + `<pid>-<n>` whose process no longer runs. Files of a running render stay, and so
/// does anything else. A file that cannot be removed is left; the render goes on.
fn remove_stale_parts(folder: &Path, prefix: &OsStr) {
    let (Some(prefix), Ok(entries)) = (prefix.to_str(), std::fs::read_dir(folder)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((pid, n)) = name
            .to_str()
            .and_then(|name| name.strip_prefix(prefix))
            .and_then(|rest| rest.split_once('-'))
        else {
            continue;
        };
        let (Ok(pid), Ok(_)) = (pid.parse::<u32>(), n.parse::<u64>()) else {
            continue;
        };
        if pid != std::process::id() && !system::process_alive(pid) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Whether two paths are one file: the same inode where there are inodes, else the same
/// canonical path.
fn same_file(a: &Metadata, b: &Metadata, a_path: &Path, b_path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = (a_path, b_path);
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        matches!(
            (a_path.canonicalize(), b_path.canonicalize()),
            (Ok(a), Ok(b)) if a == b
        )
    }
}

/// `error` with the file it is about: `the source /x.mp4: FFmpeg: No such file or directory`.
pub(crate) fn in_file(what: &str, path: &Path, error: Error) -> Error {
    Error::Media(format!("{what} {}: {error}", path.display()))
}

/// The pictures of the render, worked out from the project before anything is decoded.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Plan {
    pub(crate) fps: f64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    sample_rate: u32,
    background: Yuv,
    pub(crate) engine: Engine,
    /// The first output frame on the timeline's frame grid.
    pub(crate) first: i64,
    /// Frames to write.
    pub(crate) frames: u64,
    /// Runs of output frames with the same layers showing, in order; they cover every frame.
    runs: Vec<Run>,
    /// Decoder slots: two for each video track, so a clip and the next one decode at once
    /// while a transition shows both ([`Shown::slot`]).
    slots: usize,
    /// What the compose stage draws over every frame.
    subtitles: Subtitles,
}

#[derive(Debug, Clone, PartialEq)]
struct Run {
    /// Output frames `[from, to)`, counted from the first one written.
    from: u64,
    to: u64,
    /// The clips showing there, bottom to top; none for the background alone.
    layers: Vec<Shown>,
}

#[derive(Debug, Clone, PartialEq)]
struct Shown {
    /// Its video track's place among the video tracks, 0 at the bottom.
    track: usize,
    /// The decoder it reads from: two to a track, taken in turn by its clips, so the two clips of
    /// a transition read at once.
    slot: usize,
    path: PathBuf,
    /// Timeline time of the clip's start and end, and the source time shown at its start.
    start: f64,
    end: f64,
    source_in: f64,
    look: Look,
    /// A still picture: it decodes to one frame, so none is an error. It decodes to RGBA, with
    /// its alpha; video decodes to NV12.
    image: bool,
    /// Seconds its picture fades in and out over, linearly, with a transition's overlap counted
    /// in as the sound counts it: the incoming clip fades in over it, the outgoing one out (#28).
    fade_in: f64,
    fade_out: f64,
    /// Seconds of the transition into it: while the clip before it on the track shows too, both
    /// are drawn, the earlier one first.
    transition: f64,
    /// Its fade is 1 at every frame of the run that holds it: only then can it hide what is
    /// below it. Set for each run.
    steady: bool,
}

impl Shown {
    /// `error` with the file it is about, as `the image /x.jpg: …` or `the source /x.mp4: …`.
    fn in_file(&self, error: Error) -> Error {
        in_file(
            if self.image {
                "the image"
            } else {
                "the source"
            },
            &self.path,
            error,
        )
    }

    /// For a still picture, an error when it gave no frame: the file holds no picture FFmpeg
    /// can decode.
    ///
    /// `damaged` is the decoder's [`VideoDecoder::damaged`]: a damaged picture is an error too,
    /// since what FFmpeg could not decode would show as a flat block (#106). A damaged video
    /// goes on, and is reported by [`Damage`].
    fn check_some(
        &self,
        frame: Option<VideoFrame>,
        damaged: Option<f64>,
    ) -> Result<Option<VideoFrame>, Error> {
        match frame {
            _ if self.image && damaged.is_some() => Err(self.in_file(Error::Media(
                "part of the picture cannot be decoded: the file is damaged or cut short, or a \
                 kind of picture FFmpeg cannot read whole"
                    .to_owned(),
            ))),
            None if self.image => Err(self.in_file(Error::Media(
                "it holds no picture that can be decoded".to_owned(),
            ))),
            frame => Ok(frame),
        }
    }

    /// The source time showing at timeline time `t`.
    fn source(&self, t: f64) -> f64 {
        (self.source_in + t - self.start).max(self.source_in)
    }

    /// The source time read for timeline time `t`: [`Shown::source`] for video; for an image,
    /// 0, so it shows its file's first frame whatever the time. A file with more frames given
    /// as an image (an animated GIF) is still, the same in the render and in a frame on its own,
    /// and whichever track decoded it first (#137).
    fn read_at(&self, t: f64) -> f64 {
        if self.image { 0.0 } else { self.source(t) }
    }

    /// The source time from which no frame shows on the timeline at `fps`: the time of the first
    /// frame of the grid after the clip.
    fn source_end(&self, fps: f64) -> f64 {
        self.source(frame_of(self.end, fps) as f64 / fps)
    }

    /// How its file is decoded: video as NV12, images as RGBA.
    fn options(&self, threads: usize) -> VideoOptions {
        VideoOptions {
            format: if self.image {
                PixelFormat::Rgba
            } else {
                PixelFormat::Nv12
            },
            threads,
            hardware: Hardware::Ranges,
        }
    }

    /// Whether it hides everything below it, wherever it is.
    fn covers(&self) -> bool {
        !self.image && self.steady && self.look.covers()
    }

    /// How much of its picture shows at timeline time `t` from its fades: 0 to 1, rising from 0
    /// at its start over `fade_in` and falling to 0 at its end over `fade_out`, as its sound
    /// does but on a straight line. Where the two overlap they multiply, as the sound's do.
    fn weight(&self, t: f64) -> f64 {
        let mut weight: f64 = 1.0;
        if self.fade_in > 0.0 {
            weight *= ((t - self.start) / self.fade_in).clamp(0.0, 1.0);
        }
        if self.fade_out > 0.0 {
            weight *= ((self.end - t) / self.fade_out).clamp(0.0, 1.0);
        }
        if weight >= 1.0 - 1e-9 {
            1.0
        } else {
            weight.max(0.0)
        }
    }

    /// Its look at timeline time `t`: the opacity times its fade there, blended as the incoming
    /// clip of a transition when `follows` (the layer just below it is the clip before it on
    /// its track).
    fn look_at(&self, t: f64, follows: bool) -> Look {
        let opacity = if self.steady {
            self.look.opacity
        } else {
            self.look.opacity * self.weight(t)
        };
        Look {
            opacity,
            with_previous: follows,
            ..self.look
        }
    }

    /// Whether `other` is the same clip, whatever the run says of it: a decoder reads on from
    /// one into the other.
    fn same_clip(&self, other: &Shown) -> bool {
        self.slot == other.slot
            && self.path == other.path
            && self.image == other.image
            && self.start == other.start
            && self.end == other.end
            && self.source_in == other.source_in
    }
}

impl Plan {
    pub(crate) fn new(
        project: &Project,
        base: &Path,
        options: &RenderOptions,
    ) -> Result<Plan, Error> {
        let fps = project.settings.fps;
        if !fps.is_finite() || fps <= 0.0 {
            return Err(Error::Media(format!(
                "the frame rate must be above 0, not {fps}"
            )));
        }
        let (width, height) = options
            .size
            .unwrap_or((project.settings.width, project.settings.height));
        if width == 0 || height == 0 || width % 2 == 1 || height % 2 == 1 {
            return Err(Error::Media(format!(
                "the picture size must be even for H.264, not {width}×{height}"
            )));
        }
        let background = project
            .settings
            .background
            .as_deref()
            .map_or(Ok(Yuv::from_rgb(0, 0, 0)), parse_color)?;
        let engine = match options.engine {
            Some(Engine::Cpu) => Engine::Cpu,
            Some(Engine::Gpu) => {
                let refused = gpu_refuses(project, base, Some((width, height)))
                    .or_else(|| crate::gpu::shared().err());
                if let Some(why) = refused {
                    return Err(Error::Media(format!(
                        "cannot render on the GPU: {why}; use --engine cpu"
                    )));
                }
                Engine::Gpu
            }
            // The device starts here, in the process that renders: an adapter whose device
            // does not start leaves the layers to the CPU, as no adapter does.
            None => engine_here(project, base, Some((width, height))).0,
        };

        // Picture clips of each video track, bottom to top: (start, end, what shows).
        let tracks: Vec<Vec<(f64, f64, Shown)>> = project
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Video)
            .enumerate()
            .map(|(i, t)| picture_clips(project, base, t, i))
            .collect();

        let subtitles = Subtitles::new(project, base)?;
        let (from, to) = match options.range {
            Some(range) => range,
            None => {
                let video_end = tracks
                    .iter()
                    .flatten()
                    .map(|c| c.1)
                    .fold(subtitles.end, f64::max);
                (0.0, video_end.max(Mixer::new(project, base).duration()))
            }
        };
        let grid = |t: f64| frame_of(t, fps);
        let (first, last) = (grid(from), grid(to));
        if last <= first {
            return Err(Error::Media(format!(
                "nothing to render from {from} s to {to} s"
            )));
        }
        let frames = (last - first) as u64;

        let time = |n: u64| (first + n as i64) as f64 / fps;
        // Each track's runs of the clips showing, as (the clip before, the clip): the clip
        // showing at each output frame is the last one, by start, covering it, and with a
        // transition into it, the clip before it too while that covers the frame.
        type Showing = (Option<usize>, Option<usize>);
        let showing: Vec<Vec<(u64, u64, Showing)>> = tracks
            .iter()
            .map(|clips| {
                let mut showing: Vec<Showing> = vec![(None, None); frames as usize];
                let covered = |i: usize| {
                    let (start, end, _) = &clips[i];
                    (grid(*start).max(first), grid(*end).min(last))
                };
                for i in 0..clips.len() {
                    let (a, b) = covered(i);
                    for n in a..b {
                        showing[(n - first) as usize] = (None, Some(i));
                    }
                }
                for (n, shows) in showing.iter_mut().enumerate() {
                    let n = first + n as i64;
                    if let (None, Some(i)) = *shows
                        && i > 0
                        && clips[i].2.transition > 0.0
                    {
                        let (a, b) = covered(i - 1);
                        if a <= n && n < b {
                            shows.0 = Some(i - 1);
                        }
                    }
                }
                let mut runs: Vec<(u64, u64, Showing)> = Vec::new();
                for (n, clip) in showing.into_iter().enumerate() {
                    let n = n as u64;
                    match runs.last_mut() {
                        Some(run) if run.2 == clip => run.1 = n + 1,
                        _ => runs.push((n, n + 1, clip)),
                    }
                }
                runs
            })
            .collect();

        // Where any track changes, the layers do; and where a clip's fade starts or ends, as
        // what is steady can hide what is below it.
        let mut cuts: Vec<u64> = showing.iter().flatten().map(|run| run.0).collect();
        for (_, _, clip) in tracks.iter().flatten() {
            if clip.fade_in <= 0.0 && clip.fade_out <= 0.0 {
                continue;
            }
            let (a, b) = (
                (grid(clip.start).max(first) - first) as u64,
                (grid(clip.end).min(last) - first).max(0) as u64,
            );
            let mut was = None;
            for n in a..b {
                let steady = clip.weight(time(n)) >= 1.0;
                if was.is_some_and(|was| was != steady) {
                    cuts.push(n);
                }
                was = Some(steady);
            }
        }
        cuts.extend([0, frames]);
        cuts.sort_unstable();
        cuts.dedup();
        let mut at = vec![0; tracks.len()];
        let mut runs: Vec<Run> = Vec::new();
        for pair in cuts.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let mut layers: Vec<Shown> = Vec::new();
            for (track, track_runs) in showing.iter().enumerate() {
                while track_runs[at[track]].1 <= a {
                    at[track] += 1;
                }
                let (before, clip) = track_runs[at[track]].2;
                for i in [before, clip].into_iter().flatten() {
                    let mut shown = tracks[track][i].2.clone();
                    shown.steady = shown.weight(time(a)) >= 1.0 && shown.weight(time(b - 1)) >= 1.0;
                    layers.push(shown);
                }
            }
            // What a covering layer hides is never decoded; what cannot show is left out.
            if let Some(top) = layers.iter().rposition(Shown::covers) {
                layers.drain(..top);
            }
            layers.retain(|layer| layer.look.is_visible());
            match runs.last_mut() {
                Some(run) if run.layers == layers => run.to = b,
                _ => runs.push(Run {
                    from: a,
                    to: b,
                    layers,
                }),
            }
        }
        Ok(Plan {
            fps,
            width,
            height,
            sample_rate: sample_rate(project),
            background,
            engine,
            first,
            frames,
            runs,
            slots: 2 * tracks.len(),
            subtitles,
        })
    }

    /// Timeline time of output frame `n`.
    pub(crate) fn time(&self, n: u64) -> f64 {
        (self.first + n as i64) as f64 / self.fps
    }

    /// The run holding output frame `n`.
    fn run(&self, n: u64) -> Result<&Run, Error> {
        self.runs
            .iter()
            .find(|r| r.from <= n && n < r.to)
            .ok_or_else(|| {
                Error::Media(format!(
                    "frame {n} is past the end ({} frames)",
                    self.frames
                ))
            })
    }
}

/// The frame of the timeline that `seconds` falls on at `fps`: the nearest one. Clips and
/// captions both start and end on it, so a cut and a caption at the same time share a frame.
pub(crate) fn frame_of(seconds: f64, fps: f64) -> i64 {
    (seconds * fps).round() as i64
}

/// The clips of `track`, the video track at place `index` among them, that show a picture
/// (video and images), sorted by start, as `(start, end, what shows)`. Text clips are left out:
/// text comes later.
///
/// A transition into a clip that overlaps the one before it fades the one before out and this
/// one in over what they share, as [`Mixer`] does their sound, so the two pictures cross-fade
/// (#28, D19).
fn picture_clips(
    project: &Project,
    base: &Path,
    track: &tandemcut_core::Track,
    index: usize,
) -> Vec<(f64, f64, Shown)> {
    let mut clips: Vec<_> = track
        .clips()
        .iter()
        .filter_map(|clip| {
            let asset = project.asset(clip.asset.as_deref()?)?;
            let image = asset.kind == AssetKind::Image;
            let default = match asset.kind {
                AssetKind::Video => Framing::Fill,
                AssetKind::Image => Framing::Fit,
                _ => return None,
            };
            let framing = match clip.framing.as_deref() {
                Some("fill") => Framing::Fill,
                Some("fit") => Framing::Fit,
                _ => default,
            };
            let end = clip.end()?;
            Some((
                clip.start,
                end,
                Shown {
                    track: index,
                    slot: 2 * index,
                    path: base.join(&asset.path),
                    start: clip.start,
                    end,
                    source_in: clip.source_in.unwrap_or(0.0),
                    look: Look::of(clip, framing),
                    image,
                    fade_in: clip.fade_in.unwrap_or(0.0).max(0.0),
                    fade_out: clip.fade_out.unwrap_or(0.0).max(0.0),
                    transition: clip
                        .transition_in
                        .as_ref()
                        .map_or(0.0, |t| t.duration.max(0.0)),
                    steady: true,
                },
            ))
        })
        .filter(|c| c.1 > c.0)
        .collect();
    clips.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Clips that follow each other on a cut keep one decoder, which reads straight on through
    // pieces of one file; only a clip that cross-fades with the one before it takes the other.
    let mut lane = 0;
    for i in 0..clips.len() {
        let cross = if i > 0 && clips[i].2.transition > 0.0 {
            clips[i].2.transition.min(clips[i - 1].1 - clips[i].0)
        } else {
            0.0
        };
        if cross > 0.0 {
            lane = 1 - lane;
            clips[i].2.fade_in = clips[i].2.fade_in.max(cross);
            clips[i - 1].2.fade_out = clips[i - 1].2.fade_out.max(cross);
        } else {
            clips[i].2.transition = 0.0;
        }
        clips[i].2.slot = 2 * index + lane;
    }
    // A fade lasts at most the clip, as the sound's does in the mixer.
    for (start, end, shown) in &mut clips {
        shown.fade_in = shown.fade_in.min(*end - *start);
        shown.fade_out = shown.fade_out.min(*end - *start);
    }
    clips
}

/// `#RRGGBB` or `#RRGGBBAA` (alpha is left out: the video has none).
fn parse_color(color: &str) -> Result<Yuv, Error> {
    let hex = color.strip_prefix('#').unwrap_or("");
    let byte = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok();
    match (hex.len(), byte(0), byte(2), byte(4)) {
        (6 | 8, Some(r), Some(g), Some(b)) => Ok(Yuv::from_rgb(r, g, b)),
        _ => Err(Error::Media(format!(
            "{color:?} is not a colour; use #RRGGBB"
        ))),
    }
}

/// A picture on its way from decode to compose: the decoded frame of each layer showing, bottom
/// to top, each shared while it shows for several output frames. None: the background alone.
struct Picture(Vec<(Arc<VideoFrame>, Look)>);

/// Starts the stages and waits for them.
/// Writes to `part`; errors name `output`.
#[allow(clippy::too_many_arguments)]
fn run(
    project: &Project,
    base: &Path,
    output: &Path,
    part: &Path,
    plan: &Plan,
    damage: &Damage,
    started: Instant,
    stop: &AtomicBool,
    progress: &mut dyn FnMut(&Progress),
) -> Result<(), Error> {
    let workers = default_threads();
    let (from, to) = (plan.time(0), plan.time(plan.frames));
    let (frames_in, frames_out) = sync_channel::<Arc<VideoFrame>>(QUEUE);
    let (report, reports) = channel::<Progress>();
    std::thread::scope(|scope| {
        // Decode, and compose on the same thread or the next one.
        let mut threads = Vec::new();
        if workers >= 3 {
            let (pictures_in, pictures_out) = sync_channel::<Picture>(QUEUE);
            threads.push(scope.spawn(move || {
                system::lower_priority();
                decode(plan, damage, &mut |p| pictures_in.send(p).is_ok())
            }));
            threads.push(scope.spawn(move || {
                system::lower_priority();
                let library = plan.subtitles.library()?;
                let mut compose = Composer::new(plan, library.as_ref())?;
                for picture in pictures_out {
                    for frame in compose.push(picture)? {
                        if frames_in.send(frame).is_err() {
                            return Ok(());
                        }
                    }
                }
                for frame in compose.finish()? {
                    if frames_in.send(frame).is_err() {
                        break;
                    }
                }
                Ok(())
            }));
        } else {
            threads.push(scope.spawn(move || {
                system::lower_priority();
                let library = plan.subtitles.library()?;
                let mut compose = Composer::new(plan, library.as_ref())?;
                let mut failed = None;
                let mut sent = true;
                let result = decode(plan, damage, &mut |p| match compose.push(p) {
                    Ok(frames) => {
                        sent = frames
                            .into_iter()
                            .all(|frame| frames_in.send(frame).is_ok());
                        sent
                    }
                    Err(e) => {
                        failed = Some(e);
                        false
                    }
                });
                if let Some(e) = failed {
                    return Err(e);
                }
                result?;
                if sent {
                    for frame in compose.finish()? {
                        if frames_in.send(frame).is_err() {
                            break;
                        }
                    }
                }
                Ok(())
            }));
        }
        // Mix, on its own thread or the writer's; then write.
        let sound: Box<dyn FnMut() -> Result<Option<Vec<f32>>, Error> + Send> = if workers >= 4 {
            let (sound_in, sound_out) = sync_channel::<Vec<f32>>(SOUND_QUEUE);
            threads.push(scope.spawn(move || {
                system::lower_priority();
                let mut mixer = Mixer::new(project, base);
                for block in mixer.mix(from, to) {
                    if sound_in.send(block?.samples).is_err() {
                        break;
                    }
                }
                Ok(())
            }));
            Box::new(move || Ok(sound_out.recv().ok()))
        } else {
            let mut mixer = Mixer::new(project, base);
            let rate = f64::from(mixer.rate());
            let mut left = (to * rate).round() as i64 - (from * rate).round() as i64;
            mixer.seek(from);
            Box::new(move || {
                if left <= 0 {
                    return Ok(None);
                }
                let frames = left.min(BLOCK_FRAMES as i64);
                let mut block = vec![0.0; frames as usize * 2];
                mixer.fill(&mut block)?;
                left -= frames;
                Ok(Some(block))
            })
        };
        let writer = scope.spawn(move || {
            system::lower_priority();
            write(part, output, plan, frames_out, sound, started, stop, report)
        });

        for p in reports {
            progress(&p);
        }
        // The writer's error is the cause unless a stage before it failed first.
        let written = join(writer);
        let mut first_error = None;
        for thread in threads {
            if let Err(e) = join(thread) {
                first_error.get_or_insert(e);
            }
        }
        match (first_error, written) {
            (Some(e), _) => Err(e),
            (None, Ok(n)) if n == plan.frames => Ok(()),
            (None, Ok(n)) => Err(Error::Media(format!(
                "the render stopped after {n} of {} frames",
                plan.frames
            ))),
            (None, Err(e)) => Err(e),
        }
    })
}

fn join<T>(thread: std::thread::ScopedJoinHandle<'_, T>) -> T {
    thread
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// The project's sample rate, as the [`Mixer`] takes it.
fn sample_rate(project: &Project) -> u32 {
    project
        .settings
        .sample_rate
        .unwrap_or(DEFAULT_SAMPLE_RATE)
        .max(1)
}

/// Decodes the layers showing at each output frame, in order, and hands them to `sink`, which
/// says whether to go on.
fn decode(
    plan: &Plan,
    damage: &Damage,
    sink: &mut dyn FnMut(Picture) -> bool,
) -> Result<(), Error> {
    let mut slots: Vec<Option<Slot>> = (0..plan.slots).map(|_| None).collect();
    let result = decode_with(plan, &mut slots, damage, sink);
    // The last files' damage: each earlier one's was noted when the next file on its track opened.
    for slot in slots.iter().flatten() {
        slot.note(damage);
    }
    result
}

/// What one video track reads, for [`decode`]: the decoder of the last clip's file, which the next
/// clip from the same file seeks in, and where it is in the clip.
struct Slot {
    path: PathBuf,
    image: bool,
    /// `None` for an image: its one frame is decoded as it starts, or taken from where it shows
    /// already, and needs no decoder after (see [`Slot::start`]).
    decoder: Option<VideoDecoder>,
    /// The clip read, and the output frame after the last one it gave: a run that starts there
    /// with the same clip reads on without a seek.
    clip: Shown,
    upto: u64,
    /// Source times the frames are read between, as [`VideoDecoder::frames`] takes them.
    from: f64,
    end: f64,
    /// The frame showing, and the next one, read ahead.
    showing: Option<Arc<VideoFrame>>,
    next: Option<Arc<VideoFrame>>,
}

impl Slot {
    /// Starts reading `layer` from output frame `n` in slot `at` of `slots`: in the slot's
    /// decoder when it has the same file, else in a new one.
    ///
    /// An image is decoded once while it shows (#137): one that this slot or another holds now,
    /// or that is in `going` (taken from slots it left in this run), is not decoded again, so a
    /// photo on two tracks, or in two clips one after the other, is one copy of tens of megabytes,
    /// not two. An image is one frame, the same whatever time is read, so the picture is the one
    /// a decode of its own would give. Its decoder goes as soon as that frame is out, with the
    /// copy of the picture FFmpeg keeps in it.
    fn start(
        slots: &mut [Option<Slot>],
        at: usize,
        going: &[(PathBuf, Arc<VideoFrame>)],
        layer: &Shown,
        plan: &Plan,
        n: u64,
        damage: &Damage,
    ) -> Result<(), Error> {
        let (from, end) = (layer.read_at(plan.time(n)), layer.source_end(plan.fps));
        let mut old = slots[at].take();
        let decoded = if layer.image {
            let held = old.iter().chain(slots.iter().flatten());
            held.filter(|s| s.image && s.path == layer.path)
                .find_map(Slot::frame)
                .or_else(|| {
                    going
                        .iter()
                        .find(|(path, _)| *path == layer.path)
                        .map(|(_, frame)| Arc::clone(frame))
                })
        } else {
            None
        };
        let (decoder, next) = match decoded {
            Some(frame) => (None, Some(frame)),
            None => {
                let mut decoder = match old.take() {
                    Some(Slot {
                        path,
                        image,
                        decoder: Some(decoder),
                        ..
                    }) if path == layer.path && image == layer.image => decoder,
                    gone => {
                        // The old file's decoder goes before the new one opens.
                        if let Some(gone) = gone {
                            gone.note(damage);
                        }
                        // On this thread, at utility (see the module's notes).
                        VideoDecoder::open(&layer.path, layer.options(1))
                            .map_err(|e| layer.in_file(e))?
                    }
                };
                let mut frames = decoder.frames(from, end);
                let first = frames.next().transpose().map_err(|e| layer.in_file(e))?;
                let first = layer.check_some(first, frames.damaged())?.map(Arc::new);
                if layer.image {
                    damage.note(&layer.path, &decoder);
                    (None, first)
                } else {
                    (Some(decoder), first)
                }
            }
        };
        if let Some(old) = old {
            old.note(damage);
        }
        slots[at] = Some(Slot {
            path: layer.path.clone(),
            image: layer.image,
            decoder,
            clip: layer.clone(),
            upto: n,
            from,
            end,
            showing: None,
            next,
        });
        Ok(())
    }

    /// The frame it shows, or will show first.
    fn frame(&self) -> Option<Arc<VideoFrame>> {
        self.showing.as_ref().or(self.next.as_ref()).cloned()
    }

    /// Notes the damage its decoder met, if it has one.
    fn note(&self, damage: &Damage) {
        if let Some(decoder) = &self.decoder {
            damage.note(&self.path, decoder);
        }
    }

    /// The frame showing at output frame `n`, reading on as far as it needs; `None` for a file
    /// with no frames there.
    fn at(&mut self, plan: &Plan, n: u64) -> Result<Option<Arc<VideoFrame>>, Error> {
        let at = self.clip.source(plan.time(n));
        // The last frame that starts by `at`; the first one even if it starts later.
        while let Some(frame) = self
            .next
            .take_if(|f| self.showing.is_none() || f.pts <= at + SAME_TIME)
        {
            self.showing = Some(frame);
            let Some(decoder) = &mut self.decoder else {
                // An image: its one frame shows.
                break;
            };
            self.next = match decoder.next_frame() {
                // Past the clip, as `VideoDecoder::frames` would stop.
                Ok(Some(f)) if f.pts >= self.end - 1e-9 && f.pts > self.from + 1e-9 => None,
                next => next.map_err(|e| self.clip.in_file(e))?.map(Arc::new),
            };
        }
        self.upto = n + 1;
        Ok(self.showing.clone())
    }
}

/// [`decode`], with what each track reads left in `slots`.
fn decode_with(
    plan: &Plan,
    slots: &mut [Option<Slot>],
    damage: &Damage,
    sink: &mut dyn FnMut(Picture) -> bool,
) -> Result<(), Error> {
    for run in &plan.runs {
        // An image track with no layer in this run lets its decoded image go now, not when the
        // render ends: a photo is tens of megabytes. A video track keeps its decoder, which is
        // smaller, so a track that comes back from under a cover reads on without a reopen. An
        // image that a slot stops showing in this run (no layer, or another clip) and that this
        // run shows on any slot is kept until that slot has it, whichever slot starts first
        // (#137).
        let mut going = Vec::new();
        for (at, slot) in slots.iter_mut().enumerate() {
            let Some(held) = slot.as_ref().filter(|s| s.image) else {
                continue;
            };
            let here = run.layers.iter().find(|l| l.slot == at);
            if here.is_some_and(|l| held.clip.same_clip(l) && held.upto == run.from) {
                continue;
            }
            let again = run.layers.iter().any(|l| l.image && l.path == held.path);
            if again && let Some(frame) = held.frame() {
                going.push((held.path.clone(), frame));
            }
            if here.is_none()
                && let Some(old) = slot.take()
            {
                old.note(damage);
            }
        }
        for layer in &run.layers {
            let goes_on = slots[layer.slot]
                .as_ref()
                .is_some_and(|s| s.clip.same_clip(layer) && s.upto == run.from);
            if !goes_on {
                Slot::start(slots, layer.slot, &going, layer, plan, run.from, damage)?;
            }
        }
        drop(going);
        for n in run.from..run.to {
            let mut shown = Vec::with_capacity(run.layers.len());
            let mut below = None;
            for layer in &run.layers {
                let slot = slots[layer.slot].as_mut().expect("started above");
                if let Some(frame) = slot.at(plan, n)? {
                    let follows = below == Some(layer.track);
                    shown.push((frame, layer.look_at(plan.time(n), follows)));
                    below = Some(layer.track);
                }
            }
            if !sink(Picture(shown)) {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Output frames `wanted` (in any order) of `plan`, each decoded and composed on its own, as the
/// render would show them, with the same [`Composer`]: what [`crate::still`] is made of. Each
/// layer's frame is found by a seek to the source frame showing at its time, in a decoder of its
/// own for each track, where [`decode`] reads on from the last one; both take the last frame
/// that starts by that time.
///
/// The seeks decode on VideoToolbox where the render does: software and VideoToolbox can give a
/// 10-bit source different pictures, and the frame must be the render's (#100).
///
/// With `copies` (the folder of [`tandemcut_media::preview_dir`]), a source with a ready preview
/// copy large enough for the plan is read from the copy instead (#122, D17): its keyframes are
/// half a second apart, so a frame far from the source's keyframes comes fast. The copy's
/// pictures are the source's frames encoded again, so they can differ from the render's by a
/// little. Without `copies`, every frame is the render's own.
///
/// Damaged video it reads through is noted in `damage`; for a source read from its copy, the
/// damage found in the source when the copy was made.
pub(crate) fn compose_at(
    plan: &Plan,
    wanted: &[u64],
    copies: Option<&Path>,
    damage: &Damage,
) -> Result<Vec<Arc<VideoFrame>>, Error> {
    // On the caller's thread, which waits for this frame alone.
    let threads = default_threads();
    let library = plan.subtitles.library()?;
    let mut composer = Composer::new(plan, library.as_ref())?;
    // What each track's last clip's file is read from.
    let mut open: Vec<Option<Reading>> = (0..plan.slots).map(|_| None).collect();
    let mut composed = Vec::with_capacity(wanted.len());
    for &n in wanted {
        let run = plan.run(n)?;
        let mut layers = Vec::with_capacity(run.layers.len());
        let mut below = None;
        for shown in &run.layers {
            let slot = &mut open[shown.slot];
            if slot
                .as_ref()
                .is_none_or(|reading| reading.path != shown.path || reading.image != shown.image)
            {
                if let Some(reading) = slot.take() {
                    reading.note(damage);
                }
                *slot = Some(open_for_preview(
                    shown,
                    plan,
                    copies,
                    shown.options(threads),
                )?);
            }
            let reading = slot.as_mut().expect("opened above");
            let at = shown.read_at(plan.time(n));
            reading.latest = reading.latest.max(at);
            let frame = reading
                .decoder
                .frames(at - reading.shift + SAME_TIME, f64::INFINITY)
                .next()
                .transpose()
                .map_err(|e| shown.in_file(e))?;
            if let Some(frame) = shown.check_some(frame, reading.decoder.damaged())? {
                let follows = below == Some(shown.track);
                layers.push((Arc::new(frame), shown.look_at(plan.time(n), follows)));
                below = Some(shown.track);
            }
        }
        composed.push(composer.frame_at(n, Picture(layers))?);
    }
    for reading in open.iter().flatten() {
        reading.note(damage);
    }
    Ok(composed)
}

/// Damage met in video sources while decoding ([`VideoDecoder::damaged`]): FFmpeg fills in what
/// it cannot decode and goes on, so a long recording with one broken packet still renders, but
/// the user is told which file and where (#106). Each file is noted once, at its earliest damage.
#[derive(Debug, Default)]
pub(crate) struct Damage(Mutex<Vec<(PathBuf, f64)>>);

impl Damage {
    /// Notes `decoder`'s damage in the file at `path`, if it met any.
    pub(crate) fn note(&self, path: &Path, decoder: &VideoDecoder) {
        self.note_at(path, decoder.damaged());
    }

    /// Notes damage at `at` seconds in the file at `path`, if any.
    fn note_at(&self, path: &Path, at: Option<f64>) {
        let Some(at) = at else {
            return;
        };
        let mut seen = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match seen.iter_mut().find(|(p, _)| p == path) {
            Some((_, first)) => *first = first.min(at),
            None => seen.push((path.to_path_buf(), at)),
        }
    }

    /// One line for each damaged file, in the order they were met, naming it as the project
    /// does: relative to `base`, the project's folder, so a reply does not show where that
    /// folder is.
    pub(crate) fn warnings(&self, base: &Path) -> Vec<String> {
        let seen = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        seen.iter()
            .map(|(path, at)| {
                format!(
                    "the source {} is damaged from {} in the file: FFmpeg filled in what it could not decode",
                    path.strip_prefix(base).unwrap_or(path).display(),
                    tandemcut_core::time::format_time(*at)
                )
            })
            .collect()
    }
}

/// What [`compose_at`] reads one clip's file from: the source itself, or its preview copy.
struct Reading {
    /// The source.
    path: PathBuf,
    /// Decoded as an image, to RGBA.
    image: bool,
    decoder: VideoDecoder,
    /// Seconds to take off a source time to find its frame in what `decoder` reads.
    shift: f64,
    /// For a preview copy, the source's damage found when the copy was made: the copy itself
    /// decodes cleanly. `None` when `decoder` reads the source.
    copied_damage: Option<Option<f64>>,
    /// The latest source time read.
    latest: f64,
}

impl Reading {
    /// Notes the source's damage, as read or as the copy's maker found it. For a copy, only once
    /// a time at or past the damage was read, as reading the source would find it: a frame
    /// before the damage says nothing whether or not the copy is ready.
    fn note(&self, damage: &Damage) {
        match self.copied_damage {
            Some(at) => damage.note_at(&self.path, at.filter(|&at| self.latest >= at)),
            None => damage.note(&self.path, &self.decoder),
        }
    }
}

/// A [`Reading`] of `shown`'s frames: the preview copy in `copies` when it is ready and holds at
/// least the plan's size (or the source's whole size), otherwise the source with no shift. A copy
/// that does not open is passed over for the source.
fn open_for_preview(
    shown: &Shown,
    plan: &Plan,
    copies: Option<&Path>,
    options: VideoOptions,
) -> Result<Reading, Error> {
    if !shown.image
        && let Some(copies) = copies
        && let Preview::Ready(copy) = tandemcut_media::preview_in(&shown.path, Some(copies))
        && (!copy.scaled || copy.width.max(copy.height) >= plan.width.max(plan.height))
        && let Ok(decoder) = VideoDecoder::open(&copy.path, options)
    {
        return Ok(Reading {
            path: shown.path.clone(),
            image: shown.image,
            decoder,
            shift: copy.shift,
            copied_damage: Some(copy.damaged),
            latest: f64::NEG_INFINITY,
        });
    }
    let decoder = VideoDecoder::open(&shown.path, options).map_err(|e| shown.in_file(e))?;
    Ok(Reading {
        path: shown.path.clone(),
        image: shown.image,
        decoder,
        shift: 0.0,
        copied_damage: None,
        latest: f64::NEG_INFINITY,
    })
}

/// The compose stage: places each picture on an output frame, then draws the subtitles on it.
/// Frames are shared, not copied: a lone decoded frame of the output's size goes on as it is, and
/// a picture that shows again, or the background, is the same frame each time, as long as the
/// subtitles over it do not change.
///
/// On the GPU engine a composed frame comes back a few frames later ([`crate::gpu::RING`]), so
/// pictures go in with [`Composer::push`], which hands back the frames that are done, in order,
/// and [`Composer::finish`] hands back the rest.
struct Composer<'a> {
    plan: &'a Plan,
    framer: Framer,
    compositor: Compose,
    size: (u32, u32),
    background: Arc<VideoFrame>,
    /// The last lone plain frame and what it became.
    last: Option<(Arc<VideoFrame>, Framing, Arc<VideoFrame>)>,
    /// The last layers composed and what they became.
    last_layers: Option<(Picture, Placed)>,
    /// `None` without subtitles.
    overlay: Option<Overlay<'a>>,
    /// The output frame the next picture is for.
    next: u64,
    /// Output frames on their way out, in order, before their captions.
    waiting: VecDeque<(u64, Placed)>,
    /// GPU frames taken back and not handed on yet, by ticket, in order; how many were taken
    /// back; and the last one handed on, which a repeated picture shows again.
    back: VecDeque<(u64, Arc<VideoFrame>)>,
    taken: u64,
    handed: Option<(u64, Arc<VideoFrame>)>,
}

/// What composes the layers of a frame: the CPU reference, or the GPU, started at its first
/// frame with layers.
enum Compose {
    Cpu(Compositor),
    Gpu {
        compositor: Option<GpuCompositor>,
        /// Frames submitted, so the ticket of the next.
        submitted: u64,
    },
}

impl Compose {
    /// Lets go of what either engine keeps of the images it showed: the CPU's images made
    /// ready, the GPU's layer textures with the frames last uploaded to them. Frames still on
    /// the GPU are not touched: wgpu keeps what a submission uses until it is done.
    fn forget_images(&mut self) {
        match self {
            Compose::Cpu(compositor) => compositor.forget_images(),
            Compose::Gpu {
                compositor: Some(gpu),
                ..
            } => gpu.forget_images(),
            Compose::Gpu {
                compositor: None, ..
            } => {}
        }
    }

    /// How many images (CPU) or layer textures (GPU) it holds.
    #[cfg(test)]
    fn images_held(&self) -> usize {
        match self {
            Compose::Cpu(compositor) => compositor.images_held(),
            Compose::Gpu { compositor, .. } => {
                compositor.as_ref().map_or(0, GpuCompositor::slots_held)
            }
        }
    }
}

/// A placed picture: done, or the ticket of a frame on the GPU.
#[derive(Clone)]
enum Placed {
    Ready(Arc<VideoFrame>),
    Gpu(u64),
}

impl<'a> Composer<'a> {
    /// `library` is the plan's subtitles' ([`Subtitles::library`]), made on this thread.
    fn new(
        plan: &'a Plan,
        library: Option<&'a tandemcut_ass::Library>,
    ) -> Result<Composer<'a>, Error> {
        let framer = Framer::new(plan.width, plan.height, plan.background)?;
        let overlay = library
            .map(|library| Overlay::new(library, &plan.subtitles, plan.width, plan.height))
            .transpose()?;
        let compositor = match plan.engine {
            Engine::Cpu => Compose::Cpu(Compositor::new(plan.width, plan.height, plan.background)),
            Engine::Gpu => Compose::Gpu {
                compositor: None,
                submitted: 0,
            },
        };
        Ok(Composer {
            plan,
            background: Arc::new(framer.blank()),
            size: (plan.width, plan.height),
            framer,
            compositor,
            last: None,
            last_layers: None,
            overlay,
            next: 0,
            waiting: VecDeque::new(),
            back: VecDeque::new(),
            taken: 0,
            handed: None,
        })
    }

    /// The next output frame from `picture`, once it is done.
    #[cfg(test)]
    fn frame(&mut self, picture: Picture) -> Result<Arc<VideoFrame>, Error> {
        let n = self.next;
        self.frame_at(n, picture)
    }

    /// Output frame `n` from `picture`, waiting for it; the next picture is for frame `n + 1`.
    fn frame_at(&mut self, n: u64, picture: Picture) -> Result<Arc<VideoFrame>, Error> {
        self.push_at(n, picture)?;
        let mut done = self.finish()?;
        Ok(done.pop().expect("one frame was pushed"))
    }

    /// The next picture in; out, the frames now done, in order.
    fn push(&mut self, picture: Picture) -> Result<Vec<Arc<VideoFrame>>, Error> {
        let n = self.next;
        self.push_at(n, picture)?;
        self.hand_on(false)
    }

    /// The frames still on their way, in order.
    fn finish(&mut self) -> Result<Vec<Arc<VideoFrame>>, Error> {
        self.hand_on(true)
    }

    fn push_at(&mut self, n: u64, picture: Picture) -> Result<(), Error> {
        self.next = n + 1;
        let placed = self.place(picture)?;
        self.waiting.push_back((n, placed));
        Ok(())
    }

    /// Takes the frames at the front that are done off the waiting line, with their captions;
    /// with `all`, waits for every one.
    fn hand_on(&mut self, all: bool) -> Result<Vec<Arc<VideoFrame>>, Error> {
        let mut done = Vec::new();
        while let Some((n, placed)) = self.waiting.front().cloned() {
            let frame = match placed {
                Placed::Ready(frame) => frame,
                Placed::Gpu(ticket) => {
                    // Not back yet: wait for it only when frames pile up behind it, so a GPU
                    // frame followed by plain ones holds no more than a few.
                    if !all && ticket >= self.taken && self.waiting.len() <= crate::gpu::RING {
                        break;
                    }
                    self.gpu_frame(ticket)?
                }
            };
            self.waiting.pop_front();
            done.push(match &mut self.overlay {
                Some(overlay) => overlay.frame(frame, self.plan.first + n as i64)?,
                None => frame,
            });
        }
        Ok(done)
    }

    /// The GPU's frame `ticket`, taking frames back up to it as needed.
    fn gpu_frame(&mut self, ticket: u64) -> Result<Arc<VideoFrame>, Error> {
        if let Some((handed, frame)) = &self.handed
            && *handed == ticket
        {
            return Ok(Arc::clone(frame));
        }
        loop {
            match self.back.pop_front() {
                Some((t, frame)) if t == ticket => {
                    self.handed = Some((t, Arc::clone(&frame)));
                    return Ok(frame);
                }
                // Already handed on, or never to be: a frame dropped by `frame_at`.
                Some(_) => {}
                None => self.take_back()?,
            }
        }
    }

    /// Takes the GPU's oldest frame back.
    fn take_back(&mut self) -> Result<(), Error> {
        let Compose::Gpu {
            compositor: Some(gpu),
            ..
        } = &mut self.compositor
        else {
            return Err(Error::Media("no frame is on the GPU".into()));
        };
        let frame = Arc::new(gpu.take()?);
        self.back.push_back((self.taken, frame));
        self.taken += 1;
        Ok(())
    }

    fn place(&mut self, picture: Picture) -> Result<Placed, Error> {
        let Picture(layers) = picture;
        match &layers[..] {
            [] => {
                self.forget_layers();
                Ok(Placed::Ready(Arc::clone(&self.background)))
            }
            [(frame, look)]
                if frame.format == PixelFormat::Nv12
                    && look.is_plain()
                    && framer_places_exactly(
                        (frame.width, frame.height),
                        self.size,
                        look.framing,
                    ) =>
            {
                self.forget_layers();
                self.place_plain(Arc::clone(frame), look.framing)
                    .map(Placed::Ready)
            }
            _ => {
                if let Some((Picture(last), done)) = &self.last_layers
                    && last.len() == layers.len()
                    && last
                        .iter()
                        .zip(&layers)
                        .all(|(a, b)| Arc::ptr_eq(&a.0, &b.0) && a.1 == b.1)
                {
                    return Ok(done.clone());
                }
                let placed = match &mut self.compositor {
                    Compose::Cpu(compositor) => {
                        let drawn: Vec<Layer<'_>> = layers
                            .iter()
                            .map(|(frame, look)| Layer { frame, look: *look })
                            .collect();
                        Placed::Ready(Arc::new(compositor.compose(&drawn)))
                    }
                    Compose::Gpu { compositor, .. } => {
                        if compositor.is_none() {
                            *compositor = Some(GpuCompositor::new(
                                self.plan.width,
                                self.plan.height,
                                self.plan.background,
                            )?);
                        }
                        if compositor.as_ref().is_some_and(GpuCompositor::full) {
                            self.take_back()?;
                        }
                        let Compose::Gpu {
                            compositor: Some(gpu),
                            submitted,
                        } = &mut self.compositor
                        else {
                            unreachable!("made above");
                        };
                        gpu.submit(&layers)?;
                        *submitted += 1;
                        Placed::Gpu(*submitted - 1)
                    }
                };
                self.last_layers = Some((Picture(layers), placed.clone()));
                Ok(placed)
            }
        }
    }

    /// Lets go of the last layers composed and the images made ready for them, for a frame
    /// that composes none: what they hold (a photo decoded, and made ready at 8 bytes a texel)
    /// is held only while it shows.
    fn forget_layers(&mut self) {
        self.last_layers = None;
        self.compositor.forget_images();
    }

    /// One video frame with no transform and opacity 1, which the framer places exactly: scaled
    /// onto the output in NV12, with no blending, as the render always did (and as fast).
    fn place_plain(
        &mut self,
        frame: Arc<VideoFrame>,
        framing: Framing,
    ) -> Result<Arc<VideoFrame>, Error> {
        // Already the output's size: fill and fit both show all of it.
        if (frame.width, frame.height) == self.size {
            return Ok(frame);
        }
        if let Some((last, f, done)) = &self.last
            && Arc::ptr_eq(last, &frame)
            && *f == framing
        {
            return Ok(Arc::clone(done));
        }
        let done = Arc::new(self.framer.place(&frame, framing)?);
        self.last = Some((frame, framing, Arc::clone(&done)));
        Ok(done)
    }
}

/// The write stage: encodes each frame, with the sound up to its end, and reports progress.
/// Returns the frames written. Stops with [`STOPPED`] when `stop` turns true.
#[allow(clippy::too_many_arguments)]
fn write(
    path: &Path,
    output: &Path,
    plan: &Plan,
    frames: Receiver<Arc<VideoFrame>>,
    mut sound: Box<dyn FnMut() -> Result<Option<Vec<f32>>, Error> + Send + '_>,
    started: Instant,
    stop: &AtomicBool,
    report: Sender<Progress>,
) -> Result<u64, Error> {
    let named = |e| in_file("the output", output, e);
    let encode = EncodeOptions::new(plan.width, plan.height, plan.fps, plan.sample_rate);
    let mut writer = Mp4Writer::create(path, &encode).map_err(named)?;
    let mut sound_left = true;
    let mut reported = started;
    let mut written = 0;
    for frame in frames {
        if stop.load(Ordering::Relaxed) {
            return Err(Error::Media(STOPPED.into()));
        }
        // Sound to the end of this frame first, so the file interleaves the two.
        let until = (written + 1) as f64 / plan.fps;
        while sound_left && writer.audio_time() < until - SAME_TIME {
            match sound()? {
                Some(block) => writer.write_audio(&block).map_err(named)?,
                None => sound_left = false,
            }
        }
        writer.write_video(&frame).map_err(named)?;
        written += 1;
        if reported.elapsed() >= PROGRESS_EVERY || written == plan.frames {
            reported = Instant::now();
            let _ = report.send(progress(written, plan.frames, started));
        }
    }
    if written < plan.frames {
        // A stage before this one stopped; its error says why.
        return Ok(written);
    }
    while let Some(block) = sound()? {
        writer.write_audio(&block).map_err(named)?;
    }
    writer.finish().map_err(named)?;
    Ok(written)
}

fn progress(frame: u64, total: u64, started: Instant) -> Progress {
    let seconds = started.elapsed().as_secs_f64();
    let fps = if seconds > 0.0 {
        frame as f64 / seconds
    } else {
        0.0
    };
    Progress {
        frame,
        total,
        fps,
        eta: (fps > 0.0).then(|| Duration::from_secs_f64((total - frame) as f64 / fps)),
        memory: system::memory(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tandemcut_core::Preset;
    use tandemcut_media::Plane;

    /// The whole project at its own size on the CPU reference: its exact values are what these
    /// tests check. The GPU's frames are checked against them in `gpu::tests`.
    fn options() -> RenderOptions {
        RenderOptions {
            engine: Some(Engine::Cpu),
            ..RenderOptions::new("out.mp4")
        }
    }

    /// A 320 × 180 project at 30 fps with no video and one subtitle track: captions as
    /// `(start, end)`, in the DejaVu font the libass bindings test with.
    fn captions_only(captions: &[(f64, f64)]) -> Project {
        let font = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tandemcut-ass/tests/fonts/DejaVuSans.ttf");
        let captions: Vec<_> = captions
            .iter()
            .enumerate()
            .map(|(i, (start, end))| {
                json!({"id": format!("s_{i}"), "start": start, "end": end, "text": "Altyazı"})
            })
            .collect();
        serde_json::from_value(json!({
            "tandemcut": "0.1",
            "rev": 0,
            "head": "0000000000000000",
            "settings": {"width": 320, "height": 180, "fps": 30.0, "background": "#334455"},
            "assets": [{"id": "a_font", "kind": "font", "path": font.to_str().unwrap()}],
            "tracks": [{"id": "t_s", "kind": "subtitle",
                        "style": {"font": "a_font", "size": 30, "color": "#FFFFFF"},
                        "captions": captions}]
        }))
        .unwrap()
    }

    /// Composes every frame of `plan` from the background, as the compose stage does.
    fn compose(plan: &Plan) -> Vec<Arc<VideoFrame>> {
        let library = plan.subtitles.library().unwrap();
        let mut composer = Composer::new(plan, library.as_ref()).unwrap();
        (0..plan.frames)
            .map(|_| composer.frame(Picture(Vec::new())).unwrap())
            .collect()
    }

    /// A source made with the `ffmpeg` command in a folder of this test run: `seconds` of
    /// `testsrc2` at `size` and `fps`, H.264 with B-frames and a keyframe each second, so frames
    /// are found by seeking into a GOP. `None` without the command.
    fn source(name: &str, size: &str, fps: u32, seconds: u32) -> Option<PathBuf> {
        let dir = std::env::temp_dir().join(format!("tandemcut-render-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let made = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg(format!(
                "testsrc2=size={size}:rate={fps}:duration={seconds}"
            ))
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-bf", "2", "-g"])
            .arg(fps.to_string())
            .arg(&path)
            .output();
        match made {
            Ok(out) if out.status.success() => Some(path),
            Ok(out) => panic!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr)),
            Err(_) => {
                eprintln!("skipped: the ffmpeg command is not installed");
                None
            }
        }
    }

    /// Every frame of `plan`, decoded and composed as the render's own stages do.
    fn rendered(plan: &Plan) -> Vec<Arc<VideoFrame>> {
        let library = plan.subtitles.library().unwrap();
        let mut composer = Composer::new(plan, library.as_ref()).unwrap();
        let mut frames = Vec::new();
        decode(plan, &Damage::default(), &mut |picture| {
            frames.push(composer.frame(picture).unwrap());
            true
        })
        .unwrap();
        frames
    }

    /// The mean luma of a frame's picture.
    fn luma(frame: &VideoFrame) -> f64 {
        let plane = &frame.planes[0];
        let sum: u64 = (0..frame.height as usize)
            .flat_map(|row| &plane.data[row * plane.stride..][..frame.width as usize])
            .map(|&y| u64::from(y))
            .sum();
        sum as f64 / (f64::from(frame.width) * f64::from(frame.height))
    }

    #[test]
    fn a_frame_on_its_own_reads_the_preview_copy_when_it_is_ready() {
        let dir = std::env::temp_dir().join(format!("tandemcut-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("long-gop.mp4");
        // One keyframe in 6 s; each frame's luma is 16 + 2 × its index.
        let made = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg("color=c=gray:s=128x96:r=10:d=6,format=yuv420p,geq=lum='16+2*N':cb=128:cr=128")
            .args([
                "-c:v",
                "libx264",
                "-qp",
                "8",
                "-bf",
                "2",
                "-g",
                "1000",
                "-sc_threshold",
                "0",
            ])
            .arg(&path)
            .output();
        match made {
            Ok(out) if out.status.success() => {}
            Ok(out) => panic!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr)),
            Err(_) => {
                eprintln!("skipped: the ffmpeg command is not installed");
                return;
            }
        }
        let mut p = captions_only(&[]);
        p.settings.width = 128;
        p.settings.height = 96;
        p.settings.fps = 10.0;
        p.assets.push(
            serde_json::from_value(
                json!({"id": "a_v", "kind": "video", "path": path.to_str().unwrap()}),
            )
            .unwrap(),
        );
        p.tracks.insert(
            0,
            serde_json::from_value(json!({"id": "t_v", "kind": "video", "clips": [
                {"id": "c_1", "asset": "a_v", "start": 0.0, "in": 0.0, "out": 6.0}
            ]}))
            .unwrap(),
        );
        let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
        let wanted: Vec<u64> = (0..plan.frames).collect();
        let source = compose_at(&plan, &wanted, None, &Damage::default()).unwrap();

        // No copy yet: the source is read.
        let copies = dir.join("cache/preview");
        let missing = compose_at(&plan, &wanted, Some(&copies), &Damage::default()).unwrap();
        assert!(
            missing
                .iter()
                .zip(&source)
                .all(|(a, b)| a.planes == b.planes)
        );

        let Preview::Ready(copy) = tandemcut_media::make_preview_in(&path, &copies, 0.0).unwrap()
        else {
            panic!("a copy is made");
        };
        let from_copy = compose_at(&plan, &wanted, Some(&copies), &Damage::default()).unwrap();
        for (n, (ours, theirs)) in from_copy.iter().zip(&source).enumerate() {
            assert!(
                (luma(ours) - luma(theirs)).abs() < 2.0,
                "frame {n}: luma {} from the copy, {} from the source",
                luma(ours),
                luma(theirs)
            );
        }

        // The frames do come from the copy: moved by a second in its note, they are 10 frames on.
        let note = copy.path.with_extension("json");
        let mut text: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&note).unwrap()).unwrap();
        text["shift"] = json!(copy.shift - 1.0);
        std::fs::write(&note, text.to_string()).unwrap();
        let moved = compose_at(&plan, &wanted, Some(&copies), &Damage::default()).unwrap();
        for n in 0..source.len() - 10 {
            assert!(
                (luma(&moved[n]) - luma(&source[n + 10])).abs() < 2.0,
                "frame {n}: luma {}, frame {} of the source has {}",
                luma(&moved[n]),
                n + 10,
                luma(&source[n + 10])
            );
        }

        // A frame read from the copy names the damage its maker found in the source: the copy
        // itself decodes cleanly (#106).
        let clean = Damage::default();
        compose_at(&plan, &wanted, Some(&copies), &clean).unwrap();
        assert!(
            clean.warnings(&dir).is_empty(),
            "{:?}",
            clean.warnings(&dir)
        );
        text["damaged"] = json!(2.5);
        std::fs::write(&note, text.to_string()).unwrap();
        // Before the damage nothing is said, as reading the source would say nothing.
        let before = Damage::default();
        compose_at(&plan, &[3, 24], Some(&copies), &before).unwrap();
        assert!(
            before.warnings(&dir).is_empty(),
            "{:?}",
            before.warnings(&dir)
        );
        // At 3 s, past it, the damage is named, by the file's path in the project's folder.
        let damage = Damage::default();
        compose_at(&plan, &[3, 30], Some(&copies), &damage).unwrap();
        assert_eq!(
            damage.warnings(&dir),
            [
                "the source long-gop.mp4 is damaged from 0:02.500 in the file: FFmpeg filled in \
              what it could not decode"
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_frame_on_its_own_is_the_frame_the_render_shows() {
        let (Some(wide), Some(square)) = (
            source("wide.mp4", "640x360", 30, 3),
            source("square.mp4", "240x240", 25, 2),
        ) else {
            return;
        };
        // Cuts that seek back and forth in one file, a gap, another file at another rate and
        // shape, and captions over all of it, at a timeline rate neither source has.
        let mut p = captions_only(&[(0.2, 1.3), (1.6, 3.1)]);
        p.settings.fps = 24.0;
        p.assets.extend([
            serde_json::from_value(json!({"id": "a_wide", "kind": "video",
                "path": wide.to_str().unwrap()}))
            .unwrap(),
            serde_json::from_value(json!({"id": "a_square", "kind": "video",
                "path": square.to_str().unwrap()}))
            .unwrap(),
        ]);
        p.tracks.insert(
            0,
            serde_json::from_value(json!({"id": "t_v", "kind": "video", "clips": [
                {"id": "c_1", "asset": "a_wide", "start": 0.0, "in": 1.3, "out": 2.5},
                {"id": "c_2", "asset": "a_wide", "start": 1.4, "in": 0.45, "out": 1.6},
                {"id": "c_3", "asset": "a_square", "start": 2.6, "in": 0.5, "out": 1.6,
                 "framing": "fit"}
            ]}))
            .unwrap(),
        );
        let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
        let all = rendered(&plan);
        assert_eq!(all.len() as u64, plan.frames);

        // Each frame alone, in order, backwards, and a few out of order.
        let forward: Vec<u64> = (0..plan.frames).collect();
        let backward: Vec<u64> = forward.iter().rev().copied().collect();
        let scattered = [40, 3, 77, 33, 34, 0, 62, 20];
        for wanted in [&forward[..], &backward[..], &scattered[..]] {
            let alone = compose_at(&plan, wanted, None, &Damage::default()).unwrap();
            for (frame, &n) in alone.iter().zip(wanted) {
                assert!(
                    frame.planes == all[n as usize].planes,
                    "frame {n} at {} s differs from the render's",
                    plan.time(n)
                );
            }
        }
        // The frames tell the parts of the edit apart, so equal frames mean something.
        assert_ne!(all[10].planes, all[40].planes);
        assert_ne!(all[40].planes, all[70].planes);
    }

    #[test]
    fn the_whole_project_runs_to_the_end_of_the_last_caption() {
        let p = captions_only(&[(0.5, 1.0), (2.0, 3.5)]);
        let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
        assert_eq!(plan.frames, 105);
        assert_eq!(plan.subtitles.scripts.len(), 1);
    }

    #[test]
    fn each_frame_shows_the_captions_of_its_own_time() {
        let p = captions_only(&[(0.5, 1.0)]);
        let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
        let frames = compose(&plan);
        let blank = &frames[0];
        // Frames 15 to 29 (0.5 s up to 1 s) carry the caption, one frame shared by all.
        for (n, frame) in frames.iter().enumerate() {
            let shown = (15..30).contains(&n);
            assert_eq!(!Arc::ptr_eq(frame, blank), shown, "frame {n}");
            assert!(
                Arc::ptr_eq(frame, if shown { &frames[15] } else { blank }),
                "frame {n}"
            );
        }
        assert_ne!(frames[15].planes, blank.planes);
    }

    #[test]
    fn a_range_shows_the_captions_of_its_part_of_the_timeline() {
        let p = captions_only(&[(1.5, 1.6)]);
        let options = RenderOptions {
            range: Some((1.0, 2.0)),
            ..options()
        };
        let plan = Plan::new(&p, Path::new("/"), &options).unwrap();
        let frames = compose(&plan);
        let drawn: Vec<usize> = (0..frames.len())
            .filter(|&n| !Arc::ptr_eq(&frames[n], &frames[0]))
            .collect();
        // Frames at 1.5, 1.533 and 1.567 s: the caption ends at 1.6 s, the next frame's time.
        assert_eq!(drawn, [15, 16, 17]);
    }

    #[test]
    fn a_caption_shows_on_the_frames_a_clip_with_its_times_would_cover() {
        // Millisecond times that centiseconds put on the wrong frame, and rates where a frame is
        // shorter than a centisecond or not a whole number of them.
        for (start, end) in [(0.065, 1.101), (1.234, 1.5), (0.0, 0.05), (1.0, 1.1)] {
            for fps in [30.0, 23.976, 60.0, 120.0] {
                for range in [None, Some((1.0, 2.0))] {
                    let mut p = captions_only(&[(start, end)]);
                    p.settings.fps = fps;
                    let options = RenderOptions { range, ..options() };
                    let plan = Plan::new(&p, Path::new("/"), &options).unwrap();
                    let frames = compose(&plan);
                    // The documented rule for frame `k` of the timeline, worked out here apart
                    // from how the overlay is timed.
                    let (from, to) = ((start * fps).round(), (end * fps).round());
                    let shows: Vec<bool> = (0..plan.frames)
                        .map(|n| {
                            let k = (plan.first + n as i64) as f64;
                            from <= k && k < to
                        })
                        .collect();
                    let blank = shows.iter().position(|s| !s).map(|n| &frames[n]);
                    for (n, frame) in frames.iter().enumerate() {
                        let drawn = match blank {
                            Some(blank) => !Arc::ptr_eq(frame, blank),
                            None => frame.planes[0].data.iter().any(|&y| y > 200),
                        };
                        assert_eq!(
                            drawn,
                            shows[n],
                            "{start}–{end} s at {fps} fps, range {range:?}: frame {n} at {} s",
                            plan.time(n as u64)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_caption_and_a_clip_starting_at_the_same_time_start_on_the_same_frame() {
        // 1.234 s at 30 fps is frame 37.02: both start on frame 37.
        let mut p = captions_only(&[(1.234, 2.0)]);
        p.assets.push(
            serde_json::from_value(json!({"id": "a_img", "kind": "image", "path": "still.png"}))
                .unwrap(),
        );
        p.tracks.insert(
            0,
            serde_json::from_value(json!({"id": "t_v", "kind": "video", "clips": [
                {"id": "c_1", "asset": "a_img", "start": 1.234, "duration": 1.0}
            ]}))
            .unwrap(),
        );
        let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
        let cut = plan
            .runs
            .iter()
            .find(|r| !r.layers.is_empty())
            .map(|r| r.from)
            .unwrap();
        assert_eq!(cut, 37);
        // Composed from the background alone: only the caption tells the frames apart.
        let frames = compose(&plan);
        let caption = (0..frames.len())
            .find(|&n| !Arc::ptr_eq(&frames[n], &frames[0]))
            .unwrap();
        assert_eq!(caption as u64, cut);
    }

    /// A one-frame PNG made with the ffmpeg command from the lavfi filter graph `graph`, in a
    /// folder of this test run. `None` without the command.
    fn png(name: &str, graph: &str) -> Option<PathBuf> {
        let dir = std::env::temp_dir().join(format!("tandemcut-layers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let made = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                graph,
                "-frames:v",
                "1",
            ])
            .arg(&path)
            .output();
        match made {
            Ok(out) if out.status.success() => Some(path),
            Ok(out) => panic!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr)),
            Err(_) => {
                eprintln!("skipped: the ffmpeg command is not installed");
                None
            }
        }
    }

    /// The 320 × 180, 30 fps project of [`captions_only`] on `background`, with `captions`, the
    /// files `assets` as `(id, kind, path)`, and one video track for each list of clips in
    /// `tracks`, in order: the first at the bottom.
    fn layered(
        background: &str,
        captions: &[(f64, f64)],
        assets: &[(&str, &str, &Path)],
        tracks: &[serde_json::Value],
    ) -> Project {
        let mut p = captions_only(captions);
        p.settings.background = Some(background.to_owned());
        for (id, kind, path) in assets {
            p.assets.push(
                serde_json::from_value(
                    json!({"id": id, "kind": kind, "path": path.to_str().unwrap()}),
                )
                .unwrap(),
            );
        }
        for (i, clips) in tracks.iter().enumerate() {
            p.tracks.insert(
                i,
                serde_json::from_value(json!({"id": format!("t_{i}"), "kind": "video",
                    "clips": clips}))
                .unwrap(),
            );
        }
        p
    }

    /// Output frame `n` of `p`, as a frame or a still shows it.
    fn frame_of_project(p: &Project, n: u64) -> Arc<VideoFrame> {
        let plan = Plan::new(p, Path::new("/"), &options()).unwrap();
        compose_at(&plan, &[n], None, &Damage::default())
            .unwrap()
            .pop()
            .unwrap()
    }

    /// The colour of pixel `(x, y)` of an NV12 frame.
    fn colour(frame: &VideoFrame, x: usize, y: usize) -> Yuv {
        let (luma, chroma) = (&frame.planes[0], &frame.planes[1]);
        let at = (y / 2) * chroma.stride + x / 2 * 2;
        Yuv {
            y: luma.data[y * luma.stride + x],
            u: chroma.data[at],
            v: chroma.data[at + 1],
        }
    }

    /// Whether two colours are within `by` of each other in each component.
    fn near(a: Yuv, b: Yuv, by: u8) -> bool {
        a.y.abs_diff(b.y) <= by && a.u.abs_diff(b.u) <= by && a.v.abs_diff(b.v) <= by
    }

    fn rgb(r: u8, g: u8, b: u8) -> Yuv {
        Yuv::from_rgb(r, g, b)
    }

    #[test]
    fn every_picture_track_shows_at_once_the_first_at_the_bottom() {
        let (Some(red), Some(blue)) = (
            png("red.png", "color=c=red:s=64x36,format=rgb24"),
            png("blue.png", "color=c=blue:s=64x36,format=rgb24"),
        ) else {
            return;
        };
        let assets = [
            ("a_red", "image", red.as_path()),
            ("a_blue", "image", blue.as_path()),
        ];
        let full = |asset: &str| {
            json!([{"id": format!("c_{asset}"), "asset": asset,
            "start": 0, "duration": 1.0}])
        };
        let half = |asset: &str| {
            json!([{"id": format!("c_{asset}"), "asset": asset,
            "start": 0, "duration": 1.0, "transform": {"scale": 0.5}}])
        };
        // Blue at half size over red: blue in the middle, red around it.
        let p = layered("#000000", &[], &assets, &[full("a_red"), half("a_blue")]);
        let frame = frame_of_project(&p, 0);
        assert!(near(colour(&frame, 160, 90), rgb(0, 0, 255), 1));
        assert!(near(colour(&frame, 20, 20), rgb(255, 0, 0), 1));
        // The other way round, the whole red picture hides the small blue one.
        let p = layered("#000000", &[], &assets, &[half("a_blue"), full("a_red")]);
        let frame = frame_of_project(&p, 0);
        assert!(near(colour(&frame, 160, 90), rgb(255, 0, 0), 1));
        // Both still decode and draw: neither is a video that hides what is below for sure.
        let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
        assert_eq!(plan.runs[0].layers.len(), 2);
    }

    #[test]
    fn an_image_is_one_decoded_copy_while_any_track_shows_it() {
        let Some(photo) = png("shared.png", "color=c=orange@0.7:s=64x36,format=rgba") else {
            return;
        };
        let copy = photo.with_file_name("shared-copy.png");
        std::fs::copy(&photo, &copy).unwrap();
        // Track 0 shows it from 0 to 1 s and again from 2 s; track 1 from 0.5 to 1 s, smaller;
        // track 2 from 1 to 1.5 s, in two clips. Between 1.5 and 2 s no track shows it.
        let project = |second: &str| {
            layered(
                "#000000",
                &[],
                &[
                    ("a_photo", "image", photo.as_path()),
                    ("a_copy", "image", copy.as_path()),
                ],
                &[
                    json!([
                        {"id": "c_1", "asset": "a_photo", "start": 0, "duration": 1.0},
                        {"id": "c_3", "asset": "a_photo", "start": 2.0, "duration": 0.5}
                    ]),
                    json!([{"id": "c_2", "asset": second, "start": 0.5, "duration": 0.5,
                        "transform": {"scale": 0.5, "x": 0.7}}]),
                    json!([
                        {"id": "c_4", "asset": second, "start": 1.0, "duration": 0.25,
                            "transform": {"scale": 0.4, "x": 0.3}},
                        {"id": "c_5", "asset": second, "start": 1.25, "duration": 0.25,
                            "transform": {"scale": 0.3, "y": 0.2}}
                    ]),
                ],
            )
        };
        let p = project("a_photo");
        let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
        let mut shown: Vec<Vec<Arc<VideoFrame>>> = Vec::new();
        let mut slots: Vec<Option<Slot>> = (0..plan.slots).map(|_| None).collect();
        decode_with(&plan, &mut slots, &Damage::default(), &mut |picture| {
            shown.push(picture.0.into_iter().map(|(frame, _)| frame).collect());
            true
        })
        .unwrap();
        assert_eq!(shown.len(), 75);
        // No image keeps a decoder, with FFmpeg's own copy of the picture, once it is out.
        let held: Vec<_> = slots.iter().flatten().collect();
        assert_eq!(held.len(), 1);
        assert!(held[0].decoder.is_none());
        let first = Arc::clone(&shown[0][0]);
        // While any track shows it, in any clip, every layer shows the first decoded copy.
        for (n, frames) in shown[..45].iter().enumerate() {
            let layers = if (15..30).contains(&n) { 2 } else { 1 };
            assert_eq!(frames.len(), layers, "frame {n}");
            for frame in frames {
                assert!(Arc::ptr_eq(frame, &first), "frame {n}");
            }
        }
        assert!(shown[45..60].iter().all(Vec::is_empty));
        // After none showed it, it is decoded again: the first copy was let go.
        let again = &shown[60][0];
        assert!(!Arc::ptr_eq(again, &first));
        assert!(again.planes == first.planes);
        assert!(shown[60..].iter().all(|f| Arc::ptr_eq(&f[0], again)));
        // The picture is the one a second decode would give: the same as with a copy of the file
        // on the second track, which is decoded on its own.
        let alone = Plan::new(&project("a_copy"), Path::new("/"), &options()).unwrap();
        let (shared, apart) = (rendered(&plan), rendered(&alone));
        for (n, (a, b)) in shared.iter().zip(&apart).enumerate() {
            assert!(a.planes == b.planes, "frame {n}");
        }
    }

    #[test]
    fn an_image_a_lower_track_switches_away_from_is_the_one_a_higher_track_takes() {
        let (Some(x), Some(y)) = (
            png("switch-x.png", "color=c=orange@0.7:s=64x36,format=rgba"),
            png("switch-y.png", "color=c=teal:s=48x48,format=rgba"),
        ) else {
            return;
        };
        // Track 0 shows X, then Y from 1 s; track 1 starts X at 1 s. Then the other way round:
        // the lower track takes X as the higher one switches away from it. Either way, the frame
        // 1 s on is the copy decoded at 0 s.
        for (from, to) in [(0, 1), (1, 0)] {
            let mut tracks = vec![json!([]), json!([])];
            tracks[from] = json!([
                {"id": "c_1", "asset": "a_x", "start": 0, "duration": 1.0},
                {"id": "c_2", "asset": "a_y", "start": 1.0, "duration": 1.0}
            ]);
            tracks[to] = json!([{"id": "c_3", "asset": "a_x", "start": 1.0, "duration": 1.0,
                "transform": {"scale": 0.5}}]);
            let p = layered(
                "#000000",
                &[],
                &[("a_x", "image", x.as_path()), ("a_y", "image", y.as_path())],
                &tracks,
            );
            let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
            let mut shown: Vec<Vec<Arc<VideoFrame>>> = Vec::new();
            let mut slots: Vec<Option<Slot>> = (0..plan.slots).map(|_| None).collect();
            decode_with(&plan, &mut slots, &Damage::default(), &mut |picture| {
                shown.push(picture.0.into_iter().map(|(frame, _)| frame).collect());
                true
            })
            .unwrap();
            assert_eq!(shown.len(), 60);
            let first = Arc::clone(&shown[0][0]);
            let x_at = if to == 1 { 1 } else { 0 };
            for (n, frames) in shown[30..].iter().enumerate() {
                assert_eq!(frames.len(), 2, "frame {n}");
                assert!(
                    Arc::ptr_eq(&frames[x_at], &first),
                    "track {from} to {to}, frame {}",
                    n + 30
                );
            }
        }
    }

    #[test]
    fn a_file_with_more_frames_given_as_an_image_shows_its_first_frame() {
        // Red for a second, then blue: a hand-edited project calling it an image. The render and
        // a frame on its own both show red throughout, from frame 0 or from halfway in.
        let Some(moving) = lavfi_video(
            "red-then-blue.mp4",
            "color=c=red:s=64x36:r=30:d=1[a];color=c=blue:s=64x36:r=30:d=1[b];\
             [a][b]concat=n=2:v=1:a=0",
        ) else {
            return;
        };
        let p = layered(
            "#000000",
            &[],
            &[("a_img", "image", moving.as_path())],
            &[json!([{"id": "c_1", "asset": "a_img", "start": 0, "duration": 2.0}])],
        );
        let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
        let all = rendered(&plan);
        assert_eq!(all.len(), 60);
        let red = rgb(255, 0, 0);
        assert!(near(colour(&all[0], 160, 90), red, 2));
        for (n, frame) in all.iter().enumerate() {
            assert!(frame.planes == all[0].planes, "frame {n} of the render");
        }
        for wanted in [&[45u64, 0][..], &[59][..]] {
            let alone = compose_at(&plan, wanted, None, &Damage::default()).unwrap();
            for (frame, &n) in alone.iter().zip(wanted) {
                assert!(frame.planes == all[0].planes, "frame {n} on its own");
            }
        }
    }

    #[test]
    fn a_transform_scales_moves_and_turns_a_picture_clockwise() {
        // Red over green, square: fitted into 320 × 180 it is 180 × 180 in the middle.
        let Some(halves) = png(
            "halves.png",
            "color=c=red:s=64x32[a];color=c=lime:s=64x32[b];[a][b]vstack,format=rgb24",
        ) else {
            return;
        };
        let background = rgb(0x33, 0x44, 0x55);
        let clip = |transform: serde_json::Value| {
            json!([{"id": "c_1", "asset": "a_img", "start": 0, "duration": 1.0,
                "transform": transform}])
        };
        let assets = [("a_img", "image", halves.as_path())];
        let (red, green) = (rgb(255, 0, 0), rgb(0, 255, 0));

        // Half size, centred at a quarter of the width and height: 90 × 90 around (80, 45).
        let p = layered(
            "#334455",
            &[],
            &assets,
            &[clip(json!({"scale": 0.5, "x": 0.25, "y": 0.25}))],
        );
        let frame = frame_of_project(&p, 0);
        assert!(near(colour(&frame, 80, 20), red, 1));
        assert!(near(colour(&frame, 80, 70), green, 1));
        assert!(near(colour(&frame, 140, 45), background, 1));
        assert!(near(colour(&frame, 240, 135), background, 1));
        // Its edges, 35 and 125 across, cut through a 2 × 2 chroma block: the colours are whole
        // a block away from them.
        assert!(near(colour(&frame, 33, 20), background, 1));
        assert!(near(colour(&frame, 37, 20), red, 1));
        assert!(near(colour(&frame, 122, 70), green, 1));
        assert!(near(colour(&frame, 127, 70), background, 1));
        // On the edge itself, luma is whole on either side; the shared chroma is half and half.
        let edge = colour(&frame, 34, 20);
        assert_eq!(edge.y, background.y);
        assert!(
            edge.v
                .abs_diff(((u16::from(background.v) + u16::from(red.v)) / 2) as u8)
                <= 1
        );

        // A quarter turn clockwise: the top half (red) goes to the right, the bottom to the left.
        let p = layered("#334455", &[], &assets, &[clip(json!({"rotation": 90}))]);
        let frame = frame_of_project(&p, 0);
        assert!(near(colour(&frame, 200, 90), red, 1));
        assert!(near(colour(&frame, 120, 90), green, 1));
        assert!(near(colour(&frame, 20, 90), background, 1));
    }

    #[test]
    fn opacity_and_an_images_own_alpha_blend_it_over_what_is_below() {
        let (Some(white), Some(half), Some(clear)) = (
            png("white.png", "color=c=white:s=64x36,format=rgb24"),
            png("half-white.png", "color=c=white@0.5:s=64x36,format=rgba"),
            png("clear.png", "color=c=white@0.0:s=64x36,format=rgba"),
        ) else {
            return;
        };
        let clip = |asset: &str, opacity: f64| {
            json!([{"id": format!("c_{asset}"), "asset": asset, "start": 0,
                "duration": 1.0, "opacity": opacity}])
        };
        let assets = [
            ("a_white", "image", white.as_path()),
            ("a_half", "image", half.as_path()),
            ("a_clear", "image", clear.as_path()),
        ];
        // White (Y 235) at half opacity on black (Y 16): 125.5, so 126, within 1 for rounding.
        let p = layered("#000000", &[], &assets, &[clip("a_white", 0.5)]);
        let at = colour(&frame_of_project(&p, 0), 100, 100);
        assert!(
            near(
                at,
                Yuv {
                    y: 126,
                    u: 128,
                    v: 128
                },
                1
            ),
            "{at:?}"
        );
        // White with alpha 127 of 255 in the file: 16 + 219 × 127 / 255 = 125.07.
        let p = layered("#000000", &[], &assets, &[clip("a_half", 1.0)]);
        let at = colour(&frame_of_project(&p, 0), 100, 100);
        assert!(
            near(
                at,
                Yuv {
                    y: 125,
                    u: 128,
                    v: 128
                },
                1
            ),
            "{at:?}"
        );
        // Both: a quarter of white, about. And a picture with no alpha at all shows nothing.
        let p = layered("#000000", &[], &assets, &[clip("a_half", 0.5)]);
        let at = colour(&frame_of_project(&p, 0), 100, 100);
        assert!(
            near(
                at,
                Yuv {
                    y: 71,
                    u: 128,
                    v: 128
                },
                1
            ),
            "{at:?}"
        );
        let p = layered(
            "#000000",
            &[],
            &assets,
            &[clip("a_white", 1.0), clip("a_clear", 1.0)],
        );
        let at = colour(&frame_of_project(&p, 0), 100, 100);
        assert_eq!(at, rgb(255, 255, 255));
    }

    #[test]
    fn captions_are_drawn_over_every_layer() {
        let (Some(red), Some(blue)) = (
            png("red-captions.png", "color=c=red:s=64x36,format=rgb24"),
            png("blue-captions.png", "color=c=blue:s=64x36,format=rgb24"),
        ) else {
            return;
        };
        let assets = [
            ("a_red", "image", red.as_path()),
            ("a_blue", "image", blue.as_path()),
        ];
        let p = layered(
            "#000000",
            &[(0.0, 0.5)],
            &assets,
            &[
                json!([{"id": "c_1", "asset": "a_red", "start": 0, "duration": 1.0}]),
                json!([{"id": "c_2", "asset": "a_blue", "start": 0, "duration": 1.0,
                    "transform": {"scale": 0.8, "y": 0.6}}]),
            ],
        );
        let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
        let [with, without] = compose_at(&plan, &[0, 20], None, &Damage::default())
            .unwrap()
            .try_into()
            .unwrap();
        // The caption's white letters show over the layers; without it the same frame is the
        // layers alone.
        let white = with.planes[0].data.iter().filter(|&&y| y > 200).count();
        assert!(white > 50, "{white} white pixels");
        assert!(!without.planes[0].data.iter().any(|&y| y > 200));
        assert!(near(colour(&without, 160, 110), rgb(0, 0, 255), 1));
        assert!(near(colour(&with, 4, 4), rgb(255, 0, 0), 1));
    }

    #[test]
    fn a_video_that_covers_the_frame_hides_the_tracks_below_it() {
        let mut p = layered(
            "#000000",
            &[],
            &[
                ("a_img", "image", Path::new("still.png")),
                ("a_v", "video", Path::new("talk.mp4")),
            ],
            &[
                json!([{"id": "c_1", "asset": "a_img", "start": 0, "duration": 3.0}]),
                json!([{"id": "c_2", "asset": "a_v", "start": 1.0, "in": 0, "out": 1.0}]),
            ],
        );
        let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
        let layers: Vec<(u64, u64, Vec<usize>)> = plan
            .runs
            .iter()
            .map(|r| (r.from, r.to, r.layers.iter().map(|l| l.track).collect()))
            .collect();
        // The video, plain and filling the frame, is the only layer while it shows.
        assert_eq!(
            layers,
            [(0, 30, vec![0]), (30, 60, vec![1]), (60, 90, vec![0])]
        );
        // Made smaller or see-through, it no longer hides the picture; at opacity 0 it is gone.
        for (set, want) in [
            (json!({"transform": {"scale": 0.5}}), vec![0, 1]),
            (json!({"opacity": 0.5}), vec![0, 1]),
            (json!({"opacity": 0.0}), vec![0]),
            (json!({"framing": "fit"}), vec![0, 1]),
        ] {
            let mut clip = serde_json::to_value(&p.tracks[1].clips()[0]).unwrap();
            for (k, v) in set.as_object().unwrap() {
                clip[k] = v.clone();
            }
            let mut q = p.clone();
            q.tracks[1] =
                serde_json::from_value(json!({"id": "t_1", "kind": "video", "clips": [clip]}))
                    .unwrap();
            let plan = Plan::new(&q, Path::new("/"), &options()).unwrap();
            let tracks: Vec<usize> = plan
                .run(45)
                .unwrap()
                .layers
                .iter()
                .map(|l| l.track)
                .collect();
            assert_eq!(tracks, want, "{set}");
        }
        // A track with nothing on it changes nothing.
        p.tracks.insert(
            2,
            serde_json::from_value(json!({"id": "t_2", "kind": "video", "clips": []})).unwrap(),
        );
        assert_eq!(
            Plan::new(&p, Path::new("/"), &options()).unwrap().runs,
            plan.runs
        );
    }

    #[test]
    fn a_lone_plain_video_frame_takes_the_single_clip_path() {
        // 640 × 360 on 320 × 180: halved, which the framer does on whole, even pixels.
        let Some(path) = source("plain.mp4", "640x360", 25, 1) else {
            return;
        };
        let p = layered(
            "#000000",
            &[],
            &[("a_v", "video", path.as_path())],
            &[json!([{"id": "c_1", "asset": "a_v", "start": 0, "in": 0, "out": 1.0}])],
        );
        let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
        let frame = VideoDecoder::open(&path, plan.runs[0].layers[0].options(1))
            .unwrap()
            .seek(0.0)
            .unwrap()
            .unwrap();
        let frame = Arc::new(frame);
        let mut composer = Composer::new(&plan, None).unwrap();
        let plain = composer
            .frame(Picture(vec![(
                Arc::clone(&frame),
                Look::plain(Framing::Fill),
            )]))
            .unwrap();
        // Exactly what the framer makes of it: scaled in NV12, nothing blended.
        let framed = Framer::new(320, 180, plan.background)
            .unwrap()
            .place(&frame, Framing::Fill)
            .unwrap();
        assert_eq!(plain.planes, framed.planes);
        // A frame of the output's own size goes on as it is, not copied.
        let full = Arc::new(framed);
        let same = composer
            .frame(Picture(vec![(
                Arc::clone(&full),
                Look::plain(Framing::Fill),
            )]))
            .unwrap();
        assert!(Arc::ptr_eq(&same, &full));
        // Barely see-through, it is blended: the layered path, close to the same picture.
        let faint = Look {
            opacity: 0.999,
            ..Look::plain(Framing::Fill)
        };
        let blended = composer
            .frame(Picture(vec![(Arc::clone(&frame), faint)]))
            .unwrap();
        assert_ne!(blended.planes, plain.planes);
        let differ = blended.planes[0]
            .data
            .iter()
            .zip(&plain.planes[0].data)
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum::<u64>() as f64
            / blended.planes[0].data.len() as f64;
        assert!(differ < 3.0, "luma differs by {differ} on average");
    }

    #[test]
    fn a_picture_stays_in_place_when_another_layer_comes_and_goes() {
        // A second of captions only, which the composer here leaves off.
        let plan = Plan::new(
            &layered("#000000", &[(0.0, 1.0)], &[], &[]),
            Path::new("/"),
            &options(),
        )
        .unwrap();
        assert_eq!((plan.width, plan.height), (320, 180));
        // A smooth picture, so the two paths' filters (bicubic and bilinear) differ little.
        let picture = |w: u32, h: u32| {
            let (wu, hu) = (w as usize, h as usize);
            let luma = (0..hu)
                .flat_map(|y| (0..wu).map(move |x| (16 + x * 150 / wu + y * 60 / hu) as u8))
                .collect();
            let chroma = (0..hu.div_ceil(2))
                .flat_map(|j| {
                    (0..wu.div_ceil(2))
                        .flat_map(move |i| [(64 + i * 256 / wu) as u8, (192 - j * 256 / hu) as u8])
                })
                .collect();
            Arc::new(VideoFrame {
                pts: 0.0,
                width: w,
                height: h,
                format: PixelFormat::Nv12,
                planes: vec![
                    Plane {
                        data: luma,
                        stride: wu,
                    },
                    Plane {
                        data: chroma,
                        stride: wu.div_ceil(2) * 2,
                    },
                ],
            })
        };
        // A small white logo in the bottom-right corner: 18 × 18 around (304, 171).
        let logo = Arc::new(VideoFrame {
            pts: 0.0,
            width: 4,
            height: 4,
            format: PixelFormat::Rgba,
            planes: vec![Plane {
                data: vec![255; 64],
                stride: 16,
            }],
        });
        let corner = Look {
            scale: 0.1,
            x: 0.95,
            y: 0.95,
            ..Look::plain(Framing::Fit)
        };
        // The PSNR of luma and chroma above row 150, where the logo is not.
        let psnr = |a: &VideoFrame, b: &VideoFrame| {
            let (mut sum, mut count) = (0.0, 0.0);
            for (plane, n) in [(0, 150), (1, 75)] {
                let (p, q) = (&a.planes[plane], &b.planes[plane]);
                for r in 0..n {
                    let row = |p: &Plane| p.data[r * p.stride..][..320].to_vec();
                    for (x, y) in row(p).into_iter().zip(row(q)) {
                        sum += (f64::from(x) - f64::from(y)).powi(2);
                        count += 1.0;
                    }
                }
            }
            if sum == 0.0 {
                f64::INFINITY
            } else {
                10.0 * (255.0f64.powi(2) / (sum / count)).log10()
            }
        };
        for (size, framing, framer) in [
            // A phone clip held upright, and a 4:3 one filled (cropped from row 22.5): composed.
            ((180, 320), Framing::Fill, false),
            ((180, 320), Framing::Fit, false),
            ((240, 180), Framing::Fill, false),
            ((179, 99), Framing::Fill, false),
            // Halved, fitted at two thirds, or a 16:9 band from row 4: the framer's own picture.
            ((640, 360), Framing::Fill, true),
            ((480, 270), Framing::Fit, true),
            ((480, 278), Framing::Fill, true),
        ] {
            let frame = picture(size.0, size.1);
            let mut composer = Composer::new(&plan, None).unwrap();
            let alone = composer
                .frame(Picture(vec![(Arc::clone(&frame), Look::plain(framing))]))
                .unwrap();
            let with_logo = composer
                .frame(Picture(vec![
                    (Arc::clone(&frame), Look::plain(framing)),
                    (Arc::clone(&logo), corner),
                ]))
                .unwrap();
            assert_ne!(alone.planes, with_logo.planes, "{size:?}: the logo shows");
            let framed = Framer::new(320, 180, plan.background)
                .unwrap()
                .place(&frame, framing)
                .unwrap();
            let db = psnr(&alone, &with_logo);
            if framer {
                // Byte for byte as before #22; with the logo only the filter changes.
                assert_eq!(alone.planes, framed.planes, "{size:?} {framing:?}");
                assert!(db >= 40.0, "{size:?} {framing:?}: {db:.1} dB");
            } else {
                // Composed both times: the picture does not move at all.
                assert_eq!(db, f64::INFINITY, "{size:?} {framing:?}: {db:.1} dB");
            }
        }
    }

    #[test]
    fn an_image_made_ready_is_let_go_on_the_first_frame_without_it() {
        // On either engine: the CPU's image made ready, the GPU's layer textures.
        let mut engines = vec![Engine::Cpu];
        if crate::gpu::tests::has_gpu_or_skip() {
            engines.push(Engine::Gpu);
        }
        for engine in engines {
            an_image_is_let_go_on(engine);
        }
    }

    fn an_image_is_let_go_on(engine: Engine) {
        let plan = Plan::new(
            &layered("#000000", &[(0.0, 1.0)], &[], &[]),
            Path::new("/"),
            &RenderOptions {
                engine: Some(engine),
                ..options()
            },
        )
        .unwrap();
        assert_eq!((plan.width, plan.height), (320, 180));
        let photo = Arc::new(VideoFrame {
            pts: 0.0,
            width: 64,
            height: 48,
            format: PixelFormat::Rgba,
            planes: vec![Plane {
                data: vec![200; 64 * 48 * 4],
                stride: 64 * 4,
            }],
        });
        // The output's own size: the single-clip path.
        let video = Arc::new(VideoFrame {
            pts: 0.0,
            width: 320,
            height: 180,
            format: PixelFormat::Nv12,
            planes: vec![
                Plane {
                    data: vec![16; 320 * 180],
                    stride: 320,
                },
                Plane {
                    data: vec![128; 320 * 90],
                    stride: 320,
                },
            ],
        });
        let small = Look {
            scale: 0.5,
            ..Look::plain(Framing::Fit)
        };
        let mut composer = Composer::new(&plan, None).unwrap();
        for gone in [
            Picture(Vec::new()),
            Picture(vec![(Arc::clone(&video), Look::plain(Framing::Fill))]),
        ] {
            composer
                .frame(Picture(vec![(Arc::clone(&photo), small)]))
                .unwrap();
            assert_eq!(composer.compositor.images_held(), 1, "{engine:?}");
            assert!(composer.last_layers.is_some());
            composer.frame(gone).unwrap();
            assert_eq!(composer.compositor.images_held(), 0, "{engine:?}");
            assert!(composer.last_layers.is_none());
            // Nothing else holds the decoded photo either.
            assert_eq!(Arc::strong_count(&photo), 1, "{engine:?}");
        }
    }

    #[test]
    fn a_picture_too_large_for_the_gpu_is_refused_before_anything_is_decoded() {
        if !crate::gpu::tests::has_gpu_or_skip() {
            return;
        }
        let side = crate::gpu::adapter().unwrap().capacity.max_picture_side() + 2;
        let (Some(strip), Some(badge)) = (
            png("strip-too-wide.png", &format!("color=c=red:s={side}x2")),
            png("badge-fits.png", "color=c=yellow:s=80x40"),
        ) else {
            return;
        };
        let project = |image: &Path| {
            layered(
                "#000000",
                &[],
                &[("a_img", "image", image)],
                &[json!([{"id": "c_1", "asset": "a_img", "start": 0.0, "duration": 1.0}])],
            )
        };
        let on_gpu = RenderOptions {
            engine: Some(Engine::Gpu),
            ..options()
        };

        let p = project(&strip);
        let error = Plan::new(&p, Path::new("/"), &on_gpu)
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("cannot render on the GPU: the image "),
            "{error}"
        );
        assert!(
            error.contains(&format!("a {side}×2 picture does not fit in a texture")),
            "{error}"
        );
        assert!(error.ends_with("use --engine cpu"), "{error}");
        // With no engine asked for, the render goes to the CPU, with why.
        let plan = Plan::new(&p, Path::new("/"), &RenderOptions::new("out.mp4")).unwrap();
        assert_eq!(plan.engine, Engine::Cpu);
        let (engine, note) = default_engine(&p, Path::new("/"), None);
        assert_eq!(engine, Engine::Cpu);
        assert!(note.is_some_and(|n| n.ends_with("composing the layers on the CPU")));
        assert!(gpu_refuses(&p, Path::new("/"), None).is_some_and(|why| why.contains("strip")));

        let p = project(&badge);
        assert_eq!(gpu_refuses(&p, Path::new("/"), None), None);
        assert_eq!(
            Plan::new(&p, Path::new("/"), &on_gpu).unwrap().engine,
            Engine::Gpu
        );
    }

    #[test]
    fn a_gpu_whose_device_does_not_start_leaves_the_render_to_the_cpu_with_why() {
        let gpu = (Engine::Gpu, None);
        assert_eq!(falls_back(gpu.clone(), || Ok(())), (Engine::Gpu, None));
        assert_eq!(
            falls_back(
                gpu,
                || Err("the GPU M1 did not start: out of memory".into())
            ),
            (
                Engine::Cpu,
                Some(
                    "the GPU M1 did not start: out of memory; composing the layers on the CPU"
                        .into()
                )
            )
        );
        // A render already going to the CPU starts no device.
        let cpu = (Engine::Cpu, Some("no GPU found".to_string()));
        assert_eq!(
            falls_back(cpu.clone(), || panic!("no device starts for the CPU")),
            cpu
        );
    }

    #[test]
    fn a_file_named_png_that_is_not_a_picture_fails_as_it_is_decoded_on_every_engine() {
        // Words saved as `.png` probe as a 0×0 image: not a picture too large for the GPU, but
        // one that cannot be decoded, which each engine says the same way (#140).
        struct Gone(std::path::PathBuf);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = std::env::temp_dir().join(format!("tandemcut-not-png-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _gone = Gone(dir.clone());
        let fake = dir.join("not-a-picture.png");
        std::fs::write(&fake, "these are words, not a picture\n").unwrap();
        let p = layered(
            "#000000",
            &[],
            &[("a_img", "image", &fake)],
            &[json!([{"id": "c_1", "asset": "a_img", "start": 0.0, "duration": 1.0}])],
        );
        let mut engines = vec![Some(Engine::Cpu), None];
        if crate::gpu::tests::has_gpu_or_skip() {
            assert_eq!(gpu_refuses(&p, Path::new("/"), None), None);
            engines.push(Some(Engine::Gpu));
        }
        for engine in engines {
            let options = RenderOptions {
                engine,
                ..RenderOptions::new(dir.join("out.mp4"))
            };
            let error = render(&p, Path::new("/"), &options, |_| {})
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("not-a-picture.png: part of the picture cannot be decoded"),
                "{engine:?}: {error}"
            );
        }
    }

    #[test]
    fn an_image_tracks_decoded_image_goes_on_the_first_frame_without_it() {
        let (Some(wide), Some(square), Some(badge)) = (
            source("wide-slots.mp4", "640x360", 30, 2),
            source("square-slots.mp4", "240x240", 30, 2),
            png("badge-slots.png", "color=c=yellow@0.6:s=80x40,format=rgba"),
        ) else {
            return;
        };
        // A video all along, an image over it for the first half second, then another video
        // filling the frame, which covers the first.
        let p = layered(
            "#000000",
            &[],
            &[
                ("a_wide", "video", wide.as_path()),
                ("a_square", "video", square.as_path()),
                ("a_badge", "image", badge.as_path()),
            ],
            &[
                json!([{"id": "c_1", "asset": "a_wide", "start": 0.0, "in": 0.0, "out": 1.0}]),
                json!([{"id": "c_2", "asset": "a_badge", "start": 0.0, "duration": 0.5,
                    "transform": {"scale": 0.5}}]),
                json!([{"id": "c_3", "asset": "a_square", "start": 0.5, "in": 0.0, "out": 0.5}]),
            ],
        );
        let plan = Plan::new(&p, Path::new("/"), &RenderOptions::new("out.mp4")).unwrap();
        let without = plan
            .runs
            .iter()
            .find(|r| r.layers.iter().all(|l| l.track == 2))
            .unwrap()
            .from;
        assert!(without > 0);
        let mut slots: Vec<Option<Slot>> = (0..plan.slots).map(|_| None).collect();
        let (mut n, mut layers) = (0, Vec::new());
        // Stops on the first frame without the image, where the cover hides the first video.
        decode_with(&plan, &mut slots, &Damage::default(), &mut |picture| {
            layers.push(picture.0.len());
            n += 1;
            n <= without
        })
        .unwrap();
        assert_eq!(layers.len() as u64, without + 1);
        assert_eq!(layers.last(), Some(&1));
        assert!(layers[..without as usize].iter().all(|&l| l == 2));
        assert!(slots[2].is_none(), "the image track still holds its image");
        // The covered video keeps its decoder, though no layer of the run shows it.
        assert!(slots[0].as_ref().is_some_and(|s| !s.image));
        assert!(slots[4].as_ref().is_some_and(|s| !s.image));
    }

    /// Videos and an image with alpha in three tracks, each placed its own way, with captions
    /// over them: what the layered tests compose. `None` without the ffmpeg command. Made once:
    /// tests that run at once read the same files.
    fn three_layers() -> Option<Project> {
        static MADE: std::sync::OnceLock<Option<Project>> = std::sync::OnceLock::new();
        MADE.get_or_init(make_three_layers).clone()
    }

    fn make_three_layers() -> Option<Project> {
        // The badge is yellow at alpha 0.6 with a red square, also at 0.6: `drawbox` keeps the
        // picture's alpha and changes only the colour.
        let (Some(wide), Some(square), Some(badge)) = (
            source("wide-layers.mp4", "640x360", 30, 3),
            source("square-layers.mp4", "240x240", 25, 2),
            png(
                "badge.png",
                "color=c=yellow@0.6:s=80x40,format=rgba,drawbox=x=10:y=10:w=20:h=20:c=red:t=fill",
            ),
        ) else {
            return None;
        };
        // A video all along, an image with alpha over part of it, turned and moved, and another
        // video, small and see-through, over both for a while; then a cut on the bottom track.
        let mut p = layered(
            "#102030",
            &[(0.3, 1.2)],
            &[
                ("a_wide", "video", wide.as_path()),
                ("a_square", "video", square.as_path()),
                ("a_badge", "image", badge.as_path()),
            ],
            &[
                json!([
                    {"id": "c_1", "asset": "a_wide", "start": 0.0, "in": 0.2, "out": 1.7},
                    {"id": "c_2", "asset": "a_wide", "start": 1.5, "in": 2.0, "out": 2.5}
                ]),
                json!([{"id": "c_3", "asset": "a_badge", "start": 0.5, "duration": 1.0,
                    "transform": {"scale": 0.5, "x": 0.3, "y": 0.3, "rotation": 15}}]),
                json!([{"id": "c_4", "asset": "a_square", "start": 1.0, "in": 0.3, "out": 1.1,
                    "framing": "fit", "opacity": 0.8,
                    "transform": {"scale": 0.4, "x": 0.75, "y": 0.6}}]),
            ],
        );
        p.settings.fps = 24.0;
        Some(p)
    }

    #[test]
    fn layers_streamed_are_the_layers_a_frame_on_its_own_shows() {
        let Some(p) = three_layers() else {
            return;
        };
        let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
        assert!(plan.runs.iter().any(|r| r.layers.len() == 3));
        let all = rendered(&plan);
        assert_eq!(all.len() as u64, plan.frames);
        let forward: Vec<u64> = (0..plan.frames).collect();
        let scattered = [30, 5, 47, 12, 0, 40, 26];
        for wanted in [&forward[..], &scattered[..]] {
            let alone = compose_at(&plan, wanted, None, &Damage::default()).unwrap();
            for (frame, &n) in alone.iter().zip(wanted) {
                assert!(
                    frame.planes == all[n as usize].planes,
                    "frame {n} at {} s differs from the render's",
                    plan.time(n)
                );
            }
        }
        // The layers do show: the badge's red square, the small video's place.
        assert_ne!(all[10].planes, all[14].planes);
        assert_ne!(all[30].planes, all[22].planes);
    }
    /// Every frame of `plan`, decoded and composed as `run` streams them: pushed in, and taken
    /// as they are done.
    fn streamed(plan: &Plan) -> Vec<Arc<VideoFrame>> {
        let library = plan.subtitles.library().unwrap();
        let mut composer = Composer::new(plan, library.as_ref()).unwrap();
        let mut frames = Vec::new();
        decode(plan, &Damage::default(), &mut |picture| {
            frames.extend(composer.push(picture).unwrap());
            true
        })
        .unwrap();
        frames.extend(composer.finish().unwrap());
        frames
    }

    #[test]
    fn the_gpu_engine_streams_the_frames_of_the_cpu_engine() {
        if !crate::gpu::tests::has_gpu_or_skip() {
            return;
        }
        let Some(p) = three_layers() else {
            return;
        };
        let cpu = rendered(&Plan::new(&p, Path::new("/"), &options()).unwrap());
        let on_gpu = RenderOptions {
            engine: Some(Engine::Gpu),
            ..options()
        };
        let plan = Plan::new(&p, Path::new("/"), &on_gpu).unwrap();
        let gpu = streamed(&plan);
        assert_eq!(gpu.len(), cpu.len());
        for (n, (cpu, gpu)) in cpu.iter().zip(&gpu).enumerate() {
            crate::gpu::tests::assert_close(cpu, gpu, &format!("frame {n}"));
        }
        // Frame by frame, and on its own, the GPU gives the frames it streams.
        let one_by_one = rendered(&plan);
        let wanted = [30, 5, 47, 12, 0, 40, 26];
        let alone = compose_at(&plan, &wanted, None, &Damage::default()).unwrap();
        for (frame, &n) in alone.iter().zip(&wanted) {
            assert!(frame.planes == gpu[n as usize].planes, "frame {n} alone");
            assert!(
                one_by_one[n as usize].planes == gpu[n as usize].planes,
                "frame {n}"
            );
        }
    }

    #[test]
    fn the_cpu_engine_streams_each_frame_as_it_is_pushed() {
        let Some(p) = three_layers() else {
            return;
        };
        let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
        let library = plan.subtitles.library().unwrap();
        let mut composer = Composer::new(&plan, library.as_ref()).unwrap();
        let mut pushed = 0;
        decode(&plan, &Damage::default(), &mut |picture| {
            assert_eq!(composer.push(picture).unwrap().len(), 1);
            pushed += 1;
            true
        })
        .unwrap();
        assert!(composer.finish().unwrap().is_empty());
        assert_eq!(pushed, plan.frames);
    }

    #[test]
    fn asking_for_the_gpu_without_one_fails_before_anything_is_decoded() {
        if crate::gpu::shared().is_ok() {
            return;
        }
        let p = captions_only(&[(0.0, 1.0)]);
        let on_gpu = RenderOptions {
            engine: Some(Engine::Gpu),
            ..options()
        };
        let error = Plan::new(&p, Path::new("/"), &on_gpu).unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("cannot render on the GPU: no GPU adapter"),
            "{error}"
        );
        assert!(error.to_string().ends_with("use --engine cpu"), "{error}");
        assert_eq!(
            default_engine(&p, Path::new("/"), None),
            (
                Engine::Cpu,
                Some("no GPU found; composing the layers on the CPU".to_string())
            )
        );
    }

    /// A video of one `colour` (as FFmpeg names colours), `seconds` long at 30 fps and 64 × 36,
    /// made with the `ffmpeg` command in a folder of this test run. `None` without the command.
    fn solid(name: &str, colour: &str, seconds: u32) -> Option<PathBuf> {
        lavfi_video(name, &format!("color=c={colour}:s=64x36:r=30:d={seconds}"))
    }

    /// A video made by the ffmpeg command from a lavfi `graph`; `None` without the command.
    /// Each call writes its own file: tests run in parallel, and two that both asked for
    /// `red.mp4` in one folder had one rewrite the file while the other was reading it.
    fn lavfi_video(name: &str, graph: &str) -> Option<PathBuf> {
        static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tandemcut-fades-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{n}-{name}"));
        let made = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                graph,
            ])
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(&path)
            .output();
        match made {
            Ok(out) if out.status.success() => Some(path),
            Ok(out) => panic!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr)),
            Err(_) => {
                eprintln!("skipped: the ffmpeg command is not installed");
                None
            }
        }
    }

    /// `a` and `b` mixed `x` of `b`, rounded, in each component.
    fn mixed(a: Yuv, b: Yuv, x: f64) -> Yuv {
        let mix = |a: u8, b: u8| (f64::from(a) * (1.0 - x) + f64::from(b) * x).round() as u8;
        Yuv {
            y: mix(a.y, b.y),
            u: mix(a.u, b.u),
            v: mix(a.v, b.v),
        }
    }

    /// Every frame of `plan` as the render shows it, checked to be what a frame on its own shows.
    fn rendered_and_alone(plan: &Plan) -> Vec<Arc<VideoFrame>> {
        let all = rendered(plan);
        let wanted: Vec<u64> = (0..plan.frames).collect();
        let alone = compose_at(plan, &wanted, None, &Damage::default()).unwrap();
        for (n, (a, b)) in all.iter().zip(&alone).enumerate() {
            assert!(a.planes == b.planes, "frame {n} differs on its own");
        }
        all
    }

    #[test]
    fn a_fade_shows_what_is_below_on_a_straight_line_on_the_frame_clock() {
        let Some(red) = solid("red.mp4", "red", 3) else {
            return;
        };
        let p = layered(
            "#000000",
            &[],
            &[("a_red", "video", red.as_path())],
            &[
                json!([{"id": "c_1", "asset": "a_red", "start": 0, "in": 0, "out": 2,
                "fade_in": 1.0, "fade_out": 0.5}]),
            ],
        );
        let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
        // Steady from 1 s up to 1.5 s, where the fades end and start: only there does the video
        // hide what is below it.
        let runs: Vec<(u64, u64, bool)> = plan
            .runs
            .iter()
            .map(|r| (r.from, r.to, r.layers[0].steady))
            .collect();
        assert_eq!(runs, [(0, 30, false), (30, 46, true), (46, 60, false)]);

        let frames = rendered_and_alone(&plan);
        let black = rgb(0, 0, 0);
        let full = colour(&frames[35], 32, 18);
        let at = |n: usize| colour(&frames[n], 32, 18);
        // 0 at the clip's first frame, half way at 0.5 s, all of it from 1 s.
        assert!(near(at(0), black, 1), "{:?}", at(0));
        assert!(near(at(15), mixed(black, full, 0.5), 1), "{:?}", at(15));
        assert!(near(at(30), full, 0), "{:?}", at(30));
        // Out over the last 0.5 s, to 0 at the clip's end: at 1.7333 s, 8/15 of it shows.
        assert!(near(at(45), full, 0), "{:?}", at(45));
        assert!(
            near(at(52), mixed(black, full, 8.0 / 15.0), 1),
            "{:?}",
            at(52)
        );
        assert!(
            near(at(59), mixed(black, full, 1.0 / 15.0), 1),
            "{:?}",
            at(59)
        );
    }

    #[test]
    fn a_transition_cross_fades_two_clips_of_a_track_without_showing_what_is_below() {
        let (Some(red), Some(blue)) = (solid("red.mp4", "red", 3), solid("blue.mp4", "blue", 3))
        else {
            return;
        };
        // Red to 2 s; blue from 1.5 s with a 0.5 s transition, over a green background.
        let p = layered(
            "#00FF00",
            &[],
            &[
                ("a_red", "video", red.as_path()),
                ("a_blue", "video", blue.as_path()),
            ],
            &[json!([
                {"id": "c_1", "asset": "a_red", "start": 0, "in": 0, "out": 2},
                {"id": "c_2", "asset": "a_blue", "start": 1.5, "in": 0, "out": 2,
                 "transition_in": {"type": "fade", "duration": 0.5}},
                {"id": "c_3", "asset": "a_red", "start": 3.5, "in": 0, "out": 1}
            ])],
        );
        let plan = Plan::new(&p, Path::new("/"), &options()).unwrap();
        // Both clips of the track show while they overlap, each from a decoder of its own. At
        // 1.5 s red still shows whole, so that frame is a run of its own. The cut after that
        // stays in blue's decoder: only a cross-fade takes the other one.
        let slots: Vec<(u64, u64, Vec<usize>)> = plan
            .runs
            .iter()
            .map(|r| (r.from, r.to, r.layers.iter().map(|l| l.slot).collect()))
            .collect();
        assert_eq!(
            slots,
            [
                (0, 45, vec![0]),
                (45, 46, vec![0, 1]),
                (46, 60, vec![0, 1]),
                (60, 105, vec![1]),
                (105, 135, vec![1])
            ]
        );

        let frames = rendered_and_alone(&plan);
        let at = |n: usize| colour(&frames[n], 32, 18);
        let (red, blue) = (at(30), at(80));
        // 0 % at 1.5 s, 50 % at 1.75 s (between frames 52 and 53), 100 % from 2 s.
        assert!(near(at(45), red, 1), "{:?}", at(45));
        for n in 46..60 {
            let x = (n as f64 / 30.0 - 1.5) / 0.5;
            assert!(
                near(at(n), mixed(red, blue, x), 1),
                "frame {n}: {:?}",
                at(n)
            );
        }
        assert!(near(at(60), blue, 0), "{:?}", at(60));
        assert!(near(at(120), red, 0), "{:?}", at(120));
    }

    #[test]
    fn clips_on_cuts_keep_one_decoder_and_fades_last_at_most_the_clip() {
        let p = layered(
            "#000000",
            &[],
            &[("a_talk", "video", Path::new("talk.mov"))],
            &[json!([
                {"id": "c_1", "asset": "a_talk", "start": 0, "in": 0, "out": 2, "fade_in": 5},
                {"id": "c_2", "asset": "a_talk", "start": 2, "in": 2, "out": 4},
                {"id": "c_3", "asset": "a_talk", "start": 3.5, "in": 4, "out": 6,
                 "transition_in": {"type": "fade", "duration": 0.5}},
                {"id": "c_4", "asset": "a_talk", "start": 5.5, "in": 6, "out": 7}
            ])],
        );
        let track = &p.tracks[0];
        let clips = picture_clips(&p, Path::new("/"), track, 0);
        let slots: Vec<usize> = clips.iter().map(|c| c.2.slot).collect();
        assert_eq!(slots, [0, 0, 1, 1]);
        // A 5 s fade on a 2 s clip reaches full picture at its end, as its sound does.
        let first = &clips[0].2;
        assert_eq!(first.fade_in, 2.0);
        assert!((first.weight(1.0) - 0.5).abs() < 1e-9);
        // A fade in and a fade out that overlap multiply, as the sound's gains do.
        let mut both = first.clone();
        both.fade_out = 2.0;
        assert!((both.weight(1.0) - 0.25).abs() < 1e-9);
    }

    /// The golden frames of #29: a 16:9 source, red with a blue band on its left eighth and a
    /// green one on its right eighth, in each size preset, filled and fitted, over a yellow
    /// background. `fill` covers the frame and crops the middle; `fit` shows the whole picture,
    /// with the background in the bars.
    #[test]
    fn a_wide_source_fills_or_fits_each_size_preset() {
        let Some(wide) = lavfi_video(
            "wide-bands.mp4",
            "color=c=red:s=320x180:r=30:d=1,\
             drawbox=x=0:y=0:w=40:h=180:color=blue:t=fill,\
             drawbox=x=280:y=0:w=40:h=180:color=lime:t=fill",
        ) else {
            return;
        };
        // The ffmpeg command encodes the source with the BT.601 matrix, which the render keeps
        // (D3); the background is BT.709.
        let bt601 = |y, u, v| Yuv { y, u, v };
        let (red, blue, green, yellow) = (
            bt601(81, 90, 240),
            bt601(41, 240, 110),
            bt601(145, 54, 34),
            rgb(255, 255, 0),
        );
        for preset in [Preset::Vertical, Preset::Horizontal, Preset::Square] {
            let (width, height) = preset.size();
            for framing in ["fill", "fit"] {
                let mut p = layered(
                    "#FFFF00",
                    &[],
                    &[("a_wide", "video", wide.as_path())],
                    &[
                        json!([{"id": "c_1", "asset": "a_wide", "start": 0, "in": 0, "out": 1,
                              "framing": framing}]),
                    ],
                );
                p.settings.width = width;
                p.settings.height = height;
                let frame = frame_of_project(&p, 0);
                assert_eq!((frame.width, frame.height), (width, height));
                let (w, h) = (width as f64, height as f64);
                // Where the picture lands: fill scales it to cover, fit to fit inside.
                let scale = if framing == "fill" {
                    (w / 320.0).max(h / 180.0)
                } else {
                    (w / 320.0).min(h / 180.0)
                };
                let (shown_w, shown_h) = (320.0 * scale, 180.0 * scale);
                let (left, top) = ((w - shown_w) / 2.0, (h - shown_h) / 2.0);
                // The source's colour at a point of the frame: a band, red, or the background.
                let expected = |x: f64, y: f64| {
                    let (sx, sy) = ((x - left) / scale, (y - top) / scale);
                    if !(0.0..320.0).contains(&sx) || !(0.0..180.0).contains(&sy) {
                        yellow
                    } else if sx < 40.0 {
                        blue
                    } else if sx >= 280.0 {
                        green
                    } else {
                        red
                    }
                };
                // The middle, the four edges' middles and the corners, each 20 px in, and the
                // middle of each band when it shows.
                let mut points = vec![
                    (w / 2.0, h / 2.0),
                    (20.0, h / 2.0),
                    (w - 20.0, h / 2.0),
                    (w / 2.0, 20.0),
                    (w / 2.0, h - 20.0),
                    (20.0, 20.0),
                    (w - 20.0, h - 20.0),
                ];
                for band in [20.0, 300.0] {
                    let x = left + band * scale;
                    if (0.0..w).contains(&x) {
                        points.push((x, h / 2.0));
                    }
                }
                for (x, y) in points {
                    let (want, got) = (expected(x, y), colour(&frame, x as usize, y as usize));
                    assert!(
                        near(got, want, 3),
                        "{preset:?} {framing} at ({x}, {y}): {got:?}, not {want:?}"
                    );
                }
            }
        }
    }

    /// Changing the size preset keeps captions and titles on screen: a caption or title line too
    /// wide for the frame wraps (#29).
    #[test]
    fn captions_and_titles_stay_on_screen_after_a_change_of_size_preset() {
        let font = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tandemcut-ass/tests/fonts/DejaVuSans.ttf");
        for preset in [Preset::Vertical, Preset::Horizontal, Preset::Square] {
            let (width, height) = preset.size();
            // Made for a horizontal project, as `transcribe` and `text add` make them there: two
            // 42-character caption lines and a long title, all at their default sizes, which
            // grow with the height after a change to vertical.
            let p: Project = serde_json::from_value(json!({
                "tandemcut": "0.1",
                "rev": 0,
                "head": "0000000000000000",
                "settings": {"width": width, "height": height, "fps": 30.0,
                             "background": "#000000"},
                "assets": [{"id": "a_font", "kind": "font", "path": font.to_str().unwrap()}],
                "tracks": [
                    {"id": "t_s", "kind": "subtitle", "style": {"font": "a_font"},
                     "captions": [{"id": "s_1", "start": 0.0, "end": 1.0,
                                   "text": "Hello everyone and welcome back to my home\n\
                                            Today we are making something wonderful ok"}]},
                    {"id": "t_text", "kind": "text", "clips": [{
                        "id": "c_1", "start": 0.0, "duration": 1.0,
                        "text": "Welcome back to the channel, everyone",
                        "style": {"font": "a_font"}, "position": {"x": 0.5, "y": 0.15}}]}
                ]
            }))
            .unwrap();
            let frame = &compose(&Plan::new(&p, Path::new("/"), &options()).unwrap())[0];
            let luma = &frame.planes[0];
            let (w, h) = (width as usize, height as usize);
            let inked = |x: usize, rows: std::ops::Range<usize>| {
                rows.clone().any(|y| luma.data[y * luma.stride + x] > 100)
            };
            for (what, rows) in [("title", 0..h / 2), ("caption", h / 2..h)] {
                let columns: Vec<usize> = (0..w).filter(|&x| inked(x, rows.clone())).collect();
                let (left, right) = (columns.first().copied(), columns.last().copied());
                assert!(
                    left.is_some_and(|l| l > w / 40) && right.is_some_and(|r| r < w - w / 40),
                    "{preset:?}: the {what} runs from x {left:?} to {right:?} of {w}"
                );
            }
        }
    }
    /// A caption that fits the frame keeps its one line when its track sets no `max_chars`: only
    /// a line wider than the frame breaks (#29).
    #[test]
    fn a_caption_that_fits_keeps_its_one_line() {
        let font = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tandemcut-ass/tests/fonts/DejaVuSans.ttf");
        let (width, height) = Preset::Vertical.size();
        // The rows a caption inks, top to bottom, in a vertical project.
        let height_of = |text: &str| {
            let p: Project = serde_json::from_value(json!({
                "tandemcut": "0.1",
                "rev": 0,
                "head": "0000000000000000",
                "settings": {"width": width, "height": height, "fps": 30.0,
                             "background": "#000000"},
                "assets": [{"id": "a_font", "kind": "font", "path": font.to_str().unwrap()}],
                "tracks": [{"id": "t_s", "kind": "subtitle",
                            "style": {"font": "a_font", "size": 44},
                            "captions": [{"id": "s_1", "start": 0.0, "end": 1.0,
                                          "text": text}]}]
            }))
            .unwrap();
            let frame = &compose(&Plan::new(&p, Path::new("/"), &options()).unwrap())[0];
            let luma = &frame.planes[0];
            let rows: Vec<usize> = (0..height as usize)
                .filter(|&y| (0..width as usize).any(|x| luma.data[y * luma.stride + x] > 100))
                .collect();
            rows.last().unwrap() - rows.first().unwrap()
        };
        let short = height_of("Hello everyone");
        // 36 characters at size 44, about 900 px wide: more than the 32 characters `transcribe`
        // puts on a vertical line, but it fits, so it stays one line, as it did before #29.
        let long = height_of("Hello everyone and welcome back home");
        assert!(
            long * 10 < short * 13,
            "the 36-character caption is {long} rows tall, one line is {short}"
        );
    }
}
