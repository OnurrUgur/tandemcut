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

use std::path::PathBuf;
use std::process::Command;

use serde_json::json;
use tandemcut_ass::{Fonts, Library, Nv12, Renderer, Track, blend_nv12};

const W: usize = 320;
const H: usize = 180;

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
    let project = tandemcut_core::parse(&project.to_string()).unwrap();
    let track = project.tracks.iter().find(|t| t.id == "t_subs").unwrap();
    let ass = tandemcut_core::caption::to_ass(&project, track, &|_| FAMILY.to_owned());
    let spoken = "Dialogue: 0,0:00:00.50,0:00:01.00,";
    assert!(ass.contains(spoken), "{ass}");
    let only: String = ass
        .lines()
        .filter(|l| !l.starts_with("Dialogue:") || l.starts_with(spoken))
        .map(|l| {
            format!(
                "{}\n",
                l.replace(spoken, "Dialogue: 0,0:00:00.00,0:00:01.00,")
            )
        })
        .collect();
    assert_eq!(only.matches("Dialogue:").count(), 1, "{ass}");
    only
}

/// The cases, by golden file name.
fn cases() -> Vec<(&'static str, String)> {
    vec![
        (
            "caption",
            script(28, "&H00FFFFFF", 2, "Here's how I cut videos"),
        ),
        // `&H80…`: transparency 0x80, so the background shows through about half.
        (
            "half-transparent",
            script(32, "&H80FFFFFF", 0, "Half there"),
        ),
        (
            "two-lines",
            script(24, "&H00FFFFFF", 0, "First line\\Nand the second"),
        ),
        (
            "turkish",
            script(26, "&H00FFFFFF", 1, "ğüşİı ĞÜŞÇÖ çiğ köfte"),
        ),
        ("core-track", core_track()),
    ]
}

/// A planar 4:2:0 frame: luma, then U, then V, each packed.
#[derive(Clone, PartialEq, Debug)]
struct Planes {
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

fn background() -> Planes {
    Planes {
        y: vec![BACKGROUND[0]; W * H],
        u: vec![BACKGROUND[1]; W * H / 4],
        v: vec![BACKGROUND[2]; W * H / 4],
    }
}

/// `ass` drawn with our bindings onto the background, with only the committed font.
fn ours(ass: &str) -> Planes {
    let mut library = Library::new().unwrap();
    library
        .add_font(
            "DejaVuSans.ttf",
            &std::fs::read(dir("fonts").join("DejaVuSans.ttf")).unwrap(),
        )
        .unwrap();
    let mut renderer = Renderer::new(&library, W as u32, H as u32, &Fonts::default()).unwrap();
    let mut track = Track::from_ass(&library, ass).unwrap();
    let under = background();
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
    blend_nv12(renderer.render(&mut track, 0), &mut frame);
    Planes {
        y: luma,
        u: chroma.iter().step_by(2).copied().collect(),
        v: chroma.iter().skip(1).step_by(2).copied().collect(),
    }
}

/// The rows a golden holds: luma rows `top..top + count`, both even, and the chroma rows under
/// them. Stored as a one-line text header, then Y, U and V of those rows.
struct Golden {
    top: usize,
    count: usize,
    planes: Planes,
}

impl Golden {
    fn path(name: &str) -> PathBuf {
        dir("goldens").join(format!("{name}.yuv"))
    }

    fn load(name: &str) -> Golden {
        let raw = std::fs::read(Self::path(name))
            .unwrap_or_else(|e| panic!("golden {name}: {e}; see the module doc to make it"));
        let end = raw.iter().position(|b| *b == b'\n').unwrap();
        let header = std::str::from_utf8(&raw[..end]).unwrap();
        let fields: Vec<&str> = header.split(' ').collect();
        assert_eq!(fields[..2], ["tandemcut-golden", "320x180"], "{header}");
        let (top, count): (usize, usize) = (fields[2].parse().unwrap(), fields[3].parse().unwrap());
        let body = &raw[end + 1..];
        let (luma, chroma) = (count * W, count / 2 * W / 2);
        assert_eq!(body.len(), luma + 2 * chroma, "golden {name}");
        Golden {
            top,
            count,
            planes: Planes {
                y: body[..luma].to_vec(),
                u: body[luma..luma + chroma].to_vec(),
                v: body[luma + chroma..].to_vec(),
            },
        }
    }

    /// The golden's rows laid back onto the background: a whole frame.
    fn frame(&self) -> Planes {
        let mut frame = background();
        frame.y[self.top * W..(self.top + self.count) * W].copy_from_slice(&self.planes.y);
        let (c0, cn) = (self.top / 2 * W / 2, self.count / 2 * W / 2);
        frame.u[c0..c0 + cn].copy_from_slice(&self.planes.u);
        frame.v[c0..c0 + cn].copy_from_slice(&self.planes.v);
        frame
    }

    /// The inked rows of `frame`, two rows of margin, rounded out to even rows.
    fn cut(frame: &Planes) -> Golden {
        let rows = inked_rows(frame);
        let top = rows.first().unwrap().0.saturating_sub(2) & !1;
        let end = ((rows.last().unwrap().1 + 3).min(H) + 1) & !1;
        let count = end - top;
        let (c0, cn) = (top / 2 * W / 2, count / 2 * W / 2);
        Golden {
            top,
            count,
            planes: Planes {
                y: frame.y[top * W..end * W].to_vec(),
                u: frame.u[c0..c0 + cn].to_vec(),
                v: frame.v[c0..c0 + cn].to_vec(),
            },
        }
    }

    fn write(&self, name: &str) {
        let mut raw =
            format!("tandemcut-golden 320x180 {} {}\n", self.top, self.count).into_bytes();
        raw.extend(&self.planes.y);
        raw.extend(&self.planes.u);
        raw.extend(&self.planes.v);
        std::fs::write(Self::path(name), raw).unwrap();
    }
}

/// Rows with ink (luma more than 8 from the background), as runs of `(first, last)`.
fn inked_rows(frame: &Planes) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for row in 0..H {
        if frame.y[row * W..(row + 1) * W]
            .iter()
            .any(|y| y.abs_diff(BACKGROUND[0]) > 8)
        {
            match runs.last_mut() {
                Some((_, last)) if *last + 1 == row => *last = row,
                _ => runs.push((row, row)),
            }
        }
    }
    runs
}

/// Within the golden's rows: no sample more than 3 apart, and no more than 0.5 % of those rows'
/// samples more than 1 apart (the two blenders round alpha differently). Outside them: the plain
/// background, within 1.
fn assert_close(name: &str, drawn: &Planes, golden: &Golden) {
    let expected = golden.frame();
    for (plane, a, b, width, rows) in [
        (
            "Y",
            &drawn.y,
            &expected.y,
            W,
            golden.top..golden.top + golden.count,
        ),
        (
            "U",
            &drawn.u,
            &expected.u,
            W / 2,
            golden.top / 2..(golden.top + golden.count) / 2,
        ),
        (
            "V",
            &drawn.v,
            &expected.v,
            W / 2,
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
            worst <= 3 && off * 200 <= diffs.len(),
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
    let ink = drawn
        .y
        .iter()
        .filter(|y| y.abs_diff(BACKGROUND[0]) > 8)
        .count();
    assert!(ink > 200, "{name}: hardly any ink ({ink} pixels)");
}

fn check(name: &str) -> Planes {
    let (_, ass) = cases().into_iter().find(|(n, _)| *n == name).unwrap();
    let drawn = ours(&ass);
    let golden = Golden::load(name);
    // Outside the golden's rows, nothing may be drawn.
    let rows = inked_rows(&drawn);
    assert!(
        rows.first().unwrap().0 >= golden.top && rows.last().unwrap().1 < golden.top + golden.count,
        "{name}: ink in rows {rows:?}, outside the golden's {}..{}",
        golden.top,
        golden.top + golden.count
    );
    assert_close(name, &drawn, &golden);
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

/// One frame from FFmpeg's `ass` filter, with only the committed fonts folder.
fn ffmpeg(ass: Option<&str>) -> Planes {
    let mut filter = format!(
        "color=c=0x334455:s={W}x{H}:d=1,format=yuv420p,\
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
    let (luma, chroma) = (W * H, W * H / 4);
    assert_eq!(raw.len(), luma + 2 * chroma);
    Planes {
        y: raw[..luma].to_vec(),
        u: raw[luma..luma + chroma].to_vec(),
        v: raw[luma + chroma..].to_vec(),
    }
}

#[test]
#[ignore = "needs an FFmpeg with the libass `ass` filter; Homebrew's has none"]
fn the_goldens_are_what_ffmpeg_draws() {
    assert!(ffmpeg(None) == background(), "FFmpeg's background changed");
    let bless = std::env::var_os("TANDEMCUT_BLESS_GOLDENS").is_some();
    for (name, ass) in cases() {
        let frame = ffmpeg(Some(&ass));
        if bless {
            Golden::cut(&frame).write(name);
        } else {
            assert_close(name, &frame, &Golden::load(name));
        }
    }
}
