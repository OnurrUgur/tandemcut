//! Completion of IDs (#130): `tandemcut complete-ids`, and the scripts of
//! `tandemcut completions` that call it, run as the real binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!(
            "tandemcut-completion-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tandemcut(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .args(args)
        .current_dir(dir)
        .env("TANDEMCUT_ACTOR", "agent:claude-code")
        .output()
        .unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = tandemcut(dir, args);
    assert!(
        out.status.success(),
        "{args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// What `complete-ids` offers for a line ending at `line`'s last word: the IDs, in order.
fn ids(dir: &Path, line: &[&str]) -> Vec<String> {
    let mut args = vec!["complete-ids", "--", "tandemcut"];
    args.extend(line);
    let out = tandemcut(dir, &args);
    assert!(out.status.success(), "{line:?}");
    assert!(out.stderr.is_empty(), "{line:?}: quiet on stderr");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.split('\t').next().unwrap().to_owned())
        .collect()
}

/// The fixture project of the core's tests as `film.tandem.json`: tracks t_main (video), t_text,
/// t_subs (subtitle) and t_music, clips c_1 to c_4, assets a_talk, a_music and a_font. Then two
/// markers and a finished render job.
fn sample(name: &str) -> Scratch {
    let dir = Scratch::new(name);
    let d = &dir.0;
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tandemcut-core/tests/fixtures/valid/minimal.json");
    std::fs::copy(fixture, d.join("film.tandem.json")).unwrap();
    ok(
        d,
        &["marker", "add", "--at", "1:12.5", "--label", "cut here"],
    );
    ok(d, &["marker", "add", "--at", "3"]);
    let jobs = d.join(".film.tandem.jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    let job = serde_json::json!({
        "id": "j19c1f2a3b4c00042", "state": "done", "percent": 100.0, "frame": 210,
        "frames": 210, "fps": 90.0, "eta_s": 0.0, "peak_rss_mb": null,
        "output": d.join("film.mp4"), "width": 1080, "height": 1920, "engine": "cpu",
        "project": d.join("film.tandem.json"), "rev": 2, "pid": 1,
        "started_at": "2026-12-16T03:00:00Z", "ended_at": "2026-12-16T03:00:03Z", "error": null
    });
    std::fs::write(
        jobs.join("j19c1f2a3b4c00042.json"),
        serde_json::to_string(&job).unwrap(),
    )
    .unwrap();
    dir
}

const CLIPS: [&str; 4] = ["c_1", "c_2", "c_3", "c_4"];
const TRACKS: [&str; 4] = ["t_main", "t_text", "t_subs", "t_music"];

#[test]
fn every_argument_that_names_something_gets_its_ids() {
    let dir = sample("kinds");
    let d = &dir.0;
    for line in [
        &["clip", "trim", ""][..],
        &["clip", "split", "c"],
        &["clip", "move", ""],
        &["clip", "rm", ""],
        &["clip", "set", ""],
        &["text", "set", ""],
        &["transcribe", "--clip", ""],
        &["clip", "rm", "--json", ""],
    ] {
        assert_eq!(ids(d, line), CLIPS, "{line:?}");
    }
    for line in [
        &["clip", "add", "--track", ""][..],
        &["clip", "move", "c_1", "--track", ""],
        &["text", "add", "Hi", "--duration", "2", "--track", ""],
        &["track", "rm", ""],
        &["track", "set", ""],
        &["add", "a.mp4", "--to-track", ""],
        &["transcribe", "--track", ""],
    ] {
        assert_eq!(ids(d, line), TRACKS, "{line:?}");
    }
    for line in [
        &["subs", "import", "a.srt", "--into", ""][..],
        &["subs", "export", "a.srt", "--track", ""],
        &["subs", "style", "--preset", "clean", "--track", ""],
        &["transcribe", "--clip", "c_1", "--into", ""],
    ] {
        assert_eq!(ids(d, line), ["t_subs"], "{line:?}");
    }
    assert_eq!(
        ids(d, &["clip", "add", "--asset", ""]),
        ["a_talk", "a_music", "a_font"]
    );
    assert_eq!(ids(d, &["marker", "rm", ""]), ["m_1", "m_2"]);
    assert_eq!(ids(d, &["render", "status", ""]), ["j19c1f2a3b4c00042"]);
    assert_eq!(ids(d, &["render", "cancel", ""]), ["j19c1f2a3b4c00042"]);
}

#[test]
fn each_id_comes_with_a_few_words_about_it() {
    let dir = sample("words");
    let d = &dir.0;
    let lines = |line: &[&str]| {
        let mut args = vec!["complete-ids", "--", "tandemcut"];
        args.extend(line);
        ok(d, &args)
    };
    let clips = lines(&["clip", "rm", ""]);
    assert!(
        clips.contains("c_1\tt_main 0:00.000–0:05.000 a_talk\n"),
        "{clips}"
    );
    assert!(
        clips.contains("c_3\tt_text 0:01.000–0:03.000 \"Hello\"\n"),
        "{clips}"
    );
    assert!(lines(&["track", "rm", ""]).contains("t_subs\tsubtitle\n"));
    assert!(lines(&["clip", "add", "--asset", ""]).contains("a_music\taudio media/lofi.mp3\n"));
    assert_eq!(
        lines(&["marker", "rm", ""]),
        "m_1\t1:12.500 cut here\nm_2\t0:03.000\n"
    );
    assert_eq!(
        lines(&["render", "status", ""]),
        "j19c1f2a3b4c00042\tdone film.mp4\n"
    );
}

#[test]
fn option_values_given_with_an_equals_sign_are_read_too() {
    let dir = sample("equals");
    let d = &dir.0;
    // zsh and fish keep `--into=` in one word; bash splits it into `--into`, `=`.
    assert_eq!(ids(d, &["transcribe", "--into="]), ["t_subs"]);
    assert_eq!(ids(d, &["transcribe", "--into", "="]), ["t_subs"]);
    assert_eq!(ids(d, &["transcribe", "--into", "=", ""]), ["t_subs"]);
    assert_eq!(
        ids(d, &["clip", "add", "--track=t_main", "--asset", ""]).len(),
        3
    );
}

#[test]
fn nothing_is_offered_where_no_id_goes() {
    let dir = sample("elsewhere");
    let d = &dir.0;
    for line in [
        &[""][..],
        &["cl"],
        &["clip", ""],
        &["clip", "rm", "-"],
        &["clip", "rm", "c_1", ""],
        &["clip", "trim", "c_1", "--out", ""],
        &["clip", "add", "--id", ""],
        &["clip", "split", "c_1", "--new-id", ""],
        &["track", "set", "t_main", "--muted", ""],
        &["add", ""],
        &["transcribe", "--clip", "c_1", "--model", ""],
        &["clip", "rm", "--", "--x", ""],
    ] {
        assert!(ids(d, line).is_empty(), "{line:?}");
    }
}

#[test]
fn the_project_is_the_one_on_the_line_or_the_only_one_in_the_folder() {
    let dir = sample("project");
    let d = &dir.0;
    let elsewhere = Scratch::new("project-elsewhere");
    let e = &elsewhere.0;
    // No project here: nothing, and nothing on stderr.
    assert!(ids(e, &["marker", "rm", ""]).is_empty());
    let film = d.join("film.tandem.json");
    let film = film.to_str().unwrap();
    assert_eq!(
        ids(e, &["marker", "rm", "--project", film, ""]),
        ["m_1", "m_2"]
    );
    assert_eq!(
        ids(e, &["marker", "--project", film, "rm", ""]),
        ["m_1", "m_2"]
    );
    assert_eq!(
        ids(e, &["render", "status", "--project", film, ""]).len(),
        1
    );
    // A path that is not a project, or two projects in the folder: nothing.
    assert!(ids(e, &["marker", "rm", "--project", "nope.tandem.json", ""]).is_empty());
    std::fs::copy(film, d.join("other.tandem.json")).unwrap();
    assert!(ids(d, &["marker", "rm", ""]).is_empty());
}

/// The directory holding the binary, first on `PATH`, so the scripts find this `tandemcut`.
fn path_with_binary() -> String {
    let bin = Path::new(env!("CARGO_BIN_EXE_tandemcut")).parent().unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    format!("{}:{path}", bin.display())
}

/// Whether `shell` is installed. On CI it must be (the workflow installs fish), so a missing
/// shell fails there rather than passing unseen; elsewhere its test is skipped, said on stderr.
fn shell_exists(shell: &str) -> bool {
    let here = Command::new(shell)
        .arg("-c")
        .arg("exit 0")
        .output()
        .is_ok_and(|o| o.status.success());
    if !here {
        assert!(
            std::env::var_os("CI").is_none(),
            "{shell} is not installed on CI"
        );
        eprintln!("no {shell} here; skipped");
    }
    here
}

/// Runs `script` in `shell` in the sample project, with the completion script in `$1`.
fn run_shell(shell: &str, dir: &Path, completion: &str, script: &str) -> String {
    let file = dir.join(format!("completion.{shell}"));
    std::fs::write(&file, completion).unwrap();
    let out = Command::new(shell)
        .args(["-c", script, shell])
        .arg(&file)
        .current_dir(dir)
        .env("PATH", path_with_binary())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{shell}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn bash_offers_ids_and_still_completes_commands() {
    if !shell_exists("bash") {
        return;
    }
    let dir = sample("bash");
    let d = &dir.0;
    let script = ok(d, &["completions", "bash"]);
    let out = run_shell(
        "bash",
        d,
        &script,
        r#"source "$1"
t() {
    COMP_WORDS=("$@"); COMP_CWORD=$(( ${#COMP_WORDS[@]} - 1 )); COMPREPLY=()
    _tandemcut_ids tandemcut "${COMP_WORDS[COMP_CWORD]}" "${COMP_WORDS[COMP_CWORD-1]}"
    echo "${COMPREPLY[*]}"
}
t tandemcut marker rm ""
t tandemcut clip move c_1 --track t_m
t tandemcut transcribe --into = ""
t tandemcut mar
t tandemcut clip trim c_1 --ou
complete -p tandemcut
t tandemcut marker rm zz
COMP_WORDBREAKS=$' \t\n'
t tandemcut transcribe --into=
t tandemcut marker rm --project "'film.tandem.json'" m"#,
    );
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "m_1 m_2");
    assert_eq!(lines[1], "t_main t_music");
    assert_eq!(lines[2], "t_subs");
    assert_eq!(lines[3], "marker");
    assert_eq!(lines[4], "--out");
    assert!(lines[5].contains("-F _tandemcut_ids"), "{out}");
    // IDs exist but none starts with `zz`: nothing, not the folder's files.
    assert_eq!(lines[6], "");
    // Where `=` does not split words (bash 3.2 on macOS can), the option stays in the word.
    assert_eq!(lines[7], "--into=t_subs");
    assert_eq!(lines[8], "m_1 m_2");
}

#[test]
fn zsh_offers_ids_with_their_descriptions() {
    if !shell_exists("zsh") {
        return;
    }
    let dir = sample("zsh");
    let d = &dir.0;
    let script = ok(d, &["completions", "zsh"]);
    // Without compinit: `_describe` and clap's function stand in, to show what each is given.
    let out = run_shell(
        "zsh",
        d,
        &script,
        r#"compdef() { : }
source "$1"
_describe() { print -rl -- "${(@P)${@[-1]}}" }
_tandemcut_clap() { print -r -- clap }
compset() { print -r -- "compset $*"; PREFIX=${PREFIX#*=} }
words=(tandemcut marker rm ''); CURRENT=4; _tandemcut
words=(tandemcut mar); CURRENT=2; _tandemcut
words=(tandemcut transcribe --into=); CURRENT=3; PREFIX=--into=; _tandemcut; PREFIX=
mkdir -p sub; cd sub
words=(tandemcut marker rm --project "'../film.tandem.json'" ''); CURRENT=6; _tandemcut"#,
    );
    assert_eq!(
        out,
        "m_1:1:12.500 cut here\nm_2:0:03.000\nclap\n\
         compset -P *=\nt_subs:subtitle\n\
         m_1:1:12.500 cut here\nm_2:0:03.000\n"
    );
}

#[test]
fn fish_offers_ids_for_arguments_and_options() {
    if !shell_exists("fish") {
        return;
    }
    let dir = sample("fish");
    let d = &dir.0;
    let script = ok(d, &["completions", "fish"]);
    let out = run_shell(
        "fish",
        d,
        &script,
        r#"source $argv[-1]
complete -C 'tandemcut marker rm '
echo ==
complete -C 'tandemcut clip move c_1 --track t_m'
echo ==
complete -C 'tandemcut transcribe --into='
echo ==
complete -C 'tandemcut mar'"#,
    );
    let parts: Vec<&str> = out.split("==\n").collect();
    assert_eq!(parts[0], "m_1\t1:12.500 cut here\nm_2\t0:03.000\n");
    assert_eq!(parts[1], "t_main\tvideo\nt_music\taudio\n");
    assert_eq!(parts[2], "--into=t_subs\tsubtitle\n");
    assert!(parts[3].starts_with("marker\t"), "{out}");
}

/// IDs a shell could run or split (`$(…)`, `;`, a space, a leading `-`) are never printed, and
/// control characters in the words about an ID (terminal escapes, tabs) become spaces (#166).
#[test]
fn ids_a_shell_could_run_are_left_out_and_escapes_are_blanked() {
    let dir = sample("unsafe");
    let d = &dir.0;
    let file = d.join("film.tandem.json");
    let mut project: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    project["markers"] = serde_json::json!([
        {"id": "$(touch pwned)", "time": 1, "label": "a"},
        {"id": "m_1;touch pwned", "time": 1, "label": "b"},
        {"id": "-rf", "time": 1, "label": "c"},
        {"id": "m 2", "time": 1, "label": "d"},
        {"id": "m_9", "time": 2, "label": "red\u{1b}[31m\tnext\nline"},
    ]);
    std::fs::write(&file, serde_json::to_string(&project).unwrap()).unwrap();
    assert_eq!(
        ok(d, &["complete-ids", "--", "tandemcut", "marker", "rm", ""]),
        "m_9\t0:02.000 red [31m next line\n"
    );
    assert!(!d.join("pwned").exists());
}

/// Runs `complete-ids` for `line` in `dir` and fails if it has not ended within ten seconds:
/// reading `/dev/zero` or a pipe as a project or a job record would never end.
#[cfg(unix)]
fn ids_soon(dir: &Path, line: &[&str]) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .args(["complete-ids", "--", "tandemcut"])
        .args(line)
        .current_dir(dir)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            panic!("{line:?} still running after ten seconds");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let out = child.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A project or a job record that is a device, a pipe or a link to one gives nothing, at once.
#[cfg(unix)]
#[test]
fn a_device_or_a_pipe_never_holds_up_the_tab_key() {
    let dir = sample("devices");
    let d = &dir.0;
    let jobs = d.join(".film.tandem.jobs");
    std::os::unix::fs::symlink("/dev/zero", jobs.join("jzero.json")).unwrap();
    assert_eq!(
        ids_soon(d, &["render", "status", ""]),
        "j19c1f2a3b4c00042\tdone film.mp4\n"
    );
    assert_eq!(
        ids_soon(d, &["marker", "rm", "--project", "/dev/zero", ""]),
        ""
    );
    let elsewhere = Scratch::new("devices-elsewhere");
    let e = &elsewhere.0;
    std::os::unix::fs::symlink("/dev/zero", e.join("zero.tandem.json")).unwrap();
    assert_eq!(ids_soon(e, &["marker", "rm", ""]), "");
    let fifo = d.join("pipe.tandem.json");
    let made = Command::new("mkfifo").arg(&fifo).status();
    if made.is_ok_and(|s| s.success()) {
        let fifo = fifo.to_str().unwrap();
        assert_eq!(ids_soon(d, &["marker", "rm", "--project", fifo, ""]), "");
    }
}

/// A `--project` value as the shell's line holds it, quoted or under `~`, is read as the shell
/// would read it.
#[test]
fn a_quoted_project_on_the_line_is_unquoted() {
    let dir = sample("quoted");
    let d = &dir.0;
    let spaced = d.join("my film.tandem.json");
    std::fs::copy(d.join("film.tandem.json"), &spaced).unwrap();
    let elsewhere = Scratch::new("quoted-elsewhere");
    let e = &elsewhere.0;
    let spaced = spaced.to_str().unwrap();
    for project in [
        format!("'{spaced}'"),
        format!("\"{spaced}\""),
        spaced.replace(' ', "\\ "),
    ] {
        assert_eq!(
            ids(e, &["marker", "rm", "--project", &project, ""]),
            ["m_1", "m_2"],
            "{project}"
        );
    }
}

/// The scripts offer no hidden command or option: `complete-ids`, `preview-copy` and
/// `help-markdown` are for tandemcut itself and its docs (#166).
#[test]
fn hidden_commands_are_not_offered() {
    let dir = Scratch::new("hidden");
    for shell in ["bash", "zsh", "fish", "elvish", "powershell"] {
        let script = ok(&dir.0, &["completions", shell]);
        for hidden in ["preview-copy", "help-markdown"] {
            assert!(!script.contains(hidden), "{shell} offers {hidden}");
        }
        for line in script.lines().filter(|l| l.contains("complete-ids")) {
            assert!(
                line.trim_start().starts_with('#')
                    || line.contains("command tandemcut complete-ids"),
                "{shell} offers complete-ids: {line}"
            );
        }
    }
}
