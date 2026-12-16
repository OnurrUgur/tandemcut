//! The project file as Rust types. These match `docs/project-format.md` field for field.
//!
//! Two rules shape every type here:
//!
//! - **Nothing is lost.** Every object keeps the fields it does not know in `extra`, and writes them
//!   back after the known fields. Optional fields are `Option`s, so a field that was absent stays
//!   absent; defaults (`volume` 1, `muted` false…) are applied by the accessor methods, not stored.
//! - **Seconds are `f64`.** The model never converts to frames; the renderer snaps to frames.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Fields a tool does not understand. They are kept and written back unchanged, in their order.
pub type Extra = Map<String, Value>;

/// The format version this build writes.
pub const FORMAT_VERSION: &str = "0.1";

/// Where the JSON Schema for this format version is published. `tandemcut new` writes it as
/// `$schema`, so editors such as VS Code and Zed complete fields and flag wrong ones.
pub const SCHEMA_URL: &str =
    "https://raw.githubusercontent.com/OnurrUgur/tandemcut/main/schema/tandemcut-0.1.schema.json";

/// A TandemCut project: the contents of one `<name>.tandem.json` file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(title = "TandemCut project")]
pub struct Project {
    /// Link to the JSON Schema of this format, so editors can complete and check fields. Optional;
    /// kept like any other field.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// Format version, for example `"0.1"`. Minor versions only add optional fields.
    pub tandemcut: String,
    /// Revision counter. Increases by one with every logged operation.
    pub rev: u64,
    /// Content hash of the last logged state: the first 16 hex characters of the SHA-256 of the
    /// canonical file without `head`. Written by tools; a mismatch means the file was edited
    /// directly (decision D7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    pub settings: Settings,
    /// Every media file the project uses, listed once.
    pub assets: Vec<Asset>,
    /// Drawn in order: the first video track is at the bottom.
    pub tracks: Vec<Track>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markers: Option<Vec<Marker>>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Settings {
    /// Output width in pixels. Must be even.
    pub width: u32,
    /// Output height in pixels. Must be even.
    pub height: u32,
    /// Frames per second, for example `30` or `29.97`.
    pub fps: f64,
    /// Audio sample rate in Hz. Default 48000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    /// Background color as `#RRGGBB`. Default `#000000`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AssetKind {
    Video,
    Audio,
    Image,
    Font,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Asset {
    /// Unique ID, referenced by clips.
    pub id: String,
    pub kind: AssetKind,
    /// Relative to the project file. Absolute paths work but make the project non-portable.
    pub path: String,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TrackKind {
    /// Video and image clips.
    Video,
    /// Audio clips.
    Audio,
    /// Text clips: titles, lower thirds, labels.
    Text,
    /// Captions instead of clips, with one style for the whole track.
    Subtitle,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Track {
    pub id: String,
    pub kind: TrackKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Default `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted: Option<bool>,
    /// Default `false`. Tools must not change anything on a locked track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked: Option<bool>,
    /// Subtitle tracks only: the language of the captions, a BCP 47 tag such as `tr` or `en-US`.
    /// Capital letters follow it: in Turkish and Azerbaijani `i` becomes `İ`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Subtitle tracks only: the style of every caption.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<Style>,
    /// Video, audio and text tracks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clips: Option<Vec<Clip>>,
    /// Subtitle tracks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captions: Option<Vec<Caption>>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Track {
    pub fn is_muted(&self) -> bool {
        self.muted.unwrap_or(false)
    }

    pub fn is_locked(&self) -> bool {
        self.locked.unwrap_or(false)
    }

    pub fn clips(&self) -> &[Clip] {
        self.clips.as_deref().unwrap_or_default()
    }

    pub fn captions(&self) -> &[Caption] {
        self.captions.as_deref().unwrap_or_default()
    }
}

/// A clip on a video, audio or text track. Video and audio clips use `asset`, `start`, `in` and
/// `out`; image clips use `asset`, `start` and `duration`; text clips use `start`, `duration` and
/// `text`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Clip {
    /// Unique in the project.
    pub id: String,
    /// Media clips: the asset ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    /// Where the clip begins on the timeline, in seconds.
    pub start: f64,
    /// Text and image clips: length on the timeline, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// Video and audio clips: start of the used part of the source, in seconds.
    #[serde(rename = "in", default, skip_serializing_if = "Option::is_none")]
    pub source_in: Option<f64>,
    /// Video and audio clips: end of the used part of the source, in seconds.
    #[serde(rename = "out", default, skip_serializing_if = "Option::is_none")]
    pub source_out: Option<f64>,
    /// Text clips: the text shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<Style>,
    /// Text clips: center of the text, from 0 (left/top) to 1 (right/bottom).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<Point>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<Transform>,
    /// Video and image clips whose picture has another shape than the project: `fill` covers
    /// the frame and crops the edges (default for video), `fit` shows the whole picture with
    /// bars where the tracks below, or the background color, show through (default for images).
    /// A `transform` still applies on top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("enum" = ["fill", "fit", null]))]
    pub framing: Option<String>,
    /// 0 to 1, default 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f64>,
    /// 0 to 2, default 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    /// Seconds, default 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_in: Option<f64>,
    /// Seconds, default 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_out: Option<f64>,
    /// Video clips: blend with the previous clip on the same track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition_in: Option<Transition>,
    /// Text clips: how the text appears and disappears.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub animation: Option<Animation>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Clip {
    /// True for a text clip (it has no source asset).
    pub fn is_text(&self) -> bool {
        self.asset.is_none()
    }

    /// Length on the timeline: `out - in` for video and audio clips, `duration` for text and
    /// image clips.
    pub fn length(&self) -> Option<f64> {
        match (self.source_in, self.source_out, self.duration) {
            (Some(i), Some(o), _) => Some(o - i),
            (_, _, Some(d)) => Some(d),
            _ => None,
        }
    }

    /// Where the clip ends on the timeline.
    pub fn end(&self) -> Option<f64> {
        self.length().map(|l| self.start + l)
    }

    pub fn volume(&self) -> f64 {
        self.volume.unwrap_or(1.0)
    }

    pub fn opacity(&self) -> f64 {
        self.opacity.unwrap_or(1.0)
    }
}

/// Text and caption style. On a text clip, `y`, `box`, `uppercase`, `highlight` and `max_chars`
/// do nothing: `position` places the text and its lines break where the text has them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Style {
    /// ID of a font asset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    /// A font installed on the computer, by family name (`Helvetica`), used when `font` is not
    /// set. A family the computer does not have falls back to its default font.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub family: Option<String>,
    /// Font size in pixels at the project's output size; at most 4 times the output height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<f64>,
    /// `#RRGGBB` or `#RRGGBBAA`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Color of the current word, for word-by-word captions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight: Option<String>,
    /// Outline width in pixels; at most the font size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline: Option<f64>,
    /// Subtitle tracks: vertical position of the captions, from 0 (top) to 1 (bottom).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    /// Subtitle tracks: a box behind each caption.
    #[serde(rename = "box", default, skip_serializing_if = "Option::is_none")]
    pub caption_box: Option<CaptionBox>,
    /// Subtitle tracks: show captions in capital letters. Default `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uppercase: Option<bool>,
    /// Subtitle tracks: break a caption into lines of at most this many characters, between
    /// words. Default: one line per line of the caption's text, and a line wider than the frame
    /// breaks into lines of even length.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_chars: Option<u32>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// A box behind each caption.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaptionBox {
    /// `#RRGGBB` or `#RRGGBBAA`.
    pub color: String,
    /// Space between the text and the edge of the box, in pixels at the project's output size.
    /// Default 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub padding: Option<f64>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Point {
    pub x: f64,
    pub y: f64,
    #[serde(flatten)]
    pub extra: Extra,
}

/// Size and place of a clip. Default: full frame, centered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Transform {
    /// 1 is full size; above 0 and at most 20.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 20), extend("exclusiveMinimum" = 0))]
    pub scale: Option<f64>,
    /// Center of the clip, from 0 (left) to 1 (right).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    /// Center of the clip, from 0 (top) to 1 (bottom).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    /// Degrees, clockwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<f64>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// The clip starts `duration` seconds before the previous clip on the same track ends, and the
/// two are blended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Transition {
    /// `fade` in v1.
    #[serde(rename = "type")]
    pub kind: String,
    /// Seconds.
    pub duration: f64,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Animation {
    /// `none` or `fade` in v1.
    #[serde(rename = "in", default, skip_serializing_if = "Option::is_none")]
    pub enter: Option<String>,
    /// `none` or `fade` in v1.
    #[serde(rename = "out", default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Caption {
    pub id: String,
    pub start: f64,
    pub end: f64,
    pub text: String,
    /// Per-word times, used for highlight-the-current-word styles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<Word>>,
    /// The clip whose speech this caption was transcribed from, written by `tandemcut
    /// transcribe`. Transcribing another clip does not replace it without being told where to
    /// write (#15). The clip may have been removed since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Word {
    pub text: String,
    pub start: f64,
    pub end: f64,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Marker {
    pub id: String,
    /// Seconds on the timeline.
    pub time: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// Output size presets by name, for `tandemcut new` and `tandemcut settings --preset`, and the
/// `preset` of MCP's `new_project` and `set_settings`, alone or in `apply_batch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    /// 1080×1920, 9:16.
    Vertical,
    /// 1920×1080, 16:9.
    Horizontal,
    /// 1080×1080, 1:1.
    Square,
}

impl Preset {
    /// The presets' names, as `new_project`, `set_settings` and the CLI take them.
    pub const NAMES: [&'static str; 3] = ["vertical", "horizontal", "square"];

    /// The preset with this name, if there is one.
    pub fn from_name(name: &str) -> Option<Preset> {
        match name {
            "vertical" => Some(Preset::Vertical),
            "horizontal" => Some(Preset::Horizontal),
            "square" => Some(Preset::Square),
            _ => None,
        }
    }

    pub fn size(self) -> (u32, u32) {
        match self {
            Preset::Vertical => (1080, 1920),
            Preset::Horizontal => (1920, 1080),
            Preset::Square => (1080, 1080),
        }
    }
}

impl Project {
    /// An empty project at revision 0.
    pub fn new(preset: Preset, fps: f64) -> Project {
        let (width, height) = preset.size();
        let mut project = Project {
            schema: Some(SCHEMA_URL.to_owned()),
            tandemcut: FORMAT_VERSION.to_owned(),
            rev: 0,
            head: None,
            settings: Settings {
                width,
                height,
                fps,
                sample_rate: Some(48_000),
                background: Some("#000000".to_owned()),
                extra: Extra::new(),
            },
            assets: Vec::new(),
            tracks: Vec::new(),
            markers: None,
            extra: Extra::new(),
        };
        project.head = Some(crate::canonical::content_hash(&project));
        project
    }

    pub fn markers(&self) -> &[Marker] {
        self.markers.as_deref().unwrap_or_default()
    }

    pub fn asset(&self, id: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.id == id)
    }
}
