//! Adding media files to a project (#9, #26): one `add_asset` per file, and an `add_clip` after
//! it when a track is given, clips one after another. Pure planning: the caller probes the files
//! (the CLI and the MCP server use `tandemcut-media`) and applies the operations as one batch.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use serde_json::{Map, json};

use crate::model::{AssetKind, Project, TrackKind};
use crate::ops::Op;

/// How long an image clip is when an add puts one on a track.
pub const IMAGE_SECONDS: f64 = 5.0;

/// A media file as a probe found it.
#[derive(Debug, Clone, PartialEq)]
pub struct Probed {
    /// The file as the caller names it: relative to the current folder, or absolute.
    pub file: PathBuf,
    pub kind: AssetKind,
    /// Seconds; `None` when unknown (images, fonts, some streams).
    pub duration: Option<f64>,
}

/// What to add besides the assets.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Request {
    /// Also put each file on this track as a clip covering the whole file.
    pub to_track: Option<String>,
    /// Where the first clip begins. Default: the end of the track.
    pub at: Option<f64>,
    /// The asset's ID, with one file. Default: from the file name, such as `a_interview`.
    pub id: Option<String>,
}

/// The operations of an add, and the asset IDs they create, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub ops: Vec<Op>,
    pub assets: Vec<String>,
}

/// Refuses a request that cannot work whatever the files hold, before they are probed: an ID
/// for several files, or a track that does not exist.
pub fn check(project: &Project, request: &Request, files: usize) -> Result<(), String> {
    if request.id.is_some() && files > 1 {
        return Err("an ID names one asset; give one file, or leave the ID out".to_owned());
    }
    if let Some(track) = &request.to_track {
        track_kind(project, track)?;
    }
    Ok(())
}

/// The add's operations. `taken` holds the IDs in use, including those of the log, so an ID is
/// never reused (`Session::taken_ids`).
pub fn plan(
    project: &Project,
    project_path: &Path,
    files: &[Probed],
    request: &Request,
    taken: &HashSet<String>,
) -> Result<Plan, String> {
    check(project, request, files.len())?;
    let kind = match &request.to_track {
        Some(track) => Some(track_kind(project, track)?),
        None => None,
    };
    let mut start = match (&request.to_track, request.at) {
        (Some(_), Some(at)) => at,
        (Some(track), None) => track_end(project, track).unwrap_or(0.0),
        (None, _) => 0.0,
    };
    let base = project_folder(project_path)?;
    let mut used = taken.clone();
    let mut ops = Vec::new();
    let mut assets = Vec::new();
    for probed in files {
        let file = &probed.file;
        let id = match &request.id {
            Some(id) => id.clone(),
            None => free_id(&asset_id(file), &used),
        };
        used.insert(id.clone());
        let mut asset = Map::new();
        asset.insert("id".into(), json!(id));
        asset.insert("kind".into(), json!(kind_name(probed.kind)));
        asset.insert("path".into(), json!(relative_to(&base, file)?));
        ops.push(Op::AddAsset { asset, index: None });
        assets.push(id.clone());

        let (Some(track), Some(kind)) = (&request.to_track, kind) else {
            continue;
        };
        let fits = match probed.kind {
            AssetKind::Video | AssetKind::Image => kind == TrackKind::Video,
            AssetKind::Audio => kind == TrackKind::Audio,
            AssetKind::Font => {
                return Err(format!(
                    "{} is a font; a font cannot go on a track",
                    file.display()
                ));
            }
        };
        if !fits {
            return Err(format!(
                "{} is {} and {track} is {} track; put it on {} track",
                file.display(),
                article(probed.kind),
                track_article(kind),
                if probed.kind == AssetKind::Audio {
                    "an audio"
                } else {
                    "a video"
                }
            ));
        }
        let mut clip = Map::new();
        clip.insert("asset".into(), json!(id));
        clip.insert("start".into(), json!(start));
        let length = if probed.kind == AssetKind::Image {
            clip.insert("duration".into(), json!(IMAGE_SECONDS));
            IMAGE_SECONDS
        } else {
            let d = probed
                .duration
                .filter(|d| *d > 0.0)
                .ok_or_else(|| format!("{} has no known length", file.display()))?;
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
    Ok(Plan { ops, assets })
}

/// Where the last clip of `track` ends: 0 for an empty track, `None` for no such track.
pub fn track_end(project: &Project, track: &str) -> Option<f64> {
    let t = project.tracks.iter().find(|t| t.id == track)?;
    Some(
        t.clips()
            .iter()
            .map(|c| match (c.source_in, c.source_out, c.duration) {
                (_, _, Some(d)) => c.start + d,
                (Some(i), Some(o), None) => c.start + (o - i),
                _ => c.start,
            })
            .fold(0.0, f64::max),
    )
}

fn track_kind(project: &Project, track: &str) -> Result<TrackKind, String> {
    project
        .tracks
        .iter()
        .find(|t| t.id == track)
        .map(|t| t.kind)
        .ok_or_else(|| format!("no track with ID {track}"))
}

fn kind_name(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::Video => "video",
        AssetKind::Audio => "audio",
        AssetKind::Image => "image",
        AssetKind::Font => "font",
    }
}

/// How an asset kind reads in a sentence: "a video", "audio", "an image", "a font".
pub fn article(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::Audio => "audio",
        AssetKind::Image => "an image",
        AssetKind::Video => "a video",
        AssetKind::Font => "a font",
    }
}

/// A track kind with its article, for "is an audio track" (#163).
fn track_article(kind: TrackKind) -> &'static str {
    match kind {
        TrackKind::Video => "a video",
        TrackKind::Audio => "an audio",
        TrackKind::Text => "a text",
        TrackKind::Subtitle => "a subtitle",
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
pub fn free_id(base: &str, taken: &HashSet<String>) -> String {
    if !taken.contains(base) {
        return base.to_owned();
    }
    (2..)
        .map(|n| format!("{base}_{n}"))
        .find(|id| !taken.contains(id))
        .expect("some number is free")
}

/// The folder of the project file, absolute.
fn project_folder(project_path: &Path) -> Result<PathBuf, String> {
    let absolute = absolute(project_path)?;
    Ok(absolute
        .parent()
        .map_or_else(|| PathBuf::from("/"), Path::to_path_buf))
}

/// `file` relative to `base`, with `/` between parts, as the project stores asset paths. A file
/// on another drive (Windows) keeps its absolute path.
fn relative_to(base: &Path, file: &Path) -> Result<String, String> {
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
pub fn absolute(path: &Path) -> Result<PathBuf, String> {
    let joined = std::path::absolute(path)
        .map_err(|e| format!("cannot find the full path of {}: {e}", path.display()))?;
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
    use crate::model::Preset;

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

    #[test]
    fn clips_follow_one_another_from_the_end_of_the_track() {
        let mut project = Project::new(Preset::Horizontal, 30.0);
        let track = serde_json::from_value(json!({"id": "t_1", "kind": "video", "clips": [
            {"id": "c_1", "asset": "a_old", "start": 2.0, "in": 0.0, "out": 3.0}
        ]}))
        .unwrap();
        project.tracks.push(track);
        let files = [
            Probed {
                file: "/work/film/media/Talk.mp4".into(),
                kind: AssetKind::Video,
                duration: Some(10.0),
            },
            Probed {
                file: "/work/film/logo.png".into(),
                kind: AssetKind::Image,
                duration: None,
            },
        ];
        let request = Request {
            to_track: Some("t_1".into()),
            ..Request::default()
        };
        let taken: HashSet<String> = ["a_talk".to_owned()].into();
        let plan = plan(
            &project,
            Path::new("/work/film/film.tandem.json"),
            &files,
            &request,
            &taken,
        )
        .unwrap();
        assert_eq!(plan.assets, ["a_talk_2", "a_logo"]);
        let ops = serde_json::to_value(&plan.ops).unwrap();
        assert_eq!(ops[0]["args"]["asset"]["path"], "media/Talk.mp4");
        assert_eq!(ops[1]["args"]["clip"]["start"], 5.0);
        assert_eq!(ops[1]["args"]["clip"]["out"], 10.0);
        assert_eq!(ops[3]["args"]["clip"]["start"], 15.0);
        assert_eq!(ops[3]["args"]["clip"]["duration"], IMAGE_SECONDS);
    }

    #[test]
    fn refuses_what_cannot_go_on_the_track() {
        let mut project = Project::new(Preset::Horizontal, 30.0);
        project.tracks.push(
            serde_json::from_value(json!({"id": "t_a", "kind": "audio", "clips": []})).unwrap(),
        );
        let request = |track: &str| Request {
            to_track: Some(track.into()),
            ..Request::default()
        };
        let video = Probed {
            file: "/w/a.mp4".into(),
            kind: AssetKind::Video,
            duration: Some(1.0),
        };
        let path = Path::new("/w/f.tandem.json");
        let none = HashSet::new();
        let e = plan(
            &project,
            path,
            std::slice::from_ref(&video),
            &request("t_a"),
            &none,
        )
        .unwrap_err();
        assert_eq!(
            e,
            "/w/a.mp4 is a video and t_a is an audio track; put it on a video track"
        );
        let e = plan(&project, path, &[video], &request("t_x"), &none).unwrap_err();
        assert_eq!(e, "no track with ID t_x");
        let two = Request {
            id: Some("a_x".into()),
            ..Request::default()
        };
        assert!(check(&project, &two, 2).is_err());
    }
}
