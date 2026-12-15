//! Decode speed, software against VideoToolbox (#10): frames per second and CPU time for decoding
//! a whole file to NV12 (the best of three runs), the time a random exact seek takes, and the time
//! a seek to the frame just before a keyframe takes, the farthest from the keyframe it decodes
//! from (#100).
//!
//!     cargo run --release -p tandemcut-media --example decode_speed [FILE ...]
//!
//! Without files, it makes 20-second 1080p30 clips with the `ffmpeg` command (moving test pattern
//! with grain) in `decode-speed` in the target folder it runs from: H.264 and HEVC with a keyframe
//! each second, about 20 and 10 Mbit/s, and H.264 with a keyframe every 10 seconds, as phones and
//! screen recorders make. CPU time is the whole process's, from `ps`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use tandemcut_media::{Hardware, PixelFormat, VideoDecoder, VideoOptions};

const SEEKS: usize = 200;
const RUNS: usize = 3;

fn main() {
    let files: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    let files = if files.is_empty() {
        make_clips()
    } else {
        files
    };
    println!(
        "{} threads for software decoding; {SEEKS} random seeks each\n",
        tandemcut_media::default_threads()
    );
    for file in &files {
        measure(file);
    }
}

fn measure(path: &Path) {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    println!("{name}");
    let keyframes = keyframe_times(path);
    println!(
        "  {:<14} {:>8} {:>10} {:>14} {:>10} {:>10} {:>10}",
        "decoder", "frames", "frames/s", "CPU per frame", "seek p50", "seek p95", "far seek"
    );
    for (label, hardware) in [
        ("software", Hardware::Off),
        ("VideoToolbox", Hardware::Always),
    ] {
        let options = VideoOptions {
            format: PixelFormat::Nv12,
            hardware,
            ..VideoOptions::default()
        };
        let mut decoder = VideoDecoder::open(path, options).expect("open");
        // The fastest run, and its CPU time: other programs only slow a run down.
        let (mut seconds, mut cpu, mut frames, mut end) = (f64::INFINITY, 0.0, 0u32, 0.0);
        for _ in 0..RUNS {
            let cpu_before = cpu_seconds();
            let started = Instant::now();
            frames = 0;
            for frame in decoder.frames(0.0, f64::INFINITY) {
                end = frame.expect("decode").pts;
                frames += 1;
            }
            let run = started.elapsed().as_secs_f64();
            if run < seconds {
                seconds = run;
                cpu = cpu_seconds() - cpu_before;
            }
        }
        let used = if decoder.hardware() || hardware == Hardware::Off {
            label.to_owned()
        } else {
            format!("{label}: fell back to software")
        };

        let mut random = 0x2545_f491_4f6c_dd1d_u64;
        let mut seeks: Vec<f64> = (0..SEEKS)
            .map(|_| {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                let t = (random >> 11) as f64 / (1u64 << 53) as f64 * end;
                let started = Instant::now();
                decoder.seek(t).expect("seek").expect("a frame");
                started.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        seeks.sort_by(f64::total_cmp);

        // A frame just before the last keyframe, so the decoder starts from the keyframe before
        // it: the best of a few tries, each from a fresh decoder found as `frame` finds it (a
        // range's first frame, which seeks on VideoToolbox where a plain seek would not).
        let far = far_from_keyframe(&keyframes, end);
        let far_seek = (0..RUNS)
            .map(|_| {
                let started = Instant::now();
                let mut decoder = VideoDecoder::open(path, options).expect("open");
                decoder
                    .frames(far, f64::INFINITY)
                    .next()
                    .expect("a frame")
                    .expect("decode");
                started.elapsed().as_secs_f64() * 1e3
            })
            .fold(f64::INFINITY, f64::min);
        println!(
            "  {used:<14} {frames:>8} {:>10.0} {:>11.2} ms {:>7.1} ms {:>7.1} ms {:>7.1} ms",
            f64::from(frames) / seconds,
            cpu * 1e3 / f64::from(frames),
            seeks[SEEKS / 2],
            seeks[SEEKS * 95 / 100],
            far_seek,
        );
    }
    println!();
}

/// The start of each keyframe of the file's first video stream, in seconds, as `ffprobe` reads
/// them from its keyframes. Empty when `ffprobe` cannot.
fn keyframe_times(path: &Path) -> Vec<f64> {
    let Ok(out) = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0"])
        .args(["-skip_frame", "nokey", "-show_entries", "frame=pts_time"])
        .args(["-of", "csv=p=0"])
        .arg(path)
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.trim().trim_end_matches(',').parse().ok())
        .collect()
}

/// A time a moment before the last keyframe after the first, so a seek there decodes the whole
/// keyframe interval before it. Without keyframe times, the middle of the file.
fn far_from_keyframe(keyframes: &[f64], end: f64) -> f64 {
    match keyframes {
        [_, .., last] if *last > 0.1 => last - 0.05,
        _ => end / 2.0,
    }
}

/// CPU time this process has used so far, in seconds, as `ps` reports it (`[[h:]m:]s.cc`).
fn cpu_seconds() -> f64 {
    let out = Command::new("ps")
        .args(["-o", "time=", "-p", &std::process::id().to_string()])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .split(':')
        .fold(0.0, |total, part| {
            total * 60.0 + part.parse::<f64>().unwrap_or(0.0)
        })
}

/// Makes the two test clips once, in `decode-speed` in the target folder: the one this example
/// runs from (`<target>/release/examples/decode_speed`), wherever `CARGO_TARGET_DIR` puts it.
fn make_clips() -> Vec<PathBuf> {
    let exe = std::env::current_exe().expect("where this example runs from");
    let target = exe
        .ancestors()
        .nth(3)
        .expect("<target>/<profile>/examples/decode_speed");
    let dir = target.join("decode-speed");
    std::fs::create_dir_all(&dir).expect("make the decode-speed folder");
    let source = "testsrc2=size=1920x1080:rate=30:duration=20,noise=alls=12:allf=t";
    let h264 = ["-c:v", "libx264", "-preset", "veryfast", "-b:v", "20M"];
    let hevc = [
        "-c:v",
        "libx265",
        "-preset",
        "ultrafast",
        "-b:v",
        "10M",
        "-x265-params",
        "log-level=error",
        "-tag:v",
        "hvc1",
    ];
    let clips = [
        ("h264-1080p.mp4", [&h264[..], &["-g", "30"]].concat()),
        (
            "h264-1080p-10s-gop.mp4",
            [&h264[..], &["-g", "300", "-keyint_min", "300"]].concat(),
        ),
        ("hevc-1080p.mp4", [&hevc[..], &["-g", "30"]].concat()),
    ];
    clips
        .iter()
        .map(|(name, codec)| {
            let path = dir.join(name);
            if !path.exists() {
                eprintln!("making {}", path.display());
                let ok = Command::new("ffmpeg")
                    .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i", source])
                    .args(codec)
                    .args(["-pix_fmt", "yuv420p"])
                    .arg(&path)
                    .status()
                    .is_ok_and(|s| s.success());
                assert!(
                    ok,
                    "could not make {} (is ffmpeg installed?)",
                    path.display()
                );
            }
            path
        })
        .collect()
}
