//! The `tandemcut` command line. Every command reads and writes the project file through
//! `tandemcut-core`, so any agent that can run a shell can edit a project.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{CommandFactory, Parser, Subcommand};
use tandemcut_core::{Issue, Preset, Project};

mod add;
mod complete;
mod doctor;
mod edit;
mod frame;
mod history;
mod models;
mod reference;
mod render;
mod summary;
mod transcribe;
mod transcribe_job;

use edit::{
    ClipCmd, Edit, EditOpts, MarkerCmd, PresetArg, SettingsCmd, SubsCmd, TextCmd, TrackCmd,
};

/// TandemCut: a video editor where you and your AI agent edit the same project.
///
/// Edit commands exit with 0 when the change was made, 1 for invalid input, 2 when the change
/// would make the project invalid, 3 on a conflict with another change, and 4 when a track is
/// locked. Set TANDEMCUT_ACTOR (for example agent:claude-code) to sign your changes in the log;
/// unsigned changes are logged as cli. Set TANDEMCUT_SESSION (any ID you choose, such as one per
/// task) to log several commands as one session that `tandemcut undo --session <ID>` takes back.
#[derive(Debug, Parser)]
#[command(name = "tandemcut", version, about, long_about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Create an empty project file, <NAME>.tandem.json.
    #[command(after_help = "Example:\n  tandemcut new my-video --preset vertical --fps 30")]
    New {
        /// Project name; the file is written as <NAME>.tandem.json.
        name: String,
        /// Output size: vertical 1080x1920 (9:16), horizontal 1920x1080 (16:9), square 1080x1080.
        #[arg(long, value_enum, default_value_t = PresetArg::Vertical)]
        preset: PresetArg,
        /// Frames per second.
        #[arg(long, default_value_t = 30.0)]
        fps: f64,
    },
    /// Check a project file. Exits with 0 when it is valid, 1 when it is not.
    #[command(
        after_help = "Fields that do nothing, such as a title's style.y, are printed as warnings on stderr; they do not make the file invalid.\n\nExamples:\n  tandemcut validate\n  tandemcut validate my-video.tandem.json --json"
    )]
    Validate {
        /// The project file. Default: the only *.tandem.json in the current folder.
        file: Option<PathBuf>,
        /// Print the problems as a JSON array of {path, code, message} (an empty array when valid).
        /// Warnings stay on stderr.
        #[arg(long)]
        json: bool,
    },
    /// Print the JSON Schema of the project format.
    #[command(after_help = "Example:\n  tandemcut schema > tandemcut.schema.json")]
    Schema,
    /// List the logged changes, newest last: who changed what, and what was undone.
    #[command(
        after_help = "Examples:\n  tandemcut log\n  tandemcut log --by agent --last 5\n  tandemcut log --json\n\nTimes are UTC."
    )]
    Log(history::LogArgs),
    /// Show what is in the project: each track's clips with their times and files, captions,
    /// gaps and overlaps, markers and the last changes. Changes nothing.
    #[command(
        after_help = "Examples:\n  tandemcut summary\n  tandemcut summary --json\n\nTimes are m:ss.mmm on the timeline; \"at\" is the part of the source file used. A long track shows its first and last clips; --json lists every clip, with times in seconds."
    )]
    Summary(summary::SummaryArgs),
    /// Write one frame of the edit, or a contact sheet of frames across it, as a JPEG: what the
    /// render would show there, captions included, without rendering. Changes nothing. A video
    /// with keyframes far apart is read from its preview copy once that is ready: close to the
    /// render's frame, but not bit for bit the same.
    #[command(
        after_help = "Examples:\n  tandemcut frame --at 0:12.5 -o frame.jpg\n  tandemcut frame --at 3 --width 480 -o small.jpg\n  tandemcut frame --sheet 12 -o sheet.jpg\n\nA time shows the frame of the timeline it falls on (at 30 fps, 0:12.51 is the frame at 0:12.500). A sheet takes each frame from the middle of its share of the edit and labels it with its time."
    )]
    Frame(frame::FrameArgs),
    /// Render the project to an MP4, as a job other shells can follow and cancel: `render
    /// status` and `render cancel`. The render works on the project as it is when it starts.
    #[command(
        after_help = "Examples:\n  tandemcut render\n  tandemcut render -o out/film.mp4 --preset 720p\n  tandemcut render --detach\n  tandemcut render status\n  tandemcut render cancel j19c1f2a3b4c00042\n\nEdits made while it renders change nothing in it. One render per project at a time: another exits with 3. A render that fails exits with 5 and one that is cancelled with 6; neither writes the output. Jobs are kept in .<name>.tandem.jobs/ next to the project."
    )]
    Render(render::RenderArgs),
    /// Serve every edit as a tool to an MCP client, such as Claude Code, over stdin and stdout.
    #[command(
        after_help = "Example (Claude Code):\n  claude mcp add tandemcut -- tandemcut mcp\n\nThe server works on --project, or on the only *.tandem.json in the folder it starts in; the agent can also call open_project or new_project. The agent reaches only media inside that folder, and inside each --allow-media folder. Changes are logged as agent:<client name>, or TANDEMCUT_ACTOR when set."
    )]
    Mcp {
        /// The project file. Default: the only *.tandem.json in the current folder.
        #[arg(long, value_name = "FILE")]
        project: Option<PathBuf>,
        /// A folder outside the current one whose media the agent may use too. Repeat it for
        /// more. Without it, the agent reaches only files inside the folder the server starts in.
        #[arg(long, value_name = "DIR")]
        allow_media: Vec<PathBuf>,
    },
    /// Take back a change: the newest one, the newest by an author, one batch, one change, or a
    /// whole session. If a later change touched the same things, nothing changes (exit 3).
    #[command(
        after_help = "Examples:\n  tandemcut undo\n  tandemcut undo --by agent\n  tandemcut undo --rev 18\n  tandemcut undo --session s3f9c2a7b1d04e6a8\n\nUndo is itself a logged change, so it shows in tandemcut log and can be redone."
    )]
    Undo(history::UndoArgs),
    /// Take back the newest undo, as long as nothing but undo and redo happened since.
    #[command(after_help = "Example:\n  tandemcut redo")]
    Redo(history::RedoArgs),
    /// Print a shell completion script for bash, zsh, fish, elvish or PowerShell.
    #[command(after_help = COMPLETIONS_HELP)]
    Completions {
        /// The shell to complete in.
        shell: clap_complete::Shell,
    },
    /// The IDs the word at the cursor can be, for the completion scripts.
    #[command(hide = true)]
    CompleteIds {
        /// The words of the line up to the cursor, the program's name first and the word at the
        /// cursor (possibly empty) last.
        #[arg(allow_hyphen_values = true, trailing_var_arg = true)]
        words: Vec<String>,
    },
    /// Add, trim, split, move, remove or change clips.
    Clip {
        #[command(subcommand)]
        cmd: ClipCmd,
        #[command(flatten)]
        opts: EditOpts,
    },
    /// Add or change titles and labels: text clips on a text track.
    Text {
        #[command(subcommand)]
        cmd: TextCmd,
        #[command(flatten)]
        opts: EditOpts,
    },
    /// Add, remove, rename, mute or lock tracks.
    Track {
        #[command(subcommand)]
        cmd: TrackCmd,
        #[command(flatten)]
        opts: EditOpts,
    },
    /// Add or remove timeline markers.
    Marker {
        #[command(subcommand)]
        cmd: MarkerCmd,
        #[command(flatten)]
        opts: EditOpts,
    },
    /// Import or export .srt subtitles.
    Subs {
        #[command(subcommand)]
        cmd: SubsCmd,
        #[command(flatten)]
        opts: EditOpts,
    },
    /// Change the output size, frame rate or background color.
    #[command(
        after_help = "Examples:\n  tandemcut settings --preset horizontal\n  tandemcut settings --fps 25 --background \"#101010\"\n\nChanging the size keeps video and image clips on screen: video fills the frame and images fit inside it, unless a clip's framing or transform says otherwise. Text and captions are placed in proportions of the frame, so they move with it, and a caption or title line wider than the frame wraps. A size in pixels (--size, subs style) stays as set, so check a frame after the change. An outline may be at most its text size, and without a size the default size follows the output height, so a smaller output can be refused when an outline is now wider than the text."
    )]
    Settings {
        #[command(flatten)]
        cmd: SettingsCmd,
        #[command(flatten)]
        opts: EditOpts,
    },
    /// Read what a media file holds: kind, length, size, rotation, frame rate and codecs.
    /// Changes nothing.
    #[command(
        after_help = "Examples:\n  tandemcut probe media/interview.mp4\n  tandemcut probe media/interview.mp4 --json\n\nResults are cached by path, size and modification time in the user cache folder (TANDEMCUT_CACHE_DIR to choose another)."
    )]
    Probe(add::ProbeArgs),
    /// Check what this machine can do: FFmpeg and its codecs, libass, whisper.cpp, the speech
    /// models and the cache folder. Downloads and writes nothing.
    #[command(
        after_help = "Examples:\n  tandemcut doctor\n  tandemcut doctor --json\n\nOne line per check: ok, warn or fail, and what to do. Exits with 1 when a check fails; a warning does not. In a bug report, paste the output of tandemcut doctor --json. It hashes each downloaded model, so it reads those files whole."
    )]
    Doctor(doctor::DoctorArgs),
    /// List or download the speech models transcribe uses. Changes no project.
    #[command(
        after_help = "Examples:\n  tandemcut models list\n  tandemcut models download small\n\nModels go in the user cache folder (TANDEMCUT_CACHE_DIR to choose another), never in a project, and are kept only when their SHA-256 matches the pinned one. Downloads use the curl command."
    )]
    Models {
        #[command(subcommand)]
        cmd: models::ModelsCmd,
    },
    /// Make captions from the speech in a clip, or in every clip of a track, with whisper.cpp.
    #[command(
        after_help = "Examples:\n  tandemcut transcribe --clip c_2\n  tandemcut transcribe --track t_1 --all --language tr\n  tandemcut transcribe --clip c_7 --into t_subs_2 --model medium\n\nOnly the captions inside each clip's time range are replaced, so a cut clip can be transcribed again. The speech and VAD models are downloaded on first use (see tandemcut models). Everything is one change (one undo step)."
    )]
    Transcribe {
        #[command(flatten)]
        cmd: transcribe::TranscribeCmd,
        #[command(flatten)]
        opts: EditOpts,
    },
    /// Add media files to the project as assets, and with --to-track as clips one after another.
    #[command(
        after_help = "Examples:\n  tandemcut add media/interview.mp4 media/music.mp3\n  tandemcut add media/broll-1.mp4 media/broll-2.mp4 --to-track t_1\n  tandemcut add logo.png --to-track t_1 --at 0:10\n\nKinds come from the file itself. Paths are stored relative to the project file. A clip covers the whole file; an image clip is 5 seconds. Everything is one change (one undo step)."
    )]
    Add {
        #[command(flatten)]
        cmd: add::AddCmd,
        #[command(flatten)]
        opts: EditOpts,
    },
    /// Make the preview copies of video files whose keyframes are far apart (#122). `add` and
    /// `frame` start it in the background; the previews read a copy once it is ready.
    #[command(hide = true)]
    PreviewCopy {
        /// The video files.
        files: Vec<PathBuf>,
    },
    /// Print the whole command line as Markdown: the page docs/cli.md holds (#127).
    #[command(hide = true)]
    HelpMarkdown,
    /// Apply a list of operations from a JSON file as one change (one undo step).
    #[command(
        after_help = "Example (ops.json holds [{\"op\": \"trim_clip\", \"args\": {\"id\": \"c_3\", \"out\": 9.4}}, {\"op\": \"remove_clip\", \"args\": {\"id\": \"c_4\"}}]):\n  tandemcut apply ops.json --base 12 --json\n\nThe file holds one operation, a list, or {\"ops\": [...]}; - reads standard input. Operations and their arguments: docs/project-format.md."
    )]
    Apply {
        /// The JSON file of operations, or - for standard input.
        file: PathBuf,
        #[command(flatten)]
        opts: EditOpts,
    },
}

const COMPLETIONS_HELP: &str = "\
Examples:
  zsh:   mkdir -p ~/.zfunc && tandemcut completions zsh > ~/.zfunc/_tandemcut
         then in ~/.zshrc, before compinit: fpath=(~/.zfunc $fpath)
  bash:  tandemcut completions bash > ~/.local/share/bash-completion/completions/tandemcut
  fish:  tandemcut completions fish > ~/.config/fish/completions/tandemcut.fish

Completes commands and options, and the clip, track, asset, marker and render job IDs of
the project: --project when it is on the line, else the only *.tandem.json in the folder.";

fn main() -> ExitCode {
    // Usage errors exit with 1 (invalid input): 2 means "validation failed" for edit commands.
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            return if e.use_stderr() {
                ExitCode::from(edit::EXIT_INVALID_INPUT)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    match run(cli.command) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<ExitCode> {
    match command {
        Command::New { name, preset, fps } => new(&name, preset.into(), fps),
        Command::Validate { file, json } => validate(file, json),
        Command::Schema => {
            print!("{}", tandemcut_core::schema_string());
            Ok(ExitCode::SUCCESS)
        }
        Command::Completions { shell } => {
            print!("{}", complete::script(shell, &Cli::command()));
            Ok(ExitCode::SUCCESS)
        }
        Command::CompleteIds { words } => {
            let mut cli = Cli::command();
            cli.build();
            let dir = std::env::current_dir().unwrap_or_default();
            complete::print(&cli, &words, &dir);
            Ok(ExitCode::SUCCESS)
        }
        Command::Clip { cmd, opts } => Ok(edit_run(Edit::Clip(cmd), &opts)),
        Command::Text { cmd, opts } => Ok(edit_run(Edit::Text(cmd), &opts)),
        Command::Track { cmd, opts } => Ok(edit_run(Edit::Track(cmd), &opts)),
        Command::Marker { cmd, opts } => Ok(edit_run(Edit::Marker(cmd), &opts)),
        Command::Subs { cmd, opts } => Ok(edit_run(Edit::Subs(cmd), &opts)),
        Command::Settings { cmd, opts } => Ok(edit_run(Edit::Settings(cmd), &opts)),
        Command::Apply { file, opts } => Ok(edit_run(Edit::Apply(file), &opts)),
        Command::Probe(args) => Ok(add::probe(args)),
        Command::Models { cmd } => models::run(cmd),
        Command::Doctor(args) => Ok(doctor::doctor(args)),
        Command::Add { cmd, opts } => Ok(edit_run(Edit::Add(cmd), &opts)),
        Command::Transcribe { cmd, opts } => Ok(edit_run(Edit::Transcribe(cmd), &opts)),
        Command::Summary(args) => Ok(summary::summary(args, here)),
        Command::Frame(args) => Ok(frame::frame(args, here)),
        Command::Render(args) => Ok(render::render(args, here)),
        Command::Log(args) => Ok(history::log(args, here)),
        Command::Mcp {
            project,
            allow_media,
        } => mcp(project, allow_media),
        Command::Undo(args) => Ok(history::undo(args, here)),
        Command::Redo(args) => Ok(history::redo(args, here)),
        Command::PreviewCopy { files } => Ok(preview_copy(&files)),
        Command::HelpMarkdown => {
            print!("{}", reference::markdown(Cli::command()));
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// `tandemcut preview-copy`: makes each file's copy, if it needs one and has none, at a low
/// priority, since nobody waits for it.
fn preview_copy(files: &[PathBuf]) -> ExitCode {
    tandemcut_render::lower_process_priority();
    let mut code = ExitCode::SUCCESS;
    for file in files {
        if let Err(e) = tandemcut_media::make_preview(file) {
            eprintln!("cannot make a preview copy of {}: {e}", file.display());
            code = ExitCode::FAILURE;
        }
    }
    code
}

/// Starts making the preview copies of `files` in the background ([`preview_copy`]). Never
/// fails: without a copy, previews read the source.
pub(crate) fn start_previews(files: &[PathBuf]) {
    if let Ok(program) = std::env::current_exe() {
        tandemcut_media::start_previews(&program, files);
    }
}

/// `tandemcut mcp`: stdout carries the protocol, so nothing else may print there.
fn mcp(project: Option<PathBuf>, allow_media: Vec<PathBuf>) -> Result<ExitCode> {
    let actor = match std::env::var("TANDEMCUT_ACTOR") {
        Ok(s) if !s.is_empty() => Some(
            s.parse()
                .map_err(|e: String| anyhow::anyhow!("TANDEMCUT_ACTOR: {e}"))?,
        ),
        _ => None,
    };
    let dir = std::env::current_dir().context("cannot read the current folder")?;
    let project = project.map(|p| dir.join(p));
    let allow_media = allow_media
        .into_iter()
        .map(|folder| {
            let folder = dir.join(folder);
            if folder.is_dir() {
                Ok(folder)
            } else {
                Err(anyhow::anyhow!(
                    "--allow-media {}: no such folder",
                    folder.display()
                ))
            }
        })
        .collect::<Result<Vec<_>>>()?;
    tandemcut_mcp::run_stdio(tandemcut_mcp::Options {
        dir,
        project,
        actor,
        program: std::env::current_exe().ok(),
        allow_media,
    })?;
    Ok(ExitCode::SUCCESS)
}

fn here() -> Result<PathBuf> {
    find_project(Path::new("."))
}

fn edit_run(edit: Edit, opts: &EditOpts) -> ExitCode {
    edit::run(edit, opts, || find_project(Path::new(".")))
}

fn new(name: &str, preset: Preset, fps: f64) -> Result<ExitCode> {
    let name = name.strip_suffix(".tandem.json").unwrap_or(name);
    if name.is_empty() {
        bail!("the project name cannot be empty");
    }
    // A project is created in the current folder; `cd` there first. This keeps `new ../x` from
    // writing somewhere unexpected and keeps asset paths relative to where the agent works.
    if name.contains(['/', '\\']) || name == "." || name == ".." {
        bail!(
            "{name:?} is not a plain name: projects are created in the current folder. \
             `cd` to the folder first, then run `tandemcut new <name>`"
        );
    }
    let path = PathBuf::from(format!("{name}.tandem.json"));
    let project = Project::new(preset, fps);
    let issues = tandemcut_core::validate(&project);
    if let Some(issue) = issues.first() {
        bail!("{issue}");
    }
    match tandemcut_core::write_new_file(&path, &project) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            bail!("{} already exists; pick another name", path.display());
        }
        Err(e) => return Err(e).with_context(|| format!("cannot write {}", path.display())),
    }
    let (w, h) = preset.size();
    println!("Created {} ({w}x{h}, {fps} fps).", path.display());
    Ok(ExitCode::SUCCESS)
}

fn validate(file: Option<PathBuf>, json: bool) -> Result<ExitCode> {
    let path = match file {
        Some(path) => path,
        None => find_project(Path::new("."))?,
    };
    let (issues, warnings): (Vec<Issue>, Vec<Issue>) = match tandemcut_core::read_file(&path) {
        Ok(project) => (
            tandemcut_core::validate(&project),
            tandemcut_core::unused_fields(&project, None),
        ),
        Err(tandemcut_core::LoadError::Io { source, .. }) => {
            return Err(source).with_context(|| format!("cannot read {}", path.display()));
        }
        Err(e) => (vec![e.to_issue()], Vec::new()),
    };
    // Fields that do nothing do not make the file invalid, and stay out of the JSON list of
    // problems (#150).
    for w in &warnings {
        eprintln!("warning: {w}");
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&issues)?);
    } else if issues.is_empty() {
        println!("{} is valid.", path.display());
    } else {
        for issue in &issues {
            println!("{issue}");
        }
        let n = issues.len();
        println!(
            "{} has {n} problem{}.",
            path.display(),
            if n == 1 { "" } else { "s" }
        );
    }
    Ok(if issues.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// The single `*.tandem.json` in `dir`, or a clear error when there are none or several.
fn find_project(dir: &Path) -> Result<PathBuf> {
    tandemcut_core::find_project(dir).map_err(anyhow::Error::msg)
}
