//! Text layers (#27): the clips of a text track, drawn with libass as captions are (D4). Each
//! clip is one ASS event whose override tags carry its whole look, so clips on one track can
//! differ, and the renderer draws the script over the composed frame with the subtitles.

use std::fmt::Write as _;

use crate::caption::{ass_color, ass_time, escape, family, number};
use crate::model::{Clip, Project, Track};

/// Text size by default, as a share of the output height: 96 px at 1920, 54 at 1080.
pub const SIZE: f64 = 1.0 / 20.0;
/// How long a `fade` animation takes, in seconds; at most half the clip, so a short clip fades
/// in and out without the two overlapping.
pub const FADE: f64 = 0.3;
/// The outline's color. The style has no field for it: a dark edge keeps light text readable.
const OUTLINE_COLOR: &str = "#000000";

/// The `.ass` script of a text track: one event per clip, in the track's order. `font_name`
/// gives the family name of a font asset, which the project does not store. `clock` turns a
/// time on the timeline into a time in the script: the identity for seconds, or the renderer's
/// frame count (see `tandemcut-render`'s `captions`); fade lengths are measured with it too.
pub fn to_ass(
    project: &Project,
    track: &Track,
    font_name: &dyn Fn(&str) -> String,
    clock: &dyn Fn(f64) -> f64,
) -> String {
    let settings = &project.settings;
    let (w, h) = (settings.width, settings.height);
    let mut out = String::new();
    let _ = writeln!(out, "[Script Info]");
    let _ = writeln!(out, "; Written by TandemCut from track {}", track.id);
    let _ = writeln!(out, "ScriptType: v4.00+");
    let _ = writeln!(out, "PlayResX: {w}");
    let _ = writeln!(out, "PlayResY: {h}");
    // Lines break where the text has them, and where a line would leave the frame: a title made
    // for a wide project stays on screen after a change to a narrow one (#29).
    let _ = writeln!(out, "WrapStyle: 0");
    let _ = writeln!(out, "ScaledBorderAndShadow: yes");
    let _ = writeln!(out);
    let _ = writeln!(out, "[V4+ Styles]");
    let _ = writeln!(
        out,
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding"
    );
    // Every clip sets its own look in its event; the style only holds what no tag changes.
    let _ = writeln!(
        out,
        "Style: Default,Arial,{},&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,5,0,0,0,1",
        number((f64::from(h) * SIZE).round()),
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "[Events]");
    let _ = writeln!(
        out,
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text"
    );
    for clip in track.clips() {
        if let Some(line) = event(project, clip, font_name, clock) {
            let _ = writeln!(out, "{line}");
        }
    }
    out
}

/// The `Dialogue:` line of one text clip; `None` for a clip with no text or length, which
/// `validate` reports.
fn event(
    project: &Project,
    clip: &Clip,
    font_name: &dyn Fn(&str) -> String,
    clock: &dyn Fn(f64) -> f64,
) -> Option<String> {
    let text = clip.text.as_deref().filter(|t| !t.is_empty())?;
    let end = clip.end()?;
    let (from, to) = (clock(clip.start), clock(end));
    let (start, stop) = (ass_time(from), ass_time(to));
    // Rounded to centiseconds, a very short clip can vanish.
    if start == stop {
        return None;
    }
    let settings = &project.settings;
    let (w, h) = (f64::from(settings.width), f64::from(settings.height));
    let style = clip.style.as_ref();
    let font = family(
        style.and_then(|s| s.font.as_deref()),
        style.and_then(|s| s.family.as_deref()),
        font_name,
    );
    let size = style
        .and_then(|s| s.size)
        .unwrap_or_else(|| (h * SIZE).round());
    let color = style.and_then(|s| s.color.as_deref()).unwrap_or("#FFFFFF");
    let outline = style.and_then(|s| s.outline).unwrap_or(0.0);
    let transform = clip.transform.as_ref();
    let (x, y) = match &clip.position {
        Some(p) => (p.x, p.y),
        None => (
            transform.and_then(|t| t.x).unwrap_or(0.5),
            transform.and_then(|t| t.y).unwrap_or(0.5),
        ),
    };
    let opacity = clip.opacity().clamp(0.0, 1.0);

    let mut tags = format!(
        "\\an5\\pos({},{})\\fn{}\\fs{}",
        number(x * w),
        number(y * h),
        tag_name(&font),
        number(size)
    );
    let (fill_alpha, fill) = split(color);
    let _ = write!(tags, "\\1c&H{fill}&\\1a&H{}&", alpha(fill_alpha, opacity));
    if outline > 0.0 {
        let (edge_alpha, edge) = split(OUTLINE_COLOR);
        let _ = write!(
            tags,
            "\\bord{}\\3c&H{edge}&\\3a&H{}&",
            number(outline),
            alpha(edge_alpha, opacity)
        );
    } else {
        tags.push_str("\\bord0");
    }
    if let Some(scale) = transform.and_then(|t| t.scale).filter(|s| *s != 1.0) {
        let percent = number(scale * 100.0);
        let _ = write!(tags, "\\fscx{percent}\\fscy{percent}");
    }
    if let Some(rotation) = transform.and_then(|t| t.rotation).filter(|r| *r != 0.0) {
        // ASS turns counterclockwise; the project's rotation is clockwise.
        let _ = write!(tags, "\\frz{}", number(-rotation));
    }
    let length = end - clip.start;
    let fade = FADE.min(length / 2.0);
    let animation = clip.animation.as_ref();
    let fades = |name: Option<&String>| name.is_some_and(|n| n == "fade");
    let fade_in = if fades(animation.and_then(|a| a.enter.as_ref())) {
        clock(clip.start + fade) - from
    } else {
        0.0
    };
    let fade_out = if fades(animation.and_then(|a| a.exit.as_ref())) {
        to - clock(end - fade)
    } else {
        0.0
    };
    if fade_in > 0.0 || fade_out > 0.0 {
        let ms = |s: f64| (s * 1000.0).round() as i64;
        let _ = write!(tags, "\\fad({},{})", ms(fade_in), ms(fade_out));
    }

    let body: Vec<String> = text.lines().map(escape).collect();
    Some(format!(
        "Dialogue: 0,{start},{stop},Default,,0,0,0,,{{{tags}}}{}",
        body.join("\\N")
    ))
}

/// A color as ASS's transparency byte and `BBGGRR`.
fn split(color: &str) -> (u8, String) {
    let full = ass_color(color);
    let (alpha, bgr) = full["&H".len()..].split_at(2);
    (u8::from_str_radix(alpha, 16).unwrap_or(0), bgr.to_owned())
}

/// ASS transparency (0 opaque) with the clip's opacity on top.
fn alpha(transparency: u8, opacity: f64) -> String {
    let shown = f64::from(255 - transparency) / 255.0 * opacity;
    format!("{:02X}", 255 - (shown * 255.0).round() as u8)
}

/// A family name as `\fn` reads it: up to the next backslash or closing brace.
fn tag_name(name: &str) -> String {
    name.replace(['\\', '{', '}'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn project(clips: serde_json::Value) -> Project {
        serde_json::from_value(json!({
            "tandemcut": "0.1",
            "rev": 0,
            "head": "0000000000000000",
            "settings": {"width": 1080, "height": 1920, "fps": 30.0},
            "assets": [{"id": "a_font", "kind": "font", "path": "fonts/Inter-Bold.ttf"}],
            "tracks": [{"id": "t_text", "kind": "text", "clips": clips}]
        }))
        .unwrap()
    }

    fn script(clips: serde_json::Value) -> String {
        let p = project(clips);
        to_ass(&p, &p.tracks[0], &|id| format!("Font of {id}"), &|t| t)
    }

    fn events(script: &str) -> Vec<&str> {
        script
            .lines()
            .filter(|l| l.starts_with("Dialogue:"))
            .collect()
    }

    #[test]
    fn a_clip_is_one_event_with_its_whole_look_in_tags() {
        let s = script(json!([{
            "id": "c_4", "start": 0.5, "duration": 2.5, "text": "3 tips for faster edits",
            "style": {"font": "a_font", "size": 72, "color": "#FFD400", "outline": 4},
            "position": {"x": 0.5, "y": 0.15},
            "animation": {"in": "fade", "out": "fade"}
        }]));
        assert!(s.contains("PlayResX: 1080\nPlayResY: 1920\n"), "{s}");
        assert_eq!(
            events(&s),
            [
                "Dialogue: 0,0:00:00.50,0:00:03.00,Default,,0,0,0,,{\\an5\\pos(540,288)\\fnFont of a_font\\fs72\\1c&H00D4FF&\\1a&H00&\\bord4\\3c&H000000&\\3a&H00&\\fad(300,300)}3 tips for faster edits"
            ]
        );
    }

    #[test]
    fn defaults_are_white_in_the_middle_at_a_twentieth_of_the_height() {
        let s = script(json!([{"id": "c_1", "start": 0, "duration": 1, "text": "Hi"}]));
        assert_eq!(
            events(&s),
            [
                "Dialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,{\\an5\\pos(540,960)\\fnArial\\fs96\\1c&HFFFFFF&\\1a&H00&\\bord0}Hi"
            ]
        );
    }

    #[test]
    fn several_lines_stay_as_written_and_braces_show_as_text() {
        let s = script(json!([{"id": "c_1", "start": 0, "duration": 1,
                                "text": "First {line}\nsecond\\third"}]));
        assert!(
            events(&s)[0].ends_with("}First (line)\\Nsecond\u{29F5}third"),
            "{s}"
        );
    }

    #[test]
    fn an_installed_family_is_named_when_there_is_no_font_asset() {
        let s = script(
            json!([{"id": "c_1", "start": 0, "duration": 1, "text": "Hi",
                                "style": {"family": "Helvetica Neue"}}]),
        );
        assert!(events(&s)[0].contains("\\fnHelvetica Neue\\"), "{s}");
    }

    #[test]
    fn a_fade_takes_at_most_half_a_short_clip_and_only_on_the_side_asked() {
        let s = script(json!([
            {"id": "c_1", "start": 0, "duration": 0.4, "text": "a",
             "animation": {"in": "fade", "out": "fade"}},
            {"id": "c_2", "start": 1, "duration": 2, "text": "b", "animation": {"out": "fade"}},
            {"id": "c_3", "start": 4, "duration": 2, "text": "c",
             "animation": {"in": "none", "out": "none"}}
        ]));
        let e = events(&s);
        assert!(e[0].contains("\\fad(200,200)"), "{}", e[0]);
        assert!(e[1].contains("\\fad(0,300)"), "{}", e[1]);
        assert!(!e[2].contains("\\fad"), "{}", e[2]);
    }

    #[test]
    fn the_clock_times_events_and_fades_alike() {
        // Frames at 30 fps written as centiseconds, as the renderer does.
        let p = project(
            json!([{"id": "c_1", "start": 0.5, "duration": 1.0, "text": "a",
                                 "animation": {"in": "fade"}}]),
        );
        let frames = |t: f64| (t * 30.0).round() / 100.0;
        let s = to_ass(&p, &p.tracks[0], &|id| id.to_owned(), &frames);
        // 0.5 s is frame 15, 1.5 s frame 45, and 0.3 s of fade 9 frames: 90 "ms".
        assert!(
            events(&s)[0].starts_with("Dialogue: 0,0:00:00.15,0:00:00.45,"),
            "{s}"
        );
        assert!(events(&s)[0].contains("\\fad(90,0)"), "{s}");
    }

    #[test]
    fn opacity_scale_and_rotation_become_tags() {
        let s = script(json!([{"id": "c_1", "start": 0, "duration": 1, "text": "a",
                                "style": {"color": "#FFFFFF80", "outline": 2},
                                "opacity": 0.5,
                                "transform": {"scale": 1.5, "rotation": 10, "x": 0.25, "y": 0.75}}]));
        let e = events(&s)[0];
        // Half of a half-opaque fill: a quarter shows (0x40), transparency 0xBF.
        assert!(e.contains("\\1a&HBF&"), "{e}");
        assert!(e.contains("\\3a&H7F&"), "{e}");
        assert!(e.contains("\\fscx150\\fscy150\\frz-10"), "{e}");
        // Without `position`, the transform's x and y place the text.
        assert!(e.contains("\\pos(270,1440)"), "{e}");
    }

    #[test]
    fn a_clip_without_text_or_length_is_left_out() {
        let s = script(json!([
            {"id": "c_1", "start": 0, "duration": 1, "text": ""},
            {"id": "c_2", "start": 0, "text": "no length"},
            {"id": "c_3", "start": 2, "duration": 0.001, "text": "too short"}
        ]));
        assert!(events(&s).is_empty(), "{s}");
    }
}
