//! Edit commands for agents and people (issue #14): `clip`, `track`, `marker` and `apply`. Each
//! command builds operations from `tandemcut-core` and applies them as one batch through a
//! [`Session`], so it is locked, checked, logged and undoable like any other change.
//!
//! Exit codes are part of the interface: 0 ok, 1 invalid input, 2 validation failed, 3 conflict,
//! 4 locked track (5, a failed model download, is `tandemcut models`' own).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Map, Value, json};
use tandemcut_core::ops::{CLIP_FIELDS, SetArgs, SettingsArgs, TEXT_FIELDS};
use tandemcut_core::{
    Actor, ApplyError, Issue, Op, Preset, Project, Record, Session, TrackKind, srt,
};

use crate::transcribe_job::Progress;
use tandemcut_core::log::EXTERNAL_EDIT;
use tandemcut_core::time::{format_time, parse_time};

pub const EXIT_INVALID_INPUT: u8 = 1;
pub const EXIT_VALIDATION: u8 = 2;
pub const EXIT_CONFLICT: u8 = 3;
pub const EXIT_LOCKED: u8 = 4;

/// Options every edit command takes. They may come before or after the subcommand.
#[derive(Debug, Clone, Args)]
pub struct EditOpts {
    /// The project file. Default: the only *.tandem.json in the current folder.
    #[arg(long, global = true, value_name = "FILE")]
    pub project: Option<PathBuf>,
    /// The revision (`rev`) you read before deciding this change. If someone changed the file
    /// since, the change still applies when what it touches is unchanged; otherwise the command
    /// exits with 3 and shows the other change. Default: the file's current revision.
    #[arg(long, global = true, value_name = "REV")]
    pub base: Option<u64>,
    /// Print the result as JSON: {"ok", "rev", "changed", "created_ids", "warnings"} or {"ok": false, "error"}. `changed` is false when the edit set what was already there: nothing was logged.
    #[arg(long, global = true)]
    pub json: bool,
    /// Print the change as a JSON Patch (RFC 6902) and write nothing.
    #[arg(long, global = true)]
    pub dry_run: bool,
}

#[derive(Debug, Subcommand)]
pub enum ClipCmd {
    /// Add a media clip (with --asset) or a text clip (with --text) to a track.
    #[command(
        after_help = "Examples:\n  tandemcut clip add --track t_main --asset a_interview --in 12.5 --out 1:04.2\n  tandemcut clip add --track t_titles --text \"Day one\" --start 0 --duration 2.5\n  tandemcut clip add --track t_main --asset a_logo --start 4 --duration 3"
    )]
    Add {
        /// The track to add to.
        #[arg(long, value_name = "TRACK")]
        track: String,
        /// Media clips: the asset to use.
        #[arg(long, value_name = "ASSET", conflicts_with = "text")]
        asset: Option<String>,
        /// Text clips: the text to show (the track must be a text track).
        #[arg(long)]
        text: Option<String>,
        /// Where the clip begins on the timeline. Default: the end of the track.
        #[arg(long, value_parser = time_arg)]
        start: Option<f64>,
        /// Video and audio clips: start of the used part of the source. Default: 0.
        #[arg(long = "in", value_parser = time_arg)]
        source_in: Option<f64>,
        /// Video and audio clips: end of the used part of the source (or give --duration).
        #[arg(long = "out", value_parser = time_arg, conflicts_with = "duration")]
        source_out: Option<f64>,
        /// Length on the timeline. Needed for text and image clips; for video and audio clips,
        /// the same as --out minus --in.
        #[arg(long, value_parser = time_arg)]
        duration: Option<f64>,
        /// The new clip's ID. Default: the next free c_<n>.
        #[arg(long)]
        id: Option<String>,
    },
    /// Change where a clip starts, or which part of its source it uses.
    #[command(after_help = "Example:\n  tandemcut clip trim c_12 --out 9.4")]
    Trim {
        /// The clip ID.
        #[arg(value_name = "CLIP")]
        id: String,
        /// Where the clip begins on the timeline.
        #[arg(long, value_parser = time_arg)]
        start: Option<f64>,
        /// Video and audio clips: start of the used part of the source.
        #[arg(long = "in", value_parser = time_arg)]
        source_in: Option<f64>,
        /// Video and audio clips: end of the used part of the source.
        #[arg(long = "out", value_parser = time_arg)]
        source_out: Option<f64>,
        /// Text and image clips: length on the timeline.
        #[arg(long, value_parser = time_arg)]
        duration: Option<f64>,
    },
    /// Cut a clip in two at a project time.
    #[command(after_help = "Example:\n  tandemcut clip split c_3 --at 0:42.150")]
    Split {
        /// The clip ID.
        #[arg(value_name = "CLIP")]
        id: String,
        /// Project time of the cut; must be inside the clip.
        #[arg(long, value_parser = time_arg)]
        at: f64,
        /// ID of the right part. Default: the next free c_<n>.
        #[arg(long)]
        new_id: Option<String>,
    },
    /// Move a clip to another time, another track, or both.
    #[command(after_help = "Example:\n  tandemcut clip move c_3 --start 1:10 --track t_broll")]
    Move {
        /// The clip ID.
        #[arg(value_name = "CLIP")]
        id: String,
        /// The new start on the timeline.
        #[arg(long, value_parser = time_arg)]
        start: Option<f64>,
        /// The track to move to (same kind as the clip's track).
        #[arg(long, value_name = "TRACK")]
        track: Option<String>,
    },
    /// Remove a clip.
    #[command(after_help = "Example:\n  tandemcut clip rm c_3")]
    Rm {
        /// The clip ID.
        #[arg(value_name = "CLIP")]
        id: String,
    },
    /// Change a clip's volume, opacity, fades, text or any other field.
    #[command(
        after_help = "Examples:\n  tandemcut clip set c_5 --volume 0.4 --fade-out 0.5\n  tandemcut clip set c_6 --transition fade:0.5\n  tandemcut clip set c_9 --text \"Day two\"\n  tandemcut clip set c_5 --set 'transform={\"scale\":1.2}'  # null removes a field"
    )]
    Set {
        /// The clip ID.
        #[arg(value_name = "CLIP")]
        id: String,
        /// 0 to 2; 1 is unchanged.
        #[arg(long)]
        volume: Option<f64>,
        /// 0 to 1.
        #[arg(long)]
        opacity: Option<f64>,
        /// How long the clip takes to fade in from its start; 0 for none.
        #[arg(long, value_parser = time_arg)]
        fade_in: Option<f64>,
        /// How long the clip takes to fade out before its end; 0 for none.
        #[arg(long, value_parser = time_arg)]
        fade_out: Option<f64>,
        /// A cross-fade from the clip before it on its track, as fade:SECONDS, or none to remove
        /// it. The clip moves, if it must, to overlap that clip by those seconds (with none, to
        /// start where it ends).
        #[arg(long, value_name = "fade:SECONDS|none", value_parser = transition_arg)]
        transition: Option<TransitionArg>,
        /// Text clips: the text shown.
        #[arg(long)]
        text: Option<String>,
        /// Video and image clips with another shape than the project: fill or fit.
        #[arg(long, value_enum)]
        framing: Option<FramingArg>,
        /// Any field as KEY=JSON, for example transform={"scale":1.2}. Repeat for several.
        #[arg(long = "set", value_name = "KEY=JSON", value_parser = field_arg)]
        fields: Vec<(String, Value)>,
    },
}

/// Titles and labels: text clips on a text track (#27).
#[derive(Debug, Subcommand)]
pub enum TextCmd {
    /// Add a title or label. Without --track it goes on the only text track, which is made if
    /// the project has none.
    #[command(
        after_help = "Examples:\n  tandemcut text add \"3 tips\" --at 0.5 --duration 2.5\n  tandemcut text add \"3 tips for\\nfaster edits\" --duration 3 --size 72 --color '#FFD400' --y 0.15 --fade both\n\nWrite \\n in the text for a new line. Defaults: centered, white, 1/20 of the output height, no outline, no fade."
    )]
    Add {
        /// The text shown.
        text: String,
        /// Where the text appears on the timeline. Default: the end of the track.
        #[arg(long, value_parser = time_arg)]
        at: Option<f64>,
        /// How long the text stays.
        #[arg(long, value_parser = time_arg)]
        duration: f64,
        /// The text track. Default: the only one.
        #[arg(long, value_name = "TRACK")]
        track: Option<String>,
        #[command(flatten)]
        look: TextLook,
        /// The new clip's ID. Default: the next free c_<n>.
        #[arg(long)]
        id: Option<String>,
    },
    /// Change a title's text, timing, look or place. Fields you leave out stay as they are.
    #[command(
        after_help = "Examples:\n  tandemcut text set c_7 --text \"4 tips\"\n  tandemcut text set c_7 --x 0.25 --y 0.8 --outline 3 --fade in"
    )]
    Set {
        /// The text clip's ID.
        #[arg(value_name = "CLIP")]
        id: String,
        /// The text shown.
        #[arg(long)]
        text: Option<String>,
        /// Where the text appears on the timeline.
        #[arg(long, value_parser = time_arg)]
        at: Option<f64>,
        /// How long the text stays.
        #[arg(long, value_parser = time_arg)]
        duration: Option<f64>,
        #[command(flatten)]
        look: TextLook,
    },
}

/// How a title looks and where it stands.
#[derive(Debug, Clone, Default, Args)]
pub struct TextLook {
    /// Font size in pixels at the output size.
    #[arg(long)]
    pub size: Option<f64>,
    /// Text color, #RRGGBB or #RRGGBBAA.
    #[arg(long)]
    pub color: Option<String>,
    /// Width of a black outline in pixels; 0 for none.
    #[arg(long)]
    pub outline: Option<f64>,
    /// A font asset's ID.
    #[arg(long, conflicts_with = "family", value_name = "ASSET")]
    pub font: Option<String>,
    /// A font installed on the computer, by family name, such as Helvetica.
    #[arg(long)]
    pub family: Option<String>,
    /// Center of the text across the frame, from 0 (left) to 1 (right). Default 0.5.
    #[arg(long)]
    pub x: Option<f64>,
    /// Center of the text down the frame, from 0 (top) to 1 (bottom). Default 0.5.
    #[arg(long)]
    pub y: Option<f64>,
    /// Fade the text in, out, both or neither (0.3 s, at most half the clip).
    #[arg(long, value_enum)]
    pub fade: Option<FadeArg>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum FadeArg {
    In,
    Out,
    Both,
    None,
}

#[derive(Debug, Subcommand)]
pub enum TrackCmd {
    /// Add an empty track.
    #[command(after_help = "Example:\n  tandemcut track add --kind video --name \"B-roll\"")]
    Add {
        /// What the track holds; clips on it must be of this kind.
        #[arg(long, value_enum)]
        kind: KindArg,
        /// A name to show in the app. Default: none.
        #[arg(long)]
        name: Option<String>,
        /// The new track's ID. Default: the next free t_<n>.
        #[arg(long)]
        id: Option<String>,
        /// Position in the track list, from 0 (bottom of the stack). Default: on top.
        #[arg(long)]
        index: Option<usize>,
    },
    /// Remove an empty track.
    #[command(after_help = "Example:\n  tandemcut track rm t_4")]
    Rm {
        /// The track ID.
        #[arg(value_name = "TRACK")]
        id: String,
    },
    /// Rename, mute or lock a track. A locked track refuses every other change.
    #[command(
        after_help = "Examples:\n  tandemcut track set t_intro --locked\n  tandemcut track set t_music --muted false --name Music"
    )]
    Set {
        /// The track ID.
        #[arg(value_name = "TRACK")]
        id: String,
        /// The new name.
        #[arg(long)]
        name: Option<String>,
        /// Silence the track (--muted, or --muted false to hear it again).
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        muted: Option<bool>,
        /// Refuse every other change to the track (--locked, or --locked false to allow them).
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        locked: Option<bool>,
    },
}

#[derive(Debug, Subcommand)]
pub enum MarkerCmd {
    /// Add a marker on the timeline.
    #[command(after_help = "Example:\n  tandemcut marker add --at 1:12.5 --label \"cut here\"")]
    Add {
        /// Where on the timeline.
        #[arg(long, value_parser = time_arg)]
        at: f64,
        /// A note shown with the marker.
        #[arg(long)]
        label: Option<String>,
        /// The new marker's ID. Default: the next free m_<n>.
        #[arg(long)]
        id: Option<String>,
    },
    /// Remove a marker.
    #[command(after_help = "Example:\n  tandemcut marker rm m_2")]
    Rm {
        /// The marker ID.
        #[arg(value_name = "MARKER")]
        id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum SubsCmd {
    /// Replace a subtitle track's captions with the cues of a .srt file, as one change.
    #[command(
        after_help = "Example:\n  tandemcut subs import talk.srt --into t_subs --offset 2.5\n\nWithout --into: the only subtitle track, or a new one (t_subs) when there is none."
    )]
    Import {
        /// The .srt file.
        file: PathBuf,
        /// The subtitle track to fill.
        #[arg(long, value_name = "SUBTITLE_TRACK")]
        into: Option<String>,
        /// Shift every cue later by this much, or earlier when negative (`--offset -1.5`, `--offset -0:02`).
        #[arg(long, value_parser = signed_time_arg, allow_hyphen_values = true)]
        offset: Option<f64>,
        /// Accept a file with no cues, which removes every caption from the track.
        #[arg(long)]
        allow_empty: bool,
    },
    /// Write a subtitle track's captions to a .srt file, or to a styled .ass file.
    #[command(
        after_help = "Examples:\n  tandemcut subs export talk.srt --track t_subs\n  tandemcut subs export talk.ass\n\nThe file's extension picks the format. A .ass file carries the track's style: font, size, colors, box, position and the highlighted word."
    )]
    Export {
        /// The .srt or .ass file to write.
        file: PathBuf,
        /// The subtitle track. Default: the only one.
        #[arg(long, value_name = "SUBTITLE_TRACK")]
        track: Option<String>,
    },
    /// Give a subtitle track the look of a preset. The track's font (asset or family) is kept.
    #[command(
        after_help = "Example:\n  tandemcut subs style --preset bold-highlight\n\nPresets:\n  clean           white with a thin outline\n  bold-highlight  large capitals, the spoken word in yellow\n  boxed           white on a dark box\n\nSizes follow the project's output height. set_track (through `tandemcut apply`) replaces the whole style, like every object field: to change one field, send the style with all its fields."
    )]
    Style {
        /// The preset.
        #[arg(long, value_enum)]
        preset: CaptionPreset,
        /// The subtitle track. Default: the only one.
        #[arg(long, value_name = "SUBTITLE_TRACK")]
        track: Option<String>,
    },
}

/// Caption looks for `tandemcut subs style` (#31).
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CaptionPreset {
    Clean,
    BoldHighlight,
    Boxed,
}

impl CaptionPreset {
    fn name(self) -> &'static str {
        match self {
            CaptionPreset::Clean => "clean",
            CaptionPreset::BoldHighlight => "bold-highlight",
            CaptionPreset::Boxed => "boxed",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum KindArg {
    Video,
    Audio,
    Text,
    Subtitle,
}

impl From<KindArg> for TrackKind {
    fn from(k: KindArg) -> TrackKind {
        match k {
            KindArg::Video => TrackKind::Video,
            KindArg::Audio => TrackKind::Audio,
            KindArg::Text => TrackKind::Text,
            KindArg::Subtitle => TrackKind::Subtitle,
        }
    }
}

/// Output size presets, for `tandemcut new` and `tandemcut settings`.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PresetArg {
    Vertical,
    Horizontal,
    Square,
}

impl From<PresetArg> for Preset {
    fn from(p: PresetArg) -> Preset {
        match p {
            PresetArg::Vertical => Preset::Vertical,
            PresetArg::Horizontal => Preset::Horizontal,
            PresetArg::Square => Preset::Square,
        }
    }
}

#[derive(Debug, Args)]
pub struct SettingsCmd {
    /// Output size: vertical 1080x1920 (9:16), horizontal 1920x1080 (16:9), square 1080x1080.
    #[arg(long, value_enum)]
    pub preset: Option<PresetArg>,
    /// Frames per second.
    #[arg(long)]
    pub fps: Option<f64>,
    /// Background color as #RRGGBB, shown where no clip covers the frame.
    #[arg(long)]
    pub background: Option<String>,
}

/// `clip set --transition`: a cross-fade of this many seconds, or none.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TransitionArg {
    Fade(f64),
    None,
}

fn transition_arg(s: &str) -> Result<TransitionArg, String> {
    if s.trim() == "none" {
        return Ok(TransitionArg::None);
    }
    let Some(seconds) = s.trim().strip_prefix("fade:") else {
        return Err(format!(
            "{s:?} is not a transition; use fade:SECONDS, for example fade:0.5, or none"
        ));
    };
    let seconds = time_arg(seconds)?;
    if seconds <= 0.0 {
        return Err("a transition lasts more than 0 s; use none to remove it".to_owned());
    }
    Ok(TransitionArg::Fade(seconds))
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum FramingArg {
    /// Cover the frame and crop the edges (default for video).
    Fill,
    /// Show the whole picture, with bars where the tracks below or the background show through
    /// (default for images).
    Fit,
}

/// What to edit, as parsed from the command line.
pub enum Edit {
    Clip(ClipCmd),
    /// Titles and labels (#27).
    Text(TextCmd),
    Track(TrackCmd),
    Marker(MarkerCmd),
    Subs(SubsCmd),
    /// A JSON file of operations, or `-` for standard input.
    Apply(PathBuf),
    Settings(SettingsCmd),
    /// Media files to add as assets, and as clips with `--to-track` (#9).
    Add(crate::add::AddCmd),
    /// Captions from a clip's speech (#15).
    Transcribe(crate::transcribe::TranscribeCmd),
}

/// Builds the human line from the IDs a change created.
type Describe = Box<dyn Fn(&[String]) -> String>;

/// Operations to apply and the line to print when they succeed.
pub(crate) struct Plan {
    pub(crate) ops: Vec<Op>,
    /// Builds the human line from the created IDs.
    pub(crate) describe: Describe,
}

/// Runs an edit command and returns its exit code. Errors are printed here, as JSON with --json.
pub fn run(edit: Edit, opts: &EditOpts, project_finder: impl Fn() -> Result<PathBuf>) -> ExitCode {
    match try_run(edit, opts, project_finder) {
        Ok(code) => code,
        Err(failure) => failure.report(opts.json),
    }
}

fn try_run(
    edit: Edit,
    opts: &EditOpts,
    project_finder: impl Fn() -> Result<PathBuf>,
) -> Result<ExitCode, Failure> {
    let path = match &opts.project {
        Some(p) => p.clone(),
        None => project_finder().map_err(Failure::input)?,
    };
    let edit = match edit {
        Edit::Subs(SubsCmd::Export { file, track }) => {
            return export_subs(&path, &file, track.as_deref(), opts.json).map_err(Failure::input);
        }
        Edit::Transcribe(cmd) => {
            return transcribe(cmd, &path, opts);
        }
        edit => edit,
    };
    let session = open_session(&path)?;
    let project = session.project().clone();
    let plan = match edit {
        Edit::Add(cmd) => {
            let taken = session.taken_ids().map_err(Failure::apply)?;
            let files = cmd.files.clone();
            let plan =
                crate::add::plan_add(cmd, &project, &path, &taken).map_err(Failure::input)?;
            let base = opts.base.unwrap_or(project.rev);
            let code = finish(session, &project, plan, base, opts)?;
            // The copies of videos whose keyframes are far apart start now, so the first
            // `frame` on them is fast (#122). A dry run adds nothing, so it starts none.
            if !opts.dry_run {
                crate::start_previews(&files);
            }
            return Ok(code);
        }
        Edit::Text(cmd) => {
            let taken = session.taken_ids().map_err(Failure::apply)?;
            plan_text(cmd, &project, &taken).map_err(Failure::input)?
        }
        edit => plan(edit, &project).map_err(Failure::input)?,
    };
    let base = opts.base.unwrap_or(project.rev);
    finish(session, &project, plan, base, opts)
}

/// `tandemcut transcribe`: the speech engine runs on the project as read, before the session
/// that writes opens, since it takes minutes; the change is then made against the revision read,
/// so only a change to the same captions in between conflicts.
fn transcribe(
    cmd: crate::transcribe::TranscribeCmd,
    path: &Path,
    opts: &EditOpts,
) -> Result<ExitCode, Failure> {
    let Some(id) = cmd.job.clone() else {
        // A dry run recognizes the speech too, loading a model, so it takes its turn as well.
        let _running = crate::transcribe_job::take(path, "")?;
        let progress = Progress::Terminal;
        return transcribe_with(path, opts, &progress, |project| {
            crate::transcribe::plan(cmd, project, path, &progress)
        });
    };
    crate::transcribe_job::run(&id, path, opts, |progress| {
        transcribe_with(path, opts, progress, |project| {
            crate::transcribe::plan(cmd, project, path, progress)
        })
    })
}

/// Transcribes with `plan`, which recognizes the speech of `project`. The project is read by
/// opening a session, so a hand edit made before the command started is taken in first, as
/// every other command does: it is a revision of its own, and the base of this change, not a
/// change made meanwhile (#84).
pub(crate) fn transcribe_with(
    path: &Path,
    opts: &EditOpts,
    progress: &Progress,
    plan: impl FnOnce(&Project) -> Result<crate::transcribe::Transcription>,
) -> Result<ExitCode, Failure> {
    let read = open_session(path)?.project().clone();
    let transcription = plan(&read).map_err(|e| match e.downcast() {
        Ok(model) => Failure::Model(model),
        Err(e) => Failure::input(e),
    })?;
    progress.writing();
    let session = open_session(path)?;
    let taken = session.taken_ids().map_err(Failure::apply)?;
    let plan = transcription.into_plan(&taken);
    progress.summary((plan.describe)(&[]));
    let project = session.project().clone();
    let base = opts.base.unwrap_or(read.rev);
    finish(session, &project, plan, base, opts)
}

/// Applies `plan` (or previews it with --dry-run) and prints the result.
fn finish(
    mut session: Session,
    project: &Project,
    plan: Plan,
    base: u64,
    opts: &EditOpts,
) -> Result<ExitCode, Failure> {
    let mut text_clips = tandemcut_core::ops::text_clip_ids(&plan.ops);
    if opts.dry_run {
        let (applied, next) = session.preview(plan.ops, base).map_err(Failure::apply)?;
        text_clips.extend(applied.created_ids.iter().cloned());
        let mut warnings = tandemcut_core::validate(&next);
        warnings.extend(tandemcut_core::unused_fields(&next, Some(&text_clips)));
        let patch = tandemcut_core::json_patch(project, &next);
        if opts.json {
            print_json(&json!({
                "ok": true,
                "dry_run": true,
                "rev": applied.rev,
                "created_ids": applied.created_ids,
                "patch": patch,
                "warnings": warnings,
            }));
        } else {
            println!(
                "Dry run, nothing written: {} (would be rev {}).",
                (plan.describe)(&applied.created_ids),
                applied.rev
            );
            println!("{}", pretty(&patch));
        }
        return Ok(ExitCode::SUCCESS);
    }

    let applied = session.apply(plan.ops, base).map_err(Failure::apply)?;
    // Old problems, and fields the text clips just written set but do not use (#150).
    text_clips.extend(applied.created_ids.iter().cloned());
    let mut warnings: Vec<Issue> = tandemcut_core::validate(session.project());
    warnings.extend(tandemcut_core::unused_fields(
        session.project(),
        Some(&text_clips),
    ));
    if opts.json {
        print_json(&json!({
            "ok": true,
            "rev": applied.rev,
            "changed": applied.changed > 0,
            "created_ids": applied.created_ids,
            "warnings": warnings,
        }));
    } else if applied.changed == 0 {
        println!(
            "Nothing changed: it is already that way. Nothing was logged (rev {}).",
            applied.rev
        );
    } else {
        hint_unsigned();
        println!(
            "{} (rev {}).",
            (plan.describe)(&applied.created_ids),
            applied.rev
        );
        for w in &warnings {
            eprintln!("warning: {w}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Opens the project as the author `TANDEMCUT_ACTOR` names, in the session `TANDEMCUT_SESSION`
/// names, if set (#55).
pub(crate) fn open_session(path: &Path) -> Result<Session, Failure> {
    let mut session =
        Session::open(path, actor().map_err(Failure::input)?).map_err(|e| match e {
            ApplyError::Conflict(conflict) if conflict.op == EXTERNAL_EDIT => Failure::StaleSave {
                conflict,
                last_file: Some(tandemcut_core::log::last_path(path))
                    .filter(|last| last.is_file())
                    .and_then(|last| last.file_name().map(|n| n.to_string_lossy().into_owned())),
                last_missing: !tandemcut_core::log::last_path(path).is_file(),
            },
            e => Failure::apply(e),
        })?;
    match std::env::var("TANDEMCUT_SESSION") {
        Ok(id) if id.is_empty() => {
            return Err(Failure::input(anyhow!(
                "TANDEMCUT_SESSION is set but empty: give a session name, or unset it to make this command a session of its own"
            )));
        }
        Ok(id) => session
            .set_id(&id)
            .map_err(|e| Failure::input(anyhow!("TANDEMCUT_SESSION: {e}")))?,
        Err(_) => {}
    }
    Ok(session)
}

/// After a change logged as `cli`: a hint that agents sign their changes (#55).
pub(crate) fn hint_unsigned() {
    if !matches!(std::env::var("TANDEMCUT_ACTOR"), Ok(s) if !s.is_empty()) {
        eprintln!(
            "note: logged as cli; an agent sets TANDEMCUT_ACTOR (for example agent:claude-code), the app human:app"
        );
    }
}

/// The author recorded in the log: `TANDEMCUT_ACTOR`, or `cli`.
pub(crate) fn actor() -> Result<Actor> {
    match std::env::var("TANDEMCUT_ACTOR") {
        Ok(s) if !s.is_empty() => s
            .parse()
            .map_err(|e: String| anyhow!("TANDEMCUT_ACTOR: {e}")),
        _ => Ok(Actor::Cli),
    }
}

fn plan(edit: Edit, project: &Project) -> Result<Plan> {
    Ok(match edit {
        Edit::Clip(cmd) => plan_clip(cmd, project)?,
        Edit::Track(cmd) => plan_track(cmd),
        Edit::Marker(cmd) => plan_marker(cmd),
        Edit::Subs(SubsCmd::Import {
            file,
            into,
            offset,
            allow_empty,
        }) => plan_subs_import(&file, into, offset.unwrap_or(0.0), allow_empty, project)?,
        Edit::Subs(SubsCmd::Export { .. }) => unreachable!("export changes nothing"),
        Edit::Subs(SubsCmd::Style { preset, track }) => {
            plan_subs_style(preset, track.as_deref(), project)?
        }
        Edit::Apply(file) => plan_apply(&file)?,
        Edit::Settings(cmd) => plan_settings(cmd)?,
        Edit::Add(_) | Edit::Text(_) => unreachable!("planned with the session's taken IDs"),
        Edit::Transcribe(_) => unreachable!("planned before the session opens"),
    })
}

/// Whether `asset` is an image, whose clips are timed with `--duration` (#52).
fn is_image(project: &Project, asset: &str) -> bool {
    project
        .asset(asset)
        .is_some_and(|a| a.kind == tandemcut_core::AssetKind::Image)
}

fn plan_clip(cmd: ClipCmd, project: &Project) -> Result<Plan> {
    Ok(match cmd {
        ClipCmd::Add {
            track,
            asset,
            text,
            start,
            source_in,
            source_out,
            duration,
            id,
        } => {
            let mut clip = Map::new();
            if let Some(id) = &id {
                clip.insert("id".into(), json!(id));
            }
            let length = match (&asset, &text) {
                (Some(asset), None) if is_image(project, asset) => {
                    if source_in.is_some() || source_out.is_some() {
                        bail!("an image has no --in or --out; give --duration");
                    }
                    let d = duration.context("image clips need --duration")?;
                    clip.insert("asset".into(), json!(asset));
                    clip.insert("duration".into(), json!(d));
                    d
                }
                (Some(asset), None) => {
                    let source_in = source_in.unwrap_or(0.0);
                    let source_out = match (source_out, duration) {
                        (Some(out), _) => out,
                        (None, Some(d)) => source_in + d,
                        (None, None) => {
                            bail!("give --out (end of the used part of the source) or --duration")
                        }
                    };
                    clip.insert("asset".into(), json!(asset));
                    clip.insert("in".into(), json!(source_in));
                    clip.insert("out".into(), json!(source_out));
                    source_out - source_in
                }
                (None, Some(text)) => {
                    if source_in.is_some() || source_out.is_some() {
                        bail!("text clips have no --in or --out; give --duration");
                    }
                    let d = duration.context("text clips need --duration")?;
                    clip.insert("text".into(), json!(text));
                    clip.insert("duration".into(), json!(d));
                    d
                }
                _ => bail!("give --asset for a media clip or --text for a text clip"),
            };
            let start = match start {
                Some(s) => s,
                None => track_end(project, &track)?,
            };
            // `start` first, as in files people write.
            let mut ordered = Map::new();
            if let Some(id) = clip.remove("id") {
                ordered.insert("id".into(), id);
            }
            if let Some(a) = clip.remove("asset") {
                ordered.insert("asset".into(), a);
            }
            ordered.insert("start".into(), json!(start));
            ordered.extend(clip);
            let op = if text.is_some() {
                Op::AddText {
                    track: track.clone(),
                    clip: ordered,
                    index: None,
                }
            } else {
                Op::AddClip {
                    track: track.clone(),
                    clip: ordered,
                    index: None,
                }
            };
            let what = if text.is_some() { "text clip" } else { "clip" };
            Plan {
                ops: vec![op],
                describe: Box::new(move |ids| {
                    format!(
                        "Added {what} {} on {track} at {}, {} long",
                        ids.first().map_or("", String::as_str),
                        format_time(start),
                        format_time(length)
                    )
                }),
            }
        }
        ClipCmd::Trim {
            id,
            start,
            source_in,
            source_out,
            duration,
        } => {
            let fields = fields([
                ("start", start),
                ("in", source_in),
                ("out", source_out),
                ("duration", duration),
            ]);
            if fields.is_empty() {
                bail!("give at least one of --start, --in, --out, --duration");
            }
            // Image and text clips are timed with --duration only, as in `clip add` (#59).
            let clip = project
                .tracks
                .iter()
                .flat_map(|t| t.clips.iter().flatten())
                .find(|c| c.id == id);
            if let Some(clip) = clip
                && (source_in.is_some() || source_out.is_some())
            {
                match clip.asset.as_deref() {
                    Some(asset) if is_image(project, asset) => {
                        bail!("{id} is an image clip: it has no --in or --out; give --duration")
                    }
                    None => bail!("{id} is a text clip: it has no --in or --out; give --duration"),
                    Some(_) => {}
                }
            }
            let summary = summarize(&fields);
            Plan {
                ops: vec![Op::TrimClip(SetArgs {
                    id: id.clone(),
                    fields,
                })],
                describe: Box::new(move |_| format!("Trimmed clip {id}: {summary}")),
            }
        }
        ClipCmd::Split { id, at, new_id } => Plan {
            ops: vec![Op::SplitClip {
                id: id.clone(),
                at,
                new_id,
            }],
            describe: Box::new(move |ids| {
                format!(
                    "Split clip {id} at {}; the right part is {}",
                    format_time(at),
                    ids.first().map_or("", String::as_str)
                )
            }),
        },
        ClipCmd::Move { id, start, track } => {
            if start.is_none() && track.is_none() {
                bail!("give --start, --track or both");
            }
            let mut parts = Vec::new();
            if let Some(s) = start {
                parts.push(format!("to {}", format_time(s)));
            }
            if let Some(t) = &track {
                parts.push(format!("to track {t}"));
            }
            let summary = parts.join(" and ");
            Plan {
                ops: vec![Op::MoveClip {
                    id: id.clone(),
                    start,
                    track,
                    index: None,
                    prune: false,
                }],
                describe: Box::new(move |_| format!("Moved clip {id} {summary}")),
            }
        }
        ClipCmd::Rm { id } => Plan {
            ops: vec![Op::RemoveClip {
                id: id.clone(),
                prune: false,
            }],
            describe: Box::new(move |_| format!("Removed clip {id}")),
        },
        ClipCmd::Set {
            id,
            volume,
            opacity,
            fade_in,
            fade_out,
            transition,
            text,
            framing,
            fields: extra,
        } => {
            let mut all = fields([
                ("volume", volume),
                ("opacity", opacity),
                ("fade_in", fade_in),
                ("fade_out", fade_out),
            ]);
            if let Some(t) = text {
                all.insert("text".into(), json!(t));
            }
            if let Some(f) = framing {
                let name = match f {
                    FramingArg::Fill => "fill",
                    FramingArg::Fit => "fit",
                };
                all.insert("framing".into(), json!(name));
            }
            for (k, v) in extra {
                all.insert(k, v);
            }
            let mut moved = None;
            match transition {
                Some(TransitionArg::Fade(seconds)) => {
                    all.insert(
                        "transition_in".into(),
                        json!({"type": "fade", "duration": seconds}),
                    );
                    moved = overlap_for(project, &id, seconds)?;
                }
                Some(TransitionArg::None) => {
                    all.insert("transition_in".into(), Value::Null);
                    moved = overlap_for(project, &id, 0.0)?;
                }
                None => {}
            }
            if all.is_empty() {
                bail!("nothing to change; give a field such as --volume or --set key=value");
            }
            let mut summary = summarize(&all);
            if let Some(moved) = &moved {
                summary.push_str(&moved.note);
            }
            // Text fields go through set_text, the rest through set_clip, in one batch.
            let is_text = is_text_clip(project, &id);
            let (text_fields, clip_fields): (Map<String, Value>, Map<String, Value>) =
                all.into_iter().partition(|(k, _)| {
                    is_text
                        && TEXT_FIELDS.contains(&k.as_str())
                        && !CLIP_FIELDS.contains(&k.as_str())
                });
            let mut ops = Vec::new();
            if let Some(moved) = moved {
                ops.push(Op::MoveClip {
                    id: id.clone(),
                    start: Some(moved.start),
                    track: None,
                    index: None,
                    prune: false,
                });
            }
            if !clip_fields.is_empty() {
                ops.push(Op::SetClip(SetArgs {
                    id: id.clone(),
                    fields: clip_fields,
                }));
            }
            if !text_fields.is_empty() {
                ops.push(Op::SetText(SetArgs {
                    id: id.clone(),
                    fields: text_fields,
                }));
            }
            Plan {
                ops,
                describe: Box::new(move |_| format!("Updated clip {id}: {summary}")),
            }
        }
    })
}

/// ID of a text track made by `text add` when the project has none.
const NEW_TEXT_TRACK: &str = "t_text";

/// `text add` and `text set`. A new text track, when one is needed, takes the first free ID in
/// `taken` (every ID the project uses or ever used).
fn plan_text(
    cmd: TextCmd,
    project: &Project,
    taken: &std::collections::HashSet<String>,
) -> Result<Plan> {
    match cmd {
        TextCmd::Add {
            text,
            at,
            duration,
            track,
            look,
            id,
        } => {
            let mut ops = Vec::new();
            let track = match track {
                Some(t) => t,
                None => {
                    let texts: Vec<&str> = project
                        .tracks
                        .iter()
                        .filter(|t| t.kind == TrackKind::Text)
                        .map(|t| t.id.as_str())
                        .collect();
                    match texts.as_slice() {
                        [] => {
                            let id = tandemcut_core::adding::free_id(NEW_TEXT_TRACK, taken);
                            ops.push(Op::AddTrack {
                                track: json!({"id": id, "kind": "text", "name": "Titles"})
                                    .as_object()
                                    .cloned()
                                    .unwrap_or_default(),
                                index: None,
                            });
                            id
                        }
                        [one] => (*one).to_owned(),
                        several => bail!(
                            "several text tracks ({}); choose one with --track",
                            several.join(", ")
                        ),
                    }
                }
            };
            let start = match at {
                Some(s) => s,
                // A track this command makes is empty.
                None if !ops.is_empty() => 0.0,
                None => track_end(project, &track)?,
            };
            let mut clip = Map::new();
            if let Some(id) = &id {
                clip.insert("id".into(), json!(id));
            }
            clip.insert("start".into(), json!(start));
            clip.insert("duration".into(), json!(duration));
            clip.insert("text".into(), json!(line_breaks(&text)));
            clip.extend(look_fields(&look, None));
            ops.push(Op::AddText {
                track: track.clone(),
                clip,
                index: None,
            });
            let made_track = ops.len() > 1;
            Ok(Plan {
                ops,
                describe: Box::new(move |ids| {
                    // The track's ID comes first when the batch made it.
                    let clip = ids.get(usize::from(made_track)).map_or("", String::as_str);
                    let made = if made_track {
                        format!(" (new text track {track})")
                    } else {
                        String::new()
                    };
                    format!(
                        "Added text {clip} on {track}{made} at {}, {} long",
                        format_time(start),
                        format_time(duration)
                    )
                }),
            })
        }
        TextCmd::Set {
            id,
            text,
            at,
            duration,
            look,
        } => {
            let clip = project
                .tracks
                .iter()
                .filter(|t| t.kind == TrackKind::Text)
                .flat_map(|t| t.clips())
                .find(|c| c.id == id)
                .with_context(|| format!("no text clip with ID {id}"))?;
            let mut fields = Map::new();
            if let Some(text) = text {
                fields.insert("text".into(), json!(line_breaks(&text)));
            }
            if let Some(at) = at {
                fields.insert("start".into(), json!(at));
            }
            if let Some(d) = duration {
                fields.insert("duration".into(), json!(d));
            }
            fields.extend(look_fields(&look, Some(clip)));
            if fields.is_empty() {
                bail!("nothing to change; give --text, --at, --duration or a look such as --size");
            }
            let summary = summarize(&fields);
            Ok(Plan {
                ops: vec![Op::SetText(SetArgs {
                    id: id.clone(),
                    fields,
                })],
                describe: Box::new(move |_| format!("Updated text {id}: {summary}")),
            })
        }
    }
}

/// A `\n` typed in a shell argument becomes a line break.
fn line_breaks(text: &str) -> String {
    text.replace("\\n", "\n")
}

/// The `style`, `position` and `animation` fields `look` sets. Each is a whole object, as
/// `set_text` replaces it: on `current`, the fields the look leaves out are kept.
fn look_fields(look: &TextLook, current: Option<&tandemcut_core::Clip>) -> Map<String, Value> {
    let mut out = Map::new();
    let mut style = current
        .and_then(|c| c.style.as_ref())
        .and_then(|s| serde_json::to_value(s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let mut changed = false;
    for (key, value) in [
        ("size", look.size.map(|v| json!(v))),
        ("color", look.color.as_ref().map(|v| json!(v))),
        ("outline", look.outline.map(|v| json!(v))),
        ("font", look.font.as_ref().map(|v| json!(v))),
        ("family", look.family.as_ref().map(|v| json!(v))),
    ] {
        if let Some(value) = value {
            style.insert(key.into(), value);
            changed = true;
        }
    }
    // A font asset and an installed family are two ways to name the font: the newer one wins.
    if look.font.is_some() {
        style.remove("family");
    } else if look.family.is_some() {
        style.remove("font");
    }
    if changed {
        out.insert("style".into(), Value::Object(style));
    }
    if look.x.is_some() || look.y.is_some() {
        // Where the title is drawn now, on the axis not given: `position`, else the transform's
        // x and y, else the middle, the order `tandemcut_core::text` draws in.
        let (was_x, was_y) = match current {
            Some(c) => match (&c.position, &c.transform) {
                (Some(p), _) => (Some(p.x), Some(p.y)),
                (None, Some(t)) => (t.x, t.y),
                (None, None) => (None, None),
            },
            None => (None, None),
        };
        let x = look.x.or(was_x).unwrap_or(0.5);
        let y = look.y.or(was_y).unwrap_or(0.5);
        out.insert("position".into(), json!({"x": x, "y": y}));
    }
    if let Some(fade) = look.fade {
        let (enter, exit) = match fade {
            FadeArg::In => ("fade", "none"),
            FadeArg::Out => ("none", "fade"),
            FadeArg::Both => ("fade", "fade"),
            FadeArg::None => ("none", "none"),
        };
        out.insert("animation".into(), json!({"in": enter, "out": exit}));
    }
    out
}

fn plan_settings(cmd: SettingsCmd) -> Result<Plan> {
    let mut fields = Map::new();
    if let Some(preset) = cmd.preset {
        let (w, h) = Preset::from(preset).size();
        fields.insert("width".into(), json!(w));
        fields.insert("height".into(), json!(h));
    }
    if let Some(fps) = cmd.fps {
        fields.insert("fps".into(), json!(fps));
    }
    if let Some(bg) = cmd.background {
        fields.insert("background".into(), json!(bg));
    }
    if fields.is_empty() {
        bail!("nothing to change; give --preset, --fps or --background");
    }
    let mut parts = Vec::new();
    if let (Some(w), Some(h)) = (fields.get("width"), fields.get("height")) {
        parts.push(format!("{w}x{h}"));
    }
    if let Some(fps) = cmd.fps {
        parts.push(format!("{fps} fps"));
    }
    if let Some(bg) = fields.get("background").and_then(Value::as_str) {
        parts.push(format!("background {bg}"));
    }
    let summary = parts.join(", ");
    Ok(Plan {
        ops: vec![Op::SetSettings(SettingsArgs { fields })],
        describe: Box::new(move |_| format!("Updated settings: {summary}")),
    })
}

fn plan_track(cmd: TrackCmd) -> Plan {
    match cmd {
        TrackCmd::Add {
            kind,
            name,
            id,
            index,
        } => {
            let kind: TrackKind = kind.into();
            let kind_name = serde_json::to_value(kind)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            let mut track = Map::new();
            if let Some(id) = id {
                track.insert("id".into(), json!(id));
            }
            track.insert("kind".into(), json!(kind_name));
            if let Some(name) = name {
                track.insert("name".into(), json!(name));
            }
            Plan {
                ops: vec![Op::AddTrack { track, index }],
                describe: Box::new(move |ids| {
                    format!(
                        "Added {kind_name} track {}",
                        ids.first().map_or("", String::as_str)
                    )
                }),
            }
        }
        TrackCmd::Rm { id } => Plan {
            ops: vec![Op::RemoveTrack { id: id.clone() }],
            describe: Box::new(move |_| format!("Removed track {id}")),
        },
        TrackCmd::Set {
            id,
            name,
            muted,
            locked,
        } => {
            let mut fields = Map::new();
            if let Some(n) = name {
                fields.insert("name".into(), json!(n));
            }
            if let Some(m) = muted {
                fields.insert("muted".into(), json!(m));
            }
            if let Some(l) = locked {
                fields.insert("locked".into(), json!(l));
            }
            let summary = summarize(&fields);
            Plan {
                ops: vec![Op::SetTrack(SetArgs {
                    id: id.clone(),
                    fields,
                })],
                describe: Box::new(move |_| format!("Updated track {id}: {summary}")),
            }
        }
    }
}

fn plan_marker(cmd: MarkerCmd) -> Plan {
    match cmd {
        MarkerCmd::Add { at, label, id } => {
            let mut marker = Map::new();
            if let Some(id) = id {
                marker.insert("id".into(), json!(id));
            }
            marker.insert("time".into(), json!(at));
            if let Some(l) = label {
                marker.insert("label".into(), json!(l));
            }
            Plan {
                ops: vec![Op::AddMarker {
                    marker,
                    index: None,
                }],
                describe: Box::new(move |ids| {
                    format!(
                        "Added marker {} at {}",
                        ids.first().map_or("", String::as_str),
                        format_time(at)
                    )
                }),
            }
        }
        MarkerCmd::Rm { id } => Plan {
            ops: vec![Op::RemoveMarker {
                id: id.clone(),
                prune: false,
            }],
            describe: Box::new(move |_| format!("Removed marker {id}")),
        },
    }
}

/// Reads operations from a file or standard input: one operation, a list, or {"ops": [...]}.
fn plan_apply(file: &Path) -> Result<Plan> {
    let text = if file == Path::new("-") {
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .context("cannot read standard input")?;
        s
    } else {
        std::fs::read_to_string(file).with_context(|| format!("cannot read {}", file.display()))?
    };
    let mut value: Value =
        serde_json::from_str(&text).context("the operations are not valid JSON")?;
    // Agents often write whole numbers as `2.0`; read them as `2` (#53).
    tandemcut_core::canonical::normalize_numbers(&mut value);
    let list = match value {
        Value::Array(items) => items,
        Value::Object(mut map) if map.contains_key("ops") && !map.contains_key("op") => {
            match map.remove("ops") {
                Some(Value::Array(items)) => items,
                _ => bail!("\"ops\" must be a list of operations"),
            }
        }
        other => vec![other],
    };
    if list.is_empty() {
        bail!("no operations to apply");
    }
    let mut ops = Vec::with_capacity(list.len());
    for (i, item) in list.into_iter().enumerate() {
        let op: Op = serde_json::from_value(item).map_err(|e| {
            anyhow!(
                "operation {i}: {e}. Each operation is {{\"op\": \"<name>\", \"args\": {{...}}}}; see docs/project-format.md"
            )
        })?;
        ops.push(op);
    }
    let n = ops.len();
    Ok(Plan {
        ops,
        describe: Box::new(move |_| {
            format!(
                "Applied {n} operation{} as one change",
                if n == 1 { "" } else { "s" }
            )
        }),
    })
}

/// One `replace_captions` (plus `add_track` when the project has no subtitle track yet).
fn plan_subs_import(
    file: &Path,
    into: Option<String>,
    offset: f64,
    allow_empty: bool,
    project: &Project,
) -> Result<Plan> {
    let text =
        std::fs::read_to_string(file).with_context(|| format!("cannot read {}", file.display()))?;
    let cues = srt::parse(&text)
        .with_context(|| format!("{} is not a valid .srt file", file.display()))?;
    if cues.is_empty() && !allow_empty {
        bail!(
            "{} has no subtitles; importing it would remove every caption from the track. \
             Give --allow-empty if that is what you want",
            file.display()
        );
    }
    if let Some((i, c)) = cues
        .iter()
        .enumerate()
        .find(|(_, c)| c.start + offset < 0.0)
    {
        bail!(
            "--offset -{} would move cue {} (at {}) before the start of the timeline",
            format_time(offset.abs()),
            i + 1,
            format_time(c.start)
        );
    }
    let captions: Vec<Value> = cues
        .iter()
        .map(|c| json!({"start": c.start + offset, "end": c.end + offset, "text": c.text}))
        .collect();
    let mut ops = Vec::new();
    let track = match into {
        Some(t) => t,
        None => {
            let subtitle_tracks: Vec<&str> = project
                .tracks
                .iter()
                .filter(|t| t.kind == TrackKind::Subtitle)
                .map(|t| t.id.as_str())
                .collect();
            match subtitle_tracks.as_slice() {
                [] => {
                    ops.push(Op::AddTrack {
                        track: json!({"id": "t_subs", "kind": "subtitle", "name": "Subtitles"})
                            .as_object()
                            .cloned()
                            .unwrap_or_default(),
                        index: None,
                    });
                    "t_subs".to_owned()
                }
                [one] => (*one).to_owned(),
                several => bail!(
                    "several subtitle tracks ({}); choose one with --into",
                    several.join(", ")
                ),
            }
        }
    };
    let n = captions.len();
    let name = file.display().to_string();
    ops.push(Op::ReplaceCaptions {
        track: track.clone(),
        captions: Value::Array(captions),
        from: None,
        to: None,
        clip: None,
    });
    Ok(Plan {
        ops,
        describe: Box::new(move |_| {
            format!(
                "Imported {n} subtitle{} from {name} into {track}",
                if n == 1 { "" } else { "s" }
            )
        }),
    })
}

fn export_subs(
    project_path: &Path,
    file: &Path,
    track: Option<&str>,
    json: bool,
) -> Result<ExitCode> {
    let project = tandemcut_core::read_file(project_path)
        .with_context(|| format!("cannot read {}", project_path.display()))?;
    let chosen = subtitle_track(&project, track)?;
    let ass = file
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("ass"));
    let (contents, count) = if ass {
        let font_name = |id: &str| {
            // libass finds a font by its family name, which the project does not store; the
            // file name is the usual stand-in (`Inter-Bold.ttf` → `Inter-Bold`).
            project
                .asset(id)
                .and_then(|a| Path::new(&a.path).file_stem())
                .map_or_else(|| id.to_owned(), |s| s.to_string_lossy().into_owned())
        };
        (
            tandemcut_core::caption::to_ass(&project, chosen, &font_name),
            chosen.captions().len(),
        )
    } else {
        let cues: Vec<srt::Cue> = chosen
            .captions()
            .iter()
            .map(|c| srt::Cue {
                start: c.start,
                end: c.end,
                text: c.text.clone(),
            })
            .collect();
        (srt::write(&cues), cues.len())
    };
    std::fs::write(file, contents).with_context(|| format!("cannot write {}", file.display()))?;
    if json {
        print_json(&json!({
            "ok": true,
            "path": file.display().to_string(),
            "track": chosen.id,
            "count": count,
        }));
    } else {
        println!(
            "Wrote {} subtitle{} from {} to {}.",
            count,
            if count == 1 { "" } else { "s" },
            chosen.id,
            file.display()
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// The subtitle track named by `--track`, or the only one.
fn subtitle_track<'a>(
    project: &'a Project,
    track: Option<&str>,
) -> Result<&'a tandemcut_core::Track> {
    let subtitle_tracks: Vec<&tandemcut_core::Track> = project
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Subtitle)
        .collect();
    Ok(match (track, subtitle_tracks.as_slice()) {
        (Some(id), _) => subtitle_tracks
            .iter()
            .find(|t| t.id == id)
            .copied()
            .ok_or_else(|| anyhow!("no subtitle track with ID {id}"))?,
        (None, [one]) => *one,
        (None, []) => bail!("the project has no subtitle track"),
        (None, several) => bail!(
            "several subtitle tracks ({}); choose one with --track",
            several
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })
}

/// Sets a subtitle track's style to a preset, as one `set_track`.
fn plan_subs_style(preset: CaptionPreset, track: Option<&str>, project: &Project) -> Result<Plan> {
    let chosen = subtitle_track(project, track)?;
    let kept = chosen.style.as_ref();
    let font = kept.and_then(|s| s.font.clone());
    let family = kept.and_then(|s| s.family.clone());
    let name = preset.name();
    let style = tandemcut_core::caption::preset(name, &project.settings, font, family)
        .expect("every CaptionPreset is a preset");
    let id = chosen.id.clone();
    let mut fields = Map::new();
    fields.insert("style".into(), serde_json::to_value(style)?);
    Ok(Plan {
        ops: vec![Op::SetTrack(SetArgs {
            id: id.clone(),
            fields,
        })],
        describe: Box::new(move |_| format!("Styled track {id} with the {name} preset")),
    })
}

/// The end of the last clip on a track, or 0 for an empty track.
pub(crate) fn track_end(project: &Project, track: &str) -> Result<f64> {
    tandemcut_core::adding::track_end(project, track)
        .ok_or_else(|| anyhow!("no track with ID {track}"))
}

/// Where clip `id` moves so the clip before it on its track overlaps it by `seconds`, the length
/// of its transition (0 for none: then it starts where that clip ends), and what that says.
/// `None` when it overlaps by that much already, or with no transition, not at all.
fn overlap_for(project: &Project, id: &str, seconds: f64) -> Result<Option<Moved>> {
    let Some(track) = project
        .tracks
        .iter()
        .find(|t| t.clips().iter().any(|c| c.id == id))
    else {
        bail!("no clip {id}");
    };
    let mut clips: Vec<&tandemcut_core::Clip> = track.clips().iter().collect();
    clips.sort_by(|a, b| a.start.total_cmp(&b.start));
    let at = clips.iter().position(|c| c.id == id).expect("found above");
    let before = match at.checked_sub(1).map(|i| clips[i]) {
        Some(before) => before,
        None if seconds == 0.0 => return Ok(None),
        None => bail!(
            "clip {id} is the first on track {}; a transition fades from the clip before it",
            track.id
        ),
    };
    let clip = clips[at];
    let (Some(before_end), Some(end)) = (before.end(), clip.end()) else {
        return Ok(None);
    };
    let overlap = before_end - clip.start;
    if (overlap - seconds).abs() <= 1e-9 || (seconds == 0.0 && overlap <= 0.0) {
        return Ok(None);
    }
    // Rounded to the microsecond, so the file holds 2.8, not 2.8000000000000003.
    let start = ((before_end - seconds) * 1e6).round() / 1e6;
    // Two clips that start together have nothing to fade from.
    if start <= before.start + 1e-6 {
        bail!(
            "clip {} lasts {}, so a transition from it must be shorter than that",
            before.id,
            format_time(before_end - before.start)
        );
    }
    let mut note = if seconds == 0.0 {
        format!(
            "; moved it to {}, where clip {} ends",
            format_time(start),
            before.id
        )
    } else {
        format!(
            "; moved it to {} to overlap clip {} by {}",
            format_time(start),
            before.id,
            format_time(seconds)
        )
    };
    let new_end = end - (clip.start - start);
    if new_end < end
        && let Some(after) = clips.get(at + 1)
        && after.start - new_end > 1e-6
    {
        note.push_str(&format!(
            ", which leaves {} empty before clip {}",
            format_time(after.start - new_end),
            after.id
        ));
    }
    Ok(Some(Moved { start, note }))
}

/// A clip moved for its transition: its new start, and the words that say so.
struct Moved {
    start: f64,
    note: String,
}

fn is_text_clip(project: &Project, id: &str) -> bool {
    project
        .tracks
        .iter()
        .flat_map(|t| t.clips())
        .any(|c| c.id == id && c.text.is_some())
}

fn fields<const N: usize>(pairs: [(&str, Option<f64>); N]) -> Map<String, Value> {
    pairs
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k.to_owned(), json!(v))))
        .collect()
}

/// `volume 0.4, fade_out 0:00.500`: times as m:ss.mmm, the rest as JSON.
fn summarize(fields: &Map<String, Value>) -> String {
    fields
        .iter()
        .map(|(k, v)| {
            let shown = match (k.as_str(), v.as_f64()) {
                ("start" | "in" | "out" | "duration" | "fade_in" | "fade_out", Some(s)) => {
                    format_time(s)
                }
                ("transition_in", None) => match v["duration"].as_f64() {
                    Some(s) => format!("fade {}", format_time(s)),
                    None => "none".to_owned(),
                },
                _ => v.to_string(),
            };
            format!("{k} {shown}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn time_arg(s: &str) -> Result<f64, String> {
    parse_time(s).map_err(|e| e.to_string())
}

/// A time that may be negative, such as `--offset -1.5` or `--offset -0:02`.
fn signed_time_arg(s: &str) -> Result<f64, String> {
    match s.trim().strip_prefix('-') {
        Some(rest) => time_arg(rest).map(|t| -t),
        None => time_arg(s),
    }
}

fn field_arg(s: &str) -> Result<(String, Value), String> {
    let (key, value) = s
        .split_once('=')
        .ok_or_else(|| format!("{s:?} is not KEY=JSON, for example volume=0.5"))?;
    let value: Value = serde_json::from_str(value).map_err(|e| {
        format!("the value of {key} is not JSON ({e}); quote text, for example text='\"Hi\"'")
    })?;
    Ok((key.to_owned(), value))
}

pub(crate) fn print_json(value: &Value) {
    println!("{}", pretty(value));
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

/// Why an edit command failed, with the exit code that says so.
pub(crate) enum Failure {
    Input(anyhow::Error),
    /// A speech model that could not be downloaded, or that changed on disk (#15).
    Model(crate::transcribe::ModelFailure),
    /// Another transcription of the project is running: one at a time, as renders (#118).
    TranscribeBusy(String),
    Apply(ApplyError),
    /// An undo or redo found that a later change touched the same things.
    UndoConflict(tandemcut_core::Conflict),
    /// An undo or redo that content added since still depends on, such as removing an asset a
    /// later clip uses. Like any other undo conflict it exits with 3 (#59).
    UndoBlocked {
        op_index: usize,
        op: String,
        error: tandemcut_core::OpError,
    },
    /// The file was saved from an editor buffer opened at an older revision, and the save cannot
    /// be merged with what changed since (#58). `last_file` is the copy of the newest state.
    StaleSave {
        conflict: tandemcut_core::Conflict,
        last_file: Option<String>,
        /// No `.last` copy exists, so the newest state is only in the log (#66).
        last_missing: bool,
    },
}

impl Failure {
    pub(crate) fn input(e: anyhow::Error) -> Failure {
        Failure::Input(e)
    }

    pub(crate) fn apply(e: ApplyError) -> Failure {
        Failure::Apply(e)
    }

    pub(crate) fn report(self, json: bool) -> ExitCode {
        let (code, error, lines): (u8, Value, Vec<String>) = match self {
            Failure::Input(e) => (
                EXIT_INVALID_INPUT,
                json!({"code": "BAD_INPUT", "message": format!("{e:#}")}),
                vec![format!("{e:#}")],
            ),
            Failure::TranscribeBusy(message) => (
                EXIT_CONFLICT,
                json!({"code": "TRANSCRIBE_BUSY", "message": message}),
                vec![message],
            ),
            Failure::Model(e) => (
                e.exit,
                json!({"code": e.code, "message": e.message}),
                vec![e.message],
            ),
            Failure::Apply(ApplyError::Conflict(c)) if c.op == EXTERNAL_EDIT => {
                return Failure::StaleSave {
                    conflict: c,
                    last_file: None,
                    last_missing: false,
                }
                .report(json);
            }
            Failure::StaleSave {
                conflict: c,
                last_file,
                last_missing,
            } => {
                // Saved at a revision whose state the log cannot rebuild: what the person
                // changed is unknown, so nothing is merged.
                let unknown_base = matches!(c.mismatches.as_slice(), [m] if m.path == "rev");
                // Saved from an older revision found by its `head`, with `rev` raised by hand and
                // no copy of the newest version to merge onto (#72).
                let rev_raised = matches!(c.mismatches.as_slice(), [m] if m.path == "head");
                let mut lines = vec![if rev_raised {
                    format!(
                        "conflict: the file was opened at revision {}, but its rev says {}, and the project changed since",
                        shown(&c.mismatches[0].expected),
                        shown(&c.mismatches[0].found)
                    )
                } else if unknown_base {
                    format!(
                        "conflict: the file was saved from revision {}, which the log cannot rebuild, and the project changed since",
                        shown(&c.mismatches[0].expected)
                    )
                } else {
                    "conflict: the file was saved from an older revision and changes what was changed since".to_owned()
                }];
                if !unknown_base && !rev_raised {
                    for m in &c.mismatches {
                        lines.push(format!(
                            "  {}: {} in the revision it was opened at, {} now",
                            m.path,
                            shown(&m.expected),
                            shown(&m.found)
                        ));
                    }
                }
                const SHOWN: usize = 10;
                for r in c.theirs.iter().take(SHOWN) {
                    lines.push(format!("  changed by {}", describe_record(r)));
                }
                if c.theirs.len() > SHOWN {
                    lines.push(format!("  and {} more changes", c.theirs.len() - SHOWN));
                }
                lines.push(if rev_raised {
                    format!(
                        "Nothing was logged. No copy of the newest version was found next to the file, so the changes above are only in the log. In your editor, take your edit back and set \"rev\" to {} again, then save: the next command adds those changes to it. Then make your edit again.",
                        shown(&c.mismatches[0].expected)
                    )
                } else if last_missing {
                    format!(
                        "Nothing was logged. No copy of the newest version was found next to the file (its hidden .last file is missing), so the changes above are only in the log. Take your edit back in your editor and save, so the file is revision {} again: the next command then adds those changes to it. Then make your edit again.",
                        shown(&c.mismatches[0].expected)
                    )
                } else {
                    let copy = match &last_file {
                        Some(name) => format!("as {name}"),
                        None => "in a hidden file ending in .last".to_owned(),
                    };
                    format!(
                        "Nothing was logged. Reload the file in your editor (the newest version is kept next to it {copy}) and make your edit again."
                    )
                });
                (
                    EXIT_CONFLICT,
                    json!({
                        "code": "CONFLICT",
                        "message": ApplyError::Conflict(c.clone()).to_string(),
                        "conflict": c,
                    }),
                    lines,
                )
            }
            Failure::Apply(ApplyError::Conflict(c)) => {
                let mut lines =
                    vec!["conflict: what this edit touches changed since your revision".to_owned()];
                for m in &c.mismatches {
                    lines.push(format!(
                        "  {}: you read {}, the file now has {}",
                        m.path,
                        shown(&m.expected),
                        shown(&m.found)
                    ));
                }
                for r in &c.theirs {
                    lines.push(format!("  changed by {}", describe_record(r)));
                }
                lines.push("Read the project again and retry with --base <its rev>.".to_owned());
                (
                    EXIT_CONFLICT,
                    json!({
                        "code": "CONFLICT",
                        "message": ApplyError::Conflict(c.clone()).to_string(),
                        "conflict": c,
                    }),
                    lines,
                )
            }
            Failure::UndoConflict(c) => {
                let mut lines = if c.external_edit {
                    vec!["conflict: the file was edited directly since that change, when no copy of the last saved state was kept, so what the edit changed is unknown".to_owned()]
                } else {
                    vec!["conflict: a later change touched the same things".to_owned()]
                };
                for m in &c.mismatches {
                    lines.push(format!(
                        "  {}: undo expects {}, the file now has {}",
                        m.path,
                        shown(&m.expected),
                        shown(&m.found)
                    ));
                }
                for r in c
                    .theirs
                    .iter()
                    .filter(|r| !c.external_edit || r.op != tandemcut_core::log::EXTERNAL_EDIT)
                {
                    lines.push(format!("  changed by {}", describe_record(r)));
                }
                if !c.external_edit {
                    let revs: Vec<String> =
                        c.theirs.iter().map(|r| format!("#{}", r.rev)).collect();
                    lines.push(format!(
                        "Nothing was changed. Undo {} first, or keep both.",
                        if revs.is_empty() {
                            "the later change".to_owned()
                        } else {
                            revs.join(", ")
                        }
                    ));
                }
                (
                    EXIT_CONFLICT,
                    json!({
                        "code": "CONFLICT",
                        "message": ApplyError::Conflict(c.clone()).to_string(),
                        "conflict": c,
                    }),
                    lines,
                )
            }
            Failure::Apply(ApplyError::EditedInvalid(issues)) => {
                let mut lines = vec![
                    "the file was edited directly and is now invalid; fix it, then try again:"
                        .to_owned(),
                ];
                lines.extend(issues.iter().map(|i| format!("  {i}")));
                lines.push("Nothing was logged or written.".to_owned());
                (
                    EXIT_VALIDATION,
                    json!({
                        "code": "EDITED_INVALID",
                        "message": "the file was edited directly and is now invalid",
                        "issues": issues,
                    }),
                    lines,
                )
            }
            Failure::Apply(e @ ApplyError::BaseUnavailable { .. }) => (
                EXIT_CONFLICT,
                json!({"code": "BASE_UNAVAILABLE", "message": e.to_string()}),
                vec![e.to_string()],
            ),
            Failure::Apply(ApplyError::Invalid(issues)) => {
                let mut lines = vec!["the change would make the project invalid:".to_owned()];
                lines.extend(issues.iter().map(|i| format!("  {i}")));
                (
                    EXIT_VALIDATION,
                    json!({
                        "code": "INVALID",
                        "message": "the change would make the project invalid",
                        "issues": issues,
                    }),
                    lines,
                )
            }
            Failure::Apply(ApplyError::Rejected {
                op_index,
                op,
                error,
            }) => {
                let code = if error.code == "TRACK_LOCKED" {
                    EXIT_LOCKED
                } else {
                    EXIT_INVALID_INPUT
                };
                (
                    code,
                    json!({
                        "code": error.code,
                        "message": error.message,
                        "op_index": op_index,
                        "op": op,
                    }),
                    vec![error.message.clone()],
                )
            }
            Failure::UndoBlocked {
                op_index,
                op,
                error,
            } => (
                EXIT_CONFLICT,
                json!({
                    "code": "CONFLICT",
                    "message": error.message,
                    "reason": error.code,
                    "op_index": op_index,
                    "op": op,
                }),
                vec![
                    format!("conflict: {}", error.message),
                    "Nothing was changed. Remove or undo what depends on it first, or keep both."
                        .to_owned(),
                ],
            ),
            Failure::Apply(ApplyError::NothingToUndo(message)) => (
                EXIT_INVALID_INPUT,
                json!({"code": "NOTHING_TO_UNDO", "message": message}),
                vec![message],
            ),
            Failure::Apply(e @ ApplyError::LockTimeout) => (
                EXIT_INVALID_INPUT,
                json!({"code": "LOCK_TIMEOUT", "message": e.to_string()}),
                vec![e.to_string()],
            ),
            Failure::Apply(e) => (
                EXIT_INVALID_INPUT,
                json!({"code": "ERROR", "message": e.to_string()}),
                vec![e.to_string()],
            ),
        };
        if json {
            print_json(&json!({"ok": false, "error": error}));
        } else {
            let mut lines = lines.into_iter();
            if let Some(first) = lines.next() {
                eprintln!("error: {first}");
            }
            for line in lines {
                eprintln!("{line}");
            }
        }
        ExitCode::from(code)
    }
}

/// A value for a human line. A long one (all the captions of a track, say) is shortened: the
/// JSON output keeps it whole.
fn shown(v: &Value) -> String {
    const LONGEST: usize = 120;
    if v.is_null() {
        return "nothing".to_owned();
    }
    let text = v.to_string();
    if text.chars().count() <= LONGEST {
        return text;
    }
    match v {
        Value::Array(items) => format!("{} items", items.len()),
        _ => text.chars().take(LONGEST - 1).chain(['…']).collect(),
    }
}

/// `agent:claude-code at rev 4: set_clip {"id":"c_5","volume":0.9}`
fn describe_record(r: &Record) -> String {
    if r.op == tandemcut_core::log::EXTERNAL_EDIT {
        return format!(
            "a direct edit of the file (rev {}); read the project again",
            r.rev
        );
    }
    format!("{} at rev {}: {} {}", r.by, r.rev, r.op, shown(&r.args))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `--preset` takes the same names as `new_project` and `set_settings`, and each maps to the
    /// preset of that name (#158).
    #[test]
    fn the_size_preset_names_match_the_core_names() {
        let names: Vec<String> = PresetArg::value_variants()
            .iter()
            .map(|v| v.to_possible_value().unwrap().get_name().to_string())
            .collect();
        assert_eq!(names, Preset::NAMES);
        for arg in PresetArg::value_variants() {
            let name = arg.to_possible_value().unwrap().get_name().to_string();
            assert_eq!(Preset::from_name(&name), Some(Preset::from(*arg)), "{name}");
        }
    }
}
