//! Golden-image tests (#16) that run everywhere. Each draws a script with libass and blends it
//! onto an NV12 frame twice: with `blend_nv12`, and with the straightforward reference blender
//! below, in floating point. The two must agree within 1 on every sample. On top of that, each
//! case checks what the picture must show: where the ink is, how many lines, how strong.
//!
//! Fonts come from the operating system, so the expected picture is drawn fresh on each machine
//! and none is committed. `tests/ffmpeg.rs` also compares with FFmpeg where its FFmpeg can.

use std::path::{Path, PathBuf};

use serde_json::json;
use tandemcut_ass::{Fonts, Image, Library, Nv12, Renderer, Track, blend_nv12};

const W: usize = 320;
const H: usize = 180;

/// Fonts with Turkish letters that come with the operating system, and their family names.
const FONTS: &[(&str, &str)] = &[
    (
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "DejaVu Sans",
    ),
    ("/System/Library/Fonts/Supplemental/Arial.ttf", "Arial"),
];

fn font() -> (PathBuf, &'static str) {
    FONTS
        .iter()
        .find(|(path, _)| Path::new(path).exists())
        .map(|(path, family)| (PathBuf::from(path), *family))
        .unwrap_or_else(|| panic!("none of the test fonts is installed: {FONTS:?}"))
}

/// A one-event script: `text` from 0 to 5 s in `family` at `size`, centred at (160, 140).
fn script(family: &str, size: u32, colour: &str, outline: u32, text: &str) -> String {
    format!(
        "[Script Info]\nScriptType: v4.00+\nPlayResX: {W}\nPlayResY: {H}\nWrapStyle: 2\n\
         ScaledBorderAndShadow: yes\n\n[V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, \
         BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, \
         BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: Default,{family},{size},{colour},{colour},&H00000000,&H00000000,0,0,0,0,100,100,\
         0,0,1,{outline},0,5,0,0,0,1\n\n[Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
         Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{{\\an5\\pos(160,140)}}{text}\n"
    )
}

/// A planar 4:2:0 frame: luma, then U, then V, each packed.
#[derive(Clone, PartialEq)]
struct Planes {
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

/// The background: a dark blue-grey, so luma and both chroma planes all move under ink.
fn background() -> Planes {
    Planes {
        y: vec![60; W * H],
        u: vec![140; W * H / 4],
        v: vec![110; W * H / 4],
    }
}

/// An owned copy of an image, so the reference blender can read it after libass moves on.
struct Owned {
    x: i64,
    y: i64,
    width: usize,
    height: usize,
    stride: usize,
    bitmap: Vec<u8>,
    rgba: [f64; 4],
}

impl Owned {
    fn of(image: &Image<'_>) -> Owned {
        let c = image.color;
        Owned {
            x: i64::from(image.x),
            y: i64::from(image.y),
            width: image.width,
            height: image.height,
            stride: image.stride,
            bitmap: image.bitmap.to_vec(),
            rgba: [c.r, c.g, c.b, c.a].map(f64::from),
        }
    }

    fn view(&self) -> Image<'_> {
        Image {
            x: self.x as i32,
            y: self.y as i32,
            width: self.width,
            height: self.height,
            stride: self.stride,
            bitmap: &self.bitmap,
            color: tandemcut_ass::Rgba {
                r: self.rgba[0] as u8,
                g: self.rgba[1] as u8,
                b: self.rgba[2] as u8,
                a: self.rgba[3] as u8,
            },
        }
    }

    /// Alpha (0 to 1) at frame pixel `(x, y)`.
    fn alpha(&self, x: usize, y: usize) -> f64 {
        let (dx, dy) = (x as i64 - self.x, y as i64 - self.y);
        if dx < 0 || dy < 0 || dx as usize >= self.width || dy as usize >= self.height {
            return 0.0;
        }
        let coverage = f64::from(self.bitmap[dy as usize * self.stride + dx as usize]);
        coverage / 255.0 * self.rgba[3] / 255.0
    }
}

/// BT.709 limited range, written out from the standard rather than shared with the crate.
fn yuv(rgba: [f64; 4]) -> [f64; 3] {
    let [r, g, b] = [rgba[0] / 255.0, rgba[1] / 255.0, rgba[2] / 255.0];
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    [
        16.0 + 219.0 * y,
        128.0 + 224.0 * (b - y) / 1.8556,
        128.0 + 224.0 * (r - y) / 1.5748,
    ]
}

/// The reference: each image over the frame in order, in floating point. A chroma sample takes
/// the mean alpha of its 2 × 2 pixels.
fn reference(images: &[Owned], under: &Planes) -> Planes {
    let mut y: Vec<f64> = under.y.iter().map(|v| f64::from(*v)).collect();
    let mut u: Vec<f64> = under.u.iter().map(|v| f64::from(*v)).collect();
    let mut v: Vec<f64> = under.v.iter().map(|v| f64::from(*v)).collect();
    for image in images {
        let ink = yuv(image.rgba);
        for py in 0..H {
            for px in 0..W {
                let a = image.alpha(px, py);
                y[py * W + px] = y[py * W + px] * (1.0 - a) + ink[0] * a;
            }
        }
        for cy in 0..H / 2 {
            for cx in 0..W / 2 {
                let a = (image.alpha(2 * cx, 2 * cy)
                    + image.alpha(2 * cx + 1, 2 * cy)
                    + image.alpha(2 * cx, 2 * cy + 1)
                    + image.alpha(2 * cx + 1, 2 * cy + 1))
                    / 4.0;
                let i = cy * (W / 2) + cx;
                u[i] = u[i] * (1.0 - a) + ink[1] * a;
                v[i] = v[i] * (1.0 - a) + ink[2] * a;
            }
        }
    }
    let bytes = |p: Vec<f64>| p.into_iter().map(|x| x.round() as u8).collect();
    Planes {
        y: bytes(y),
        u: bytes(u),
        v: bytes(v),
    }
}

/// `images` through `blend_nv12` onto `under`, back as planes.
fn blended(images: &[Owned], under: &Planes) -> Planes {
    let mut luma = under.y.clone();
    let mut chroma: Vec<u8> = under
        .u
        .iter()
        .zip(&under.v)
        .flat_map(|(u, v)| [*u, *v])
        .collect();
    let mut frame = Nv12 {
        width: W,
        height: H,
        luma: &mut luma,
        luma_stride: W,
        chroma: &mut chroma,
        chroma_stride: W,
    };
    blend_nv12(images.iter().map(Owned::view), &mut frame);
    Planes {
        y: luma,
        u: chroma.iter().step_by(2).copied().collect(),
        v: chroma.iter().skip(1).step_by(2).copied().collect(),
    }
}

/// The images that show `ass` at `ms`, with `fonts`; the test font is also added to the library.
fn images(ass: &str, ms: i64, fonts: &Fonts<'_>, add_font: bool) -> Vec<Owned> {
    let (font, _) = font();
    let mut library = Library::new().unwrap();
    if add_font {
        library
            .add_font("test", &std::fs::read(&font).unwrap())
            .unwrap();
    }
    let mut renderer = Renderer::new(&library, W as u32, H as u32, fonts).unwrap();
    let mut track = Track::from_ass(&library, ass).unwrap();
    renderer
        .render(&mut track, ms)
        .map(|i| Owned::of(&i))
        .collect()
}

/// Draws `ass` at 0 ms with the test font (and system fonts), checks `blend_nv12` against the
/// reference, and returns the frame.
fn draw(name: &str, ass: &str) -> Planes {
    let found = images(
        ass,
        0,
        &Fonts {
            system: true,
            ..Fonts::default()
        },
        true,
    );
    let under = background();
    let ours = blended(&found, &under);
    let expected = reference(&found, &under);
    for (plane, a, b) in [
        ("Y", &ours.y, &expected.y),
        ("U", &ours.u, &expected.u),
        ("V", &ours.v, &expected.v),
    ] {
        let worst = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(
            worst <= 1,
            "{name}: {plane} plane differs from the reference by up to {worst}"
        );
    }
    ours
}

/// Pixels whose luma moved more than 8 from the background.
fn ink(frame: &Planes) -> Vec<(usize, usize)> {
    let under = background();
    (0..H)
        .flat_map(|y| (0..W).map(move |x| (x, y)))
        .filter(|(x, y)| frame.y[y * W + x].abs_diff(under.y[y * W + x]) > 8)
        .collect()
}

/// Rows with ink, as runs of `(first, last)`.
fn inked_rows(frame: &Planes) -> Vec<(usize, usize)> {
    let mut rows: Vec<usize> = ink(frame).into_iter().map(|(_, y)| y).collect();
    rows.sort_unstable();
    rows.dedup();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for row in rows {
        match runs.last_mut() {
            Some((_, last)) if *last + 1 == row => *last = row,
            _ => runs.push((row, row)),
        }
    }
    runs
}

/// Centre of the ink's bounding box.
fn centre(frame: &Planes) -> (f64, f64) {
    let ink = ink(frame);
    let (xs, ys): (Vec<usize>, Vec<usize>) = ink.into_iter().unzip();
    let mid = |v: &[usize]| (*v.iter().min().unwrap() + *v.iter().max().unwrap()) as f64 / 2.0;
    (mid(&xs), mid(&ys))
}

#[test]
fn a_caption_lands_where_the_script_puts_it() {
    let (_, family) = font();
    let frame = draw(
        "normal",
        &script(family, 28, "&H00FFFFFF", 2, "Here's how I cut videos"),
    );
    assert!(ink(&frame).len() > 300);
    let (x, y) = centre(&frame);
    assert!(
        (x - 160.0).abs() <= 3.0 && (y - 140.0).abs() <= 4.0,
        "centre ({x}, {y})"
    );
    // White at full coverage: the brightest luma is white's 235.
    assert_eq!(frame.y.iter().max(), Some(&235));
}

#[test]
fn a_half_transparent_caption_lets_the_background_show_through() {
    // `&H80…`: transparency 0x80, so opacity 0x7F.
    let (_, family) = font();
    let frame = draw(
        "transparent",
        &script(family, 32, "&H80FFFFFF", 0, "Half there"),
    );
    // Over luma 60, white at 127/255 gives about 147.
    let brightest = *frame.y.iter().max().unwrap();
    assert!(
        (145..=149).contains(&brightest),
        "brightest luma {brightest}"
    );
}

#[test]
fn a_two_line_caption_has_two_lines() {
    let (_, family) = font();
    let frame = draw(
        "two-lines",
        &script(family, 24, "&H00FFFFFF", 0, "First line\\Nand the second"),
    );
    assert_eq!(inked_rows(&frame).len(), 2);
}

#[test]
fn turkish_letters_are_drawn_with_their_own_glyphs() {
    // Each letter alone, with only the test font: no system font can stand in for it.
    let (font, family) = font();
    let alone = |letter: &str| -> Planes {
        let found = images(
            &script(family, 40, "&H00FFFFFF", 0, letter),
            0,
            &Fonts {
                fallback_file: Some(&font),
                ..Fonts::default()
            },
            false,
        );
        blended(&found, &background())
    };
    // A private-use character no font has: what a missing glyph looks like (perhaps nothing).
    let missing = alone("\u{10FFFD}").y;
    for (turkish, latin) in [
        ("ğ", "g"),
        ("ü", "u"),
        ("ş", "s"),
        ("İ", "I"),
        ("ı", "i"),
        ("Ç", "C"),
    ] {
        let drawn = alone(turkish);
        assert!(ink(&drawn).len() > 20, "{turkish} drew nothing");
        let drawn = drawn.y;
        assert!(drawn != alone(latin).y, "{turkish} looks like {latin}");
        assert!(drawn != missing, "{turkish} has no glyph");
    }
    // And a whole line goes through `draw`'s check.
    draw(
        "turkish",
        &script(family, 26, "&H00FFFFFF", 1, "ğüşİı ĞÜŞÇÖ çiğ köfte"),
    );
}

#[test]
fn a_missing_font_falls_back_to_the_fallback_file() {
    let (font, family) = font();
    let frame = |name: &str| {
        let found = images(
            &script(name, 28, "&H00FFFFFF", 2, "Merhaba"),
            0,
            &Fonts {
                fallback_file: Some(&font),
                ..Fonts::default()
            },
            false,
        );
        blended(&found, &background())
    };
    let fell_back = frame("No Such Font Family");
    assert!(ink(&fell_back).len() > 100);
    // With no system fonts, the family is found only as the fallback file: the same picture.
    assert!(fell_back == frame(family));
}

#[test]
fn a_missing_font_with_nothing_to_fall_back_on_draws_nothing_and_does_not_crash() {
    let library = Library::new().unwrap();
    let mut renderer = Renderer::new(&library, W as u32, H as u32, &Fonts::default()).unwrap();
    let mut track = Track::from_ass(
        &library,
        &script("No Such Font", 28, "&H00FFFFFF", 2, "Merhaba"),
    )
    .unwrap();
    assert_eq!(track.events(), 1);
    assert_eq!(renderer.render(&mut track, 1000).count(), 0);
}

#[test]
fn nothing_is_drawn_outside_an_event_and_an_unchanged_frame_says_so() {
    let (font, family) = font();
    let library = Library::new().unwrap();
    let mut renderer = Renderer::new(
        &library,
        W as u32,
        H as u32,
        &Fonts {
            fallback_file: Some(&font),
            ..Fonts::default()
        },
    )
    .unwrap();
    let mut track =
        Track::from_ass(&library, &script(family, 28, "&H00FFFFFF", 0, "Merhaba")).unwrap();
    assert!(renderer.render(&mut track, 1000).count() > 0);
    let again = renderer.render(&mut track, 1040);
    assert!(!again.changed());
    assert_eq!(renderer.render(&mut track, 6000).count(), 0);
}

/// A subtitle track written by `tandemcut_core::caption::to_ass`, with a yellow word highlight
/// and a line break from `max_chars`, at the moment its second word is spoken.
#[test]
fn a_track_written_by_core_shows_two_lines_and_the_spoken_word_in_its_colour() {
    let (_, family) = font();
    let project = json!({
        "tandemcut": "0.1",
        "rev": 1,
        "settings": {"width": W, "height": H, "fps": 30, "sample_rate": 48000},
        "assets": [{"id": "a_font", "kind": "font", "path": "fonts/Test.ttf"}],
        "tracks": [{
            "id": "t_subs",
            "kind": "subtitle",
            "language": "tr",
            "style": {"font": "a_font", "size": 22, "color": "#FFFFFF", "highlight": "#FFD400",
                      "outline": 2, "y": 0.75, "max_chars": 16},
            "captions": [{
                "id": "s_1", "start": 0, "end": 3, "text": "Işık ve gölge, çiğ köfte",
                "words": [
                    {"text": "Işık", "start": 0, "end": 0.5},
                    {"text": "ve", "start": 0.5, "end": 1},
                    {"text": "gölge,", "start": 1, "end": 1.5},
                    {"text": "çiğ", "start": 1.5, "end": 2},
                    {"text": "köfte", "start": 2, "end": 3}
                ]
            }]
        }]
    });
    let project = tandemcut_core::parse(&project.to_string()).unwrap();
    let track = project.tracks.iter().find(|t| t.id == "t_subs").unwrap();
    let ass = tandemcut_core::caption::to_ass(&project, track, &|_| family.to_owned());
    assert!(ass.contains("PlayResX: 320\nPlayResY: 180\n"), "{ass}");

    let (font, _) = font();
    let mut library = Library::new().unwrap();
    library
        .add_font("test", &std::fs::read(&font).unwrap())
        .unwrap();
    let mut renderer = Renderer::new(&library, W as u32, H as u32, &Fonts::default()).unwrap();
    let mut track = Track::from_ass(&library, &ass).unwrap();
    // 0.75 s: "ve" is spoken.
    let found: Vec<Owned> = renderer
        .render(&mut track, 750)
        .map(|i| Owned::of(&i))
        .collect();
    let under = background();
    let frame = blended(&found, &under);
    let expected = reference(&found, &under);
    for (a, b) in [
        (&frame.y, &expected.y),
        (&frame.u, &expected.u),
        (&frame.v, &expected.v),
    ] {
        assert!(a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 1));
    }
    // Two lines of 22 px around y = 135; accents and descenders may touch, so measure.
    let rows = inked_rows(&frame);
    let (top, bottom) = (rows.first().unwrap().0, rows.last().unwrap().1);
    assert!(bottom - top > 40, "ink rows {top}..{bottom}");
    assert!(top < 135 && bottom > 135);
    // #FFD400 in BT.709 has U 31: the highlighted word pulls some chroma far down.
    assert!(frame.u.iter().any(|u| *u < 50), "no yellow in the frame");
    // Later, "gölge," is spoken: still yellow somewhere, in another place.
    let later: Vec<Owned> = renderer
        .render(&mut track, 1250)
        .map(|i| Owned::of(&i))
        .collect();
    let then = blended(&later, &under);
    let yellow = |p: &Planes| -> Vec<usize> { (0..p.u.len()).filter(|i| p.u[*i] < 50).collect() };
    assert!(!yellow(&then).is_empty() && yellow(&then) != yellow(&frame));
}
