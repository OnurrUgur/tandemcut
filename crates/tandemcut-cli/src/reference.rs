//! `tandemcut help-markdown`: the whole command line as one Markdown page, `docs/cli.md`, read
//! from clap so it cannot drift from `--help` (#127). A test compares the page with the command.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use clap::{Arg, ArgAction, Command};

use crate::{edit, models, render};

/// What each exit code means, as `docs/project-format.md` lists them. Commands that share a code
/// each name it by their own constant; the table joins them into one row.
const EXIT_CODES: &[(u8, &str)] = &[
    (0, "The command did what it was asked."),
    (
        edit::EXIT_INVALID_INPUT,
        "Invalid input, or the command failed; for `validate`, the project has problems.",
    ),
    (
        edit::EXIT_VALIDATION,
        "The change would make the project invalid; for `models list --check` and `transcribe`, a downloaded model file changed.",
    ),
    (
        edit::EXIT_CONFLICT,
        "A conflict with another change; for `render`, another render of the project is running.",
    ),
    (edit::EXIT_LOCKED, "A track the change touches is locked."),
    (models::EXIT_DOWNLOAD_FAILED, "A model download failed."),
    (
        render::EXIT_RENDER_FAILED,
        "For `render`, the render failed.",
    ),
    (render::EXIT_CANCELLED, "The render was cancelled."),
];

/// The page for `cli`: a list of commands, then each command with its usage, arguments,
/// options and examples, then the exit codes. Hidden commands and options are left out.
pub fn markdown(mut cli: Command) -> String {
    cli.build();
    let mut page = String::from(
        "# The `tandemcut` command line\n\n\
         <!-- Made by `tandemcut help-markdown > docs/cli.md`; do not edit by hand. -->\n\n",
    );
    if let Some(about) = cli.get_long_about().or(cli.get_about()) {
        page.push_str(&prose(&about.to_string()));
        page.push_str("\n\n");
    }
    page.push_str(
        "Every command also takes `-h` or `--help`; `tandemcut --version` prints the version.\n\n",
    );
    page.push_str("## Commands\n\n");
    for (path, depth) in commands(&cli, "tandemcut", 0) {
        let anchor = path.replace(' ', "-");
        let _ = writeln!(page, "{}- [`{path}`](#{anchor})", "  ".repeat(depth));
    }
    page.push('\n');
    for sub in visible_subcommands(&cli) {
        section(&mut page, sub, "tandemcut", 2, &BTreeSet::new());
    }
    page.push_str("## Exit codes\n\n| Code | Meaning |\n| --- | --- |\n");
    let mut codes: BTreeMap<u8, Vec<&str>> = BTreeMap::new();
    for (code, meaning) in EXIT_CODES {
        codes.entry(*code).or_default().push(meaning);
    }
    for (code, meanings) in codes {
        let _ = writeln!(page, "| {code} | {} |", meanings.join(" "));
    }
    page
}

/// Every visible command under `cmd`, with how deep it is, in the order `--help` lists them.
fn commands(cmd: &Command, parent: &str, depth: usize) -> Vec<(String, usize)> {
    let mut all = Vec::new();
    for sub in visible_subcommands(cmd) {
        let path = format!("{parent} {}", sub.get_name());
        let below = commands(sub, &path, depth + 1);
        all.push((path, depth));
        all.extend(below);
    }
    all
}

/// The subcommands `--help` lists: not hidden ones, nor clap's own `help`.
fn visible_subcommands(cmd: &Command) -> impl Iterator<Item = &Command> {
    cmd.get_subcommands()
        .filter(|sub| !sub.is_hide_set() && sub.get_name() != "help")
}

/// One command's section, then its subcommands' at the next heading level. `inherited` are the
/// global options a parent already listed, so they are named once, where they are given.
fn section(
    page: &mut String,
    cmd: &Command,
    parent: &str,
    level: usize,
    inherited: &BTreeSet<String>,
) {
    let path = format!("{parent} {}", cmd.get_name());
    let _ = writeln!(page, "{} `{path}`\n", "#".repeat(level.min(6)));
    if let Some(about) = cmd.get_long_about().or(cmd.get_about()) {
        page.push_str(&prose(&about.to_string()));
        page.push_str("\n\n");
    }
    // clap lines a second usage up under the first, after "Usage: ".
    let usage = cmd.clone().render_usage().to_string();
    let usage: Vec<&str> = usage
        .trim()
        .trim_start_matches("Usage:")
        .lines()
        .map(str::trim)
        .collect();
    let _ = writeln!(page, "```text\n{}\n```\n", usage.join("\n"));

    let args: Vec<&Arg> = cmd
        .get_arguments()
        .filter(|a| !a.is_hide_set() && !matches!(a.get_id().as_str(), "help" | "version"))
        .collect();
    let (positionals, options): (Vec<&Arg>, Vec<&Arg>) =
        args.iter().partition(|a| a.is_positional());
    let (own, from_parent): (Vec<&Arg>, Vec<&Arg>) = options
        .into_iter()
        .partition(|a| !inherited.contains(a.get_id().as_str()));
    if !positionals.is_empty() {
        page.push_str("Arguments:\n\n");
        for arg in positionals {
            item(page, arg);
        }
        page.push('\n');
    }
    if !own.is_empty() {
        page.push_str("Options:\n\n");
        for arg in own {
            item(page, arg);
        }
        page.push('\n');
    }
    if !from_parent.is_empty() {
        let names: Vec<String> = from_parent
            .iter()
            .map(|a| format!("`{}`", label(a)))
            .collect();
        let _ = writeln!(
            page,
            "Also takes the options of `{parent}`: {}.\n",
            names.join(", ")
        );
    }
    if let Some(after) = cmd.get_after_long_help().or(cmd.get_after_help()) {
        let _ = writeln!(page, "```text\n{}\n```\n", after.to_string().trim_end());
    }

    let mut inherited = inherited.clone();
    inherited.extend(
        cmd.get_arguments()
            .filter(|a| a.is_global_set())
            .map(|a| a.get_id().to_string()),
    );
    for sub in visible_subcommands(cmd) {
        section(page, sub, &path, level + 1, &inherited);
    }
}

/// One argument as a list item: how it is written, its help, its values and its default.
fn item(page: &mut String, arg: &Arg) {
    let mut text = arg
        .get_long_help()
        .or(arg.get_help())
        .map(|h| prose(&h.to_string()))
        .unwrap_or_default();
    let values: Vec<String> = arg
        .get_possible_values()
        .iter()
        .filter(|v| !v.is_hide_set())
        .map(|v| match v.get_help() {
            Some(help) => format!("`{}` ({})", v.get_name(), prose(&help.to_string())),
            None => format!("`{}`", v.get_name()),
        })
        .collect();
    let takes_values = arg.get_action().takes_values();
    if takes_values && !values.is_empty() {
        let _ = write!(text, " One of {}.", values.join(", "));
    }
    let defaults: Vec<String> = arg
        .get_default_values()
        .iter()
        .map(|v| format!("`{}`", v.to_string_lossy()))
        .collect();
    if takes_values && !defaults.is_empty() {
        let _ = write!(text, " Default: {}.", defaults.join(" "));
    }
    if arg.is_required_set() && !arg.is_positional() {
        text.push_str(" Required.");
    }
    if matches!(arg.get_action(), ArgAction::Append) && !arg.is_positional() {
        text.push_str(" Can be given more than once.");
    }
    let text = text.trim().replace('\n', "\n  ");
    let _ = writeln!(page, "- `{}`: {text}", label(arg));
}

/// How an argument is written in a command: `<FILE>`, `[FILE]...`, `-o, --output <FILE>`,
/// `--muted [<MUTED>]`, `--json`.
fn label(arg: &Arg) -> String {
    let value = || {
        let names: Vec<String> = match arg.get_value_names() {
            Some(names) => names.iter().map(|n| n.to_string()).collect(),
            None => vec![arg.get_id().as_str().to_uppercase()],
        };
        names
            .iter()
            .map(|n| format!("<{n}>"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let many = arg
        .get_num_args()
        .is_some_and(|range| range.max_values() > 1);
    if arg.is_positional() {
        let name = value();
        let name = if arg.is_required_set() {
            name
        } else {
            format!("[{}]", name.trim_start_matches('<').trim_end_matches('>'))
        };
        return if many { format!("{name}...") } else { name };
    }
    let mut label = match (arg.get_short(), arg.get_long()) {
        (Some(s), Some(l)) => format!("-{s}, --{l}"),
        (Some(s), None) => format!("-{s}"),
        (None, Some(l)) => format!("--{l}"),
        (None, None) => arg.get_id().to_string(),
    };
    if arg.get_action().takes_values() {
        // A value that may be left out, as `--muted [<MUTED>]` in `--help`.
        let optional = arg.get_num_args().is_some_and(|r| r.min_values() == 0);
        label.push(' ');
        if optional {
            let _ = write!(label, "[{}]", value());
        } else {
            label.push_str(&value());
        }
    }
    label
}

/// Help text as Markdown: `<` and `*` outside code spans are escaped, so `<NAME>` and
/// `*.tandem.json` read as written rather than as HTML or emphasis, and the full stop clap
/// takes off a one-line doc comment is put back.
fn prose(text: &str) -> String {
    let text = text.trim_end();
    let mut out = String::with_capacity(text.len() + 1);
    let mut in_code = false;
    for c in text.chars() {
        match c {
            '`' => in_code = !in_code,
            '<' | '*' if !in_code => out.push('\\'),
            _ => {}
        }
        out.push(c);
    }
    if !out.ends_with(['.', '!', '?', ':']) {
        out.push('.');
    }
    out
}
