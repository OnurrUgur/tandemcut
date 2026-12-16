//! Project format tests: round trips, unknown fields, the checked-in schema and every validation
//! rule (one failing fixture per rule in `tests/fixtures/invalid/`).

use std::fs;
use std::path::{Path, PathBuf};

use tandemcut_core::{
    Marker, Preset, Project, content_hash, parse, to_canonical_string, unused_fields, validate,
};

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
fn schema_link_is_kept_and_written_first() {
    let text = r#"{"tandemcut":"0.1","rev":0,"$schema":"./my.schema.json",
        "settings":{"width":1080,"height":1920,"fps":30},"assets":[],"tracks":[]}"#;
    let project = parse(text).unwrap();
    assert_eq!(project.schema.as_deref(), Some("./my.schema.json"));
    assert!(
        to_canonical_string(&project)
            .starts_with("{\n  \"$schema\": \"./my.schema.json\",\n  \"tandemcut\""),
        "{}",
        to_canonical_string(&project)
    );
    assert_eq!(validate(&project), vec![]);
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

#[test]
fn nan_is_a_problem_not_a_pass() {
    let project = Project::new(Preset::Vertical, f64::NAN);
    let issues = validate(&project);
    assert!(
        issues
            .iter()
            .any(|i| i.path == "$.settings.fps" && i.code == "OUT_OF_RANGE"),
        "{issues:?}"
    );

    let mut value: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/valid/minimal.json")).unwrap();
    value["markers"] = serde_json::json!([{ "id": "m_1", "time": 1 }]);
    let mut project: Project = serde_json::from_value(value).unwrap();
    project.markers.as_mut().unwrap()[0].time = f64::NAN;
    assert!(validate(&project).iter().any(|i| i.code == "OUT_OF_RANGE"));
}

/// Computed times (`start + (t - in)`) must survive save → load → save with the same bytes and
/// the same `head`; otherwise a tool's own save would look like a direct edit.
#[test]
fn any_float_survives_a_round_trip() {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut project = Project::new(Preset::Vertical, 30.0);
    let mut markers = Vec::new();
    for i in 0..2000 {
        // Mix of "nice" decimals, sums of them, and arbitrary bit patterns in a sane range.
        let time = match i % 3 {
            0 => (next() % 1_000_000) as f64 / 1000.0,
            1 => 467.59 + (next() % 1000) as f64 * 0.001 - 0.000_000_000_03,
            _ => f64::from_bits(next() >> 12 | 0x4000_0000_0000_0000) % 10_000.0,
        };
        markers.push(Marker {
            id: format!("m_{i}"),
            time,
            label: None,
            extra: Default::default(),
        });
    }
    for t in [467.590_000_000_000_03, 500.400_999_999_999_95] {
        markers.push(Marker {
            id: format!("m_{}", markers.len()),
            time: t,
            label: None,
            extra: Default::default(),
        });
    }
    project.markers = Some(markers);
    project.head = Some(content_hash(&project));

    let first = to_canonical_string(&project);
    let loaded = parse(&first).unwrap();
    for (a, b) in project.markers().iter().zip(loaded.markers()) {
        assert_eq!(
            a.time.to_bits(),
            b.time.to_bits(),
            "{} changed on load",
            a.time
        );
    }
    assert_eq!(to_canonical_string(&loaded), first);
    assert_eq!(content_hash(&loaded), project.head.clone().unwrap());
}

/// Agents often write whole numbers as `17.0`; integer fields accept them and the file is written
/// back without `.0` (#53).
#[test]
fn whole_number_floats_are_read_as_integers() {
    let text = r#"{"tandemcut":"0.1","rev":17.0,
        "settings":{"width":1080.0,"height":1920,"fps":30.0,"sample_rate":48000.0},
        "assets":[],"tracks":[],"zz_note":2.0}"#;
    let project = parse(text).unwrap();
    assert_eq!(project.rev, 17);
    assert_eq!(project.settings.width, 1080);
    assert_eq!(project.settings.sample_rate, Some(48_000));
    let written = to_canonical_string(&project);
    assert!(written.contains("\"rev\": 17,"), "{written}");
    assert!(written.contains("\"width\": 1080,"), "{written}");
    assert!(written.contains("\"zz_note\": 2\n"), "{written}");
    assert!(!written.contains(".0"), "{written}");

    // A fraction is still refused where a whole number is needed.
    let err = parse(&text.replace("17.0", "17.5")).unwrap_err();
    assert_eq!(err.to_issue().path, "$.rev");
}

#[test]
fn an_absurd_fps_is_reported_short() {
    let issues = validate(&Project::new(Preset::Square, 1e300));
    assert_eq!(
        issues[0].message,
        "fps must be above 0 and at most 240, got 1e300"
    );
}

/// Each caption-only style field on a title is listed once, with its path and advice, in the
/// table's order; on a subtitle track the same fields are not; `clips` limits the list (#150).
#[test]
fn caption_only_style_fields_are_unused_on_titles_only() {
    let caption_only = serde_json::json!({
        "font": "a_font", "y": 0.2, "box": {"color": "#000000"}, "uppercase": true,
        "highlight": "#FFFF00", "max_chars": 20
    });
    let mut value: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/valid/minimal.json")).unwrap();
    value["tracks"][1]["clips"][0]["style"] = caption_only.clone();
    value["tracks"][2]["style"] = caption_only;
    let project: Project = serde_json::from_value(value).unwrap();
    assert_eq!(validate(&project), [], "still valid");

    let unused = unused_fields(&project, None);
    let paths: Vec<&str> = unused.iter().map(|i| i.path.as_str()).collect();
    assert_eq!(
        paths,
        ["y", "box", "uppercase", "highlight", "max_chars"]
            .map(|f| format!("$.tracks[1].clips[0].style.{f}"))
    );
    assert!(
        unused.iter().all(|i| i.code == "UNUSED_FIELD"),
        "{unused:?}"
    );
    assert_eq!(
        unused[1].message,
        "text clip c_3: style.box is for subtitle tracks and does nothing here; a text clip has no box"
    );
    assert_eq!(
        unused[3].message,
        "text clip c_3: style.highlight is for subtitle tracks and does nothing here; it colors \
         the spoken word of a caption"
    );

    assert_eq!(unused_fields(&project, Some(&["c_3".to_owned()])).len(), 5);
    assert_eq!(unused_fields(&project, Some(&["c_1".to_owned()])), []);
}

/// #145: the upper bounds sit exactly at 4 × the output height for `size`, the text size for
/// `outline` (the default size when `size` is not set) and 20 for `scale`. Values at a bound are
/// valid; values just past it are not.
#[test]
fn style_and_scale_bounds_are_inclusive() {
    let base: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/invalid/opacity-out-of-range.json")).unwrap();
    let check = |edit: &dyn Fn(&mut serde_json::Value), want: Option<&str>| {
        let mut value = base.clone();
        value["tracks"][0]["clips"][0]
            .as_object_mut()
            .unwrap()
            .remove("opacity");
        edit(&mut value);
        let project: Project = serde_json::from_value(value).unwrap();
        let paths: Vec<String> = validate(&project).into_iter().map(|i| i.path).collect();
        match want {
            None => assert!(paths.is_empty(), "{paths:?}"),
            Some(path) => assert_eq!(paths, [path]),
        }
    };
    let text = "$.tracks[1].clips[0].style";
    let subs = "$.tracks[2].style";
    // Output height 1920: size at most 7680.
    check(
        &|v| v["tracks"][1]["clips"][0]["style"]["size"] = 7680.into(),
        None,
    );
    check(
        &|v| v["tracks"][1]["clips"][0]["style"]["size"] = 7680.5.into(),
        Some(&format!("{text}.size")),
    );
    check(&|v| v["tracks"][2]["style"]["size"] = 7680.into(), None);
    check(
        &|v| v["tracks"][2]["style"]["size"] = 7681.into(),
        Some(&format!("{subs}.size")),
    );
    // Without a size, outline is held to the default size: 96 for titles, 64 for captions.
    check(
        &|v| v["tracks"][1]["clips"][0]["style"]["outline"] = 96.into(),
        None,
    );
    check(
        &|v| v["tracks"][1]["clips"][0]["style"]["outline"] = 96.5.into(),
        Some(&format!("{text}.outline")),
    );
    check(&|v| v["tracks"][2]["style"]["outline"] = 64.into(), None);
    check(
        &|v| v["tracks"][2]["style"]["outline"] = 65.into(),
        Some(&format!("{subs}.outline")),
    );
    // With a size, the outline goes up to it.
    check(
        &|v| {
            v["tracks"][2]["style"]["size"] = 200.into();
            v["tracks"][2]["style"]["outline"] = 200.into();
        },
        None,
    );
    check(
        &|v| v["tracks"][0]["clips"][0]["transform"] = serde_json::json!({ "scale": 20 }),
        None,
    );
    check(
        &|v| v["tracks"][0]["clips"][0]["transform"] = serde_json::json!({ "scale": 20.01 }),
        Some("$.tracks[0].clips[0].transform.scale"),
    );
    // On a text clip, size × scale is held to the same 7680: scale multiplies the text size.
    let scaled = "$.tracks[1].clips[0].transform.scale";
    check(
        &|v| {
            v["tracks"][1]["clips"][0]["style"]["size"] = 768.into();
            v["tracks"][1]["clips"][0]["transform"] = serde_json::json!({ "scale": 10 });
        },
        None,
    );
    check(
        &|v| {
            v["tracks"][1]["clips"][0]["style"]["size"] = 768.into();
            v["tracks"][1]["clips"][0]["transform"] = serde_json::json!({ "scale": 10.01 });
        },
        Some(scaled),
    );
    check(
        &|v| {
            v["tracks"][1]["clips"][0]["style"]["size"] = 7680.into();
            v["tracks"][1]["clips"][0]["transform"] = serde_json::json!({ "scale": 1.01 });
        },
        Some(scaled),
    );
    // A size already past its own limit is reported once, on size.
    check(
        &|v| {
            v["tracks"][1]["clips"][0]["style"]["size"] = 7681.into();
            v["tracks"][1]["clips"][0]["transform"] = serde_json::json!({ "scale": 2 });
        },
        Some(&format!("{text}.size")),
    );
    // Without a size, the default 96 counts: 96 × 20 is well inside.
    check(
        &|v| {
            v["tracks"][1]["clips"][0]["style"]
                .as_object_mut()
                .unwrap()
                .remove("size");
            v["tracks"][1]["clips"][0]["transform"] = serde_json::json!({ "scale": 20 });
        },
        None,
    );
}

/// #145: huge values in these messages are written short (`1e300`), not digit by digit.
#[test]
fn style_and_scale_messages_write_huge_numbers_short() {
    let mut value: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/invalid/opacity-out-of-range.json")).unwrap();
    value["tracks"][0]["clips"][0]
        .as_object_mut()
        .unwrap()
        .remove("opacity");
    value["tracks"][0]["clips"][0]["transform"] = serde_json::json!({ "scale": 1e300 });
    value["tracks"][1]["clips"][0]["style"]["size"] = 1e300.into();
    value["tracks"][2]["style"]["outline"] = 1e300.into();
    let project: Project = serde_json::from_value(value).unwrap();
    let messages: Vec<String> = validate(&project).into_iter().map(|i| i.message).collect();
    assert_eq!(
        messages,
        [
            "scale must be at most 20, got 1e300",
            "size must be at most 4 times the output height (7680 px), got 1e300",
            "outline must be at most the text size (64 px), got 1e300",
        ]
    );
}
