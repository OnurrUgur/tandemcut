//! How captions look (#31): the defaults of a subtitle track's [`Style`], the presets
//! `tandemcut subs style` sets, how a caption breaks into lines, and the `.ass` file
//! `tandemcut subs export` writes. The renderer draws captions from the same [`Look`] and
//! [`layout`], so the export and the render agree.

use std::fmt::Write as _;

use crate::model::{Caption, CaptionBox, Extra, Project, Settings, Style, Track, Word};

/// Caption size by default, as a share of the output height: 64 px at 1920.
pub const SIZE: f64 = 1.0 / 30.0;
/// Where captions sit by default: the center of the caption, from 0 (top) to 1 (bottom).
const Y: f64 = 0.8;

/// Characters a line holds in the captions `transcribe` writes for a track that sets no
/// `max_chars`: 32 when the output is not wider than it is tall (vertical and square), 42 when it
/// is. The renderer does not count characters for such a track: it lets libass break a line only
/// where it would be wider than the frame, so captions made for one shape stay on screen after the
/// project changes to another, and a caption that fits keeps its lines (#29).
pub fn default_max_chars(settings: &Settings) -> usize {
    if settings.width > settings.height {
        42
    } else {
        32
    }
}

/// The presets, by name.
pub const PRESETS: [&str; 3] = ["clean", "bold-highlight", "boxed"];

/// The style a preset gives a track of a project with this output size, over the track's `kept`
/// style. The font stays as it was, the font asset and the installed family both, so a chosen
/// font survives a change of preset (#157); so do fields this version does not know, which a
/// newer TandemCut or another tool wrote (#163).
pub fn preset(name: &str, settings: &Settings, kept: Option<&Style>) -> Option<Style> {
    let h = f64::from(settings.height);
    let px = |at_1920: f64| (at_1920 * h / 1920.0).round();
    let base = Style {
        font: kept.and_then(|s| s.font.clone()),
        family: kept.and_then(|s| s.family.clone()),
        size: Some(px(64.0)),
        color: Some("#FFFFFF".to_owned()),
        highlight: None,
        outline: Some(px(4.0)),
        y: Some(Y),
        caption_box: None,
        uppercase: None,
        max_chars: None,
        extra: kept.map(|s| s.extra.clone()).unwrap_or_default(),
    };
    Some(match name {
        // White with a thin outline: readable on anything, out of the way.
        "clean" => Style {
            max_chars: Some(32),
            ..base
        },
        // Large capitals, the spoken word in yellow: the Shorts look.
        "bold-highlight" => Style {
            size: Some(px(84.0)),
            highlight: Some("#FFD400".to_owned()),
            outline: Some(px(7.0)),
            y: Some(0.72),
            uppercase: Some(true),
            max_chars: Some(16),
            ..base
        },
        // White on a dark, slightly see-through box.
        "boxed" => Style {
            outline: None,
            caption_box: Some(CaptionBox {
                color: "#000000B3".to_owned(),
                padding: Some(px(18.0)),
                extra: Extra::new(),
            }),
            max_chars: Some(28),
            ..base
        },
        _ => return None,
    })
}

/// A subtitle track's style with every default filled in.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    /// ID of a font asset, or `None` for the default font.
    pub font: Option<String>,
    /// A font installed on the computer, by family name, when `font` is `None`.
    pub family: Option<String>,
    /// Pixels at the output size.
    pub size: f64,
    pub color: String,
    pub highlight: Option<String>,
    pub outline: f64,
    pub y: f64,
    pub caption_box: Option<(String, f64)>,
    pub uppercase: bool,
    /// Characters a line holds, at most; a longer word gets a line of its own. Without it, lines
    /// break only where the text has them, and libass breaks a line wider than the frame.
    pub max_chars: Option<usize>,
    /// The track's language, for capital letters.
    pub language: Option<String>,
}

impl Look {
    /// The look of a subtitle track.
    pub fn of_track(track: &Track, settings: &Settings) -> Look {
        Look {
            language: track.language.clone(),
            ..Look::of(track.style.as_ref(), settings)
        }
    }

    pub fn of(style: Option<&Style>, settings: &Settings) -> Look {
        let empty = Style {
            font: None,
            family: None,
            size: None,
            color: None,
            highlight: None,
            outline: None,
            y: None,
            caption_box: None,
            uppercase: None,
            max_chars: None,
            extra: Extra::new(),
        };
        let s = style.unwrap_or(&empty);
        Look {
            font: s.font.clone(),
            family: s.family.clone(),
            size: s
                .size
                .unwrap_or_else(|| (f64::from(settings.height) * SIZE).round()),
            color: s.color.clone().unwrap_or_else(|| "#FFFFFF".to_owned()),
            highlight: s.highlight.clone(),
            outline: s.outline.unwrap_or(0.0),
            y: s.y.unwrap_or(Y),
            caption_box: s
                .caption_box
                .as_ref()
                .map(|b| (b.color.clone(), b.padding.unwrap_or(0.0))),
            uppercase: s.uppercase.unwrap_or(false),
            max_chars: s.max_chars.map(|n| n.max(1) as usize),
            language: None,
        }
    }
}

/// A caption laid out: its lines of words, and for each moment which word is spoken.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    /// Lines of words, as shown.
    pub lines: Vec<Vec<String>>,
    /// The times the shown caption changes: from `start` to `end`, the word at this index
    /// (counted over all lines) is spoken, or none. Without per-word times or a highlight color
    /// this is one span with no word.
    pub spans: Vec<Span>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span {
    pub start: f64,
    pub end: f64,
    pub word: Option<usize>,
}

/// A caption's words split into paragraphs at the line breaks of its text: each text line takes
/// as many words as it has, in order. When the words do not spell the lines (an edited text, say),
/// they stay one paragraph.
fn word_paragraphs<'a>(text: &str, words: &'a [Word]) -> Vec<&'a [Word]> {
    let lines: Vec<Vec<&str>> = text
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        .filter(|l| !l.is_empty())
        .collect();
    let spelled = lines
        .iter()
        .flatten()
        .copied()
        .eq(words.iter().map(|w| w.text.trim()));
    if lines.len() < 2 || !spelled {
        return vec![words];
    }
    let mut rest = words;
    lines
        .iter()
        .map(|line| {
            let (paragraph, after) = rest.split_at(line.len());
            rest = after;
            paragraph
        })
        .collect()
}

/// Breaks a caption into lines and spans with the look's rules. With per-word times the words
/// are those of `words`; otherwise they are the caption's text split at spaces. Either way a line
/// break in the text is kept (with words, when they match the text's lines in order).
pub fn layout(caption: &Caption, look: &Look) -> Layout {
    let shown = |w: &str| {
        if look.uppercase {
            uppercase(w, look.language.as_deref())
        } else {
            w.to_owned()
        }
    };
    let words = caption.words.as_deref().unwrap_or_default();
    // Paragraphs: runs of words that may share lines.
    let paragraphs: Vec<Vec<String>> = if words.is_empty() {
        caption
            .text
            .lines()
            .map(|l| l.split_whitespace().map(shown).collect::<Vec<_>>())
            .filter(|l| !l.is_empty())
            .collect()
    } else {
        word_paragraphs(&caption.text, words)
            .into_iter()
            .map(|p| p.iter().map(|w| shown(w.text.trim())).collect())
            .collect()
    };
    let mut lines = Vec::new();
    for paragraph in paragraphs {
        match look.max_chars {
            None => lines.push(paragraph),
            Some(max) => lines.extend(wrap(paragraph, max)),
        }
    }

    let spans = if words.is_empty() || look.highlight.is_none() {
        vec![Span {
            start: caption.start,
            end: caption.end,
            word: None,
        }]
    } else {
        let mut spans = Vec::new();
        let first = words[0].start.max(caption.start);
        if first > caption.start {
            spans.push(Span {
                start: caption.start,
                end: first,
                word: None,
            });
        }
        for (i, w) in words.iter().enumerate() {
            let start = w.start.max(caption.start);
            let end = words
                .get(i + 1)
                .map_or(caption.end, |next| next.start)
                .min(caption.end);
            if end > start {
                spans.push(Span {
                    start,
                    end,
                    word: Some(i),
                });
            }
        }
        spans
    };
    Layout { lines, spans }
}

/// Greedy line breaking at spaces: as many words as fit in `max` characters; a longer word gets a
/// line of its own.
pub(crate) fn wrap(words: Vec<String>, max: usize) -> Vec<Vec<String>> {
    let mut lines: Vec<Vec<String>> = Vec::new();
    let mut length = 0;
    for word in words {
        let n = word.chars().count();
        match lines.last_mut() {
            Some(line) if !line.is_empty() && length + 1 + n <= max => {
                length += 1 + n;
                line.push(word);
            }
            _ => {
                length = n;
                lines.push(vec![word]);
            }
        }
    }
    lines
}

/// `text` in capital letters for `language`. Rust's `to_uppercase` knows no language, so Turkish
/// and Azerbaijani, where the capital of `i` is `İ`, are handled here (`ı` becomes `I` either way).
pub fn uppercase(text: &str, language: Option<&str>) -> String {
    let primary = language
        .and_then(|l| l.split('-').next())
        .map(str::to_ascii_lowercase);
    if matches!(primary.as_deref(), Some("tr" | "az")) {
        text.chars()
            .map(|c| match c {
                'i' => "İ".to_owned(),
                _ => c.to_uppercase().collect(),
            })
            .collect()
    } else {
        text.to_uppercase()
    }
}

/// The `.ass` file of a subtitle track: one style, and one event for each change of the spoken
/// word, so the highlight moves at the words' own times rather than through `\k` karaoke tags.
/// `font_name` gives the family name of a font asset, which the project does not store.
pub fn to_ass(project: &Project, track: &Track, font_name: &dyn Fn(&str) -> String) -> String {
    let settings = &project.settings;
    let look = Look::of_track(track, settings);
    let (w, h) = (settings.width, settings.height);
    let font = family(look.font.as_deref(), look.family.as_deref(), font_name)
        // A comma would end the field in the `Style:` line.
        .replace(',', " ");
    let (border_style, outline, outline_color) = match &look.caption_box {
        Some((color, padding)) => (3, *padding, ass_color(color)),
        None => (1, look.outline, "&H00000000".to_owned()),
    };
    let mut out = String::new();
    let _ = writeln!(out, "[Script Info]");
    let _ = writeln!(out, "; Written by TandemCut from track {}", track.id);
    let _ = writeln!(out, "ScriptType: v4.00+");
    let _ = writeln!(out, "PlayResX: {w}");
    let _ = writeln!(out, "PlayResY: {h}");
    // With max_chars, lines break where TandemCut breaks them, nowhere else. Without it, libass
    // also breaks a line wider than the frame, into lines of even length (#29).
    let wrap_style = if look.max_chars.is_some() { 2 } else { 0 };
    let _ = writeln!(out, "WrapStyle: {wrap_style}");
    let _ = writeln!(out, "ScaledBorderAndShadow: yes");
    let _ = writeln!(out);
    let _ = writeln!(out, "[V4+ Styles]");
    let _ = writeln!(
        out,
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding"
    );
    let _ = writeln!(
        out,
        "Style: Default,{font},{},{c},{c},{outline_color},&H00000000,0,0,0,0,100,100,0,0,{border_style},{},0,5,0,0,0,1",
        number(look.size),
        number(outline),
        c = ass_color(&look.color),
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "[Events]");
    let _ = writeln!(
        out,
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text"
    );
    let position = format!(
        "{{\\an5\\pos({},{})}}",
        number(f64::from(w) / 2.0),
        number(look.y * f64::from(h))
    );
    let highlight = look.highlight.as_deref().map(ass_override_color);
    for caption in track.captions() {
        let layout = layout(caption, &look);
        for span in &layout.spans {
            let (start, end) = (ass_time(span.start), ass_time(span.end));
            // Rounded to centiseconds, a very short word can vanish; the next one takes over.
            if start == end {
                continue;
            }
            let mut text = position.clone();
            let mut index = 0;
            for (l, line) in layout.lines.iter().enumerate() {
                if l > 0 {
                    text.push_str("\\N");
                }
                for (i, word) in line.iter().enumerate() {
                    if i > 0 {
                        text.push(' ');
                    }
                    match (&highlight, span.word) {
                        (Some(c), Some(spoken)) if spoken == index => {
                            let _ = write!(text, "{{{c}}}{}{{\\r}}", escape(word));
                        }
                        _ => text.push_str(&escape(word)),
                    }
                    index += 1;
                }
            }
            let _ = writeln!(out, "Dialogue: 0,{start},{end},Default,,0,0,0,,{text}");
        }
    }
    out
}

/// The family name a script names for a style: the font asset's (`font_name` gives it), else
/// the installed family, else Arial, which libass replaces with the computer's default where it
/// has no Arial.
pub(crate) fn family(
    font: Option<&str>,
    installed: Option<&str>,
    font_name: &dyn Fn(&str) -> String,
) -> String {
    match (font, installed) {
        (Some(id), _) => font_name(id),
        (None, Some(name)) => name.to_owned(),
        (None, None) => "Arial".to_owned(),
    }
}

/// `#RRGGBB` or `#RRGGBBAA` as ASS writes colors: `&HAABBGGRR`, where `AA` is transparency
/// (00 opaque). Anything else is white.
pub fn ass_color(color: &str) -> String {
    let hex = color.trim_start_matches('#');
    let byte = |i: usize| u8::from_str_radix(hex.get(i..i + 2).unwrap_or("FF"), 16).unwrap_or(255);
    let alpha = if hex.len() == 8 { byte(6) } else { 255 };
    format!(
        "&H{:02X}{:02X}{:02X}{:02X}",
        255 - alpha,
        byte(4),
        byte(2),
        byte(0)
    )
}

/// Override tags that set the fill color: `\1c&HBBGGRR&`, and `\1a&HAA&` when the color has
/// transparency, since `\1c` takes no alpha.
pub(crate) fn ass_override_color(color: &str) -> String {
    let full = ass_color(color);
    let (alpha, bgr) = full["&H".len()..].split_at(2);
    if color.trim_start_matches('#').len() == 8 {
        format!("\\1c&H{bgr}&\\1a&H{alpha}&")
    } else {
        format!("\\1c&H{bgr}&")
    }
}

/// `h:mm:ss.cc`, rounded to the centisecond.
pub(crate) fn ass_time(t: f64) -> String {
    let cs = (t.max(0.0) * 100.0).round() as u64;
    format!(
        "{}:{:02}:{:02}.{:02}",
        cs / 360_000,
        cs / 6000 % 60,
        cs / 100 % 60,
        cs % 100
    )
}

/// A number without a needless `.0`.
pub(crate) fn number(x: f64) -> String {
    let rounded = (x * 100.0).round() / 100.0;
    if rounded.fract() == 0.0 {
        format!("{}", rounded as i64)
    } else {
        format!("{rounded}")
    }
}

/// Text that ASS shows as written: braces would start tags, and a backslash an escape.
pub(crate) fn escape(word: &str) -> String {
    word.replace('\\', "\u{29F5}")
        .replace('{', "(")
        .replace('}', ")")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Word;

    fn caption(text: &str, words: Option<Vec<(&str, f64, f64)>>) -> Caption {
        Caption {
            id: "s_1".into(),
            start: 1.0,
            end: 3.0,
            text: text.into(),
            words: words.map(|ws| {
                ws.into_iter()
                    .map(|(t, s, e)| Word {
                        text: t.into(),
                        start: s,
                        end: e,
                        extra: Extra::new(),
                    })
                    .collect()
            }),
            clip: None,
            extra: Extra::new(),
        }
    }

    fn look(max_chars: Option<usize>, highlight: bool) -> Look {
        Look {
            font: None,
            family: None,
            size: 64.0,
            color: "#FFFFFF".into(),
            highlight: highlight.then(|| "#FFD400".to_owned()),
            outline: 0.0,
            y: 0.8,
            caption_box: None,
            uppercase: false,
            max_chars,
            language: None,
        }
    }

    #[test]
    fn a_highlight_keeps_its_transparency() {
        assert_eq!(ass_override_color("#FFD400"), "\\1c&H00D4FF&");
        assert_eq!(ass_override_color("#FFD40080"), "\\1c&H00D4FF&\\1a&H7F&");
    }

    #[test]
    fn capitals_follow_the_language() {
        assert_eq!(
            uppercase("istanbul ikinci ılık", Some("tr")),
            "İSTANBUL İKİNCİ ILIK"
        );
        assert_eq!(uppercase("bir iki", Some("az-Latn-AZ")), "BİR İKİ");
        assert_eq!(uppercase("this is it", Some("en")), "THIS IS IT");
        assert_eq!(uppercase("straße", None), "STRASSE");
    }

    #[test]
    fn lines_break_between_words() {
        let c = caption("one two three four five", None);
        let l = layout(&c, &look(Some(9), true));
        assert_eq!(
            l.lines,
            [vec!["one", "two"], vec!["three"], vec!["four", "five"]]
        );
        // Without per-word times there is nothing to highlight.
        assert_eq!(
            l.spans,
            [Span {
                start: 1.0,
                end: 3.0,
                word: None
            }]
        );
    }

    #[test]
    fn a_generated_two_line_caption_keeps_its_line_break_without_max_chars() {
        let c = caption(
            "Here we\ngo again",
            Some(vec![
                ("Here", 1.0, 1.2),
                ("we", 1.2, 1.4),
                ("go", 1.4, 1.6),
                ("again", 1.6, 2.0),
            ]),
        );
        let l = layout(&c, &look(None, true));
        assert_eq!(l.lines, [vec!["Here", "we"], vec!["go", "again"]]);
        // The spans still count words over all lines.
        assert_eq!(l.spans.iter().filter_map(|s| s.word).max(), Some(3));
    }

    #[test]
    fn words_that_do_not_spell_the_text_lines_stay_one_paragraph() {
        let words = Some(vec![
            ("Hi", 1.2, 1.5),
            ("there", 1.6, 2.0),
            ("you", 2.1, 2.4),
        ]);
        let one_line = caption("Hi there you", words.clone());
        assert_eq!(
            layout(&one_line, &look(None, true)).lines,
            [vec!["Hi", "there", "you"]]
        );
        let edited = caption("Hello\nthere you", words);
        assert_eq!(
            layout(&edited, &look(None, true)).lines,
            [vec!["Hi", "there", "you"]]
        );
    }

    #[test]
    fn a_span_for_each_word_at_its_own_time() {
        let c = caption(
            "Hi there you",
            Some(vec![
                ("Hi", 1.2, 1.5),
                ("there", 1.6, 2.0),
                ("you", 2.1, 2.4),
            ]),
        );
        let l = layout(&c, &look(None, true));
        let spans: Vec<(f64, f64, Option<usize>)> =
            l.spans.iter().map(|s| (s.start, s.end, s.word)).collect();
        assert_eq!(
            spans,
            [
                (1.0, 1.2, None),
                (1.2, 1.6, Some(0)),
                (1.6, 2.1, Some(1)),
                (2.1, 3.0, Some(2))
            ]
        );
    }

    #[test]
    fn ass_colors_are_blue_green_red_with_transparency() {
        assert_eq!(ass_color("#FFD400"), "&H0000D4FF");
        assert_eq!(ass_color("#000000B3"), "&H4C000000");
        assert_eq!(ass_time(3723.456), "1:02:03.46");
    }
}
