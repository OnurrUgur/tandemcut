//! Frame-accurate decoding (#10) on the fixtures `scripts/make-test-media.sh` makes. In the
//! `index*` fixtures every pixel's luma is 16 + 2 × the frame's index, so a test can tell which
//! frame it got. Without the `ffmpeg` command these tests say so and pass.

mod common;

use std::path::Path;
use std::process::Command;
use std::time::Instant;

use common::fixtures;
use tandemcut_media::{AudioDecoder, PixelFormat, VideoDecoder, VideoFrame, VideoOptions};

const FPS: f64 = 30.0;
const FRAMES: i64 = 120;

fn nv12() -> VideoOptions {
    VideoOptions {
        format: PixelFormat::Nv12,
        ..VideoOptions::default()
    }
}

/// The frame index the luma of a frame encodes.
fn index(frame: &VideoFrame) -> i64 {
    let luma = &frame.planes[0].data;
    let mid = luma[luma.len() / 2];
    ((f64::from(mid) - 16.0) / 2.0).round() as i64
}

/// The frames `index-vfr.mp4` keeps.
fn kept_in_vfr(n: i64) -> bool {
    !(30..=59).contains(&n) && n % 7 != 3
}

/// A small deterministic random number generator, so a failure can be replayed.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Seeks to 1 000 random times, some before the start and after the end, and checks each frame.
fn seek_randomly(name: &str, kept: impl Fn(i64) -> bool, size: (u32, u32)) {
    let Some(dir) = fixtures() else { return };
    let mut decoder = VideoDecoder::open(&dir.join(name), nv12()).unwrap();
    assert_eq!(decoder.size(), size);
    let mut random = Lcg(9);
    let mut checked = 0;
    while checked < 1000 {
        let t = random.next() * 4.4 - 0.2;
        // Right on a frame boundary the answer depends on rounding in the file's time base.
        let at = t * FPS;
        if (at - at.round()).abs() < 0.01 {
            continue;
        }
        let expected = (0..FRAMES)
            .filter(|&n| kept(n) && n as f64 / FPS <= t)
            .max()
            .unwrap_or(0);
        let frame = decoder.seek(t).unwrap().expect("a frame");
        assert_eq!(
            index(&frame),
            expected,
            "{name} at {t}: got frame {} (pts {})",
            index(&frame),
            frame.pts
        );
        assert_eq!((frame.width, frame.height), size);
        assert!(
            (frame.pts - expected as f64 / FPS).abs() < 1e-3,
            "{name} at {t}"
        );
        checked += 1;
    }
}

#[test]
fn seeking_finds_the_frame_showing_at_any_time() {
    seek_randomly("index.mp4", |_| true, (64, 48));
}

#[test]
fn seeking_works_on_a_variable_frame_rate() {
    seek_randomly("index-vfr.mp4", kept_in_vfr, (64, 48));
}

#[test]
fn seeking_works_on_a_rotated_video() {
    seek_randomly("index-rotated.mp4", |_| true, (48, 64));
}

#[test]
fn a_range_holds_each_frame_once_in_order() {
    let Some(dir) = fixtures() else { return };
    let mut decoder = VideoDecoder::open(&dir.join("index.mp4"), nv12()).unwrap();
    let got: Vec<i64> = decoder
        .frames(1.0, 2.0)
        .map(|f| index(&f.unwrap()))
        .collect();
    assert_eq!(got, (30..60).collect::<Vec<_>>());

    // Again after a seek backwards, and from the middle of a frame.
    let got: Vec<i64> = decoder
        .frames(0.51, 0.6)
        .map(|f| index(&f.unwrap()))
        .collect();
    assert_eq!(got, (15..18).collect::<Vec<_>>());

    let mut decoder = VideoDecoder::open(&dir.join("index-vfr.mp4"), nv12()).unwrap();
    let got: Vec<i64> = decoder
        .frames(0.9, 2.5)
        .map(|f| index(&f.unwrap()))
        .collect();
    let expected: Vec<i64> = (27..75).filter(|&n| kept_in_vfr(n)).collect();
    assert_eq!(got, expected);

    // Past the end: the last frame, then nothing.
    let got: Vec<i64> = decoder
        .frames(5.0, 6.0)
        .map(|f| index(&f.unwrap()))
        .collect();
    assert_eq!(got, [119]);
}

#[test]
fn rgba_is_upright_like_ffmpeg_shows_it() {
    let Some(dir) = fixtures() else { return };
    let path = dir.join("video-rotated.mp4");
    let mut decoder = VideoDecoder::open(
        &path,
        VideoOptions {
            format: PixelFormat::Rgba,
            ..VideoOptions::default()
        },
    )
    .unwrap();
    let ours = decoder.seek(1.0).unwrap().unwrap();
    assert_eq!((ours.width, ours.height), (360, 640));
    assert_eq!(ours.planes.len(), 1);
    assert_eq!(ours.planes[0].stride, 360 * 4);

    // The ffmpeg command turns it upright by itself.
    let theirs = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-ss", "1", "-i"])
        .arg(&path)
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .output()
        .unwrap()
        .stdout;
    assert_eq!(theirs.len(), ours.planes[0].data.len());
    let difference: f64 = theirs
        .iter()
        .zip(&ours.planes[0].data)
        .map(|(a, b)| f64::from(a.abs_diff(*b)))
        .sum::<f64>()
        / theirs.len() as f64;
    assert!(difference < 4.0, "mean difference {difference}");
}

fn decode_all(decoder: &mut AudioDecoder) -> (f64, Vec<f32>) {
    let mut start = None;
    let mut samples = Vec::new();
    while let Some(block) = decoder.next_block().unwrap() {
        start.get_or_insert(block.start);
        samples.extend(block.samples);
    }
    (start.unwrap_or(0.0), samples)
}

#[test]
fn audio_comes_as_stereo_at_the_project_rate() {
    let Some(dir) = fixtures() else { return };
    // Mono at 44.1 kHz, 2 s, read at 48 kHz.
    let mut decoder = AudioDecoder::open(&dir.join("audio.wav"), 48_000).unwrap();
    let (start, all) = decode_all(&mut decoder);
    assert_eq!(start, 0.0);
    let frames = all.len() / 2;
    assert!(
        (frames as i64 - 96_000).abs() <= 64,
        "{frames} sample frames"
    );
    assert!(
        all.chunks(2).all(|lr| lr[0] == lr[1]),
        "mono goes to both sides"
    );
    let peak = all.iter().fold(0f32, |m, s| m.max(s.abs()));
    assert!((0.1..0.2).contains(&peak), "peak {peak}");

    // A seek starts exactly at the time asked, with the same samples as reading through.
    decoder.seek(1.25).unwrap();
    let (start, from_seek) = decode_all(&mut decoder);
    assert_eq!(start, 1.25);
    let offset = 60_000 * 2;
    // The resampler settles within its filter length after a seek.
    let settled = 64 * 2;
    for (i, (a, b)) in from_seek[settled..]
        .iter()
        .zip(&all[offset + settled..])
        .enumerate()
        .take(20_000)
    {
        assert!((a - b).abs() < 2e-3, "sample {i}: {a} vs {b}");
    }
}

#[test]
fn audio_of_a_video_starts_where_its_pictures_do() {
    let Some(dir) = fixtures() else { return };
    let mut decoder = AudioDecoder::open(&dir.join("video.mp4"), 48_000).unwrap();
    decoder.seek(2.0).unwrap();
    let block = decoder.next_block().unwrap().unwrap();
    assert_eq!(block.start, 2.0);
    let (_, rest) = decode_all(&mut decoder);
    let total = block.frames() + rest.len() / 2;
    assert!(
        (total as i64 - 48_000).abs() <= 1024,
        "{total} sample frames after 2 s"
    );
}

/// Resident memory of this process in kilobytes, as `ps` reports it on macOS and Linux.
fn rss_kb() -> u64 {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap()
}

/// Makes `name` in the fixtures folder if it is missing: 1080p30 H.264 with an AAC sine track,
/// `seconds` long. The sound matters: each decoder must skip the other stream's packets without
/// keeping them.
fn make_1080p_with_sound(dir: &Path, name: &str, seconds: u32) -> std::path::PathBuf {
    let path = dir.join(name);
    if !path.exists() {
        let ok = Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!(
                "testsrc2=size=1920x1080:rate=30:duration={seconds}"
            ))
            .args(["-f", "lavfi", "-i"])
            .arg(format!(
                "sine=frequency=440:sample_rate=48000:duration={seconds}"
            ))
            .args([
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&path)
            .status()
            .unwrap()
            .success();
        assert!(ok, "could not make {}", path.display());
    }
    path
}

/// Reading only the sound of a 1080p video skips about 2 MB of picture a second: none of it may
/// stay in memory (a reused packet leaked every skipped one).
#[test]
fn skipped_packets_of_another_stream_are_not_kept() {
    let Some(dir) = fixtures() else { return };
    let path = make_1080p_with_sound(&dir, "short-1080p-aac.mp4", 20);
    let growth = measure_audio(&path);
    assert!(growth < 15, "memory grew by {growth} MB");
}

/// Ten minutes of 1080p30 H.264 with sound, decoded through by both decoders: memory must stay
/// flat. Slow (it first makes the file), so it runs only when asked: `cargo test -p
/// tandemcut-media --test decode -- --ignored --nocapture`. Prints the decode speed for the PR.
#[test]
#[ignore = "makes and decodes ten minutes of 1080p; run with --ignored"]
fn ten_minutes_of_1080p_decode_in_flat_memory() {
    let Some(dir) = fixtures() else { return };
    let path = make_1080p_with_sound(&dir, "long-1080p-aac.mp4", 600);
    measure(&path, PixelFormat::Nv12);
    let growth = measure_audio(&path);
    assert!(growth < 20, "audio: memory grew by {growth} MB");
}

/// Reads all the sound of `path` and returns how many MB memory grew after the first second.
fn measure_audio(path: &Path) -> u64 {
    let mut decoder = AudioDecoder::open(path, 48_000).unwrap();
    // Warm up: buffers are made with the first blocks.
    for _ in 0..48 {
        decoder.next_block().unwrap();
    }
    let before = rss_kb();
    let mut peak = before;
    let mut blocks = 0u64;
    let mut end = 0.0;
    while let Some(block) = decoder.next_block().unwrap() {
        blocks += 1;
        end = block.start + block.frames() as f64 / 48_000.0;
        if blocks.is_multiple_of(200) {
            peak = peak.max(rss_kb());
        }
    }
    peak = peak.max(rss_kb());
    let growth = peak.saturating_sub(before) / 1024;
    println!(
        "{}: sound to {end:.1} s, memory {} MB at the start, grew {growth} MB",
        path.display(),
        before / 1024,
    );
    growth
}

fn measure(path: &Path, format: PixelFormat) {
    let mut decoder = VideoDecoder::open(
        path,
        VideoOptions {
            format,
            ..VideoOptions::default()
        },
    )
    .unwrap();
    // Warm up: buffers and threads are made with the first frames.
    let first = decoder.seek(0.0).unwrap().unwrap();
    for _ in 0..30 {
        decoder.next_frame().unwrap();
    }
    let before = rss_kb();
    let mut peak = before;
    let started = Instant::now();
    let mut frames = 31u64;
    let mut last = first.pts;
    while let Some(frame) = decoder.next_frame().unwrap() {
        frames += 1;
        last = frame.pts;
        if frames.is_multiple_of(300) {
            peak = peak.max(rss_kb());
        }
    }
    let seconds = started.elapsed().as_secs_f64();
    let growth = peak.saturating_sub(before) / 1024;
    println!(
        "{}: {frames} frames to {last:.1} s, {:.0} fps with {} threads (software), memory {} MB at the start, grew {growth} MB",
        path.display(),
        (frames - 31) as f64 / seconds,
        tandemcut_media::default_threads(),
        before / 1024,
    );
    assert!(frames >= 17_990, "{frames} frames");
    assert!(growth < 20, "memory grew by {growth} MB");
}
