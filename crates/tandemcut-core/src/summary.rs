//! A short overview of a project for agents: what is on each track, where, from which file, what
//! looks wrong (gaps, overlaps) and who changed it last (#18). It reads the file as it is, valid
//! or not, and changes nothing.

use serde::Serialize;

use crate::history::Change;
use crate::model::{AssetKind, Clip, Project, Track, TrackKind};
use crate::time::format_time;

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

/// About this many clip lines in the text, over all tracks; a long track shows its first and
/// last clips and counts the rest, so 50 clips still fit in about 60 lines.
const CLIP_LINES: usize = 40;
/// Fewest clip lines a track gets, however many tracks there are.
const MIN_TRACK_LINES: usize = 6;
/// Gaps or overlaps listed per track before the rest is counted.
const PROBLEM_LINES: usize = 5;
/// Characters of a text clip shown.
const TEXT_CHARS: usize = 40;

/// The summary as text, a few dozen lines however long the project is. Times are `m:ss.mmm` on
/// the timeline. `all_clips` names where a reader finds the clips a long track leaves out, such as
/// `tandemcut summary --json`.
pub fn text(file: &str, s: &Summary, all_clips: &str) -> String {
    let mut out = String::new();
    let mut line = |l: String| {
        out.push_str(&l);
        out.push('\n');
    };
    line(format!(
        "{file}: rev {}, {}x{}, {} fps, {} long, {} asset{}",
        s.rev,
        s.width,
        s.height,
        s.fps,
        format_time(s.duration),
        s.assets,
        plural(s.assets)
    ));
    let clip_tracks = s.tracks.iter().filter(|t| !t.clips.is_empty()).count();
    let per_track = (CLIP_LINES / clip_tracks.max(1)).max(MIN_TRACK_LINES);
    if s.tracks.is_empty() {
        line("No tracks yet.".to_owned());
    }
    for t in &s.tracks {
        track_lines(t, per_track, all_clips, &mut line);
    }
    if !s.markers.is_empty() {
        let marks: Vec<String> = s
            .markers
            .iter()
            .map(|m| match &m.label {
                Some(label) => format!("{} {} {label}", m.id, format_time(m.time)),
                None => format!("{} {}", m.id, format_time(m.time)),
            })
            .collect();
        line(format!("Markers: {}", marks.join(", ")));
    }
    if s.last_changes.is_empty() {
        line("No changes logged yet.".to_owned());
    } else {
        line("Last changes:".to_owned());
        for c in &s.last_changes {
            let undone = if c.undone { "  (undone)" } else { "" };
            line(format!("  #{} {} {}{undone}", c.rev, c.by, c.summary));
        }
    }
    out
}

fn track_lines(t: &TrackSummary, limit: usize, all_clips: &str, line: &mut impl FnMut(String)) {
    let mut head = format!("{} {}", t.id, kind_name(t.kind));
    if let Some(name) = &t.name {
        head.push_str(&format!(" {name:?}"));
    }
    let flags: Vec<&str> = [(t.muted, "muted"), (t.locked, "locked")]
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, f)| *f)
        .collect();
    if !flags.is_empty() {
        head.push_str(&format!(" ({})", flags.join(", ")));
    }
    if let Some(c) = &t.captions {
        let mut l = format!("{head}: {} caption{}", c.count, plural(c.count));
        if let (Some(start), Some(end)) = (c.start, c.end) {
            l.push_str(&format!(", {}–{}", format_time(start), format_time(end)));
        }
        if !c.first_words.is_empty() {
            l.push_str(&format!(", {:?}", c.first_words));
        }
        line(l);
        return;
    }
    if t.clips.is_empty() {
        line(format!("{head}: empty"));
        return;
    }
    line(format!(
        "{head}: {} clip{}",
        t.clips.len(),
        plural(t.clips.len())
    ));
    let width = t.clips.iter().map(|c| c.id.len()).max().unwrap_or(0);
    if t.clips.len() <= limit {
        for c in &t.clips {
            line(clip_line(c, width));
        }
    } else {
        let first = limit / 2;
        let last = limit - first - 1;
        for c in &t.clips[..first] {
            line(clip_line(c, width));
        }
        let hidden = &t.clips[first..t.clips.len() - last];
        let from = hidden.first().map_or(0.0, |c| c.start);
        let to = hidden.iter().filter_map(|c| c.end).fold(from, f64::max);
        line(format!(
            "  … {} more clips, {}–{} (all of them: {all_clips})",
            hidden.len(),
            format_time(from),
            format_time(to)
        ));
        for c in &t.clips[t.clips.len() - last..] {
            line(clip_line(c, width));
        }
    }
    let gaps: Vec<String> = t
        .gaps
        .iter()
        .map(|g| format!("{}–{}", format_time(g.start), format_time(g.end)))
        .collect();
    listed("gap", &gaps, line);
    let overlaps: Vec<String> = t
        .overlaps
        .iter()
        .map(|o| {
            format!(
                "{} and {} at {}–{}",
                o.clip,
                o.next,
                format_time(o.start),
                format_time(o.end)
            )
        })
        .collect();
    listed("overlap", &overlaps, line);
}

/// `  gaps: a, b, c and 2 more`.
fn listed(what: &str, items: &[String], line: &mut impl FnMut(String)) {
    if items.is_empty() {
        return;
    }
    let shown = items.len().min(PROBLEM_LINES);
    let mut l = format!(
        "  {what}{}: {}",
        plural(items.len()),
        items[..shown].join(", ")
    );
    if items.len() > shown {
        l.push_str(&format!(" and {} more", items.len() - shown));
    }
    line(l);
}

fn clip_line(c: &ClipSummary, width: usize) -> String {
    let span = match c.end {
        Some(end) => format!("{}–{}", format_time(c.start), format_time(end)),
        None => format!("{}–?", format_time(c.start)),
    };
    let mut l = format!("  {:width$}  {:5}  {span}", c.id, c.kind);
    match (&c.text, &c.path, &c.asset) {
        (Some(text), _, _) => {
            let mut shown: String = text.chars().take(TEXT_CHARS).collect();
            if text.chars().count() > TEXT_CHARS {
                shown.push('…');
            }
            l.push_str(&format!("  {shown:?}"));
        }
        (None, Some(path), _) => {
            l.push_str(&format!("  {path}"));
            if let (Some(i), Some(o)) = (c.source_in, c.source_out) {
                l.push_str(&format!(" at {}–{}", format_time(i), format_time(o)));
            }
        }
        (None, None, Some(asset)) => l.push_str(&format!("  missing asset {asset}")),
        (None, None, None) => {}
    }
    l
}

fn kind_name(k: TrackKind) -> &'static str {
    match k {
        TrackKind::Video => "video",
        TrackKind::Audio => "audio",
        TrackKind::Text => "text",
        TrackKind::Subtitle => "subtitle",
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}
