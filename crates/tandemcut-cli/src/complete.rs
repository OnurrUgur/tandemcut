//! Shell completion of IDs (#130).
//!
//! `tandemcut completions <shell>` prints clap's script for commands and options with a small
//! wrapper around it. When the user asks for completions, the wrapper first runs the hidden
//! `tandemcut complete-ids -- <words up to the cursor>`. That command works out from the line
//! which argument the cursor is on and, when it is one that names a clip, track, asset, marker or
//! render job, prints that kind's IDs from the project, one `id<TAB>description` a line.
//! When it prints nothing, the wrapper hands over to clap's script.
//!
//! The project is found as commands find it: `--project` if it is on the line, else the only
//! `*.tandem.json` in the folder. Only the project file (and, for jobs, the job records) is read:
//! no media is probed, and without a project nothing is printed.
//!
//! Why not clap's dynamic completion (`clap_complete`'s `unstable-dynamic` feature): it brings in
//! new crates, its API is unstable, and it changes how the script is installed. Here the static
//! scripts and their install steps stay as they were.
//!
//! Which arguments take which IDs is said once, by their value names (`<CLIP>`, `<TRACK>`,
//! `<SUBTITLE_TRACK>`, `<ASSET>`, `<MARKER>`, `<JOB>`), which also show in `--help`.

use std::path::{Path, PathBuf};

use clap::{Arg, Command};
use clap_complete::Shell;
use tandemcut_core::time::format_time;
use tandemcut_core::{Project, TrackKind};
use tandemcut_render::jobs::Jobs;

/// What an argument names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Clip,
    Track,
    SubtitleTrack,
    Asset,
    Marker,
    Job,
}

impl Kind {
    /// The kind an argument names, from its value name.
    pub fn of(arg: &Arg) -> Option<Kind> {
        match arg.get_value_names()?.first()?.as_str() {
            "CLIP" => Some(Kind::Clip),
            "TRACK" => Some(Kind::Track),
            "SUBTITLE_TRACK" => Some(Kind::SubtitleTrack),
            "ASSET" => Some(Kind::Asset),
            "MARKER" => Some(Kind::Marker),
            "JOB" => Some(Kind::Job),
            _ => None,
        }
    }
}

/// Where the cursor is: the kind of ID it wants, and the project named on the line.
#[derive(Debug, PartialEq, Eq)]
pub struct Wanted {
    pub kind: Kind,
    pub project: Option<PathBuf>,
}

/// What the last of `words` (the word at the cursor, possibly empty) should be, when it is an ID.
/// `words[0]` is the program. Options the line gives (`--into t_subs`, `--into=t_subs`, and
/// bash's `--into = t_subs`) are skipped over; the words that are not options pick the
/// subcommand and then count positional arguments.
pub fn wanted(cli: &Command, words: &[String]) -> Option<Wanted> {
    let (current, before) = words.split_last()?;
    let before = before.get(1..)?;
    let mut cmd = cli;
    let mut pending: Option<&Arg> = None;
    let mut positional = 0;
    let mut only_values = false;
    let mut project = None;
    let mut give = |arg: &Arg, value: &str| {
        if arg.get_id() == "project" {
            project = Some(unquote(value));
        }
    };
    for word in before {
        if let Some(arg) = pending.take() {
            if word == "=" {
                pending = Some(arg);
            } else {
                give(arg, word);
            }
            continue;
        }
        if !only_values && word == "--" {
            only_values = true;
        } else if !only_values && let Some(rest) = word.strip_prefix("--") {
            let (name, value) = match rest.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (rest, None),
            };
            if let Some(arg) = long(cmd, name) {
                match value {
                    Some(value) => give(arg, value),
                    None => pending = Some(arg),
                }
            }
        } else if !only_values && word.len() > 1 && word.starts_with('-') {
            // Short options: only the last one of a cluster can take a value, and only when
            // nothing follows it in the word.
            let last = word.chars().last()?;
            if let Some(arg) = cmd.get_arguments().find(|a| a.get_short() == Some(last))
                && takes_a_value(arg)
            {
                pending = Some(arg);
            }
        } else if positional == 0
            && !only_values
            && let Some(sub) = cmd.find_subcommand(word)
        {
            cmd = sub;
        } else {
            positional += 1;
        }
    }
    // `--into=t_s`: the value of the option, in the same word.
    let joined = match current.strip_prefix("--").and_then(|w| w.split_once('=')) {
        Some((name, _)) if pending.is_none() && !only_values => long(cmd, name),
        _ => None,
    };
    let arg = match pending.or(joined) {
        Some(arg) => arg,
        None if current.starts_with('-') && !only_values => return None,
        None if cmd.has_subcommands() => return None,
        None => {
            let positionals: Vec<&Arg> = cmd.get_positionals().collect();
            match positionals.get(positional) {
                Some(arg) => *arg,
                None => positionals
                    .last()
                    .filter(|a| a.get_num_args().is_some_and(|n| n.max_values() > 1))?,
            }
        }
    };
    Some(Wanted {
        kind: Kind::of(arg)?,
        project,
    })
}

/// A path as the shell has it on the line, before the shell reads it: quotes around it,
/// spaces after a backslash and a leading `~/` are read as the shell would (bash hands the word
/// over as typed).
fn unquote(word: &str) -> PathBuf {
    let bare = match word.as_bytes() {
        [q @ (b'\'' | b'"'), .., last] if last == q && word.len() > 1 => &word[1..word.len() - 1],
        _ => word,
    };
    let bare = bare.replace("\\ ", " ");
    match bare.strip_prefix("~/") {
        Some(rest) => match std::env::var_os("HOME") {
            Some(home) => Path::new(&home).join(rest),
            None => PathBuf::from(bare),
        },
        None => PathBuf::from(bare),
    }
}

/// The option of `cmd` called `--name`, when it takes a value.
fn long<'a>(cmd: &'a Command, name: &str) -> Option<&'a Arg> {
    cmd.get_arguments()
        .find(|a| {
            a.get_long() == Some(name) || a.get_all_aliases().is_some_and(|al| al.contains(&name))
        })
        .filter(|a| takes_a_value(a))
}

/// Whether an option takes a value that must come after it (`--muted`, whose value may be left
/// out, does not count).
fn takes_a_value(arg: &Arg) -> bool {
    arg.get_action().takes_values() && arg.get_num_args().is_none_or(|n| n.min_values() > 0)
}

/// The IDs of `kind` in `project`, each with a few words about it.
pub fn ids(kind: Kind, project: &Project, path: &Path) -> Vec<(String, String)> {
    match kind {
        Kind::Clip => project
            .tracks
            .iter()
            .flat_map(|t| t.clips.iter().flatten().map(move |c| (t, c)))
            .map(|(t, c)| {
                let what = match (&c.asset, &c.text) {
                    (Some(asset), _) => asset.clone(),
                    (None, Some(text)) => format!("\"{}\"", short(text)),
                    (None, None) => String::new(),
                };
                let end = c.end().map(format_time).unwrap_or_default();
                let at = format!("{}–{end}", format_time(c.start));
                (
                    c.id.clone(),
                    format!("{} {at} {what}", t.id).trim_end().to_owned(),
                )
            })
            .collect(),
        Kind::Track | Kind::SubtitleTrack => project
            .tracks
            .iter()
            .filter(|t| kind == Kind::Track || t.kind == TrackKind::Subtitle)
            .map(|t| {
                let kind = serde_json::to_value(t.kind)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                let about = match &t.name {
                    Some(name) => format!("{kind} \"{}\"", short(name)),
                    None => kind,
                };
                (t.id.clone(), about)
            })
            .collect(),
        Kind::Asset => project
            .assets
            .iter()
            .map(|a| {
                let kind = serde_json::to_value(a.kind)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                (a.id.clone(), format!("{kind} {}", a.path))
            })
            .collect(),
        Kind::Marker => project
            .markers
            .iter()
            .flatten()
            .map(|m| {
                let about = match &m.label {
                    Some(label) => format!("{} {}", format_time(m.time), short(label)),
                    None => format_time(m.time),
                };
                (m.id.clone(), about)
            })
            .collect(),
        Kind::Job => Jobs::of(path)
            .list()
            .into_iter()
            .rev()
            .map(|job| {
                let state = serde_json::to_value(job.state)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                let output = job
                    .output
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                (job.id, format!("{state} {output}").trim_end().to_owned())
            })
            .collect(),
    }
}

/// The first 30 characters of `text` on one line.
fn short(text: &str) -> String {
    let line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > 30 {
        format!("{}…", line.chars().take(29).collect::<String>())
    } else {
        line
    }
}

/// The largest project file `complete-ids` reads: a project is far smaller, so a bigger file is
/// not one.
const PROJECT_MAX: u64 = 64 << 20;

/// `tandemcut complete-ids -- <words>`: the IDs the word at the cursor can be, one
/// `id<TAB>description` a line. Silent, with nothing printed, whenever there is nothing to offer.
///
/// The project can come from any folder the user is in, a cloned one included, so nothing in it
/// is trusted: only IDs a shell takes as they are ([`plain_id`]) are printed, control characters
/// in descriptions become spaces so they cannot reach the terminal, and a `--project` that is not
/// a file of a sensible size (a link to `/dev/zero`, a pipe) is not opened.
pub fn print(cli: &Command, words: &[String], dir: &Path) {
    let Some(wanted) = wanted(cli, words) else {
        return;
    };
    let path = match wanted.project {
        Some(path) => dir.join(path),
        None => match tandemcut_core::find_project(dir) {
            Ok(path) => path,
            Err(_) => return,
        },
    };
    let a_file = std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= PROJECT_MAX);
    if !a_file {
        return;
    }
    let Ok(project) = tandemcut_core::read_file(&path) else {
        return;
    };
    for (id, about) in ids(wanted.kind, &project, &path) {
        if plain_id(&id) {
            let about: String = about
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            println!("{id}\t{about}");
        }
    }
}

/// Whether a shell can take `id` as it is: letters, digits, `_` and `-`, not first a `-`. The IDs
/// tandemcut makes are all such; a hand-edited file can hold any string, and one with `$(…)`,
/// `;` or a space would run or split when a shell's completion inserts it.
fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `cmd` without its hidden subcommands and arguments: clap's scripts offer those too
/// (`complete-ids`, `preview-copy`, `help-markdown`).
fn visible(cmd: &Command) -> Command {
    let mut out = Command::new(cmd.get_name().to_owned())
        .args(cmd.get_arguments().filter(|a| !a.is_hide_set()).cloned())
        .visible_aliases(
            cmd.get_visible_aliases()
                .map(str::to_owned)
                .collect::<Vec<_>>(),
        )
        .disable_help_subcommand(cmd.is_disable_help_subcommand_set())
        .disable_help_flag(cmd.is_disable_help_flag_set())
        .disable_version_flag(cmd.is_disable_version_flag_set());
    if let Some(about) = cmd.get_about() {
        out = out.about(about.clone());
    }
    if let Some(version) = cmd.get_version() {
        out = out.version(version.to_owned());
    }
    for sub in cmd.get_subcommands().filter(|s| !s.is_hide_set()) {
        out = out.subcommand(visible(sub));
    }
    out
}

/// The completion script for `shell`: clap's, wrapped so that IDs come from `complete-ids`
/// first. Other shells get clap's script as it is.
pub fn script(shell: Shell, cli: &Command) -> String {
    let mut shown = visible(cli);
    let mut out = Vec::new();
    clap_complete::generate(shell, &mut shown, "tandemcut", &mut out);
    let cli = &shown;
    let script = String::from_utf8_lossy(&out).into_owned();
    match shell {
        Shell::Bash => {
            let wrapped = script.replace("complete -F _tandemcut ", "complete -F _tandemcut_ids ");
            format!("{wrapped}\n{BASH}")
        }
        Shell::Zsh => {
            let wrapped = script.replacen("_tandemcut() {", "_tandemcut_clap() {", 1);
            // The function the file defines last is the one compdef and the autoload call use,
            // so ours goes in before the closing lines that call it.
            match wrapped.rfind("\nif [ \"$funcstack[1]\" = \"_tandemcut\" ]") {
                Some(at) => format!("{}\n{ZSH}{}", &wrapped[..at], &wrapped[at..]),
                None => format!("{wrapped}\n{ZSH}"),
            }
        }
        Shell::Fish => {
            // Fish completes an option's value only from completions given for that option, so
            // each option that takes IDs gets one; `complete-ids` says when it applies.
            let mut names: Vec<&str> = Vec::new();
            each_arg(cli, &mut |arg| {
                if let (Some(_), Some(name)) = (Kind::of(arg), arg.get_long())
                    && !names.contains(&name)
                {
                    names.push(name);
                }
            });
            let mut out = format!("{script}\n{FISH}");
            for name in names {
                out.push_str(&format!("complete -c tandemcut -n '__tandemcut_ids | string length -q' -l {name} -f -r -a '(__tandemcut_ids)'\n"));
            }
            out
        }
        _ => script,
    }
}

/// Calls `f` with every argument of `cmd` and its subcommands.
pub fn each_arg<'a>(cmd: &'a Command, f: &mut impl FnMut(&'a Arg)) {
    cmd.get_arguments().for_each(&mut *f);
    for sub in cmd.get_subcommands() {
        each_arg(sub, f);
    }
}

const BASH: &str = r#"# IDs from the project (tandemcut complete-ids), then clap's completion.
# Each ID is matched in a loop, never through `compgen -W`, which would expand `$(...)` in it.
_tandemcut_ids() {
    local ids cur id rest pre=""
    ids="$(command tandemcut complete-ids -- "${COMP_WORDS[@]:0:COMP_CWORD+1}" 2>/dev/null)"
    if [[ -n "$ids" ]]; then
        cur="${COMP_WORDS[COMP_CWORD]}"
        [[ "$cur" == "=" ]] && cur=""
        if [[ "$cur" == --*=* ]]; then
            [[ "$COMP_WORDBREAKS" == *=* ]] || pre="${cur%%=*}="
            cur="${cur#*=}"
        fi
        COMPREPLY=()
        while IFS=$'\t' read -r id rest; do
            [[ "$id" == "$cur"* ]] && COMPREPLY+=("$pre$id")
        done <<< "$ids"
        type compopt >/dev/null 2>&1 && compopt +o default +o bashdefault 2>/dev/null
        return 0
    fi
    _tandemcut "$@"
}
"#;

const ZSH: &str = r#"# IDs from the project (tandemcut complete-ids), then clap's completion.
_tandemcut() {
    local -a ids
    ids=(${(f)"$(command tandemcut complete-ids -- "${(@Q)words[1,CURRENT]}" 2>/dev/null)"})
    if (( ${#ids} )); then
        ids=("${(@)ids/$'\t'/:}")
        [[ $PREFIX == --*=* ]] && compset -P '*='
        _describe -t ids 'ID' ids
        return
    fi
    _tandemcut_clap "$@"
}
"#;

const FISH: &str = r#"# IDs from the project (tandemcut complete-ids).
function __tandemcut_ids
    command tandemcut complete-ids -- (commandline -opc) (commandline -ct) 2>/dev/null
end
complete -c tandemcut -n '__tandemcut_ids | string length -q' -f -a '(__tandemcut_ids)'
"#;

#[cfg(test)]
mod tests {
    use super::*;

    use clap::CommandFactory;

    /// Every argument that names an existing clip, track, asset, marker or job says so by its
    /// value name; the ones left are the new IDs a command is asked to give (`--id`, `--new-id`)
    /// and hidden ones.
    #[test]
    fn arguments_that_name_things_have_a_kind() {
        let mut cli = crate::Cli::command();
        cli.build();
        let mut tagged = 0;
        each_arg(&cli, &mut |arg| {
            let named = [
                "id", "track", "into", "clip", "asset", "to_track", "job", "font",
            ];
            if Kind::of(arg).is_some() {
                tagged += 1;
            } else if named.contains(&arg.get_id().as_str())
                && !arg.is_hide_set()
                && arg.get_long() != Some("id")
            {
                panic!("{} has no ID kind", arg.get_id());
            }
        });
        assert!(tagged >= 20, "{tagged}");
    }

    #[test]
    fn short_text_stays_and_long_text_is_cut() {
        assert_eq!(short("Day\none"), "Day one");
        assert_eq!(short(&"x".repeat(40)).chars().count(), 30);
    }
}
