//! Preview spike for issue #6. Usage:
//!
//!     preview-spike <clip.mp4> <540|1080> <play|scrub|drag> <out.json> [seconds]
//!
//! Each mode runs on its own, writes its numbers to `out.json` and quits.

mod audio;
mod compose;
mod frame_rate;
mod video;

use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    App, Bounds, Context, ImageSource, MouseButton, MouseDownEvent, MouseMoveEvent, Render,
    RenderImage, Window, WindowBounds, WindowKind, WindowOptions, div, img, prelude::*, px, rgb,
    size,
};
use serde_json::json;

pub const FPS: f64 = 30.0;

/// Start-up milestones, in ms since `main` began.
static MAIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
static MILESTONES: std::sync::Mutex<Vec<(&'static str, f64)>> = std::sync::Mutex::new(Vec::new());

fn milestone(name: &'static str) {
    let ms = MAIN
        .get()
        .map(|t| t.elapsed().as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    MILESTONES.lock().unwrap().push((name, ms));
}
const FRAMES: i64 = 18_000; // 10 minutes
/// Playback is measured from this audio time on, to leave start-up out.
const WARMUP: f64 = 2.0;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Play,
    Scrub,
    Drag,
}

struct Args {
    clip: PathBuf,
    size: (u32, u32),
    mode: Mode,
    out: PathBuf,
    seconds: f64,
}

fn args() -> Args {
    let a: Vec<String> = std::env::args().collect();
    let usage = "preview-spike <clip> <540|1080> <play|scrub|drag> <out.json> [seconds]";
    let size = match a.get(2).map(String::as_str) {
        Some("540") => (960, 540),
        Some("1080") => (1920, 1080),
        _ => panic!("{usage}"),
    };
    let mode = match a.get(3).map(String::as_str) {
        Some("play") => Mode::Play,
        Some("scrub") => Mode::Scrub,
        Some("drag") => Mode::Drag,
        _ => panic!("{usage}"),
    };
    Args {
        clip: a.get(1).expect(usage).into(),
        size,
        mode,
        out: a.get(4).expect(usage).into(),
        seconds: a.get(5).map(|s| s.parse().unwrap()).unwrap_or(60.0),
    }
}

fn wall_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

fn cpu_seconds() -> f64 {
    // SAFETY: getrusage fills the struct we pass.
    let mut r: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut r) };
    let t = |v: libc::timeval| v.tv_sec as f64 + v.tv_usec as f64 / 1e6;
    t(r.ru_utime) + t(r.ru_stime)
}

/// (current, lifetime peak) physical footprint in bytes: what Activity Monitor calls "Memory".
fn footprint() -> (u64, u64) {
    // SAFETY: proc_pid_rusage fills a rusage_info_v4 for our own pid.
    let mut r: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V4,
            (&mut r as *mut libc::rusage_info_v4).cast(),
        )
    };
    if ok == 0 {
        (r.ri_phys_footprint, r.ri_lifetime_max_phys_footprint)
    } else {
        (0, 0)
    }
}

/// The median of the last `n` values.
fn percentile_last(v: &[f64], n: usize) -> Option<f64> {
    (!v.is_empty()).then(|| percentile(&v[v.len().saturating_sub(n)..], 0.5))
}

fn percentile(v: &[f64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    s[((s.len() - 1) as f64 * p).round() as usize]
}

struct Player {
    args: Args,
    started: Instant,
    spawned_ns: Option<u128>,
    image: Option<Arc<RenderImage>>,
    shown: i64,
    first_frame: Option<(Instant, u128)>,
    // Playback
    frames: Option<Receiver<video::Composed>>,
    ahead: VecDeque<video::Composed>,
    audio: Option<audio::Audio>,
    presented: Vec<(i64, f64)>,
    flashes: Vec<(i64, f64)>,
    late: u64,
    audio_started: bool,
    // Scrubbing
    slot: Arc<video::ScrubSlot>,
    scrubbed: Option<Receiver<video::Composed>>,
    plan: Vec<i64>,
    next: usize,
    waiting: Option<(u64, i64, Instant)>,
    last_request: Option<Instant>,
    latencies: Vec<f64>,
    decode_ms: Vec<f64>,
    compose_ms: Vec<f64>,
    drag_shown: Vec<(i64, f64)>,
    drag_final: Option<f64>,
    // Resources over the measured window
    window_start: Option<(Instant, f64)>,
    window_end: Option<(Instant, f64)>,
    peak_footprint: u64,
    footprint_series: Vec<(f64, f64)>,
    last_sample: Instant,
    renders: u64,
    last_render: Option<Instant>,
    intervals: Vec<f64>,
    window_intervals: Vec<f64>,
    active_renders: u64,
    done: bool,
}

impl Player {
    fn new(args: Args) -> Self {
        let slot = Arc::new(video::ScrubSlot::default());
        let (frames, audio, scrubbed) = match args.mode {
            Mode::Play => (
                Some(video::spawn_playback(args.clip.clone(), args.size, 8)),
                Some(audio::Audio::start(args.clip.clone()).expect("audio")),
                None,
            ),
            Mode::Scrub | Mode::Drag => {
                let rx = video::spawn_scrub(args.clip.clone(), args.size, slot.clone());
                slot.request(0, Instant::now());
                (None, None, Some(rx))
            }
        };
        // 100 scrubs to places spread over the clip (a fixed pseudo-random sequence).
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let plan = match args.mode {
            Mode::Scrub => (0..100)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    (x % FRAMES as u64) as i64
                })
                .collect(),
            // A drag: 300 mouse moves 10 ms apart, 20 frames each, across 200 s of the clip.
            Mode::Drag => (0..300).map(|i| 6000 + i * 20).collect(),
            Mode::Play => Vec::new(),
        };
        Self {
            spawned_ns: std::env::var("SPIKE_SPAWN_NS")
                .ok()
                .and_then(|s| s.parse().ok()),
            started: Instant::now(),
            args,
            image: None,
            shown: -1,
            first_frame: None,
            frames,
            ahead: VecDeque::new(),
            audio,
            presented: Vec::new(),
            flashes: Vec::new(),
            late: 0,
            audio_started: false,
            slot,
            scrubbed,
            plan,
            next: 0,
            waiting: None,
            last_request: None,
            latencies: Vec::new(),
            decode_ms: Vec::new(),
            compose_ms: Vec::new(),
            drag_shown: Vec::new(),
            drag_final: None,
            window_start: None,
            window_end: None,
            peak_footprint: 0,
            footprint_series: Vec::new(),
            last_sample: Instant::now(),
            renders: 0,
            last_render: None,
            intervals: Vec::new(),
            window_intervals: Vec::new(),
            active_renders: 0,
            done: false,
        }
    }

    fn show(&mut self, frame: video::Composed, window: &mut Window) {
        let (w, h) = frame.size;
        // SPIKE_NO_SHOW: count the frame as shown but don't hand it to GPUI (to find a leak).
        if std::env::var_os("SPIKE_NO_SHOW").is_some() {
            self.shown = frame.index;
            if self.first_frame.is_none() {
                self.first_frame = Some((Instant::now(), wall_ns()));
            }
            return;
        }
        let buffer = image::RgbaImage::from_raw(w, h, frame.bgra).expect("frame size");
        let new = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
            buffer
        )]));
        if let Some(old) = self.image.replace(new) {
            let _ = window.drop_image(old);
        }
        self.shown = frame.index;
        if self.first_frame.is_none() {
            milestone("first_frame_shown");
            self.first_frame = Some((Instant::now(), wall_ns()));
        }
        // SPIKE_SAVE_FRAME=<index>: save that composed frame next to the results.
        if std::env::var("SPIKE_SAVE_FRAME")
            .ok()
            .and_then(|v| v.parse().ok())
            == Some(self.shown)
        {
            let _ = self.save_png(w, h);
        }
    }

    fn save_png(&self, w: u32, h: u32) -> anyhow::Result<()> {
        let bgra = self.image.as_ref().unwrap().as_bytes(0).unwrap();
        let rgba: Vec<u8> = bgra
            .chunks_exact(4)
            .flat_map(|p| [p[2], p[1], p[0], 255])
            .collect();
        image::RgbaImage::from_raw(w, h, rgba)
            .unwrap()
            .save(self.args.out.with_extension("png"))?;
        Ok(())
    }

    fn tick_play(&mut self, window: &mut Window) {
        let audio = self.audio.take().unwrap();
        self.tick_play_with(&audio, window);
        self.audio = Some(audio);
    }

    fn tick_play_with(&mut self, audio: &audio::Audio, window: &mut Window) {
        let rx = self.frames.as_ref().unwrap();
        // Pull what the decoder has ready.
        while self.ahead.len() < 8 {
            match rx.try_recv() {
                Ok(f) => self.ahead.push_back(f),
                Err(_) => break,
            }
        }
        let clock = audio.clock.now();
        let Some(clock) = clock.filter(|c| *c >= 0.0) else {
            // Not playing yet: show the first frame, start when audio and video are ready.
            if self.shown < 0 {
                if let Some(f) = self.ahead.pop_front() {
                    self.show(f, window);
                }
            }
            if self.shown >= 0 && audio.buffered() > 0.3 && self.ahead.len() >= 4 {
                if !self.audio_started {
                    self.audio_started = true;
                    milestone("playback_started");
                }
                audio.play();
            }
            return;
        };
        // The audio clock picks the frame; frames it passed over are dropped. A frame stays up
        // until the next render, so aim half a render interval ahead: the error is then
        // centred on zero instead of always late.
        let interval = percentile_last(&self.intervals, 30).unwrap_or(1.0 / 60.0 * 1000.0) / 1000.0;
        let target = ((clock + interval / 2.0) * FPS).floor() as i64;
        let mut pick = None;
        while self.ahead.front().is_some_and(|f| f.index <= target) {
            let f = self.ahead.pop_front().unwrap();
            if let Some(old) = pick.replace(f) {
                let _: video::Composed = old;
            }
        }
        if let Some(f) = pick {
            if f.index > self.shown {
                let index = f.index;
                self.show(f, window);
                self.presented.push((index, clock));
                if index % 60 == 0 {
                    self.flashes.push((index, clock));
                }
            }
        } else if self.ahead.is_empty() && target > self.shown {
            self.late += 1;
        }
        if clock >= WARMUP && self.window_start.is_none() {
            self.window_start = Some((Instant::now(), cpu_seconds()));
        }
        if clock >= WARMUP + self.args.seconds && self.window_end.is_none() {
            self.window_end = Some((Instant::now(), cpu_seconds()));
            audio.stop();
            self.done = true;
        }
    }

    fn tick_scrub(&mut self, window: &mut Window) {
        let rx = self.scrubbed.as_ref().unwrap();
        let mut got = Vec::new();
        while let Ok(f) = rx.try_recv() {
            got.push(f);
        }
        for f in got {
            let request = f.request;
            let (decode, compose) = (f.decode, f.compose);
            let index = f.index;
            self.show(f, window);
            let Some((id, made)) = request else { continue };
            let latency = made.elapsed().as_secs_f64() * 1000.0;
            match self.args.mode {
                Mode::Scrub => {
                    if let Some((want, target, _)) = self.waiting {
                        if id == want {
                            assert_eq!(index, target, "scrub showed the wrong frame");
                            self.latencies.push(latency);
                            self.decode_ms.push(decode.as_secs_f64() * 1000.0);
                            self.compose_ms.push(compose.as_secs_f64() * 1000.0);
                            self.waiting = None;
                        }
                    }
                }
                Mode::Drag => {
                    self.drag_shown.push((index, latency));
                    if self.next >= self.plan.len() && index == *self.plan.last().unwrap() {
                        self.drag_final = Some(latency);
                    }
                }
                Mode::Play => {}
            }
        }
        if self.first_frame.is_none() {
            return;
        }
        if self.window_start.is_none() {
            self.window_start = Some((Instant::now(), cpu_seconds()));
        }
        let now = Instant::now();
        match self.args.mode {
            Mode::Scrub => {
                if let Some((_, target, made)) = self.waiting {
                    if made.elapsed() > Duration::from_secs(2) {
                        eprintln!("scrub to {target} timed out");
                        self.latencies.push(f64::INFINITY);
                        self.waiting = None;
                    }
                } else if self.next < self.plan.len() {
                    if self
                        .last_request
                        .is_none_or(|t| now - t > Duration::from_millis(150))
                    {
                        self.scrub_to(self.plan[self.next], now);
                        self.next += 1;
                    }
                } else {
                    self.done = true;
                }
            }
            Mode::Drag => {
                if self.next < self.plan.len() {
                    if self
                        .last_request
                        .is_none_or(|t| now - t >= Duration::from_millis(10))
                    {
                        self.scrub_to(self.plan[self.next], now);
                        self.next += 1;
                    }
                } else if self.drag_final.is_some()
                    || self
                        .last_request
                        .is_some_and(|t| now - t > Duration::from_secs(2))
                {
                    self.done = true;
                }
            }
            Mode::Play => {}
        }
        if self.done && self.window_end.is_none() {
            self.window_end = Some((Instant::now(), cpu_seconds()));
        }
    }

    /// What a mouse move on the slider does: ask for one exact frame. Latest request wins.
    fn scrub_to(&mut self, index: i64, at: Instant) {
        let id = self.slot.request(index, at);
        self.waiting = Some((id, index, at));
        self.last_request = Some(at);
    }

    fn results(&self) -> serde_json::Value {
        let (now_fp, life_peak) = footprint();
        let cpu = match (self.window_start, self.window_end) {
            (Some((t0, c0)), Some((t1, c1))) => (c1 - c0) / (t1 - t0).as_secs_f64() * 100.0,
            _ => f64::NAN,
        };
        let cold_ms = match (self.spawned_ns, self.first_frame) {
            (Some(spawn), Some((_, wall))) => Some((wall - spawn) as f64 / 1e6),
            _ => None,
        };
        let first_in_process_ms = self
            .first_frame
            .map(|(t, _)| (t - self.started).as_secs_f64() * 1000.0);
        let mut out = json!({
            "mode": format!("{:?}", self.args.mode),
            "size": [self.args.size.0, self.args.size.1],
            "hardware_decode": if self.args.mode == Mode::Play { video::playback_hardware() } else { video::scrub_hardware() },
            "cpu_percent_of_one_core": cpu,
            "footprint_mb_now": now_fp as f64 / 1048576.0,
            "footprint_mb_peak_sampled": self.peak_footprint as f64 / 1048576.0,
            "footprint_mb_peak_lifetime": life_peak as f64 / 1048576.0,
            "cold_start_ms": cold_ms,
            "first_frame_after_player_created_ms": first_in_process_ms,
            "startup_ms": MILESTONES.lock().unwrap().iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(),
            "spawn_to_main_ms": self.spawned_ns.map(|s| (wall_ns() - s) as f64 / 1e6 - MAIN.get().unwrap().elapsed().as_secs_f64() * 1000.0),
            "footprint_mb_every_5s": self.footprint_series.iter().map(|(t, m)| json!([t.round(), (m * 10.0).round() / 10.0])).collect::<Vec<_>>(),
            "renders": self.renders,
            "render_interval_ms_p50": percentile(&self.window_intervals, 0.5),
            "render_interval_ms_p95": percentile(&self.window_intervals, 0.95),
            "render_interval_ms_max": percentile(&self.window_intervals, 1.0),
            "renders_in_window": self.window_intervals.len(),
            // A gap means the window was hidden or covered: GPUI stops drawing it.
            "render_gaps_over_100ms": self.window_intervals.iter().filter(|i| **i > 100.0).count(),
            "active_window_render_share": self.active_renders as f64 / self.window_intervals.len().max(1) as f64,
            "ordered_front_again": REORDERS.load(std::sync::atomic::Ordering::Relaxed),
            "requested_frame_rate_hz": std::env::var("SPIKE_FPS").ok(),
        });
        let o = out.as_object_mut().unwrap();
        match self.args.mode {
            Mode::Play => {
                let audio = self.audio.as_ref().unwrap();
                let lo = (WARMUP * FPS) as i64;
                let hi = ((WARMUP + self.args.seconds) * FPS) as i64;
                let shown: BTreeSet<i64> = self
                    .presented
                    .iter()
                    .map(|p| p.0)
                    .filter(|i| (lo..hi).contains(i))
                    .collect();
                let expected = hi - lo;
                let dropped = expected - shown.len() as i64;
                let beeps = audio.beeps.lock().unwrap().clone();
                let offsets: Vec<serde_json::Value> = self
                    .flashes
                    .iter()
                    .map(|&(index, clock)| {
                        let flash = index as f64 / FPS;
                        let beep = beeps.iter().copied().min_by(|a, b| {
                            (a - flash).abs().partial_cmp(&(b - flash).abs()).unwrap()
                        });
                        json!({
                            "frame": index,
                            "beep_s": beep,
                            "clock_at_present_s": clock,
                            "offset_ms": beep.map(|b| (clock - b) * 1000.0),
                        })
                    })
                    .collect();
                let offs: Vec<f64> = offsets
                    .iter()
                    .filter_map(|v| v["offset_ms"].as_f64())
                    .collect();
                o.insert("seconds".into(), json!(self.args.seconds));
                o.insert("expected_frames".into(), json!(expected));
                o.insert("dropped_frames".into(), json!(dropped));
                o.insert(
                    "dropped_percent".into(),
                    json!(dropped as f64 / expected as f64 * 100.0),
                );
                o.insert("late_ticks".into(), json!(self.late));
                o.insert(
                    "audio_underruns".into(),
                    json!(audio.underruns.load(std::sync::atomic::Ordering::Relaxed)),
                );
                o.insert(
                    "audio_output_latency_ms".into(),
                    json!(*audio.latency.lock().unwrap() * 1000.0),
                );
                o.insert("audio_rate".into(), json!(audio.rate));
                o.insert(
                    "av_offset_ms_min".into(),
                    json!(offs.iter().copied().fold(f64::INFINITY, f64::min)),
                );
                o.insert(
                    "av_offset_ms_max".into(),
                    json!(offs.iter().copied().fold(f64::NEG_INFINITY, f64::max)),
                );
                o.insert("av_offset_ms_p50".into(), json!(percentile(&offs, 0.5)));
                o.insert("av_offsets".into(), json!(offsets));
                o.insert("beeps_found".into(), json!(beeps.len()));
            }
            Mode::Scrub => {
                o.insert("scrubs".into(), json!(self.latencies.len()));
                o.insert(
                    "scrub_ms_p50".into(),
                    json!(percentile(&self.latencies, 0.5)),
                );
                o.insert(
                    "scrub_ms_p95".into(),
                    json!(percentile(&self.latencies, 0.95)),
                );
                o.insert(
                    "scrub_ms_max".into(),
                    json!(percentile(&self.latencies, 1.0)),
                );
                o.insert(
                    "seek_decode_ms_p50".into(),
                    json!(percentile(&self.decode_ms, 0.5)),
                );
                o.insert(
                    "seek_decode_ms_p95".into(),
                    json!(percentile(&self.decode_ms, 0.95)),
                );
                o.insert(
                    "compose_readback_ms_p50".into(),
                    json!(percentile(&self.compose_ms, 0.5)),
                );
                o.insert("scrub_ms_all".into(), json!(self.latencies));
            }
            Mode::Drag => {
                let lat: Vec<f64> = self.drag_shown.iter().map(|d| d.1).collect();
                o.insert("moves".into(), json!(self.plan.len()));
                o.insert(
                    "frames_shown_during_drag".into(),
                    json!(self.drag_shown.len()),
                );
                o.insert("shown_ms_p50".into(), json!(percentile(&lat, 0.5)));
                o.insert("shown_ms_p95".into(), json!(percentile(&lat, 0.95)));
                o.insert("final_frame_ms".into(), json!(self.drag_final));
            }
        }
        out
    }
}

impl Render for Player {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let now = Instant::now();
        if let Some(prev) = self.last_render.replace(now) {
            self.intervals.push((now - prev).as_secs_f64() * 1000.0);
            if self.window_start.is_some() && self.window_end.is_none() {
                self.window_intervals
                    .push((now - prev).as_secs_f64() * 1000.0);
                self.active_renders += window.is_window_active() as u64;
            }
        }
        match self.args.mode {
            Mode::Play => self.tick_play(window),
            Mode::Scrub | Mode::Drag => self.tick_scrub(window),
        }
        if self.last_sample.elapsed() >= Duration::from_millis(500) {
            self.last_sample = Instant::now();
            let now_fp = footprint().0;
            self.peak_footprint = self.peak_footprint.max(now_fp);
            let t = self.started.elapsed().as_secs_f64();
            if self
                .footprint_series
                .last()
                .is_none_or(|(last, _)| t - last >= 5.0)
            {
                self.footprint_series.push((t, now_fp as f64 / 1048576.0));
            }
        }
        if self.done {
            let results = self.results();
            std::fs::write(
                &self.args.out,
                serde_json::to_string_pretty(&results).unwrap(),
            )
            .unwrap();
            eprintln!("{}", serde_json::to_string(&results).unwrap());
            cx.quit();
        } else {
            window.request_animation_frame();
        }
        let progress = (self.shown.max(0) as f32) / FRAMES as f32;
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x111111))
            .child(div().flex_1().children(self.image.clone().map(|i| {
                img(ImageSource::Render(i))
                    .size_full()
                    .object_fit(gpui::ObjectFit::Contain)
            })))
            .child(
                // The scrub slider: every mouse move asks for an exact frame.
                div()
                    .id("slider")
                    .h(px(24.))
                    .w_full()
                    .bg(rgb(0x333333))
                    .child(div().h_full().w(gpui::relative(progress)).bg(rgb(0x4a90e2)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, window, cx| {
                            this.mouse_scrub(f32::from(e.position.x), window);
                            cx.notify();
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                        if e.pressed_button == Some(MouseButton::Left) {
                            this.mouse_scrub(f32::from(e.position.x), window);
                            cx.notify();
                        }
                    })),
            )
    }
}

impl Player {
    fn mouse_scrub(&mut self, x: f32, window: &Window) {
        if self.args.mode == Mode::Play {
            return;
        }
        let width = f32::from(window.viewport_size().width);
        let index = ((x / width).clamp(0.0, 1.0) * (FRAMES - 1) as f32) as i64;
        self.scrub_to(index, Instant::now());
    }
}

static REORDERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Puts the window on screen even if macOS did not activate the app. A process started while the
/// person types in another app is not activated (macOS 14+), and its window stays off screen, where
/// GPUI does not draw it.
fn order_front_regardless(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return;
    };
    let view = appkit.ns_view.as_ptr().cast::<objc2::runtime::AnyObject>();
    // SAFETY: `view` is GPUI's live NSView, on the main thread; both messages exist on AppKit types.
    unsafe {
        let ns_window: *mut objc2::runtime::AnyObject = objc2::msg_send![view, window];
        if !ns_window.is_null() {
            let _: () = objc2::msg_send![ns_window, orderFrontRegardless];
        }
    }
}

fn main() {
    MAIN.set(Instant::now()).unwrap();
    ffmpeg_next::init().unwrap();
    ffmpeg_next::util::log::set_level(ffmpeg_next::util::log::Level::Error);
    let args = args();
    frame_rate::install_from_env();
    milestone("ffmpeg_ready");
    gpui_platform::application().run(move |cx: &mut App| {
        milestone("gpui_app_running");
        let bounds = Bounds::centered(None, size(px(960.), px(564.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                // SPIKE_ON_TOP: a pop-up level window, so other windows cannot cover it mid-run.
                kind: if std::env::var_os("SPIKE_ON_TOP").is_some() {
                    WindowKind::PopUp
                } else {
                    WindowKind::Normal
                },
                focus: true,
                ..Default::default()
            },
            move |window, cx| {
                milestone("window_created");
                let player = cx.new(|_| Player::new(args));
                if std::env::var_os("SPIKE_ON_TOP").is_some() {
                    order_front_regardless(window);
                    // A window put on another Space (say, behind a full-screen app) is never drawn,
                    // so the run would stall. While nothing renders, order it front again.
                    let weak = player.downgrade();
                    window
                        .spawn(cx, async move |cx| {
                            loop {
                                cx.background_executor()
                                    .timer(Duration::from_millis(500))
                                    .await;
                                let Some(player) = weak.upgrade() else { break };
                                let stalled = cx
                                    .update(|_, app| {
                                        let p = player.read(app);
                                        !p.done
                                            && p.last_render.is_none_or(|t| {
                                                t.elapsed() > Duration::from_millis(500)
                                            })
                                    })
                                    .unwrap_or(false);
                                if stalled {
                                    REORDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    let _ = cx.update(|window, _| order_front_regardless(window));
                                }
                            }
                        })
                        .detach();
                }
                player
            },
        )
        .detach();
        cx.activate(true);
    });
}
