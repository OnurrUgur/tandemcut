//! The one way a project file is written, so the same project always gives the same bytes and git
//! diffs stay small.
//!
//! - Known fields in their declared order, then unknown fields in their original order.
//! - Two-space indent and a trailing newline.
//! - An object or array that holds only plain values (no nested object or array) is written on one
//!   line, `{ "x": 0.5, "y": 0.15 }`, when that line fits in [`LINE_WIDTH`] characters, counting
//!   the indent, the key and a trailing comma. Characters, not bytes, so non-English text is not
//!   broken earlier than English. Everything else is one field or element per line.
//! - Numbers in their shortest form: a whole number is written without `.0` (`11`, not `11.0`).
//!
//! See decision D16 in `docs/decisions.md`.

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::model::Project;

/// Lines longer than this are broken up.
pub const LINE_WIDTH: usize = 100;

/// Writes a project in canonical form, with a trailing newline.
pub fn to_canonical_string(project: &Project) -> String {
    let value = serde_json::to_value(project).expect("a project always serializes to JSON");
    value_to_canonical_string(&value)
}

/// Writes any JSON value in canonical form, with a trailing newline.
pub fn value_to_canonical_string(value: &Value) -> String {
    layout(value, Width::Current)
}

fn layout(value: &Value, width: Width) -> String {
    let mut out = String::new();
    write_value(&mut out, value, width, 0, 0, 0);
    out.push('\n');
    out
}

/// How the width of a one-line object or array is counted.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Width {
    /// Characters, counting a trailing comma (#53).
    Current,
    /// Bytes, without the comma: the rule before #53. Only used to recognise `head` hashes that
    /// files written by earlier builds carry.
    Legacy,
}

/// The content hash stored in `head`: the first 16 hex characters of the SHA-256 of the canonical
/// file without its `head` field.
pub fn content_hash(project: &Project) -> String {
    hash(project, Width::Current)
}

/// Whether the project's `head` names its content: hashed under the current layout, or under the
/// layout before #53, which files written by earlier builds still carry until their next write.
pub fn head_matches(project: &Project) -> bool {
    head_names(project.head.as_deref(), project)
}

/// Whether `head` is the content hash of `project`, under either layout (see [`head_matches`]).
pub fn head_names(head: Option<&str>, project: &Project) -> bool {
    head.is_some_and(|head| head == content_hash(project) || head == hash(project, Width::Legacy))
}

/// Test hook: the file an earlier build (before #53) would have written for `project`, with its
/// `head`.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn legacy_file_for_tests(project: &Project) -> String {
    let mut project = project.clone();
    project.head = Some(hash(&project, Width::Legacy));
    let value = serde_json::to_value(&project).expect("a project always serializes to JSON");
    layout(&value, Width::Legacy)
}

fn hash(project: &Project, width: Width) -> String {
    let mut value = serde_json::to_value(project).expect("a project always serializes to JSON");
    if let Value::Object(map) = &mut value {
        map.shift_remove("head");
    }
    let digest = Sha256::digest(layout(&value, width).as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Writes whole-number floats as integers (`11.0` → `11`), as the canonical file does, so values
/// in the log read the same as in the project.
pub fn normalize_numbers(value: &mut Value) {
    match value {
        Value::Number(n) if !n.is_i64() && !n.is_u64() => {
            if let Some(f) = n.as_f64()
                && f.fract() == 0.0
                && f.abs() < 9.0e15
            {
                *value = Value::from(f as i64);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(normalize_numbers),
        Value::Object(map) => map.values_mut().for_each(normalize_numbers),
        _ => {}
    }
}

/// `prefix` is the number of characters already on the current line (indent and key); `tail` is
/// the number that will follow the value on the same line (1 for a comma).
fn write_value(
    out: &mut String,
    value: &Value,
    width: Width,
    indent: usize,
    prefix: usize,
    tail: usize,
) {
    let fits = |line: &str| match width {
        Width::Current => prefix + line.chars().count() + tail <= LINE_WIDTH,
        Width::Legacy => prefix + line.len() <= LINE_WIDTH,
    };
    let len = |key: &str| match width {
        Width::Current => key.chars().count(),
        Width::Legacy => key.len(),
    };
    match value {
        Value::Object(map) if map.is_empty() => out.push_str("{}"),
        Value::Array(items) if items.is_empty() => out.push_str("[]"),
        Value::Object(map) => {
            if let Some(line) = inline(value)
                && fits(&line)
            {
                out.push_str(&line);
                return;
            }
            out.push_str("{\n");
            let inner = indent + 2;
            for (i, (key, item)) in map.iter().enumerate() {
                push_indent(out, inner);
                let key = string(key);
                out.push_str(&key);
                out.push_str(": ");
                let comma = usize::from(i + 1 < map.len());
                write_value(out, item, width, inner, inner + len(&key) + 2, comma);
                if i + 1 < map.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, indent);
            out.push('}');
        }
        Value::Array(items) => {
            if let Some(line) = inline(value)
                && fits(&line)
            {
                out.push_str(&line);
                return;
            }
            out.push_str("[\n");
            let inner = indent + 2;
            for (i, item) in items.iter().enumerate() {
                push_indent(out, inner);
                let comma = usize::from(i + 1 < items.len());
                write_value(out, item, width, inner, inner, comma);
                if i + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, indent);
            out.push(']');
        }
        scalar => out.push_str(&scalar_to_string(scalar)),
    }
}

/// The one-line form of an object or array that holds only plain values, or `None`.
fn inline(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => {
            let mut parts = Vec::with_capacity(map.len());
            for (key, item) in map {
                if item.is_object() || item.is_array() {
                    return None;
                }
                parts.push(format!("{}: {}", string(key), scalar_to_string(item)));
            }
            Some(format!("{{ {} }}", parts.join(", ")))
        }
        Value::Array(items) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                if item.is_object() || item.is_array() {
                    return None;
                }
                parts.push(scalar_to_string(item));
            }
            Some(format!("[{}]", parts.join(", ")))
        }
        _ => None,
    }
}

fn scalar_to_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::String(s) => string(s),
        Value::Number(n) => {
            if let Some(f) = n.as_f64().filter(|_| n.is_f64()) {
                number(f)
            } else {
                n.to_string()
            }
        }
        Value::Object(_) | Value::Array(_) => unreachable!("not a scalar"),
    }
}

/// Shortest form that reads back as the same `f64`; whole numbers without a fraction.
fn number(f: f64) -> String {
    if f == 0.0 {
        return "0".to_owned();
    }
    if f.fract() == 0.0 && f.abs() < 1e15 {
        return format!("{f:.0}");
    }
    // Rust's `Display` for f64 prints the shortest digits that read back exactly.
    format!("{f}")
}

fn string(s: &str) -> String {
    serde_json::to_string(s).expect("a string always serializes")
}

fn push_indent(out: &mut String, n: usize) {
    out.extend(std::iter::repeat_n(' ', n));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_are_short() {
        assert_eq!(number(11.0), "11");
        assert_eq!(number(-0.0), "0");
        assert_eq!(number(0.3), "0.3");
        assert_eq!(number(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(number(26.7), "26.7");
        for f in [0.1, 1e-7, 123456.789, 1e20, 2.5e-12] {
            assert_eq!(number(f).parse::<f64>().unwrap(), f);
        }
    }

    #[test]
    fn small_flat_objects_stay_on_one_line() {
        let v = json!({ "a": { "x": 0.5, "y": 0.15 }, "b": [1, 2], "c": [{ "k": "v" }] });
        assert_eq!(
            value_to_canonical_string(&v),
            "{\n  \"a\": { \"x\": 0.5, \"y\": 0.15 },\n  \"b\": [1, 2],\n  \"c\": [\n    { \"k\": \"v\" }\n  ]\n}\n"
        );
    }

    #[test]
    fn long_lines_are_broken() {
        let long = "x".repeat(LINE_WIDTH);
        let v = json!({ "a": { "text": long } });
        let out = value_to_canonical_string(&v);
        assert!(out.contains("\"a\": {\n    \"text\""), "{out}");
    }

    /// The width counts characters and the trailing comma (#53).
    #[test]
    fn width_counts_characters_and_the_comma() {
        // `  "a": ` is 7 characters, so a 93-character value fills the line exactly.
        let fill = |text: &str, pad: usize| {
            let used = format!("{{ \"t\": \"{text}\" }}").chars().count();
            format!("{text}{}", "x".repeat(pad - used))
        };
        let last = fill("Şöğüç", 93);
        let v = json!({ "a": { "t": last } });
        assert!(
            value_to_canonical_string(&v).contains("\"a\": { \"t\""),
            "fits: Turkish counts as characters"
        );
        let v = json!({ "a": { "t": last }, "b": 1 });
        assert!(
            value_to_canonical_string(&v).contains("\"a\": {\n"),
            "one more for the comma breaks it"
        );
        let shorter = fill("Şöğüç", 92);
        let v = json!({ "a": { "t": shorter }, "b": 1 });
        assert!(
            value_to_canonical_string(&v).contains("\"a\": { \"t\""),
            "with the comma it fits"
        );
    }

    #[test]
    fn non_ascii_is_kept_as_is() {
        let v = json!({ "text": "Şimdi böyle kesiyorum" });
        assert!(value_to_canonical_string(&v).contains("Şimdi böyle kesiyorum"));
    }
}
