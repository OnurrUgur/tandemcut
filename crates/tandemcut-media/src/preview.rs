//! Preview copies (#122, D17): a copy of a source whose keyframes are far apart, with a keyframe
//! every half second, so a frame anywhere in it decodes fast (#100).
//!
//! Decoding a frame starts at the keyframe before it. Screen recordings and some phone video have
//! a keyframe every 10 seconds or more, so a frame near the end of such a gap takes over a second.
//! The copy keeps every frame of the source, at its own time and turned upright, at most
//! [`LONGEST_SIDE`] pixels on its long side. Previews (`frame`, `contact_sheet`, the MCP picture
//! tools) read it once it is ready; a render always reads the source.
//!
//! Copies live in `<cache>/preview/`, named like probe results by the source's path (`..` and
//! links resolved), size and modification time. Each source has a note there (`<key>.json`)
//! saying whether it needs a copy, whether making it failed, and, once one is made, what it is.
//! The copy is written under another name and renamed, and the note is written last, so nothing
//! half-made is ever read. One process makes a source's copy at a time: it holds an OS lock on
//! `<key>.lock`, which goes with the process however it ends.
//!
//! The folder is kept in check each time a copy is made ([`prune_previews_in`]): notes and
//! copies of sources that changed or are gone are deleted, and past [`MOST_BYTES`] the copies
//! used longest ago go too, apart from those read in the last [`IN_USE`].

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ffmpeg::format::Pixel;
use ffmpeg::{Dictionary, Rational, codec, encoder, frame};
use serde::{Deserialize, Serialize};

use crate::{Error, Kind, PixelFormat, VideoDecoder, VideoFrame, VideoOptions, ffmpeg};

/// A source gets a copy when its longest keyframe gap holds more decoding than this: pixels, as
/// in 2 seconds of 1080p at 30 fps. Decoding a frame can take every frame since the keyframe
/// before it, so the work is the gap's length × the frame rate × the picture's pixels. Below it,
/// a frame decodes within #18's 500 ms anyway, and a copy would only cost disk: a small screen
/// recording with a 10 s gap needs none, a 4K phone video with a 1 s gap does.
pub const MOST_GAP_WORK: f64 = 2.0 * 30.0 * 1920.0 * 1080.0;

/// Seconds between the copy's keyframes.
pub const KEY_INTERVAL: f64 = 0.5;

/// The copy's longest side, in pixels: a 1080p source keeps its size, larger ones shrink.
pub const LONGEST_SIDE: u32 = 1920;

/// The copies of all sources together are kept under this many bytes; past it, the copies used
/// longest ago are deleted, but never one read in the last [`IN_USE`]. A 1080p copy is about
/// 1.6 times its source.
pub const MOST_BYTES: u64 = 10 << 30;

/// A copy read this recently, or just made, is never deleted to make room: deleting a copy that
/// is in use would only make it again on the next read, the whole source re-encoded each time.
/// So copies in use can pass [`MOST_BYTES`] together, or one alone, until they go unused.
pub const IN_USE: Duration = Duration::from_secs(3600);

/// Bumped when how copies are made changes, so old ones are not used. 3: the note keeps the
/// source's damage (#106).
const VERSION: u32 = 3;

/// The H.264 encoder of the release build (D2), as for renders.
const H264: &str = "h264_videotoolbox";

/// Where there is no VideoToolbox (Linux, where tests run): JPEG pictures, every one a keyframe.
/// The release build has no such encoder.
const MJPEG: &str = "mjpeg";

/// The copy's clock: 1/90000 s, which holds the usual frame rates' times closely.
const CLOCK: i32 = 90_000;

/// A ready copy's note is touched when it is read at most this often, to mark it used.
const TOUCH_EVERY: Duration = Duration::from_secs(60);

/// A ready copy of a source.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewCopy {
    pub path: PathBuf,
    /// Its size, upright.
    pub width: u32,
    pub height: u32,
    /// Smaller than the source: it had more than [`LONGEST_SIDE`] pixels on its long side.
    pub scaled: bool,
    /// Seconds to add to a time in the copy to get the same time in the source: `seek(t - shift)`
    /// on the copy finds the source's frame at `t`.
    pub shift: f64,
    /// Where the source is damaged, in its own seconds, as [`VideoDecoder::damaged`] found when
    /// the copy was made from it: the copy decodes cleanly, so a frame read from it cannot tell
    /// (#106).
    pub damaged: Option<f64>,
}

/// Where a source stands.
#[derive(Debug, Clone, PartialEq)]
pub enum Preview {
    /// It has a copy.
    Ready(PreviewCopy),
    /// It needs none: its keyframes are close enough, it is no video, or no encoder here can
    /// make one.
    NotNeeded,
    /// Nobody has looked yet, or a copy is being made.
    Missing,
    /// Making the copy failed, for this reason. It is not tried again until the source changes;
    /// previews read the source.
    Failed(String),
}

/// The note next to a copy.
#[derive(Debug, Serialize, Deserialize)]
struct Note {
    version: u32,
    needed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
    #[serde(default)]
    scaled: bool,
    #[serde(default)]
    shift: f64,
    /// The source's damage, as [`PreviewCopy::damaged`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    damaged: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    codec: Option<String>,
    /// The source, canonical, so pruning can tell whether it changed or is gone.
    source: PathBuf,
    /// Why making the copy failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failed: Option<String>,
}

impl Note {
    fn new(source: &Path) -> Note {
        Note {
            version: VERSION,
            needed: false,
            file: None,
            width: 0,
            height: 0,
            scaled: false,
            shift: 0.0,
            damaged: None,
            codec: None,
            source: source.to_owned(),
            failed: None,
        }
    }
}

/// The folder of the copies: `<cache dir>/tandemcut/preview/` (see [`crate::cache_dir`]).
pub fn preview_dir() -> Option<PathBuf> {
    Some(crate::probe::cache_root()?.join("preview"))
}

/// Where `source` stands, with copies in [`preview_dir`]. Cheap: it reads one small file.
pub fn preview(source: &Path) -> Preview {
    preview_in(source, preview_dir().as_deref())
}

/// [`preview`] with the copies in `dir` (always [`Preview::Missing`] when `None`).
pub fn preview_in(source: &Path, dir: Option<&Path>) -> Preview {
    let Some(dir) = dir else {
        return Preview::Missing;
    };
    let Ok(key) = key(source) else {
        return Preview::Missing;
    };
    read_note(dir, &key)
}

/// Makes the copy of `source` if it needs one and has none, in [`preview_dir`], and says where
/// it stands then. Another process making the same copy is left to it ([`Preview::Missing`]).
/// It decodes and encodes the whole source, so call it away from anyone waiting:
/// [`start_previews`] runs it in a process of its own. Afterwards it prunes the folder
/// ([`prune_previews_in`] with [`MOST_BYTES`]).
pub fn make_preview(source: &Path) -> Result<Preview, Error> {
    let dir = preview_dir().ok_or_else(|| Error::Media("there is no cache folder".into()))?;
    let made = make_preview_in(source, &dir, MOST_GAP_WORK);
    if let Err(e) = prune_previews_in(&dir, MOST_BYTES) {
        tracing::debug!("cannot prune the preview copies: {e}");
    }
    made
}

/// Starts `program preview-copy <files>` in the background, in a process of its own, for the
/// files among `files` that are videos with no note yet ([`Preview::Missing`]), so their copies
/// are made while the user works. `program` is the `tandemcut` program, whose hidden
/// `preview-copy` command calls [`make_preview`] for each file. Nothing is waited for, and a
/// file that cannot be read, or a process that cannot start, is left alone: the previews then
/// read the source, as they do until the copy is ready.
pub fn start_previews(program: &Path, files: &[PathBuf]) {
    let wanted: Vec<PathBuf> = files
        .iter()
        .filter(|file| {
            crate::probe_cached(file).is_ok_and(|probed| probed.info.kind == Kind::Video)
                && matches!(preview(file), Preview::Missing)
        })
        .map(|file| std::path::absolute(file).unwrap_or_else(|_| file.clone()))
        .collect();
    if wanted.is_empty() {
        return;
    }
    let mut command = std::process::Command::new(program);
    command
        .arg("preview-copy")
        .args(&wanted)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // A process group of its own, so closing the terminal or Ctrl-C does not stop it halfway.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    // A thread of its own waits for the child, so a long-running MCP server collects no
    // finished children; the thread does not keep a short command from exiting.
    if let Ok(mut child) = command.spawn() {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

/// [`make_preview`] with the copies in `dir`, for a source whose longest gap holds more than
/// `most_work` pixels of decoding ([`MOST_GAP_WORK`]). Does not prune.
///
/// When it fails after it took the lock (the source cannot be read, the copy cannot be
/// written), the note says so, and later calls give [`Preview::Failed`] at once instead of
/// decoding the whole source again: a source is tried again only once it changes.
pub fn make_preview_in(source: &Path, dir: &Path, most_work: f64) -> Result<Preview, Error> {
    let key = key(source)?;
    match read_note(dir, &key) {
        Preview::Missing => {}
        known => return Ok(known),
    }
    std::fs::create_dir_all(dir)?;
    let Some(_lock) = Lock::take(&lock_file(dir, &key))? else {
        return Ok(Preview::Missing);
    };
    // Another process may have finished between the look and the lock.
    match read_note(dir, &key) {
        Preview::Missing => {}
        known => return Ok(known),
    }
    // With the lock held no one else writes for this key, so part files left here are from a
    // process that was killed.
    remove_parts(dir, &key);
    let canonical = std::fs::canonicalize(source)?;
    match make_copy(source, &canonical, dir, &key, most_work) {
        Ok(preview) => Ok(preview),
        Err(e) => {
            let mut failed = Note::new(&canonical);
            failed.needed = true;
            failed.failed = Some(e.to_string());
            write_note(dir, &key, &failed)?;
            Err(e)
        }
    }
}

/// The work of [`make_preview_in`] once it holds the lock.
fn make_copy(
    source: &Path,
    canonical: &Path,
    dir: &Path,
    key: &str,
    most_work: f64,
) -> Result<Preview, Error> {
    let not_needed = Note::new(canonical);
    // The probe cache sits next to the copies, as in the cache folder.
    let probes = dir.parent().map(|root| root.join("probe"));
    let info = crate::probe_cached_in(source, probes.as_deref())?.info;
    let gap = if info.kind == Kind::Video {
        longest_keyframe_gap(source)?
    } else {
        None
    };
    let fps = info
        .frame_rate
        .filter(|f| f.is_finite() && *f > 0.0)
        .unwrap_or(30.0);
    let pixels = f64::from(info.width.unwrap_or(0)) * f64::from(info.height.unwrap_or(0));
    if !gap.is_some_and(|gap| gap * fps * pixels > most_work) {
        write_note(dir, key, &not_needed)?;
        return Ok(Preview::NotNeeded);
    }
    let Some(codec) = Codec::here() else {
        tracing::debug!(
            "no encoder for a preview copy of {}: neither {H264} nor {MJPEG}",
            source.display()
        );
        write_note(dir, key, &not_needed)?;
        return Ok(Preview::NotNeeded);
    };
    let file = format!("{key}.mov");
    let path = dir.join(&file);
    let part = dir.join(format!("{key}.{}.part", std::process::id()));
    let made = write_copy(source, &part, codec, fps);
    let (width, height, scaled, first, damaged) = match made {
        Ok(made) => made,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    };
    std::fs::rename(&part, &path)?;
    let shift = first - first_time(&path)?;
    let note = Note {
        needed: true,
        file: Some(file),
        width,
        height,
        scaled,
        shift,
        damaged,
        codec: Some(codec.name().to_owned()),
        ..Note::new(canonical)
    };
    write_note(dir, key, &note)?;
    Ok(read_note(dir, key))
}

/// The longest time between two keyframes of the first video stream of `path`, or from the last
/// one to the end, in seconds; `None` when it has no video or no frames. Reads the packets only:
/// nothing is decoded.
pub fn longest_keyframe_gap(path: &Path) -> Result<Option<f64>, Error> {
    crate::init()?;
    let mut input = ffmpeg::format::input(path)?;
    let Some((index, time_base)) = input
        .streams()
        .find(|s| {
            s.parameters().medium() == ffmpeg::media::Type::Video
                && !s
                    .disposition()
                    .contains(ffmpeg::format::stream::Disposition::ATTACHED_PIC)
        })
        .map(|s| (s.index(), f64::from(s.time_base())))
    else {
        return Ok(None);
    };
    crate::demux::only(&mut input, index);
    let mut keys: Vec<f64> = Vec::new();
    let mut end: Option<f64> = None;
    for (stream, packet) in input.packets() {
        if stream.index() != index {
            continue;
        }
        let Some(ts) = packet.pts().or(packet.dts()) else {
            continue;
        };
        let start = ts as f64 * time_base;
        let finish = start + packet.duration() as f64 * time_base;
        end = Some(end.map_or(finish, |e: f64| e.max(finish)));
        if packet.is_key() {
            keys.push(start);
        }
    }
    let Some(end) = end else {
        return Ok(None);
    };
    keys.sort_by(f64::total_cmp);
    let Some(&first) = keys.first() else {
        // No packet says it is a keyframe: the whole stream is one gap.
        return Ok(Some(end));
    };
    let mut longest = 0.0f64;
    let mut previous = first;
    for &key in &keys[1..] {
        longest = longest.max(key - previous);
        previous = key;
    }
    Ok(Some(longest.max(end - previous)))
}

fn key(source: &Path) -> Result<String, Error> {
    crate::probe::source_key(source, &format!("preview v{VERSION}"))
}

fn lock_file(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.lock"))
}

fn note_file(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.json"))
}

fn load_note(dir: &Path, key: &str) -> Option<Note> {
    let text = std::fs::read_to_string(note_file(dir, key)).ok()?;
    serde_json::from_str::<Note>(&text)
        .ok()
        .filter(|note| note.version == VERSION)
}

/// Where the source of `key` stands, by its note. Reading a ready copy marks it used, for
/// [`prune_previews_in`].
fn read_note(dir: &Path, key: &str) -> Preview {
    let Some(note) = load_note(dir, key) else {
        return Preview::Missing;
    };
    if let Some(why) = note.failed {
        return Preview::Failed(why);
    }
    if !note.needed {
        return Preview::NotNeeded;
    }
    match note.file {
        Some(file) if dir.join(&file).is_file() => {
            touch(&note_file(dir, key));
            Preview::Ready(PreviewCopy {
                path: dir.join(file),
                width: note.width,
                height: note.height,
                scaled: note.scaled,
                shift: note.shift,
                damaged: note.damaged,
            })
        }
        // The copy was deleted, as by someone emptying the cache: make it again.
        _ => Preview::Missing,
    }
}

/// Writes the note through a temporary file, so a reader never sees half of it.
fn write_note(dir: &Path, key: &str, note: &Note) -> Result<(), Error> {
    let text = serde_json::to_string(note).map_err(std::io::Error::other)?;
    let tmp = dir.join(format!("{key}.json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, dir.join(format!("{key}.json")))?;
    Ok(())
}

/// Sets a file's modification time to now, when it is older than [`TOUCH_EVERY`].
fn touch(path: &Path) {
    let now = SystemTime::now();
    let old = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| now.duration_since(t).ok())
        .is_none_or(|age| age > TOUCH_EVERY);
    if old && let Ok(file) = OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(now);
    }
}

/// Deletes the part files and half-written notes of `key`. Only for the holder of its lock.
fn remove_parts(dir: &Path, key: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if let Some(rest) = name.strip_prefix(&format!("{key}."))
            && (rest.ends_with(".part") || rest.ends_with(".tmp"))
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// An OS lock on a source's lock file, held while its copy is made. It goes when dropped, and
/// with the process however that ends, so a killed process never blocks the next. The file
/// stays.
struct Lock(#[allow(dead_code)] File);

impl Lock {
    /// `None` when another process (or another open of the file here) holds it.
    fn take(path: &Path) -> Result<Option<Lock>, Error> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Lock(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

/// What [`prune_previews_in`] deleted.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pruned {
    /// Sources whose files were deleted because the source changed or is gone, or the note was
    /// from another version or unreadable.
    pub stale: usize,
    /// Copies deleted to keep the folder under its size, the ones used longest ago first.
    pub evicted: usize,
    /// Bytes freed.
    pub bytes: u64,
}

/// Keeps the folder of copies in check: deletes every file of a source whose note is unreadable
/// or from another version, whose source changed or is gone, or that has no note at all; then,
/// while the copies add up to more than `most_bytes`, the copy whose note was read longest ago,
/// as long as that was more than [`IN_USE`] ago.
/// A source whose lock another process holds (its copy is being made) is left alone.
pub fn prune_previews_in(dir: &Path, most_bytes: u64) -> Result<Pruned, Error> {
    let mut pruned = Pruned::default();
    let mut by_key: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for entry in std::fs::read_dir(dir)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let key = name.split('.').next().unwrap_or_default().to_owned();
        by_key.entry(key).or_default().push(entry.path());
    }
    // The copies kept: when their note was last read, their size, their key.
    let mut kept: Vec<(SystemTime, u64, String)> = Vec::new();
    for (key, files) in &by_key {
        let note = load_note(dir, key);
        let fresh = note.as_ref().is_some_and(|note| {
            crate::probe::source_key(&note.source, &format!("preview v{VERSION}"))
                .is_ok_and(|now| now == *key)
        });
        if fresh {
            let copy = note
                .and_then(|note| note.file)
                .map(|file| dir.join(file))
                .and_then(|copy| std::fs::metadata(copy).ok());
            if let Some(copy) = copy {
                let used = std::fs::metadata(note_file(dir, key))
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                kept.push((used, copy.len(), key.clone()));
            }
            continue;
        }
        if let Some(bytes) = delete_key(dir, key, files)? {
            pruned.stale += 1;
            pruned.bytes += bytes;
        }
    }
    let mut total: u64 = kept.iter().map(|(_, size, _)| size).sum();
    kept.sort();
    let in_use_since = SystemTime::now()
        .checked_sub(IN_USE)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    for (used, size, key) in kept {
        if total <= most_bytes || used > in_use_since {
            break;
        }
        if let Some(bytes) = delete_key(dir, &key, &by_key[&key])? {
            pruned.evicted += 1;
            pruned.bytes += bytes;
            total -= size;
        }
    }
    Ok(pruned)
}

/// Deletes `files`, all of one key, under its lock, the lock file last; `None` when another
/// process holds the lock. Gives the bytes freed.
fn delete_key(dir: &Path, key: &str, files: &[PathBuf]) -> Result<Option<u64>, Error> {
    let lock = lock_file(dir, key);
    let Some(_held) = Lock::take(&lock)? else {
        return Ok(None);
    };
    let mut bytes = 0;
    for file in files.iter().filter(|file| **file != lock) {
        let size = std::fs::metadata(file).map_or(0, |m| m.len());
        if std::fs::remove_file(file).is_ok() {
            bytes += size;
        }
    }
    let _ = std::fs::remove_file(&lock);
    Ok(Some(bytes))
}

#[derive(Debug, Clone, Copy)]
enum Codec {
    H264,
    Mjpeg,
}

impl Codec {
    /// The first of [`H264`] and [`MJPEG`] this FFmpeg has.
    fn here() -> Option<Codec> {
        if encoder::find_by_name(H264).is_some() {
            Some(Codec::H264)
        } else if encoder::find_by_name(MJPEG).is_some() {
            Some(Codec::Mjpeg)
        } else {
            None
        }
    }

    fn name(self) -> &'static str {
        match self {
            Codec::H264 => H264,
            Codec::Mjpeg => MJPEG,
        }
    }

    fn pixel(self) -> Pixel {
        match self {
            Codec::H264 => Pixel::NV12,
            Codec::Mjpeg => Pixel::YUVJ420P,
        }
    }
}

/// The copy's size for a picture of `width` by `height`: the same, or shrunk to
/// [`LONGEST_SIDE`] on its long side; both even.
fn copy_size(width: u32, height: u32) -> (u32, u32) {
    let long = width.max(height);
    let scale = if long > LONGEST_SIDE {
        f64::from(LONGEST_SIDE) / f64::from(long)
    } else {
        1.0
    };
    let even = |x: u32| ((f64::from(x) * scale / 2.0).round() as u32 * 2).max(2);
    (even(width), even(height))
}

/// Decodes every frame of `source` and writes the copy to `path`. Gives the copy's size, whether
/// it is smaller than the source, the source's first frame time and where it is damaged.
fn write_copy(
    source: &Path,
    path: &Path,
    codec: Codec,
    fps: f64,
) -> Result<(u32, u32, bool, f64, Option<f64>), Error> {
    let mut decoder = VideoDecoder::open(
        source,
        VideoOptions {
            format: PixelFormat::Nv12,
            ..VideoOptions::default()
        },
    )?;
    let first = decoder
        .seek(0.0)?
        .ok_or_else(|| Error::Media(format!("{} has no video frames", source.display())))?;
    let (width, height) = copy_size(first.width, first.height);
    let mut writer = CopyWriter::create(
        path,
        codec,
        (first.width, first.height),
        (width, height),
        fps,
    )?;
    let start = first.pts;
    writer.write(&first)?;
    while let Some(picture) = decoder.next_frame()? {
        writer.write(&picture)?;
    }
    writer.finish()?;
    let scaled = (width, height) != (first.width, first.height);
    Ok((width, height, scaled, start, decoder.damaged()))
}

/// The time of the first frame of `path`, as a [`VideoDecoder`] gives it.
fn first_time(path: &Path) -> Result<f64, Error> {
    let mut decoder = VideoDecoder::open(path, VideoOptions::default())?;
    let first = decoder
        .seek(0.0)?
        .ok_or_else(|| Error::Media(format!("the copy {} has no frames", path.display())))?;
    Ok(first.pts)
}

/// Writes the copy: video only, each frame at its source time.
struct CopyWriter {
    output: ffmpeg::format::context::Output,
    video: encoder::Video,
    scaler: ffmpeg::software::scaling::Context,
    pixel: Pixel,
    from: (u32, u32),
    to: (u32, u32),
    clock: Rational,
    /// Ticks of [`CLOCK`] a frame lasts, for packets the encoder gives no duration.
    frame_ticks: i64,
    last_pts: Option<i64>,
}

impl CopyWriter {
    fn create(
        path: &Path,
        codec: Codec,
        from: (u32, u32),
        to: (u32, u32),
        fps: f64,
    ) -> Result<CopyWriter, Error> {
        let fps = if fps.is_finite() && fps > 0.0 {
            fps
        } else {
            30.0
        };
        let mut output = ffmpeg::format::output_as(path, "mov")?;
        let global_header = output
            .format()
            .flags()
            .contains(ffmpeg::format::Flags::GLOBAL_HEADER);
        let found = encoder::find_by_name(codec.name())
            .ok_or_else(|| Error::Media(format!("this FFmpeg has no {} encoder", codec.name())))?;
        let clock = Rational::new(1, CLOCK);
        let mut context = codec::Context::new_with_codec(found).encoder().video()?;
        context.set_width(to.0);
        context.set_height(to.1);
        context.set_format(codec.pixel());
        context.set_time_base(clock);
        context.set_colorspace(ffmpeg::color::Space::BT709);
        context.set_color_primaries(ffmpeg::color::Primaries::BT709);
        context.set_color_transfer_characteristic(ffmpeg::color::TransferCharacteristic::BT709);
        if global_header {
            context.set_flags(codec::Flags::GLOBAL_HEADER);
        }
        let mut settings = Dictionary::new();
        match codec {
            Codec::H264 => {
                context.set_color_range(ffmpeg::color::Range::MPEG);
                // 10 Mbit/s at 1080p and 30 fps, scaled by pixels per second: about what phones
                // record at, though a keyframe every half second needs more bits than theirs.
                let pixels = f64::from(to.0) * f64::from(to.1) * fps;
                let rate = 10e6 * pixels / (1920.0 * 1080.0 * 30.0);
                context.set_bit_rate(rate.clamp(1e6, 60e6) as usize);
                context.set_gop((fps * KEY_INTERVAL).round().max(1.0) as u32);
                context.set_max_b_frames(0);
                settings.set("profile", "high");
                settings.set("allow_sw", "1");
            }
            Codec::Mjpeg => {
                context.set_color_range(ffmpeg::color::Range::JPEG);
                // JPEG quality 5 (of 2 to 31, lower is better).
                context.set_flags(codec::Flags::QSCALE);
                context.set_global_quality(5 * 118);
                context.set_qmin(5);
                context.set_qmax(5);
            }
        }
        let video = context.open_as_with(found, settings)?;
        let mut stream = output.add_stream(found)?;
        stream.set_time_base(clock);
        stream.set_parameters(&video);
        output.write_header()?;
        let scaler = ffmpeg::software::scaling::Context::get(
            Pixel::NV12,
            from.0,
            from.1,
            codec.pixel(),
            to.0,
            to.1,
            ffmpeg::software::scaling::Flags::BILINEAR,
        )?;
        Ok(CopyWriter {
            output,
            video,
            scaler,
            pixel: codec.pixel(),
            from,
            to,
            clock,
            frame_ticks: (f64::from(CLOCK) / fps).round().max(1.0) as i64,
            last_pts: None,
        })
    }

    /// Adds `picture` at its time. A picture of another size than the first (a source that
    /// changes size midway) is scaled to the copy's all the same.
    fn write(&mut self, picture: &VideoFrame) -> Result<(), Error> {
        let pts = (picture.pts * f64::from(CLOCK)).round() as i64;
        if self.last_pts.is_some_and(|last| pts <= last) {
            // Two frames at one time: the first one shows there, as in the source.
            return Ok(());
        }
        if (picture.width, picture.height) != self.from {
            self.from = (picture.width, picture.height);
            self.scaler = ffmpeg::software::scaling::Context::get(
                Pixel::NV12,
                self.from.0,
                self.from.1,
                self.pixel,
                self.to.0,
                self.to.1,
                ffmpeg::software::scaling::Flags::BILINEAR,
            )?;
        }
        let mut input = frame::Video::new(Pixel::NV12, picture.width, picture.height);
        let rows = [picture.height as usize, picture.height.div_ceil(2) as usize];
        for (i, plane) in picture.planes.iter().enumerate().take(2) {
            let stride = input.stride(i);
            let data = input.data_mut(i);
            let width = plane.stride.min(stride);
            for r in 0..rows[i] {
                data[r * stride..][..width]
                    .copy_from_slice(&plane.data[r * plane.stride..][..width]);
            }
        }
        let mut scaled = frame::Video::empty();
        self.scaler.run(&input, &mut scaled)?;
        scaled.set_pts(Some(pts));
        self.last_pts = Some(pts);
        self.video.send_frame(&scaled)?;
        self.drain()
    }

    fn finish(mut self) -> Result<(), Error> {
        self.video.send_eof()?;
        self.drain()?;
        self.output.write_trailer()?;
        Ok(())
    }

    fn drain(&mut self) -> Result<(), Error> {
        let file_clock = self
            .output
            .stream(0)
            .expect("the stream was added in create")
            .time_base();
        loop {
            let mut packet = ffmpeg::Packet::empty();
            match self.video.receive_packet(&mut packet) {
                Ok(()) => {
                    if packet.duration() == 0 {
                        packet.set_duration(self.frame_ticks);
                    }
                    packet.set_stream(0);
                    packet.rescale_ts(self.clock, file_clock);
                    packet.write_interleaved(&mut self.output)?;
                }
                Err(ffmpeg::Error::Eof) => return Ok(()),
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::util::error::EAGAIN => {
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_copy_keeps_the_size_up_to_1920_on_the_long_side() {
        assert_eq!(copy_size(1920, 1080), (1920, 1080));
        assert_eq!(copy_size(1080, 1920), (1080, 1920));
        assert_eq!(copy_size(3840, 2160), (1920, 1080));
        assert_eq!(copy_size(2160, 3840), (1080, 1920));
        assert_eq!(copy_size(640, 360), (640, 360));
        // Odd results round to even.
        assert_eq!(copy_size(2560, 1170), (1920, 878));
    }
}
