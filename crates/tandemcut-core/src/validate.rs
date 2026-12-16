//! Checks a project beyond its JSON shape: unique IDs, references, overlaps, ranges.
//!
//! Every problem is an [`Issue`] with a JSON path, a stable code for programs and a plain-English
//! message for people.

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::Serialize;

use crate::model::{AssetKind, Caption, Clip, Project, Style, Track, TrackKind, Word};

/// Two times closer than this are treated as equal (float noise, not a real overlap).
const EPSILON: f64 = 1e-6;

/// Transition types v1 can render. A data-driven list, so more can be added later (D11).
pub const TRANSITION_TYPES: &[&str] = &["fade"];
/// Values of a clip's `framing` (#29).
pub const FRAMINGS: &[&str] = &["fill", "fit"];
/// Text animations v1 can render.
pub const ANIMATIONS: &[&str] = &["none", "fade"];

/// Whether a style sets one field.
pub type SetsField = fn(&Style) -> bool;

/// Style fields only subtitle tracks use, as the file names them, what a text clip uses
/// instead, and whether a style sets the field. On a text clip they are valid but do nothing
/// (#150). One row a field, so a name, its advice and its check cannot drift apart.
pub const CAPTION_ONLY_STYLE: &[(&str, &str, SetsField)] = &[
    ("y", "place the title with position", |s| s.y.is_some()),
    ("box", "a text clip has no box", |s| s.caption_box.is_some()),
    ("uppercase", "write the text in capitals", |s| {
        s.uppercase.is_some()
    }),
    ("highlight", "it colors the spoken word of a caption", |s| {
        s.highlight.is_some()
    }),
    (
        "max_chars",
        "break the lines with \\n; a line wider than the frame wraps",
        |s| s.max_chars.is_some(),
    ),
];

/// Fields that are valid but do nothing: caption-only style fields on text clips (#150). Unlike
/// [`validate`]'s problems, these never block an edit. With `clips`, only those clips' fields.
pub fn unused_fields(project: &Project, clips: Option<&[String]>) -> Vec<Issue> {
    let mut found = Vec::new();
    for (t, track) in project.tracks.iter().enumerate() {
        if track.kind != TrackKind::Text {
            continue;
        }
        for (c, clip) in track.clips.iter().flatten().enumerate() {
            if clips.is_some_and(|ids| !ids.contains(&clip.id)) {
                continue;
            }
            let Some(style) = &clip.style else { continue };
            for (field, instead, set) in CAPTION_ONLY_STYLE {
                if set(style) {
                    found.push(Issue::new(
                        format!("$.tracks[{t}].clips[{c}].style.{field}"),
                        "UNUSED_FIELD",
                        format!(
                            "text clip {}: style.{field} is for subtitle tracks and does nothing \
                             here; {instead}",
                            clip.id
                        ),
                    ));
                }
            }
        }
    }
    found
}

/// One problem found in a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Issue {
    /// JSON path, such as `$.tracks[0].clips[1].out`.
    pub path: String,
    /// Stable code, such as `CLIP_OVERLAP`.
    pub code: &'static str,
    pub message: String,
}

impl Issue {
    pub fn new(path: impl Into<String>, code: &'static str, message: impl Into<String>) -> Issue {
        Issue {
            path: path.into(),
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

/// The largest text `size` a style may set, as a multiple of the output height (#145): text
/// this big already overflows the frame, and much bigger text draws nothing at all.
pub const MAX_SIZE_HEIGHTS: f64 = 4.0;
/// The largest `transform.scale` a clip may set (#145): far past this the renderer draws
/// nothing, so a typo would give an empty frame with no error.
pub const MAX_SCALE: f64 = 20.0;

/// Returns every problem in the project; an empty list means it is valid.
pub fn validate(project: &Project) -> Vec<Issue> {
    let mut v = Validator {
        project,
        issues: Vec::new(),
        ids: HashMap::new(),
    };
    v.run();
    v.issues
}

struct Validator<'a> {
    project: &'a Project,
    issues: Vec<Issue>,
    /// Every ID seen so far and the path where it was first used.
    ids: HashMap<&'a str, String>,
}

impl<'a> Validator<'a> {
    fn push(&mut self, path: impl Into<String>, code: &'static str, message: impl Into<String>) {
        self.issues.push(Issue::new(path, code, message));
    }

    fn run(&mut self) {
        self.settings();
        let p = self.project;
        for (i, asset) in p.assets.iter().enumerate() {
            self.id(&asset.id, format!("$.assets[{i}].id"));
        }
        for (t, track) in p.tracks.iter().enumerate() {
            self.track(t, track);
        }
        for (i, marker) in p.markers().iter().enumerate() {
            let path = format!("$.markers[{i}]");
            self.id(&marker.id, format!("{path}.id"));
            self.non_negative(marker.time, format!("{path}.time"), "the marker time");
        }
    }

    fn settings(&mut self) {
        let s = &self.project.settings;
        for (value, name) in [(s.width, "width"), (s.height, "height")] {
            if value == 0 || value % 2 != 0 {
                self.push(
                    format!("$.settings.{name}"),
                    "BAD_SIZE",
                    format!(
                        "{name} must be a positive even number (H.264 needs that), got {value}"
                    ),
                );
            }
        }
        if !(s.fps > 0.0 && s.fps <= 240.0) {
            self.push(
                "$.settings.fps",
                "OUT_OF_RANGE",
                format!(
                    "fps must be above 0 and at most 240, got {}",
                    short_number(s.fps)
                ),
            );
        }
        if s.sample_rate == Some(0) {
            self.push(
                "$.settings.sample_rate",
                "OUT_OF_RANGE",
                "sample_rate must be above 0",
            );
        }
        if let Some(color) = &s.background {
            self.color(color, "$.settings.background".to_owned());
        }
    }

    fn id(&mut self, id: &'a str, path: String) {
        if id.is_empty() {
            self.push(path, "EMPTY_ID", "an ID cannot be empty");
            return;
        }
        if let Some(first) = self.ids.get(id) {
            let message = format!("ID {id:?} is already used at {first}; IDs must be unique");
            self.push(path, "DUPLICATE_ID", message);
        } else {
            self.ids.insert(id, path);
        }
    }

    fn track(&mut self, t: usize, track: &'a Track) {
        let path = format!("$.tracks[{t}]");
        self.id(&track.id, format!("{path}.id"));

        match track.kind {
            TrackKind::Subtitle => {
                if track.clips.is_some() {
                    self.push(
                        format!("{path}.clips"),
                        "WRONG_FIELD",
                        format!(
                            "subtitle track {} holds captions, not clips; use \"captions\"",
                            track.id
                        ),
                    );
                }
                if let Some(style) = &track.style {
                    self.style(style, format!("{path}.style"), crate::caption::SIZE);
                }
                if let Some(language) = &track.language
                    && !is_language_tag(language)
                {
                    self.push(
                        format!("{path}.language"),
                        "BAD_LANGUAGE",
                        format!(
                            "language must be a tag such as \"tr\" or \"en-US\", got {language:?}"
                        ),
                    );
                }
                self.captions(&path, track.captions());
            }
            _ => {
                for (present, field) in [
                    (track.style.is_some(), "style"),
                    (track.language.is_some(), "language"),
                ] {
                    if present {
                        self.push(
                            format!("{path}.{field}"),
                            "WRONG_FIELD",
                            format!(
                                "only subtitle tracks have a {field}; track {} is {} track",
                                track.id,
                                with_article(kind_name(track.kind))
                            ),
                        );
                    }
                }
                if track.captions.is_some() {
                    self.push(
                        format!("{path}.captions"),
                        "WRONG_FIELD",
                        format!(
                            "only subtitle tracks have captions; track {} is {} track",
                            track.id,
                            with_article(kind_name(track.kind))
                        ),
                    );
                }
                for (c, clip) in track.clips().iter().enumerate() {
                    self.clip(track, clip, format!("{path}.clips[{c}]"));
                }
                self.overlaps(&path, track);
            }
        }
    }

    fn clip(&mut self, track: &Track, clip: &'a Clip, path: String) {
        self.id(&clip.id, format!("{path}.id"));
        self.non_negative(clip.start, format!("{path}.start"), "start");

        if track.kind == TrackKind::Text {
            self.text_clip(clip, &path);
        } else {
            self.media_clip(track, clip, &path);
        }

        if let Some(volume) = clip.volume {
            self.range(volume, 0.0, 2.0, format!("{path}.volume"), "volume");
        }
        if let Some(opacity) = clip.opacity {
            self.range(opacity, 0.0, 1.0, format!("{path}.opacity"), "opacity");
        }
        for (fade, name) in [(clip.fade_in, "fade_in"), (clip.fade_out, "fade_out")] {
            if let Some(fade) = fade {
                self.non_negative(fade, format!("{path}.{name}"), name);
            }
        }
        if let Some(t) = &clip.transform {
            let tpath = format!("{path}.transform");
            if let Some(scale) = t.scale {
                if !above(scale, 0.0) {
                    self.push(
                        format!("{tpath}.scale"),
                        "OUT_OF_RANGE",
                        format!("scale must be above 0, got {}", short_number(scale)),
                    );
                } else if above(scale, MAX_SCALE) {
                    self.push(
                        format!("{tpath}.scale"),
                        "OUT_OF_RANGE",
                        format!(
                            "scale must be at most {MAX_SCALE}, got {}",
                            short_number(scale)
                        ),
                    );
                } else if track.kind == TrackKind::Text {
                    self.scaled_text(clip, scale, format!("{tpath}.scale"));
                }
            }
            if let Some(x) = t.x {
                self.range(x, 0.0, 1.0, format!("{tpath}.x"), "x");
            }
            if let Some(y) = t.y {
                self.range(y, 0.0, 1.0, format!("{tpath}.y"), "y");
            }
        }
        if let Some(framing) = &clip.framing {
            let fpath = format!("{path}.framing");
            if track.kind != TrackKind::Video {
                self.push(
                    fpath.clone(),
                    "WRONG_FIELD",
                    "framing is only for clips on video tracks",
                );
            }
            if !FRAMINGS.contains(&framing.as_str()) {
                self.push(
                    fpath,
                    "UNKNOWN_VALUE",
                    format!(
                        "unknown framing {framing:?}; use one of: {}",
                        FRAMINGS.join(", ")
                    ),
                );
            }
        }
        if let Some(tr) = &clip.transition_in {
            let tpath = format!("{path}.transition_in");
            if track.kind != TrackKind::Video {
                self.push(
                    tpath.clone(),
                    "WRONG_FIELD",
                    "transition_in is only for clips on video tracks",
                );
            }
            if !TRANSITION_TYPES.contains(&tr.kind.as_str()) {
                self.push(
                    format!("{tpath}.type"),
                    "UNKNOWN_VALUE",
                    format!(
                        "unknown transition type {:?}; use one of: {}",
                        tr.kind,
                        TRANSITION_TYPES.join(", ")
                    ),
                );
            }
            if !above(tr.duration, 0.0) {
                self.push(
                    format!("{tpath}.duration"),
                    "OUT_OF_RANGE",
                    format!(
                        "the transition duration must be above 0, got {}",
                        tr.duration
                    ),
                );
            }
        }
    }

    fn media_clip(&mut self, track: &Track, clip: &'a Clip, path: &str) {
        let kind = kind_name(track.kind);
        match &clip.asset {
            None => self.push(
                format!("{path}.asset"),
                "MISSING_FIELD",
                format!(
                    "clip {} on {kind} track {} needs an \"asset\"",
                    clip.id, track.id
                ),
            ),
            Some(asset_id) => match self.project.asset(asset_id) {
                None => self.push(
                    format!("{path}.asset"),
                    "UNKNOWN_REF",
                    format!(
                        "clip {} uses asset {asset_id:?}, which is not in \"assets\"",
                        clip.id
                    ),
                ),
                Some(asset) => {
                    let fits = match track.kind {
                        TrackKind::Video => {
                            matches!(asset.kind, AssetKind::Video | AssetKind::Image)
                        }
                        // The sound of a video file may go on an audio track.
                        TrackKind::Audio => {
                            matches!(asset.kind, AssetKind::Audio | AssetKind::Video)
                        }
                        TrackKind::Text | TrackKind::Subtitle => false,
                    };
                    if !fits {
                        self.push(
                            format!("{path}.asset"),
                            "WRONG_KIND",
                            format!(
                                "clip {} puts {} asset {} on {kind} track {}",
                                clip.id,
                                asset_kind_name(asset.kind),
                                asset.id,
                                track.id
                            ),
                        );
                    }
                }
            },
        }
        let is_image = clip
            .asset
            .as_deref()
            .and_then(|a| self.project.asset(a))
            .is_some_and(|a| a.kind == AssetKind::Image);
        if is_image {
            self.image_clip(clip, path);
            return;
        }
        match (clip.source_in, clip.source_out) {
            (Some(i), Some(o)) => {
                self.non_negative(i, format!("{path}.in"), "in");
                if !above(o, i) {
                    self.push(
                        format!("{path}.out"),
                        "BAD_RANGE",
                        format!("clip {}: out ({o}) must be greater than in ({i})", clip.id),
                    );
                }
            }
            (None, _) => self.push(
                format!("{path}.in"),
                "MISSING_FIELD",
                format!(
                    "clip {} needs \"in\" and \"out\" (seconds in the source)",
                    clip.id
                ),
            ),
            (Some(_), None) => self.push(
                format!("{path}.out"),
                "MISSING_FIELD",
                format!(
                    "clip {} needs \"in\" and \"out\" (seconds in the source)",
                    clip.id
                ),
            ),
        }
        if clip.duration.is_some() {
            self.push(
                format!("{path}.duration"),
                "WRONG_FIELD",
                format!(
                    "clip {} is a media clip; its length is out - in, so remove \"duration\"",
                    clip.id
                ),
            );
        }
    }

    /// An image has no source length, so its clip is timed like a text clip: `start` +
    /// `duration`, with no `in` or `out` (#52).
    fn image_clip(&mut self, clip: &'a Clip, path: &str) {
        if clip.source_in.is_some() || clip.source_out.is_some() {
            let field = if clip.source_in.is_some() {
                "in"
            } else {
                "out"
            };
            self.push(
                format!("{path}.{field}"),
                "WRONG_FIELD",
                format!(
                    "clip {} shows an image, which has no source time; remove \"in\" and \"out\" \
                     and give \"duration\"",
                    clip.id
                ),
            );
        }
        match clip.duration {
            None => self.push(
                format!("{path}.duration"),
                "MISSING_FIELD",
                format!("image clip {} needs a \"duration\" in seconds", clip.id),
            ),
            Some(d) if !above(d, 0.0) => self.push(
                format!("{path}.duration"),
                "OUT_OF_RANGE",
                format!("image clip {}: duration must be above 0, got {d}", clip.id),
            ),
            Some(_) => {}
        }
    }

    /// On a text clip, `transform.scale` multiplies the text size (`\fscx`/`\fscy`), so the
    /// product is held to the same limit as `size` alone (#145): past it libass draws nothing.
    /// A size that is out of range on its own is reported there, not here.
    fn scaled_text(&mut self, clip: &Clip, scale: f64, path: String) {
        let height = f64::from(self.project.settings.height);
        let max_size = height * MAX_SIZE_HEIGHTS;
        let size = match clip.style.as_ref().and_then(|s| s.size) {
            Some(size) if above(size, 0.0) && !above(size, max_size) => size,
            Some(_) => return,
            None => (height * crate::text::SIZE).round(),
        };
        let scaled = size * scale;
        if height > 0.0 && above(scaled, max_size) {
            self.push(
                path,
                "OUT_OF_RANGE",
                format!(
                    "size × scale must be at most {MAX_SIZE_HEIGHTS} times the output height \
                     ({} px), got {}",
                    short_number(max_size),
                    short_number(scaled)
                ),
            );
        }
    }

    fn text_clip(&mut self, clip: &'a Clip, path: &str) {
        if clip.asset.is_some() || clip.source_in.is_some() || clip.source_out.is_some() {
            self.push(
                path.to_owned(),
                "WRONG_FIELD",
                format!(
                    "clip {} is on a text track, so it has no \"asset\", \"in\" or \"out\"",
                    clip.id
                ),
            );
        }
        match clip.duration {
            None => self.push(
                format!("{path}.duration"),
                "MISSING_FIELD",
                format!("text clip {} needs a \"duration\" in seconds", clip.id),
            ),
            Some(d) if !above(d, 0.0) => self.push(
                format!("{path}.duration"),
                "OUT_OF_RANGE",
                format!("text clip {}: duration must be above 0, got {d}", clip.id),
            ),
            Some(_) => {}
        }
        if clip.text.as_deref().is_none_or(|t| t.trim().is_empty()) {
            self.push(
                format!("{path}.text"),
                "MISSING_FIELD",
                format!("text clip {} needs some text", clip.id),
            );
        }
        if let Some(style) = &clip.style {
            self.style(style, format!("{path}.style"), crate::text::SIZE);
        }
        if let Some(p) = &clip.position {
            self.range(p.x, 0.0, 1.0, format!("{path}.position.x"), "x");
            self.range(p.y, 0.0, 1.0, format!("{path}.position.y"), "y");
        }
        if let Some(a) = &clip.animation {
            for (value, name) in [(&a.enter, "in"), (&a.exit, "out")] {
                if let Some(value) = value
                    && !ANIMATIONS.contains(&value.as_str())
                {
                    self.push(
                        format!("{path}.animation.{name}"),
                        "UNKNOWN_VALUE",
                        format!(
                            "unknown animation {value:?}; use one of: {}",
                            ANIMATIONS.join(", ")
                        ),
                    );
                }
            }
        }
    }

    /// Clips on one track may overlap only by the later clip's `transition_in` duration, and only
    /// the clip right before it: the picture cross-fades two clips at a time (D19).
    fn overlaps(&mut self, path: &str, track: &Track) {
        let mut clips: Vec<(usize, &Clip, f64)> = track
            .clips()
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.end().map(|end| (i, c, end)))
            .filter(|(_, c, end)| *end > c.start)
            .collect();
        clips.sort_by(|a, b| a.1.start.total_cmp(&b.1.start));
        // The clip right before, and the one reaching furthest among those before that: a short
        // clip in between must not hide an overlap with a long one before it.
        let mut before: Option<(&Clip, f64)> = None;
        let mut earlier: Option<(&Clip, f64)> = None;
        for &(i, next, next_end) in &clips {
            let Some((prev, prev_end)) = before else {
                before = Some((next, next_end));
                if track.kind == TrackKind::Video && next.transition_in.is_some() {
                    self.push(
                        format!("{path}.clips[{i}].transition_in"),
                        "BAD_TRANSITION",
                        format!(
                            "clip {} is the first clip on track {}, so its transition_in has \
                             nothing to blend with; remove it or use fade_in",
                            next.id, track.id
                        ),
                    );
                }
                continue;
            };
            if let Some((old, old_end)) = earlier
                && old_end - next.start > EPSILON
            {
                self.push(
                    format!("{path}.clips[{i}].start"),
                    "CLIP_OVERLAP",
                    format!(
                        "clip {} overlaps clip {} by {} s on track {}; a clip may overlap only the \
                         clip right before it (clip {}), by its transition_in",
                        next.id,
                        old.id,
                        round_ms(old_end - next.start),
                        track.id,
                        prev.id
                    ),
                );
            }
            if earlier.is_none_or(|(_, old_end)| prev_end > old_end) {
                earlier = Some((prev, prev_end));
            }
            before = Some((next, next_end));
            if track.kind == TrackKind::Video
                && let Some(tr) = &next.transition_in
                && prev_end - next.start <= EPSILON
            {
                self.push(
                    format!("{path}.clips[{i}].transition_in"),
                    "BAD_TRANSITION",
                    format!(
                        "clip {} has a transition_in but does not overlap clip {}, so there is \
                         nothing to blend; start it {} s earlier, at {}",
                        next.id,
                        prev.id,
                        round_ms(next.start - prev_end + tr.duration),
                        round_ms(prev_end - tr.duration)
                    ),
                );
            }
            // A transition blends the end of one clip into the start of the next: neither can be
            // shorter than the blend, and the clip before must start first.
            if track.kind == TrackKind::Video
                && let Some(tr) = &next.transition_in
            {
                if next.start - prev.start <= EPSILON {
                    self.push(
                        format!("{path}.clips[{i}].start"),
                        "BAD_TRANSITION",
                        format!(
                            "clip {} starts with clip {}, so its transition_in has no clip before \
                             it to fade from; start it later or remove the transition",
                            next.id, prev.id
                        ),
                    );
                }
                for (clip, end) in [(next, next_end), (prev, prev_end)] {
                    let length = end - clip.start;
                    if tr.duration > length + EPSILON {
                        self.push(
                            format!("{path}.clips[{i}].transition_in.duration"),
                            "BAD_TRANSITION",
                            format!(
                                "the transition into clip {} lasts {} s, longer than clip {} \
                                 ({} s); make it at most {} s",
                                next.id,
                                tr.duration,
                                clip.id,
                                round_ms(length),
                                round_ms(length)
                            ),
                        );
                    }
                }
            }
            let allowed = next
                .transition_in
                .as_ref()
                .map_or(0.0, |t| t.duration.max(0.0));
            let overlap = prev_end - next.start;
            if overlap > allowed + EPSILON {
                let message = if allowed > 0.0 {
                    format!(
                        "clip {} overlaps clip {} by {} s on track {}; its transition_in allows {} s",
                        next.id,
                        prev.id,
                        round_ms(overlap),
                        track.id,
                        allowed
                    )
                } else {
                    format!(
                        "clip {} overlaps clip {} by {} s on track {}; clips on one track must not \
                         overlap (use transition_in for a fade)",
                        next.id,
                        prev.id,
                        round_ms(overlap),
                        track.id
                    )
                };
                self.push(format!("{path}.clips[{i}].start"), "CLIP_OVERLAP", message);
            }
        }
    }

    fn captions(&mut self, track_path: &str, captions: &'a [Caption]) {
        let mut prev: Option<&Caption> = None;
        for (c, cap) in captions.iter().enumerate() {
            let path = format!("{track_path}.captions[{c}]");
            self.id(&cap.id, format!("{path}.id"));
            self.non_negative(cap.start, format!("{path}.start"), "start");
            if cap.text.trim().is_empty() {
                self.push(
                    format!("{path}.text"),
                    "MISSING_FIELD",
                    format!("caption {} needs a non-empty \"text\"", cap.id),
                );
            }
            if !above(cap.end, cap.start) {
                self.push(
                    format!("{path}.end"),
                    "BAD_RANGE",
                    format!(
                        "caption {}: end ({}) must be greater than start ({})",
                        cap.id, cap.end, cap.start
                    ),
                );
            }
            if let Some(p) = prev {
                if cap.start + EPSILON < p.start {
                    self.push(
                        format!("{path}.start"),
                        "NOT_SORTED",
                        format!(
                            "caption {} starts before caption {}; captions must be sorted by start",
                            cap.id, p.id
                        ),
                    );
                } else if cap.start + EPSILON < p.end {
                    self.push(
                        format!("{path}.start"),
                        "CAPTION_OVERLAP",
                        format!(
                            "caption {} starts at {} before caption {} ends at {}",
                            cap.id, cap.start, p.id, p.end
                        ),
                    );
                }
            }
            let mut prev_word: Option<&Word> = None;
            for (w, word) in cap.words.as_deref().unwrap_or_default().iter().enumerate() {
                let wpath = format!("{path}.words[{w}]");
                if let Some(p) = prev_word {
                    if word.start + EPSILON < p.start {
                        self.push(
                            format!("{wpath}.start"),
                            "NOT_SORTED",
                            format!(
                                "word {:?} in caption {} starts before word {:?}; words must be \
                                 in spoken order",
                                word.text, cap.id, p.text
                            ),
                        );
                    } else if word.start + EPSILON < p.end {
                        self.push(
                            format!("{wpath}.start"),
                            "WORD_OVERLAP",
                            format!(
                                "word {:?} in caption {} starts at {} before word {:?} ends at {}",
                                word.text, cap.id, word.start, p.text, p.end
                            ),
                        );
                    }
                }
                prev_word = Some(word);
                if !at_least(word.end, word.start) {
                    self.push(
                        format!("{wpath}.end"),
                        "BAD_RANGE",
                        format!("word {:?}: end is before start", word.text),
                    );
                }
                if word.start + EPSILON < cap.start || word.end > cap.end + EPSILON {
                    self.push(
                        wpath,
                        "WORD_OUTSIDE",
                        format!(
                            "word {:?} ({}–{}) is outside caption {} ({}–{})",
                            word.text, word.start, word.end, cap.id, cap.start, cap.end
                        ),
                    );
                }
            }
            prev = Some(cap);
        }
    }

    /// `default_size` is the share of the output height the text gets when `size` is not set:
    /// [`crate::caption::SIZE`] for subtitle tracks, [`crate::text::SIZE`] for text clips.
    fn style(&mut self, style: &Style, path: String, default_size: f64) {
        if let Some(font) = &style.font {
            match self.project.asset(font) {
                None => self.push(
                    format!("{path}.font"),
                    "UNKNOWN_REF",
                    format!("font {font:?} is not in \"assets\""),
                ),
                Some(a) if a.kind != AssetKind::Font => self.push(
                    format!("{path}.font"),
                    "WRONG_KIND",
                    format!(
                        "style font {font:?} is a {} asset, not a font",
                        asset_kind_name(a.kind)
                    ),
                ),
                Some(_) => {}
            }
        }
        if let Some(family) = &style.family
            && family.trim().is_empty()
        {
            self.push(
                format!("{path}.family"),
                "OUT_OF_RANGE",
                "family must name a font, got an empty name".to_owned(),
            );
        }
        let height = f64::from(self.project.settings.height);
        let max_size = height * MAX_SIZE_HEIGHTS;
        if let Some(size) = style.size {
            if !above(size, 0.0) {
                self.push(
                    format!("{path}.size"),
                    "OUT_OF_RANGE",
                    format!("size must be above 0, got {}", short_number(size)),
                );
            } else if height > 0.0 && above(size, max_size) {
                self.push(
                    format!("{path}.size"),
                    "OUT_OF_RANGE",
                    format!(
                        "size must be at most {MAX_SIZE_HEIGHTS} times the output height \
                         ({} px), got {}",
                        short_number(max_size),
                        short_number(size)
                    ),
                );
            }
        }
        if let Some(outline) = style.outline {
            let size = style
                .size
                .unwrap_or_else(|| (height * default_size).round());
            if !at_least(outline, 0.0) {
                self.non_negative(outline, format!("{path}.outline"), "outline");
            } else if height > 0.0 && above(size, 0.0) && above(outline, size) {
                self.push(
                    format!("{path}.outline"),
                    "OUT_OF_RANGE",
                    format!(
                        "outline must be at most the text size ({} px), got {}",
                        short_number(size),
                        short_number(outline)
                    ),
                );
            }
        }
        if let Some(y) = style.y {
            self.range(y, 0.0, 1.0, format!("{path}.y"), "y");
        }
        for (color, name) in [(&style.color, "color"), (&style.highlight, "highlight")] {
            if let Some(color) = color {
                self.color(color, format!("{path}.{name}"));
            }
        }
        if let Some(b) = &style.caption_box {
            self.color(&b.color, format!("{path}.box.color"));
            if let Some(padding) = b.padding {
                self.non_negative(padding, format!("{path}.box.padding"), "padding");
            }
        }
        if style.max_chars == Some(0) {
            self.push(
                format!("{path}.max_chars"),
                "OUT_OF_RANGE",
                "max_chars must be at least 1, got 0".to_owned(),
            );
        }
    }

    fn color(&mut self, color: &str, path: String) {
        let hex = color.strip_prefix('#').unwrap_or("");
        let ok = (hex.len() == 6 || hex.len() == 8) && hex.bytes().all(|b| b.is_ascii_hexdigit());
        if !ok {
            self.push(
                path,
                "BAD_COLOR",
                format!("{color:?} is not a color; use #RRGGBB or #RRGGBBAA"),
            );
        }
    }

    fn range(&mut self, value: f64, min: f64, max: f64, path: String, name: &str) {
        if !(at_least(value, min) && at_least(max, value)) {
            self.push(
                path,
                "OUT_OF_RANGE",
                format!("{name} must be between {min} and {max}, got {value}"),
            );
        }
    }

    fn non_negative(&mut self, value: f64, path: String, name: &str) {
        if !at_least(value, 0.0) {
            self.push(
                path,
                "OUT_OF_RANGE",
                format!("{name} cannot be negative, got {value}"),
            );
        }
    }
}

fn round_ms(seconds: f64) -> f64 {
    (seconds * 1000.0).round() / 1000.0
}

/// `a video`, `an audio`: a kind name with its article.
pub(crate) fn with_article(name: &str) -> String {
    let article = if name.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    };
    format!("{article} {name}")
}

pub(crate) fn kind_name(kind: TrackKind) -> &'static str {
    match kind {
        TrackKind::Video => "video",
        TrackKind::Audio => "audio",
        TrackKind::Text => "text",
        TrackKind::Subtitle => "subtitle",
    }
}

pub(crate) fn asset_kind_name(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::Video => "video",
        AssetKind::Audio => "audio",
        AssetKind::Image => "image",
        AssetKind::Font => "font",
    }
}

/// Every ID used in the project (assets, tracks, clips, captions, markers).
pub fn all_ids(project: &Project) -> HashSet<&str> {
    let mut ids = HashSet::new();
    ids.extend(project.assets.iter().map(|a| a.id.as_str()));
    for track in &project.tracks {
        ids.insert(track.id.as_str());
        ids.extend(track.clips().iter().map(|c| c.id.as_str()));
        ids.extend(track.captions().iter().map(|c| c.id.as_str()));
    }
    ids.extend(project.markers().iter().map(|m| m.id.as_str()));
    ids
}

/// `value > limit`, false for NaN: every number check is written so that NaN fails it.
fn above(value: f64, limit: f64) -> bool {
    value > limit
}

/// `value >= limit`, false for NaN.
fn at_least(value: f64, limit: f64) -> bool {
    value >= limit
}

/// A number as a message shows it: plain when it is of a usable size, `1e300` when it is not,
/// so an absurd value never fills a line with hundreds of digits (#63).
fn short_number(x: f64) -> String {
    if x.is_finite() && x.abs() >= 1e9 {
        format!("{x:e}")
    } else {
        x.to_string()
    }
}

/// A BCP 47 language tag in its common form: a 2 or 3 letter language, then parts of 1 to 8
/// letters or digits after hyphens (`tr`, `en-US`, `zh-Hant-TW`).
fn is_language_tag(tag: &str) -> bool {
    let mut parts = tag.split('-');
    let language = parts.next().unwrap_or_default();
    (2..=3).contains(&language.len())
        && language.bytes().all(|b| b.is_ascii_alphabetic())
        && parts.all(|p| (1..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}
