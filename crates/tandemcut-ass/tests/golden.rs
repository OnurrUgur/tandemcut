//! Golden frames (#16). FFmpeg's own `ass` filter drew each case once, on Linux, from the
//! committed font; the frames are in `tests/goldens/`. Every machine draws the same script with
//! our bindings and `blend_nv12`, with system fonts off, and must match within a small tolerance.
//! FFmpeg is an independent blender over libass, so this checks our blending and our use of
//! libass, not just that the output stayed the same.
//!
//! A golden holds only the rows with ink; every other row must be the plain background.
//!
//! To check the goldens against FFmpeg, or make them again after a deliberate change, you need an
//! FFmpeg with the `ass` filter (Debian's and Ubuntu's have it, Homebrew's does not):
//! `cargo test -p tandemcut-ass --test golden -- --ignored` compares,
//! `TANDEMCUT_BLESS_GOLDENS=1 cargo test -p tandemcut-ass --test golden -- --ignored` rewrites.
//!
//! Colors are kept to greys: FFmpeg's `ass` filter turns colors into YUV with BT.601 in some
//! releases and BT.709 in others, where we always use BT.709 (unit tests in `lib.rs` pin that).
//! So the `bold-highlight` preset's yellow is drawn here in grey.
//!
//! The caption style presets (#31) are drawn on a portrait frame, a third of a 1080×1920 Short,
//! since they are sized for one; the other cases on a small landscape frame.
//!
//! The text layer cases (#27) are scripts `tandemcut_core::text::to_ass` writes for one text
//! clip, timed in seconds. Most are drawn at 0 s; the fade case midway through its fade in, so
//! FFmpeg's frames run at 100 a second and each case says which centisecond it shows.

use std::path::PathBuf;
use std::process::Command;

use serde_json::json;
use tandemcut_ass::{Fonts, Library, Nv12, Renderer, Track, blend_nv12};

const W: usize = 320;
const H: usize = 180;

/// A frame's width and height.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Size {
    w: usize,
    h: usize,
}

/// The landscape frame of the plain cases.
const SMALL: Size = Size { w: W, h: H };

/// The portrait frame of the preset cases: a third of 1080×1920, so their text is large enough
/// to compare.
const PORTRAIT: Size = Size { w: 360, h: 640 };

/// The grey the presets' highlight is drawn in, in place of its yellow.
const GREY: &str = "#7F7F7F";

/// The committed font and its family name. DejaVu Sans: Bitstream Vera license, see
/// `THIRD_PARTY/dejavu`.
const FAMILY: &str = "DejaVu Sans";

fn dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join(name)
}

/// The background FFmpeg draws for `color=c=0x334455` tagged BT.709 limited range.
const BACKGROUND: [u8; 3] = [72, 138, 119];

/// A one-event script: `text` from 0 to 5 s at `size`, centred at (160, 140).
fn script(size: u32, colour: &str, outline: u32, text: &str) -> String {
    format!(
        "[Script Info]\nScriptType: v4.00+\nPlayResX: {W}\nPlayResY: {H}\nWrapStyle: 2\n\
         ScaledBorderAndShadow: yes\n\n[V4+ Styles]\n\
         Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, \
         BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, \
         BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: Default,{FAMILY},{size},{colour},{colour},&H00000000,&H00000000,0,0,0,0,100,100,\
         0,0,1,{outline},0,5,0,0,0,1\n\n[Events]\n\
         Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
         Dialogue: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,{{\\an5\\pos(160,140)}}{text}\n"
    )
}

/// A subtitle track written by `tandemcut_core::caption::to_ass`, with a grey word highlight and
/// a line break from `max_chars`, cut down to the one event where "ve" is spoken, moved to 0.
fn core_track() -> String {
    let project = json!({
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
    let ass = subtitle_ass(&project);
    one_event(&ass, "Dialogue: 0,0:00:00.50,0:00:01.00,")
}

/// The `.ass` file `tandemcut_core::caption::to_ass` writes for the track `t_subs` of `project`,
/// with the committed font's family for every font asset.
fn subtitle_ass(project: &serde_json::Value) -> String {
    let project = tandemcut_core::parse(&project.to_string()).unwrap();
    let track = project.tracks.iter().find(|t| t.id == "t_subs").unwrap();
    tandemcut_core::caption::to_ass(&project, track, &|_| FAMILY.to_owned())
}

/// `ass` cut down to its one event that starts with `event`, moved to 0.
fn one_event(ass: &str, event: &str) -> String {
    assert!(ass.contains(event), "{ass}");
    let only: String = ass
        .lines()
        .filter(|l| !l.starts_with("Dialogue:") || l.starts_with(event))
        .map(|l| {
            format!(
                "{}\n",
                l.replace(event, "Dialogue: 0,0:00:00.00,0:00:01.00,")
            )
        })
        .collect();
    assert_eq!(only.matches("Dialogue:").count(), 1, "{ass}");
    only
}

/// A project at the portrait size with one English subtitle track in preset `preset`, its
/// highlight (if any) grey, holding `caption`.
fn preset_project(preset: &str, caption: serde_json::Value) -> serde_json::Value {
    let settings =
        json!({"width": PORTRAIT.w, "height": PORTRAIT.h, "fps": 30, "sample_rate": 48000});
    let parsed: tandemcut_core::Settings = serde_json::from_value(settings.clone()).unwrap();
    let mut style = tandemcut_core::caption::preset(
        preset,
        &parsed,
        Some(&serde_json::from_value(json!({"font": "a_font"})).unwrap()),
    )
    .unwrap_or_else(|| panic!("no preset {preset}"));
    if style.highlight.is_some() {
        style.highlight = Some(GREY.to_owned());
    }
    json!({
        "tandemcut": "0.1",
        "rev": 1,
        "settings": settings,
        "assets": [{"id": "a_font", "kind": "font", "path": "fonts/Test.ttf"}],
        "tracks": [{
            "id": "t_subs",
            "kind": "subtitle",
            "language": "en",
            "style": style,
            "captions": [caption]
        }]
    })
}

/// "Keep only the best takes" with a time for each word.
fn timed_caption() -> serde_json::Value {
    json!({
        "id": "s_1", "start": 0, "end": 2, "text": "Keep only the best takes",
        "words": [
            {"text": "Keep", "start": 0, "end": 0.4},
            {"text": "only", "start": 0.4, "end": 0.8},
            {"text": "the", "start": 0.8, "end": 1.1},
            {"text": "best", "start": 1.1, "end": 1.5},
            {"text": "takes", "start": 1.5, "end": 2}
        ]
    })
}

/// The `bold-highlight` preset while "only" is spoken: a highlighted word in the middle of the
/// first line ("KEEP ONLY THE" / "BEST TAKES").
fn bold_highlight() -> String {
    let ass = subtitle_ass(&preset_project("bold-highlight", timed_caption()));
    one_event(&ass, "Dialogue: 0,0:00:00.40,0:00:00.80,")
}

/// The `bold-highlight` preset on a caption read from a `.srt` file, which has no word times.
fn srt_bold_highlight() -> String {
    let cues =
        tandemcut_core::srt::parse("1\n00:00:00,000 --> 00:00:02,000\nKeep only the best takes\n")
            .unwrap();
    let [cue] = cues.as_slice() else {
        panic!("{cues:?}")
    };
    let caption = json!({"id": "s_1", "start": cue.start, "end": cue.end, "text": cue.text});
    subtitle_ass(&preset_project("bold-highlight", caption))
}

/// A text track written by `tandemcut_core::text::to_ass` holding `clip`, on the small frame,
/// with the committed font's family for every font asset.
fn text_ass(clip: serde_json::Value) -> String {
    let project = json!({
        "tandemcut": "0.1",
        "rev": 1,
        "settings": {"width": W, "height": H, "fps": 30, "sample_rate": 48000},
        "assets": [{"id": "a_font", "kind": "font", "path": "fonts/Test.ttf"}],
        "tracks": [{"id": "t_text", "kind": "text", "clips": [clip]}]
    });
    let project = tandemcut_core::parse(&project.to_string()).unwrap();
    tandemcut_core::text::to_ass(&project, &project.tracks[0], &|_| FAMILY.to_owned(), &|t| t)
}

/// A text clip from 0 to 2 s in the committed font, with these fields added.
fn text_clip(text: &str, fields: serde_json::Value) -> serde_json::Value {
    let mut clip = json!({"id": "c_1", "start": 0, "duration": 2, "text": text,
                          "style": {"font": "a_font", "size": 24, "color": "#FFFFFF"}});
    for (key, value) in fields.as_object().unwrap() {
        clip[key] = value.clone();
    }
    clip
}

/// One golden: its file name, frame size and script.
struct Case {
    name: &'static str,
    size: Size,
    ass: String,
    /// The time drawn, in centiseconds: FFmpeg's frame of that number.
    at: usize,
    /// How many see-through layers lie on each other: FFmpeg rounds down at each one, so a text
    /// edge over a see-through box can be 2 below ours, and each layer allows its own 0.5 % of
    /// samples more than 1 apart.
    layers: usize,
}

/// The cases.
fn cases() -> Vec<Case> {
    let small = |name, ass| Case {
        name,
        size: SMALL,
        ass,
        at: 0,
        layers: 1,
    };
    let portrait = |name, ass| Case {
        name,
        size: PORTRAIT,
        ass,
        at: 0,
        layers: 1,
    };
    vec![
        small(
            "caption",
            script(28, "&H00FFFFFF", 2, "Here's how I cut videos"),
        ),
        // `&H80…`: transparency 0x80, so the background shows through about half.
        small(
            "half-transparent",
            script(32, "&H80FFFFFF", 0, "Half there"),
        ),
        small(
            "two-lines",
            script(24, "&H00FFFFFF", 0, "First line\\Nand the second"),
        ),
        small(
            "turkish",
            script(26, "&H00FFFFFF", 1, "ğüşİı ĞÜŞÇÖ çiğ köfte"),
        ),
        small("core-track", core_track()),
        portrait(
            "preset-clean",
            subtitle_ass(&preset_project(
                "clean",
                json!({"id": "s_1", "start": 0, "end": 2,
                       "text": "Here's how I cut videos in a minute"}),
            )),
        ),
        portrait("preset-bold-highlight", bold_highlight()),
        // The text over the see-through box: two layers.
        Case {
            layers: 2,
            ..portrait(
                "preset-boxed",
                subtitle_ass(&preset_project(
                    "boxed",
                    json!({"id": "s_1", "start": 0, "end": 2,
                           "text": "White text on a dark box below"}),
                )),
            )
        },
        portrait("preset-srt", srt_bold_highlight()),
        small(
            "text-position",
            text_ass(text_clip(
                "Top left",
                json!({"position": {"x": 0.25, "y": 0.2}}),
            )),
        ),
        small(
            "text-size",
            text_ass(text_clip(
                "Big",
                json!({"style": {"font": "a_font", "size": 64, "color": "#FFFFFF"}}),
            )),
        ),
        small(
            "text-outline",
            text_ass(text_clip(
                "Outlined",
                json!({"style": {"font": "a_font", "size": 32, "color": "#BFBFBF", "outline": 3}}),
            )),
        ),
        // 0.3 s of fade in from 0: at 0.15 s the text is half there.
        Case {
            at: 15,
            ..small(
                "text-fade-midway",
                text_ass(text_clip(
                    "Fading in",
                    json!({"animation": {"in": "fade", "out": "fade"}}),
                )),
            )
        },
        small(
            "text-two-lines",
            text_ass(text_clip(
                "3 tips for\nfaster edits",
                json!({"position": {"x": 0.5, "y": 0.4}}),
            )),
        ),
    ]
}

/// A planar 4:2:0 frame: luma, then U, then V, each packed.
#[derive(Clone, PartialEq, Debug)]
struct Planes {
    size: Size,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

fn background(size: Size) -> Planes {
    let n = size.w * size.h;
    Planes {
        size,
        y: vec![BACKGROUND[0]; n],
        u: vec![BACKGROUND[1]; n / 4],
        v: vec![BACKGROUND[2]; n / 4],
    }
}

/// `ass` drawn with our bindings onto the background, with only the committed font.
fn ours(ass: &str, size: Size) -> Planes {
    ours_at(ass, size, 0)
}

/// `ass` drawn as [`ours`] does, at `at` centiseconds.
fn ours_at(ass: &str, size: Size, at: usize) -> Planes {
    let mut library = Library::new().unwrap();
    library
        .add_font(
            "DejaVuSans.ttf",
            &std::fs::read(dir("fonts").join("DejaVuSans.ttf")).unwrap(),
        )
        .unwrap();
    let mut renderer =
        Renderer::new(&library, size.w as u32, size.h as u32, &Fonts::default()).unwrap();
    let mut track = Track::from_ass(&library, ass).unwrap();
    let under = background(size);
    let mut luma = under.y.clone();
    let mut chroma: Vec<u8> = under
        .u
        .iter()
        .zip(&under.v)
        .flat_map(|(u, v)| [*u, *v])
        .collect();
    let mut frame = Nv12 {
        width: size.w,
        height: size.h,
        luma: &mut luma,
        luma_stride: size.w,
        chroma: &mut chroma,
        chroma_stride: size.w,
    };
    blend_nv12(renderer.render(&mut track, at as i64 * 10), &mut frame);
    Planes {
        size,
        y: luma,
        u: chroma.iter().step_by(2).copied().collect(),
        v: chroma.iter().skip(1).step_by(2).copied().collect(),
    }
}

/// The rows a golden holds: luma rows `top..top + count`, both even, and the chroma rows under
/// them. Stored as a one-line text header (`tandemcut-golden <w>x<h> <top> <count>`), then Y, U
/// and V of those rows.
struct Golden {
    top: usize,
    count: usize,
    planes: Planes,
}

impl Golden {
    fn path(name: &str) -> PathBuf {
        dir("goldens").join(format!("{name}.yuv"))
    }

    fn load(name: &str, size: Size) -> Golden {
        let raw = std::fs::read(Self::path(name))
            .unwrap_or_else(|e| panic!("golden {name}: {e}; see the module doc to make it"));
        let end = raw.iter().position(|b| *b == b'\n').unwrap();
        let header = std::str::from_utf8(&raw[..end]).unwrap();
        let fields: Vec<&str> = header.split(' ').collect();
        let dimensions = format!("{}x{}", size.w, size.h);
        assert_eq!(
            fields[..2],
            ["tandemcut-golden", dimensions.as_str()],
            "{header}"
        );
        let (top, count): (usize, usize) = (fields[2].parse().unwrap(), fields[3].parse().unwrap());
        let body = &raw[end + 1..];
        let (luma, chroma) = (count * size.w, count / 2 * size.w / 2);
        assert_eq!(body.len(), luma + 2 * chroma, "golden {name}");
        Golden {
            top,
            count,
            planes: Planes {
                size,
                y: body[..luma].to_vec(),
                u: body[luma..luma + chroma].to_vec(),
                v: body[luma + chroma..].to_vec(),
            },
        }
    }

    /// The golden's rows laid back onto the background: a whole frame.
    fn frame(&self) -> Planes {
        let w = self.planes.size.w;
        let mut frame = background(self.planes.size);
        frame.y[self.top * w..(self.top + self.count) * w].copy_from_slice(&self.planes.y);
        let (c0, cn) = (self.top / 2 * w / 2, self.count / 2 * w / 2);
        frame.u[c0..c0 + cn].copy_from_slice(&self.planes.u);
        frame.v[c0..c0 + cn].copy_from_slice(&self.planes.v);
        frame
    }

    /// The inked rows of `frame`, two rows of margin, rounded out to even rows.
    fn cut(frame: &Planes) -> Golden {
        let Size { w, h } = frame.size;
        let rows = inked_rows(frame);
        let top = rows.first().unwrap().0.saturating_sub(2) & !1;
        let end = ((rows.last().unwrap().1 + 3).min(h) + 1) & !1;
        let count = end - top;
        let (c0, cn) = (top / 2 * w / 2, count / 2 * w / 2);
        Golden {
            top,
            count,
            planes: Planes {
                size: frame.size,
                y: frame.y[top * w..end * w].to_vec(),
                u: frame.u[c0..c0 + cn].to_vec(),
                v: frame.v[c0..c0 + cn].to_vec(),
            },
        }
    }

    fn write(&self, name: &str) {
        let Size { w, h } = self.planes.size;
        let mut raw =
            format!("tandemcut-golden {w}x{h} {} {}\n", self.top, self.count).into_bytes();
        raw.extend(&self.planes.y);
        raw.extend(&self.planes.u);
        raw.extend(&self.planes.v);
        std::fs::write(Self::path(name), raw).unwrap();
    }
}

/// Whether a luma sample is ink: more than 8 from the background.
fn is_ink(y: u8) -> bool {
    y.abs_diff(BACKGROUND[0]) > 8
}

/// Rows with ink, as runs of `(first, last)`.
fn inked_rows(frame: &Planes) -> Vec<(usize, usize)> {
    let Size { w, h } = frame.size;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for row in 0..h {
        if frame.y[row * w..(row + 1) * w].iter().copied().any(is_ink) {
            match runs.last_mut() {
                Some((_, last)) if *last + 1 == row => *last = row,
                _ => runs.push((row, row)),
            }
        }
    }
    runs
}

/// Within the golden's rows: no sample more than 3 apart, and no more than 0.5 % of those rows'
/// samples for each of `layers` more than 1 apart (the two blenders round alpha differently).
/// Outside them: the plain background, within 1.
fn assert_close(name: &str, drawn: &Planes, golden: &Golden, layers: usize) {
    assert_eq!(drawn.size, golden.planes.size, "{name}");
    let w = drawn.size.w;
    let expected = golden.frame();
    for (plane, a, b, width, rows) in [
        (
            "Y",
            &drawn.y,
            &expected.y,
            w,
            golden.top..golden.top + golden.count,
        ),
        (
            "U",
            &drawn.u,
            &expected.u,
            w / 2,
            golden.top / 2..(golden.top + golden.count) / 2,
        ),
        (
            "V",
            &drawn.v,
            &expected.v,
            w / 2,
            golden.top / 2..(golden.top + golden.count) / 2,
        ),
    ] {
        let inside = rows.start * width..rows.end * width;
        let diffs: Vec<u8> = a[inside.clone()]
            .iter()
            .zip(&b[inside.clone()])
            .map(|(a, b)| a.abs_diff(*b))
            .collect();
        let worst = diffs.iter().copied().max().unwrap();
        let off = diffs.iter().filter(|d| **d > 1).count();
        assert!(
            worst <= 3 && off * 200 <= diffs.len() * layers,
            "{name}: {plane} plane differs from the golden by up to {worst}, {off} of {} samples in its rows by more than 1",
            diffs.len()
        );
        let outside = a[..inside.start]
            .iter()
            .zip(&b[..inside.start])
            .chain(a[inside.end..].iter().zip(&b[inside.end..]))
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        assert!(
            outside <= 1,
            "{name}: {plane} plane differs by {outside} outside the golden's rows"
        );
    }
    // A blank frame would match a blank golden too.
    let ink = drawn.y.iter().copied().filter(|y| is_ink(*y)).count();
    assert!(ink > 200, "{name}: hardly any ink ({ink} pixels)");
}

fn case(name: &str) -> Case {
    cases().into_iter().find(|c| c.name == name).unwrap()
}

fn check(name: &str) -> Planes {
    let case = case(name);
    let drawn = ours_at(&case.ass, case.size, case.at);
    let golden = Golden::load(name, case.size);
    // Outside the golden's rows, nothing may be drawn.
    let rows = inked_rows(&drawn);
    assert!(
        rows.first().unwrap().0 >= golden.top && rows.last().unwrap().1 < golden.top + golden.count,
        "{name}: ink in rows {rows:?}, outside the golden's {}..{}",
        golden.top,
        golden.top + golden.count
    );
    assert_close(name, &drawn, &golden, case.layers);
    drawn
}

#[test]
fn a_caption_matches_its_golden() {
    check("caption");
}

#[test]
fn a_half_transparent_caption_matches_its_golden() {
    check("half-transparent");
}

#[test]
fn a_two_line_caption_matches_its_golden_and_has_two_lines() {
    assert_eq!(inked_rows(&check("two-lines")).len(), 2);
}

#[test]
fn turkish_letters_match_their_golden() {
    check("turkish");
}

#[test]
fn a_track_written_by_core_matches_its_golden() {
    // Two lines of 22 px: their accents and descenders may touch, so measure the height.
    let rows = inked_rows(&check("core-track"));
    let height = rows.last().unwrap().1 - rows.first().unwrap().0 + 1;
    assert!(height > 40, "ink is {height} rows high");
}

#[test]
fn the_clean_preset_matches_its_golden_on_two_lines() {
    // 35 characters break after 32 at most: "Here's how I cut videos in a" / "minute".
    assert!(case("preset-clean").ass.contains("in a\\Nminute"));
    assert_eq!(inked_rows(&check("preset-clean")).len(), 2);
}

#[test]
fn the_boxed_preset_matches_its_golden_with_a_dark_box() {
    let drawn = check("preset-boxed");
    // The box: a dark block well below the background, behind the white text.
    let dark = drawn.y.iter().filter(|y| **y + 20 < BACKGROUND[0]).count();
    assert!(dark > 5000, "only {dark} dark pixels");
}

#[test]
fn a_text_clip_at_its_position_matches_its_golden() {
    // Centred at (80, 36): its ink stays in the left half and the top third.
    let drawn = check("text-position");
    let rows = inked_rows(&drawn);
    assert!(rows.last().unwrap().1 < H / 3, "{rows:?}");
    let right = (0..H)
        .flat_map(|r| (W / 2..W).map(move |c| (r, c)))
        .filter(|(r, c)| is_ink(drawn.y[r * W + c]))
        .count();
    assert_eq!(right, 0);
}

#[test]
fn a_larger_text_clip_matches_its_golden_and_is_taller() {
    let height = |frame: &Planes| {
        let rows = inked_rows(frame);
        rows.last().unwrap().1 - rows.first().unwrap().0 + 1
    };
    let big = height(&check("text-size"));
    let small = height(&ours(&text_ass(text_clip("Big", json!({}))), SMALL));
    assert!(big > 2 * small, "{big} rows at 64 px, {small} at 24 px");
}

#[test]
fn an_outlined_text_clip_matches_its_golden_with_a_dark_edge() {
    let drawn = check("text-outline");
    let dark = drawn.y.iter().filter(|y| **y + 30 < BACKGROUND[0]).count();
    assert!(dark > 300, "only {dark} dark pixels");
}

#[test]
fn a_text_clip_midway_through_its_fade_matches_its_golden_half_there() {
    let case = case("text-fade-midway");
    assert!(case.ass.contains("\\fad(300,300)"), "{}", case.ass);
    let midway = check("text-fade-midway");
    let full = ours_at(&case.ass, SMALL, 100);
    let brightest = |frame: &Planes| *frame.y.iter().max().unwrap();
    let (mid, top) = (brightest(&midway), brightest(&full));
    let share = f64::from(mid - BACKGROUND[0]) / f64::from(top - BACKGROUND[0]);
    assert!((0.35..0.65).contains(&share), "{mid} of {top}: {share}");
}

#[test]
fn a_two_line_title_matches_its_golden_on_two_lines() {
    assert!(
        case("text-two-lines")
            .ass
            .contains("3 tips for\\Nfaster edits")
    );
    assert_eq!(inked_rows(&check("text-two-lines")).len(), 2);
}

/// Columns where two frames' luma differs, as `(first, last)`, within `rows`.
fn differing_columns(a: &Planes, b: &Planes, rows: (usize, usize)) -> Option<(usize, usize)> {
    let w = a.size.w;
    let columns: Vec<usize> = (rows.0..=rows.1)
        .flat_map(|row| (0..w).map(move |col| (row, col)))
        .filter(|(row, col)| a.y[row * w + col].abs_diff(b.y[row * w + col]) > 8)
        .map(|(_, col)| col)
        .collect();
    Some((*columns.iter().min()?, *columns.iter().max()?))
}

#[test]
fn the_bold_highlight_preset_matches_its_golden_with_the_word_highlighted_mid_line() {
    let ass = case("preset-bold-highlight").ass;
    assert!(
        ass.contains("KEEP {\\1c&H7F7F7F&}ONLY{\\r} THE\\NBEST TAKES"),
        "{ass}"
    );
    let drawn = check("preset-bold-highlight");
    // The same caption with no word highlighted differs only on "ONLY", inside the first line.
    let plain = ours(
        &ass.replace("{\\1c&H7F7F7F&}", "").replace("{\\r}", ""),
        PORTRAIT,
    );
    let rows = inked_rows(&plain);
    assert_eq!(rows.len(), 2, "{rows:?}");
    let first = rows[0];
    assert_eq!(differing_columns(&drawn, &plain, rows[1]), None);
    let (left, right) = differing_columns(&drawn, &plain, first).expect("no word highlighted");
    let line = differing_columns(&plain, &background(PORTRAIT), first).unwrap();
    assert!(
        left > line.0 + 20 && right + 20 < line.1,
        "highlight at columns {left}..{right}, line at {line:?}"
    );
}

#[test]
fn a_caption_from_srt_takes_the_preset_without_a_highlight() {
    let ass = case("preset-srt").ass;
    // No word times: one event, in capitals, and no word in another color.
    assert_eq!(ass.matches("Dialogue:").count(), 1, "{ass}");
    assert!(ass.contains("KEEP ONLY THE\\NBEST TAKES"), "{ass}");
    assert!(!ass.contains("\\1c"), "{ass}");
    let drawn = check("preset-srt");
    // The same as the highlighted caption with its highlight taken out.
    let plain = ours(
        &case("preset-bold-highlight")
            .ass
            .replace("{\\1c&H7F7F7F&}", "")
            .replace("{\\r}", ""),
        PORTRAIT,
    );
    let rows = inked_rows(&plain);
    assert_eq!(
        differing_columns(&drawn, &plain, (rows[0].0, rows.last().unwrap().1)),
        None
    );
}

/// Frame `at` of FFmpeg's `ass` filter, at 100 frames a second, with only the committed fonts
/// folder.
fn ffmpeg(ass: Option<&str>, size: Size, at: usize) -> Planes {
    let Size { w, h } = size;
    let mut filter = format!(
        "color=c=0x334455:s={w}x{h}:r=100:d=1,format=yuv420p,\
         setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709"
    );
    let scratch = std::env::temp_dir().join(format!("tandemcut-golden-{}.ass", std::process::id()));
    if let Some(ass) = ass {
        std::fs::write(&scratch, ass).unwrap();
        filter.push_str(&format!(
            ",ass=filename={}:fontsdir={}",
            scratch.display(),
            dir("fonts").display()
        ));
    }
    filter.push_str(&format!(",trim=start_frame={at}"));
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
        .expect("the ffmpeg command is needed to check or make the goldens");
    let _ = std::fs::remove_file(&scratch);
    assert!(
        output.status.success(),
        "ffmpeg failed (it needs the libass `ass` filter): {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let raw = output.stdout;
    let (luma, chroma) = (w * h, w * h / 4);
    assert_eq!(raw.len(), luma + 2 * chroma);
    Planes {
        size,
        y: raw[..luma].to_vec(),
        u: raw[luma..luma + chroma].to_vec(),
        v: raw[luma + chroma..].to_vec(),
    }
}

#[test]
#[ignore = "needs an FFmpeg with the libass `ass` filter; Homebrew's has none"]
fn the_goldens_are_what_ffmpeg_draws() {
    for size in [SMALL, PORTRAIT] {
        assert!(
            ffmpeg(None, size, 0) == background(size),
            "FFmpeg's background changed"
        );
    }
    let bless = std::env::var_os("TANDEMCUT_BLESS_GOLDENS").is_some();
    for case in cases() {
        let frame = ffmpeg(Some(&case.ass), case.size, case.at);
        if bless {
            Golden::cut(&frame).write(case.name);
        } else {
            assert_close(
                case.name,
                &frame,
                &Golden::load(case.name, case.size),
                case.layers,
            );
        }
    }
}
