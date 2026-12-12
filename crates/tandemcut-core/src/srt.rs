//! SubRip (`.srt`) subtitles: a tolerant reader and a plain writer (issue #17).
//!
//! The reader accepts what real files contain: a UTF-8 byte order mark, CRLF or LF line ends, a
//! missing final blank line, `.` or `,` before the milliseconds, extra blank lines, position
//! hints after the end time, and simple HTML tags (`<i>`, `<b>`, `<font ...>`), which it removes.
//! Text on several lines stays on several lines (`\n`). The writer produces the common form, so a
//! clean file read and written again is unchanged.

use std::fmt;

/// One subtitle: times in seconds and its text. Subtitles from `.srt` have no word timings.
#[derive(Debug, Clone, PartialEq)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// Why a `.srt` file could not be read, with the line it happened on (from 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrtError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for SrtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for SrtError {}

/// Reads every cue of a `.srt` file.
pub fn parse(input: &str) -> Result<Vec<Cue>, SrtError> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let lines: Vec<&str> = input
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let mut cues = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim().is_empty() {
            i += 1;
            continue;
        }
        // The counter line is optional in practice; the timing line is what matters.
        let (timing_line, timing) = if lines[i].contains("-->") {
            (i, lines[i])
        } else if i + 1 < lines.len() && lines[i + 1].contains("-->") {
            (i + 1, lines[i + 1])
        } else {
            return Err(SrtError {
                line: i + 1,
                message: format!(
                    "expected a cue number or a timing line like `00:00:01,000 --> 00:00:02,500`, found {:?}",
                    lines[i]
                ),
            });
        };
        let (start, end) = parse_timing(timing).map_err(|message| SrtError {
            line: timing_line + 1,
            message,
        })?;
        i = timing_line + 1;
        let mut text_lines = Vec::new();
        while i < lines.len() && !lines[i].trim().is_empty() {
            text_lines.push(strip_tags(lines[i]));
            i += 1;
        }
        cues.push(Cue {
            start,
            end,
            text: text_lines.join("\n"),
        });
    }
    Ok(cues)
}

/// Writes cues as a `.srt` file: numbered from 1, `HH:MM:SS,mmm`, CRLF-free, a blank line after
/// each cue.
pub fn write(cues: &[Cue]) -> String {
    let mut out = String::new();
    for (n, cue) in cues.iter().enumerate() {
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            n + 1,
            format_time(cue.start),
            format_time(cue.end),
            cue.text
        ));
    }
    out
}

fn parse_timing(line: &str) -> Result<(f64, f64), String> {
    let (left, right) = line
        .split_once("-->")
        .ok_or_else(|| "missing `-->`".to_owned())?;
    // Some files put position hints after the end time: `... --> 00:00:02,500 X1:100 X2:200`.
    let right = right.split_whitespace().next().unwrap_or("");
    Ok((parse_time(left.trim())?, parse_time(right)?))
}

/// `HH:MM:SS,mmm` (also with `.`, and with fewer than three millisecond digits).
fn parse_time(s: &str) -> Result<f64, String> {
    let bad = || format!("{s:?} is not a time like 00:01:02,500");
    let (hms, ms) = match s.split_once([',', '.']) {
        Some((hms, ms)) => (hms, ms),
        None => (s, "0"),
    };
    let parts: Vec<&str> = hms.split(':').collect();
    if parts.len() != 3 || ms.is_empty() || ms.len() > 3 {
        return Err(bad());
    }
    let num = |p: &str| -> Result<u64, String> {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        p.parse().map_err(|_| bad())
    };
    let (h, m, sec) = (num(parts[0])?, num(parts[1])?, num(parts[2])?);
    if m >= 60 || sec >= 60 {
        return Err(bad());
    }
    // `5` after the comma means 500 ms, as in `00:00:01,5`.
    let millis = num(ms)? * 10u64.pow(3 - ms.len() as u32);
    let total_ms = ((h * 60 + m) * 60 + sec) * 1000 + millis;
    Ok(total_ms as f64 / 1000.0)
}

fn format_time(seconds: f64) -> String {
    let total_ms = (seconds.max(0.0) * 1000.0).round() as u64;
    let (h, rest) = (total_ms / 3_600_000, total_ms % 3_600_000);
    let (m, rest) = (rest / 60_000, rest % 60_000);
    let (s, ms) = (rest / 1000, rest % 1000);
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

/// Removes `<i>`, `</b>`, `<font color="red">` and the like; keeps a `<` that starts no tag.
fn strip_tags(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let is_tag = after
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '/');
        match (is_tag, after.find('>')) {
            (true, Some(close)) => rest = &after[close + 1..],
            _ => {
                out.push('<');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(parse_time("00:01:02,500"), Ok(62.5));
        assert_eq!(parse_time("01:00:00.004"), Ok(3600.004));
        assert_eq!(parse_time("00:00:01,5"), Ok(1.5));
        assert!(parse_time("00:61:00,000").is_err());
        assert!(parse_time("1:02,500").is_err());
        assert_eq!(format_time(3723.0456), "01:02:03,046");
    }

    #[test]
    fn tags() {
        assert_eq!(strip_tags("<i>Hi</i> <b>there</b>"), "Hi there");
        assert_eq!(strip_tags("<font color=\"red\">red</font>"), "red");
        assert_eq!(strip_tags("1 < 2 and <3"), "1 < 2 and <3");
    }
}
