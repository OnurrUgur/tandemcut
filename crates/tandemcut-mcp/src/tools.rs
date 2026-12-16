//! The tool list: names, descriptions written for agents (one example each) and input schemas.
//!
//! Schemas come from the serde types in `tandemcut-core` through `schemars`, so a field the model
//! gains shows up here without a second copy. Operation tools take the operation's own arguments
//! (the form `tandemcut apply` and the log use) plus `base`.

use std::sync::Arc;

use rmcp::model::{Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde_json::{Map, Value, json};
use tandemcut_core::ops::{
    CAPTION_FIELDS, CLIP_FIELDS, SETTINGS_FIELDS, TEXT_FIELDS, TRACK_FIELDS, TRIM_FIELDS,
};
use tandemcut_core::{Asset, Caption, Clip, Marker, Preset, Settings, Track};
use tandemcut_render::MOST_ON_A_SHEET;

use crate::{MAX_PICTURE_WIDTH, MIN_PICTURE_WIDTH};

/// The operation tools, by the operation names of `tandemcut-core`.
pub const OP_TOOLS: &[&str] = &[
    "add_asset",
    "remove_asset",
    "add_track",
    "remove_track",
    "set_track",
    "add_clip",
    "remove_clip",
    "move_clip",
    "trim_clip",
    "split_clip",
    "set_clip",
    "add_text",
    "set_text",
    "add_caption",
    "set_caption",
    "remove_caption",
    "replace_captions",
    "set_settings",
    "add_marker",
    "remove_marker",
];

const BASE: &str = "The rev you read before deciding this edit (from summary or get_project). \
Default: the rev this connection last read, moved forward by its own edits while nothing else \
changed.";

/// Collects a tool's input schema: its properties and the `$defs` its property schemas refer to.
struct Schema {
    properties: Map<String, Value>,
    required: Vec<&'static str>,
    defs: Map<String, Value>,
}

impl Schema {
    fn new() -> Schema {
        Schema {
            properties: Map::new(),
            required: Vec::new(),
            defs: Map::new(),
        }
    }

    fn prop(mut self, name: &'static str, schema: Value, required: bool) -> Schema {
        self.properties.insert(name.to_owned(), schema);
        if required {
            self.required.push(name);
        }
        self
    }

    fn id(self, what: &str) -> Schema {
        self.prop(
            "id",
            json!({"type": "string", "description": format!("The {what} ID.")}),
            true,
        )
    }

    /// `width` of `preview_frame` and `contact_sheet`.
    fn picture_width(self) -> Schema {
        self.prop(
            "width",
            json!({"type": "integer", "minimum": MIN_PICTURE_WIDTH, "maximum": MAX_PICTURE_WIDTH, "description": format!("Width of the picture in pixels; the height keeps the project's shape. Default {MAX_PICTURE_WIDTH}.")}),
            false,
        )
    }

    fn index(self) -> Schema {
        self.prop(
            "index",
            json!({"type": "integer", "minimum": 0, "description": "Position in its list. Default: the end, or for clips and captions the place that keeps them sorted by start."}),
            false,
        )
    }

    fn track(self, kind: &str) -> Schema {
        self.prop(
            "track",
            json!({"type": "string", "description": format!("The ID of the {kind} track.")}),
            true,
        )
    }

    /// The schema of `T` as an object to pass in, with `optional` fields no longer required and
    /// `dropped` fields left out.
    fn object<T: JsonSchema>(
        mut self,
        name: &'static str,
        optional: &[&str],
        dropped: &[&str],
    ) -> Schema {
        let mut schema = type_schema::<T>(&mut self.defs);
        if let Some(Value::Array(required)) = schema.get_mut("required") {
            required.retain(|r| !r.as_str().is_some_and(|r| optional.contains(&r)));
        }
        if let Some(Value::Object(props)) = schema.get_mut("properties") {
            for d in dropped {
                props.shift_remove(*d);
            }
        }
        self.prop(name, Value::Object(schema), true)
    }

    /// The fields of `T` a `set_*` operation may change, each as a top-level property.
    fn fields<T: JsonSchema>(mut self, fields: &[&'static str]) -> Schema {
        let schema = type_schema::<T>(&mut self.defs);
        let props = schema
            .get("properties")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for f in fields {
            let p = props.get(*f).cloned().unwrap_or_else(|| json!({}));
            self = self.prop(f, p, false);
        }
        self
    }

    fn base(self) -> Schema {
        self.prop(
            "base",
            json!({"type": "integer", "minimum": 0, "description": BASE}),
            false,
        )
    }

    fn build(self) -> Map<String, Value> {
        let mut root = Map::new();
        root.insert("type".into(), json!("object"));
        root.insert("properties".into(), Value::Object(self.properties));
        if !self.required.is_empty() {
            root.insert("required".into(), json!(self.required));
        }
        root.insert("additionalProperties".into(), json!(false));
        // Keep only the definitions the properties refer to, directly or through each other:
        // every tool's schema is in the agent's context, so unused ones only cost tokens.
        let mut used = Map::new();
        let mut pending = refs(&Value::Object(root.clone()));
        while let Some(name) = pending.pop() {
            if used.contains_key(&name) {
                continue;
            }
            if let Some(def) = self.defs.get(&name) {
                pending.extend(refs(def));
                used.insert(name, def.clone());
            }
        }
        if !used.is_empty() {
            let mut sorted: Vec<(String, Value)> = used.into_iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            root.insert("$defs".into(), Value::Object(sorted.into_iter().collect()));
        }
        strip_formats(&mut root);
        root
    }
}

/// The JSON Schema of `T`, with its `$defs` moved into `defs` (so the tool's root holds them).
fn type_schema<T: JsonSchema>(defs: &mut Map<String, Value>) -> Map<String, Value> {
    let value = serde_json::to_value(schemars::schema_for!(T)).expect("a schema always serializes");
    let Value::Object(mut schema) = value else {
        return Map::new();
    };
    if let Some(Value::Object(d)) = schema.remove("$defs") {
        defs.extend(d);
    }
    schema.remove("$schema");
    schema.remove("title");
    schema
}

/// The definition names a schema refers to with `"$ref": "#/$defs/<name>"`.
fn refs(schema: &Value) -> Vec<String> {
    let mut out = Vec::new();
    match schema {
        Value::Object(map) => {
            for (key, value) in map {
                match (key.as_str(), value) {
                    ("$ref", Value::String(r)) => {
                        if let Some(name) = r.strip_prefix("#/$defs/") {
                            out.push(name.to_owned());
                        }
                    }
                    _ => out.extend(refs(value)),
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|v| out.extend(refs(v))),
        _ => {}
    }
    out
}

/// Drops schemars' `format` hints (`double`, `uint32`, ...): JSON has one number type, and the
/// ranges that matter are in the descriptions and checked on apply.
fn strip_formats(schema: &mut Map<String, Value>) {
    schema.remove("format");
    for value in schema.values_mut() {
        match value {
            Value::Object(map) => strip_formats(map),
            Value::Array(items) => {
                for item in items {
                    if let Value::Object(map) = item {
                        strip_formats(map);
                    }
                }
            }
            _ => {}
        }
    }
}

fn tool(name: &'static str, description: &str, schema: Schema) -> Tool {
    Tool::new(name, description.to_owned(), Arc::new(schema.build()))
}

fn read_only(mut tool: Tool) -> Tool {
    tool.annotations = Some(ToolAnnotations::new().read_only(true));
    tool
}

/// The arguments of `render` and `render_start`.
fn render_schema() -> Schema {
    Schema::new()
        .prop(
            "output",
            json!({"type": "string", "description": "The MP4 file to write, inside the server's folder; replaced only when the render succeeds. Default: <name>.mp4 next to the project file."}),
            false,
        )
        .prop(
            "preset",
            json!({"type": "string", "enum": ["1080p", "720p"], "description": "Picture size: the shorter side, keeping the project's shape. Default: the project's own size."}),
            false,
        )
}

/// Every tool the server offers.
pub fn all() -> Vec<Tool> {
    let mut tools = ops();
    tools.extend([
        tool(
            "apply_batch",
            "Apply several operations as one change: all or nothing, and one undo step. Each \
             operation is {\"op\": <a tool name above>, \"args\": <that tool's arguments without \
             base>}. Example: {\"ops\": [{\"op\": \"trim_clip\", \"args\": {\"id\": \"c_3\", \
             \"out\": 9.4}}, {\"op\": \"remove_clip\", \"args\": {\"id\": \"c_4\"}}], \"base\": 12}",
            Schema::new()
                .prop(
                    "ops",
                    json!({
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "properties": {
                                "op": {"type": "string", "enum": OP_TOOLS},
                                "args": {"type": "object"}
                            },
                            "required": ["op", "args"]
                        }
                    }),
                    true,
                )
                .base(),
        ),
        tool(
            "new_project",
            "Create an empty project file <name>.tandem.json in the folder the server runs in, \
             and open it. Example: {\"name\": \"my-video\", \"preset\": \"vertical\", \"fps\": 30}",
            Schema::new()
                .prop(
                    "name",
                    json!({"type": "string", "description": "A plain name; the file is <name>.tandem.json."}),
                    true,
                )
                .prop(
                    "preset",
                    json!({"type": "string", "enum": Preset::NAMES, "description": "vertical 1080x1920 (default), horizontal 1920x1080, square 1080x1080."}),
                    false,
                )
                .prop(
                    "fps",
                    json!({"type": "number", "exclusiveMinimum": 0, "description": "Frames per second. Default 30."}),
                    false,
                ),
        ),
        tool(
            "open_project",
            "Open a project file; the other tools then work on it. Without this the server uses \
             the file it was started with, or the only *.tandem.json in its folder. Example: \
             {\"path\": \"my-video.tandem.json\"}",
            Schema::new().prop(
                "path",
                json!({"type": "string", "description": "Relative to the folder the server runs in, or absolute."}),
                true,
            ),
        ),
        read_only(tool(
            "summary",
            "What is in the project, in a few dozen lines: each track's clips with times and \
             files, captions, gaps and overlaps, markers and the last changes, with the current \
             `rev`. Read this before planning an edit. Times are m:ss.mmm; tool arguments take \
             seconds. Example: {}",
            Schema::new(),
        )),
        read_only(tool(
            "get_project",
            "The project as JSON: the whole file, or one track, clip, caption, asset or marker \
             by ID (smaller; use it for long projects). Includes the current `rev`. Example: \
             {\"id\": \"c_12\"}",
            Schema::new().prop(
                "id",
                json!({"type": "string", "description": "Return only this item. Default: the whole file."}),
                false,
            ),
        )),
        read_only(tool(
            "validate",
            "Check the project file and list its problems, if any, and as warnings the fields that do \
             nothing, such as a title's style.y. Example: {}",
            Schema::new(),
        )),
        tool(
            "add_media",
            "Add media files to the project: probes each file and lists it as an asset (video, \
             audio, image or font, found from the file), and with track also puts each on that \
             track as a clip covering the whole file, one after another; images get 5 seconds. \
             The reply gives each clip's place and length, or each asset's length without a track \
             (`added` holds the numbers). One change, one undo step. Files must be inside the folder the server runs in. \
             Example: {\"files\": [\"media/talk.mp4\"], \"track\": \"t_main\"}",
            Schema::new()
                .prop(
                    "files",
                    json!({"type": "array", "minItems": 1, "items": {"type": "string"}, "description": "Paths relative to the folder the server runs in, or absolute."}),
                    true,
                )
                .prop(
                    "track",
                    json!({"type": "string", "description": "Also put each file on this track (video or audio, matching the file)."}),
                    false,
                )
                .prop(
                    "at",
                    json!({"type": "number", "minimum": 0, "description": "Where the first clip begins, in seconds. Default: the end of the track."}),
                    false,
                )
                .prop(
                    "id",
                    json!({"type": "string", "description": "The asset ID, with one file. Default: from the file name, such as a_talk."}),
                    false,
                )
                .base(),
        ),
        tool(
            "style_captions",
            "Give a subtitle track one of the caption looks, sized for the project: clean (white \
             with a thin outline), bold-highlight (large capitals, the spoken word in yellow; \
             needs word times) or boxed (white on a dark box). Keeps the track's font, a font asset \
             or an installed family. One change of its own: apply_batch does not take it. After \
             a change of size, call it again to rescale. Example: {\"preset\": \
             \"bold-highlight\"}",
            Schema::new()
                .prop(
                    "preset",
                    json!({"type": "string", "enum": tandemcut_core::caption::PRESETS}),
                    true,
                )
                .prop(
                    "track",
                    json!({"type": "string", "description": "The subtitle track. Default: the only one."}),
                    false,
                )
                .base(),
        ),
        tool(
            "transcribe",
            "Make captions from the speech in a clip, or in every clip with sound on a track, with \
             whisper.cpp on this computer. Starts a job and returns its ID at once: follow it with \
             transcribe_status, which shows the step (the first run downloads the models, about \
             190 MB) and, when it ends, the result. Only the captions inside each clip's time \
             range are replaced, as one change (one undo step), checked against base like any \
             edit. One transcription runs per project at a time (TRANSCRIBE_BUSY otherwise): give \
             track to do several clips. The job goes on if this connection closes, and still \
             writes its captions. Example: {\"clip\": \"c_2\", \"language\": \"tr\"}",
            Schema::new()
                .prop(
                    "clip",
                    json!({"type": "string", "description": "The clip to transcribe. Give clip or track."}),
                    false,
                )
                .prop(
                    "track",
                    json!({"type": "string", "description": "Transcribe every clip with sound on this track. Give clip or track."}),
                    false,
                )
                .prop(
                    "language",
                    json!({"type": "string", "description": "The spoken language as a code (en, tr, ...). Default: auto, detected from the speech."}),
                    false,
                )
                .prop(
                    "model",
                    json!({"type": "string", "description": "The speech model: base, small or medium. Default: small."}),
                    false,
                )
                .prop(
                    "into",
                    json!({"type": "string", "description": "The subtitle track to write to. Default: the only subtitle track, or a new one."}),
                    false,
                )
                .base(),
        ),
        read_only(tool(
            "transcribe_status",
            "Where a transcribe job is: its step and percent while it runs; when done, what it \
             wrote and the new rev; when it failed, why, as a tool error (a CONFLICT lists the \
             other change, like an edit). Read the project again before your next edit. Example: \
             {\"job\": \"x19c2a0b1c2d00042\"}",
            Schema::new().prop(
                "job",
                json!({"type": "string", "description": "The job ID that transcribe returned. Default: the newest transcribe job of the project."}),
                false,
            ),
        )),
        tool(
            "render",
            "Render the project as it is on disk to an MP4. With a client that supports MCP \
             tasks, this is a task: it sends progress (percent, frames, fps, time left) and ends \
             with the output path, how long it took and the peak memory. Without tasks it \
             starts the job and returns its ID, as render_start does. One render runs per \
             project at a time (RENDER_BUSY otherwise). The render goes on if this connection \
             closes. Example: {\"output\": \"film.mp4\", \"preset\": \"1080p\"}",
            render_schema(),
        ),
        tool(
            "render_start",
            "Start a render of the project as it is on disk, in the background, and return \
             its job ID at once: follow it with render_status, stop it with render_cancel. \
             Edits made after it starts are not in it. One render runs per project at a time \
             (RENDER_BUSY otherwise). Example: {\"output\": \"film.mp4\"}",
            render_schema(),
        ),
        read_only(tool(
            "render_status",
            "Where a render job is: percent, frames, fps and time left while it runs; the \
             output, size and peak memory when done; why, as a tool error, when it failed or \
             was cancelled. Example: {\"job\": \"j19c2a0b1c2d00042\"}",
            Schema::new().prop(
                "job",
                json!({"type": "string", "description": "The job ID that render or render_start returned. Default: the newest render job of the project."}),
                false,
            ),
        )),
        tool(
            "render_cancel",
            "Stop a render job. Nothing is written to its output; a file already there stays \
             as it was. Example: {\"job\": \"j19c2a0b1c2d00042\"}",
            Schema::new().prop(
                "job",
                json!({"type": "string", "description": "The job ID that render or render_start returned."}),
                true,
            ),
        ),
        read_only(tool(
            "preview_frame",
            "Look at one frame of the edit as it renders, titles and captions included: returns a JPEG \
             image and a line with the frame's time. Use it to check what an edit did, without a \
             render. Example: {\"time\": 12.5}",
            Schema::new()
                .prop(
                    "time",
                    json!({"type": "number", "minimum": 0, "description": "Seconds from the start of the timeline; the frame this time falls on."}),
                    true,
                )
                .picture_width(),
        )),
        read_only(tool(
            "contact_sheet",
            "Look at the whole edit at once: n frames spread evenly across it, in a grid, each \
             labelled with its time; returns a JPEG image and the times. Example: {\"n\": 12}",
            Schema::new()
                .prop(
                    "n",
                    json!({"type": "integer", "minimum": 1, "maximum": MOST_ON_A_SHEET, "description": "How many frames."}),
                    true,
                )
                .picture_width(),
        )),
        read_only(tool(
            "history",
            "The logged changes, newest last, under the ID of the session that made them: who \
             changed what, and what was undone. Also gives this connection's session ID. Enough \
             of a read for undo and redo. Example: {\"by\": \"human\", \"last\": 10}",
            Schema::new()
                .prop(
                    "by",
                    json!({"type": "string", "description": "Only changes by agent, human, cli, human:app or agent:<name>."}),
                    false,
                )
                .prop(
                    "last",
                    json!({"type": "integer", "minimum": 1, "maximum": 100, "description": "How many changes. Default 20."}),
                    false,
                ),
        )),
        tool(
            "undo",
            "Take back a change by writing its inverse as a new change. Read the project or history first. \
             Default: your own newest change over this connection, as a whole (one tool call), \
             even if the person changed something after it. If a later change touched the same \
             things, nothing changes and you get CONFLICT. Give at most one of by, rev and \
             session. Take back the person's changes only when they ask you to. Example: {}",
            Schema::new()
                .prop(
                    "by",
                    json!({"type": "string", "description": "The newest change by agent, human, cli, human:app or agent:<name>."}),
                    false,
                )
                .prop(
                    "rev",
                    json!({"type": "integer", "minimum": 1, "description": "The change with this revision."}),
                    false,
                )
                .prop(
                    "session",
                    json!({"type": "string", "description": "Everything one session changed: a session ID from history, or \"this\" for this connection."}),
                    false,
                ),
        ),
        tool(
            "redo",
            "Take back the newest undo, as long as nothing but undo and redo happened since. \
             Read the project or history first. Example: {}",
            Schema::new(),
        ),
    ]);
    tools
}

fn ops() -> Vec<Tool> {
    vec![
        tool(
            "add_asset",
            "List a media file in the project so clips can use it. kind: video, audio, image or \
             font; the path is relative to the project file. Example: {\"asset\": {\"id\": \
             \"a_talk\", \"kind\": \"video\", \"path\": \"media/talk.mp4\"}}",
            Schema::new()
                .object::<Asset>("asset", &["id"], &[])
                .index()
                .base(),
        ),
        tool(
            "remove_asset",
            "Remove an asset that no clip or style uses. Example: {\"id\": \"a_talk\"}",
            Schema::new().id("asset").base(),
        ),
        tool(
            "add_track",
            "Add an empty track. kind: video, audio, text or subtitle. Tracks are drawn in list \
             order: the first video track is at the bottom. Example: {\"track\": {\"kind\": \
             \"video\", \"name\": \"B-roll\"}}",
            Schema::new()
                .object::<Track>("track", &["id"], &["clips", "captions"])
                .index()
                .base(),
        ),
        tool(
            "remove_track",
            "Remove a track that has no clips and no captions. Example: {\"id\": \"t_2\"}",
            Schema::new().id("track").base(),
        ),
        tool(
            "set_track",
            "Rename, mute or lock a track, or set a subtitle track's language and style; null \
             removes a field. A field is replaced whole: to change one style field, send the \
             whole style. A locked track refuses every other change. Example: {\"id\": \
             \"t_music\", \"muted\": true}",
            Schema::new()
                .id("track")
                .fields::<Track>(TRACK_FIELDS)
                .base(),
        ),
        tool(
            "add_clip",
            "Add a media clip. Video and audio: asset, start, in and out (seconds; in/out are \
             the used part of the source). Image: asset, start and duration. The ID is filled in \
             (c_<n>) when left out. Example: {\"track\": \"t_main\", \"clip\": {\"asset\": \
             \"a_talk\", \"start\": 0, \"in\": 12.5, \"out\": 64.2}}",
            Schema::new()
                .track("video or audio")
                .object::<Clip>("clip", &["id"], &["text", "animation", "position", "style"])
                .index()
                .base(),
        ),
        tool(
            "remove_clip",
            "Remove a clip; the clips after it do not move. Example: {\"id\": \"c_3\"}",
            Schema::new().id("clip").base(),
        ),
        tool(
            "move_clip",
            "Move a clip to another start, another track of the same kind, or both. Example: \
             {\"id\": \"c_3\", \"start\": 70, \"track\": \"t_broll\"}",
            Schema::new()
                .id("clip")
                .prop(
                    "start",
                    json!({"type": "number", "minimum": 0, "description": "New start on the timeline, in seconds."}),
                    false,
                )
                .prop(
                    "track",
                    json!({"type": "string", "description": "The track to move to."}),
                    false,
                )
                .index()
                .base(),
        ),
        tool(
            "trim_clip",
            "Change where a clip starts or which part of its source it uses (in, out), or the \
             length of a text or image clip (duration). Seconds. Example: {\"id\": \"c_12\", \
             \"out\": 9.4}",
            Schema::new().id("clip").fields::<Clip>(TRIM_FIELDS).base(),
        ),
        tool(
            "split_clip",
            "Cut a clip in two at a project time inside it; the right part gets new_id (filled \
             in when left out). Example: {\"id\": \"c_3\", \"at\": 42.15}",
            Schema::new()
                .id("clip")
                .prop(
                    "at",
                    json!({"type": "number", "description": "Project time of the cut, in seconds."}),
                    true,
                )
                .prop(
                    "new_id",
                    json!({"type": "string", "description": "ID of the right part."}),
                    false,
                )
                .base(),
        ),
        tool(
            "set_clip",
            "Change a clip's volume (0 to 2), opacity (0 to 1), fades (seconds), framing (fill \
             or fit), transform or transition; null removes a field. A transition_in needs the \
             clip to overlap the one before it by its duration, and set_clip doesn't move it: \
             send it with move_clip in one apply_batch. Example: {\"id\": \"c_5\", \
             \"volume\": 0.4, \"fade_out\": 0.5}",
            Schema::new().id("clip").fields::<Clip>(CLIP_FIELDS).base(),
        ),
        tool(
            "add_text",
            "Add a text clip (title, label) to a text track: text, start and duration, with \
             optional style, position and animation. Example: {\"track\": \"t_titles\", \
             \"clip\": {\"text\": \"Day one\", \"start\": 0, \"duration\": 2.5}}",
            Schema::new()
                .track("text")
                .object::<Clip>(
                    "clip",
                    &["id"],
                    &["asset", "in", "out", "framing", "volume", "transition_in"],
                )
                .index()
                .base(),
        ),
        tool(
            "set_text",
            "Change a text clip's text, style, position, animation, start or duration; null \
             removes a field. Example: {\"id\": \"c_9\", \"text\": \"Day two\"}",
            Schema::new().id("clip").fields::<Clip>(TEXT_FIELDS).base(),
        ),
        tool(
            "add_caption",
            "Add one caption to a subtitle track. Example: {\"track\": \"t_subs\", \"caption\": \
             {\"start\": 1.2, \"end\": 3.4, \"text\": \"Hello\"}}",
            Schema::new()
                .track("subtitle")
                .object::<Caption>("caption", &["id"], &[])
                .index()
                .base(),
        ),
        tool(
            "set_caption",
            "Change a caption's start, end, text or word times. Example: {\"id\": \"cap_4\", \
             \"text\": \"Hello there\"}",
            Schema::new()
                .id("caption")
                .fields::<Caption>(CAPTION_FIELDS)
                .base(),
        ),
        tool(
            "remove_caption",
            "Remove a caption. Example: {\"id\": \"cap_4\"}",
            Schema::new().id("caption").base(),
        ),
        tool(
            "replace_captions",
            "Replace every caption of a subtitle track at once; null removes them all. With \
             from and to, only the captions that start in that range are replaced, the new \
             ones must start there too, and null removes only those (re-transcribing one clip). Example: {\"track\": \
             \"t_subs\", \"captions\": [{\"start\": 0, \"end\": 2, \"text\": \"Hi\"}]}",
            {
                let mut s = Schema::new().track("subtitle");
                let caption = type_schema::<Caption>(&mut s.defs);
                let mut caption = caption;
                if let Some(Value::Array(required)) = caption.get_mut("required") {
                    required.retain(|r| r != "id");
                }
                s.prop(
                    "captions",
                    json!({"type": ["array", "null"], "items": Value::Object(caption)}),
                    true,
                )
                .prop(
                    "from",
                    json!({"type": "number", "minimum": 0, "description": "Start of the range, in \
                        seconds; captions that start here are replaced. Give it with to."}),
                    false,
                )
                .prop(
                    "to",
                    json!({"type": "number", "minimum": 0, "description": "End of the range, in \
                        seconds; captions that start here or later stay."}),
                    false,
                )
                .base()
            },
        ),
        tool(
            "set_settings",
            "Change the output size, frame rate, sample rate or background color. Give the size \
             as width and height, or by preset. When the size changes, video and image clips stay \
             on screen and a caption or title line wider than the frame wraps. A size in pixels \
             stays as set, so check a frame. Example: {\"preset\": \"square\"}",
            Schema::new()
                .fields::<Settings>(SETTINGS_FIELDS)
                .prop(
                    "preset",
                    json!({"type": "string", "enum": Preset::NAMES, "description": "The size by name, instead of width and height: vertical 1080x1920, horizontal 1920x1080, square 1080x1080."}),
                    false,
                )
                .base(),
        ),
        tool(
            "add_marker",
            "Add a marker on the timeline. Example: {\"marker\": {\"time\": 72.5, \"label\": \
             \"cut here\"}}",
            Schema::new()
                .object::<Marker>("marker", &["id"], &[])
                .index()
                .base(),
        ),
        tool(
            "remove_marker",
            "Remove a marker. Example: {\"id\": \"m_2\"}",
            Schema::new().id("marker").base(),
        ),
    ]
}
