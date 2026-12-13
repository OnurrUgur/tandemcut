//! Video: decode with FFmpeg (VideoToolbox), compose with wgpu, hand BGRA frames to the UI.
//! Playback decodes ahead into a small queue; scrubbing serves "latest request wins".

use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use ffmpeg::ffi;
use ffmpeg_next as ffmpeg;

use crate::FPS;
use crate::compose::Compositor;

pub struct Composed {
    pub index: i64,
    pub bgra: Vec<u8>,
    pub size: (u32, u32),
    /// For a scrub: the request id and when it was made.
    pub request: Option<(u64, Instant)>,
    /// Time spent seeking and decoding, then composing and reading back.
    pub decode: Duration,
    pub compose: Duration,
}

struct Decoder {
    input: ffmpeg::format::context::Input,
    stream: usize,
    decoder: ffmpeg::decoder::Video,
    /// Seconds per pts tick, and the stream's first pts.
    tick: f64,
    start: i64,
    frame: ffmpeg::frame::Video,
    nv12: ffmpeg::frame::Video,
    scaler: Option<ffmpeg::software::scaling::Context>,
    eof: bool,
    /// While seeking: frames before this index are not shown, so non-reference ones are skipped.
    skip_before: Option<i64>,
}

impl Decoder {
    /// `hardware`: VideoToolbox (light, for playback) or FFmpeg's threaded software decoder
    /// (several frames at once, so a seek reaches its frame sooner).
    fn open(path: &Path, hardware: bool) -> Result<Self> {
        let input = ffmpeg::format::input(path)?;
        let stream = input
            .streams()
            .best(ffmpeg::media::Type::Video)
            .context("no video stream")?;
        let index = stream.index();
        let tb = stream.time_base();
        let start = if stream.start_time() == ffi::AV_NOPTS_VALUE {
            0
        } else {
            stream.start_time()
        };
        let mut ctx = ffmpeg::codec::context::Context::from_parameters(stream.parameters())?;
        let mut hw = false;
        if hardware {
            // SAFETY: plain FFmpeg calls; the device reference moves into the codec context,
            // which frees it.
            unsafe {
                let mut device: *mut ffi::AVBufferRef = ptr::null_mut();
                let r = ffi::av_hwdevice_ctx_create(
                    &mut device,
                    ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX,
                    ptr::null(),
                    ptr::null_mut(),
                    0,
                );
                if r >= 0 {
                    (*ctx.as_mut_ptr()).hw_device_ctx = device;
                    hw = true;
                }
            }
        }
        if hardware && !hw {
            eprintln!("VideoToolbox is not available; decoding in software");
        }
        if !hw {
            ctx.set_threading(ffmpeg::codec::threading::Config {
                kind: ffmpeg::codec::threading::Type::Frame,
                count: 0,
                ..Default::default()
            });
        }
        let decoder = ctx.decoder().video()?;
        Ok(Self {
            input,
            stream: index,
            decoder,
            tick: f64::from(tb.numerator()) / f64::from(tb.denominator()),
            start,
            frame: ffmpeg::frame::Video::empty(),
            nv12: ffmpeg::frame::Video::empty(),
            scaler: None,
            eof: false,
            skip_before: None,
        })
    }

    fn size(&self) -> (u32, u32) {
        (self.decoder.width(), self.decoder.height())
    }

    /// The next frame in decode order as (index, NV12 frame), or `None` at the end.
    fn next(&mut self) -> Result<Option<i64>> {
        loop {
            match self.decoder.receive_frame(&mut self.frame) {
                Ok(()) => {
                    let pts = self.frame.timestamp().or(self.frame.pts()).unwrap_or(0);
                    return Ok(Some(self.index(pts)));
                }
                Err(ffmpeg::Error::Eof) => return Ok(None),
                Err(ffmpeg::Error::Other { errno }) if errno == libc::EAGAIN => {}
                Err(e) => return Err(e.into()),
            }
            if self.eof {
                return Ok(None);
            }
            let mut packet = ffmpeg::Packet::empty();
            match packet.read(&mut self.input) {
                Ok(()) => {
                    if packet.stream() == self.stream {
                        let skip = match (self.skip_before, packet.pts()) {
                            (Some(before), Some(pts)) => self.index(pts) < before,
                            _ => false,
                        };
                        // SAFETY: a plain field of the open codec context, read before each packet.
                        unsafe {
                            (*self.decoder.as_mut_ptr()).skip_frame = if skip {
                                ffi::AVDiscard::AVDISCARD_NONREF
                            } else {
                                ffi::AVDiscard::AVDISCARD_DEFAULT
                            };
                        }
                        self.decoder.send_packet(&packet)?;
                    }
                }
                Err(ffmpeg::Error::Eof) => {
                    self.eof = true;
                    self.decoder.send_eof()?;
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn index(&self, pts: i64) -> i64 {
        ((pts - self.start) as f64 * self.tick * FPS).round() as i64
    }

    fn to_nv12(&mut self) -> Result<()> {
        let format: ffi::AVPixelFormat = self.frame.format().into();
        if format == ffi::AVPixelFormat::AV_PIX_FMT_VIDEOTOOLBOX {
            // SAFETY: both frames are valid; the transfer allocates the NV12 planes.
            let r = unsafe {
                ffi::av_frame_unref(self.nv12.as_mut_ptr());
                ffi::av_hwframe_transfer_data(self.nv12.as_mut_ptr(), self.frame.as_ptr(), 0)
            };
            if r < 0 {
                bail!("av_hwframe_transfer_data: {r}");
            }
            return Ok(());
        }
        let (w, h) = (self.frame.width(), self.frame.height());
        let scaler = match &mut self.scaler {
            Some(s) => s,
            None => self.scaler.insert(ffmpeg::software::scaling::Context::get(
                self.frame.format(),
                w,
                h,
                ffmpeg::format::Pixel::NV12,
                w,
                h,
                ffmpeg::software::scaling::Flags::POINT,
            )?),
        };
        scaler.run(&self.frame, &mut self.nv12)?;
        Ok(())
    }

    /// Seeks to the keyframe at or before `index`; the next frames lead up to it.
    fn seek(&mut self, index: i64) -> Result<()> {
        // +1 µs so a keyframe exactly at `index` is not missed by rounding.
        let ts = (index.max(0) as f64 / FPS * 1_000_000.0).round() as i64 + 1;
        self.input.seek(ts, ..ts)?;
        self.decoder.flush();
        self.eof = false;
        Ok(())
    }

    fn compose(&mut self, compositor: &mut Compositor, index: i64) -> Result<Vec<u8>> {
        self.to_nv12()?;
        Ok(compositor.compose(
            self.nv12.data(0),
            self.nv12.stride(0),
            self.nv12.data(1),
            self.nv12.stride(1),
            index,
        ))
    }
}

/// Playback decodes on VideoToolbox unless SPIKE_SOFTWARE_DECODE is set; scrubbing decodes in
/// software unless SPIKE_SCRUB_HW is set.
pub fn playback_hardware() -> bool {
    std::env::var_os("SPIKE_SOFTWARE_DECODE").is_none()
}

pub fn scrub_hardware() -> bool {
    std::env::var_os("SPIKE_SCRUB_HW").is_some()
}

/// Plays from frame 0: decodes and composes ahead into a queue of `depth` frames.
pub fn spawn_playback(path: PathBuf, size: (u32, u32), depth: usize) -> Receiver<Composed> {
    let (tx, rx) = sync_channel(depth);
    std::thread::Builder::new()
        .name("video".into())
        .spawn(move || {
            if let Err(e) = playback(&path, size, &tx) {
                eprintln!("video: {e:#}");
            }
        })
        .unwrap();
    rx
}

fn playback(path: &Path, size: (u32, u32), tx: &SyncSender<Composed>) -> Result<()> {
    let mut d = Decoder::open(path, playback_hardware())?;
    let mut c = Compositor::new(d.size(), size)?;
    loop {
        let t0 = Instant::now();
        let Some(index) = d.next()? else {
            return Ok(());
        };
        let t1 = Instant::now();
        // SPIKE_NO_COMPOSE (with SPIKE_NO_SHOW): decode only, to find a leak.
        let bgra = if std::env::var_os("SPIKE_NO_COMPOSE").is_some() {
            Vec::new()
        } else {
            d.compose(&mut c, index)?
        };
        let composed = Composed {
            index,
            bgra,
            size,
            request: None,
            decode: t1 - t0,
            compose: t1.elapsed(),
        };
        if tx.send(composed).is_err() {
            return Ok(());
        }
    }
}

/// The newest scrub request; older ones are dropped.
#[derive(Default)]
pub struct ScrubSlot {
    request: Mutex<Option<(u64, i64, Instant)>>,
    wake: Condvar,
    latest: AtomicU64,
}

impl ScrubSlot {
    pub fn request(&self, index: i64, at: Instant) -> u64 {
        let id = self.latest.fetch_add(1, Ordering::SeqCst) + 1;
        *self.request.lock().unwrap() = Some((id, index, at));
        self.wake.notify_one();
        id
    }

    fn newer_than(&self, id: u64) -> bool {
        self.latest.load(Ordering::SeqCst) > id
    }
}

pub fn spawn_scrub(path: PathBuf, size: (u32, u32), slot: Arc<ScrubSlot>) -> Receiver<Composed> {
    let (tx, rx) = sync_channel(4);
    std::thread::Builder::new()
        .name("scrub".into())
        .spawn(move || {
            if let Err(e) = scrub(&path, size, &slot, &tx) {
                eprintln!("scrub: {e:#}");
            }
        })
        .unwrap();
    rx
}

fn scrub(path: &Path, size: (u32, u32), slot: &ScrubSlot, tx: &SyncSender<Composed>) -> Result<()> {
    let mut d = Decoder::open(path, scrub_hardware())?;
    let mut c = Compositor::new(d.size(), size)?;
    // The decoder's position: the index of the last frame it returned, to skip a seek when the
    // target is just ahead (dragging forward).
    let mut at: Option<i64> = None;
    loop {
        let (id, target, made) = {
            let mut guard = slot.request.lock().unwrap();
            loop {
                if let Some(r) = guard.take() {
                    break r;
                }
                guard = slot.wake.wait(guard).unwrap();
            }
        };
        let t0 = Instant::now();
        d.skip_before = (std::env::var_os("SPIKE_NO_SKIP").is_none()).then_some(target);
        // Seek unless the target is a few frames ahead of where the decoder already is. If a
        // seek lands past the target, seek again a second earlier.
        let seek = !matches!(at, Some(a) if target > a && target - a <= 15);
        let mut back = 0;
        let mut stale = false;
        let mut found = None;
        'search: loop {
            if seek {
                d.seek(target - back)?;
            }
            let mut first = true;
            while let Some(index) = d.next()? {
                at = Some(index);
                if seek && first && index > target && back < 600 {
                    back += 30;
                    continue 'search;
                }
                first = false;
                if index >= target {
                    found = Some(index);
                    break 'search;
                }
                if slot.newer_than(id) {
                    stale = true;
                    break 'search;
                }
            }
            break;
        }
        if stale {
            continue;
        }
        let Some(index) = found else { continue };
        let t1 = Instant::now();
        let bgra = d.compose(&mut c, index)?;
        let composed = Composed {
            index,
            bgra,
            size,
            request: Some((id, made)),
            decode: t1 - t0,
            compose: t1.elapsed(),
        };
        match tx.try_send(composed) {
            Ok(()) | Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => return Ok(()),
        }
    }
}
