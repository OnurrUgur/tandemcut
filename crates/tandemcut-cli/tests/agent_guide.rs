//! The agent guide (#20): `docs/agent-guide.md` and its skill copy `skills/tandemcut/SKILL.md` say
//! the same thing, every command they show exists with the options they give it, and the list of
//! operations they show applies.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &str) -> String {
    std::fs::read_to_string(repo().join(path)).unwrap()
}

/// Everything from the first `## ` heading on: the part the two files share.
fn sections(text: &str) -> &str {
    let start = text.find("\n## ").expect("a section heading");
    &text[start + 1..]
}

fn tandemcut(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .args(args)
        .current_dir(dir)
        .env("TANDEMCUT_ACTOR", "agent:guide-test")
        .env_remove("TANDEMCUT_SESSION")
        .output()
        .unwrap()
}

/// The `tandemcut …` commands in the guide: the lines of its `sh` blocks and its inline code
/// spans, without their comments.
fn commands(guide: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut in_sh = false;
    for line in guide.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_sh = trimmed == "```sh";
            continue;
        }
        if in_sh {
            found.push(trimmed.split(" #").next().unwrap_or("").trim().to_string());
        } else {
            found.extend(line.split('`').skip(1).step_by(2).map(str::to_string));
        }
    }
    found.retain(|command| command.starts_with("tandemcut "));
    found
}

#[test]
fn the_skill_says_what_the_guide_says() {
    let guide = read("docs/agent-guide.md");
    let skill = read("skills/tandemcut/SKILL.md");
    assert!(
        skill.starts_with("---\nname: tandemcut\ndescription: "),
        "the skill starts with its front matter"
    );
    assert_eq!(
        sections(&skill),
        sections(&guide),
        "skills/tandemcut/SKILL.md must repeat docs/agent-guide.md from its first section on"
    );
}

#[test]
fn every_command_in_the_guide_exists() {
    let guide = read("docs/agent-guide.md");
    let commands = commands(&guide);
    assert!(commands.len() > 15, "found only {commands:?}");
    for command in commands {
        // The subcommand path: the words up to the first option, argument or placeholder.
        let words: Vec<&str> = command
            .split_whitespace()
            .skip(1)
            .take_while(|word| word.chars().all(|c| c.is_ascii_lowercase() || c == '-'))
            .take_while(|word| !word.starts_with('-'))
            .collect();
        let mut args = words.clone();
        args.push("--help");
        let out = tandemcut(&repo(), &args);
        assert!(
            out.status.success(),
            "`{command}`: `tandemcut {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        let help = String::from_utf8_lossy(&out.stdout);
        for option in command.split_whitespace().filter(|w| w.starts_with("--")) {
            assert!(
                help.contains(option),
                "`{command}`: `tandemcut {}` has no {option}",
                words.join(" ")
            );
        }
    }
}

#[test]
fn the_cut_in_the_guide_applies() {
    let dir = std::env::temp_dir().join(format!("tandemcut-guide-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let guide = read("docs/agent-guide.md");
    let block = guide
        .split("```json\n")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("the guide shows a list of operations");
    std::fs::write(dir.join("cut.json"), block).unwrap();
    let setup = r#"[
      {"op": "add_track", "args": {"track": {"id": "t_main", "kind": "video"}}},
      {"op": "add_track", "args": {"track": {"id": "t_subs", "kind": "subtitle"}}},
      {"op": "add_asset", "args": {"asset": {"id": "a_take", "kind": "video", "path": "take.mp4"}}},
      {"op": "add_clip", "args": {"track": "t_main",
        "clip": {"id": "c_1", "asset": "a_take", "start": 0, "in": 0, "out": 20}}},
      {"op": "add_caption", "args": {"track": "t_subs",
        "caption": {"start": 5, "end": 8, "text": "an old caption"}}}
    ]"#;
    std::fs::write(dir.join("setup.json"), setup).unwrap();

    assert!(tandemcut(&dir, &["new", "talk"]).status.success());
    assert!(tandemcut(&dir, &["apply", "setup.json"]).status.success());
    let out = tandemcut(&dir, &["apply", "cut.json", "--json"]);
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let out = tandemcut(&dir, &["summary", "--json"]);
    let summary: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let clips = summary["tracks"][0]["clips"].as_array().unwrap();
    let spans: Vec<(f64, f64)> = clips
        .iter()
        .map(|clip| {
            (
                clip["start"].as_f64().unwrap(),
                clip["end"].as_f64().unwrap(),
            )
        })
        .collect();
    assert_eq!(spans.len(), 2, "{summary}");
    assert_eq!(spans[0].0, 0.0);
    assert!(
        (spans[0].1 - spans[1].0).abs() < 1e-9,
        "the clips are back to back: {spans:?}"
    );
    let captions = &summary["tracks"][1]["captions"];
    assert_eq!(
        captions["count"], 2,
        "the cut replaces the captions: {summary}"
    );
    assert!(captions["end"].as_f64().unwrap() <= spans[1].1);
    let _ = std::fs::remove_dir_all(&dir);
}
