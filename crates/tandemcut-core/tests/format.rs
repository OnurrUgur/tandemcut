//! Project format tests: round trips, unknown fields, the checked-in schema and every validation
//! rule (one failing fixture per rule in `tests/fixtures/invalid/`).

use std::fs;
use std::path::{Path, PathBuf};

use tandemcut_core::{Preset, Project, content_hash, parse, to_canonical_string, validate};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// The JSON example in `docs/project-format.md`.
fn doc_example() -> String {
    let doc = fs::read_to_string(repo_root().join("docs/project-format.md")).unwrap();
    let start = doc.find("```json\n").expect("the doc has a JSON example") + "```json\n".len();
    let end = start + doc[start..].find("```").unwrap();
    doc[start..end].to_owned()
}

#[test]
fn doc_example_round_trips_byte_for_byte() {
    let text = doc_example();
    let project = parse(&text).unwrap();
    assert_eq!(to_canonical_string(&project), text);
}

#[test]
fn doc_example_is_valid_and_its_head_matches() {
    let project = parse(&doc_example()).unwrap();
    assert_eq!(validate(&project), vec![]);
    assert_eq!(
        project.head.as_deref(),
        Some(content_hash(&project).as_str())
    );
}

#[test]
fn unknown_fields_survive_at_every_level() {
    let text = fs::read_to_string(fixtures().join("valid/unknown-fields.json")).unwrap();
    let project = parse(&text).unwrap();
    assert_eq!(validate(&project), vec![]);
    let written = to_canonical_string(&project);
    // Same JSON, field for field. Known fields move before unknown ones (D16), so compare as
    // values, which ignores the order of object keys.
    let before: serde_json::Value = serde_json::from_str(&text).unwrap();
    let after: serde_json::Value = serde_json::from_str(&written).unwrap();
    assert_eq!(after, before);
    // Unknown fields keep their original order after the known ones.
    assert!(written.find("zz_project_note").unwrap() < written.find("future_field").unwrap());
    // And writing again gives the same bytes.
    assert_eq!(to_canonical_string(&parse(&written).unwrap()), written);
}

#[test]
fn absent_optional_fields_stay_absent() {
    let text = fs::read_to_string(fixtures().join("valid/minimal.json")).unwrap();
    let project = parse(&text).unwrap();
    assert_eq!(validate(&project), vec![]);
    // Nothing was added (no defaults written) and nothing lost.
    let before: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        to_canonical_string(&project),
        tandemcut_core::canonical::value_to_canonical_string(&before)
    );
}

#[test]
fn new_projects_are_valid() {
    for preset in [Preset::Vertical, Preset::Horizontal, Preset::Square] {
        let project = Project::new(preset, 30.0);
        assert_eq!(validate(&project), vec![]);
        assert_eq!(
            project.head.as_deref(),
            Some(content_hash(&project).as_str())
        );
        let text = to_canonical_string(&project);
        assert_eq!(parse(&text).unwrap(), project);
    }
}

#[test]
fn checked_in_schema_is_up_to_date() {
    let path = repo_root().join("schema/tandemcut-0.1.schema.json");
    let want = tandemcut_core::schema_string();
    if std::env::var_os("UPDATE_SCHEMA").is_some() {
        fs::write(&path, &want).unwrap();
    }
    let have = fs::read_to_string(&path).unwrap_or_default();
    assert!(
        have == want,
        "schema/tandemcut-0.1.schema.json is out of date. Run: UPDATE_SCHEMA=1 cargo test -p tandemcut-core --test format"
    );
}

/// Every `invalid/<name>.json` must fail with exactly the lines in `invalid/<name>.expected`.
/// Set `UPDATE_FIXTURES=1` to write the `.expected` files, then review the diff.
#[test]
fn every_invalid_fixture_fails_with_its_message() {
    let dir = fixtures().join("invalid");
    let mut names: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    names.sort();
    assert!(names.len() >= 30, "fixtures missing");
    let update = std::env::var_os("UPDATE_FIXTURES").is_some();
    let mut failures = Vec::new();
    for path in names {
        let text = fs::read_to_string(&path).unwrap();
        let issues = match parse(&text) {
            Ok(project) => validate(&project),
            Err(e) => vec![e.to_issue()],
        };
        let got: String = issues.iter().map(|i| format!("{i}\n")).collect();
        let expected_path = path.with_extension("expected");
        if update {
            fs::write(&expected_path, &got).unwrap();
        }
        let want = fs::read_to_string(&expected_path).unwrap_or_default();
        if got.is_empty() {
            failures.push(format!("{}: passed validation", path.display()));
        } else if got != want {
            failures.push(format!(
                "{}:\n--- expected\n{want}--- got\n{got}",
                path.display()
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
