//! From recognized words to the captions of one clip (#15): source times become timeline times,
//! and words are grouped into captions. Pure logic, so `tandemcut transcribe` can be tested
//! without a speech model; `tandemcut-whisper` only produces the words.

use serde_json::Value;

use crate::caption::wrap;
use crate::model::{Caption, Clip, Extra, Settings, Track, Word};
use crate::ops::{Op, OpError};

/// A word as recognized, with times in seconds in the source file.
#[derive(Debug, Clone, PartialEq)]
pub struct SpokenWord {
    pub text: String,
    pub start: f64,
    /// `None` when the recognizer gives only a start: whisper.cpp's DTW times are starts.
    pub end: Option<f64>,
}

/// How words are grouped into captions.
#[derive(Debug, Clone, PartialEq)]
pub struct Rules {
    /// Characters per line, counted as characters, not bytes.
    pub max_chars: usize,
    pub max_lines: usize,
    /// Seconds. A shorter caption is held on screen longer, up to the next one.
    pub min_duration: f64,
    /// Seconds.
    pub max_duration: f64,
    /// A silence longer than this, in seconds, starts a new caption.
    pub max_pause: f64,
}

impl Rules {
    /// Two lines of 32 characters when the output is not wider than it is tall (vertical and
    /// square), 42 when it is; 1 to 3.5 seconds; a new caption after 300 ms of silence. A
    /// track's own `max_chars` wins, so the lines the renderer breaks match the ones made here.
    pub fn for_track(track: &Track, settings: &Settings) -> Rules {
        let wide = settings.width > settings.height;
        let style_chars = track.style.as_ref().and_then(|s| s.max_chars);
        Rules {
            max_chars: style_chars.map_or(if wide { 42 } else { 32 }, |n| n.max(1) as usize),
            max_lines: 2,
            min_duration: 1.0,
            max_duration: 3.5,
            max_pause: 0.3,
        }
    }
}

/// The `replace_captions` operation that puts `words`, recognized in `clip`'s source, on
/// `track` as captions. It covers exactly the clip's time range on the timeline, so captions
/// elsewhere on the track, and edits to them, stay as they are; no words clears the range.
pub fn captions_op(
    track: &Track,
    clip: &Clip,
    words: &[SpokenWord],
    settings: &Settings,
) -> Result<Op, OpError> {
    let (Some(_), Some(end)) = (clip.source_out, clip.end()) else {
        return Err(OpError::new(
            "BAD_ARGS",
            format!(
                "clip {} has no source range (in and out) to transcribe",
                clip.id
            ),
        ));
    };
    let captions = group(
        &on_timeline(words, clip),
        &Rules::for_track(track, settings),
        end,
    );
    let captions = captions
        .into_iter()
        .map(|caption| {
            let mut value = serde_json::to_value(caption).expect("a caption always serializes");
            // No `id`: the operation gives each caption the next free one.
            if let Some(map) = value.as_object_mut() {
                map.remove("id");
            }
            value
        })
        .collect();
    Ok(Op::ReplaceCaptions {
        track: track.id.clone(),
        captions: Value::Array(captions),
        from: Some(clip.start),
        to: Some(end),
    })
}

/// The words heard in the part of the source that `clip` uses, at their times on the timeline:
/// `clip.start + (t − in)`. A word is kept when its middle is in `[in, out)` and its times are
/// clamped to that range, so a word cut by the clip's edge is shown once, by the clip that holds
/// most of it. Words are trimmed, punctuation on its own joins the word before it, and a word
/// never runs into the next one, as the project format requires.
pub fn on_timeline(words: &[SpokenWord], clip: &Clip) -> Vec<Word> {
    let (Some(out), source_in) = (clip.source_out, clip.source_in.unwrap_or(0.0)) else {
        return Vec::new();
    };
    let mut cleaned: Vec<(String, f64, Option<f64>)> = Vec::new();
    let mut sorted: Vec<&SpokenWord> = words
        .iter()
        .filter(|w| w.start.is_finite() && !w.text.trim().is_empty())
        .collect();
    sorted.sort_by(|a, b| a.start.total_cmp(&b.start));
    for word in sorted {
        let text = word.text.trim();
        let end = word.end.filter(|e| e.is_finite());
        match cleaned.last_mut() {
            Some((last, _, last_end)) if !text.chars().any(char::is_alphanumeric) => {
                last.push_str(text);
                *last_end = match (*last_end, end) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
            }
            _ => cleaned.push((text.to_owned(), word.start, end)),
        }
    }
    let mut timed = Vec::with_capacity(cleaned.len());
    for (i, (text, start, end)) in cleaned.iter().enumerate() {
        let next = cleaned.get(i + 1).map_or(f64::INFINITY, |w| w.1);
        let end = end
            .unwrap_or_else(|| start + spoken_length(text))
            .min(next)
            .max(*start);
        let middle = (start + end) / 2.0;
        if middle < source_in || middle >= out {
            continue;
        }
        let at = |t: f64| clip.start + (t.clamp(source_in, out) - source_in);
        timed.push(Word {
            text: text.clone(),
            start: at(*start),
            end: at(end),
            extra: Extra::new(),
        });
    }
    timed
}

/// How long a word without an end time is taken to last: 80 ms a character, 0.2 to 1 s. An
/// estimate until the end times are measured (#11); the next word's start cuts it short anyway.
fn spoken_length(text: &str) -> f64 {
    (text.chars().count() as f64 * 0.08).clamp(0.2, 1.0)
}

/// Groups timeline words into captions by `rules`. A caption ends after a sentence (`.`, `!`,
/// `?`, `…`), after a comma, semicolon or colon once it has lasted `min_duration`, before a
/// silence longer than `max_pause`, and before a word that would make it longer than
/// `max_duration` or need more than `max_lines` lines. A short caption is held up to
/// `min_duration`, but never past the next caption or `until`. Captions have no `id`.
pub fn group(words: &[Word], rules: &Rules, until: f64) -> Vec<Caption> {
    let mut captions: Vec<Caption> = Vec::new();
    let mut current: Vec<Word> = Vec::new();
    for word in words {
        if let (Some(first), Some(last)) = (current.first(), current.last())
            // A caption that starts with this word too would have no room on screen.
            && word.start > first.start + 1e-6
            && (ends_sentence(&last.text)
                || (ends_clause(&last.text) && ms(last.end - first.start) >= ms(rules.min_duration))
                || ms(word.start - last.end) > ms(rules.max_pause)
                || ms(word.end - first.start) > ms(rules.max_duration)
                || lines(current.iter().chain([word]), rules.max_chars).len() > rules.max_lines)
        {
            captions.push(caption(std::mem::take(&mut current), rules));
        }
        current.push(word.clone());
    }
    if !current.is_empty() {
        captions.push(caption(current, rules));
    }
    for i in 0..captions.len() {
        let limit = captions
            .get(i + 1)
            .map_or(until, |next| next.start.min(until));
        let caption = &mut captions[i];
        if caption.end - caption.start < rules.min_duration {
            caption.end = (caption.start + rules.min_duration)
                .min(limit)
                .max(caption.end);
        }
    }
    captions
}

fn caption(words: Vec<Word>, rules: &Rules) -> Caption {
    let text = lines(words.iter(), rules.max_chars)
        .iter()
        .map(|line| line.join(" "))
        .collect::<Vec<_>>()
        .join("\n");
    Caption {
        id: String::new(),
        start: words[0].start,
        end: words.iter().map(|w| w.end).fold(words[0].end, f64::max),
        text,
        words: Some(words),
        extra: Extra::new(),
    }
}

/// The caption's words broken into lines, the same way the renderer breaks them.
fn lines<'a>(words: impl Iterator<Item = &'a Word>, max_chars: usize) -> Vec<Vec<String>> {
    wrap(words.map(|w| w.text.clone()).collect(), max_chars)
}

/// Whole milliseconds, so a pause of exactly 300 ms is not taken as longer through float noise.
fn ms(seconds: f64) -> i64 {
    (seconds * 1000.0).round() as i64
}

fn ends_sentence(text: &str) -> bool {
    matches!(last_mark(text), Some('.' | '!' | '?' | '…'))
}

fn ends_clause(text: &str) -> bool {
    matches!(last_mark(text), Some(',' | ';' | ':'))
}

/// The last character, past closing quotes and brackets: `"Hello."` ends a sentence.
fn last_mark(text: &str) -> Option<char> {
    text.chars()
        .rev()
        .find(|c| !matches!(c, '"' | '\'' | '”' | '’' | '»' | ')' | ']'))
}
