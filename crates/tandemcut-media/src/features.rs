//! What the linked FFmpeg can do: the codecs and muxers TandemCut uses, for `tandemcut doctor`
//! (#128) and the test that keeps a release's FFmpeg complete. `ffmpeg-next` cannot look a
//! muxer up by name without opening a file, so [`has_muxer`] calls FFmpeg itself.
#![allow(unsafe_code)]

use std::ffi::CString;

use crate::ffmpeg;

/// The decoders TandemCut reads media with.
pub const DECODERS: &[&str] = &[
    "h264",
    "hevc",
    "prores",
    "vp9",
    "png",
    "mjpeg",
    "aac",
    "mp3float",
    "flac",
    "vorbis",
    "opus",
    "pcm_s16le",
    "pcm_s24le",
    "pcm_f32le",
];

/// The encoders TandemCut writes with: H.264 and HEVC only through Apple's VideoToolbox, since
/// FFmpeg's own are GPL or patent-encumbered (D2).
pub const ENCODERS: &[&str] = &[
    "h264_videotoolbox",
    "hevc_videotoolbox",
    "aac",
    "png",
    "mjpeg",
];

/// The muxers TandemCut writes with: `mp4` for renders, `mov` for preview copies.
pub const MUXERS: &[&str] = &["mp4", "mov"];

/// Whether the linked FFmpeg has the decoder `name`.
pub fn has_decoder(name: &str) -> bool {
    ffmpeg::decoder::find_by_name(name).is_some()
}

/// Whether the linked FFmpeg has the encoder `name`.
pub fn has_encoder(name: &str) -> bool {
    ffmpeg::encoder::find_by_name(name).is_some()
}

/// Whether the linked FFmpeg has the muxer `name`. Opens nothing.
pub fn has_muxer(name: &str) -> bool {
    let Ok(name) = CString::new(name) else {
        return false;
    };
    // SAFETY: `av_guess_format` only reads the NUL-terminated name and returns a pointer to a
    // static muxer description, or null; the other two arguments may be null.
    let found =
        unsafe { ffmpeg::ffi::av_guess_format(name.as_ptr(), std::ptr::null(), std::ptr::null()) };
    !found.is_null()
}

/// The linked libavformat version as `(major, minor, micro)`.
pub fn avformat_version() -> (u32, u32, u32) {
    let v = ffmpeg::format::version();
    (v >> 16, (v >> 8) & 0xff, v & 0xff)
}

/// The linked libavcodec version as `(major, minor, micro)`.
pub fn avcodec_version() -> (u32, u32, u32) {
    let v = ffmpeg::codec::version();
    (v >> 16, (v >> 8) & 0xff, v & 0xff)
}

/// The first libavcodec whose HEVC decoder can put out a frame that failed its decoded picture
/// hash (FFmpeg 7.1's). Its error now comes from receiving a frame, after the frame went into the
/// picture buffer, so the frame may still come out later (#131, D21).
pub const HEVC_SHOWS_FAILED_HASH_SINCE: (u32, u32) = (61, 19);

/// Whether the linked HEVC decoder always leaves a frame that fails its hash out
/// ([`HEVC_SHOWS_FAILED_HASH_SINCE`]).
pub fn hevc_leaves_failed_hash_out() -> bool {
    let (major, minor, _) = avcodec_version();
    (major, minor) < HEVC_SHOWS_FAILED_HASH_SINCE
}

/// The first libavformat that reads the tile grid of an iPhone HEIC photo as one picture:
/// FFmpeg 7.1's (#107).
pub const HEIC_GRIDS_SINCE: (u32, u32) = (61, 7);

/// Whether the linked libavformat reads HEIC tile grids ([`HEIC_GRIDS_SINCE`]).
pub fn reads_heic_grids() -> bool {
    let (major, minor, _) = avformat_version();
    (major, minor) >= HEIC_GRIDS_SINCE
}
