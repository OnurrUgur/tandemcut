//! JPEG pictures (#99) decode at any time of their clip, baseline and progressive alike, and come
//! out turned as their EXIF orientation says. The fixtures in `tests/fixtures/` are committed,
//! made with Pillow: a 96×64 picture with a little noise with a red, green, blue and white quarter (top left, top
//! right, bottom left, bottom right), saved as a baseline and a progressive JPEG, and turned a
//! quarter counterclockwise and saved with EXIF orientation 6 ("turn 90° clockwise") as
//! `exif-6.jpg`. Each is over 2 KB, more than FFmpeg reads to recognise a file: a smaller JPEG
//! seeks without the fix.

use std::path::{Path, PathBuf};

use tandemcut_media::{PixelFormat, VideoDecoder, VideoFrame, VideoOptions, probe};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn rgba() -> VideoOptions {
    VideoOptions {
        format: PixelFormat::Rgba,
        ..VideoOptions::default()
    }
}

/// The colour of a pixel, by name: R, G, B or W (? for anything else). An NV12 frame is turned
/// into RGB first (BT.601, limited range), so its chroma plane is checked along with its luma.
fn colour(frame: &VideoFrame, x: u32, y: u32) -> char {
    let (x, y) = (x as usize, y as usize);
    let [r, g, b] = match frame.format {
        PixelFormat::Rgba => {
            let plane = &frame.planes[0];
            let at = y * plane.stride + x * 4;
            [plane.data[at], plane.data[at + 1], plane.data[at + 2]]
        }
        PixelFormat::Nv12 => {
            let (luma, chroma) = (&frame.planes[0], &frame.planes[1]);
            let l = f32::from(luma.data[y * luma.stride + x]) - 16.0;
            let at = (y / 2) * chroma.stride + (x / 2) * 2;
            let u = f32::from(chroma.data[at]) - 128.0;
            let v = f32::from(chroma.data[at + 1]) - 128.0;
            let to_byte = |c: f32| c.round().clamp(0.0, 255.0) as u8;
            [
                to_byte(1.164 * l + 1.596 * v),
                to_byte(1.164 * l - 0.392 * u - 0.813 * v),
                to_byte(1.164 * l + 2.017 * u),
            ]
        }
    };
    match [r, g, b] {
        [r, g, b] if r > 150 && g < 100 && b < 100 => 'R',
        [r, g, b] if g > 150 && r < 100 && b < 100 => 'G',
        [r, g, b] if b > 150 && r < 100 && g < 100 => 'B',
        [r, g, b] if r > 200 && g > 200 && b > 200 => 'W',
        _ => '?',
    }
}

/// The colours near the top left, top right, bottom left and bottom right corners.
fn corners(frame: &VideoFrame) -> String {
    let (w, h) = (frame.width - 3, frame.height - 3);
    [(2, 2), (w, 2), (2, h), (w, h)]
        .iter()
        .map(|&(x, y)| colour(frame, x, y))
        .collect()
}

/// The upright picture of the fixtures.
const UPRIGHT: &str = "RGBW";

#[test]
fn a_jpeg_shows_at_any_time_baseline_or_progressive() {
    for name in ["baseline.jpg", "progressive.jpg"] {
        let path = fixture(name);
        for at in [0.0, 0.5, 3.0] {
            // A fresh decoder: before #99, a JPEG's demuxer refused the first seek.
            let mut decoder = VideoDecoder::open(&path, rgba()).unwrap();
            let frame = decoder.seek(at).unwrap().unwrap();
            assert_eq!((frame.width, frame.height), (96, 64), "{name} at {at}");
            assert_eq!(corners(&frame), UPRIGHT, "{name} at {at}");
            let mut decoder = VideoDecoder::open(&path, rgba()).unwrap();
            let frame = decoder.frames(at, f64::INFINITY).next().unwrap().unwrap();
            assert_eq!(corners(&frame), UPRIGHT, "{name}, frames from {at}");
        }
        // Seeks after reads, back and forth.
        let mut decoder = VideoDecoder::open(&path, rgba()).unwrap();
        for at in [2.0, 0.0, 4.0, 1.0] {
            let frame = decoder.seek(at).unwrap().unwrap();
            assert_eq!(
                corners(&frame),
                UPRIGHT,
                "{name}, seek to {at} after others"
            );
        }
        let info = probe(&path).unwrap();
        assert_eq!(
            (info.width, info.height, info.rotation),
            (Some(96), Some(64), 0)
        );
    }
}

/// `exif-6.jpg` with its EXIF orientation set to `value`.
fn with_orientation(value: u8) -> PathBuf {
    let mut bytes = std::fs::read(fixture("exif-6.jpg")).unwrap();
    // The orientation entry: tag 0x0112, type SHORT, one value, in Pillow's big-endian TIFF.
    let entry = [0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x06];
    let at = bytes
        .windows(entry.len())
        .position(|w| w == entry)
        .expect("the orientation entry of exif-6.jpg");
    bytes[at + 9] = value;
    let dir = std::env::temp_dir().join(format!("tandemcut-jpeg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("orientation-{value}.jpg"));
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn a_jpeg_is_turned_as_its_exif_orientation_says() {
    // What Pillow's `ImageOps.exif_transpose` makes of each: size, then the corners.
    let expected = [
        (1, (64, 96), "GWRB"),
        (2, (64, 96), "WGBR"),
        (3, (64, 96), "BRWG"),
        (4, (64, 96), "RBGW"),
        (5, (96, 64), "GRWB"),
        (6, (96, 64), UPRIGHT),
        (7, (96, 64), "BWRG"),
        (8, (96, 64), "WBGR"),
    ];
    for (value, size, shown) in expected {
        let path = with_orientation(value);
        let mut decoder = VideoDecoder::open(&path, rgba()).unwrap();
        assert_eq!(decoder.size(), size, "orientation {value}");
        let frame = decoder.seek(1.0).unwrap().unwrap();
        assert_eq!((frame.width, frame.height), size, "orientation {value}");
        assert_eq!(corners(&frame), shown, "orientation {value}");
        let nv12 = VideoDecoder::open(
            &path,
            VideoOptions {
                format: PixelFormat::Nv12,
                ..VideoOptions::default()
            },
        )
        .unwrap()
        .seek(0.0)
        .unwrap()
        .unwrap();
        assert_eq!((nv12.width, nv12.height), size, "orientation {value}, NV12");
        assert_eq!(corners(&nv12), shown, "orientation {value}, NV12");
        let info = probe(&path).unwrap();
        assert_eq!((info.width, info.height), (Some(size.0), Some(size.1)));
        std::fs::remove_file(&path).unwrap();
    }
    let info = probe(&fixture("exif-6.jpg")).unwrap();
    assert_eq!(info.rotation, 270, "turned a quarter clockwise");
}
