//! The MCP setup page (#126): every tool `docs/mcp-setup.md` names is one that `tandemcut mcp`
//! lists, every command it shows exists with the options it gives, and every error code it
//! explains is one the code gives.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

/// The options of `claude mcp add` the page uses, copied from `claude mcp add --help` of Claude
/// Code 2.1.347 and checked against it on 2026-12-15. Claude Code is not installed where the
/// tests run, so nothing here reads them from it: check them again when the page adds one.
const CLAUDE_OPTIONS: &[&str] = &["-s", "--scope", "-e", "--env"];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn page() -> String {
    std::fs::read_to_string(repo().join("docs/mcp-setup.md")).unwrap()
}

fn tandemcut(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .args(args)
        .current_dir(repo())
        .output()
        .unwrap()
}

/// The page's lines outside fenced blocks, and the lines of its `sh` blocks.
fn lines(page: &str) -> (Vec<&str>, Vec<&str>) {
    let (mut text, mut sh) = (Vec::new(), Vec::new());
    let mut fence: Option<&str> = None;
    for line in page.lines() {
        let trimmed = line.trim();
        if let Some(lang) = trimmed.strip_prefix("```") {
            fence = if fence.is_some() { None } else { Some(lang) };
            continue;
        }
        match fence {
            None => text.push(line),
            Some("sh") => sh.push(trimmed),
            Some(_) => {}
        }
    }
    (text, sh)
}

/// The inline code spans of one line.
fn spans(line: &str) -> impl Iterator<Item = &str> {
    line.split('`').skip(1).step_by(2)
}

/// `name` is written like a tool: lowercase words joined by `_`.
fn snake(name: &str) -> bool {
    name.contains('_')
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The tools the page names: every span of a `Tools:` line, every span written like a tool, and
/// the name of a call such as `undo {"session": "this"}`. Also how many `Tools:` lines it has.
fn named_tools(text: &[&str]) -> (Vec<String>, usize) {
    let (mut names, mut tools_lines) = (Vec::new(), 0);
    for line in text {
        let tools_line = line.trim_start().starts_with("Tools:");
        tools_lines += usize::from(tools_line);
        for span in spans(line) {
            if tools_line || snake(span) {
                names.push(span.to_owned());
            } else if let Some((name, _)) = span.split_once(" {")
                && name.chars().all(|c| c.is_ascii_lowercase() || c == '_')
            {
                names.push(name.to_owned());
            }
        }
    }
    (names, tools_lines)
}

/// The tools `tandemcut mcp` lists, asked over stdio as a client would.
fn listed_tools() -> Vec<String> {
    let dir = std::env::temp_dir().join(format!("tandemcut-mcp-setup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .arg("mcp")
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for message in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "setup-test", "version": "1"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    ] {
        writeln!(stdin, "{message}").unwrap();
    }
    // Read on a thread of its own, so a server that says nothing fails the test, not hangs it.
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let (send, answers) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in stdout.lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let listed = loop {
        let line = answers
            .recv_timeout(Duration::from_secs(60))
            .expect("tandemcut mcp answers tools/list");
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["id"] == 2 {
            break message;
        }
    };
    drop(stdin);
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
    listed["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("{listed}"))
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn every_tool_on_the_page_is_listed() {
    let page = page();
    let (text, _) = lines(&page);
    for line in &text {
        assert!(
            line.matches('`').count() % 2 == 0,
            "a code span runs past the end of its line: {line}"
        );
    }
    let (named, tools_lines) = named_tools(&text);
    assert!(
        tools_lines >= 5,
        "each of the five prompts says its tools on a `Tools:` line; found {tools_lines}"
    );
    let listed = listed_tools();
    assert!(listed.len() > 30, "found only {listed:?}");
    for name in &named {
        assert!(
            listed.contains(name),
            "docs/mcp-setup.md names the tool `{name}`, which tools/list does not have: {listed:?}"
        );
    }
}

/// One option from a command's `--help`: its names and, when it lists them, its possible values.
struct HelpOption {
    names: Vec<String>,
    takes_value: bool,
    values: Vec<String>,
}

/// The options clap prints under `Options:`, read as whole names (`-o`, `--output`).
fn options(help: &str) -> Vec<HelpOption> {
    let mut found = Vec::new();
    for line in help.lines() {
        let trimmed = line.trim_start();
        if !line.starts_with(' ') || !trimmed.starts_with('-') {
            continue;
        }
        let mut names = Vec::new();
        let mut rest = trimmed;
        while let Some(name) = rest.split([',', ' ']).next().filter(|n| n.starts_with('-')) {
            names.push(name.to_owned());
            rest = rest[name.len()..].trim_start_matches(',').trim_start();
        }
        let values = rest
            .split_once("[possible values: ")
            .and_then(|(_, list)| list.split_once(']'))
            .map(|(list, _)| list.split(", ").map(str::to_owned).collect())
            .unwrap_or_default();
        found.push(HelpOption {
            names,
            takes_value: rest.starts_with('<'),
            values,
        });
    }
    found
}

/// Checks one `tandemcut …` command (the words after the program) against its `--help`, and
/// returns the options that command has.
fn check_tandemcut(command: &str, words: &[&str]) -> Vec<String> {
    let path: Vec<&str> = words
        .iter()
        .take_while(|w| w.chars().all(|c| c.is_ascii_lowercase() || c == '-'))
        .take_while(|w| !w.starts_with('-'))
        .copied()
        .collect();
    let mut args = path.clone();
    args.push("--help");
    let out = tandemcut(&args);
    assert!(
        out.status.success(),
        "`{command}`: `tandemcut {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    let known = options(&String::from_utf8_lossy(&out.stdout));
    for (i, word) in words.iter().enumerate() {
        if !word.starts_with('-') {
            continue;
        }
        let (name, inline) = match word.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (*word, None),
        };
        let option = known
            .iter()
            .find(|o| o.names.iter().any(|n| n == name))
            .unwrap_or_else(|| panic!("`{command}`: `tandemcut {}` has no {name}", path.join(" ")));
        let value = inline.or_else(|| words.get(i + 1).copied().filter(|_| option.takes_value));
        if let Some(value) = value.filter(|v| !option.values.is_empty() && !v.starts_with('<')) {
            assert!(
                option.values.iter().any(|v| v == value),
                "`{command}`: {name} takes one of {:?}, not {value}",
                option.values
            );
        }
    }
    known.into_iter().flat_map(|o| o.names).collect()
}

#[test]
fn every_command_and_option_on_the_page_exists() {
    let page = page();
    let (text, sh) = lines(&page);
    let mut commands: Vec<&str> = sh.clone();
    commands.extend(text.iter().flat_map(|line| spans(line)));
    commands.retain(|c| c.starts_with("tandemcut ") || c.starts_with("claude "));
    let mut every_option: Vec<String> = CLAUDE_OPTIONS.iter().map(|o| o.to_string()).collect();
    let mut mcp_options: Vec<String> = Vec::new();
    for command in &commands {
        // `claude mcp add … -- <tandemcut> mcp …`: Claude Code's part, then the server's command.
        let (claude, server) = match command.strip_prefix("claude ") {
            Some(rest) => match rest.split_once(" -- ") {
                Some((claude, server)) => (Some(claude), Some(server)),
                None => (Some(rest), None),
            },
            None => (None, command.strip_prefix("tandemcut ")),
        };
        for word in claude.unwrap_or("").split_whitespace() {
            assert!(
                !word.starts_with('-') || CLAUDE_OPTIONS.contains(&word),
                "`{command}`: {word} is not an option of `claude mcp add` this test knows"
            );
        }
        let Some(server) = server else { continue };
        let mut words: Vec<&str> = server.split_whitespace().collect();
        if claude.is_some() {
            let program = words.remove(0);
            assert!(
                program.ends_with("tandemcut"),
                "`{command}`: the server's command starts with the tandemcut program"
            );
        }
        let known = check_tandemcut(command, &words);
        if words.first() == Some(&"mcp") {
            mcp_options.extend(
                words
                    .iter()
                    .filter(|w| w.starts_with("--"))
                    .map(|w| w.to_string()),
            );
        }
        every_option.extend(known);
    }
    assert!(commands.len() >= 8, "found only {commands:?}");
    for needed in ["--project", "--allow-media"] {
        assert!(
            mcp_options.iter().any(|o| o == needed),
            "the page shows `tandemcut mcp {needed}`"
        );
    }
    // Options named on their own in the text, like `--allow-media`, must be some command's.
    for span in text.iter().flat_map(|line| spans(line)) {
        if !span.starts_with("--") {
            continue;
        }
        for name in span
            .split_whitespace()
            .filter(|w| w.starts_with("--") && w.len() > 2)
            .map(|w| w.split('=').next().unwrap_or(w))
        {
            assert!(
                every_option.iter().any(|o| o == name),
                "the page names `{span}`, but no command it shows has {name}"
            );
        }
    }
}

/// The source of every crate, to look error codes up in.
fn sources(dir: &Path, into: &mut String) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.push_str(&std::fs::read_to_string(&path).unwrap());
        }
    }
}

#[test]
fn every_error_code_on_the_page_is_given() {
    let page = page();
    let (text, _) = lines(&page);
    let mut code = String::new();
    for entry in std::fs::read_dir(repo().join("crates")).unwrap().flatten() {
        let src = entry.path().join("src");
        if src.is_dir() {
            sources(&src, &mut code);
        }
    }
    let mut found = 0;
    for span in text.iter().flat_map(|line| spans(line)) {
        let is_code = span.len() >= 4
            && span.chars().all(|c| c.is_ascii_uppercase() || c == '_')
            && !span.starts_with("TANDEMCUT_");
        if is_code {
            found += 1;
            assert!(
                code.contains(&format!("\"{span}\"")),
                "the page explains `{span}`, which no crate gives"
            );
        }
    }
    assert!(
        found >= 4,
        "the page explains the error codes; found {found}"
    );
}
