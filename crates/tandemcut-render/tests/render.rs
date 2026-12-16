//! The render (#12) on generated media that says what it is. Each source frame carries its own
//! number in a band of 16 cells across the middle (cell `c` white when bit `c` is set), and the
//! sound beeps for the first 50 ms of every whole second. So a test reads, for every output
//! frame, which source frame it shows, and checks each beep against the frame that starts its
//! second: a flash and a beep in one.
//!
//! The sources are made with the `ffmpeg` command; without it these tests say so and pass.
//! H.264 is encoded on VideoToolbox, so they run on macOS only.
#![cfg(target_os = "macos")]

mod common;

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use serde_json::{Value, json};
use tandemcut_core::Project;
use tandemcut_media::{AudioDecoder, Hardware, PixelFormat, VideoDecoder, VideoOptions, probe};
use tandemcut_render::{Progress, RenderOptions, STOPPED, render, render_until};

const FPS: f64 = 30.0;
const RATE: f64 = 48_000.0;
/// Cells in the band: frame numbers up to 65535, 36 minutes at 30 fps.
const BITS: usize = 16;

/// A source of `seconds` at `width` × `height` and 30 fps, made once and kept in the test
/// folder. `None` without the `ffmpeg` command. Tests run in parallel: one makes a source while
/// the others wait for it, and another process making it too writes its own part file.
fn source(name: &str, width: u32, height: u32, seconds: u32, heavy: bool) -> Option<PathBuf> {
    static MAKING: Mutex<()> = Mutex::new(());
    let _making = MAKING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("render-media");
    let path = dir.join(name);
    if path.exists() {
        return Some(path);
    }
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        eprintln!("skipped: the ffmpeg command is not installed (macOS: brew install ffmpeg)");
        return None;
    }
    std::fs::create_dir_all(&dir).unwrap();
    let band = height / 6 / 2 * 2;
    let picture = format!(
        "testsrc2=size={width}x{height}:rate=30:duration={seconds}{noise}[bg];\
         nullsrc=size={BITS}x1:rate=30:duration={seconds},format=gray,\
         geq=lum='if(mod(floor(N/pow(2\\,X))\\,2)\\,235\\,16)',\
         scale={width}:{band}:flags=neighbor,format=yuv420p[code];\
         [bg][code]overlay=0:{top}:shortest=1,format=yuv420p[v]",
        noise = if heavy { ",noise=alls=12:allf=t" } else { "" },
        top = (height - band) / 2,
    );
    let beep = format!(
        "aevalsrc='if(lt(mod(t\\,1)\\,0.05)\\,0.5*sin(2*PI*1000*t)\\,0)':s=48000:d={seconds}"
    );
    let rate: &[&str] = if heavy {
        &["-b:v", "12M", "-maxrate", "16M", "-bufsize", "24M"]
    } else {
        &["-qp", "12"]
    };
    let part = dir.join(format!("{name}.part-{}.mp4", std::process::id()));
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(["-filter_complex", &picture, "-f", "lavfi", "-i", &beep])
        .args(["-map", "[v]", "-map", "0:a", "-ac", "2"])
        .args([
            "-c:v", "libx264", "-preset", "veryfast", "-g", "60", "-bf", "2",
        ])
        .args(rate)
        .args(["-c:a", "aac", "-b:a", "192k"])
        .arg(&part)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "ffmpeg: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::rename(&part, &path).unwrap();
    Some(path)
}

/// A project of `width` × `height` at 30 fps, with `source` as asset `a_src` and these clips
/// on its video track.
fn project(source: &Path, width: u32, height: u32, clips: Value) -> Project {
    serde_json::from_value(json!({
        "tandemcut": "0.1",
        "rev": 0,
        "head": "0000000000000000",
        "settings": {"width": width, "height": height, "fps": FPS, "sample_rate": 48000,
                     "background": "#336699"},
        "assets": [{"id": "a_src", "kind": "video", "path": source.to_str().unwrap()}],
        "tracks": [{"id": "t_v", "kind": "video", "clips": clips}]
    }))
    .unwrap()
}

/// A clip of `a_src`: on the timeline from `start` for `length` seconds, from source time `at`.
fn clip(id: usize, start: f64, at: f64, length: f64) -> Value {
    json!({"id": format!("c_{id}"), "asset": "a_src", "start": start, "in": at,
           "out": at + length})
}

/// The source frame output frame `n` shows, worked out from the clips: the one showing at
/// source time `in + (t − start)`. `None` where no clip is.
fn expected(clips: &[(f64, f64, f64)], n: usize) -> Option<u64> {
    let t = n as f64 / FPS;
    covering(clips, n).map(|(start, _, at)| ((at + t - start).max(*at) * FPS + 1e-6).floor() as u64)
}

/// The clip showing at output frame `n`: the last one, by start, that covers it on the frame
/// grid.
fn covering(clips: &[(f64, f64, f64)], n: usize) -> Option<&(f64, f64, f64)> {
    let grid = |t: f64| (t * FPS).round() as usize;
    clips
        .iter()
        .rev()
        .find(|(start, length, _)| grid(*start) <= n && n < grid(start + length))
}

/// The number a frame carries: its band's cells, read at their middles.
fn read_number(frame: &tandemcut_media::VideoFrame) -> u64 {
    let luma = &frame.planes[0];
    let y = frame.height as usize / 2;
    (0..BITS)
        .map(|c| {
            let x = (2 * c + 1) * frame.width as usize / (2 * BITS);
            u64::from(luma.data[y * luma.stride + x] > 125) << c
        })
        .sum()
}

/// What a check of a render found.
#[derive(Debug, Default)]
struct Check {
    frames: usize,
    /// `(output frame, expected source frame, shown)`.
    wrong: Vec<(usize, Option<u64>, Option<u64>)>,
    /// Seconds of sound.
    sound: f64,
    beeps: usize,
    /// The largest distance between a beep and the start of the frame that shows its second
    /// first (the flash), in frames. Below 1: with an in-point between two source frames, the
    /// flash starts up to a frame after the beep.
    worst_flash: f64,
    /// The largest distance between a beep and the timeline time of its second
    /// (`start + k − in`), in frames: how far the sound is off.
    worst_sync: f64,
    /// Output frame of the worst flash.
    worst_at: usize,
}

/// Reads every frame and the sound of `output`, and compares them with `clips`.
fn check(output: &Path, clips: &[(f64, f64, f64)], background: [u8; 3]) -> Check {
    let mut found = Check::default();
    let options = VideoOptions {
        format: PixelFormat::Nv12,
        hardware: Hardware::Off,
        ..VideoOptions::default()
    };
    let mut video = VideoDecoder::open(output, options).unwrap();
    // Output frames whose source frame starts a second, as the frame number before them allows.
    let mut seconds = Vec::new();
    while let Some(frame) = video.next_frame().unwrap() {
        let n = found.frames;
        assert!(
            (frame.pts - n as f64 / FPS).abs() < 1e-3,
            "frame {n} at {}",
            frame.pts
        );
        let want = expected(clips, n);
        let shown = match want {
            Some(_) => Some(read_number(&frame)),
            None => {
                let w = frame.width as usize;
                let y = frame.planes[0].data[w * 2 + 2];
                let i = (frame.height as usize / 4) * frame.planes[1].stride + w / 2;
                let (u, v) = (frame.planes[1].data[i], frame.planes[1].data[i + 1]);
                let close = |a: u8, b: u8| a.abs_diff(b) <= 3;
                let ok =
                    close(y, background[0]) && close(u, background[1]) && close(v, background[2]);
                if !ok {
                    eprintln!("frame {n}: background {y} {u} {v}, not {background:?}");
                }
                (!ok).then_some(u64::MAX)
            }
        };
        if shown != want {
            found.wrong.push((n, want, shown));
        }
        // A beep starts with this frame, after three frames of the same clip without one.
        if let Some(k) = want
            && k % 30 == 0
            && (1..=3).all(|d| n >= d && expected(clips, n - d) == Some(k - d as u64))
        {
            let (start, _, at) = covering(clips, n).unwrap();
            seconds.push((n, start + k as f64 / FPS - at));
        }
        found.frames += 1;
    }

    let mut audio = AudioDecoder::open(output, RATE as u32).unwrap();
    let mut left = Vec::new();
    let mut start = None;
    while let Some(block) = audio.next_block().unwrap() {
        start.get_or_insert(block.start);
        left.extend(block.samples.iter().step_by(2).copied());
    }
    assert!(
        start.unwrap_or(0.0).abs() < 1e-3,
        "the sound starts at {start:?}"
    );
    found.sound = left.len() as f64 / RATE;
    for (n, exact) in seconds {
        let at = n as f64 / FPS;
        let window = (((at - 2.0 / FPS) * RATE) as usize)..(((at + 2.0 / FPS) * RATE) as usize);
        let onset = window
            .clone()
            .find(|&i| left.get(i).is_some_and(|x| x.abs() > 0.2))
            .unwrap_or(window.end);
        let onset = onset as f64 / RATE;
        let flash = (onset - at).abs() * FPS;
        found.beeps += 1;
        if flash > found.worst_flash {
            found.worst_flash = flash;
            found.worst_at = n;
        }
        found.worst_sync = found.worst_sync.max((onset - exact).abs() * FPS);
    }
    found
}

/// The faststart check: the index (`moov`) comes before the media (`mdat`) at the top of the
/// file.
fn index_first(path: &Path) -> bool {
    let mut file = std::fs::File::open(path).unwrap();
    let length = file.metadata().unwrap().len();
    let mut at = 0;
    while at + 8 <= length {
        let mut head = [0u8; 16];
        file.seek(SeekFrom::Start(at)).unwrap();
        file.read_exact(&mut head[..8]).unwrap();
        let mut size = u64::from(u32::from_be_bytes(head[..4].try_into().unwrap()));
        if size == 1 {
            file.read_exact(&mut head[8..]).unwrap();
            size = u64::from_be_bytes(head[8..].try_into().unwrap());
        }
        match &head[4..8] {
            b"moov" => return true,
            b"mdat" => return false,
            _ => {}
        }
        if size < 8 {
            return false;
        }
        at += size;
    }
    false
}

/// Renders and checks: every frame from the right source frame, the background in gaps, the
/// sound as long as the video and each beep within a frame of its flash. `captions`, as
/// `(start, end)`, go on a subtitle track low on the picture, clear of the band and of the
/// corner the background is read at.
fn render_and_check(
    name: &str,
    source: &Path,
    size: (u32, u32),
    clips: &[(f64, f64, f64)],
    captions: &[(f64, f64)],
    mut on_progress: impl FnMut(&Progress),
) -> (Check, tandemcut_render::Rendered, Vec<Progress>) {
    let values = clips
        .iter()
        .enumerate()
        .map(|(i, (start, length, at))| clip(i, *start, *at, *length))
        .collect();
    let mut p = project(source, size.0, size.1, Value::Array(values));
    if !captions.is_empty() {
        let captions: Vec<Value> = captions
            .iter()
            .enumerate()
            .map(|(i, (start, end))| {
                json!({"id": format!("s_{i}"), "start": start, "end": end,
                       "text": format!("Altyazı {i}: ışık, gölge ve şarkı")})
            })
            .collect();
        p.assets.push(
            serde_json::from_value(
                json!({"id": "a_font", "kind": "font", "path": dejavu().to_str().unwrap()}),
            )
            .unwrap(),
        );
        p.tracks.push(
            serde_json::from_value(json!({
                "id": "t_s", "kind": "subtitle", "language": "tr",
                "style": {"font": "a_font", "size": f64::from(size.1) / 18.0,
                          "color": "#FFFFFF", "outline": 2, "y": 0.88},
                "captions": captions
            }))
            .unwrap(),
        );
    }
    let output = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.mp4"));
    let mut reports = Vec::new();
    let rendered = render(&p, Path::new("/"), &RenderOptions::new(&output), |p| {
        on_progress(p);
        reports.push(p.clone());
    })
    .unwrap();

    let info = probe(&output).unwrap();
    assert_eq!(info.video_codec.as_deref(), Some("h264"));
    assert_eq!(info.audio_codec.as_deref(), Some("aac"));
    assert_eq!((info.width, info.height), (Some(size.0), Some(size.1)));
    assert_eq!(info.sample_rate, Some(48_000));
    assert_eq!(info.audio_channels, Some(2));
    assert!(index_first(&output), "the index is not at the front");

    let blue = tandemcut_media::Yuv::from_rgb(0x33, 0x66, 0x99);
    let found = check(&output, clips, [blue.y, blue.u, blue.v]);
    let end = clips.iter().map(|(s, l, _)| s + l).fold(0.0, f64::max);
    let frames = (end * FPS).round() as usize;
    assert_eq!(found.frames, frames, "frames");
    assert_eq!(rendered.frames, frames as u64);
    assert!(
        (found.sound - frames as f64 / FPS).abs() <= 1.0 / FPS,
        "{} s of sound for {frames} frames",
        found.sound
    );
    assert!(
        found.wrong.is_empty(),
        "{} wrong frames, first ones (output, expected, shown): {:?}",
        found.wrong.len(),
        &found.wrong[..found.wrong.len().min(10)]
    );
    assert!(found.beeps > 0);
    assert!(
        found.worst_flash <= 1.0,
        "a beep {:.2} frames from its flash at output frame {}",
        found.worst_flash,
        found.worst_at
    );
    assert!(
        found.worst_sync <= 0.25,
        "a beep {:.2} frames from its time on the timeline",
        found.worst_sync
    );
    (found, rendered, reports)
}

/// Cuts at times on and off the frame grid, in-points between source frames, a gap, a clip
/// that jumps back in the file, and a 4:3 source filled into 16:9 and scaled up.
#[test]
fn every_frame_comes_from_the_right_source_frame_and_the_sound_keeps_up() {
    let Some(source) = source("code-320x240-30s.mp4", 320, 240, 30, false) else {
        return;
    };
    // (start, length, in)
    let clips = [
        (0.0, 2.0, 0.0),
        (2.0, 1.5, 10.25),
        (3.5, 2.0, 4.0101),
        (6.0, 2.5, 20.98),
        (8.5, 0.7, 1.0),
        (9.2, 3.0, 26.5),
    ];
    let (found, rendered, reports) =
        render_and_check("cuts", &source, (640, 360), &clips, &[], |_| {});
    eprintln!("{found:?}");
    // Seconds 1, 11, 5, 22, 23, 27, 28 and 29 of the source; the others start a clip, or come
    // right after one starts, or fall in the gap.
    assert_eq!(found.beeps, 8);
    let last = reports.last().unwrap();
    assert_eq!((last.frame, last.total), (rendered.frames, rendered.frames));
    assert!(last.memory.is_some_and(|m| m.peak >= m.resident));
    assert!(reports.windows(2).all(|w| w[0].frame < w[1].frame));
}

/// The font the libass bindings test with.
fn dejavu() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../tandemcut-ass/tests/fonts/DejaVuSans.ttf")
}

/// Captions (#16) are burned into the frames of their time and no others, low on the picture
/// where the style puts them. No source is needed: the captions go over the background.
#[test]
fn captions_show_on_the_frames_of_their_time() {
    let p: Project = serde_json::from_value(json!({
        "tandemcut": "0.1",
        "rev": 0,
        "head": "0000000000000000",
        "settings": {"width": 320, "height": 240, "fps": FPS, "sample_rate": 48000,
                     "background": "#336699"},
        "assets": [{"id": "a_font", "kind": "font", "path": dejavu().to_str().unwrap()}],
        "tracks": [
            {"id": "t_v", "kind": "video", "clips": []},
            {"id": "t_s", "kind": "subtitle", "language": "tr",
             "style": {"font": "a_font", "size": 28, "color": "#FFFFFF", "y": 0.8},
             "captions": [{"id": "s_1", "start": 1.0, "end": 2.0, "text": "Işık ğüşİı"}]}
        ]
    }))
    .unwrap();
    let output = Path::new(env!("CARGO_TARGET_TMPDIR")).join("captions.mp4");
    let options = RenderOptions {
        range: Some((0.0, 3.0)),
        ..RenderOptions::new(&output)
    };
    let rendered = render(&p, Path::new("/"), &options, |_| {}).unwrap();
    assert_eq!(rendered.frames, 90);

    let options = VideoOptions {
        format: PixelFormat::Nv12,
        hardware: Hardware::Off,
        ..VideoOptions::default()
    };
    let mut video = VideoDecoder::open(&output, options).unwrap();
    let mut n = 0;
    while let Some(frame) = video.next_frame().unwrap() {
        let luma = &frame.planes[0];
        let (w, h) = (frame.width as usize, frame.height as usize);
        // Rows of the white ink: the background is far darker (luma about 97).
        let rows: Vec<usize> = (0..h)
            .filter(|&y| luma.data[y * luma.stride..][..w].iter().any(|&l| l > 200))
            .collect();
        if (30..60).contains(&n) {
            assert!(rows.len() >= 15, "frame {n}: ink on {} rows", rows.len());
            let middle = (rows[0] + rows[rows.len() - 1]) as f64 / 2.0 / h as f64;
            assert!(
                (middle - 0.8).abs() < 0.05,
                "frame {n}: the caption is at {middle:.2}"
            );
        } else {
            assert!(rows.is_empty(), "frame {n}: ink on rows {rows:?}");
        }
        n += 1;
    }
    assert_eq!(n, 90);
}

/// A title (#27) is burned into the frames of its time and no others, where its `position` puts
/// it, in a full render as in the captions above.
#[test]
fn a_title_shows_on_the_frames_of_its_time_where_it_is_placed() {
    let p: Project = serde_json::from_value(json!({
        "tandemcut": "0.1",
        "rev": 0,
        "head": "0000000000000000",
        "settings": {"width": 320, "height": 240, "fps": FPS, "sample_rate": 48000,
                     "background": "#336699"},
        "assets": [{"id": "a_font", "kind": "font", "path": dejavu().to_str().unwrap()}],
        "tracks": [
            {"id": "t_v", "kind": "video", "clips": []},
            {"id": "t_text", "kind": "text", "clips": [
                {"id": "c_1", "start": 1.0, "duration": 1.0, "text": "3 tips",
                 "style": {"font": "a_font", "size": 32, "color": "#FFFFFF"},
                 "position": {"x": 0.25, "y": 0.25}}
            ]}
        ]
    }))
    .unwrap();
    let output = Path::new(env!("CARGO_TARGET_TMPDIR")).join("title.mp4");
    let options = RenderOptions {
        range: Some((0.0, 3.0)),
        ..RenderOptions::new(&output)
    };
    let rendered = render(&p, Path::new("/"), &options, |_| {}).unwrap();
    assert_eq!(rendered.frames, 90);

    let options = VideoOptions {
        format: PixelFormat::Nv12,
        hardware: Hardware::Off,
        ..VideoOptions::default()
    };
    let mut video = VideoDecoder::open(&output, options).unwrap();
    let mut n = 0;
    while let Some(frame) = video.next_frame().unwrap() {
        let luma = &frame.planes[0];
        let (w, h) = (frame.width as usize, frame.height as usize);
        let ink: Vec<(usize, usize)> = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .filter(|&(x, y)| luma.data[y * luma.stride + x] > 200)
            .collect();
        if (30..60).contains(&n) {
            assert!(ink.len() >= 40, "frame {n}: {} ink pixels", ink.len());
            let (xs, ys): (Vec<usize>, Vec<usize>) = ink.iter().copied().unzip();
            let middle = |v: &[usize], size: usize| {
                (v.iter().min().unwrap() + v.iter().max().unwrap()) as f64 / 2.0 / size as f64
            };
            let (x, y) = (middle(&xs, w), middle(&ys, h));
            assert!(
                (x - 0.25).abs() < 0.05 && (y - 0.25).abs() < 0.05,
                "frame {n}: the title is at ({x:.2}, {y:.2})"
            );
        } else {
            assert!(ink.is_empty(), "frame {n}: {} ink pixels", ink.len());
        }
        n += 1;
    }
    assert_eq!(n, 90);
}

/// `tandemcut frame` (#18): a frame made on its own, captions and all, is the frame a full
/// render writes at that time, give or take the encoder's loss. The band says the source frame
/// is the same one; the mean luma difference says the picture is.
#[test]
fn a_still_is_the_frame_the_full_render_writes() {
    let Some(source) = source("code-320x240-30s.mp4", 320, 240, 30, false) else {
        return;
    };
    let mut p = project(
        &source,
        640,
        360,
        json!([clip(1, 0.0, 0.0, 2.0), clip(2, 2.5, 10.25, 1.5)]),
    );
    let mut with_captions = serde_json::to_value(&p).unwrap();
    with_captions["assets"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "a_font", "kind": "font", "path": dejavu().to_str().unwrap()}));
    with_captions["tracks"].as_array_mut().unwrap().push(json!(
        {"id": "t_s", "kind": "subtitle", "language": "tr",
         "style": {"font": "a_font", "size": 28, "color": "#FFFFFF", "y": 0.8},
         "captions": [{"id": "s_1", "start": 0.5, "end": 3.0, "text": "Işık ğüşİı"}]}
    ));
    p = serde_json::from_value(with_captions).unwrap();
    let output = Path::new(env!("CARGO_TARGET_TMPDIR")).join("stills.mp4");
    let options = RenderOptions {
        range: Some((0.0, 4.0)),
        ..RenderOptions::new(&output)
    };
    let rendered = render(&p, Path::new("/"), &options, |_| {}).unwrap();
    assert_eq!(rendered.frames, 120);

    let options = VideoOptions {
        format: PixelFormat::Nv12,
        hardware: Hardware::Off,
        ..VideoOptions::default()
    };
    let mut video = VideoDecoder::open(&output, options).unwrap();
    // Before the captions, under them, a clip's last frame, the gap, the first frame after it
    // and the last frame of the edit.
    let wanted = [0usize, 20, 59, 65, 75, 119];
    let mut n = 0;
    while let Some(frame) = video.next_frame().unwrap() {
        if wanted.contains(&n) {
            let still = tandemcut_render::still(&p, Path::new("/"), n as f64 / FPS, None).unwrap();
            assert_eq!(still.frame, n as i64);
            let (a, b) = (&frame.planes[0], &still.picture.planes[0]);
            let (w, h) = (frame.width as usize, frame.height as usize);
            let difference: u64 = (0..h)
                .flat_map(|y| (0..w).map(move |x| (y, x)))
                .map(|(y, x)| {
                    u64::from(a.data[y * a.stride + x].abs_diff(b.data[y * b.stride + x]))
                })
                .sum();
            let mean = difference as f64 / (w * h) as f64;
            assert!(mean < 3.0, "frame {n}: mean luma difference {mean:.2}");
            if !(60..75).contains(&n) {
                assert_eq!(
                    read_number(&still.picture),
                    read_number(&frame),
                    "frame {n}"
                );
            }
        }
        n += 1;
    }
    assert_eq!(n, 120);
}

/// A new, empty folder for one test.
fn fresh_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A source whose audio starts 0.5 s after its video (#153): in the render, its beep comes with
/// its flash, within one AAC frame, and not 0.5 s early.
#[test]
fn audio_that_starts_after_the_video_stays_with_its_flash() {
    let Some(fixtures) = common::fixtures() else {
        return;
    };
    let dir = fresh_dir("render-late-audio");
    let output = dir.join("out.mp4");
    let p = project(
        &fixtures.join("flash-beep-late.mp4"),
        320,
        180,
        json!([clip(0, 0.0, 0.0, 2.0)]),
    );
    render(&p, Path::new("/"), &RenderOptions::new(&output), |_| {}).unwrap();

    let options = VideoOptions {
        format: PixelFormat::Nv12,
        hardware: Hardware::Off,
        ..VideoOptions::default()
    };
    let mut video = VideoDecoder::open(&output, options).unwrap();
    let mut flash = None;
    while let Some(frame) = video.next_frame().unwrap() {
        let luma = &frame.planes[0];
        let middle =
            luma.data[luma.stride * (frame.height as usize / 2) + frame.width as usize / 2];
        if middle > 200 {
            flash = Some(frame.pts);
            break;
        }
    }
    let flash = flash.expect("the flash is in the render");
    assert!((flash - 0.5).abs() < 0.5 / FPS, "the flash at {flash} s");

    let mut audio = AudioDecoder::open(&output, RATE as u32).unwrap();
    let mut left = Vec::new();
    while let Some(block) = audio.next_block().unwrap() {
        left.extend(block.samples.iter().step_by(2).copied());
    }
    let beep = left
        .iter()
        .position(|x| x.abs() > 0.25)
        .expect("the beep is in the render") as f64
        / RATE;
    assert!(
        (beep - flash).abs() < 1024.0 / RATE,
        "the beep at {beep} s, the flash at {flash} s"
    );
}

/// Files a render left in `dir` while writing.
fn leftovers(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".part-"))
        .collect()
}

/// A render must never write over one of its own sources, under any path to it: the source
/// would be cut short while it is read, and lost.
#[test]
fn an_output_that_is_a_source_is_refused_and_the_source_left_alone() {
    let Some(fixture) = source("code-320x240-30s.mp4", 320, 240, 30, false) else {
        return;
    };
    let dir = fresh_dir("render-onto-source");
    let own = dir.join("own.mp4");
    std::fs::copy(&fixture, &own).unwrap();
    std::fs::hard_link(&own, dir.join("link.mp4")).unwrap();
    std::fs::create_dir(dir.join("sub")).unwrap();
    let before = std::fs::read(&own).unwrap();
    let p = project(&own, 320, 240, json!([clip(0, 0.0, 0.0, 1.0)]));

    for output in [
        own.clone(),
        dir.join("sub/../own.mp4"),
        dir.join("link.mp4"),
    ] {
        let error = render(&p, Path::new("/"), &RenderOptions::new(&output), |_| {})
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("is the project's source") && error.contains("a_src"),
            "{}: {error}",
            output.display()
        );
        assert!(std::fs::read(&own).unwrap() == before, "the source changed");
    }
    assert_eq!(leftovers(&dir), Vec::<String>::new());
}

/// The render writes to a hidden file and renames it onto the output only at the end: a render
/// that fails leaves an earlier export as it was. Errors say which file they are about.
#[test]
fn a_failed_render_keeps_the_file_at_the_output_and_names_the_file_at_fault() {
    let Some(fixture) = source("code-320x240-30s.mp4", 320, 240, 30, false) else {
        return;
    };
    let dir = fresh_dir("render-fails");
    let output = dir.join("export.mp4");
    std::fs::write(&output, "an earlier export").unwrap();
    let clips = json!([clip(0, 0.0, 0.0, 1.0)]);

    // A missing source.
    let missing = dir.join("missing.mp4");
    let p = project(&missing, 320, 240, clips.clone());
    let error = render(&p, Path::new("/"), &RenderOptions::new(&output), |_| {})
        .unwrap_err()
        .to_string();
    assert!(
        error.starts_with(&format!("the source {}: ", missing.display())),
        "{error}"
    );
    assert_eq!(
        std::fs::read_to_string(&output).unwrap(),
        "an earlier export"
    );
    assert_eq!(leftovers(&dir), Vec::<String>::new());

    // A missing output folder.
    let p = project(&fixture, 320, 240, clips);
    let nowhere = dir.join("nowhere/export.mp4");
    let error = render(&p, Path::new("/"), &RenderOptions::new(&nowhere), |_| {})
        .unwrap_err()
        .to_string();
    assert_eq!(
        error,
        format!(
            "cannot write the output {}: the folder {} does not exist",
            nowhere.display(),
            dir.join("nowhere").display()
        )
    );

    // A render that works replaces the earlier export.
    let rendered = render(&p, Path::new("/"), &RenderOptions::new(&output), |_| {}).unwrap();
    assert_eq!(rendered.frames, 30);
    assert_eq!(probe(&output).unwrap().video_codec.as_deref(), Some("h264"));
    assert_eq!(leftovers(&dir), Vec::<String>::new());
}

/// A render stopped part way (`render cancel`, #19) ends with [`STOPPED`] and, like a failed
/// one, leaves the file at the output as it was and no part file.
#[test]
fn a_stopped_render_writes_nothing() {
    let p: Project = serde_json::from_value(json!({
        "tandemcut": "0.1",
        "rev": 0,
        "head": "0000000000000000",
        "settings": {"width": 320, "height": 240, "fps": FPS, "background": "#336699"},
        "assets": [{"id": "a_font", "kind": "font", "path": dejavu().to_str().unwrap()}],
        "tracks": [{"id": "t_s", "kind": "subtitle",
                    "style": {"font": "a_font", "size": 28, "color": "#FFFFFF"},
                    "captions": [{"id": "s_1", "start": 0.0, "end": 60.0, "text": "Dur"}]}]
    }))
    .unwrap();
    let dir = fresh_dir("render-stopped");
    let output = dir.join("export.mp4");
    std::fs::write(&output, "an earlier export").unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let mut seen = 0;
    let error = render_until(
        &p,
        Path::new("/"),
        &RenderOptions::new(&output),
        &stop,
        |progress| {
            seen = progress.frame;
            if progress.frame >= 30 {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        },
    )
    .unwrap_err()
    .to_string();
    assert_eq!(error, STOPPED);
    assert!((30..1800).contains(&seen), "stopped at frame {seen}");
    assert_eq!(
        std::fs::read_to_string(&output).unwrap(),
        "an earlier export"
    );
    assert_eq!(leftovers(&dir), Vec::<String>::new());
}

/// A killed render leaves its hidden part file behind. The next render to that output removes
/// the ones whose process is gone, and leaves those of a render still running (#92).
#[test]
fn a_render_removes_the_part_files_of_killed_renders() {
    let Some(fixture) = source("code-320x240-30s.mp4", 320, 240, 30, false) else {
        return;
    };
    let dir = fresh_dir("render-stale-parts");
    // A process that has ended, and one that runs.
    let mut ended = Command::new("true").spawn().unwrap();
    ended.wait().unwrap();
    let mut running = Command::new("sleep").arg("60").spawn().unwrap();
    let dead = format!(".export.mp4.part-{}-0", ended.id());
    let live = format!(".export.mp4.part-{}-3", running.id());
    // Another output's, and names that only look alike.
    let others = [
        format!(".other.mp4.part-{}-0", ended.id()),
        format!(".export.mp4.part-{}", ended.id()),
        ".export.mp4.part-x-0".to_owned(),
    ];
    for name in [&dead, &live].into_iter().chain(&others) {
        std::fs::write(dir.join(name), "left over").unwrap();
    }

    let p = project(&fixture, 320, 240, json!([clip(0, 0.0, 0.0, 0.5)]));
    let result = render(
        &p,
        Path::new("/"),
        &RenderOptions::new(dir.join("export.mp4")),
        |_| {},
    );
    let _ = running.kill();
    let _ = running.wait();
    result.unwrap();

    let mut left = leftovers(&dir);
    left.sort();
    let mut expected: Vec<String> = [live].into_iter().chain(others).collect();
    expected.sort();
    assert_eq!(left, expected);
}

/// CPU time (user and system) this process has used, in seconds, as `ps` reports it.
fn cpu_seconds() -> f64 {
    let out = Command::new("ps")
        .args(["-o", "time=", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .split(':')
        .fold(0.0, |total, part| {
            total * 60.0 + part.parse::<f64>().unwrap_or(0.0)
        })
}

/// This process's threads as `priority × count, CPU seconds`, from `ps -M`.
fn priorities() -> String {
    let out = Command::new("ps")
        .args(["-M", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    let mut by: std::collections::BTreeMap<String, (usize, f64)> = Default::default();
    for line in String::from_utf8_lossy(&out.stdout).lines().skip(1) {
        // The columns from the right: user time, system time, priority.
        let mut right = line.split_whitespace().rev();
        let fields: Vec<&str> = if line.starts_with(' ') {
            right.by_ref().take(3).collect()
        } else {
            right
                .by_ref()
                .skip_while(|f| !f.contains(':'))
                .take(3)
                .collect()
        };
        let [user, system, priority] = fields[..] else {
            continue;
        };
        let seconds = |t: &str| {
            t.split(':')
                .fold(0.0, |a, p| a * 60.0 + p.parse::<f64>().unwrap_or(0.0))
        };
        let entry = by.entry(priority.to_owned()).or_default();
        entry.0 += 1;
        entry.1 += seconds(user) + seconds(system);
    }
    by.iter()
        .map(|(p, (n, cpu))| format!("{p} × {n} ({cpu:.1} s CPU)"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// D10's benchmark with #12's measures: 10 minutes of 1080p30 with 20 cuts, from a 12-minute
/// source, with a caption every two seconds burned in (#16). Run it with:
///
/// `cargo test --release -p tandemcut-render --test render -- --ignored --nocapture`
#[test]
#[ignore = "makes a 12-minute 1080p source and renders 10 minutes: minutes"]
fn ten_minutes_of_1080p_with_20_cuts() {
    let Some(source) = source("code-1080p-12min.mp4", 1920, 1080, 720, true) else {
        return;
    };
    // 21 clips from all over the source, back and forth.
    let mut x: u64 = 0x2545_f491;
    let mut random = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % 1_000_000) as f64 / 1_000_000.0
    };
    let mut clips = Vec::new();
    let mut start = 0.0;
    for i in 0..21 {
        let length = if i == 20 {
            600.0 - start
        } else {
            (600.0 - start) / (21 - i) as f64 * (0.5 + random())
        };
        let length = (length * 1000.0).round() / 1000.0;
        let at = ((715.0 - length) * random() * 1000.0).round() / 1000.0;
        clips.push((start, length, at));
        start += length;
    }
    // Captions of 1.5 s every 2 s, as speech gives them.
    let captions: Vec<(f64, f64)> = (0..300)
        .map(|i| (f64::from(i) * 2.0, f64::from(i) * 2.0 + 1.5))
        .collect();
    let cpu = cpu_seconds();
    let mut render_cpu = 0.0;
    let mut threads = String::new();
    let mut said = std::time::Instant::now();
    let (found, rendered, _) = render_and_check(
        "ten-minutes",
        &source,
        (1920, 1080),
        &clips,
        &captions,
        |p| {
            if p.frame == p.total {
                render_cpu = cpu_seconds() - cpu;
            }
            if p.frame > 3000 && threads.is_empty() {
                threads = priorities();
            }
            if said.elapsed().as_secs() >= 10 || p.frame == p.total {
                said = std::time::Instant::now();
                let m = p.memory.unwrap_or_default();
                eprintln!(
                    "render: frame {}/{} at {:.0} fps, {} MB now, {} MB peak",
                    p.frame,
                    p.total,
                    p.fps,
                    m.resident >> 20,
                    m.peak >> 20
                );
            }
        },
    );
    let seconds = rendered.elapsed.as_secs_f64();
    eprintln!(
        "render CPU time {render_cpu:.0} s: {:.2} cores on average",
        render_cpu / seconds
    );
    eprintln!("threads mid-render, by priority (20 is QoS utility, 31 default): {threads}");
    let peak = rendered.peak_memory.unwrap() as f64 / 1e6;
    eprintln!(
        "{} frames in {seconds:.1} s: {:.0} fps, {:.1}× real time; peak memory {peak:.0} MB; \
         {} beeps: worst {:.2} frames from the flash, {:.3} frames from its time",
        rendered.frames,
        rendered.frames as f64 / seconds,
        600.0 / seconds,
        found.beeps,
        found.worst_flash,
        found.worst_sync
    );
    assert!(peak < 300.0, "peak memory {peak:.0} MB");
    assert!(seconds < 600.0, "slower than real time: {seconds:.0} s");
}
