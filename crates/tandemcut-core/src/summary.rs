//! A short overview of a project for agents: what is on each track, where, from which file, what
//! looks wrong (gaps, overlaps) and who changed it last (#18). It reads the file as it is, valid
//! or not, and changes nothing.

use serde::Serialize;

use crate::history::Change;
use crate::model::{AssetKind, Clip, Project, Track, TrackKind};

/// Two times closer than this are the same time (float noise, not a gap).
const EPSILON: f64 = 1e-6;

/// How many logged changes the summary lists.
pub const LAST_CHANGES: usize = 5;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Summary {
    pub rev: u64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// End of the last clip or caption, in seconds.
    pub duration: f64,
    pub assets: usize,
    pub tracks: Vec<TrackSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<MarkerSummary>,
    /// The newest logged changes, oldest first.
    pub last_changes: Vec<Change>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TrackSummary {
    pub id: String,
    pub kind: TrackKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    /// Every clip, in timeline order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<ClipSummary>,
    /// Subtitle tracks: how many captions, and where they begin and end.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub captions: Option<CaptionsSummary>,
    /// Empty stretches between clips on a video track, which render as the background color.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<Span>,
    /// Clips that overlap the one before them by more than their transition allows.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub overlaps: Vec<Overlap>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ClipSummary {
    pub id: String,
    /// `video`, `audio`, `image` or `text`.
    pub kind: &'static str,
    pub start: f64,
    /// `null` when the clip has no length (an invalid clip).
    pub end: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    /// The asset's file, or `null` when the asset is missing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(rename = "in", skip_serializing_if = "Option::is_none")]
    pub source_in: Option<f64>,
    #[serde(rename = "out", skip_serializing_if = "Option::is_none")]
    pub source_out: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CaptionsSummary {
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<f64>,
    /// The first few words, so the agent can tell which transcript this is.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub first_words: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Span {
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Overlap {
    /// The earlier clip.
    pub clip: String,
    /// The clip that starts before it ends.
    pub next: String,
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MarkerSummary {
    pub id: String,
    pub time: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// How many words of the first captions [`CaptionsSummary::first_words`] holds.
const FIRST_WORDS: usize = 8;

/// The summary of `project`; `changes` is its log, oldest first (only the last few are kept).
pub fn summarize(project: &Project, changes: &[Change]) -> Summary {
    let tracks: Vec<TrackSummary> = project.tracks.iter().map(|t| track(project, t)).collect();
    let clip_ends = project
        .tracks
        .iter()
        .flat_map(|t| t.clips().iter().filter_map(Clip::end));
    let caption_ends = project
        .tracks
        .iter()
        .flat_map(|t| t.captions().iter().map(|c| c.end));
    let duration = clip_ends.chain(caption_ends).fold(0.0, f64::max);
    Summary {
        rev: project.rev,
        width: project.settings.width,
        height: project.settings.height,
        fps: project.settings.fps,
        duration,
        assets: project.assets.len(),
        tracks,
        markers: project
            .markers()
            .iter()
            .map(|m| MarkerSummary {
                id: m.id.clone(),
                time: m.time,
                label: m.label.clone(),
            })
            .collect(),
        last_changes: changes[changes.len().saturating_sub(LAST_CHANGES)..].to_vec(),
    }
}

fn track(project: &Project, t: &Track) -> TrackSummary {
    let mut order: Vec<&Clip> = t.clips().iter().collect();
    order.sort_by(|a, b| a.start.total_cmp(&b.start));
    let clips = order.iter().map(|c| clip(project, c)).collect();

    let mut gaps = Vec::new();
    let mut overlaps = Vec::new();
    // The latest end so far, so a short clip in between does not hide an overlap or invent a gap.
    let mut reach: Option<(f64, &Clip)> = None;
    for c in &order {
        let Some(end) = c.end() else { continue };
        if let Some((prev_end, prev)) = reach {
            let allowed = c.transition_in.as_ref().map_or(0.0, |tr| tr.duration);
            if prev_end - c.start > allowed + EPSILON {
                overlaps.push(Overlap {
                    clip: prev.id.clone(),
                    next: c.id.clone(),
                    start: c.start,
                    end: prev_end.min(end),
                });
            } else if t.kind == TrackKind::Video && c.start - prev_end > EPSILON {
                gaps.push(Span {
                    start: prev_end,
                    end: c.start,
                });
            }
        } else if t.kind == TrackKind::Video && c.start > EPSILON {
            gaps.push(Span {
                start: 0.0,
                end: c.start,
            });
        }
        if reach.is_none_or(|(prev_end, _)| end > prev_end) {
            reach = Some((end, c));
        }
    }

    let captions = (t.kind == TrackKind::Subtitle).then(|| {
        let caps = t.captions();
        let mut words: Vec<&str> = Vec::new();
        let mut cut = false;
        'captions: for c in caps {
            for w in c.text.split_whitespace() {
                if words.len() == FIRST_WORDS {
                    cut = true;
                    break 'captions;
                }
                words.push(w);
            }
        }
        let mut first_words = words.join(" ");
        if cut {
            first_words.push('…');
        }
        CaptionsSummary {
            count: caps.len(),
            start: caps.iter().map(|c| c.start).reduce(f64::min),
            end: caps.iter().map(|c| c.end).reduce(f64::max),
            first_words,
        }
    });

    TrackSummary {
        id: t.id.clone(),
        kind: t.kind,
        name: t.name.clone(),
        muted: t.is_muted(),
        locked: t.is_locked(),
        clips,
        captions,
        gaps,
        overlaps,
    }
}

fn clip(project: &Project, c: &Clip) -> ClipSummary {
    let asset = c.asset.as_deref().and_then(|id| project.asset(id));
    let kind = match (&c.asset, asset.map(|a| a.kind)) {
        (None, _) => "text",
        (Some(_), Some(AssetKind::Image)) => "image",
        (Some(_), Some(AssetKind::Audio)) => "audio",
        (Some(_), _) => "video",
    };
    ClipSummary {
        id: c.id.clone(),
        kind,
        start: c.start,
        end: c.end(),
        asset: c.asset.clone(),
        path: asset.map(|a| a.path.clone()),
        source_in: c.source_in,
        source_out: c.source_out,
        text: c.text.clone(),
    }
}
