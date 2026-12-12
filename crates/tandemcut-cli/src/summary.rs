//! `tandemcut summary`: what is in the project, in a few dozen lines an agent can read before it
//! plans an edit (#18).

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::Args;
use tandemcut_core::summary::{ClipSummary, Summary, TrackSummary, summarize};
use tandemcut_core::{TrackKind, history};

use crate::edit::{Failure, print_json};
use crate::time::format_time;

#[derive(Debug, Args)]
pub struct SummaryArgs {
    /// The project file. Default: the only *.tandem.json in the current folder.
    #[arg(long, value_name = "FILE")]
    pub project: Option<PathBuf>,
    /// Print every clip as JSON (times in seconds) instead of the short text.
    #[arg(long)]
    pub json: bool,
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

pub fn summary(args: SummaryArgs, find: impl Fn() -> Result<PathBuf>) -> ExitCode {
    match build(args.project, find) {
        Ok((path, s)) => {
            if args.json {
                print_json(&serde_json::to_value(&s).expect("a summary always serializes"));
            } else {
                print!("{}", text(&path.display().to_string(), &s));
            }
            ExitCode::SUCCESS
        }
        Err(e) => Failure::input(e).report(args.json),
    }
}

fn build(
    project: Option<PathBuf>,
    find: impl Fn() -> Result<PathBuf>,
) -> Result<(PathBuf, Summary)> {
    let path = project.map_or_else(find, Ok)?;
    let file = tandemcut_core::read_file(&path).map_err(|e| match e {
        tandemcut_core::LoadError::Io { source, .. } => {
            anyhow::Error::new(source).context(format!("cannot read {}", path.display()))
        }
        e => anyhow::anyhow!("{}", e.to_issue()),
    })?;
    let changes = history::read(&path).with_context(|| "cannot read the change log")?;
    let s = summarize(&file, &changes);
    Ok((path, s))
}

/// The summary as text. Times are `m:ss.mmm` on the timeline.
pub fn text(file: &str, s: &Summary) -> String {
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
        track(t, per_track, &mut line);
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

fn track(t: &TrackSummary, limit: usize, line: &mut impl FnMut(String)) {
    let mut head = format!("{} {}", t.id, kind(t.kind));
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
            line(clip(c, width));
        }
    } else {
        let first = limit / 2;
        let last = limit - first - 1;
        for c in &t.clips[..first] {
            line(clip(c, width));
        }
        let hidden = &t.clips[first..t.clips.len() - last];
        let from = hidden.first().map_or(0.0, |c| c.start);
        let to = hidden.iter().filter_map(|c| c.end).fold(from, f64::max);
        line(format!(
            "  … {} more clips, {}–{} (all of them: tandemcut summary --json)",
            hidden.len(),
            format_time(from),
            format_time(to)
        ));
        for c in &t.clips[t.clips.len() - last..] {
            line(clip(c, width));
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

fn clip(c: &ClipSummary, width: usize) -> String {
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

fn kind(k: TrackKind) -> &'static str {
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
