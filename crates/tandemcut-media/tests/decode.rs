//! Frame-accurate decoding (#10) on the fixtures `scripts/make-test-media.sh` makes. In the
//! `index*` fixtures every pixel's luma is 16 + 2 × the frame's index, so a test can tell which
//! frame it got. Without the `ffmpeg` command these tests say so and pass.
//!
//! The VideoToolbox tests (macOS) pass wherever they run: without a VideoToolbox device the decoder
//! falls back to software, and they say so. Set `TANDEMCUT_REQUIRE_VIDEOTOOLBOX=1` to make them
//! fail instead, on a Mac known to have one.

mod common;

use std::path::Path;
use std::process::Command;
use std::time::Instant;

use common::fixtures;
use tandemcut_media::{
    AudioDecoder, Hardware, PixelFormat, VideoDecoder, VideoFrame, VideoOptions,
};

const FPS: f64 = 30.0;
const FRAMES: i64 = 120;

fn nv12() -> VideoOptions {
    VideoOptions {
        format: PixelFormat::Nv12,
        ..VideoOptions::default()
    }
}

fn on(hardware: Hardware) -> VideoOptions {
    VideoOptions { hardware, ..nv12() }
}

/// Says when VideoToolbox did not decode `name`, where a test meant it to: the frames came from
/// the software fallback. Fails instead with `TANDEMCUT_REQUIRE_VIDEOTOOLBOX` set.
fn note_fallback(decoder: &VideoDecoder, name: &str) {
    if decoder.hardware() {
        return;
    }
    let message = format!(
        "VideoToolbox did not decode {name} here (no VideoToolbox device?), so this checked the \
         software fallback instead"
    );
    if std::env::var_os("TANDEMCUT_REQUIRE_VIDEOTOOLBOX").is_some() {
        panic!("{message}");
    }
    note(&message);
}

/// Prints a note that shows when the test passes too: the test harness keeps what `eprintln!`
/// prints to itself unless the test fails. Each note once: in a virtual machine every H.264 seek
/// would say the same.
fn note(message: &str) {
    use std::io::Write;
    static SAID: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.iter().any(|m| m == message) {
        return;
    }
    said.push(message.to_owned());
    let _ = writeln!(std::io::stderr(), "note: {message}");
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
/// Returns the decoder, or `None` without fixtures.
fn seek_randomly(
    name: &str,
    kept: impl Fn(i64) -> bool,
    size: (u32, u32),
    hardware: Hardware,
) -> Option<VideoDecoder> {
    let dir = fixtures()?;
    let mut decoder = VideoDecoder::open(&dir.join(name), on(hardware)).unwrap();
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
    Some(decoder)
}

/// [`seek_randomly`] on VideoToolbox.
fn seek_randomly_on_videotoolbox(name: &str, kept: impl Fn(i64) -> bool, size: (u32, u32)) {
    if let Some(decoder) = seek_randomly(name, kept, size, Hardware::Always) {
        note_fallback(&decoder, name);
    }
}

#[test]
fn seeking_finds_the_frame_showing_at_any_time() {
    seek_randomly("index.mp4", |_| true, (64, 48), Hardware::Off);
    seek_randomly("index-vt.mp4", |_| true, (128, 96), Hardware::Off);
    seek_randomly("index-vt-open-gop.mp4", |_| true, (128, 96), Hardware::Off);
    seek_randomly("index-vt-open-gop.ts", |_| true, (128, 96), Hardware::Off);
}

#[test]
fn seeking_works_on_a_variable_frame_rate() {
    seek_randomly("index-vfr.mp4", kept_in_vfr, (64, 48), Hardware::Off);
    seek_randomly("index-vt-vfr.mp4", kept_in_vfr, (128, 96), Hardware::Off);
}

#[test]
fn seeking_works_on_a_rotated_video() {
    seek_randomly("index-rotated.mp4", |_| true, (48, 64), Hardware::Off);
    seek_randomly("index-vt-rotated.mp4", |_| true, (96, 128), Hardware::Off);
}

#[test]
fn seeking_on_videotoolbox_finds_the_frame_showing_at_any_time() {
    seek_randomly_on_videotoolbox("index-vt.mp4", |_| true, (128, 96));
    seek_randomly_on_videotoolbox("index-vt-hevc.mp4", |_| true, (128, 96));
    seek_randomly_on_videotoolbox("index-vt-open-gop.mp4", |_| true, (128, 96));
    seek_randomly_on_videotoolbox("index-vt-open-gop.ts", |_| true, (128, 96));
}

#[test]
fn seeking_on_videotoolbox_works_on_a_variable_frame_rate() {
    seek_randomly_on_videotoolbox("index-vt-vfr.mp4", kept_in_vfr, (128, 96));
}

#[test]
fn seeking_on_videotoolbox_works_on_a_rotated_video() {
    seek_randomly_on_videotoolbox("index-vt-rotated.mp4", |_| true, (96, 128));
}

/// A seek leaves out frames that end before its target, by their packet's duration. When a
/// file's durations are wrong, the frame showing at the target can be one of them: the seek then
/// runs again without leaving anything out.
#[test]
fn a_seek_notices_a_frame_it_left_out() {
    let Some(dir) = fixtures() else { return };
    for hardware in [Hardware::Off, Hardware::Always] {
        let mut decoder = VideoDecoder::open(&dir.join("index-vt.mp4"), on(hardware)).unwrap();
        decoder.pretend_durations_lie();
        // Backwards, so that each seek starts again from a keyframe. Mid-frame, so the frames
        // before the target would all be left out.
        for n in (0..FRAMES).rev() {
            let t = (n as f64 + 0.5) / FPS;
            let frame = decoder.seek(t).unwrap().unwrap();
            assert_eq!(index(&frame), n, "{hardware:?} at {t}");
        }
    }
}

/// With `Hardware::Ranges`, a seek decodes in software and a range on VideoToolbox, and the two
/// take turns without losing a frame.
#[test]
fn ranges_decode_on_videotoolbox_and_seeks_in_software() {
    let Some(dir) = fixtures() else { return };
    let mut decoder = VideoDecoder::open(&dir.join("index-vt.mp4"), on(Hardware::Ranges)).unwrap();
    let got: Vec<i64> = decoder
        .frames(1.0, 2.0)
        .map(|f| index(&f.unwrap()))
        .collect();
    assert_eq!(got, (30..60).collect::<Vec<_>>());
    note_fallback(&decoder, "index-vt.mp4");

    let frame = decoder.seek(2.51).unwrap().unwrap();
    assert_eq!(index(&frame), 75);
    assert!(!decoder.hardware(), "a seek decodes in software");
    assert_eq!(index(&decoder.next_frame().unwrap().unwrap()), 76);

    // A range right after the seek goes back to VideoToolbox.
    let got: Vec<i64> = decoder
        .frames(2.6, 3.0)
        .map(|f| index(&f.unwrap()))
        .collect();
    assert_eq!(got, (78..90).collect::<Vec<_>>());
    note_fallback(&decoder, "index-vt.mp4");
}

/// Whether this runs in a virtual machine, as on CI's hosted Mac: there H.264 decodes in software.
fn in_a_virtual_machine() -> bool {
    Command::new("sysctl")
        .args(["-n", "kern.hv_vmm_present"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "1")
}

/// How two pictures differ, plane by plane: the largest difference, where it is, the mean, and
/// how many bytes differ. `None` within `tolerance`.
fn difference(a: &VideoFrame, b: &VideoFrame, tolerance: u8) -> Option<String> {
    let mut report = None;
    for (index, (pa, pb)) in a.planes.iter().zip(&b.planes).enumerate() {
        assert_eq!(pa.stride, pb.stride);
        let (mut worst, mut at, mut sum, mut count) = (0, 0, 0u64, 0);
        for (i, (x, y)) in pa.data.iter().zip(&pb.data).enumerate() {
            let d = x.abs_diff(*y);
            sum += u64::from(d);
            count += usize::from(d > tolerance);
            if d > worst {
                (worst, at) = (d, i);
            }
        }
        if worst > tolerance {
            let mean = sum as f64 / pa.data.len() as f64;
            report.get_or_insert_with(String::new).push_str(&format!(
                " plane {index}: up to {worst} at ({}, {}), mean {mean:.3}, {count} of {} bytes;",
                at % pa.stride,
                at / pa.stride,
                pa.data.len()
            ));
        }
    }
    report
}

/// After a seek, VideoToolbox shows no frame it decoded before. In a file with open GOPs, seeking
/// into the second GOP from some frames of the first showed pictures 29 frames old: here from
/// each of them, with a seek and with a range.
#[test]
fn a_seek_into_an_open_gop_shows_the_right_frame() {
    let Some(dir) = fixtures() else { return };
    let name = "index-vt-open-gop.mp4";
    let at = |n: i64| (n as f64 + 0.5) / FPS;
    for hardware in [Hardware::Always, Hardware::Ranges] {
        for from in 0..58 {
            let mut decoder = VideoDecoder::open(&dir.join(name), on(hardware)).unwrap();
            for frame in decoder.frames(0.0, at(from)) {
                frame.unwrap();
            }
            // More than 2 s on, so that the decoder seeks rather than decodes on.
            for to in [from + 61, 119] {
                let got: Vec<i64> = match hardware {
                    Hardware::Ranges => decoder
                        .frames(at(to), at(to) + 0.01)
                        .map(|f| index(&f.unwrap()))
                        .collect(),
                    _ => vec![index(&decoder.seek(at(to)).unwrap().unwrap())],
                };
                assert_eq!(got, [to], "{hardware:?} from frame {from}");
            }
            note_fallback(&decoder, name);
        }
    }
}

/// With `Hardware::Ranges`, random seeks and ranges on one decoder, in a file with open GOPs:
/// software and VideoToolbox take turns, and every frame is the right one.
#[test]
fn seeks_and_ranges_take_turns_in_any_order() {
    let Some(dir) = fixtures() else { return };
    let name = "index-vt-open-gop.mp4";
    let mut decoder = VideoDecoder::open(&dir.join(name), on(Hardware::Ranges)).unwrap();
    let near_a_boundary = |t: f64| (t * FPS - (t * FPS).round()).abs() < 0.01;
    let mut random = Lcg(5);
    let mut on_hardware = false;
    for step in 0..1000 {
        let from = random.next() * 4.0;
        let to = from + 0.01 + random.next() * 0.5;
        if near_a_boundary(from) || near_a_boundary(to) {
            continue;
        }
        let first = (from * FPS).floor() as i64;
        if random.next() < 0.5 {
            let frame = decoder.seek(from).unwrap().unwrap();
            assert_eq!(index(&frame), first, "step {step}: seek to {from}");
        } else {
            let got: Vec<i64> = decoder
                .frames(from, to)
                .map(|f| index(&f.unwrap()))
                .collect();
            let end = ((to * FPS).ceil() as i64).min(FRAMES);
            assert_eq!(
                got,
                (first..end).collect::<Vec<_>>(),
                "step {step}: {from} to {to}"
            );
            on_hardware |= decoder.hardware();
        }
    }
    if !on_hardware {
        note_fallback(&decoder, name);
    }
}

/// VideoToolbox gives the same pictures as software, frame by frame and after seeks: the same
/// bytes for 8-bit video, full range too, and within 1 for 10-bit video, whose NV12 is rounded on
/// another path.
///
/// On a virtual Mac, VideoToolbox gives H.264 wrong colours, so H.264 decodes in software there
/// (#85): this checks that it does.
#[test]
fn videotoolbox_gives_the_same_pictures_as_software() {
    let Some(dir) = fixtures() else { return };
    let virtual_machine = in_a_virtual_machine();
    for (name, tolerance, h264) in [
        ("video.mp4", 0, true),
        ("video-rotated.mp4", 0, true),
        ("video-full-range.mp4", 0, true),
        ("video-hevc-10bit.mp4", 1, false),
        ("video-hevc-444-full-range.mp4", 0, false),
    ] {
        for format in [PixelFormat::Nv12, PixelFormat::Rgba] {
            let open = |hardware| {
                let options = VideoOptions {
                    format,
                    hardware,
                    ..VideoOptions::default()
                };
                VideoDecoder::open(&dir.join(name), options).unwrap()
            };
            let mut software = open(Hardware::Off);
            let mut hardware = open(Hardware::Always);
            if let Some(how) = first_difference(&mut software, &mut hardware, tolerance) {
                panic!("{name} {format:?} {how}");
            }
            if virtual_machine && h264 {
                assert!(
                    !hardware.hardware(),
                    "{name}: VideoToolbox decoded H.264 in a virtual machine"
                );
            } else {
                note_fallback(&hardware, name);
            }
        }
    }
}

/// Compares every frame two decoders give, then the frames that a few seeks give (those leave
/// frames out and open VideoToolbox again). The first difference beyond `tolerance`, in words.
fn first_difference(
    software: &mut VideoDecoder,
    hardware: &mut VideoDecoder,
    tolerance: u8,
) -> Option<String> {
    let mut previous: Option<VideoFrame> = None;
    let mut ours = hardware.frames(0.0, f64::MAX);
    for theirs in software.frames(0.0, f64::MAX) {
        let theirs = theirs.unwrap();
        let ours = ours.next().expect("as many frames").unwrap();
        if let Some(how) = compare(&ours, &theirs, previous.as_ref(), tolerance) {
            return Some(how);
        }
        previous = Some(theirs);
    }
    assert!(previous.is_some(), "no frames");
    assert!(ours.next().is_none(), "as many frames");
    for t in [1.0, 0.5, 1.9] {
        let theirs = software.seek(t).unwrap().unwrap();
        let ours = hardware.seek(t).unwrap().unwrap();
        if let Some(how) = compare(&ours, &theirs, None, tolerance) {
            return Some(format!("after a seek to {t}, {how}"));
        }
    }
    None
}

/// How two frames differ beyond `tolerance`, and how the first compares with the frame before
/// the second.
fn compare(
    ours: &VideoFrame,
    theirs: &VideoFrame,
    before: Option<&VideoFrame>,
    tolerance: u8,
) -> Option<String> {
    assert_eq!(
        (ours.pts, ours.width, ours.height),
        (theirs.pts, theirs.width, theirs.height)
    );
    let report = difference(ours, theirs, tolerance)?;
    let mut how = format!("at {}: differs:{report}", theirs.pts);
    if let Some(before) = before {
        let against = difference(ours, before, 0).unwrap_or_else(|| " the same".into());
        how.push_str(&format!(" against the frame before:{against}"));
    }
    Some(how)
}

/// VideoToolbox refuses index.mp4 (lossless High 4:4:4, 64x48), and a PNG has no VideoToolbox
/// decoder: both decode in software.
#[test]
fn what_videotoolbox_refuses_decodes_in_software() {
    let Some(dir) = fixtures() else { return };
    let decoder = seek_randomly("index.mp4", |_| true, (64, 48), Hardware::Always).unwrap();
    assert!(!decoder.hardware(), "VideoToolbox decoded index.mp4");

    let mut decoder = VideoDecoder::open(&dir.join("image.png"), on(Hardware::Always)).unwrap();
    assert!(!decoder.hardware(), "no VideoToolbox decoder for PNG");
    let frame = decoder.seek(0.0).unwrap().unwrap();
    assert_eq!((frame.width, frame.height), (200, 100));
}

/// When VideoToolbox fails in the middle of a stream, software carries on from the next frame:
/// none is lost or repeated.
#[test]
fn videotoolbox_failing_mid_stream_falls_back_to_software() {
    let Some(dir) = fixtures() else { return };
    let path = dir.join("index-vt.mp4");
    for fail_after in [0, 1, 29, 30, 45, 119] {
        let mut decoder = VideoDecoder::open(&path, on(Hardware::Always)).unwrap();
        decoder.fail_hardware_after(fail_after);
        let got: Vec<i64> = decoder
            .frames(0.0, 4.0)
            .map(|f| index(&f.unwrap()))
            .collect();
        assert_eq!(
            got,
            (0..120).collect::<Vec<_>>(),
            "failing after {fail_after}"
        );
        assert!(!decoder.hardware(), "failing after {fail_after}");
    }

    // In the middle of a seek, and of a range after a seek.
    let mut decoder = VideoDecoder::open(&path, on(Hardware::Always)).unwrap();
    decoder.fail_hardware_after(5);
    assert_eq!(index(&decoder.seek(3.31).unwrap().unwrap()), 99);
    let mut decoder = VideoDecoder::open(&path, on(Hardware::Always)).unwrap();
    assert_eq!(index(&decoder.seek(1.51).unwrap().unwrap()), 45);
    decoder.fail_hardware_after(3);
    let got: Vec<i64> = decoder
        .frames(1.6, 2.2)
        .map(|f| index(&f.unwrap()))
        .collect();
    assert_eq!(got, (48..66).collect::<Vec<_>>());
    assert!(!decoder.hardware());
}

/// A VideoToolbox frame is copied into memory only when handed out (#100). When that copy fails,
/// the same frame comes from software instead, and the frames after it follow on.
#[test]
fn a_failed_copy_from_videotoolbox_falls_back_to_software() {
    let Some(dir) = fixtures() else { return };
    let path = dir.join("index-vt.mp4");
    for fail_after in [0, 1, 17] {
        let mut decoder = VideoDecoder::open(&path, on(Hardware::Always)).unwrap();
        decoder.fail_hardware_copy_after(fail_after);
        let got: Vec<i64> = decoder
            .frames(1.0, 2.5)
            .map(|f| index(&f.unwrap()))
            .collect();
        assert_eq!(
            got,
            (30..75).collect::<Vec<_>>(),
            "failing after {fail_after}"
        );
        assert!(!decoder.hardware(), "failing after {fail_after}");
    }

    // In a seek far from its keyframe, where only the frame at the target is copied.
    let mut decoder = VideoDecoder::open(&path, on(Hardware::Always)).unwrap();
    decoder.fail_hardware_copy_after(0);
    assert_eq!(index(&decoder.seek(3.31).unwrap().unwrap()), 99);
    assert_eq!(index(&decoder.next_frame().unwrap().unwrap()), 100);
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
    let difference = mean_difference_from_ffmpeg(&path, &ours);
    assert!(difference < 4.0, "mean difference {difference}");
}

/// How far an RGBA frame at 1 s is from what the `ffmpeg` command makes of it, on average.
fn mean_difference_from_ffmpeg(path: &Path, ours: &VideoFrame) -> f64 {
    let theirs = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-ss", "1", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .output()
        .unwrap()
        .stdout;
    assert_eq!(theirs.len(), ours.planes[0].data.len());
    theirs
        .iter()
        .zip(&ours.planes[0].data)
        .map(|(a, b)| f64::from(a.abs_diff(*b)))
        .sum::<f64>()
        / theirs.len() as f64
}

/// Full-range video shows as the `ffmpeg` command shows it, however the decoder marks the range:
/// the H.264 decoder as a `yuvj` format, the HEVC decoder in `color_range` alone. 4:4:4 needs no
/// chroma scaling, so it comes out the same; read as limited range, it was 0.8 off on average.
#[test]
fn full_range_video_keeps_its_range() {
    let Some(dir) = fixtures() else { return };
    for (name, most) in [
        ("video-full-range.mp4", 1.0),
        ("video-hevc-444-full-range.mp4", 0.1),
    ] {
        let path = dir.join(name);
        let options = VideoOptions {
            format: PixelFormat::Rgba,
            ..VideoOptions::default()
        };
        let ours = VideoDecoder::open(&path, options)
            .unwrap()
            .seek(1.0)
            .unwrap()
            .unwrap();
        let difference = mean_difference_from_ffmpeg(&path, &ours);
        assert!(difference < most, "{name}: mean difference {difference}");
    }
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

/// How many samples `seek` (decoded from a seek) is shifted against `through` (the whole file
/// read from the start) when it should start at sample `at`, and how far the two then differ on
/// average. Compares the left side from 2048 samples on, after the decoders settle.
fn alignment(seek: &[f32], through: &[f32], at: usize) -> (i64, f32) {
    let (settle, n) = (2048, 2048);
    let mut best = (0, f32::MAX);
    // More than one AAC frame (1024 samples) either way.
    for lag in -1100i64..=1100 {
        let from = at as i64 + settle as i64 + lag;
        if from < 0 || (from as usize + n) * 2 > through.len() || (settle + n) * 2 > seek.len() {
            continue;
        }
        let error = (0..n)
            .map(|i| (seek[(settle + i) * 2] - through[(from as usize + i) * 2]).abs())
            .sum::<f32>()
            / n as f32;
        if error < best.1 {
            best = (lag, error);
        }
    }
    best
}

/// Seeks `chirp.ts` to each of `times` and checks that the sound starts there to the sample.
fn seeks_land_on_the_sample(late: bool) {
    let Some(dir) = fixtures() else { return };
    let mut decoder = AudioDecoder::open(&dir.join("chirp.ts"), 48_000).unwrap();
    let (first, through) = decode_all(&mut decoder);
    assert_eq!(first, 0.0);
    // Near the start, where MPEG-TS seeks went wrong for the video (#85), then all over.
    let times = [
        0.0, 0.001, 0.0213, 0.05, 0.3, 1.0, 1.99, 2.0, 3.333, 4.75, 6.02, 7.5,
    ];
    for t in times {
        if late {
            decoder.pretend_seek_lands_late();
        }
        decoder.seek(t).unwrap();
        let (start, samples) = decode_all(&mut decoder);
        assert_eq!(start, t, "the sound after a seek to {t} s");
        let at = (t * 48_000.0).round() as usize;
        assert_eq!(
            samples.len(),
            through.len() - at * 2,
            "the sound after a seek to {t} s runs to the end"
        );
        let (lag, error) = alignment(&samples, &through, at);
        assert!(
            lag == 0 && error < 0.01,
            "a seek to {t} s is {lag} samples off (error {error})"
        );
    }
}

/// In MPEG-TS, which has no index, a seek lands where a search through the file finds the
/// time. The sound must still start at the exact sample (#92).
#[test]
fn audio_seeks_in_mpeg_ts_land_on_the_sample() {
    seeks_land_on_the_sample(false);
}

/// A seek that lands after its target steps back until it is before it: the mixer relies on
/// each block starting where it asked.
#[test]
fn an_audio_seek_that_lands_late_steps_back() {
    seeks_land_on_the_sample(true);
}

/// Where the sound after the jump in `chirp-gap.ts` starts, in sample frames: after the first
/// second of silence, the first sample that is not.
fn after_the_gap(through: &[f32]) -> usize {
    let quiet = through
        .chunks(2)
        .position(|lr| lr[0] == 0.0)
        .expect("the gap is silent");
    let gap_end = quiet
        + through[quiet * 2..]
            .chunks(2)
            .position(|lr| lr[0] != 0.0)
            .expect("sound after the gap");
    assert!(
        gap_end - quiet > 48_000,
        "a gap of {} samples",
        gap_end - quiet
    );
    gap_end
}

/// Seeks `chirp-gap.ts` before, into and after its jump in the timestamps: the sound starts at
/// the time asked, silence fills the gap, and the sound after it is there at the right time.
fn seeks_around_a_gap(late: bool) {
    let Some(dir) = fixtures() else { return };
    let mut decoder = AudioDecoder::open(&dir.join("chirp-gap.ts"), 48_000).unwrap();
    let (first, through) = decode_all(&mut decoder);
    assert_eq!(first, 0.0);
    // The first part's 4 s, the gap, then the second part's 4 s from 99.93 s.
    let resumed = after_the_gap(&through);
    let resumed_at = resumed as f64 / 48_000.0;
    assert!(
        (resumed_at - 99.933).abs() < 0.03,
        "resumed at {resumed_at} s"
    );
    let frames = through.len() / 2;
    assert!(
        (frames as i64 - (resumed + 4 * 48_000) as i64).abs() <= 2048,
        "{frames} sample frames"
    );
    let times = [
        0.5, 3.9, 4.02, 4.5, 50.0, 99.0, 99.9, 99.95, 100.0, 100.1, 100.23, 101.5,
    ];
    for t in times {
        if late {
            decoder.pretend_seek_lands_late();
        }
        decoder.seek(t).unwrap();
        let (start, samples) = decode_all(&mut decoder);
        assert_eq!(start, t, "the sound after a seek to {t} s");
        let at = (t * 48_000.0).round() as usize;
        assert_eq!(
            samples.len(),
            through.len() - at * 2,
            "the sound after a seek to {t} s runs to the end"
        );
        // Compared from 2048 samples on, over 2048, with up to 1100 either way: inside the
        // first part's 4 s.
        if at + 5200 < 4 * 48_000 {
            let (lag, error) = alignment(&samples, &through, at);
            assert!(
                lag == 0 && error < 0.01,
                "a seek to {t} s is {lag} samples off (error {error})"
            );
        }
        if at < resumed {
            // Silent from the end of the first part to the jump, then the second part.
            let silent_from = at.max(4 * 48_000 + 2048) - at;
            assert!(
                samples[silent_from * 2..(resumed - at) * 2]
                    .iter()
                    .all(|&s| s == 0.0),
                "the gap is silent after a seek to {t} s"
            );
            let (lag, error) = alignment(&samples[(resumed - at) * 2..], &through, resumed);
            assert!(
                lag == 0 && error < 0.01,
                "after a seek to {t} s, the sound after the gap is {lag} samples off (error {error})"
            );
        } else {
            let (lag, error) = alignment(&samples, &through, at);
            assert!(
                lag == 0 && error < 0.01,
                "a seek to {t} s is {lag} samples off (error {error})"
            );
        }
    }
}

/// A gap in the timestamps of an MPEG-TS file is silence, and seeks around it land on the
/// sample (#94).
#[test]
fn audio_seeks_around_a_timestamp_gap_land_on_the_sample() {
    seeks_around_a_gap(false);
}

/// The same with each seek landing late, after the jump for a target just after it.
#[test]
fn an_audio_seek_around_a_timestamp_gap_that_lands_late_steps_back() {
    seeks_around_a_gap(true);
}

/// Jitter in the timestamps leaves the sound where it is: a frame stamped 15 ms late, followed
/// by one on time again, plays on as if it were on time (#94, #154).
#[test]
fn timestamp_jitter_does_not_make_the_sound_drift() {
    let Some(dir) = fixtures() else { return };
    let (_, steady) = decode_all(&mut AudioDecoder::open(&dir.join("chirp.ts"), 48_000).unwrap());
    let mut decoder = AudioDecoder::open(&dir.join("chirp-jitter.ts"), 48_000).unwrap();
    let (start, jittered) = decode_all(&mut decoder);
    assert_eq!(start, 0.0);
    let (frames, expected) = (jittered.len() / 2, steady.len() / 2);
    assert!(
        (frames as i64 - expected as i64).abs() <= 1024,
        "{frames} sample frames, not about {expected}"
    );
    // Away from the late packets (every 20th from the 11th), up to the end, after 17 of them,
    // the sound is still where chirp.ts has it.
    for packet in [82, 182, 342] {
        let at = packet * 1024;
        let t = at as f64 / 48_000.0;
        let (lag, error) = alignment(&jittered[at * 2..], &steady, at);
        assert!(
            lag.abs() <= 1 && error < 0.01,
            "at {t} s the sound is {lag} samples off (error {error})"
        );
    }
}

/// The left side of interleaved stereo samples.
fn left(samples: &[f32]) -> Vec<f32> {
    samples.chunks(2).map(|lr| lr[0]).collect()
}

/// The steps from one sample to the next, largest first.
fn steps(left: &[f32]) -> Vec<f32> {
    let mut steps: Vec<f32> = left.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
    steps.sort_by(|a, b| b.total_cmp(a));
    steps
}

/// The step from one sample to the next that 99.9% of the chirp's steps stay under, and a
/// quarter more: anything above it would be heard as a click.
fn click(steady: &[f32]) -> f32 {
    let steps = steps(&left(steady));
    steps[steps.len() / 1000] * 1.25
}

/// Runs of silence of 1 ms or more in the sound, after its first two AAC frames. Near silence
/// counts too: an encoder's padding is a few ten-thousandths, not exact zeros. The first two
/// frames are left out because the chirp's own encoding dips below 1e-3 there for about 1 ms
/// (samples 604 to 656 of `chirp.ts`, with FFmpeg 6.1; 9.1 is quiet only before sample 1024),
/// after sound, so skipping only a run at the very start is not enough on 6.1.
fn silent_runs(left: &[f32]) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut from = None;
    for (i, &s) in left.iter().enumerate() {
        match (s.abs() < 1e-3, from) {
            (true, None) => from = Some(i),
            (false, Some(f)) => {
                if i - f >= 48 && f >= 2048 {
                    runs.push((f, i));
                }
                from = None;
            }
            _ => {}
        }
    }
    runs
}

/// Jitter does not cut the sound either: a late frame that the next one takes back plays on
/// without silence before it or a drop after it, so nothing clicks (#154).
#[test]
fn timestamp_jitter_leaves_no_silence_and_no_clicks() {
    let Some(dir) = fixtures() else { return };
    let (_, steady) = decode_all(&mut AudioDecoder::open(&dir.join("chirp.ts"), 48_000).unwrap());
    let (_, jittered) =
        decode_all(&mut AudioDecoder::open(&dir.join("chirp-jitter.ts"), 48_000).unwrap());
    let jittered = left(&jittered);
    assert_eq!(
        silent_runs(&jittered),
        [],
        "silent runs (from, to) in sample frames"
    );
    let (largest, limit) = (steps(&jittered)[0], click(&steady));
    assert!(largest <= limit, "a step of {largest}, more than {limit}");
}

/// An offset that persists moves the sound: 15 ms late from the 100th packet on is 15 ms of
/// silence, faded out before and in after, and the sound after it 15 ms later (#94, #154).
#[test]
fn a_late_offset_that_persists_gets_silence_without_clicks() {
    let Some(dir) = fixtures() else { return };
    let (_, steady) = decode_all(&mut AudioDecoder::open(&dir.join("chirp.ts"), 48_000).unwrap());
    let (_, late) =
        decode_all(&mut AudioDecoder::open(&dir.join("chirp-late.ts"), 48_000).unwrap());
    assert_eq!(late.len(), steady.len() + 720 * 2, "15 ms longer");
    let at = 100 * 1024;
    let runs = silent_runs(&left(&late));
    assert_eq!(runs.len(), 1, "silent runs {runs:?}");
    let (from, to) = runs[0];
    assert!(
        from <= at && to >= at + 720 - 1 && to - from <= 720 + 8,
        "silence from {from} to {to}, not 720 sample frames at {at}"
    );
    // Faded to nothing at both edges of the silence: the chirp's 0.3 over 144 sample frames.
    let edges = [late[(from - 1) * 2], late[to * 2]];
    assert!(
        edges.iter().all(|s| s.abs() < 0.005),
        "the sound next to the silence: {edges:?}"
    );
    let (largest, limit) = (steps(&left(&late))[0], click(&steady));
    assert!(largest <= limit, "a step of {largest}, more than {limit}");
    for at in [at + 2048, 300 * 1024] {
        let (lag, error) = alignment(&late[(at + 720) * 2..], &steady, at);
        assert!(
            lag == 0 && error < 0.01,
            "after the offset the sound is {lag} samples off (error {error})"
        );
    }
}

/// Overlaps in a row each drop their sound with a cross-fade, so none clicks, and the count
/// carries its rounding over, so 94 of them at 44.1 kHz come out to the sample (#154). Seeks
/// across them land as reading through does.
#[test]
fn overlaps_in_a_row_drop_to_the_sample_without_clicks() {
    let Some(dir) = fixtures() else { return };
    let (_, steady) = decode_all(&mut AudioDecoder::open(&dir.join("chirp.ts"), 48_000).unwrap());
    let mut decoder = AudioDecoder::open(&dir.join("chirp-back.ts"), 48_000).unwrap();
    let (_, back) = decode_all(&mut decoder);
    assert_eq!(
        back.len(),
        steady.len() - 94 * 720 * 2,
        "94 × 15 ms shorter"
    );
    let (largest, limit) = (steps(&left(&back))[0], click(&steady));
    assert!(largest <= limit, "a step of {largest}, more than {limit}");
    assert_eq!(silent_runs(&left(&back)), [], "silent runs");
    // After the overlaps the sound is where the timestamps put it.
    let at = 250 * 1024;
    let (lag, error) = alignment(&back[(at - 94 * 720) * 2..], &steady, at);
    assert!(
        lag == 0 && error < 0.01,
        "after the overlaps the sound is {lag} samples off (error {error})"
    );
    for t in [1.0, 2.5, 3.2, 5.0] {
        decoder.seek(t).unwrap();
        let (start, samples) = decode_all(&mut decoder);
        assert_eq!(start, t);
        let at = (t * 48_000.0).round() as usize;
        assert_eq!(
            samples.len(),
            back.len() - at * 2,
            "the sound after a seek to {t} s runs to the end"
        );
        let (lag, error) = alignment(&samples, &back, at);
        assert!(
            lag == 0 && error < 0.01,
            "a seek to {t} s is {lag} samples off (error {error})"
        );
    }
    // 15 ms is 661.5 sample frames at 44.1 kHz: rounded one by one, 94 of them came out 47 off.
    let (_, jittered) =
        decode_all(&mut AudioDecoder::open(&dir.join("chirp-jitter.ts"), 44_100).unwrap());
    let (_, back) =
        decode_all(&mut AudioDecoder::open(&dir.join("chirp-back.ts"), 44_100).unwrap());
    let short = (jittered.len() - back.len()) as f64 / 2.0;
    assert!(
        (short - 94.0 * 661.5).abs() <= 1.0,
        "{short} sample frames dropped, not 6218"
    );
}

/// A last frame stamped before the one ahead of it ends has nothing after it to show the offset
/// persists: it plays whole, as the end of a file from some AAC encoders needs (#154).
#[test]
fn a_last_frame_stamped_early_keeps_its_sound() {
    let Some(dir) = fixtures() else { return };
    let (_, steady) = decode_all(&mut AudioDecoder::open(&dir.join("chirp.ts"), 48_000).unwrap());
    let (_, end) = decode_all(&mut AudioDecoder::open(&dir.join("chirp-end.ts"), 48_000).unwrap());
    assert_eq!(
        end.len(),
        steady.len(),
        "the last frame's samples are all there"
    );
    let tail = steady.len() - 1024 * 2;
    let off = end[tail..]
        .iter()
        .zip(&steady[tail..])
        .map(|(a, b)| (a - b).abs())
        .fold(0f32, f32::max);
    assert!(off < 0.01, "the last frame differs by up to {off}");
    // A seek onto the last frame or just before it ends where reading from the start does.
    let mut decoder = AudioDecoder::open(&dir.join("chirp-end.ts"), 48_000).unwrap();
    for t in [7.97, 7.99, 7.995] {
        decoder.seek(t).unwrap();
        let (start, samples) = decode_all(&mut decoder);
        assert_eq!(start, t);
        let at = (t * 48_000.0).round() as usize;
        assert_eq!(
            samples.len(),
            end.len() - at * 2,
            "the sound after a seek to {t} s runs to the end"
        );
        let off = samples
            .iter()
            .zip(&end[at * 2..])
            .map(|(a, b)| (a - b).abs())
            .fold(0f32, f32::max);
        assert!(off < 0.01, "a seek to {t} s differs by up to {off}");
    }
}

/// Where FFmpeg's concat demuxer joins two MP4 files, the encoder delay makes the second
/// overlap the first; dropping it must not click, though the second starts at full level
/// (#154). The first file's padding still plays as a short near silence before the join: a
/// cost D20 names.
#[test]
fn a_concat_join_does_not_click() {
    let Some(dir) = fixtures() else { return };
    let (_, steady) = decode_all(&mut AudioDecoder::open(&dir.join("chirp.ts"), 48_000).unwrap());
    // Two rates: at 48 kHz the cut leaves no step at this join, even with no fades; resampled
    // to 44.1 kHz it does.
    for rate in [48_000, 44_100] {
        let (_, joined) =
            decode_all(&mut AudioDecoder::open(&dir.join("chirp-joined.mp4"), rate).unwrap());
        let joined = left(&joined);
        let at = |t: f64| (t * f64::from(rate)) as usize;
        // From 100 ms before the join to 150 ms after it.
        let join = &joined[at(3.9)..at(4.15)];
        let (largest, limit) = (steps(join)[0], click(&steady));
        assert!(
            largest <= limit,
            "a step of {largest} at the join at {rate} Hz, more than {limit}"
        );
        let runs = silent_runs(&joined);
        assert!(
            runs.iter()
                .all(|&(from, to)| from >= at(3.9) && to <= at(4.15) && to - from <= at(0.012)),
            "silence at {rate} Hz other than the padding before the join: {runs:?}"
        );
    }
}

/// When FFmpeg trims the encoder delay off the first frame, as in an MP3 that LAME made, the
/// trim is not taken for a gap: the sound starts at once, with no silence before it.
#[test]
fn a_trimmed_first_frame_starts_with_sound() {
    let Some(dir) = fixtures() else { return };
    let mut decoder = AudioDecoder::open(&dir.join("sine.mp3"), 48_000).unwrap();
    let (start, samples) = decode_all(&mut decoder);
    assert_eq!(start, 0.0);
    let silent = samples.chunks(2).position(|lr| lr[0] != 0.0);
    assert_eq!(silent, Some(0), "the first sounding sample");
    let frames = samples.len() / 2;
    assert!(
        (frames as i64 - 4 * 48_000).abs() <= 1152,
        "{frames} sample frames"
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
    let path = make_1080p_with_sound(dir, "short-1080p-aac.mp4", 20);
    let growth = measure_audio(&path);
    assert!(growth < 15, "memory grew by {growth} MB");
}

/// Ten minutes of 1080p30 H.264 with sound, decoded through by both decoders, the video in
/// software and on VideoToolbox: memory must stay flat. Slow (it first makes the file), so it runs
/// only when asked: `cargo test --release -p tandemcut-media --test decode -- --ignored
/// --nocapture`. Prints the decode speed.
#[test]
#[ignore = "makes and decodes ten minutes of 1080p; run with --ignored"]
fn ten_minutes_of_1080p_decode_in_flat_memory() {
    let Some(dir) = fixtures() else { return };
    let path = make_1080p_with_sound(dir, "long-1080p-aac.mp4", 600);
    measure(&path, PixelFormat::Nv12, Hardware::Off);
    measure(&path, PixelFormat::Nv12, Hardware::Always);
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

fn measure(path: &Path, format: PixelFormat, hardware: Hardware) {
    let mut decoder = VideoDecoder::open(
        path,
        VideoOptions {
            format,
            hardware,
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
    let decoder_name = if decoder.hardware() {
        "VideoToolbox".to_owned()
    } else {
        format!("software, {} threads", tandemcut_media::default_threads())
    };
    println!(
        "{}: {frames} frames to {last:.1} s, {:.0} fps ({decoder_name}), memory {} MB at the start, grew {growth} MB",
        path.display(),
        (frames - 31) as f64 / seconds,
        before / 1024,
    );
    if hardware != Hardware::Off {
        note_fallback(&decoder, "the ten-minute file");
    }
    assert!(frames >= 17_990, "{frames} frames");
    assert!(growth < 20, "memory grew by {growth} MB");
}

/// A damaged source decodes as far as it can, and the decoder says from when it was damaged
/// (#106): a video goes on past the damage, a cut JPEG gives no picture at all.
#[test]
fn damage_is_noted_with_its_time() {
    let Some(dir) = fixtures() else { return };
    let mut whole = VideoDecoder::open(&dir.join("video.mp4"), nv12()).unwrap();
    while whole.next_frame().unwrap().is_some() {}
    assert_eq!(whole.damaged(), None);

    let path = dir.join("video-damaged.mp4");
    let mut damaged = VideoDecoder::open(&path, nv12()).unwrap();
    let mut frames = 0;
    while damaged.next_frame().unwrap().is_some() {
        frames += 1;
    }
    assert_eq!(frames, 100, "every frame comes out, damaged or not");
    let at = damaged.damaged().expect("the overwritten frames are noted");
    assert!((2.0..3.0).contains(&at), "damaged from {at}");
    // A seek past the damaged keyframe interval never meets it.
    let mut later = VideoDecoder::open(&path, nv12()).unwrap();
    later.seek(3.5).unwrap().unwrap();
    assert_eq!(later.damaged(), None);

    let mut image = VideoDecoder::open(&dir.join("image.jpg"), nv12()).unwrap();
    assert!(image.seek(0.0).unwrap().is_some());
    assert_eq!(image.damaged(), None);
    let mut cut = VideoDecoder::open(&dir.join("image-cut.jpg"), nv12()).unwrap();
    assert!(cut.seek(0.0).unwrap().is_none(), "no half picture");
    assert_eq!(cut.damaged(), Some(0.0));
}

/// HEVC damage is found where the file carries a decoded picture hash (#131): a frame that fails
/// its hash is noted, and left out before FFmpeg 7.1. HEVC without the hash decodes as before,
/// nothing noted.
#[test]
fn hevc_damage_is_found_by_the_picture_hash() {
    let Some(dir) = fixtures() else { return };
    let path = dir.join("video-damaged-hevc.mp4");
    // One thread, as `render` decodes: from FFmpeg 7.1 every frame then comes out.
    let one = VideoOptions {
        threads: 1,
        ..nv12()
    };
    let mut damaged = VideoDecoder::open(&path, one).unwrap();
    let mut frames = 0;
    while damaged.next_frame().unwrap().is_some() {
        frames += 1;
    }
    if tandemcut_media::features::hevc_leaves_failed_hash_out() {
        assert!(
            (50..100).contains(&frames),
            "{frames} frames: the damaged ones are left out"
        );
    } else {
        assert_eq!(frames, 100, "the damaged ones come out, concealed");
    }
    let at = damaged
        .damaged()
        .expect("the frames that fail their hash are noted");
    assert!((2.0..3.0).contains(&at), "damaged from {at}");
    let mut early = VideoDecoder::open(&path, nv12()).unwrap();
    for _ in 0..25 {
        assert!(early.next_frame().unwrap().is_some());
    }
    assert_eq!(early.damaged(), None, "the first second passes its hashes");
    // With frame threads, FFmpeg 7.1 puts frames out of order after the failed ones; times still
    // only go forward.
    let four = VideoOptions {
        threads: 4,
        ..nv12()
    };
    let mut threaded = VideoDecoder::open(&path, four).unwrap();
    let mut last = f64::NEG_INFINITY;
    while let Some(frame) = threaded.next_frame().unwrap() {
        assert!(frame.pts > last, "{} after {last}", frame.pts);
        last = frame.pts;
    }
    assert!(threaded.damaged().is_some());

    for name in ["video-hevc-10bit.mp4", "video-hevc-444-full-range.mp4"] {
        let mut whole = VideoDecoder::open(&dir.join(name), nv12()).unwrap();
        let mut frames = 0;
        while whole.next_frame().unwrap().is_some() {
            frames += 1;
        }
        assert!(frames > 0, "{name}");
        assert_eq!(whole.damaged(), None, "{name}");
    }
}

/// A file that decodes without error gives every frame FFmpeg gives, in the order it gives them,
/// also where its timestamps step back: dropping frames out of order is only for the frames after
/// a failed HEVC hash (#131).
#[test]
fn a_frame_stamped_before_the_one_ahead_still_comes_out() {
    let Some(dir) = fixtures() else { return };
    let path = dir.join("video-raw-bframes.mp4");
    let framemd5 = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(&path)
        .args([
            "-map",
            "0:v",
            "-fps_mode",
            "passthrough",
            "-f",
            "framemd5",
            "-",
        ])
        .output()
        .unwrap()
        .stdout;
    let theirs = String::from_utf8_lossy(&framemd5)
        .lines()
        .filter(|l| !l.starts_with('#'))
        .count();
    assert!(theirs > 0);
    for threads in [1, 4] {
        let opts = VideoOptions { threads, ..nv12() };
        let mut decoder = VideoDecoder::open(&path, opts).unwrap();
        let mut ours = 0;
        while decoder.next_frame().unwrap().is_some() {
            ours += 1;
        }
        assert_eq!(ours, theirs, "{threads} threads");
        assert_eq!(decoder.damaged(), None);
    }
}

/// Where the first sample over half the beep's level is, in seconds after the block's start.
fn onset(samples: &[f32]) -> Option<f64> {
    samples
        .chunks(2)
        .position(|lr| lr[0].abs() > 0.25)
        .map(|n| n as f64 / 48_000.0)
}

/// Audio that starts after the video (#153): the decoder hands out silence from the time asked
/// to the first sound, so the beep plays at 0.5 s, with the flash, whatever the seek.
#[test]
fn audio_that_starts_after_the_video_keeps_its_time() {
    let Some(dir) = fixtures() else { return };
    let path = dir.join("flash-beep-late.mp4");
    let mut video = VideoDecoder::open(&path, VideoOptions::default()).unwrap();
    let luma = |frame: Option<tandemcut_media::VideoFrame>| frame.unwrap().planes[0].data[0];
    assert!(
        luma(video.seek(0.45).unwrap()) < 40,
        "dark before the flash"
    );
    assert!(luma(video.seek(0.5).unwrap()) > 200, "the flash at 0.5 s");

    // One AAC frame: how far the beep may be from 0.5 s.
    let frame = 1024.0 / 48_000.0;
    let mut audio = AudioDecoder::open(&path, 48_000).unwrap();
    for from in [0.0, 0.2, 0.49] {
        audio.seek(from).unwrap();
        let (start, samples) = decode_all(&mut audio);
        assert_eq!(start, from);
        let beep = from + onset(&samples).unwrap();
        assert!(
            (beep - 0.5).abs() < frame,
            "from {from}: the beep at {beep} s"
        );
        // Silence up to the sound (AAC rings a little just before the beep), and the file's
        // length in all.
        let quiet = ((0.47 - from) * 48_000.0) as usize * 2;
        assert!(samples[..quiet].iter().all(|s| *s == 0.0), "from {from}");
        let end = from + samples.len() as f64 / 2.0 / 48_000.0;
        assert!((end - 2.0).abs() < frame, "from {from}: ends at {end} s");
    }
    // A seek into the sound starts there, as before.
    audio.seek(0.55).unwrap();
    let block = audio.next_block().unwrap().unwrap();
    assert_eq!(block.start, 0.55);
    assert!(
        block.samples.iter().any(|s| s.abs() > 0.25),
        "still beeping"
    );
}
