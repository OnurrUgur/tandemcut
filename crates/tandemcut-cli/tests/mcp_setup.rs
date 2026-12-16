//! The MCP setup page (#126): every tool `docs/mcp-setup.md` names is one that `tandemcut mcp`
//! lists, with the arguments it gives, every command it shows exists with the options it gives,
//! every file it lays out is one the code makes, and every error code it explains is one the
//! code gives (#142).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

/// The options of `claude mcp add` the page uses, copied from `claude mcp add --help` of Claude
/// Code 2.1.347 and checked against it on 2026-12-15. Claude Code is not installed where the
/// tests run, so nothing here reads them from it: check them again when the page adds one.
const CLAUDE_OPTIONS: &[&str] = &["-s", "--scope", "-e", "--env"];

/// The `claude` subcommands the page uses. Only `mcp add` takes the options above. Add one here
/// only after checking it in `claude mcp --help`.
const CLAUDE_COMMANDS: &[&str] = &["mcp add", "mcp list", "mcp remove"];

/// Programs the page names in one word, which are not tools.
const PROGRAMS: &[&str] = &["brew", "claude", "tandemcut"];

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
/// the name of a call such as `undo {"session": "this"}` with its arguments' names. Also how many
/// `Tools:` lines it has, and the spans of one lowercase word (`render`), which are tools unless
/// they are a value a tool takes or a program.
fn named_tools(text: &[&str]) -> NamedTools {
    let mut found = NamedTools::default();
    for line in text {
        let tools_line = line.trim_start().starts_with("Tools:");
        found.tools_lines += usize::from(tools_line);
        for span in spans(line) {
            if tools_line || snake(span) {
                found.names.push(span.to_owned());
            } else if let Some((name, args)) = span.split_once(" {")
                && name.chars().all(|c| c.is_ascii_lowercase() || c == '_')
            {
                found.names.push(name.to_owned());
                found
                    .calls
                    .push((name.to_owned(), top_keys(&format!("{{{args}"))));
            } else if span.chars().all(|c| c.is_ascii_lowercase()) && !span.is_empty() {
                found.words.push(span.to_owned());
            }
        }
    }
    found
}

#[derive(Default)]
struct NamedTools {
    names: Vec<String>,
    /// Each call written out, `name {…}`, with the names of the arguments it passes.
    calls: Vec<(String, Vec<String>)>,
    words: Vec<String>,
    tools_lines: usize,
}

/// The keys of a JSON object's top level, read from its text, which may hold `…` where a value
/// is left out and so not parse: `{"track": {"kind": "video"}, "at": …}` → `track`, `at`.
fn top_keys(object: &str) -> Vec<String> {
    let (mut keys, mut depth, mut string, mut escaped) = (Vec::new(), 0, None::<String>, false);
    let mut chars = object.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(text) = &mut string {
            if escaped {
                escaped = false;
                text.push(c);
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                let text = string.take().unwrap_or_default();
                while chars.next_if(|c| c.is_whitespace()).is_some() {}
                if depth == 1 && chars.peek() == Some(&':') {
                    keys.push(text);
                }
            } else {
                text.push(c);
            }
            continue;
        }
        match c {
            '"' => string = Some(String::new()),
            '{' | '[' => depth += 1,
            '}' | ']' => depth -= 1,
            _ => {}
        }
    }
    keys
}

#[test]
fn top_keys_reads_the_top_level_only() {
    assert_eq!(
        top_keys(r#"{"track": {"kind": "video", "name": "a\"b"}, "at": …}"#),
        ["track", "at"]
    );
    assert_eq!(
        top_keys(r#"{"text": "x: y", "list": [{"no": 1}]}"#),
        ["text", "list"]
    );
}

/// Every string a tool's arguments may be set to, from the `enum`s of the schemas.
fn enum_values(schema: &Value, into: &mut Vec<String>) {
    match schema {
        Value::Object(map) => {
            for (key, value) in map {
                if key == "enum"
                    && let Value::Array(values) = value
                {
                    into.extend(values.iter().filter_map(|v| v.as_str().map(str::to_owned)));
                }
                enum_values(value, into);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| enum_values(v, into)),
        _ => {}
    }
}

/// The tools `tandemcut mcp` lists, asked over stdio as a client would: each with its name and
/// `inputSchema`.
fn listed_tools() -> Vec<Value> {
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
        .clone()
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
    let named = named_tools(&text);
    assert!(
        named.tools_lines >= 5,
        "each of the five prompts says its tools on a `Tools:` line; found {}",
        named.tools_lines
    );
    let tools = listed_tools();
    let listed: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(listed.len() > 30, "found only {listed:?}");
    for name in &named.names {
        assert!(
            listed.contains(&name.as_str()),
            "docs/mcp-setup.md names the tool `{name}`, which tools/list does not have: {listed:?}"
        );
    }
    for (name, args) in &named.calls {
        let tool = tools.iter().find(|t| t["name"] == name.as_str()).unwrap();
        let properties = tool["inputSchema"]["properties"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        for arg in args {
            assert!(
                properties.contains_key(arg),
                "docs/mcp-setup.md passes `{arg}` to `{name}`, which takes {:?}",
                properties.keys().collect::<Vec<_>>()
            );
        }
    }
    assert!(
        !named.calls.is_empty(),
        "the page shows no call with arguments"
    );
    let mut values = Vec::new();
    enum_values(&Value::Array(tools.clone()), &mut values);
    for word in &named.words {
        assert!(
            listed.contains(&word.as_str())
                || values.contains(word)
                || PROGRAMS.contains(&word.as_str()),
            "docs/mcp-setup.md names `{word}`, which is no tool, no value a tool takes and no \
             program it knows; for a program, add it to PROGRAMS in this test"
        );
    }
    assert!(
        named.words.iter().any(|w| w == "render"),
        "found only {:?}",
        named.words
    );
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

/// One paragraph or list item of the page, or one line of an `sh` block, with the number of the
/// `##` section it is in.
struct Unit {
    section: usize,
    spans: Vec<String>,
}

fn units(page: &str) -> Vec<Unit> {
    let mut found = Vec::new();
    let (mut section, mut fence, mut current): (usize, Option<&str>, Vec<String>) =
        (0, None, Vec::new());
    let end = |current: &mut Vec<String>, section: usize, found: &mut Vec<Unit>| {
        if !current.is_empty() {
            found.push(Unit {
                section,
                spans: std::mem::take(current),
            });
        }
    };
    for line in page.lines() {
        let trimmed = line.trim();
        if let Some(lang) = trimmed.strip_prefix("```") {
            end(&mut current, section, &mut found);
            fence = if fence.is_some() { None } else { Some(lang) };
            continue;
        }
        match fence {
            Some("sh") => found.push(Unit {
                section,
                spans: vec![trimmed.to_owned()],
            }),
            Some(_) => {}
            None => {
                if trimmed.is_empty() || line.starts_with("- ") || line.starts_with('#') {
                    end(&mut current, section, &mut found);
                }
                if line.starts_with("## ") {
                    section += 1;
                }
                current.extend(spans(line).map(str::to_owned));
            }
        }
    }
    end(&mut current, section, &mut found);
    found
}

fn is_command(span: &str) -> bool {
    span.starts_with("tandemcut ") || span.starts_with("claude ")
}

fn commands_in<'a>(spans: impl Iterator<Item = &'a String>) -> Vec<&'a str> {
    spans
        .map(String::as_str)
        .filter(|s| is_command(s))
        .collect()
}

#[test]
fn every_command_and_option_on_the_page_exists() {
    let page = page();
    let units = units(&page);
    let commands: Vec<&str> = units
        .iter()
        .flat_map(|u| &u.spans)
        .map(String::as_str)
        .filter(|s| is_command(s))
        .collect();
    // The options of each command, by its text.
    let mut options: HashMap<&str, Vec<String>> = HashMap::new();
    let mut mcp_options: Vec<String> = Vec::new();
    for &command in &commands {
        let mut known = Vec::new();
        // `claude mcp add … -- <tandemcut> mcp …`: Claude Code's part, then the server's command.
        let (claude, server) = match command.strip_prefix("claude ") {
            Some(rest) => match rest.split_once(" -- ") {
                Some((claude, server)) => (Some(claude), Some(server)),
                None => (Some(rest), None),
            },
            None => (None, command.strip_prefix("tandemcut ")),
        };
        if let Some(claude) = claude {
            let words: Vec<&str> = claude.split_whitespace().collect();
            let subcommand = words.get(..2).map(|w| w.join(" ")).unwrap_or_default();
            assert!(
                CLAUDE_COMMANDS.contains(&subcommand.as_str()),
                "`{command}`: `claude {subcommand}` is not a command this test knows"
            );
            let takes = if subcommand == "mcp add" {
                CLAUDE_OPTIONS
            } else {
                &[]
            };
            for word in &words {
                assert!(
                    !word.starts_with('-') || takes.contains(word),
                    "`{command}`: {word} is not an option of `claude {subcommand}` this test knows"
                );
            }
            known.extend(takes.iter().map(|o| o.to_string()));
        }
        if let Some(server) = server {
            let mut words: Vec<&str> = server.split_whitespace().collect();
            if claude.is_some() {
                let program = words.remove(0);
                assert!(
                    program.ends_with("tandemcut"),
                    "`{command}`: the server's command starts with the tandemcut program"
                );
            }
            known.extend(check_tandemcut(command, &words));
            if words.first() == Some(&"mcp") {
                mcp_options.extend(
                    words
                        .iter()
                        .filter(|w| w.starts_with("--"))
                        .map(|w| w.to_string()),
                );
            }
        }
        options.insert(command, known);
    }
    assert!(commands.len() >= 8, "found only {commands:?}");
    for needed in ["--project", "--allow-media"] {
        assert!(
            mcp_options.iter().any(|o| o == needed),
            "the page shows `tandemcut mcp {needed}`"
        );
    }
    // An option named on its own, like `--allow-media`, is one of the commands of its paragraph;
    // with none there, of its section; with none there either, of a command the page shows it
    // with.
    for unit in &units {
        for span in unit.spans.iter().filter(|s| s.starts_with("--")) {
            for name in span
                .split_whitespace()
                .filter(|w| w.starts_with("--") && w.len() > 2)
                .map(|w| w.split('=').next().unwrap_or(w))
            {
                let mut near = commands_in(unit.spans.iter());
                if near.is_empty() {
                    near = commands_in(
                        units
                            .iter()
                            .filter(|u| u.section == unit.section)
                            .flat_map(|u| &u.spans),
                    );
                }
                if near.is_empty() {
                    near = commands
                        .iter()
                        .copied()
                        .filter(|c| c.split_whitespace().any(|w| w == name))
                        .collect();
                }
                assert!(
                    near.iter().any(|c| options[c].iter().any(|o| o == name)),
                    "the page names `{span}`, but none of the commands it goes with has {name}: \
                     {near:?}"
                );
            }
        }
    }
}

/// The source of every file under `dir`, to look error codes and file names up in, without its
/// `#[cfg(test)]` items: a test's own literal proves nothing about what the code gives.
fn sources(dir: &Path, into: &mut String) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.push_str(&without_tests(&std::fs::read_to_string(&path).unwrap()));
        }
    }
}

/// The source of every crate.
fn crate_sources() -> String {
    let mut code = String::new();
    for entry in std::fs::read_dir(repo().join("crates")).unwrap().flatten() {
        let src = entry.path().join("src");
        if src.is_dir() {
            sources(&src, &mut code);
        }
    }
    code
}

/// `source` without the items marked `#[cfg(test)]` on a line of its own (the marker inside a
/// comment or a string is not one). Each item runs to the `;` that ends it, to the `,` that ends
/// it as a field or variant, or to the `}` that closes its first `{`, past brackets inside
/// comments, strings and character literals.
fn without_tests(source: &str) -> String {
    const MARK: &str = "#[cfg(test)]";
    let mut kept = String::new();
    let mut at = 0;
    while at < source.len() {
        let line_end = source[at..].find('\n').map_or(source.len(), |n| at + n + 1);
        if source[at..line_end].trim() == MARK {
            at = line_end + item_end(&source[line_end..]);
        } else {
            kept.push_str(&source[at..line_end]);
            at = line_end;
        }
    }
    kept
}

/// Where the item that starts `text` ends. `()`, `[]` and `{}` all count for depth, so the commas
/// of a parameter list or a tuple never end it, and outside them so do `<>` (except in `->` and
/// `=>`), so neither do the commas of `HashMap<K, V>`.
fn item_end(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut angles = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i = text[i..].find('\n').map_or(bytes.len(), |n| i + n);
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = text[i..].find("*/").map_or(bytes.len(), |n| i + n + 1);
            }
            b';' if depth == 0 => return i + 1,
            b',' if depth == 0 && angles == 0 => return i + 1,
            b'<' if depth == 0 => angles += 1,
            b'>' if depth == 0 && i > 0 && !matches!(bytes[i - 1], b'-' | b'=') => {
                angles = angles.saturating_sub(1);
            }
            // The end of the struct, list or call whose last member the item was.
            b'}' | b')' | b']' if depth == 0 => return i,
            b'{' | b'(' | b'[' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            b')' | b']' => depth -= 1,
            b'"' => {
                // A raw string `r#"…"#` ends at `"` and as many `#` as it opened with.
                let hashes = text[..i].len() - text[..i].trim_end_matches('#').len();
                let raw = text[..i].trim_end_matches('#').ends_with('r');
                i += 1;
                while i < bytes.len() {
                    if !raw && bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' && text[i + 1..].starts_with(&"#".repeat(hashes)) {
                        i += hashes;
                        break;
                    }
                    i += 1;
                }
            }
            // A character literal: `'{'`, `'"'` or `'\\''`; a lifetime has no closing quote.
            b'\'' if bytes.get(i + 2) == Some(&b'\'') => i += 2,
            b'\'' if bytes.get(i + 1) == Some(&b'\\') && bytes.get(i + 3) == Some(&b'\'') => {
                i += 3;
            }
            _ => {}
        }
        i += 1;
    }
    text.len()
}

#[test]
fn without_tests_drops_test_items_only() {
    let source = "fn a() { \"A\" }\n#[cfg(test)]\nmod tests {\n    fn b() { let c = '}'; \"}\"; \
                  r#\"}\"#; \"\\\"}\"; } // }\n/* } */ }\nfn d() {}\n#[cfg(test)]\nuse e;\nfn f() {}\nstruct G {\n    h: u8,\n    #[cfg(test)]\n    i: u8,\n}\n";
    assert_eq!(
        without_tests(source),
        "fn a() { \"A\" }\n\nfn d() {}\n\nfn f() {}\nstruct G {\n    h: u8,\n\n}\n"
    );

    // The commas of a parameter list or of `HashMap<K, V>` do not end the item (#173).
    let source = "#[cfg(test)]\nfn helper(a: u8, b: u8) -> Vec<(u8, u8)> { vec![(a, b)]; \"LEAKED\" }\n\
                  fn kept() {}\nstruct H {\n    #[cfg(test)]\n    j: HashMap<u8, u8>,\n    k: u8,\n}\n";
    assert_eq!(
        without_tests(source),
        "\nfn kept() {}\nstruct H {\n\n    k: u8,\n}\n"
    );
    // The marker counts only on a line of its own, not in a comment or a string.
    let source = "/// Unlike `#[cfg(test)]` items, this one ships.\nfn shipped() { \"KEPT\" }\n\
                  const S: &str = \"#[cfg(test)]\";\nfn after() { \"ALSO\" }\n";
    assert_eq!(without_tests(source), source);
}

#[test]
fn every_error_code_on_the_page_is_given() {
    let page = page();
    let (text, _) = lines(&page);
    let code = crate_sources();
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

/// The lines of the page's fenced blocks in `lang`.
fn block<'a>(page: &'a str, lang: &str) -> Vec<&'a str> {
    let mut found = Vec::new();
    let mut inside: Option<bool> = None;
    for line in page.lines() {
        if let Some(fence) = line.trim().strip_prefix("```") {
            inside = if inside.is_some() {
                None
            } else {
                Some(fence == lang)
            };
        } else if inside == Some(true) {
            found.push(line);
        }
    }
    found
}

/// `name` matches a `.gitignore` pattern made of plain characters and `*`.
fn glob(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == name,
        Some((head, tail)) => {
            name.starts_with(head)
                && (head.len()..=name.len())
                    .any(|at| name.is_char_boundary(at) && glob(tail, &name[at..]))
        }
    }
}

#[test]
fn glob_matches_like_gitignore_for_plain_patterns() {
    assert!(glob(".*.tandem.lock", ".talk.tandem.lock"));
    assert!(glob(".*.tmp-*", ".x.tmp-x"));
    assert!(!glob(".*.tandem.lock", ".talk.tandem.turn"));
    assert!(!glob(".*.tandem.jobs/", ".talk.tandem.jobs"));
}

/// The folder layout lists the files the code makes next to `talk.tandem.json`, with their real
/// names, and each `.gitignore` line matches one of them or a temporary file the code writes.
#[test]
fn the_folder_layout_and_gitignore_name_the_files_the_code_makes() {
    use tandemcut_core::log;

    let page = page();
    let project = Path::new("talk.tandem.json");
    let name = |path: &Path| path.file_name().unwrap().to_string_lossy().into_owned();
    let jobs = tandemcut_render::jobs::Jobs::of(project);
    assert_eq!(
        tandemcut_core::transcribe_job::TranscribeJobs::of(project).dir(),
        jobs.dir(),
        "render and transcribe jobs share one folder"
    );
    let made = [
        name(project),
        name(&log::log_path(project)),
        name(&log::last_path(project)),
        name(&log::lock_path(project)),
        name(&log::turn_path(project)),
        format!("{}/", name(jobs.dir())),
    ];

    // The entries right inside `my-video/`; the media under `media/` are the person's own.
    let layout: Vec<&str> = block(&page, "text")
        .into_iter()
        .filter(|l| l.starts_with("  ") && !l.starts_with("   "))
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    assert!(layout.contains(&"media/"), "{layout:?}");
    for entry in &layout {
        if entry.starts_with('.') || entry.contains(".tandem.") {
            assert!(
                made.iter().any(|m| m == entry),
                "the folder layout lists {entry}, which the code does not make: {made:?}"
            );
        }
    }
    for file in &made {
        assert!(
            layout.contains(&file.as_str()),
            "the folder layout leaves out {file}: {layout:?}"
        );
    }

    // Temporary files: the names the code formats, `.{}.tmp-{}`, with each `{…}` filled in.
    let code = crate_sources();
    let mut names: Vec<String> = made.to_vec();
    for literal in code.split("\".{").skip(1) {
        let Some((literal, _)) = literal.split_once('"') else {
            continue;
        };
        let mut filled = String::from(".x");
        let mut rest = literal.split_once('}').map_or("", |(_, rest)| rest);
        while let Some((plain, after)) = rest.split_once('{') {
            filled.push_str(plain);
            filled.push('x');
            rest = after.split_once('}').map_or("", |(_, rest)| rest);
        }
        filled.push_str(rest);
        names.push(filled);
    }
    let ignored = block(&page, "gitignore");
    assert!(ignored.len() >= 3, "{ignored:?}");
    for pattern in ignored {
        assert!(
            names.iter().any(|n| glob(pattern, n)),
            "the .gitignore line {pattern} matches no file the code makes: {names:?}"
        );
    }
}
