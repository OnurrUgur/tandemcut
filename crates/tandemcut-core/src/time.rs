//! Times for people and agents: `62.5`, `1:02.5` and `1:01:02.5` are all accepted, and times are
//! printed as `m:ss.mmm` (with hours only when needed), which people and agents read faster than
//! plain seconds. The project file itself always stores seconds as numbers.

use std::fmt;

/// Why a time could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeError {
    input: String,
    reason: &'static str,
}

impl fmt::Display for TimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid time {:?}: {}. Use seconds (62.5) or minutes:seconds (1:02.5), \
             optionally with hours (1:01:02.5)",
            self.input, self.reason
        )
    }
}

impl std::error::Error for TimeError {}

/// Reads a time in seconds from `62.5`, `62`, `1:02.5`, `1:02`, `01:02.500` or `1:01:02.5`.
///
/// Negative times, empty strings and anything else are rejected with a message that says what
/// went wrong and which forms are accepted.
pub fn parse_time(input: &str) -> Result<f64, TimeError> {
    let err = |reason| TimeError {
        input: input.to_owned(),
        reason,
    };
    let s = input.trim();
    if s.is_empty() {
        return Err(err("it is empty"));
    }
    if s.starts_with('-') {
        return Err(err("times cannot be negative"));
    }

    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() > 3 {
        return Err(err("too many ':' separators"));
    }
    let (whole, last) = parts.split_at(parts.len() - 1);
    let seconds = parse_number(last[0]).ok_or_else(|| err("the seconds are not a number"))?;

    let mut total = 0.0;
    for (i, part) in whole.iter().enumerate() {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(err("hours and minutes must be whole numbers"));
        }
        let value: f64 = part
            .parse::<u64>()
            .map_err(|_| err("the number is too large"))? as f64;
        // Minutes after hours must be below 60 (`1:75:00` is a typo, not 2:15:00).
        if i > 0 && value >= 60.0 {
            return Err(err("minutes must be below 60"));
        }
        total = total * 60.0 + value;
    }
    if !whole.is_empty() {
        // `1:2` is a typo for `1:02` or `1:20`, so seconds after minutes need two digits.
        let int = last[0].split('.').next().unwrap_or("");
        if int.len() != 2 {
            return Err(err("seconds after minutes need two digits, as in 1:02"));
        }
        if seconds >= 60.0 {
            return Err(err("seconds must be below 60 when minutes are given"));
        }
    }
    let total = total * 60.0 + seconds;
    if !total.is_finite() {
        return Err(err("the number is too large"));
    }
    Ok(total)
}

/// Parses a plain decimal like `2`, `2.5`, `02.500` or `.5`. Rejects signs, exponents and `NaN`,
/// which `f64::from_str` would accept.
fn parse_number(s: &str) -> Option<f64> {
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    let digits = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
    if (int.is_empty() && frac.is_empty()) || !digits(int) || !digits(frac) {
        return None;
    }
    if s.ends_with('.') {
        return None;
    }
    s.parse().ok()
}

/// The largest time printed as `h:mm:ss.mmm`: about 31,700 years, far below where milliseconds
/// would overflow `u64` or lose precision.
const MAX_FORMATTED: f64 = 1e12;

/// Prints seconds as `m:ss.mmm` (`62.5` → `1:02.500`), or `h:mm:ss.mmm` from one hour on.
/// Rounds to the nearest millisecond. Negative, non-finite or absurdly large input (beyond
/// [`MAX_FORMATTED`]) is printed as plain seconds, because it is not a usable time and should
/// stand out rather than be clamped to a wrong value.
pub fn format_time(seconds: f64) -> String {
    if seconds > MAX_FORMATTED && seconds.is_finite() {
        return format!("{seconds:e}");
    }
    if !seconds.is_finite() || seconds < 0.0 {
        return format!("{seconds}");
    }
    let total_ms = (seconds * 1000.0).round() as u64;
    let ms = total_ms % 1000;
    let total_s = total_ms / 1000;
    let s = total_s % 60;
    let total_m = total_s / 60;
    let m = total_m % 60;
    let h = total_m / 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}.{ms:03}")
    } else {
        format!("{total_m}:{s:02}.{ms:03}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_accepted_forms() {
        let cases = [
            ("62.5", 62.5),
            ("62", 62.0),
            ("1:02.5", 62.5),
            ("1:02", 62.0),
            ("01:02.500", 62.5),
            ("1:01:02.5", 3662.5),
            ("0", 0.0),
            ("0:00.000", 0.0),
            (".5", 0.5),
            ("  1:02  ", 62.0),
            ("1:02:03", 3723.0),
            ("75:00", 4500.0),
        ];
        for (input, want) in cases {
            assert_eq!(parse_time(input), Ok(want), "input {input:?}");
        }
    }

    #[test]
    fn rejects_bad_input() {
        let cases = [
            ("", "it is empty"),
            ("   ", "it is empty"),
            ("-1", "times cannot be negative"),
            ("-0:01", "times cannot be negative"),
            ("abc", "the seconds are not a number"),
            ("1:2:3:4", "too many ':' separators"),
            ("1:", "the seconds are not a number"),
            (":30", "hours and minutes must be whole numbers"),
            ("1.5:00", "hours and minutes must be whole numbers"),
            ("1:75:00", "minutes must be below 60"),
            ("1:60", "seconds must be below 60 when minutes are given"),
            ("1e3", "the seconds are not a number"),
            ("NaN", "the seconds are not a number"),
            ("inf", "the seconds are not a number"),
            ("+5", "the seconds are not a number"),
            ("5.", "the seconds are not a number"),
            ("1:0x", "the seconds are not a number"),
            ("1:2", "seconds after minutes need two digits, as in 1:02"),
            ("1:2.5", "seconds after minutes need two digits, as in 1:02"),
            ("1:002", "seconds after minutes need two digits, as in 1:02"),
            ("1:.5", "seconds after minutes need two digits, as in 1:02"),
        ];
        for (input, reason) in cases {
            let err = parse_time(input).expect_err(input);
            assert_eq!(err.reason, reason, "input {input:?}");
        }
    }

    #[test]
    fn error_message_is_helpful() {
        let msg = parse_time("abc").unwrap_err().to_string();
        assert!(msg.contains("\"abc\""), "{msg}");
        assert!(msg.contains("1:02.5"), "{msg}");
    }

    #[test]
    fn formats_times() {
        let cases = [
            (0.0, "0:00.000"),
            (62.5, "1:02.500"),
            (59.9995, "1:00.000"),
            (0.0004, "0:00.000"),
            (3599.999, "59:59.999"),
            (3600.0, "1:00:00.000"),
            (3662.5, "1:01:02.500"),
            (36000.0, "10:00:00.000"),
        ];
        for (input, want) in cases {
            assert_eq!(format_time(input), want, "input {input}");
        }
    }

    #[test]
    fn invalid_values_are_printed_plainly() {
        assert_eq!(format_time(-1.5), "-1.5");
        assert_eq!(format_time(f64::NAN), "NaN");
        assert_eq!(format_time(1e300), "1e300");
        assert_eq!(format_time(f64::MAX), "1.7976931348623157e308");
    }

    #[test]
    fn round_trips_random_values() {
        // A small fixed-seed generator so the test needs no dependency and is repeatable.
        let mut state: u64 = 0x2545_F491_4F6C_DD1D;
        for _ in 0..1000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let ms = state % 20_000_000; // up to about 5.5 hours
            let seconds = ms as f64 / 1000.0;
            let text = format_time(seconds);
            let back = parse_time(&text).unwrap_or_else(|e| panic!("{text}: {e}"));
            assert!(
                (back - seconds).abs() < 1e-9,
                "{seconds} -> {text} -> {back}"
            );
            assert_eq!(format_time(back), text);
        }
    }
}
