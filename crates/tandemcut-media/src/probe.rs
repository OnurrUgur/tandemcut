//! What a media file holds, read with FFmpeg (#9): its kind, length, size on screen, rotation,
//! frame rates and audio. Nothing of this goes into the project file; results are cached in the
//! user's cache folder, keyed by the file's path, size and modification time.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use ffmpeg_next as ffmpeg;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Error;
use crate::exif::Orientation;

/// What a file is, as an asset of a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Video,
    Audio,
    Image,
    Font,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Video => "video",
            Kind::Audio => "audio",
            Kind::Image => "image",
            Kind::Font => "font",
        }
    }
}

/// What [`probe`] reads from a file. Fields that do not apply to the kind are `None`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub kind: Kind,
    /// Length in seconds. `None` for images and fonts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// Width on screen, after [`MediaInfo::rotation`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Height on screen, after [`MediaInfo::rotation`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// How far the stored picture is turned for display, in degrees counterclockwise: 0, 90, 180
    /// or 270. Phones store portrait video as landscape frames with a rotation.
    #[serde(default)]
    pub rotation: u32,
    /// Average frames per second over the whole file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_rate: Option<f64>,
    /// The base frame rate FFmpeg guesses (`r_frame_rate`): the clock the timestamps run on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real_frame_rate: Option<f64>,
    /// Frames are not evenly spaced in time (screen recordings, phone video).
    #[serde(default)]
    pub variable_frame_rate: bool,
    /// For example `yuv420p`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixel_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_codec: Option<String>,
    #[serde(default)]
    pub has_audio: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_channels: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    /// The container as FFmpeg names it, for example `mov,mp4,m4a,3gp,3g2,mj2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
}

impl MediaInfo {
    fn empty(kind: Kind) -> MediaInfo {
        MediaInfo {
            kind,
            duration: None,
            width: None,
            height: None,
            rotation: 0,
            frame_rate: None,
            real_frame_rate: None,
            variable_frame_rate: false,
            pixel_format: None,
            video_codec: None,
            has_audio: false,
            audio_codec: None,
            audio_channels: None,
            sample_rate: None,
            container: None,
        }
    }
}

/// File extensions of fonts, which FFmpeg does not read.
const FONT_EXTENSIONS: [&str; 5] = ["ttf", "otf", "ttc", "woff", "woff2"];

/// Whether a video stream of codec `codec` in a container of format `container` is a still
/// picture.
pub(crate) fn is_image(codec: &str, container: &str) -> bool {
    IMAGE_CODECS.contains(&codec) && (container == "image2" || container.ends_with("_pipe"))
}

/// Video codecs of still pictures.
const IMAGE_CODECS: [&str; 6] = ["png", "mjpeg", "bmp", "webp", "tiff", "gif"];

/// How many video packets are read to tell a variable frame rate from a constant one.
const VFR_PACKETS: usize = 300;

/// Reads what `path` holds. Fonts are known by their extension; everything else is opened with
/// FFmpeg. A file with neither video nor audio is an error.
pub fn probe(path: &Path) -> Result<MediaInfo, Error> {
    crate::init()?;
    let extension = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if FONT_EXTENSIONS.contains(&extension.as_str()) {
        std::fs::metadata(path)?;
        return Ok(MediaInfo::empty(Kind::Font));
    }

    let mut input = ffmpeg::format::input(path)?;
    let container = input.format().name().to_owned();
    let mut info = MediaInfo::empty(Kind::Video);
    info.container = Some(container.clone());

    let mut video_index = None;
    let mut video_time_base = ffmpeg::Rational(0, 1);
    for stream in input.streams() {
        let params = stream.parameters();
        match params.medium() {
            ffmpeg::media::Type::Video
                if video_index.is_none()
                    && !stream
                        .disposition()
                        .contains(ffmpeg::format::stream::Disposition::ATTACHED_PIC) =>
            {
                let codec = params.id().name().to_owned();
                let decoder = ffmpeg::codec::Context::from_parameters(params)?
                    .decoder()
                    .video()?;
                info.rotation = orientation(&stream, path).rotation;
                let (w, h) = (decoder.width(), decoder.height());
                let (w, h) = if info.rotation % 180 == 90 {
                    (h, w)
                } else {
                    (w, h)
                };
                info.width = Some(w);
                info.height = Some(h);
                info.pixel_format = decoder.format().descriptor().map(|d| d.name().to_owned());
                info.frame_rate = rate(stream.avg_frame_rate());
                info.real_frame_rate = rate(stream.rate());
                info.video_codec = Some(codec);
                video_index = Some(stream.index());
                video_time_base = stream.time_base();
            }
            ffmpeg::media::Type::Audio if !info.has_audio => {
                let codec = params.id().name().to_owned();
                let decoder = ffmpeg::codec::Context::from_parameters(params)?
                    .decoder()
                    .audio()?;
                info.has_audio = true;
                info.audio_codec = Some(codec);
                info.audio_channels = Some(u32::from(decoder.channels()));
                info.sample_rate = Some(decoder.rate());
            }
            _ => {}
        }
    }

    let is_image = info
        .video_codec
        .as_deref()
        .is_some_and(|c| is_image(c, &container));
    info.kind = match (video_index, info.has_audio) {
        (Some(_), _) if is_image => Kind::Image,
        (Some(_), _) => Kind::Video,
        (None, true) => Kind::Audio,
        (None, false) => {
            return Err(Error::Media(format!(
                "{} has no video or audio stream",
                path.display()
            )));
        }
    };

    match info.kind {
        Kind::Image => {
            info.frame_rate = None;
            info.real_frame_rate = None;
        }
        _ => {
            let duration = input.duration();
            if duration > 0 && duration != ffmpeg::ffi::AV_NOPTS_VALUE {
                info.duration = Some(duration as f64 / f64::from(ffmpeg::ffi::AV_TIME_BASE));
            }
        }
    }

    if info.kind == Kind::Video
        && let Some(index) = video_index
    {
        let mut times: Vec<i64> = input
            .packets()
            .filter(|(stream, _)| stream.index() == index)
            .filter_map(|(_, packet)| packet.pts().or(packet.dts()))
            .take(VFR_PACKETS)
            .collect();
        info.variable_frame_rate = uneven(&mut times, video_time_base).unwrap_or_else(|| {
            matches!((info.frame_rate, info.real_frame_rate),
                (Some(avg), Some(real)) if (avg - real).abs() > real * 0.01)
        });
    }
    Ok(info)
}

/// Whether frames are spaced unevenly: a gap between two frames is more than half again the
/// shortest one. `None` when there are too few frames to tell.
fn uneven(times: &mut [i64], time_base: ffmpeg::Rational) -> Option<bool> {
    times.sort_unstable();
    let gaps: Vec<i64> = times
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|g| *g > 0)
        .collect();
    let shortest = *gaps.iter().min()?;
    if gaps.len() < 2 || time_base.denominator() == 0 {
        return None;
    }
    // Timestamps rounded to the time base can differ by one tick on a constant rate.
    let slack = (shortest / 2).max(1);
    Some(gaps.iter().any(|g| *g > shortest + slack))
}

fn rate(r: ffmpeg::Rational) -> Option<f64> {
    (r.numerator() > 0 && r.denominator() > 0)
        .then(|| f64::from(r.numerator()) / f64::from(r.denominator()))
}

/// How the video stream of the file at `path` is turned, and mirrored, for display: the
/// stream's own rotation, or for a JPEG with none, the orientation in its EXIF data (#99).
pub(crate) fn orientation(stream: &ffmpeg::format::stream::Stream, path: &Path) -> Orientation {
    let rotation = rotation(stream);
    if rotation == 0
        && stream.parameters().id() == ffmpeg::codec::Id::MJPEG
        && let Some(found) = crate::exif::jpeg_orientation(path)
    {
        return found;
    }
    Orientation {
        rotation,
        mirror: false,
    }
}

/// The display rotation of a video stream, counterclockwise in degrees, rounded to a quarter turn:
/// from the display matrix, or from the `rotate` tag older files carry (clockwise there).
fn rotation(stream: &ffmpeg::format::stream::Stream) -> u32 {
    let from_matrix = stream.side_data().find_map(|sd| {
        if sd.kind() != ffmpeg::codec::packet::side_data::Type::DisplayMatrix {
            return None;
        }
        let m: Vec<f64> = sd
            .data()
            .chunks_exact(4)
            .take(9)
            .map(|b| f64::from(i32::from_ne_bytes([b[0], b[1], b[2], b[3]])))
            .collect();
        if m.len() < 9 {
            return None;
        }
        // As av_display_rotation_get: the matrix turns the picture clockwise by this angle.
        let (scale0, scale1) = (m[0].hypot(m[3]), m[1].hypot(m[4]));
        if scale0 == 0.0 || scale1 == 0.0 {
            return None;
        }
        Some(-(m[1] / scale1).atan2(m[0] / scale0).to_degrees())
    });
    let degrees = from_matrix.or_else(|| {
        stream
            .metadata()
            .get("rotate")
            .and_then(|r| r.trim().parse::<f64>().ok())
            .map(|clockwise| -clockwise)
    });
    degrees.map_or(0, |d| {
        let quarter = (d / 90.0).round().rem_euclid(4.0);
        (quarter as u32) * 90
    })
}

/// A probe and whether it came from the cache.
#[derive(Debug, Clone, PartialEq)]
pub struct Probed {
    pub info: MediaInfo,
    pub from_cache: bool,
}

/// Bumped when [`MediaInfo`] or how it is read changes, so old cache entries are not used.
const CACHE_VERSION: u32 = 2;

/// [`probe`], cached in `<cache dir>/tandemcut/probe/` by the file's path, size and modification
/// time. `TANDEMCUT_CACHE_DIR` replaces `<cache dir>/tandemcut`. A cache that cannot be read or
/// written is skipped.
pub fn probe_cached(path: &Path) -> Result<Probed, Error> {
    probe_cached_in(path, cache_dir().as_deref())
}

/// [`probe_cached`] with the cache in `dir` (no cache when `None`).
pub fn probe_cached_in(path: &Path, dir: Option<&Path>) -> Result<Probed, Error> {
    let entry = cache_entry(path, dir)?;
    if let Some(entry) = &entry
        && let Ok(text) = std::fs::read_to_string(entry)
        && let Ok(info) = serde_json::from_str::<MediaInfo>(&text)
    {
        return Ok(Probed {
            info,
            from_cache: true,
        });
    }
    let info = probe(path)?;
    if let Some(entry) = &entry
        && let Err(e) = write_entry(entry, &info)
    {
        tracing::debug!("cannot write the probe cache {}: {e}", entry.display());
    }
    Ok(Probed {
        info,
        from_cache: false,
    })
}

/// The cache folder, or `None` when there is no home folder to put it in.
pub fn cache_dir() -> Option<PathBuf> {
    Some(cache_root()?.join("probe"))
}

/// `<cache dir>/tandemcut`, or `TANDEMCUT_CACHE_DIR` when set: the folder of every cache.
pub(crate) fn cache_root() -> Option<PathBuf> {
    match std::env::var_os("TANDEMCUT_CACHE_DIR") {
        Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir)),
        _ => Some(directories::BaseDirs::new()?.cache_dir().join("tandemcut")),
    }
}

fn cache_entry(path: &Path, dir: Option<&Path>) -> Result<Option<PathBuf>, Error> {
    let key = source_key(path, &format!("v{CACHE_VERSION}"))?;
    Ok(dir.map(|dir| dir.join(format!("{key}.json"))))
}

/// A name for what `path` holds now: a hash of `salt`, its canonical path (`..` and links
/// resolved, so two names for one file are one source), its size and its modification time. A
/// changed or replaced file gets a new name.
pub(crate) fn source_key(path: &Path, salt: &str) -> Result<String, Error> {
    let meta = std::fs::metadata(path)?;
    let absolute = std::fs::canonicalize(path)?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let mut hash = Sha256::new();
    hash.update(format!("{salt}\0").as_bytes());
    hash.update(absolute.to_string_lossy().as_bytes());
    hash.update(format!("\0{}\0{modified}", meta.len()).as_bytes());
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Writes the entry through a temporary file, so a reader never sees half of it.
fn write_entry(entry: &Path, info: &MediaInfo) -> std::io::Result<()> {
    let dir = entry.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let text = serde_json::to_string(info).map_err(std::io::Error::other)?;
    let tmp = entry.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, entry)
}

#[cfg(test)]
mod tests {
    use super::IMAGE_CODECS;

    const SCRIPT: &str = include_str!("../../../scripts/build-ffmpeg-lgpl.sh");
    const BUILD_MD: &str = include_str!("../../../THIRD_PARTY/ffmpeg/BUILD.md");

    /// The names in a `NAME="a b c"` list of the build script.
    fn script_list(name: &str) -> Vec<&'static str> {
        let start = SCRIPT
            .find(&format!("\n{name}=\""))
            .unwrap_or_else(|| panic!("{name} not in the build script"))
            + name.len()
            + 3;
        let end = start + SCRIPT[start..].find('"').unwrap();
        SCRIPT[start..end].split_whitespace().collect()
    }

    /// The names after `--enable-<kind>=` in BUILD.md's configure line.
    fn build_md_list(kind: &str) -> Vec<&'static str> {
        let flag = format!("--enable-{kind}=");
        let start = BUILD_MD
            .find(&flag)
            .unwrap_or_else(|| panic!("{flag} not in BUILD.md"))
            + flag.len();
        let end = start + BUILD_MD[start..].find([' ', '\n']).unwrap();
        BUILD_MD[start..end].split(',').collect()
    }

    /// Every picture `probe` calls an image can be read by the release build, both from a file
    /// (image2) and from its own piped demuxer.
    #[test]
    fn the_release_build_reads_every_image_probe_accepts() {
        let decoders = script_list("DECODERS");
        let demuxers = script_list("DEMUXERS");
        assert!(demuxers.contains(&"image2"));
        for codec in IMAGE_CODECS {
            assert!(
                decoders.contains(&codec),
                "{codec} is in IMAGE_CODECS but not in the build script's DECODERS"
            );
            let pipe = match codec {
                "mjpeg" => "image_jpeg_pipe".to_owned(),
                other => format!("image_{other}_pipe"),
            };
            assert!(
                demuxers.contains(&pipe.as_str()),
                "{pipe} is not in the build script's DEMUXERS"
            );
        }
    }

    /// `VideoDecoder` decodes H.264 and HEVC on VideoToolbox, so the release build must have
    /// those hardware decoders.
    #[test]
    fn the_release_build_decodes_h264_and_hevc_on_videotoolbox() {
        assert!(SCRIPT.contains("\n    --enable-videotoolbox \\\n"));
        let hwaccels = script_list("HWACCELS");
        let decoders = script_list("DECODERS");
        for codec in ["h264", "hevc"] {
            assert!(decoders.contains(&codec), "{codec} is not in DECODERS");
            let hwaccel = format!("{codec}_videotoolbox");
            assert!(
                hwaccels.contains(&hwaccel.as_str()),
                "{hwaccel} is not in the build script's HWACCELS"
            );
        }
    }

    /// BUILD.md is the LGPL source offer: its configure line lists what the script enables.
    #[test]
    fn build_md_matches_the_build_script() {
        for (kind, list) in [
            ("protocol", "PROTOCOLS"),
            ("demuxer", "DEMUXERS"),
            ("muxer", "MUXERS"),
            ("decoder", "DECODERS"),
            ("hwaccel", "HWACCELS"),
            ("encoder", "ENCODERS"),
            ("parser", "PARSERS"),
            ("bsf", "BSFS"),
            ("filter", "FILTERS"),
        ] {
            assert_eq!(
                build_md_list(kind),
                script_list(list),
                "--enable-{kind} in BUILD.md and {list} in the script differ"
            );
        }
    }
}
