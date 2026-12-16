//! Frame-accurate decoding of a time range with flat memory (#10).
//!
//! Times are seconds from the start of the file, as the container starts it: the same origin for
//! video and audio, so a clip's `in` means the same moment in both. A frame is found by its
//! presentation time, never by its index, so variable-frame-rate sources work. The decoder holds at
//! most two decoded frames of its own (the one handed out last and one read ahead), plus what
//! FFmpeg's decode threads hold, so memory does not grow with the length of the video (D10).
//!
//! Video decodes in software, or on VideoToolbox on macOS when asked ([`Hardware`]), with a
//! fallback to software wherever VideoToolbox cannot decode.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use ffmpeg::util::error::EAGAIN;
use ffmpeg_next as ffmpeg;

use crate::Error;

#[cfg(target_os = "macos")]
use crate::videotoolbox;

/// Other systems have no VideoToolbox: their decoders always run in software.
#[cfg(not(target_os = "macos"))]
mod videotoolbox {
    use ffmpeg_next as ffmpeg;

    pub(crate) fn attach(_: &mut ffmpeg::codec::Context) -> bool {
        false
    }

    pub(crate) fn is_hardware(_: &ffmpeg::frame::Video) -> bool {
        false
    }

    pub(crate) fn download(
        frame: &ffmpeg::frame::Video,
    ) -> Result<ffmpeg::frame::Video, ffmpeg::Error> {
        Ok(frame.clone())
    }
}

/// How far ahead of the current position a [`VideoDecoder::seek`] still decodes forward instead
/// of seeking: about one keyframe interval of common files.
const FORWARD_WINDOW: f64 = 2.0;

/// Pixel layout of decoded frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// Two planes: luma, then interleaved chroma (U, V) at half size. What the GPU path takes.
    Nv12,
    /// One plane of 8-bit red, green, blue, alpha. What the CPU path takes.
    Rgba,
}

impl PixelFormat {
    fn ffmpeg(self) -> ffmpeg::format::Pixel {
        match self {
            PixelFormat::Nv12 => ffmpeg::format::Pixel::NV12,
            PixelFormat::Rgba => ffmpeg::format::Pixel::RGBA,
        }
    }
}

/// When a [`VideoDecoder`] decodes on VideoToolbox, Apple's hardware decoder (macOS only).
///
/// VideoToolbox uses about a tenth of the CPU time per frame. On an M1 Pro it is still slower
/// than the threaded software decoder for 1080p, and as it hands out one frame at a time, exact
/// seeks in H.264 are slower too. `examples/decode_speed.rs` measures both.
///
/// Where VideoToolbox cannot decode, the decoder falls back to software by itself: on other
/// systems, for a codec, profile, size or pixel format VideoToolbox does not take, when the device
/// does not open, and when it fails in the middle of a stream. [`VideoDecoder::hardware`] says
/// which one decodes.
///
/// On a virtual Mac, such as CI's hosted runner, only HEVC decodes on VideoToolbox: there it gives
/// H.264 wrong colours (#85).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Hardware {
    /// Software only.
    #[default]
    Off,
    /// VideoToolbox for runs of frames: [`VideoDecoder::frames`] and the
    /// [`VideoDecoder::next_frame`] calls after it. A [`VideoDecoder::seek`] decodes in software.
    /// For a render or playback, which should leave the CPU free (D10).
    Ranges,
    /// VideoToolbox for everything, seeks too: the least CPU.
    Always,
}

/// How to open a [`VideoDecoder`].
#[derive(Debug, Clone, Copy)]
pub struct VideoOptions {
    pub format: PixelFormat,
    /// Software decode threads. Each holds a frame, so more threads also mean more memory.
    pub threads: usize,
    /// When to decode on VideoToolbox. Off by default.
    pub hardware: Hardware,
}

impl Default for VideoOptions {
    fn default() -> Self {
        VideoOptions {
            format: PixelFormat::Nv12,
            threads: default_threads(),
            hardware: Hardware::Off,
        }
    }
}

/// `min(4, cores / 2)`, at least 1: enough to keep up, while leaving the machine usable (D10).
pub fn default_threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    (cores / 2).clamp(1, 4)
}

/// How far back, in seconds, a frame out of the decoder may be from the one before it and still
/// be taken for one put out of order and dropped, in the frames after a decode error (see
/// `next_raw`).
const OUT_OF_ORDER: f64 = 0.5;

/// One plane of a decoded frame, rows packed one after another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane {
    pub data: Vec<u8>,
    /// Bytes per row.
    pub stride: usize,
}

/// A decoded frame, turned upright: `width` and `height` are as shown.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoFrame {
    /// When the frame starts showing, in seconds.
    pub pts: f64,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    /// NV12: luma, then chroma. RGBA: one plane.
    pub planes: Vec<Plane>,
}

/// Decodes one video stream of a file.
pub struct VideoDecoder {
    path: PathBuf,
    input: ffmpeg::format::context::Input,
    stream: usize,
    /// FFmpeg's threaded software decoder.
    software: ffmpeg::decoder::Video,
    /// The VideoToolbox decoder; `None` when it is not wanted, cannot decode this stream, or
    /// failed.
    hardware: Option<ffmpeg::decoder::Video>,
    /// Whether `hardware` decodes now; otherwise `software` does.
    on_hardware: bool,
    mode: Hardware,
    time_base: f64,
    /// Start of the file in the stream's time base: time 0.
    origin: f64,
    rotation: u32,
    /// Mirrored left to right before the turn: a JPEG's EXIF can ask for it.
    mirror: bool,
    format: PixelFormat,
    scaler: Option<(
        ffmpeg::format::Pixel,
        u32,
        u32,
        ffmpeg::software::scaling::Context,
    )>,
    /// A frame decoded but not handed out yet.
    ahead: Option<ffmpeg::frame::Video>,
    /// The frame handed out last, still showing until `ahead` starts.
    last: Option<ffmpeg::frame::Video>,
    /// Presentation time of the frame handed out last.
    position: Option<f64>,
    /// Where the file was last sought to, in seconds.
    sought: f64,
    /// Presentation time of the last packet sent to the decoder since then.
    sent_at: Option<f64>,
    /// Software decode threads.
    threads: u32,
    /// How many more frames out of the software decoder may come out of order after a decode
    /// error, and are dropped if they do (`next_raw`).
    reorder_left: u32,
    /// The pts of the first key packet since then: the keyframe decoding starts from (`i64::MIN`
    /// when it has none). `None` until that packet is read.
    keyframe: Option<i64>,
    /// Presentation time of the last frame the decoder put out since then.
    decoded: Option<f64>,
    /// While seeking to this time, frames that end before it and that no other frame refers to
    /// are not decoded.
    skip_before: Option<f64>,
    /// The latest start of a frame that may have been left out that way.
    skipped: Option<f64>,
    /// Test hook: VideoToolbox fails after this many more frames.
    fail_after: Option<u32>,
    /// Test hook: copying a VideoToolbox frame into memory fails after this many more copies.
    fail_copy_after: Option<u32>,
    /// Test hook: every packet's duration seems to reach the seek target.
    durations_lie: bool,
    /// The time of the first damage decoding met: a packet the decoder refused, or a frame
    /// FFmpeg flagged as corrupt or concealed (#106).
    damaged: Option<f64>,
    sent_eof: bool,
    done: bool,
}

impl VideoDecoder {
    /// Opens the first video stream of `path` (cover pictures are skipped).
    pub fn open(path: &Path, opts: VideoOptions) -> Result<VideoDecoder, Error> {
        crate::init()?;
        let mut input = ffmpeg::format::input(path)?;
        let stream = input
            .streams()
            .find(|s| {
                s.parameters().medium() == ffmpeg::media::Type::Video
                    && !s
                        .disposition()
                        .contains(ffmpeg::format::stream::Disposition::ATTACHED_PIC)
            })
            .ok_or_else(|| Error::Media(format!("{} has no video", path.display())))?;
        let index = stream.index();
        let time_base = f64::from(stream.time_base());
        let orientation = crate::probe::orientation(&stream, path);
        let mut context = ffmpeg::codec::Context::from_parameters(stream.parameters())?;
        let mut threading =
            ffmpeg::codec::threading::Config::kind(ffmpeg::codec::threading::Type::Frame);
        threading.count = opts.threads.max(1);
        context.set_threading(threading);
        // A still picture is decoded strictly: a cut or broken one then comes out as an error
        // (noted as damage), not as a picture with a block of flat colour where the rest was
        // (#106). Video stays lenient, so one broken packet does not stop a long recording.
        //
        // HEVC is the exception (#131). FFmpeg's HEVC decoder conceals damage without saying so:
        // no error, no corrupt flag, nothing logged. The one check it has is the decoded picture
        // MD5 hash some encoders write after each frame (x265 `--hash 1`; FFmpeg ignores the CRC
        // and checksum kinds): with `crccheck` it compares the hash, and with `explode` a frame
        // that fails comes out as an error, so it is noted as damage. Before FFmpeg 7.1 the frame
        // is also left out, so the frame before it shows; from 7.1 the error comes from
        // receiving a frame and the failed one still comes out, as FFmpeg concealed it. A file
        // without the hash (most cameras, iPhone too) still decodes as before, its damage
        // unreported.
        let id = stream.parameters().id();
        let image = crate::probe::is_image(id.name(), input.format().name());
        let strictness = if image {
            Some("explode")
        } else if id == ffmpeg::codec::Id::HEVC {
            Some("crccheck+explode")
        } else {
            None
        };
        let software = match strictness {
            Some(err_detect) => {
                let codec = ffmpeg::decoder::find(id).ok_or(ffmpeg::Error::DecoderNotFound)?;
                let mut strict = ffmpeg::Dictionary::new();
                strict.set("err_detect", err_detect);
                context.decoder().open_as_with(codec, strict)?.video()?
            }
            None => context.decoder().video()?,
        };
        let hardware = match opts.hardware {
            Hardware::Off => None,
            Hardware::Ranges | Hardware::Always => open_hardware(stream.parameters()),
        };
        crate::demux::only(&mut input, index);
        let origin = origin(&input) / time_base;
        Ok(VideoDecoder {
            path: path.to_path_buf(),
            input,
            stream: index,
            software,
            on_hardware: hardware.is_some(),
            hardware,
            mode: opts.hardware,
            time_base,
            origin,
            rotation: orientation.rotation,
            mirror: orientation.mirror,
            format: opts.format,
            scaler: None,
            ahead: None,
            last: None,
            position: None,
            sought: 0.0,
            sent_at: None,
            threads: u32::try_from(opts.threads.max(1)).unwrap_or(u32::MAX),
            reorder_left: 0,
            keyframe: None,
            decoded: None,
            skip_before: None,
            skipped: None,
            fail_after: None,
            fail_copy_after: None,
            durations_lie: false,
            damaged: None,
            sent_eof: false,
            done: false,
        })
    }

    /// The time, in seconds from the start, of the first damage met so far: a packet the decoder
    /// refused, or a frame FFmpeg decoded only in part and filled in (a cut JPEG's lower half, a
    /// video frame after a broken packet). `None` while all was whole. Frames still come out:
    /// whether damage is an error is the caller's call (#106).
    pub fn damaged(&self) -> Option<f64> {
        self.damaged
    }

    /// Notes damage at `t` seconds, keeping the earliest.
    fn note_damage(&mut self, t: f64) {
        self.damaged = Some(self.damaged.map_or(t, |first| first.min(t)));
    }

    /// Width and height as shown, after rotation.
    pub fn size(&self) -> (u32, u32) {
        let (w, h) = (self.software.width(), self.software.height());
        if self.rotation % 180 == 90 {
            (h, w)
        } else {
            (w, h)
        }
    }

    /// Whether frames come from VideoToolbox now (with [`Hardware::Ranges`], not after a seek).
    /// Turns false for good when VideoToolbox falls back to software, which may only show at the
    /// first frame it decodes.
    pub fn hardware(&self) -> bool {
        self.on_hardware
    }

    /// The frame that shows at `t` seconds: the last one that starts at or before `t`, or the first
    /// frame when `t` is before it. `None` only for a stream with no frames.
    pub fn seek(&mut self, t: f64) -> Result<Option<VideoFrame>, Error> {
        self.seek_on(t, self.mode == Hardware::Always)
    }

    /// The next frame after the one handed out last, in presentation order.
    pub fn next_frame(&mut self) -> Result<Option<VideoFrame>, Error> {
        self.skip_before = None;
        match self.next_raw()? {
            Some(frame) => self.show(frame).map(Some),
            None => Ok(None),
        }
    }

    /// Every frame that shows between `from` and `to` seconds: the one showing at `from`, then each
    /// that starts before `to`.
    pub fn frames(&mut self, from: f64, to: f64) -> Frames<'_> {
        Frames {
            decoder: self,
            from,
            to,
            started: false,
        }
    }

    /// Test hook: VideoToolbox fails as if broken after `frames` more decoded frames, so the
    /// fallback to software can be tested. Not part of the API.
    #[doc(hidden)]
    pub fn fail_hardware_after(&mut self, frames: u32) {
        self.fail_after = Some(frames);
    }

    /// Test hook: copying a VideoToolbox frame into memory fails as if broken after `copies` more
    /// frames handed out, so the fallback to software there can be tested. Not part of the API.
    #[doc(hidden)]
    pub fn fail_hardware_copy_after(&mut self, copies: u32) {
        self.fail_copy_after = Some(copies);
    }

    /// Test hook: while seeking, every frame before the target that no other frame refers to is
    /// left out, as if each packet's duration reached the target. The seek must notice when it
    /// left out the frame showing there. Not part of the API.
    #[doc(hidden)]
    pub fn pretend_durations_lie(&mut self) {
        self.durations_lie = true;
    }

    /// [`VideoDecoder::seek`] on VideoToolbox (when it can) or in software.
    fn seek_on(&mut self, t: f64, hardware: bool) -> Result<Option<VideoFrame>, Error> {
        // Frames before the target that no other frame refers to are left out: VideoToolbox
        // then reaches the target about a quarter sooner in a file with B-frames (#6, #10). A
        // left-out frame can still be the one showing at `t`, in a file whose frame durations
        // are off; then the seek runs again without leaving anything out.
        let mut skip = true;
        loop {
            self.skip_before = skip.then_some(t);
            self.skipped = None;
            let same_decoder = self.wants(hardware) == self.on_hardware;
            let near_ahead = skip
                && same_decoder
                && matches!(self.position, Some(p) if p <= t && t - p < FORWARD_WINDOW);
            if !near_ahead {
                self.reposition(t, hardware)?;
            }
            let mut current = if near_ahead { self.last.take() } else { None };
            loop {
                let Some(frame) = self.next_raw()? else {
                    break;
                };
                if self.time(&frame) > t + 1e-9 && current.is_some() {
                    self.ahead = Some(frame);
                    break;
                }
                let late = self.time(&frame) > t + 1e-9;
                current = Some(frame);
                if late {
                    break;
                }
            }
            self.skip_before = None;
            let missed = matches!((&current, self.skipped),
                (Some(frame), Some(skipped)) if skipped > self.time(frame) + 1e-9);
            if skip && missed {
                skip = false;
                continue;
            }
            // Past the last frame: that last frame still shows.
            return match current {
                Some(frame) => self.show(frame).map(Some),
                None => Ok(None),
            };
        }
    }

    /// Whether asking for VideoToolbox gets it.
    fn wants(&self, hardware: bool) -> bool {
        hardware && self.hardware.is_some()
    }

    /// The decoder that decodes now.
    fn decoder(&mut self) -> &mut ffmpeg::decoder::Video {
        match &mut self.hardware {
            Some(hardware) if self.on_hardware => hardware,
            _ => &mut self.software,
        }
    }

    /// Picks VideoToolbox (when asked and it can) or software, then seeks to the frame showing at
    /// `t`.
    fn reposition(&mut self, t: f64, hardware: bool) -> Result<(), Error> {
        let hardware = self.wants(hardware);
        if hardware != self.on_hardware {
            // Let go of the frames the other decoder holds.
            self.decoder().flush();
            self.on_hardware = hardware;
        }
        self.last = None;
        self.position = None;
        self.jump(t)
    }

    /// Seeks the file to the keyframe at or before `t` and empties the decoder, going further back
    /// while the first frame after the seek still starts after `t`. That first frame is read
    /// ahead.
    fn jump(&mut self, t: f64) -> Result<(), Error> {
        let mut back = 0.0;
        loop {
            let target = (t - back).max(0.0);
            self.seek_file(target)?;
            if target <= 0.0 {
                return Ok(());
            }
            match self.next_raw()? {
                Some(frame) if self.time(&frame) <= t + 1e-9 => {
                    self.ahead = Some(frame);
                    return Ok(());
                }
                // Nothing at or before t near here: try a second further back, then more.
                _ => back = if back == 0.0 { 1.0 } else { back * 2.0 },
            }
        }
    }

    /// Seeks the file to the keyframe at or before `target` and empties the decoder.
    fn seek_file(&mut self, target: f64) -> Result<(), Error> {
        let ts = ((target + self.origin * self.time_base) * 1e6).floor() as i64;
        // A seek can fail on a file without an index; reading from the start then still works.
        // Time 0 is always the start of the file: in MPEG-TS, a seek to its timestamp can land
        // after the first keyframe. When even the seek to the start fails, the file is opened
        // again: a JPEG's demuxer needs that (#99). For video that seek failing was an error
        // before, so opening again only ever turns an error into a working start.
        if (target <= 0.0 || self.input.seek(ts, ..ts).is_err())
            && self.input.seek(i64::MIN, ..).is_err()
        {
            self.reopen_file()?;
        }
        if self.on_hardware {
            self.reopen_hardware();
        } else {
            self.software.flush();
        }
        self.ahead = None;
        self.sought = target;
        self.sent_at = None;
        self.reorder_left = 0;
        self.keyframe = None;
        self.decoded = None;
        self.sent_eof = false;
        self.done = false;
        Ok(())
    }

    /// Opens the file again, at its start, for a demuxer that cannot seek back to it. A JPEG's
    /// (`jpeg_pipe`) cannot seek at all before it has read a packet, nor after a seek to a later
    /// time failed (#99).
    fn reopen_file(&mut self) -> Result<(), Error> {
        let mut input = ffmpeg::format::input(&self.path)?;
        crate::demux::only(&mut input, self.stream);
        self.input = input;
        Ok(())
    }

    /// Starts VideoToolbox again with a new decoder. A flush is not enough: VideoToolbox keeps
    /// the frames it decoded before, and after a seek into an open GOP, frames then refer to
    /// those and show wrong pictures. When no new decoder opens, software carries on.
    fn reopen_hardware(&mut self) {
        let stream = self.input.stream(self.stream).expect("the decoded stream");
        self.hardware = open_hardware(stream.parameters());
        if self.hardware.is_none() {
            tracing::warn!("VideoToolbox does not open again; decoding in software from here");
            self.on_hardware = false;
            self.software.flush();
        }
    }

    fn time(&self, frame: &ffmpeg::frame::Video) -> f64 {
        let ts = frame.timestamp().or(frame.pts()).unwrap_or(0);
        (ts as f64 - self.origin) * self.time_base
    }

    /// The next decoded frame, the one read ahead first. Falls back to software when VideoToolbox
    /// fails.
    fn next_raw(&mut self) -> Result<Option<ffmpeg::frame::Video>, Error> {
        loop {
            if let Some(frame) = self.ahead.take() {
                return Ok(Some(frame));
            }
            match self.decode() {
                Ok(Some(frame)) => {
                    let t = self.time(&frame);
                    // With frame threads, FFmpeg 7.1's HEVC decoder can put a frame out after a
                    // later one at the end of a run of frames that failed their hash (#131). Such
                    // a frame, in the twice-threads frames after a decode error, is dropped, so
                    // times only go forward there; a bigger step back is a jump in the file's
                    // timestamps and passes. A file that decodes without error is left as it is.
                    let armed = self.reorder_left > 0;
                    self.reorder_left = self.reorder_left.saturating_sub(1);
                    if armed
                        && self
                            .decoded
                            .is_some_and(|last| t < last && last - t < OUT_OF_ORDER)
                    {
                        continue;
                    }
                    self.decoded = Some(t);
                    return Ok(Some(frame));
                }
                Ok(None) => return Ok(None),
                Err(e) if self.on_hardware => self.fall_back(&e)?,
                Err(e) => return Err(e),
            }
        }
    }

    /// Carries on in software from where VideoToolbox stopped: the frames after the last one it
    /// put out come next, as if nothing happened.
    fn fall_back(&mut self, error: &Error) -> Result<(), Error> {
        tracing::warn!("VideoToolbox failed ({error}); decoding in software from here");
        self.hardware = None;
        self.on_hardware = false;
        let Some(decoded) = self.decoded else {
            // Nothing came out since the last seek: seek there again.
            return self.seek_file(self.sought);
        };
        self.jump(decoded)?;
        while let Some(frame) = self.next_raw()? {
            if self.time(&frame) > decoded + 1e-9 {
                self.ahead = Some(frame);
                break;
            }
        }
        Ok(())
    }

    /// The next frame out of the decoder that decodes now: in memory from software, still on the
    /// GPU from VideoToolbox.
    fn decode(&mut self) -> Result<Option<ffmpeg::frame::Video>, Error> {
        let mut frame = ffmpeg::frame::Video::empty();
        loop {
            if self.done {
                return Ok(None);
            }
            match self.decoder().receive_frame(&mut frame) {
                Ok(()) => {
                    if self.on_hardware {
                        // Left on the GPU: copied into memory only when handed out (`show`).
                        self.check_hardware(&frame)?;
                    } else {
                        range_in_format(&mut frame);
                    }
                    if frame.is_corrupt() || frame.has_decode_errors() {
                        self.note_damage(self.time(&frame));
                    }
                    return Ok(Some(frame));
                }
                Err(ffmpeg::Error::Eof) => {
                    self.done = true;
                    return Ok(None);
                }
                Err(ffmpeg::Error::Other { errno }) if errno == EAGAIN => {}
                // A frame the software decoder could not make: noted, and decoding goes on. It
                // was decoded from the packet sent last, or, with frame threads, one of the few
                // before it (HEVC's failed hash from FFmpeg 7.1 comes this way); never before
                // the seek target, where a still picture's damage counts.
                Err(ffmpeg::Error::InvalidData) if !self.on_hardware => {
                    let at = self.sent_at.map_or(self.sought, |t| t.max(self.sought));
                    self.note_damage(at);
                    self.reorder_left = self.threads.saturating_mul(2);
                }
                Err(e) => return Err(e.into()),
            }
            if self.sent_eof {
                self.done = true;
                return Ok(None);
            }
            self.feed()?;
        }
    }

    /// An error when VideoToolbox did not decode a frame it put out, or the test hook says it
    /// broke: either way, decoding falls back to software.
    fn check_hardware(&mut self, frame: &ffmpeg::frame::Video) -> Result<(), Error> {
        if !videotoolbox::is_hardware(frame) {
            return Err(Error::Media(
                "VideoToolbox does not decode this stream".to_owned(),
            ));
        }
        if let Some(left) = &mut self.fail_after {
            if *left == 0 {
                return Err(Error::Media("test hook: VideoToolbox broke".to_owned()));
            }
            *left -= 1;
        }
        Ok(())
    }

    /// Hands out a decoded frame, first copying it into memory when it is still on the GPU. Only
    /// a frame handed out is copied: a seek on VideoToolbox passes every frame from the keyframe
    /// to the target, and copying each of them was most of a far seek's time (#100). When the
    /// copy fails, the same frame is found again in software.
    fn show(&mut self, frame: ffmpeg::frame::Video) -> Result<VideoFrame, Error> {
        if !videotoolbox::is_hardware(&frame) {
            return self.hand_out(&frame);
        }
        let copied = match &mut self.fail_copy_after {
            Some(0) => Err(Error::Media("test hook: the copy broke".to_owned())),
            left => {
                if let Some(left) = left {
                    *left -= 1;
                }
                videotoolbox::download(&frame).map_err(Error::from)
            }
        };
        match copied {
            Ok(mut copied) => {
                range_in_format(&mut copied);
                self.hand_out(&copied)
            }
            Err(e) => {
                tracing::warn!("VideoToolbox failed ({e}); decoding in software from here");
                let t = self.time(&frame);
                drop(frame);
                self.hardware = None;
                self.on_hardware = false;
                self.position = None;
                self.last = None;
                self.seek_on(t, false)?
                    .ok_or_else(|| Error::Media("the frame is gone in software".to_owned()))
            }
        }
    }

    /// Sends the next packet of the stream to the decoder, or the end of the stream.
    fn feed(&mut self) -> Result<(), Error> {
        loop {
            // A fresh packet for every read: `av_read_frame` does not release what a reused
            // packet holds, so each skipped packet of another stream would leak.
            let mut packet = ffmpeg::Packet::empty();
            match packet.read(&mut self.input) {
                Ok(()) if packet.stream() == self.stream => {
                    let pts = packet.pts();
                    if self.keyframe.is_none() && packet.is_key() {
                        self.keyframe = Some(pts.unwrap_or(i64::MIN));
                    }
                    if self.on_hardware && self.unusable_after_seek(pts) {
                        continue;
                    }
                    let skip = self.skippable(&packet);
                    let hardware = self.on_hardware;
                    let decoder = self.decoder();
                    decoder.skip_frame(if skip {
                        ffmpeg::Discard::NonReference
                    } else {
                        ffmpeg::Discard::Default
                    });
                    match decoder.send_packet(&packet) {
                        Ok(()) => {
                            if let Some(pts) = pts {
                                self.sent_at = Some((pts as f64 - self.origin) * self.time_base);
                            }
                            return Ok(());
                        }
                        // A broken packet: skip it, as players do. On VideoToolbox, it falls
                        // back instead: software may still read the packet.
                        Err(ffmpeg::Error::InvalidData) if !hardware => {
                            let at = pts.map_or(self.sought, |pts| {
                                (pts as f64 - self.origin) * self.time_base
                            });
                            self.note_damage(at);
                            return Ok(());
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                Ok(()) => {}
                // From the start of the file to its end, no key packet came for VideoToolbox:
                // software reads the stream as it is. Elsewhere `jump` goes further back.
                Err(ffmpeg::Error::Eof)
                    if self.on_hardware && self.keyframe.is_none() && self.sought <= 0.0 =>
                {
                    return Err(Error::Media(
                        "no key packet after the seek for VideoToolbox".to_owned(),
                    ));
                }
                Err(ffmpeg::Error::Eof) => {
                    self.decoder().send_eof()?;
                    self.sent_eof = true;
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Whether a packet after a seek is one a new VideoToolbox decoder cannot decode, and fails
    /// on (#85):
    /// - one before the first key packet, where a demuxer lands between keyframes (MPEG-TS does);
    /// - an open GOP's leading frame: shown before the keyframe, decoded after it, and referring
    ///   to frames before it.
    ///
    /// Software makes something of them, so only VideoToolbox leaves them out. None of them is
    /// the frame showing at the seek's target: when one would be, `jump` goes further back.
    fn unusable_after_seek(&self, pts: Option<i64>) -> bool {
        match (self.keyframe, pts) {
            (None, _) => true,
            (Some(key), Some(pts)) => pts < key,
            (Some(_), None) => false,
        }
    }

    /// Whether a packet's frame may be left undecoded while seeking: the frame after it starts at
    /// or before the target, so it is not the one showing there. Only a frame no other frame
    /// refers to is left out.
    fn skippable(&mut self, packet: &ffmpeg::Packet) -> bool {
        let (Some(before), Some(pts)) = (self.skip_before, packet.pts()) else {
            return false;
        };
        let duration = packet.duration();
        let time = |ts: i64| (ts as f64 - self.origin) * self.time_base;
        let lie = self.durations_lie && time(pts) < before;
        if !lie && (duration <= 0 || time(pts + duration) > before + 1e-9) {
            return false;
        }
        self.skipped = Some(self.skipped.map_or(time(pts), |s| s.max(time(pts))));
        true
    }

    /// Converts, turns upright and remembers the position.
    fn hand_out(&mut self, frame: &ffmpeg::frame::Video) -> Result<VideoFrame, Error> {
        let pts = self.time(frame);
        self.position = Some(pts);
        self.last = Some(frame.clone());
        let (src, w, h) = (frame.format(), frame.width(), frame.height());
        let target = self.format.ffmpeg();
        if !matches!(&self.scaler, Some((f, sw, sh, _)) if *f == src && *sw == w && *sh == h) {
            let ctx = ffmpeg::software::scaling::Context::get(
                src,
                w,
                h,
                target,
                w,
                h,
                ffmpeg::software::scaling::Flags::BILINEAR
                    | ffmpeg::software::scaling::Flags::ACCURATE_RND,
            )?;
            self.scaler = Some((src, w, h, ctx));
        }
        let mut out = ffmpeg::frame::Video::empty();
        let (_, _, _, scaler) = self.scaler.as_mut().expect("set above");
        scaler.run(frame, &mut out)?;

        let mut planes = Vec::new();
        let mut size = (w, h);
        for (index, (pw, ph, bpp)) in plane_sizes(self.format, w, h).into_iter().enumerate() {
            let mut packed = pack(
                out.data(index),
                out.stride(index),
                pw as usize * bpp,
                ph as usize,
            );
            if self.mirror {
                mirror(&mut packed, pw as usize, bpp);
            }
            let (data, rw) = match self.rotation {
                0 => (packed, pw as usize),
                degrees => {
                    let (data, rw, _) = rotate(&packed, pw as usize, ph as usize, bpp, degrees);
                    (data, rw)
                }
            };
            if index == 0 {
                size = if self.rotation % 180 == 90 {
                    (h, w)
                } else {
                    (w, h)
                };
            }
            planes.push(Plane {
                data,
                stride: rw * bpp,
            });
        }
        Ok(VideoFrame {
            pts,
            width: size.0,
            height: size.1,
            format: self.format,
            planes,
        })
    }
}

/// Puts a picture's range into its format, where swscale reads it: full-range YUV is `yuvj…`,
/// limited range is the plain format. The H.264 decoder gives full range as `yuvj…`, but the HEVC
/// decoder marks it in `color_range` alone, and VideoToolbox gives it as NV12 marked full range
/// (`download` turns that into `yuvj420p`). So every path takes the range from `color_range`.
/// 10-bit formats have no `yuvj` form: they stay as they are, read as limited range.
fn range_in_format(frame: &mut ffmpeg::frame::Video) {
    use ffmpeg::color::Range;
    use ffmpeg::format::Pixel;
    const PAIRS: [(Pixel, Pixel); 5] = [
        (Pixel::YUV420P, Pixel::YUVJ420P),
        (Pixel::YUV422P, Pixel::YUVJ422P),
        (Pixel::YUV444P, Pixel::YUVJ444P),
        (Pixel::YUV440P, Pixel::YUVJ440P),
        (Pixel::YUV411P, Pixel::YUVJ411P),
    ];
    let format = frame.format();
    let to = match frame.color_range() {
        Range::JPEG => PAIRS
            .iter()
            .find(|(plain, _)| *plain == format)
            .map(|p| p.1),
        Range::MPEG => PAIRS.iter().find(|(_, full)| *full == format).map(|p| p.0),
        _ => None,
    };
    if let Some(to) = to {
        frame.set_format(to);
    }
}

/// A VideoToolbox decoder for a stream, or `None` when VideoToolbox cannot have it.
fn open_hardware(parameters: ffmpeg::codec::Parameters) -> Option<ffmpeg::decoder::Video> {
    let mut context = ffmpeg::codec::Context::from_parameters(parameters).ok()?;
    if !videotoolbox::attach(&mut context) {
        return None;
    }
    context
        .decoder()
        .video()
        .inspect_err(|e| tracing::debug!("VideoToolbox decoder does not open ({e})"))
        .ok()
}

/// The iterator [`VideoDecoder::frames`] returns.
pub struct Frames<'a> {
    decoder: &'a mut VideoDecoder,
    from: f64,
    to: f64,
    started: bool,
}

impl Iterator for Frames<'_> {
    type Item = Result<VideoFrame, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        let frame = if self.started {
            self.decoder.next_frame()
        } else {
            self.started = true;
            let hardware = self.decoder.mode != Hardware::Off;
            self.decoder.seek_on(self.from, hardware)
        };
        match frame {
            Ok(Some(f)) if !self.started_after_end(&f) => Some(Ok(f)),
            Ok(_) => None,
            Err(e) => Some(Err(e)),
        }
    }
}

impl Frames<'_> {
    /// [`VideoDecoder::damaged`] of the decoder these frames come from.
    pub fn damaged(&self) -> Option<f64> {
        self.decoder.damaged()
    }

    /// A frame after the first that starts at or after `to` is outside the range.
    fn started_after_end(&self, frame: &VideoFrame) -> bool {
        frame.pts >= self.to - 1e-9 && frame.pts > self.from + 1e-9
    }
}

/// `(width, height, bytes per pixel)` of each plane.
fn plane_sizes(format: PixelFormat, w: u32, h: u32) -> Vec<(u32, u32, usize)> {
    match format {
        PixelFormat::Rgba => vec![(w, h, 4)],
        PixelFormat::Nv12 => vec![(w, h, 1), (w.div_ceil(2), h.div_ceil(2), 2)],
    }
}

/// Rows of `row` bytes out of a buffer with `stride` bytes per row.
fn pack(data: &[u8], stride: usize, row: usize, rows: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(row * rows);
    for r in 0..rows {
        out.extend_from_slice(&data[r * stride..r * stride + row]);
    }
    out
}

/// Mirrors a packed picture `w` elements of `bpp` bytes wide left to right, in place.
fn mirror(data: &mut [u8], w: usize, bpp: usize) {
    for row in data.chunks_exact_mut(w * bpp) {
        for x in 0..w / 2 {
            let (left, right) = (x * bpp, (w - 1 - x) * bpp);
            for b in 0..bpp {
                row.swap(left + b, right + b);
            }
        }
    }
}

/// Turns a packed picture of `w`×`h` elements of `bpp` bytes counterclockwise by `degrees`
/// (0, 90, 180 or 270). Returns the picture and its new width and height.
fn rotate(data: &[u8], w: usize, h: usize, bpp: usize, degrees: u32) -> (Vec<u8>, usize, usize) {
    if degrees == 0 {
        return (data.to_vec(), w, h);
    }
    let (nw, nh) = if degrees == 180 { (w, h) } else { (h, w) };
    let mut out = vec![0u8; data.len()];
    for y in 0..nh {
        for x in 0..nw {
            let (sx, sy) = match degrees {
                90 => (w - 1 - y, x),
                180 => (w - 1 - x, h - 1 - y),
                _ => (y, h - 1 - x),
            };
            let s = (sy * w + sx) * bpp;
            let d = (y * nw + x) * bpp;
            out[d..d + bpp].copy_from_slice(&data[s..s + bpp]);
        }
    }
    (out, nw, nh)
}

/// Where the file starts, in seconds: the earliest start of its audio and video streams. Both
/// decoders count time from here, so they agree.
fn origin(input: &ffmpeg::format::context::Input) -> f64 {
    input
        .streams()
        .filter(|s| {
            matches!(
                s.parameters().medium(),
                ffmpeg::media::Type::Video | ffmpeg::media::Type::Audio
            )
        })
        .filter(|s| s.start_time() != i64::MIN)
        .map(|s| s.start_time() as f64 * f64::from(s.time_base()))
        .fold(None, |m: Option<f64>, t| Some(m.map_or(t, |m| m.min(t))))
        .unwrap_or(0.0)
}

/// A block of decoded audio: stereo, 32-bit float, interleaved (left, right, left, ...), at the
/// rate the [`AudioDecoder`] was opened with.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioBlock {
    /// When the first sample plays, in seconds.
    pub start: f64,
    pub samples: Vec<f32>,
}

impl AudioBlock {
    /// Number of sample frames (one left and one right sample each).
    pub fn frames(&self) -> usize {
        self.samples.len() / 2
    }
}

/// A jump forward in the audio's timestamps longer than this is a gap in the sound, filled with
/// silence: a recording that was paused, or files joined (#94). A jump back longer than this
/// drops the overlap. Shorter ones are timing jitter and are left alone, and so is a longer one
/// that the next frame takes back: only an offset that persists moves the sound (#154).
const AUDIO_GAP: f64 = 0.01;

/// A last frame that overlaps the one before it by at most this keeps its sound, as the end of
/// a file from some AAC encoders needs (#154); a longer overlap is dropped as anywhere else.
const LAST_FRAME_OVERLAP: f64 = 0.025;

/// A seek starts decoding at least this far before the time asked, and at least two frames
/// before it, so the frame at that time is placed after the one before it, as when reading
/// from the start: a frame the timestamps put out of line is resynced or not the same way (#154).
const SEEK_LEAD: f64 = 0.1;

/// Length of the fades around a resync, in milliseconds: before and after the silence for a
/// gap, and across the join where an overlap was dropped, so neither clicks (#154).
const RESYNC_FADE_MS: u32 = 3;

/// Sample frames of silence in one block, at most: a gap can last hours.
const SILENCE_BLOCK: usize = 8192;

/// What the resampler puts out: packed f32.
const SAMPLE_FORMAT: ffmpeg::format::Sample =
    ffmpeg::format::Sample::F32(ffmpeg::format::sample::Type::Packed);

/// Output sound kept back to cross-fade with what follows a dropped overlap: the last sample
/// frames before the drop, faded out as the sound after it fades in.
struct CrossFade {
    /// Interleaved stereo samples still to blend, the earliest first.
    samples: Vec<f32>,
    /// Sample frames the whole fade takes, as if all were kept back; the weights depend on it
    /// alone, so a seek that kept fewer back blends them the same.
    length: usize,
    /// Sample frames already blended.
    done: usize,
}

/// How a decoded frame is placed in the sound.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    /// At its timestamp, which is within jitter of where the sound has got to.
    AtStamp,
    /// Right after the last frame: its timestamp was jitter the next frame took back.
    Continuing,
    /// At its timestamp, with silence before it or the overlap dropped: the offset persists.
    Resync,
}

/// Sound decoded and ready to hand out, in order.
enum Pending {
    /// Interleaved stereo samples.
    Samples(Vec<f32>),
    /// This many sample frames of silence, for a gap in the timestamps.
    Silence(usize),
}

/// Decodes the first audio stream of a file, resampled to stereo f32 at a chosen rate.
///
/// The blocks run on without a break from the first one's start, as the mixer reads them: where
/// the file's timestamps jump forward and stay there, the decoder hands out silence for the time
/// between, where they jump back it drops the overlap, and where the audio starts after the file
/// does (after its video), silence leads up to it. See D20 in `docs/decisions.md`.
pub struct AudioDecoder {
    input: ffmpeg::format::context::Input,
    stream: usize,
    decoder: ffmpeg::decoder::Audio,
    time_base: f64,
    origin: f64,
    rate: u32,
    resampler: Option<ffmpeg::software::resampling::Context>,
    /// The source is mono: resampled as mono, then copied to both sides.
    mono: bool,
    /// Time of the next sample handed out, once known.
    next_start: Option<f64>,
    /// Sample frames to drop before handing out, after a seek. A gap in the timestamps counts
    /// as its length in sample frames.
    skip: usize,
    /// Source time just after the last decoded frame, to find gaps in the timestamps.
    frame_end: Option<f64>,
    /// Sound ready to hand out, before decoding more.
    pending: VecDeque<Pending>,
    /// The seek target, until the first block after the seek is known.
    seek_to: Option<f64>,
    /// How far before the target the file was sought, in seconds; `None` after a seek to the
    /// start of the file, before which there is nothing.
    back: Option<f64>,
    /// A frame whose timestamp is off by more than jitter, kept until the next one shows
    /// whether the offset persists, with its start.
    held: Option<(ffmpeg::frame::Audio, f64)>,
    /// The last few sample frames resampled, kept back to fade them out before a gap or
    /// cross-fade them over a dropped overlap.
    tail: Vec<f32>,
    /// After the silence for a gap: how many sample frames of the fade-in have passed.
    fade_in: Option<usize>,
    /// After a dropped overlap: the fade across the join.
    cross: Option<CrossFade>,
    /// Sample frames the resyncs so far owe the timestamps (negative: handed out too many),
    /// less than one, so many short ones in a row do not add up (#154).
    owed: f64,
    /// Test hook: the next seek lands after its target.
    land_late: bool,
    sent_eof: bool,
    flushed: bool,
}

impl AudioDecoder {
    /// Opens the first audio stream of `path`; blocks come at `sample_rate` Hz.
    pub fn open(path: &Path, sample_rate: u32) -> Result<AudioDecoder, Error> {
        crate::init()?;
        let mut input = ffmpeg::format::input(path)?;
        let stream = input
            .streams()
            .find(|s| s.parameters().medium() == ffmpeg::media::Type::Audio)
            .ok_or_else(|| Error::NoAudio(path.display().to_string()))?;
        let index = stream.index();
        let time_base = f64::from(stream.time_base());
        let mut decoder = ffmpeg::codec::Context::from_parameters(stream.parameters())?.decoder();
        // With the packets' time base, FFmpeg moves a frame's timestamp when it trims the
        // encoder delay off it (MP3, an MP4 cut mid-stream), so the trim is not read as a gap.
        decoder.set_packet_time_base(stream.time_base());
        let decoder = decoder.audio()?;
        crate::demux::only(&mut input, index);
        let origin = origin(&input);
        Ok(AudioDecoder {
            input,
            stream: index,
            decoder,
            time_base,
            origin,
            rate: sample_rate,
            resampler: None,
            mono: false,
            next_start: None,
            skip: 0,
            frame_end: None,
            pending: VecDeque::new(),
            seek_to: Some(0.0),
            back: None,
            held: None,
            tail: Vec::new(),
            fade_in: None,
            cross: None,
            owed: 0.0,
            land_late: false,
            sent_eof: false,
            flushed: false,
        })
    }

    /// Moves to `t` seconds: the next block starts exactly there. Before the start of the audio,
    /// it is silence up to it (#153).
    pub fn seek(&mut self, t: f64) -> Result<(), Error> {
        let t = t.max(0.0);
        self.seek_to = Some(t);
        let rate = self.decoder.rate();
        let frame = if rate > 0 {
            f64::from(self.decoder.frame_size()) / f64::from(rate)
        } else {
            0.0
        };
        self.seek_file(t, SEEK_LEAD.max(2.0 * frame))
    }

    /// Test hook: the next seek that searches the file lands about 50 ms after its target, as a
    /// demuxer might, and the decoder must step back. Not part of the API.
    #[doc(hidden)]
    pub fn pretend_seek_lands_late(&mut self) {
        self.land_late = true;
    }

    /// Seeks the file to `back` seconds before `t`. Time 0 and before is the start of the file,
    /// as for the video.
    fn seek_file(&mut self, t: f64, back: f64) -> Result<(), Error> {
        let at = t - back;
        let ts = ((at + self.origin) * 1e6).floor() as i64;
        if at <= 0.0 || self.input.seek(ts, ..ts).is_err() {
            self.input.seek(i64::MIN, ..)?;
            self.back = None;
        } else {
            self.back = Some(back);
        }
        if self.back.is_some() && std::mem::take(&mut self.land_late) {
            // Drop this stream's packets up to 50 ms after the target. (The start of the file is
            // never late.)
            loop {
                let mut packet = ffmpeg::Packet::empty();
                packet.read(&mut self.input)?;
                let time = packet.pts().unwrap_or(0) as f64 * self.time_base - self.origin;
                if packet.stream() == self.stream && time > t + 0.05 {
                    break;
                }
            }
        }
        self.decoder.flush();
        self.resampler = None;
        self.next_start = None;
        self.skip = 0;
        self.frame_end = None;
        self.pending.clear();
        self.held = None;
        self.tail.clear();
        self.fade_in = None;
        self.cross = None;
        self.owed = 0.0;
        self.sent_eof = false;
        self.flushed = false;
        Ok(())
    }

    /// After a seek, whether the first decoded frame, at `start`, came after the target: then
    /// the file is sought further back (1 s, then twice as far each time, then the start of the
    /// file) and decoding starts again. Only before the start of the audio may it come later.
    fn landed_late(&mut self, start: f64) -> Result<bool, Error> {
        let (Some(t), Some(back)) = (self.seek_to, self.back) else {
            return Ok(false);
        };
        if start <= t + 0.5 / f64::from(self.rate) {
            return Ok(false);
        }
        self.seek_file(t, if back > 0.0 { back * 2.0 } else { 1.0 })?;
        Ok(true)
    }

    /// The next block, or `None` at the end of the audio.
    pub fn next_block(&mut self) -> Result<Option<AudioBlock>, Error> {
        loop {
            if let Some(block) = self.take_pending() {
                return Ok(Some(block));
            }
            let mut frame = ffmpeg::frame::Audio::empty();
            match self.decoder.receive_frame(&mut frame) {
                Ok(()) => self.receive(frame)?,
                Err(ffmpeg::Error::Eof) => {
                    if let Some((frame, start)) = self.held.take() {
                        // Nothing follows to show the offset persists. A gap still gets its
                        // silence; a short overlap at the very end (the last frame of some AAC
                        // encoders) keeps its sound, a longer one is dropped.
                        let end = self.frame_end.unwrap_or(start);
                        self.place(frame, start, last_place(start, end))?;
                    } else if !self.flushed && self.resampler.is_some() {
                        self.flushed = true;
                        self.flush_resampler()?;
                    } else if !self.release_tail() {
                        return Ok(None);
                    }
                }
                Err(ffmpeg::Error::Other { errno }) if errno == EAGAIN => {
                    self.feed()?;
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn feed(&mut self) -> Result<(), Error> {
        loop {
            // A fresh packet for every read: `av_read_frame` does not release what a reused
            // packet holds, so each skipped packet of another stream would leak.
            let mut packet = ffmpeg::Packet::empty();
            match packet.read(&mut self.input) {
                Ok(()) if packet.stream() == self.stream => {
                    match self.decoder.send_packet(&packet) {
                        Ok(()) | Err(ffmpeg::Error::InvalidData) => return Ok(()),
                        Err(e) => return Err(e.into()),
                    }
                }
                Ok(()) => {}
                Err(ffmpeg::Error::Eof) => {
                    if !self.sent_eof {
                        self.decoder.send_eof()?;
                        self.sent_eof = true;
                    }
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// The next block of what is ready to hand out, if anything is.
    fn take_pending(&mut self) -> Option<AudioBlock> {
        let samples = match self.pending.pop_front()? {
            Pending::Samples(samples) => samples,
            Pending::Silence(frames) => {
                let now = frames.min(SILENCE_BLOCK);
                if frames > now {
                    self.pending.push_front(Pending::Silence(frames - now));
                }
                vec![0.0; now * 2]
            }
        };
        let start = self.next_start.unwrap_or(0.0);
        self.next_start = Some(start + (samples.len() / 2) as f64 / f64::from(self.rate));
        Some(AudioBlock { start, samples })
    }

    /// Takes a decoded frame. One whose timestamp is off from where the sound has got to by more
    /// than jitter waits for the next: if that one is where the sound would be without the
    /// offset, the offset was jitter and the frame plays on without a break; otherwise the sound
    /// moves to the timestamps (#94, #154).
    fn receive(&mut self, frame: ffmpeg::frame::Audio) -> Result<(), Error> {
        let start = self.start_of(&frame);
        if self.next_start.is_none() && self.held.is_none() && self.landed_late(start)? {
            return Ok(());
        }
        if let Some((held, held_start)) = self.held.take() {
            let end = self.frame_end.unwrap_or(held_start);
            let place = if (start - (end + duration(&held))).abs() <= AUDIO_GAP {
                Place::Continuing
            } else {
                Place::Resync
            };
            self.place(held, held_start, place)?;
        }
        if let Some(end) = self.frame_end
            && (start - end).abs() > AUDIO_GAP
        {
            self.held = Some((frame, start));
            return Ok(());
        }
        self.place(frame, start, Place::AtStamp)
    }

    /// Where a frame's timestamp puts it, in seconds of the source.
    fn start_of(&self, frame: &ffmpeg::frame::Audio) -> f64 {
        frame.timestamp().or(frame.pts()).unwrap_or(0) as f64 * self.time_base - self.origin
    }

    /// Sample frames each resync fade takes.
    fn fade_frames(&self) -> usize {
        (self.rate * RESYNC_FADE_MS / 1000).max(1) as usize
    }

    /// Resamples a decoded frame into what is ready to hand out, dropping the samples before a
    /// seek target. A resync puts silence for a gap first, or drops the overlap.
    fn place(
        &mut self,
        mut frame: ffmpeg::frame::Audio,
        start: f64,
        place: Place,
    ) -> Result<(), Error> {
        let end = self.frame_end;
        if place == Place::Resync
            && let Some(end) = end
        {
            self.resync(start - end)?;
        }
        self.frame_end = Some(match (place, end) {
            (Place::Continuing, Some(end)) => end + duration(&frame),
            _ => start + duration(&frame),
        });
        if frame.channel_layout().is_empty() {
            frame.set_channel_layout(ffmpeg::ChannelLayout::default(i32::from(frame.channels())));
        }
        if self.resampler.is_none() {
            // Mono stays mono here and is copied to both sides below, at full level as editors
            // play it; FFmpeg's own upmix would lower it by 3 dB.
            self.mono = frame.channels() == 1;
            self.resampler = Some(ffmpeg::software::resampling::Context::get(
                frame.format(),
                frame.channel_layout(),
                frame.rate(),
                SAMPLE_FORMAT,
                self.layout(),
                self.rate,
            )?);
        }
        if self.next_start.is_none() {
            // The first block starts exactly where it was asked. Asked before the sound starts
            // (a file whose audio begins after its video), silence fills the time up to it, so
            // the sound plays at its own time (#153); asked after it, the samples before go.
            let seek_to = self.seek_to.take().unwrap_or(start);
            let late = ((start - seek_to) * f64::from(self.rate)).round();
            if late > 0.0 {
                self.pending.push_back(Pending::Silence(late as usize));
            }
            self.skip = (-late).max(0.0) as usize;
            self.next_start = Some(seek_to);
        }
        let layout = self.layout();
        let resampler = self.resampler.as_mut().expect("set above");
        // Room for the samples the rate change adds, and what the resampler holds back.
        let room = (frame.samples() as u64 * u64::from(self.rate) / u64::from(frame.rate().max(1)))
            as usize
            + 256;
        let mut out = ffmpeg::frame::Audio::new(SAMPLE_FORMAT, room, layout);
        resampler.run(&frame, &mut out)?;
        self.push(&out);
        Ok(())
    }

    /// Moves the sound by `offset` seconds: silence for a gap, the overlap dropped for a jump
    /// back. The sample count carries its rounding over to the next resync. A gap fades the
    /// sound out before the silence and in after it; a drop cross-fades the sound before it
    /// with what follows it, over the same time, so the count stays as the timestamps give it.
    fn resync(&mut self, offset: f64) -> Result<(), Error> {
        let exact = offset * f64::from(self.rate) + self.owed;
        let frames = exact.round();
        self.owed = exact - frames;
        self.finish_cross();
        self.fade_in = None;
        let fade = self.fade_frames();
        if frames > 0.0 {
            // What the resampler holds back belongs before the gap. The gap is counted by time,
            // so a seek into it or past it lands on the right sample (#94).
            self.flush_resampler()?;
            let gap = frames as usize;
            let kept = self.tail.len() / 2;
            for (i, lr) in self.tail.chunks_mut(2).enumerate() {
                // The last sample frame is 1 before the gap.
                let to_gap = kept - i;
                if to_gap <= fade {
                    let weight = to_gap as f32 / (fade + 1) as f32;
                    lr[0] *= weight;
                    lr[1] *= weight;
                }
            }
            self.release_tail();
            let skipped = self.skip.min(gap);
            self.skip -= skipped;
            if gap > skipped {
                self.pending.push_back(Pending::Silence(gap - skipped));
            }
            // The fade-in counts from the end of the gap: what a seek skips after it counts
            // too, so a seek fades the same samples as reading through.
            self.fade_in = Some(0);
        } else if frames < 0.0 {
            // A frame that starts before the last one ended: its overlap is dropped, so the
            // sound stays at its timestamps.
            let overlap = (-frames) as usize;
            let length = overlap.min(fade);
            let kept = length.min(self.tail.len() / 2);
            let samples = self.tail.split_off(self.tail.len() - kept * 2);
            self.skip += overlap - kept;
            if kept > 0 {
                self.cross = Some(CrossFade {
                    samples,
                    length,
                    done: 0,
                });
            }
        }
        Ok(())
    }

    /// Hands out what a cross-fade kept back and did not blend: the sound ended before the
    /// fade did, or another resync came first.
    fn finish_cross(&mut self) {
        if let Some(cross) = self.cross.take() {
            self.tail
                .extend_from_slice(&cross.samples[cross.done * 2..]);
        }
    }

    /// Queues the sound kept back for fades; whether there was any.
    fn release_tail(&mut self) -> bool {
        self.finish_cross();
        if self.tail.is_empty() {
            return false;
        }
        self.pending
            .push_back(Pending::Samples(std::mem::take(&mut self.tail)));
        true
    }

    /// Hands out what the resampler still holds and drops it, so the next frame starts a new one.
    fn flush_resampler(&mut self) -> Result<(), Error> {
        let layout = self.layout();
        let Some(mut resampler) = self.resampler.take() else {
            return Ok(());
        };
        let mut out = ffmpeg::frame::Audio::new(SAMPLE_FORMAT, 4096, layout);
        resampler.flush(&mut out)?;
        self.push(&out);
        Ok(())
    }

    /// Queues resampled sound to hand out, less the sample frames still to skip, with any fade
    /// after a resync. The last few sample frames stay back for a fade before the next one.
    fn push(&mut self, out: &ffmpeg::frame::Audio) {
        let count = out.samples();
        let drop = self.skip.min(count);
        self.skip -= drop;
        // The new sound goes after what the last frame kept back, in one buffer: the frame is
        // copied once.
        let kept_back = self.tail.len();
        let mut all = Vec::with_capacity(kept_back + (count - drop) * 2);
        all.append(&mut self.tail);
        if self.mono {
            all.extend(
                out.plane::<f32>(0)[drop..count]
                    .iter()
                    .flat_map(|&s| [s, s]),
            );
        } else {
            all.extend(
                out.plane::<(f32, f32)>(0)[drop..count]
                    .iter()
                    .flat_map(|&(l, r)| [l, r]),
            );
        }
        let samples = &mut all[kept_back..];
        let fade = self.fade_frames();
        if let Some(passed) = self.fade_in.as_mut() {
            *passed += drop;
            for lr in samples.chunks_mut(2) {
                if *passed >= fade {
                    break;
                }
                let weight = (*passed + 1) as f32 / (fade + 1) as f32;
                lr[0] *= weight;
                lr[1] *= weight;
                *passed += 1;
            }
            if *passed >= fade {
                self.fade_in = None;
            }
        }
        if let Some(cross) = self.cross.as_mut() {
            let kept = cross.samples.len() / 2;
            for lr in samples.chunks_mut(2) {
                if cross.done == kept {
                    break;
                }
                // The sample frame `to_join` before the end of the dropped overlap.
                let to_join = kept - cross.done;
                let weight = (cross.length - to_join + 1) as f32 / (cross.length + 1) as f32;
                let before = &cross.samples[cross.done * 2..cross.done * 2 + 2];
                lr[0] = before[0] * (1.0 - weight) + lr[0] * weight;
                lr[1] = before[1] * (1.0 - weight) + lr[1] * weight;
                cross.done += 1;
            }
            if cross.done == kept {
                self.cross = None;
            }
        }
        let keep = fade * 2;
        if all.len() > keep {
            self.tail = all[all.len() - keep..].to_vec();
            all.truncate(all.len() - keep);
            self.pending.push_back(Pending::Samples(all));
        } else {
            self.tail = all;
        }
    }

    /// What the resampler puts out: mono for a mono source, otherwise stereo.
    fn layout(&self) -> ffmpeg::ChannelLayout {
        if self.mono {
            ffmpeg::ChannelLayout::MONO
        } else {
            ffmpeg::ChannelLayout::STEREO
        }
    }
}

/// Where a held frame goes when it is the last one, at `start`, after sound up to `end`: a gap
/// gets its silence, an overlap up to [`LAST_FRAME_OVERLAP`] keeps its sound, a longer one is
/// dropped.
fn last_place(start: f64, end: f64) -> Place {
    if start > end || end - start > LAST_FRAME_OVERLAP {
        Place::Resync
    } else {
        Place::Continuing
    }
}

/// How long a decoded audio frame plays, in seconds.
fn duration(frame: &ffmpeg::frame::Audio) -> f64 {
    frame.samples() as f64 / f64::from(frame.rate().max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_turns_counterclockwise() {
        // 3x2:  a b c
        //       d e f
        let p = b"abcdef";
        assert_eq!(rotate(p, 3, 2, 1, 90), (b"cfbead".to_vec(), 2, 3));
        assert_eq!(rotate(p, 3, 2, 1, 180), (b"fedcba".to_vec(), 3, 2));
        assert_eq!(rotate(p, 3, 2, 1, 270), (b"daebfc".to_vec(), 2, 3));
        // Two bytes per element stay together.
        assert_eq!(rotate(b"aAbB", 2, 1, 2, 90), (b"bBaA".to_vec(), 1, 2));
    }

    /// FFmpeg keeps timestamps in order when it writes a file, so the fixtures cannot hold a
    /// last frame stamped far too early; the rule is checked here instead (#154).
    #[test]
    fn a_last_frame_keeps_a_short_overlap_only() {
        assert_eq!(
            last_place(8.0, 8.012),
            Place::Continuing,
            "12 ms, as AAC ends"
        );
        assert_eq!(
            last_place(8.0, 8.024),
            Place::Continuing,
            "just under the limit"
        );
        assert_eq!(last_place(7.0, 8.0), Place::Resync, "1 s early");
        assert_eq!(last_place(8.03, 8.0), Place::Resync, "a gap");
    }
}
