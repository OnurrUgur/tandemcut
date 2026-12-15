//! The first streaming render (#12): a project's video track and its sound, to an MP4, on the
//! CPU. It stays as the reference the GPU compositor is tested against (D3).
//!
//! Stages, each on its own thread at QoS "utility" and joined by queues of a few frames, so
//! nothing holds the whole video (D10):
//!
//! 1. **Decode**: for output frame `n` at time `t`, the clip on the video track there, and its
//!    frame showing at source time `in + (t − start)`. Each clip decodes straight through
//!    ([`Hardware::Ranges`]: on VideoToolbox where it can); only a cut seeks.
//! 2. **Compose**: the frame scaled onto the output size ([`Framing`]: `fill` crops the edges,
//!    `fit` shows bars), or the background colour where no clip is; then the captions of the
//!    subtitle tracks drawn on it with libass ([`Overlay`], #16).
//! 3. **Mix**: the project's sound, from the [`Mixer`].
//! 4. **Write**: H.264 on VideoToolbox and AAC, to MP4 with the index first ([`Mp4Writer`]).
//!
//! At most `min(4, cores / 2)` threads work, and at least two: with fewer than four, mix runs
//! on the writer's thread, and with fewer than three, compose runs on the decoder's. The
//! software decoder, which VideoToolbox leaves the seeks to, decodes on the decode thread
//! itself: threads FFmpeg starts would run at default QoS, as macOS gives a new thread default
//! QoS whatever its creator's.
//!
//! Clips and captions start and end on the output's frame grid ([`frame_of`]): each covers
//! frames `round(start × fps)` up to, not including, `round(end × fps)`. Where clips overlap, the
//! later one shows from its start.

use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tandemcut_core::{AssetKind, Project, TrackKind};
use tandemcut_media::{
    EncodeOptions, Error, Framer, Framing, Hardware, Mp4Writer, PixelFormat, Preview, VideoDecoder,
    VideoFrame, VideoOptions, Yuv, default_threads,
};

use crate::audio::{BLOCK_FRAMES, DEFAULT_SAMPLE_RATE, Mixer};
use crate::captions::{Overlay, Subtitles};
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
}

impl RenderOptions {
    /// The whole project at its own size, to `output`.
    pub fn new(output: impl Into<PathBuf>) -> RenderOptions {
        RenderOptions {
            output: output.into(),
            size: None,
            range: None,
        }
    }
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
    /// The first output frame on the timeline's frame grid.
    pub(crate) first: i64,
    /// Frames to write.
    pub(crate) frames: u64,
    /// Runs of output frames with one clip, or none, in order; they cover every frame.
    segments: Vec<Segment>,
    /// What the compose stage draws over every frame.
    subtitles: Subtitles,
}

#[derive(Debug, Clone, PartialEq)]
struct Segment {
    /// Output frames `[from, to)`, counted from the first one written.
    from: u64,
    to: u64,
    /// The clip showing there; `None` for the background.
    clip: Option<Shown>,
}

#[derive(Debug, Clone, PartialEq)]
struct Shown {
    path: PathBuf,
    /// Timeline time of the clip's start, and the source time shown then.
    start: f64,
    source_in: f64,
    framing: Framing,
    /// A still picture: it decodes to one frame, so none is an error.
    image: bool,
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

        // Picture clips of the video track: (start, end, what shows).
        let mut tracks = project
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Video)
            .map(|t| picture_clips(project, base, t))
            .filter(|clips| !clips.is_empty());
        let clips = tracks.next().unwrap_or_default();
        if tracks.next().is_some() {
            return Err(Error::Media(
                "this render takes one video track with clips; more come with the GPU compositor \
                 (D3)"
                    .into(),
            ));
        }

        let subtitles = Subtitles::new(project, base)?;
        let (from, to) = match options.range {
            Some(range) => range,
            None => {
                let video_end = clips.iter().map(|c| c.1).fold(subtitles.end, f64::max);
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

        // The clip showing at each output frame: the last one, by start, covering it.
        let mut showing: Vec<Option<usize>> = vec![None; frames as usize];
        for (i, (start, end, _)) in clips.iter().enumerate() {
            let (a, b) = (grid(*start).max(first), grid(*end).min(last));
            for n in a..b {
                showing[(n - first) as usize] = Some(i);
            }
        }
        let mut segments: Vec<Segment> = Vec::new();
        for (n, clip) in showing.iter().enumerate() {
            let n = n as u64;
            match segments.last_mut() {
                Some(s) if s.clip.as_ref() == clip.map(|i| &clips[i].2) => s.to = n + 1,
                _ => segments.push(Segment {
                    from: n,
                    to: n + 1,
                    clip: clip.map(|i| clips[i].2.clone()),
                }),
            }
        }
        Ok(Plan {
            fps,
            width,
            height,
            sample_rate: sample_rate(project),
            background,
            first,
            frames,
            segments,
            subtitles,
        })
    }

    /// Timeline time of output frame `n`.
    pub(crate) fn time(&self, n: u64) -> f64 {
        (self.first + n as i64) as f64 / self.fps
    }
}

/// The frame of the timeline that `seconds` falls on at `fps`: the nearest one. Clips and
/// captions both start and end on it, so a cut and a caption at the same time share a frame.
pub(crate) fn frame_of(seconds: f64, fps: f64) -> i64 {
    (seconds * fps).round() as i64
}

/// The clips of `track` that show a picture (video and images), sorted by start, as
/// `(start, end, what shows)`. Text clips are left out: text comes later.
fn picture_clips(
    project: &Project,
    base: &Path,
    track: &tandemcut_core::Track,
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
                    path: base.join(&asset.path),
                    start: clip.start,
                    source_in: clip.source_in.unwrap_or(0.0),
                    framing,
                    image,
                },
            ))
        })
        .filter(|c| c.1 > c.0)
        .collect();
    clips.sort_by(|a, b| a.0.total_cmp(&b.0));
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

/// A picture on its way from decode to compose.
enum Picture {
    Background,
    /// A decoded frame, shared while it shows for several output frames.
    Frame(Arc<VideoFrame>, Framing),
}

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
                    if frames_in.send(compose.frame(picture)?).is_err() {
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
                let result = decode(plan, damage, &mut |p| match compose.frame(p) {
                    Ok(frame) => frames_in.send(frame).is_ok(),
                    Err(e) => {
                        failed = Some(e);
                        false
                    }
                });
                failed.map_or(result, Err)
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

/// Decodes the frame showing at each output frame, in order, and hands it to `sink`, which says
/// whether to go on.
fn decode(
    plan: &Plan,
    damage: &Damage,
    sink: &mut dyn FnMut(Picture) -> bool,
) -> Result<(), Error> {
    let mut open: Option<(PathBuf, VideoDecoder)> = None;
    let result = decode_with(plan, &mut open, damage, sink);
    // The last file's damage: each earlier one's was noted when the next file opened.
    if let Some((path, decoder)) = &open {
        damage.note(path, decoder);
    }
    result
}

/// [`decode`], with the decoder of the file read last left in `open`.
fn decode_with(
    plan: &Plan,
    open: &mut Option<(PathBuf, VideoDecoder)>,
    damage: &Damage,
    sink: &mut dyn FnMut(Picture) -> bool,
) -> Result<(), Error> {
    let options = VideoOptions {
        format: PixelFormat::Nv12,
        // On this thread, at utility (see the module's notes).
        threads: 1,
        hardware: Hardware::Ranges,
    };
    // The decoder of the last clip's file: the next clip from the same file seeks in it.
    for segment in &plan.segments {
        let Some(shown) = &segment.clip else {
            for _ in segment.from..segment.to {
                if !sink(Picture::Background) {
                    return Ok(());
                }
            }
            continue;
        };
        if open.as_ref().is_none_or(|(path, _)| *path != shown.path) {
            // The old file's decoder goes before the new one opens.
            if let Some((path, decoder)) = open.take() {
                damage.note(&path, &decoder);
            }
            *open = Some((
                shown.path.clone(),
                VideoDecoder::open(&shown.path, options).map_err(|e| shown.in_file(e))?,
            ));
        }
        let decoder = &mut open.as_mut().expect("opened above").1;
        let source = |n: u64| (shown.source_in + plan.time(n) - shown.start).max(shown.source_in);
        let end = source(segment.to - 1) + 1.0 / plan.fps;
        let mut frames = decoder.frames(source(segment.from), end);
        let mut showing: Option<Arc<VideoFrame>> = None;
        let first = frames.next().transpose().map_err(|e| shown.in_file(e))?;
        let mut next = shown.check_some(first, frames.damaged())?;
        for n in segment.from..segment.to {
            let at = source(n);
            // The last frame that starts by `at`; the first one even if it starts later.
            while let Some(frame) = next.take_if(|f| showing.is_none() || f.pts <= at + SAME_TIME) {
                showing = Some(Arc::new(frame));
                next = frames.next().transpose().map_err(|e| shown.in_file(e))?;
            }
            let picture = match &showing {
                Some(frame) => Picture::Frame(Arc::clone(frame), shown.framing),
                // A file with no frames there.
                None => Picture::Background,
            };
            if !sink(picture) {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Output frames `wanted` (in any order) of `plan`, each decoded and composed on its own, as the
/// render would show them: what [`crate::still`] is made of. Each is found by a seek to the
/// source frame showing at its time, where [`decode`] reads on from the last one; both take the
/// last frame that starts by that time.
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
    let options = VideoOptions {
        format: PixelFormat::Nv12,
        // On the caller's thread, which waits for this frame alone.
        threads: default_threads(),
        hardware: Hardware::Ranges,
    };
    let library = plan.subtitles.library()?;
    let mut composer = Composer::new(plan, library.as_ref())?;
    // What the last clip's file is read from.
    let mut open: Option<Reading> = None;
    let mut composed = Vec::with_capacity(wanted.len());
    for &n in wanted {
        let segment = plan
            .segments
            .iter()
            .find(|s| s.from <= n && n < s.to)
            .ok_or_else(|| {
                Error::Media(format!(
                    "frame {n} is past the end ({} frames)",
                    plan.frames
                ))
            })?;
        let picture = match &segment.clip {
            None => Picture::Background,
            Some(shown) => {
                if open
                    .as_ref()
                    .is_none_or(|reading| reading.path != shown.path)
                {
                    if let Some(reading) = open.take() {
                        reading.note(damage);
                    }
                    open = Some(open_for_preview(shown, plan, copies, options)?);
                }
                let reading = open.as_mut().expect("opened above");
                let at = (shown.source_in + plan.time(n) - shown.start).max(shown.source_in);
                reading.latest = reading.latest.max(at);
                let frame = reading
                    .decoder
                    .frames(at - reading.shift + SAME_TIME, f64::INFINITY)
                    .next()
                    .transpose()
                    .map_err(|e| shown.in_file(e))?;
                match shown.check_some(frame, reading.decoder.damaged())? {
                    Some(frame) => Picture::Frame(Arc::new(frame), shown.framing),
                    None => Picture::Background,
                }
            }
        };
        composed.push(composer.frame_at(n, picture)?);
    }
    if let Some(reading) = &open {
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
            decoder,
            shift: copy.shift,
            copied_damage: Some(copy.damaged),
            latest: f64::NEG_INFINITY,
        });
    }
    let decoder = VideoDecoder::open(&shown.path, options).map_err(|e| shown.in_file(e))?;
    Ok(Reading {
        path: shown.path.clone(),
        decoder,
        shift: 0.0,
        copied_damage: None,
        latest: f64::NEG_INFINITY,
    })
}

/// The compose stage: places each picture on an output frame, then draws the subtitles on it.
/// Frames are shared, not copied: a decoded frame of the output's size goes on as it is, and a
/// frame that shows again, or the background, is the same frame each time, as long as the
/// subtitles over it do not change.
struct Composer<'a> {
    plan: &'a Plan,
    framer: Framer,
    size: (u32, u32),
    background: Arc<VideoFrame>,
    /// The last decoded frame and what it became.
    last: Option<(Arc<VideoFrame>, Framing, Arc<VideoFrame>)>,
    /// `None` without subtitles.
    overlay: Option<Overlay<'a>>,
    /// The output frame the next picture is for.
    next: u64,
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
        Ok(Composer {
            plan,
            background: Arc::new(framer.blank()),
            size: (plan.width, plan.height),
            framer,
            last: None,
            overlay,
            next: 0,
        })
    }

    fn frame(&mut self, picture: Picture) -> Result<Arc<VideoFrame>, Error> {
        let n = self.next;
        self.frame_at(n, picture)
    }

    /// Output frame `n` from `picture`; the next picture is for frame `n + 1`.
    fn frame_at(&mut self, n: u64, picture: Picture) -> Result<Arc<VideoFrame>, Error> {
        self.next = n + 1;
        let placed = self.place(picture)?;
        match &mut self.overlay {
            Some(overlay) => overlay.frame(placed, self.plan.first + n as i64),
            None => Ok(placed),
        }
    }

    fn place(&mut self, picture: Picture) -> Result<Arc<VideoFrame>, Error> {
        match picture {
            Picture::Background => Ok(Arc::clone(&self.background)),
            // Already the output's size: fill and fit both show all of it.
            Picture::Frame(frame, _) if (frame.width, frame.height) == self.size => Ok(frame),
            Picture::Frame(frame, framing) => {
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
            .map(|_| composer.frame(Picture::Background).unwrap())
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
        let plan = Plan::new(&p, Path::new("/"), &RenderOptions::new("out.mp4")).unwrap();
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
        let plan = Plan::new(&p, Path::new("/"), &RenderOptions::new("out.mp4")).unwrap();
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
        let plan = Plan::new(&p, Path::new("/"), &RenderOptions::new("out.mp4")).unwrap();
        assert_eq!(plan.frames, 105);
        assert_eq!(plan.subtitles.scripts.len(), 1);
    }

    #[test]
    fn each_frame_shows_the_captions_of_its_own_time() {
        let p = captions_only(&[(0.5, 1.0)]);
        let plan = Plan::new(&p, Path::new("/"), &RenderOptions::new("out.mp4")).unwrap();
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
            ..RenderOptions::new("out.mp4")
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
                    let options = RenderOptions {
                        range,
                        ..RenderOptions::new("out.mp4")
                    };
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
        let plan = Plan::new(&p, Path::new("/"), &RenderOptions::new("out.mp4")).unwrap();
        let cut = plan
            .segments
            .iter()
            .find(|s| s.clip.is_some())
            .map(|s| s.from)
            .unwrap();
        assert_eq!(cut, 37);
        // Composed from the background alone: only the caption tells the frames apart.
        let frames = compose(&plan);
        let caption = (0..frames.len())
            .find(|&n| !Arc::ptr_eq(&frames[n], &frames[0]))
            .unwrap();
        assert_eq!(caption as u64, cut);
    }
}
