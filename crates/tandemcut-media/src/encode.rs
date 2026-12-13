//! Writing MP4 (#12, D2): H.264 on VideoToolbox and AAC, with the index at the front of the file
//! (`faststart`), so a player can start before it has read the whole file.

use std::path::Path;

use ffmpeg::format::{Pixel, Sample, sample};
use ffmpeg::{ChannelLayout, Dictionary, Rational, codec, encoder, frame};

use crate::{Error, PixelFormat, VideoFrame, ffmpeg};

/// The H.264 encoder: Apple's, through VideoToolbox. FFmpeg's own H.264 encoders are GPL or
/// OpenH264, which we may not ship (D2).
const H264: &str = "h264_videotoolbox";

/// FFmpeg's own AAC encoder (LGPL).
const AAC: &str = "aac";

/// How to write an MP4. [`EncodeOptions::new`] fills in the bit rates.
#[derive(Debug, Clone, PartialEq)]
pub struct EncodeOptions {
    /// Picture size; both even.
    pub width: u32,
    pub height: u32,
    /// Frames per second.
    pub fps: f64,
    /// Video bits per second.
    pub video_bitrate: u64,
    /// Audio samples per second; the audio is stereo.
    pub sample_rate: u32,
    /// Audio bits per second.
    pub audio_bitrate: u64,
}

impl EncodeOptions {
    /// Video at 12 Mbit/s for 1080p at 30 fps, scaled by pixels per second; AAC at 192 kbit/s.
    pub fn new(width: u32, height: u32, fps: f64, sample_rate: u32) -> EncodeOptions {
        let pixels = f64::from(width) * f64::from(height) * fps;
        let video = 12e6 * pixels / (1920.0 * 1080.0 * 30.0);
        EncodeOptions {
            width,
            height,
            fps,
            video_bitrate: video.clamp(1e6, 100e6) as u64,
            sample_rate,
            audio_bitrate: 192_000,
        }
    }
}

/// Writes one video stream and one stereo audio stream to an MP4 file. Call
/// [`Mp4Writer::finish`] at the end: without it the file is not playable.
///
/// Feed pictures and sound in about the order they play (sound up to each picture's time):
/// the file interleaves them, and a stream far ahead of the other is held in memory.
pub struct Mp4Writer {
    output: ffmpeg::format::context::Output,
    video: encoder::Video,
    audio: encoder::Audio,
    video_stream: usize,
    audio_stream: usize,
    /// Time base of the video encoder: one frame.
    frame_time: Rational,
    sample_time: Rational,
    width: u32,
    height: u32,
    sample_rate: u32,
    /// Samples per AAC frame.
    frame_size: usize,
    /// Pictures written.
    frames: i64,
    /// Sample frames sent to the encoder.
    samples: i64,
    /// Interleaved stereo samples not yet a whole AAC frame.
    pending: Vec<f32>,
}

impl Mp4Writer {
    /// Creates `path` (an existing file is replaced) and writes its header.
    pub fn create(path: &Path, options: &EncodeOptions) -> Result<Mp4Writer, Error> {
        crate::init()?;
        let (width, height) = (options.width, options.height);
        if width == 0 || height == 0 || width % 2 == 1 || height % 2 == 1 {
            return Err(Error::Media(format!(
                "the picture size must be even, not {width}×{height}"
            )));
        }
        if !options.fps.is_finite() || options.fps <= 0.0 || options.sample_rate == 0 {
            return Err(Error::Media(
                "the frame rate and sample rate must be above 0".into(),
            ));
        }
        let mut output = ffmpeg::format::output_as(path, "mp4")?;
        let global_header = output
            .format()
            .flags()
            .contains(ffmpeg::format::Flags::GLOBAL_HEADER);

        let h264 = encoder::find_by_name(H264).ok_or_else(|| {
            Error::Media(format!("this FFmpeg has no {H264} encoder (macOS only)"))
        })?;
        let rate = frame_rate(options.fps);
        let frame_time = rate.invert();
        let mut context = codec::Context::new_with_codec(h264).encoder().video()?;
        context.set_width(width);
        context.set_height(height);
        context.set_format(Pixel::NV12);
        context.set_time_base(frame_time);
        context.set_frame_rate(Some(rate));
        context.set_bit_rate(options.video_bitrate as usize);
        // A keyframe every 2 seconds, so the file seeks fast in an editor or player.
        context.set_gop((options.fps * 2.0).round().max(1.0) as u32);
        context.set_colorspace(ffmpeg::color::Space::BT709);
        context.set_color_range(ffmpeg::color::Range::MPEG);
        context.set_color_primaries(ffmpeg::color::Primaries::BT709);
        context.set_color_transfer_characteristic(ffmpeg::color::TransferCharacteristic::BT709);
        if global_header {
            context.set_flags(codec::Flags::GLOBAL_HEADER);
        }
        let mut settings = Dictionary::new();
        settings.set("profile", "high");
        // Apple's software encoder where the hardware one is missing, as in a virtual machine.
        // On a real Mac, VideoToolbox still takes the hardware encoder.
        settings.set("allow_sw", "1");
        let video = context.open_as_with(h264, settings)?;
        let mut stream = output.add_stream(h264)?;
        stream.set_time_base(frame_time);
        stream.set_parameters(&video);
        let video_stream = stream.index();

        let aac = encoder::find_by_name(AAC)
            .ok_or_else(|| Error::Media(format!("this FFmpeg has no {AAC} encoder")))?;
        let sample_time = Rational::new(1, options.sample_rate as i32);
        let mut context = codec::Context::new_with_codec(aac).encoder().audio()?;
        context.set_rate(options.sample_rate as i32);
        context.set_channel_layout(ChannelLayout::STEREO);
        context.set_format(Sample::F32(sample::Type::Planar));
        context.set_bit_rate(options.audio_bitrate as usize);
        context.set_time_base(sample_time);
        if global_header {
            context.set_flags(codec::Flags::GLOBAL_HEADER);
        }
        let audio = context.open_as(aac)?;
        let mut stream = output.add_stream(aac)?;
        stream.set_time_base(sample_time);
        stream.set_parameters(&audio);
        let audio_stream = stream.index();

        let mut header = Dictionary::new();
        header.set("movflags", "+faststart");
        output.write_header_with(header)?;
        let frame_size = (audio.frame_size() as usize).max(1);
        Ok(Mp4Writer {
            output,
            video,
            audio,
            video_stream,
            audio_stream,
            frame_time,
            sample_time,
            width,
            height,
            sample_rate: options.sample_rate,
            frame_size,
            frames: 0,
            samples: 0,
            pending: Vec::with_capacity(frame_size * 4),
        })
    }

    /// Adds the next picture: NV12, at the size the writer was made for. It shows for one frame.
    pub fn write_video(&mut self, picture: &VideoFrame) -> Result<(), Error> {
        if picture.format != PixelFormat::Nv12
            || (picture.width, picture.height) != (self.width, self.height)
        {
            return Err(Error::Media(format!(
                "the writer takes NV12 at {}×{}, not {:?} at {}×{}",
                self.width, self.height, picture.format, picture.width, picture.height
            )));
        }
        // A new frame each time: the encoder may still hold the last one.
        let mut frame = frame::Video::new(Pixel::NV12, self.width, self.height);
        let rows = [self.height as usize, self.height.div_ceil(2) as usize];
        for (i, plane) in picture.planes.iter().enumerate().take(2) {
            let stride = frame.stride(i);
            let data = frame.data_mut(i);
            for r in 0..rows[i] {
                let row = &plane.data[r * plane.stride..][..plane.stride];
                data[r * stride..][..row.len()].copy_from_slice(row);
            }
        }
        frame.set_color_space(ffmpeg::color::Space::BT709);
        frame.set_color_range(ffmpeg::color::Range::MPEG);
        frame.set_pts(Some(self.frames));
        self.frames += 1;
        self.video.send_frame(&frame)?;
        self.drain(Stream::Video)
    }

    /// Adds sound: interleaved stereo (left, right, ...), at the writer's sample rate, right
    /// after the sound written before.
    pub fn write_audio(&mut self, samples: &[f32]) -> Result<(), Error> {
        self.pending.extend_from_slice(samples);
        let whole = self.frame_size * 2;
        let mut used = 0;
        while self.pending.len() - used >= whole {
            self.send_audio(used, whole)?;
            used += whole;
        }
        self.pending.drain(..used);
        Ok(())
    }

    /// Pictures written so far.
    pub fn frames(&self) -> u64 {
        self.frames as u64
    }

    /// Seconds of sound written so far.
    pub fn audio_time(&self) -> f64 {
        (self.samples as f64 + (self.pending.len() / 2) as f64) / f64::from(self.sample_rate)
    }

    /// Encodes what is left and writes the index. The file is complete after this.
    pub fn finish(mut self) -> Result<(), Error> {
        if !self.pending.is_empty() {
            let left = self.pending.len() - self.pending.len() % 2;
            self.send_audio(0, left)?;
            self.pending.clear();
        }
        self.video.send_eof()?;
        self.drain(Stream::Video)?;
        self.audio.send_eof()?;
        self.drain(Stream::Audio)?;
        self.output.write_trailer()?;
        Ok(())
    }

    /// Sends `len` interleaved samples from `pending[from..]` as one AAC frame.
    fn send_audio(&mut self, from: usize, len: usize) -> Result<(), Error> {
        let count = len / 2;
        let samples = &self.pending[from..from + count * 2];
        let mut frame = frame::Audio::new(
            Sample::F32(sample::Type::Planar),
            count,
            ChannelLayout::STEREO,
        );
        frame.set_rate(self.sample_rate);
        for channel in 0..2 {
            let plane = frame.plane_mut::<f32>(channel);
            for (i, x) in plane.iter_mut().enumerate().take(count) {
                *x = samples[i * 2 + channel];
            }
        }
        frame.set_pts(Some(self.samples));
        self.samples += count as i64;
        self.audio.send_frame(&frame)?;
        self.drain(Stream::Audio)
    }

    /// Writes every packet the encoder of `stream` has ready.
    fn drain(&mut self, stream: Stream) -> Result<(), Error> {
        let (index, time_base) = match stream {
            Stream::Video => (self.video_stream, self.frame_time),
            Stream::Audio => (self.audio_stream, self.sample_time),
        };
        let file_time_base = self
            .output
            .stream(index)
            .expect("the stream was added in create")
            .time_base();
        loop {
            let mut packet = ffmpeg::Packet::empty();
            let got = match stream {
                Stream::Video => self.video.receive_packet(&mut packet),
                Stream::Audio => self.audio.receive_packet(&mut packet),
            };
            match got {
                Ok(()) => {
                    // VideoToolbox gives no duration; without one the file's edit list ends
                    // at the last frame's start, and players leave that frame out.
                    if matches!(stream, Stream::Video) && packet.duration() == 0 {
                        packet.set_duration(1);
                    }
                    packet.set_stream(index);
                    packet.rescale_ts(time_base, file_time_base);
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

#[derive(Clone, Copy)]
enum Stream {
    Video,
    Audio,
}

/// `fps` as a fraction: NTSC rates (23.976, 29.97, 59.94) as `n × 1000 / 1001`, others with the
/// smallest of a few common denominators that gives them exactly.
fn frame_rate(fps: f64) -> Rational {
    for base in [24, 30, 48, 60, 120] {
        let ntsc = f64::from(base) * 1000.0 / 1001.0;
        if (fps - ntsc).abs() < 0.001 {
            return Rational::new(base * 1000, 1001);
        }
    }
    for den in [1, 2, 4, 5, 10, 100, 1000] {
        let num = (fps * f64::from(den)).round();
        if (num / f64::from(den) - fps).abs() < 1e-9 && num < f64::from(i32::MAX) {
            return Rational::new(num as i32, den).reduce();
        }
    }
    Rational::from(fps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_rates_become_exact_fractions() {
        assert_eq!(frame_rate(30.0), Rational::new(30, 1));
        assert_eq!(frame_rate(29.97), Rational::new(30000, 1001));
        assert_eq!(frame_rate(23.976), Rational::new(24000, 1001));
        assert_eq!(frame_rate(59.94), Rational::new(60000, 1001));
        assert_eq!(frame_rate(12.5), Rational::new(25, 2));
        assert_eq!(frame_rate(25.0), Rational::new(25, 1));
    }

    #[test]
    fn the_video_bit_rate_follows_the_pixels_per_second() {
        assert_eq!(
            EncodeOptions::new(1920, 1080, 30.0, 48_000).video_bitrate,
            12_000_000
        );
        assert_eq!(
            EncodeOptions::new(1080, 1920, 30.0, 48_000).video_bitrate,
            12_000_000
        );
        assert_eq!(
            EncodeOptions::new(3840, 2160, 30.0, 48_000).video_bitrate,
            48_000_000
        );
        assert_eq!(
            EncodeOptions::new(320, 180, 30.0, 48_000).video_bitrate,
            1_000_000
        );
    }
}
