//! `tandemcut probe` and `tandemcut add` (#9): what a media file holds, and adding files to a
//! project as assets, and as clips when a track is given. The project changes only through
//! `add_asset` and `add_clip` operations; probe results stay out of it (cached by
//! `tandemcut-media`).

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow, bail};
use clap::Args;
use serde_json::{Map, json};
use tandemcut_core::time::format_time;
use tandemcut_core::{Op, Project, TrackKind};
use tandemcut_media::{Kind, MediaInfo};

use crate::edit::{Failure, Plan, print_json, time_arg, track_end};

/// How long an image clip is when `add --to-track` puts one on a track.
pub const IMAGE_SECONDS: f64 = 5.0;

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
    if cmd.id.is_some() && cmd.files.len() > 1 {
        bail!("--id names one asset; give one file, or leave --id out");
    }
    let track_kind = match &cmd.to_track {
        Some(id) => Some(
            project
                .tracks
                .iter()
                .find(|t| &t.id == id)
                .map(|t| t.kind)
                .ok_or_else(|| anyhow!("no track with ID {id}"))?,
        ),
        None => None,
    };
    let mut start = match (&cmd.to_track, cmd.at) {
        (Some(_), Some(at)) => at,
        (Some(track), None) => track_end(project, track)?,
        (None, _) => 0.0,
    };
    let base = project_folder(project_path)?;
    let mut used: HashSet<String> = taken.clone();
    let mut ops = Vec::new();
    let mut names = Vec::new();
    for file in &cmd.files {
        let info = tandemcut_media::probe_cached(file)
            .map_err(|e| anyhow!("cannot read {}: {e}", file.display()))?
            .info;
        let id = match &cmd.id {
            Some(id) => id.clone(),
            None => free_id(&asset_id(file), &used),
        };
        used.insert(id.clone());
        let mut asset = Map::new();
        asset.insert("id".into(), json!(id));
        asset.insert("kind".into(), json!(info.kind.as_str()));
        asset.insert("path".into(), json!(relative_to(&base, file)?));
        ops.push(Op::AddAsset { asset, index: None });
        names.push(id.clone());

        let (Some(track), Some(kind)) = (&cmd.to_track, track_kind) else {
            continue;
        };
        let fits = match info.kind {
            Kind::Video | Kind::Image => kind == TrackKind::Video,
            Kind::Audio => kind == TrackKind::Audio,
            Kind::Font => bail!("{} is a font; a font cannot go on a track", file.display()),
        };
        if !fits {
            bail!(
                "{} is {} and {track} is a {} track; put it on {} track",
                file.display(),
                article(info.kind.as_str()),
                track_kind_name(kind),
                if info.kind == Kind::Audio {
                    "an audio"
                } else {
                    "a video"
                }
            );
        }
        let mut clip = Map::new();
        clip.insert("asset".into(), json!(id));
        clip.insert("start".into(), json!(start));
        let length = if info.kind == Kind::Image {
            clip.insert("duration".into(), json!(IMAGE_SECONDS));
            IMAGE_SECONDS
        } else {
            let d = info
                .duration
                .filter(|d| *d > 0.0)
                .with_context(|| format!("{} has no known length", file.display()))?;
            clip.insert("in".into(), json!(0.0));
            clip.insert("out".into(), json!(d));
            d
        };
        ops.push(Op::AddClip {
            track: track.clone(),
            clip,
            index: None,
        });
        start += length;
    }
    let track = cmd.to_track.clone();
    Ok(Plan {
        ops,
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

fn article(kind: &str) -> String {
    match kind {
        "audio" => "audio".to_owned(),
        "image" => "an image".to_owned(),
        k => format!("a {k}"),
    }
}

fn track_kind_name(kind: TrackKind) -> &'static str {
    match kind {
        TrackKind::Video => "video",
        TrackKind::Audio => "audio",
        TrackKind::Text => "text",
        TrackKind::Subtitle => "subtitle",
    }
}

/// `a_` and the file name in lower case, with letters outside a-z turned into the nearest one or
/// `_`: `Röportaj 1.mp4` is `a_roportaj_1`.
pub fn asset_id(file: &Path) -> String {
    let stem = file
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut id = String::from("a_");
    let mut last_underscore = true;
    for c in stem.chars().flat_map(char::to_lowercase) {
        let c = match c {
            'ç' => 'c',
            'ğ' => 'g',
            'ı' | 'î' | 'í' | 'ì' | 'ï' => 'i',
            'ö' | 'ó' | 'ò' | 'ô' | 'õ' | 'ø' => 'o',
            'ş' | 'ß' => 's',
            'ü' | 'ú' | 'ù' | 'û' => 'u',
            'ä' | 'á' | 'à' | 'â' | 'ã' | 'å' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'ñ' => 'n',
            c => c,
        };
        if c.is_ascii_alphanumeric() || c == '-' {
            id.push(c);
            last_underscore = false;
        } else if !last_underscore {
            id.push('_');
            last_underscore = true;
        }
        if id.len() >= 42 {
            break;
        }
    }
    let id = id.trim_end_matches('_');
    if id == "a" {
        "a_asset".to_owned()
    } else {
        id.to_owned()
    }
}

/// `base`, or `base_2`, `base_3`, ... whichever is free.
pub(crate) fn free_id(base: &str, taken: &HashSet<String>) -> String {
    if !taken.contains(base) {
        return base.to_owned();
    }
    (2..)
        .map(|n| format!("{base}_{n}"))
        .find(|id| !taken.contains(id))
        .expect("some number is free")
}

/// The folder of the project file, absolute.
fn project_folder(project_path: &Path) -> Result<PathBuf> {
    let absolute = absolute(project_path)?;
    Ok(absolute
        .parent()
        .map_or_else(|| PathBuf::from("/"), Path::to_path_buf))
}

/// `file` relative to `base`, with `/` between parts, as the project stores asset paths. A file
/// on another drive (Windows) keeps its absolute path.
fn relative_to(base: &Path, file: &Path) -> Result<String> {
    let file = absolute(file)?;
    let (b, f): (Vec<Component>, Vec<Component>) =
        (base.components().collect(), file.components().collect());
    if b.first() != f.first() {
        return Ok(file.to_string_lossy().into_owned());
    }
    let common = b.iter().zip(&f).take_while(|(x, y)| x == y).count();
    let mut parts: Vec<String> = vec!["..".to_owned(); b.len() - common];
    parts.extend(
        f[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    Ok(parts.join("/"))
}

/// The path made absolute and `.`/`..` resolved without following links, so a project in a
/// linked folder keeps paths as the person sees them.
fn absolute(path: &Path) -> Result<PathBuf> {
    let joined = std::path::absolute(path)
        .with_context(|| format!("cannot find the full path of {}", path.display()))?;
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_come_from_the_file_name() {
        assert_eq!(asset_id(Path::new("media/Interview.mp4")), "a_interview");
        assert_eq!(
            asset_id(Path::new("Röportaj 1 (son).MOV")),
            "a_roportaj_1_son"
        );
        assert_eq!(asset_id(Path::new("çekim-ğüşı.wav")), "a_cekim-gusi");
        assert_eq!(asset_id(Path::new("日本.png")), "a_asset");
        let taken: HashSet<String> = ["a_x".to_owned(), "a_x_2".to_owned()].into();
        assert_eq!(free_id("a_x", &taken), "a_x_3");
        assert_eq!(free_id("a_y", &taken), "a_y");
    }

    #[test]
    fn paths_are_relative_to_the_project_folder() {
        let base = Path::new("/work/film");
        assert_eq!(
            relative_to(base, Path::new("/work/film/media/a.mp4")).unwrap(),
            "media/a.mp4"
        );
        assert_eq!(
            relative_to(base, Path::new("/work/shared/../music/b.mp3")).unwrap(),
            "../music/b.mp3"
        );
    }
}
