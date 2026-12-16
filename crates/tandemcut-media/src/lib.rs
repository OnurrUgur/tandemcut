//! Thin wrapper over FFmpeg (through `ffmpeg-next`): probe media files, decode a time range
//! frame-accurately, encode H.264/AAC. FFmpeg is LGPL and linked dynamically; see decision D2.
//!
//! Call [`init`] once before anything else. Calling it again is cheap.

mod decode;
mod demux;
mod encode;
mod exif;
pub mod features;
mod frame;
mod jpeg;
mod log;
mod preview;
mod probe;
#[cfg(target_os = "macos")]
mod videotoolbox;

use std::sync::OnceLock;

pub use decode::{
    AudioBlock, AudioDecoder, Frames, Hardware, PixelFormat, Plane, VideoDecoder, VideoFrame,
    VideoOptions, default_threads,
};
pub use encode::{EncodeOptions, Mp4Writer};
/// The FFmpeg bindings, for the rest of this crate and for spikes. Other crates use this
/// crate's own API, not FFmpeg directly.
pub use ffmpeg_next as ffmpeg;
pub use frame::{Framer, Framing, Placement, Yuv};
pub use jpeg::encode_jpeg;
pub use preview::{
    IN_USE, KEY_INTERVAL, LONGEST_SIDE, MOST_BYTES, MOST_GAP_WORK, Preview, PreviewCopy, Pruned,
    longest_keyframe_gap, make_preview, make_preview_in, preview, preview_dir, preview_in,
    prune_previews_in, start_previews,
};
pub use probe::{Kind, MediaInfo, Probed, cache_dir, probe, probe_cached, probe_cached_in};

/// Everything that can go wrong in this crate.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// An error reported by FFmpeg.
    #[error("FFmpeg: {0}")]
    Ffmpeg(#[from] ffmpeg_next::Error),
    /// Reading or writing a file failed outside FFmpeg.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// FFmpeg read the file, but it is not media TandemCut can use.
    #[error("{0}")]
    Media(String),
    /// The file has no audio stream. Not a failure for a mixer: a silent video adds nothing.
    #[error("{0} has no audio")]
    NoAudio(String),
}

/// Sets FFmpeg up and sends its log lines to `tracing` (target `ffmpeg`) instead of stderr.
/// Safe to call many times and from several threads; only the first call does the work.
pub fn init() -> Result<(), Error> {
    static DONE: OnceLock<Result<(), ffmpeg_next::Error>> = OnceLock::new();
    DONE.get_or_init(|| {
        ffmpeg_next::init()?;
        log::install();
        Ok(())
    })
    .map_err(Error::from)
}

/// The license of each FFmpeg library this build is linked against, as the libraries report it
/// at run time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct License {
    /// `(library, license)` pairs, for example `("libavcodec", "LGPL version 2.1 or later")`.
    pub libraries: Vec<(&'static str, &'static str)>,
    /// The `./configure` line FFmpeg was built with, as libavutil reports it.
    pub configuration: &'static str,
}

impl License {
    /// True when every linked library is LGPL: the only FFmpeg we may ship (D2, D12). Homebrew's
    /// FFmpeg is GPL; that is fine on a developer's machine, never in a release.
    pub fn is_lgpl(&self) -> bool {
        self.libraries.iter().all(|(_, l)| l.starts_with("LGPL"))
            && !self.configuration.contains("--enable-gpl")
            && !self.configuration.contains("--enable-nonfree")
    }
}

/// The licenses of the linked FFmpeg libraries. See [`License::is_lgpl`].
pub fn license() -> License {
    License {
        libraries: vec![
            ("libavutil", ffmpeg_next::util::license()),
            ("libavcodec", ffmpeg_next::codec::license()),
            ("libavformat", ffmpeg_next::format::license()),
            ("libavfilter", ffmpeg_next::filter::license()),
            ("libswscale", ffmpeg_next::software::scaling::license()),
            (
                "libswresample",
                ffmpeg_next::software::resampling::license(),
            ),
        ],
        configuration: ffmpeg_next::util::configuration(),
    }
}

/// The linked libavutil version as `major.minor.micro`, for example `61.19.100`.
pub fn avutil_version() -> String {
    let v = ffmpeg_next::util::version();
    format!("{}.{}.{}", v >> 16, (v >> 8) & 0xff, v & 0xff)
}

/// Sends one message through FFmpeg's own logger, so a test can check that it reaches
/// `tracing`. Not part of the API.
#[doc(hidden)]
pub fn log_through_ffmpeg(level: ffmpeg_next::util::log::Level, message: &str) {
    log::emit(level, message);
}
