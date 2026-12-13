//! Reading one stream of a file. `ffmpeg-next` cannot set a stream's `discard`, so this module
//! sets it itself and needs `unsafe`.
#![allow(unsafe_code)]

use crate::ffmpeg;

/// Makes `input` skip every stream but `keep`: the demuxer then neither reads nor hands out their
/// packets. Without it, an audio decoder reads a video's every picture to throw it away (#12),
/// at the video's bit rate, and the decoders churn through memory for them.
pub(crate) fn only(input: &mut ffmpeg::format::context::Input, keep: usize) {
    for index in 0..input.nb_streams() as usize {
        if index == keep {
            continue;
        }
        if let Some(mut stream) = input.stream_mut(index) {
            // SAFETY: `discard` is a plain field of the stream, which `input` owns and nothing
            // else uses while this runs.
            unsafe {
                (*stream.as_mut_ptr()).discard = ffmpeg::Discard::All.into();
            }
        }
    }
}
