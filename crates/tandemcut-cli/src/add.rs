//! `tandemcut probe` and `tandemcut add` (#9): what a media file holds, and adding files to a
//! project as assets, and as clips when a track is given. The project changes only through
//! `add_asset` and `add_clip` operations; probe results stay out of it (cached by
//! `tandemcut-media`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Result, anyhow};
use clap::Args;
use tandemcut_core::time::format_time;
use tandemcut_core::{AssetKind, Project, adding};
use tandemcut_media::{Kind, MediaInfo};

use crate::edit::{Failure, Plan, print_json, time_arg};

#[derive(Debug, Args)]
pub struct ProbeArgs {
    /// The media file.
    pub file: PathBuf,
    /// Print the info as JSON.
    #[arg(long)]
    pub json: bool,
}

/// `tandemcut probe`: prints what a file holds.
pub fn probe(args: ProbeArgs) -> ExitCode {
    match tandemcut_media::probe_cached(&args.file) {
        Ok(probed) => {
            if args.json {
                print_json(&serde_json::to_value(&probed.info).expect("media info serializes"));
            } else {
                print!("{}", describe(&args.file, &probed.info));
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            Failure::input(anyhow!("cannot read {}: {e}", args.file.display())).report(args.json)
        }
    }
}

/// The info as a few lines of text.
fn describe(file: &Path, i: &MediaInfo) -> String {
    let mut out = format!("{}: {}\n", file.display(), i.kind.as_str());
    let mut line = |l: String| {
        out.push_str("  ");
        out.push_str(&l);
        out.push('\n');
    };
    if let Some(d) = i.duration {
        line(format!("length {}", format_time(d)));
    }
    if let (Some(w), Some(h)) = (i.width, i.height) {
        if i.rotation == 0 {
            line(format!("size {w}x{h}"));
        } else {
            line(format!("size {w}x{h} as shown (turned {}°)", i.rotation));
        }
    }
    if let Some(fps) = i.frame_rate {
        let mut l = format!("frame rate {} fps", round(fps));
        if i.variable_frame_rate {
            match i.real_frame_rate {
                Some(real) => l.push_str(&format!(" on average, variable (clock {})", round(real))),
                None => l.push_str(" on average, variable"),
            }
        }
        line(l);
    }
    if let Some(codec) = &i.video_codec {
        match &i.pixel_format {
            Some(p) => line(format!("video {codec}, {p}")),
            None => line(format!("video {codec}")),
        }
    }
    if i.has_audio {
        let mut l = format!("audio {}", i.audio_codec.as_deref().unwrap_or("?"));
        if let Some(c) = i.audio_channels {
            l.push_str(&format!(", {c} channel{}", if c == 1 { "" } else { "s" }));
        }
        if let Some(r) = i.sample_rate {
            l.push_str(&format!(", {r} Hz"));
        }
        line(l);
    } else if i.kind == Kind::Video {
        line("no audio".to_owned());
    }
    out
}

fn round(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

#[derive(Debug, Args)]
pub struct AddCmd {
    /// The media files: video, audio, images (PNG, JPEG) or fonts.
    #[arg(required = true, value_name = "FILE")]
    pub files: Vec<PathBuf>,
    /// Also put each file on this track as a clip covering the whole file, one after another.
    /// Images get 5 seconds. Fonts cannot go on a track.
    #[arg(long, value_name = "TRACK")]
    pub to_track: Option<String>,
    /// Where the first clip begins on the timeline. Default: the end of the track.
    #[arg(long, value_parser = time_arg, requires = "to_track")]
    pub at: Option<f64>,
    /// The asset's ID, with one file. Default: from the file name, such as a_interview.
    #[arg(long)]
    pub id: Option<String>,
}

/// The operations of `tandemcut add`: one `add_asset` per file, and an `add_clip` after it with
/// `--to-track`, all one batch.
pub fn plan_add(
    cmd: AddCmd,
    project: &Project,
    project_path: &Path,
    taken: &HashSet<String>,
) -> Result<Plan> {
    let request = adding::Request {
        to_track: cmd.to_track,
        at: cmd.at,
        id: cmd.id,
    };
    adding::check(project, &request, cmd.files.len()).map_err(|e| anyhow!(cli_words(&e)))?;
    let mut files = Vec::new();
    for file in &cmd.files {
        let info = tandemcut_media::probe_cached(file)
            .map_err(|e| anyhow!("cannot read {}: {e}", file.display()))?
            .info;
        files.push(adding::Probed {
            file: file.clone(),
            kind: asset_kind(info.kind),
            duration: info.duration,
        });
    }
    let planned = adding::plan(project, project_path, &files, &request, taken)
        .map_err(|e| anyhow!(cli_words(&e)))?;
    let names = planned.assets;
    let track = request.to_track;
    Ok(Plan {
        ops: planned.ops,
        describe: Box::new(move |created| {
            let clips: Vec<&String> = created.iter().filter(|id| !names.contains(id)).collect();
            let assets = if names.len() == 1 {
                format!("Added asset {}", names[0])
            } else {
                format!("Added assets {}", names.join(", "))
            };
            match (&track, clips.as_slice()) {
                (Some(track), [clip]) => format!("{assets} and clip {clip} on {track}"),
                (Some(track), clips) if !clips.is_empty() => {
                    let clips: Vec<&str> = clips.iter().map(|c| c.as_str()).collect();
                    format!("{assets} and clips {} on {track}", clips.join(", "))
                }
                _ => assets,
            }
        }),
    })
}

/// The planner's message in the CLI's words: its ID is `--id`.
fn cli_words(message: &str) -> String {
    message.replace(
        "an ID names one asset; give one file, or leave the ID out",
        "--id names one asset; give one file, or leave --id out",
    )
}

/// The probe's kind as the project's.
pub fn asset_kind(kind: Kind) -> AssetKind {
    match kind {
        Kind::Video => AssetKind::Video,
        Kind::Audio => AssetKind::Audio,
        Kind::Image => AssetKind::Image,
        Kind::Font => AssetKind::Font,
    }
}
