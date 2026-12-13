//! Golden-image tests (#16): our libass images blended onto an NV12 frame must match the frame
//! FFmpeg's own `ass` filter draws from the same script and font, within a small tolerance.
//! FFmpeg is the reference because it is an independent blender over the same libass, so the
//! goldens are drawn fresh on each machine and no picture is committed.
//!
//! Colors are kept to greys: FFmpeg's `ass` filter turns colors into YUV with BT.601 in some
//! releases and BT.709 in others, where we always use BT.709 (unit tests in `lib.rs` pin that).
//!
//! Needs the `ffmpeg` command (built with libass, as Homebrew's and Debian's are) and one of the
//! fonts in `FONTS`.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use tandemcut_ass::{Fonts, Library, Nv12, Renderer, Track, blend_nv12};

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

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("tandemcut-ass-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("fonts")).unwrap();
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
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

/// A planar 4:2:0 frame, as FFmpeg writes `yuv420p`: luma, then U, then V.
#[derive(Clone)]
struct Planes {
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

/// One frame from FFmpeg: a dark blue-grey background tagged BT.709 limited range, with the
/// `ass` filter on it when `ass` is given.
fn ffmpeg_frame(scratch: &Scratch, ass: Option<&str>) -> Planes {
    let mut filter = format!(
        "color=c=0x334455:s={W}x{H}:d=1,format=yuv420p,\
         setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709"
    );
    if let Some(ass) = ass {
        let file = scratch.0.join("subs.ass");
        std::fs::write(&file, ass).unwrap();
        filter.push_str(&format!(
            ",ass=filename={}:fontsdir={}",
            file.display(),
            scratch.0.join("fonts").display()
        ));
    }
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-f", "lavfi", "-i", &filter])
        .args([
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "yuv420p",
            "-",
        ])
        .output()
        .expect("the ffmpeg command is needed for these tests");
    assert!(
        output.status.success(),
        "ffmpeg failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let raw = output.stdout;
    let (luma, chroma) = (W * H, (W / 2) * (H / 2));
    assert_eq!(raw.len(), luma + 2 * chroma);
    Planes {
        y: raw[..luma].to_vec(),
        u: raw[luma..luma + chroma].to_vec(),
        v: raw[luma + chroma..].to_vec(),
    }
}

/// `images` drawn on `background` through our NV12 blender, turned back into planes.
fn ours(background: &Planes, track: &mut Track<'_>, renderer: &mut Renderer<'_>) -> Planes {
    let mut luma = background.y.clone();
    let mut chroma: Vec<u8> = background
        .u
        .iter()
        .zip(&background.v)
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
    blend_nv12(renderer.render(track, 0), &mut frame);
    Planes {
        y: luma,
        u: chroma.iter().step_by(2).copied().collect(),
        v: chroma.iter().skip(1).step_by(2).copied().collect(),
    }
}

/// Draws `ass` both ways and checks they agree: no sample more than 3 apart, and no more than
/// 0.5 % of samples more than 1 apart (the two blenders round alpha differently). Returns our
/// frame and the background.
fn compare(name: &str, ass: &str) -> (Planes, Planes) {
    let scratch = Scratch::new(name);
    let (font, _) = font();
    std::fs::copy(
        &font,
        scratch.0.join("fonts").join(font.file_name().unwrap()),
    )
    .unwrap();
    let background = ffmpeg_frame(&scratch, None);
    let golden = ffmpeg_frame(&scratch, Some(ass));

    let mut library = Library::new().unwrap();
    library
        .add_font("test", &std::fs::read(&font).unwrap())
        .unwrap();
    let mut renderer = Renderer::new(
        &library,
        W as u32,
        H as u32,
        &Fonts {
            system: true,
            ..Fonts::default()
        },
    )
    .unwrap();
    let mut track = Track::from_ass(&library, ass).unwrap();
    let drawn = ours(&background, &mut track, &mut renderer);

    let mut inked = 0;
    for (plane, a, b) in [
        ("Y", &drawn.y, &golden.y),
        ("U", &drawn.u, &golden.u),
        ("V", &drawn.v, &golden.v),
    ] {
        let diffs: Vec<u8> = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).collect();
        let worst = diffs.iter().copied().max().unwrap();
        let off = diffs.iter().filter(|d| **d > 1).count();
        assert!(
            worst <= 3 && off * 200 <= diffs.len(),
            "{name}: {plane} plane differs from FFmpeg's by up to {worst}, {off} of {} samples by more than 1",
            diffs.len()
        );
        if plane == "Y" {
            inked = a
                .iter()
                .zip(&background.y)
                .filter(|(a, b)| a.abs_diff(**b) > 8)
                .count();
        }
    }
    // A blank frame would match FFmpeg's blank frame too.
    assert!(inked > 200, "{name}: hardly any ink ({inked} pixels)");
    (drawn, background)
}

/// Rows with ink, as runs of `(first, last)`.
fn inked_rows(frame: &Planes, background: &Planes) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for row in 0..H {
        let range = row * W..(row + 1) * W;
        let ink = frame.y[range.clone()]
            .iter()
            .zip(&background.y[range])
            .any(|(a, b)| a.abs_diff(*b) > 8);
        if ink {
            match runs.last_mut() {
                Some((_, last)) if *last + 1 == row => *last = row,
                _ => runs.push((row, row)),
            }
        }
    }
    runs
}

#[test]
fn a_caption_matches_ffmpeg() {
    let (_, family) = font();
    compare(
        "normal",
        &script(family, 28, "&H00FFFFFF", 2, "Here's how I cut videos"),
    );
}

#[test]
fn a_half_transparent_caption_matches_ffmpeg() {
    // `&H80…`: transparency 0x80, so the background shows through about half.
    let (_, family) = font();
    compare(
        "transparent",
        &script(family, 32, "&H80FFFFFF", 0, "Half there"),
    );
}

#[test]
fn a_two_line_caption_matches_ffmpeg_and_has_two_lines() {
    let (_, family) = font();
    let (drawn, background) = compare(
        "two-lines",
        &script(family, 24, "&H00FFFFFF", 0, "First line\\Nand the second"),
    );
    assert_eq!(inked_rows(&drawn, &background).len(), 2);
}

#[test]
fn turkish_letters_match_ffmpeg() {
    let (_, family) = font();
    compare(
        "turkish",
        &script(family, 26, "&H00FFFFFF", 1, "ğüşİı ĞÜŞÇÖ çiğ köfte"),
    );
}

#[test]
fn a_missing_font_falls_back_to_the_fallback_file() {
    let (font, family) = font();
    let draw = |name: &str| {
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
            Track::from_ass(&library, &script(name, 28, "&H00FFFFFF", 2, "Merhaba")).unwrap();
        let background = Planes {
            y: vec![16; W * H],
            u: vec![128; W * H / 4],
            v: vec![128; W * H / 4],
        };
        ours(&background, &mut track, &mut renderer)
    };
    let fell_back = draw("No Such Font Family");
    assert!(fell_back.y.iter().filter(|y| **y > 100).count() > 100);
    // With no system fonts, the family is found only as the fallback file: the same picture.
    assert!(fell_back.y == draw(family).y);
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

/// A subtitle track written by `tandemcut_core::caption::to_ass`, with a grey word highlight and a
/// line break from `max_chars`, drawn at the moment its second word is spoken.
#[test]
fn a_track_written_by_core_matches_ffmpeg() {
    let (_, family) = font();
    let project: Value = json!({
        "tandemcut": "0.1",
        "rev": 1,
        "settings": {"width": W, "height": H, "fps": 30, "sample_rate": 48000},
        "assets": [{"id": "a_font", "kind": "font", "path": "fonts/Test.ttf"}],
        "tracks": [{
            "id": "t_subs",
            "kind": "subtitle",
            "language": "tr",
            "style": {"font": "a_font", "size": 22, "color": "#FFFFFF", "highlight": "#7F7F7F",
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
    // Render the moment "ve" is spoken: shift the script so that moment is at 0.
    let shifted = ass.replace(
        "Dialogue: 0,0:00:00.50,0:00:01.00,",
        "Dialogue: 0,0:00:00.00,0:00:01.00,",
    );
    let only: String = shifted
        .lines()
        .filter(|l| {
            !l.starts_with("Dialogue:") || l.starts_with("Dialogue: 0,0:00:00.00,0:00:01.00,")
        })
        .map(|l| format!("{l}\n"))
        .collect();
    assert_eq!(only.matches("Dialogue:").count(), 1, "{ass}");
    let (drawn, background) = compare("core", &only);
    // Two lines of 22 px: their accents and descenders may touch, so measure the height.
    let rows = inked_rows(&drawn, &background);
    let height = rows.last().unwrap().1 - rows.first().unwrap().0 + 1;
    assert!(height > 40, "ink is {height} rows high: {only}");
}
