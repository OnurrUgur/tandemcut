//! Edit operations (D7, D8). Every change to a project is one of these: a named operation with
//! JSON arguments. For each one this module can say what it depends on ([`pre`]), apply it, and
//! give back the operation that undoes it.
//!
//! Operations work on the project as a JSON value, so fields this version does not know survive
//! every edit. IDs, never array positions, address things, so an operation still means the same
//! after the other side inserted or removed something elsewhere.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Fields `set_track` may change.
pub const TRACK_FIELDS: &[&str] = &["name", "muted", "locked", "language", "style"];
/// Fields `trim_clip` may change.
pub const TRIM_FIELDS: &[&str] = &["start", "in", "out", "duration"];
/// Fields `set_clip` may change.
pub const CLIP_FIELDS: &[&str] = &[
    "volume",
    "opacity",
    "transform",
    "framing",
    "fade_in",
    "fade_out",
    "transition_in",
];
/// Fields `set_text` may change.
pub const TEXT_FIELDS: &[&str] = &[
    "text",
    "style",
    "position",
    "animation",
    "start",
    "duration",
];
/// Fields `set_caption` may change.
pub const CAPTION_FIELDS: &[&str] = &["start", "end", "text", "words"];
/// Fields `set_settings` may change.
pub const SETTINGS_FIELDS: &[&str] = &["width", "height", "fps", "sample_rate", "background"];

fn is_false(b: &bool) -> bool {
    !*b
}

/// Arguments of an operation that sets fields on one thing. A field set to `null` is removed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetArgs {
    pub id: String,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

/// Arguments of `set_settings`. A field set to `null` is removed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsArgs {
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

/// One edit. Serialized as `{"op": "trim_clip", "args": {...}}`, the form used in the log.
///
/// `index` arguments place a new item at a position in its list (default: the end, or for clips
/// and captions the position that keeps the list sorted by start). `prune` is set only by
/// inverses: it removes a list that the undone operation created, so undo restores the file byte
/// for byte.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "args", rename_all = "snake_case")]
pub enum Op {
    AddAsset {
        asset: Map<String, Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
    },
    /// Only if no clip or style uses the asset.
    RemoveAsset {
        id: String,
    },
    /// A new track; it may not bring clips or captions with it.
    AddTrack {
        track: Map<String, Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
    },
    /// Only if the track has no clips and no captions.
    RemoveTrack {
        id: String,
    },
    SetTrack(SetArgs),
    AddClip {
        track: String,
        clip: Map<String, Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
    },
    RemoveClip {
        id: String,
        #[serde(default, skip_serializing_if = "is_false")]
        prune: bool,
    },
    /// A new start, a new track, or both.
    MoveClip {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        track: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
        #[serde(default, skip_serializing_if = "is_false")]
        prune: bool,
    },
    TrimClip(SetArgs),
    /// Cuts a clip in two at a project time; the right half gets `new_id`.
    SplitClip {
        id: String,
        at: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_id: Option<String>,
    },
    SetClip(SetArgs),
    /// Like `add_clip`, for a text clip on a text track.
    AddText {
        track: String,
        clip: Map<String, Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
    },
    SetText(SetArgs),
    AddCaption {
        track: String,
        caption: Map<String, Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
    },
    SetCaption(SetArgs),
    RemoveCaption {
        id: String,
        #[serde(default, skip_serializing_if = "is_false")]
        prune: bool,
    },
    /// Replaces the captions of a subtitle track (used by transcribe). `null` removes the list.
    ///
    /// With `from` and `to`, only the captions that start in `[from, to)` are replaced and the
    /// new ones must start there too, so re-transcribing one clip leaves the rest of the track,
    /// and edits to it, alone (#15). `null` then removes only those captions, and the list once
    /// empty. Times are never negative, so `from` must be 0 or more.
    ///
    /// `clip` names the clip the captions were transcribed from: the change then also depends on
    /// that clip's `start`, `in` and `out`, so trimming or moving it while it was being
    /// transcribed is a conflict, not captions at the old times.
    ReplaceCaptions {
        track: String,
        captions: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clip: Option<String>,
    },
    SetSettings(SettingsArgs),
    AddMarker {
        marker: Map<String, Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
    },
    RemoveMarker {
        id: String,
        #[serde(default, skip_serializing_if = "is_false")]
        prune: bool,
    },
    /// Several operations as one; used for inverses that need more than one step.
    Batch {
        ops: Vec<Op>,
    },
    /// A JSON Patch (RFC 6902) on the whole file, outside `rev` and `head`. Only the inverse of a
    /// direct edit (`external_edit`) uses it, to undo and redo that edit; callers cannot send one.
    Patch {
        patch: Vec<Value>,
    },
}

impl Op {
    /// The operation name as written in the log, such as `trim_clip`.
    pub fn name(&self) -> String {
        match serde_json::to_value(self) {
            Ok(Value::Object(map)) => map
                .get("op")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            _ => String::new(),
        }
    }

    /// The operation's arguments as JSON.
    pub fn args(&self) -> Value {
        match serde_json::to_value(self) {
            Ok(Value::Object(mut map)) => map.remove("args").unwrap_or(Value::Null),
            _ => Value::Null,
        }
    }

    /// Builds an operation from the `op` and `args` fields of a log record.
    pub fn from_parts(op: &str, args: &Value) -> Result<Op, serde_json::Error> {
        serde_json::from_value(json!({ "op": op, "args": args }))
    }
}

/// Why an operation could not be applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpError {
    /// Stable code, such as `TRACK_LOCKED`.
    pub code: &'static str,
    pub message: String,
}

impl OpError {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> OpError {
        OpError {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for OpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for OpError {}

/// How strictly [`apply`] checks. Edits from people and agents use the default; rebuilding an
/// older state from the log applies inverses without the lock check.
#[derive(Debug, Clone, Copy)]
pub struct Checks {
    /// Refuse to change anything on a locked track (`TRACK_LOCKED`).
    pub locks: bool,
}

impl Default for Checks {
    fn default() -> Checks {
        Checks { locks: true }
    }
}

type R<T> = Result<T, OpError>;

/// Applies one operation to a project held as JSON and returns its inverse.
///
/// On error the project may be half changed; callers apply to a copy.
pub fn apply(root: &mut Value, op: &Op, checks: Checks) -> R<Op> {
    let doc = root
        .as_object_mut()
        .ok_or_else(|| OpError::new("BAD_PROJECT", "the project is not a JSON object"))?;
    match op {
        Op::AddAsset { asset, index } => {
            let id = new_id_of(asset, "asset")?;
            if find_asset(doc, &id).is_some() {
                return Err(exists("asset", &id));
            }
            insert(doc, "assets", *index, Value::Object(asset.clone()));
            Ok(Op::RemoveAsset { id })
        }
        Op::RemoveAsset { id } => {
            let i = find_asset(doc, id).ok_or_else(|| not_found("asset", id))?;
            if let Some(user) = asset_user(doc, id) {
                return Err(OpError::new(
                    "ASSET_IN_USE",
                    format!("asset {id} is still used by {user}"),
                ));
            }
            let asset = list(doc, "assets").remove(i);
            Ok(Op::AddAsset {
                asset: into_map(asset),
                index: Some(i),
            })
        }
        Op::AddTrack { track, index } => {
            let id = new_id_of(track, "track")?;
            if find_track(doc, &id).is_some() {
                return Err(exists("track", &id));
            }
            if non_empty(track.get("clips")) || non_empty(track.get("captions")) {
                return Err(OpError::new(
                    "BAD_ARGS",
                    "add_track takes an empty track; add clips and captions with their own operations",
                ));
            }
            insert(doc, "tracks", *index, Value::Object(track.clone()));
            Ok(Op::RemoveTrack { id })
        }
        Op::RemoveTrack { id } => {
            let t = find_track(doc, id).ok_or_else(|| not_found("track", id))?;
            check_lock(doc, t, checks)?;
            let track = &list(doc, "tracks")[t];
            if non_empty(track.get("clips")) || non_empty(track.get("captions")) {
                return Err(OpError::new(
                    "TRACK_NOT_EMPTY",
                    format!("track {id} still has clips or captions"),
                ));
            }
            let track = list(doc, "tracks").remove(t);
            Ok(Op::AddTrack {
                track: into_map(track),
                index: Some(t),
            })
        }
        Op::SetTrack(args) => {
            check_fields(&args.fields, TRACK_FIELDS, "set_track")?;
            let t = find_track(doc, &args.id).ok_or_else(|| not_found("track", &args.id))?;
            let kind = track_kind(doc, t);
            if kind != "subtitle"
                && let Some(field) = ["style", "language"]
                    .into_iter()
                    .find(|f| args.fields.get(*f).is_some_and(|v| !v.is_null()))
            {
                return Err(OpError::new(
                    "WRONG_TRACK",
                    format!(
                        "only subtitle tracks have a {field}; {} is {} track",
                        args.id,
                        crate::validate::with_article(&kind)
                    ),
                ));
            }
            // Unlocking (or locking) is the one change allowed on a locked track.
            let only_lock = args.fields.keys().all(|k| k == "locked");
            if !only_lock {
                check_lock(doc, t, checks)?;
            }
            let old = set_fields(object(&mut list(doc, "tracks")[t]), &args.fields);
            Ok(Op::SetTrack(SetArgs {
                id: args.id.clone(),
                fields: old,
            }))
        }
        Op::AddClip { track, clip, index } | Op::AddText { track, clip, index } => {
            let is_text_op = matches!(op, Op::AddText { .. });
            let id = new_id_of(clip, "clip")?;
            if find_clip(doc, &id).is_some() {
                return Err(exists("clip", &id));
            }
            let t = find_track(doc, track).ok_or_else(|| not_found("track", track))?;
            check_lock(doc, t, checks)?;
            let kind = track_kind(doc, t);
            if is_text_op && kind != "text" {
                return Err(OpError::new(
                    "WRONG_TRACK",
                    format!(
                        "add_text needs a text track; {track} is {} track",
                        crate::validate::with_article(&kind)
                    ),
                ));
            }
            let track_obj = object(&mut list(doc, "tracks")[t]);
            let was_absent = !track_obj.contains_key("clips");
            let at = index.unwrap_or_else(|| sorted_position(track_obj.get("clips"), clip));
            insert(track_obj, "clips", Some(at), Value::Object(clip.clone()));
            Ok(Op::RemoveClip {
                id,
                prune: was_absent,
            })
        }
        Op::RemoveClip { id, prune } => {
            let (t, i) = find_clip(doc, id).ok_or_else(|| not_found("clip", id))?;
            check_lock(doc, t, checks)?;
            let track_id = id_of(&list(doc, "tracks")[t]);
            let track_obj = object(&mut list(doc, "tracks")[t]);
            let clip = take(track_obj, "clips", i, *prune);
            Ok(Op::AddClip {
                track: track_id,
                clip: into_map(clip),
                index: Some(i),
            })
        }
        Op::MoveClip {
            id,
            start,
            track,
            index,
            prune,
        } => {
            if start.is_none() && track.is_none() {
                return Err(OpError::new(
                    "BAD_ARGS",
                    "move_clip needs start, track or both",
                ));
            }
            let (t, i) = find_clip(doc, id).ok_or_else(|| not_found("clip", id))?;
            check_lock(doc, t, checks)?;
            let old_track = id_of(&list(doc, "tracks")[t]);
            let old_start = list(doc, "tracks")[t]["clips"][i]["start"].clone();
            let target = match track {
                Some(name) if *name != old_track => {
                    let to = find_track(doc, name).ok_or_else(|| not_found("track", name))?;
                    check_lock(doc, to, checks)?;
                    Some(to)
                }
                _ => None,
            };
            let mut inverse_prune = false;
            match target {
                None => {
                    if let Some(s) = start {
                        list(doc, "tracks")[t]["clips"][i]["start"] = json!(s);
                    }
                }
                Some(to) => {
                    let mut clip = take(object(&mut list(doc, "tracks")[t]), "clips", i, *prune);
                    if let Some(s) = start {
                        clip["start"] = json!(s);
                    }
                    let to_obj = object(&mut list(doc, "tracks")[to]);
                    inverse_prune = !to_obj.contains_key("clips");
                    let at = index
                        .unwrap_or_else(|| sorted_position(to_obj.get("clips"), object(&mut clip)));
                    insert(to_obj, "clips", Some(at), clip);
                }
            }
            Ok(Op::MoveClip {
                id: id.clone(),
                start: start.and(old_start.as_f64()),
                track: target.map(|_| old_track),
                index: target.map(|_| i),
                prune: inverse_prune,
            })
        }
        Op::TrimClip(args) | Op::SetClip(args) | Op::SetText(args) => {
            let (allowed, name) = match op {
                Op::TrimClip(_) => (TRIM_FIELDS, "trim_clip"),
                Op::SetClip(_) => (CLIP_FIELDS, "set_clip"),
                _ => (TEXT_FIELDS, "set_text"),
            };
            check_fields(&args.fields, allowed, name)?;
            let (t, i) = find_clip(doc, &args.id).ok_or_else(|| not_found("clip", &args.id))?;
            check_lock(doc, t, checks)?;
            let clip = object(&mut list(doc, "tracks")[t]["clips"][i]);
            if matches!(op, Op::SetText(_)) && !clip.contains_key("text") {
                return Err(OpError::new(
                    "WRONG_TARGET",
                    format!(
                        "clip {} is not a text clip; use set_clip or trim_clip",
                        args.id
                    ),
                ));
            }
            let old = set_fields(clip, &args.fields);
            let inverse = SetArgs {
                id: args.id.clone(),
                fields: old,
            };
            Ok(match op {
                Op::TrimClip(_) => Op::TrimClip(inverse),
                Op::SetClip(_) => Op::SetClip(inverse),
                _ => Op::SetText(inverse),
            })
        }
        Op::SplitClip { id, at, new_id } => {
            let new_id = new_id
                .clone()
                .ok_or_else(|| OpError::new("BAD_ARGS", "split_clip needs new_id"))?;
            if find_clip(doc, &new_id).is_some() {
                return Err(exists("clip", &new_id));
            }
            let (t, i) = find_clip(doc, id).ok_or_else(|| not_found("clip", id))?;
            check_lock(doc, t, checks)?;
            let track_id = id_of(&list(doc, "tracks")[t]);
            let clips = list(object(&mut list(doc, "tracks")[t]), "clips");
            let original = clips[i].clone();
            let (left, right) = split(&original, *at, &new_id)?;
            clips[i] = left;
            clips.insert(i + 1, right);
            Ok(Op::Batch {
                ops: vec![
                    Op::RemoveClip {
                        id: new_id,
                        prune: false,
                    },
                    Op::RemoveClip {
                        id: id.clone(),
                        prune: false,
                    },
                    Op::AddClip {
                        track: track_id,
                        clip: into_map(original),
                        index: Some(i),
                    },
                ],
            })
        }
        Op::AddCaption {
            track,
            caption,
            index,
        } => {
            let id = new_id_of(caption, "caption")?;
            if find_caption(doc, &id).is_some() {
                return Err(exists("caption", &id));
            }
            let t = find_track(doc, track).ok_or_else(|| not_found("track", track))?;
            check_lock(doc, t, checks)?;
            let track_obj = object(&mut list(doc, "tracks")[t]);
            let was_absent = !track_obj.contains_key("captions");
            let at = index.unwrap_or_else(|| sorted_position(track_obj.get("captions"), caption));
            insert(
                track_obj,
                "captions",
                Some(at),
                Value::Object(caption.clone()),
            );
            Ok(Op::RemoveCaption {
                id,
                prune: was_absent,
            })
        }
        Op::SetCaption(args) => {
            check_fields(&args.fields, CAPTION_FIELDS, "set_caption")?;
            let (t, i) =
                find_caption(doc, &args.id).ok_or_else(|| not_found("caption", &args.id))?;
            check_lock(doc, t, checks)?;
            let caption = object(&mut list(doc, "tracks")[t]["captions"][i]);
            let old = set_fields(caption, &args.fields);
            Ok(Op::SetCaption(SetArgs {
                id: args.id.clone(),
                fields: old,
            }))
        }
        Op::RemoveCaption { id, prune } => {
            let (t, i) = find_caption(doc, id).ok_or_else(|| not_found("caption", id))?;
            check_lock(doc, t, checks)?;
            let track_id = id_of(&list(doc, "tracks")[t]);
            let caption = take(object(&mut list(doc, "tracks")[t]), "captions", i, *prune);
            Ok(Op::AddCaption {
                track: track_id,
                caption: into_map(caption),
                index: Some(i),
            })
        }
        Op::ReplaceCaptions {
            track,
            captions,
            from,
            to,
            clip,
        } => {
            if !(captions.is_array() || captions.is_null()) {
                return Err(OpError::new("BAD_ARGS", "captions must be a list or null"));
            }
            if let Some(clip) = clip
                && find_clip(doc, clip).is_none()
            {
                return Err(not_found("clip", clip));
            }
            let range = caption_range(*from, *to)?;
            if let Some(range) = range {
                for caption in captions.as_array().into_iter().flatten() {
                    let start = caption.get("start").and_then(Value::as_f64);
                    if !start.is_some_and(|s| range.holds(s)) {
                        return Err(OpError::new(
                            "BAD_ARGS",
                            format!(
                                "every caption must start in the range {}–{}; {} does not",
                                range.from,
                                range.to,
                                caption.get("id").and_then(Value::as_str).unwrap_or("one")
                            ),
                        ));
                    }
                }
            }
            let t = find_track(doc, track).ok_or_else(|| not_found("track", track))?;
            check_lock(doc, t, checks)?;
            let track_obj = object(&mut list(doc, "tracks")[t]);
            let Some(range) = range else {
                let old = if captions.is_null() {
                    track_obj.shift_remove("captions")
                } else {
                    track_obj.insert("captions".into(), captions.clone())
                };
                return Ok(Op::ReplaceCaptions {
                    track: track.clone(),
                    captions: old.unwrap_or(Value::Null),
                    from: None,
                    to: None,
                    clip: None,
                });
            };
            // The inverse restores an absent list with `null`, and a present one, even empty,
            // with the captions that were in the range, so undo is exact.
            let had_list = track_obj.contains_key("captions");
            let mut kept = Vec::new();
            let mut old = Vec::new();
            if let Some(Value::Array(items)) = track_obj.shift_remove("captions") {
                for caption in items {
                    match caption.get("start").and_then(Value::as_f64) {
                        Some(start) if range.holds(start) => old.push(caption),
                        _ => kept.push(caption),
                    }
                }
            }
            // Captions are sorted by start, so the new ones go where the old ones were.
            let at = kept
                .iter()
                .take_while(|c| c["start"].as_f64().is_some_and(|s| s < range.from))
                .count();
            let new = captions.as_array().cloned().unwrap_or_default();
            kept.splice(at..at, new);
            if !(kept.is_empty() && captions.is_null()) {
                track_obj.insert("captions".into(), Value::Array(kept));
            }
            Ok(Op::ReplaceCaptions {
                track: track.clone(),
                captions: if had_list {
                    Value::Array(old)
                } else {
                    Value::Null
                },
                from: *from,
                to: *to,
                clip: None,
            })
        }
        Op::SetSettings(args) => {
            check_fields(&args.fields, SETTINGS_FIELDS, "set_settings")?;
            let settings = doc
                .get_mut("settings")
                .and_then(Value::as_object_mut)
                .ok_or_else(|| OpError::new("BAD_PROJECT", "the project has no settings"))?;
            let old = set_fields(settings, &args.fields);
            Ok(Op::SetSettings(SettingsArgs { fields: old }))
        }
        Op::AddMarker { marker, index } => {
            let id = new_id_of(marker, "marker")?;
            if find_marker(doc, &id).is_some() {
                return Err(exists("marker", &id));
            }
            let was_absent = !doc.contains_key("markers");
            insert(doc, "markers", *index, Value::Object(marker.clone()));
            Ok(Op::RemoveMarker {
                id,
                prune: was_absent,
            })
        }
        Op::RemoveMarker { id, prune } => {
            let i = find_marker(doc, id).ok_or_else(|| not_found("marker", id))?;
            let marker = take(doc, "markers", i, *prune);
            Ok(Op::AddMarker {
                marker: into_map(marker),
                index: Some(i),
            })
        }
        Op::Batch { ops } => {
            let mut inverses = Vec::with_capacity(ops.len());
            for op in ops {
                inverses.push(apply(root, op, checks)?);
            }
            inverses.reverse();
            Ok(Op::Batch { ops: inverses })
        }
        Op::Patch { patch } => apply_patch(root, patch, checks),
    }
}

/// Applies a JSON Patch and returns the patch that takes it back. With `checks.locks`, refuses
/// to change a track that is locked before and after.
fn apply_patch(root: &mut Value, patch: &[Value], checks: Checks) -> R<Op> {
    let parsed: json_patch::Patch = serde_json::from_value(Value::Array(patch.to_vec()))
        .map_err(|e| OpError::new("BAD_ARGS", format!("not a JSON Patch: {e}")))?;
    let mut after = root.clone();
    json_patch::patch(&mut after, &parsed)
        .map_err(|e| OpError::new("BAD_ARGS", format!("the patch does not apply: {e}")))?;
    if checks.locks
        && let Some(change) = locked_track_change(root, &after)
    {
        return Err(OpError::new(
            "TRACK_LOCKED",
            format!(
                "track {} is locked; unlock it to change it ({})",
                change.track,
                change.fields.join(", ")
            ),
        ));
    }
    let inverse = json_patch::diff(&after, root);
    *root = after;
    let inverse =
        serde_json::to_value(inverse).map_err(|e| OpError::new("BAD_ARGS", e.to_string()))?;
    Ok(Op::Patch {
        patch: inverse.as_array().cloned().unwrap_or_default(),
    })
}

/// A change to a track that is locked before and after it: the track's ID and what changed.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LockedChange {
    pub track: String,
    /// What changed, as paths within the track like `clips.c_3.out` (at most five), or
    /// `removed` for the whole track.
    pub fields: Vec<String>,
}

/// The first track that is locked in `before` and changed in `after` while still locked there
/// (rule 5 of the project format). Locking or unlocking is not a change of a locked track, so a
/// track unlocked and changed in one step is not one, as with `set_track` then an edit in one
/// `apply`. Clips and captions live inside their track, so a clip moved onto or off a locked
/// track changes it.
pub(crate) fn locked_track_change(before: &Value, after: &Value) -> Option<LockedChange> {
    let tracks = |v: &Value| -> Vec<Value> {
        v.get("tracks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let locked = |t: &Value| t.get("locked") == Some(&Value::Bool(true));
    let new = tracks(after);
    for track in tracks(before).iter().filter(|t| locked(t)) {
        let id = track.get("id");
        let name = id.and_then(Value::as_str).unwrap_or("?").to_owned();
        match new.iter().find(|t| t.get("id") == id) {
            None => {
                return Some(LockedChange {
                    track: name,
                    fields: vec!["removed".to_owned()],
                });
            }
            Some(now) if locked(now) && now != track => {
                let mut fields: Vec<String> = Vec::new();
                for op in json_patch::diff(track, now).iter() {
                    let path = named_path(track, now, &op_path(op));
                    if !fields.contains(&path) {
                        fields.push(path);
                    }
                }
                let more = fields.len().saturating_sub(5);
                fields.truncate(5);
                if more > 0 {
                    fields.push(format!("{more} more"));
                }
                return Some(LockedChange {
                    track: name,
                    fields,
                });
            }
            Some(_) => {}
        }
    }
    None
}

/// The JSON Pointer a patch operation changes.
fn op_path(op: &json_patch::PatchOperation) -> String {
    serde_json::to_value(op)
        .ok()
        .and_then(|v| v.get("path").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default()
}

/// A JSON Pointer within a track as a dotted path, with an array index replaced by the `id` of
/// the thing at that place (`/clips/2/out` becomes `clips.c_3.out`).
fn named_path(before: &Value, after: &Value, pointer: &str) -> String {
    let mut parts = Vec::new();
    let (mut old, mut new) = (Some(before), Some(after));
    for raw in pointer.split('/').skip(1) {
        let part = raw.replace("~1", "/").replace("~0", "~");
        fn step<'a>(v: Option<&'a Value>, part: &str) -> Option<&'a Value> {
            match v? {
                Value::Array(items) => items.get(part.parse::<usize>().ok()?),
                Value::Object(map) => map.get(part),
                _ => None,
            }
        }
        let (o, n) = (step(old, &part), step(new, &part));
        let id = [o, n]
            .into_iter()
            .flatten()
            .find_map(|v| v.get("id").and_then(Value::as_str));
        let is_index = matches!(old.or(new), Some(Value::Array(_)));
        parts.push(match id {
            Some(id) if is_index => id.to_owned(),
            _ => part.clone(),
        });
        (old, new) = (o, n);
    }
    parts.join(".")
}

/// The IDs of the text clips the operations add or change, and of the clips they split: both
/// halves of a split title keep its style, and the new half is among the created IDs. An
/// `add_text` without an ID is left out: its ID is among the created ones.
pub fn text_clip_ids(ops: &[Op]) -> Vec<String> {
    let mut ids = Vec::new();
    for op in ops {
        match op {
            Op::AddText { clip, .. } => {
                if let Some(id) = clip.get("id").and_then(Value::as_str) {
                    ids.push(id.to_owned());
                }
            }
            Op::SetText(args) => ids.push(args.id.clone()),
            Op::SplitClip { id, .. } => ids.push(id.clone()),
            Op::Batch { ops } => ids.extend(text_clip_ids(ops)),
            _ => {}
        }
    }
    ids
}

/// The values an operation depends on, read from the project before it is applied, as
/// `path → value` (`null` when absent). Paths name things by ID: `clips.c12.out`,
/// `tracks.t1.locked`, `settings.fps`; a path without a field (`clips.c12`) means the whole thing,
/// and `clips.<id>.track` is the track a clip is on.
///
/// Kept minimal on purpose: two edits conflict only when one changed what the other depends on.
pub fn pre(root: &Value, op: &Op) -> Map<String, Value> {
    let mut out = Map::new();
    let mut put = |path: String| {
        let value = read_path(root, &path);
        out.entry(path).or_insert(value);
    };
    match op {
        Op::AddAsset { asset, .. } => put(format!("assets.{}", str_id(asset))),
        Op::RemoveAsset { id } => put(format!("assets.{id}")),
        Op::AddTrack { track, .. } => put(format!("tracks.{}", str_id(track))),
        Op::RemoveTrack { id } => put(format!("tracks.{id}")),
        Op::SetTrack(a) => a
            .fields
            .keys()
            .for_each(|k| put(format!("tracks.{}.{k}", a.id))),
        Op::AddClip { clip, .. } | Op::AddText { clip, .. } => {
            put(format!("clips.{}", str_id(clip)))
        }
        Op::RemoveClip { id, .. } | Op::SplitClip { id, .. } => {
            put(format!("clips.{id}"));
            if let Op::SplitClip {
                new_id: Some(n), ..
            } = op
            {
                put(format!("clips.{n}"));
            }
        }
        Op::MoveClip {
            id, start, track, ..
        } => {
            if start.is_some() {
                put(format!("clips.{id}.start"));
            }
            if track.is_some() {
                put(format!("clips.{id}.track"));
            }
        }
        Op::TrimClip(a) | Op::SetClip(a) | Op::SetText(a) => a
            .fields
            .keys()
            .for_each(|k| put(format!("clips.{}.{k}", a.id))),
        Op::AddCaption { caption, .. } => put(format!("captions.{}", str_id(caption))),
        Op::SetCaption(a) => a
            .fields
            .keys()
            .for_each(|k| put(format!("captions.{}.{k}", a.id))),
        Op::RemoveCaption { id, .. } => put(format!("captions.{id}")),
        Op::ReplaceCaptions {
            track,
            from,
            to,
            clip,
            ..
        } => {
            match (from, to) {
                (Some(from), Some(to)) => put(format!("tracks.{track}.captions@{from}..{to}")),
                _ => put(format!("tracks.{track}.captions")),
            }
            if let Some(clip) = clip {
                for field in ["start", "in", "out"] {
                    put(format!("clips.{clip}.{field}"));
                }
            }
        }
        Op::SetSettings(a) => a.fields.keys().for_each(|k| put(format!("settings.{k}"))),
        Op::AddMarker { marker, .. } => put(format!("markers.{}", str_id(marker))),
        Op::RemoveMarker { id, .. } => put(format!("markers.{id}")),
        // Every place the patch writes or reads, by JSON Pointer: undoing a direct edit expects
        // the values that edit left there. The patch names array elements by index, so it also
        // expects each element to be the one it was (see [`patch_guards`]).
        Op::Patch { patch } => {
            for step in patch {
                for key in ["path", "from"] {
                    if let Some(pointer) = step.get(key).and_then(Value::as_str) {
                        patch_guards(root, pointer).into_iter().for_each(&mut put);
                    }
                }
            }
        }
        Op::Batch { ops } => {
            // Each step depends on the state the earlier steps leave behind.
            let mut state = root.clone();
            for op in ops {
                for (path, value) in pre(&state, op) {
                    out.entry(path).or_insert(value);
                }
                if apply(&mut state, op, Checks { locks: false }).is_err() {
                    break;
                }
            }
        }
    }
    out
}

/// The `pre` paths that make a JSON Patch step at `pointer` safe to apply later.
///
/// A patch names array elements by index (`/tracks/0/clips/1/start`), and a later change can
/// shift or rewrite the element at that index. So every array element on the way is pinned:
/// by its `id` when it has one, and whole when it has none. The element the step lands in is
/// pinned whole when the step changes its `id`: then the patch turns one thing into another (a
/// removed clip comes back by rewriting the clip that took its place), and any later change to
/// that element would end up on the wrong thing (#57). A step that adds, removes or replaces the
/// element itself shifts everything after it, and the steps after it name places in the shifted
/// list (`remove /clips/2` twice removes two clips), so it pins every element from there to the
/// end of the list, and the place just past the end, so the list must still be as long.
/// Otherwise the step's own path is enough.
fn patch_guards(root: &Value, pointer: &str) -> Vec<String> {
    let segments: Vec<String> = pointer
        .split('/')
        .skip(1)
        .map(|s| s.replace("~1", "/").replace("~0", "~"))
        .collect();
    let escape = |s: &str| s.replace('~', "~0").replace('/', "~1");
    /// An array element on the pointer's way.
    struct Element<'a> {
        /// The pointer to the element.
        path: String,
        /// The element as it is now, if it exists.
        value: Option<&'a Value>,
        /// The pointer to the array that holds it, its index and the array's length.
        array: String,
        index: usize,
        len: usize,
        /// How many segments come before the ones after the element.
        depth: usize,
    }
    let mut elements: Vec<Element> = Vec::new();
    let mut prefix = String::new();
    let mut node = Some(root);
    for (i, segment) in segments.iter().enumerate() {
        let array = prefix.clone();
        let len = node.and_then(Value::as_array).map(Vec::len);
        let index = segment.parse::<usize>().ok();
        node = node.and_then(|n| match n {
            Value::Array(items) => index.and_then(|k| items.get(k)),
            Value::Object(map) => map.get(segment.as_str()),
            _ => None,
        });
        prefix.push('/');
        prefix.push_str(&escape(segment));
        if let (Some(len), Some(index)) = (len, index) {
            elements.push(Element {
                path: prefix.clone(),
                value: node,
                array,
                index,
                len,
                depth: i + 1,
            });
        }
    }
    let Some((inner, outer)) = elements.split_last() else {
        return vec![pointer.to_owned()];
    };
    let has_id = |v: Option<&Value>| v.is_some_and(|v| v.get("id").is_some());
    let mut out: Vec<String> = outer
        .iter()
        .map(|e| {
            if has_id(e.value) {
                format!("{}/id", e.path)
            } else {
                e.path.clone()
            }
        })
        .collect();
    let rest = &segments[inner.depth..];
    if rest.is_empty() {
        // The step adds, removes or replaces the element: pin the rest of the list and its end.
        let from = inner.index.min(inner.len);
        out.extend((from..=inner.len).map(|k| format!("{}/{k}", inner.array)));
    } else if rest[0] == "id" || !has_id(inner.value) {
        out.push(inner.path.clone());
    } else {
        out.push(format!("{}/id", inner.path));
        out.push(pointer.to_owned());
    }
    out
}

/// Reads a `pre` path; `null` when the thing or field does not exist.
pub fn read_path(root: &Value, path: &str) -> Value {
    // A JSON Pointer, from a patch.
    if path.starts_with('/') {
        return root.pointer(path).cloned().unwrap_or(Value::Null);
    }
    let mut parts = path.splitn(3, '.');
    let (kind, id, field) = (parts.next().unwrap_or(""), parts.next(), parts.next());
    let Some(doc) = root.as_object() else {
        return Value::Null;
    };
    let tracks = || {
        doc.get("tracks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    };
    let thing: Option<(&Value, Option<&Value>)> = match (kind, id) {
        ("settings", Some(f)) => {
            return doc
                .get("settings")
                .and_then(|s| s.get(f))
                .cloned()
                .unwrap_or(Value::Null);
        }
        ("assets", Some(id)) => by_id(doc.get("assets"), id).map(|v| (v, None)),
        ("markers", Some(id)) => by_id(doc.get("markers"), id).map(|v| (v, None)),
        ("tracks", Some(id)) => {
            // `tracks.t_subs.captions@2..5`: the captions that start in that range, in order.
            if let Some(range) = field.and_then(|f| f.strip_prefix("captions@")) {
                let Some(range) = CaptionRange::parse(range) else {
                    return Value::Null;
                };
                return match by_id(doc.get("tracks"), id) {
                    Some(track) => Value::Array(
                        track
                            .get("captions")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter(|c| c["start"].as_f64().is_some_and(|s| range.holds(s)))
                            .cloned()
                            .collect(),
                    ),
                    None => Value::Null,
                };
            }
            by_id(doc.get("tracks"), id).map(|v| (v, None))
        }
        ("clips", Some(id)) => {
            tracks().find_map(|t| by_id(t.get("clips"), id).map(|c| (c, Some(t))))
        }
        ("captions", Some(id)) => {
            tracks().find_map(|t| by_id(t.get("captions"), id).map(|c| (c, Some(t))))
        }
        _ => None,
    };
    match (thing, field) {
        (None, _) => Value::Null,
        (Some((value, _)), None) => value.clone(),
        (Some((_, Some(track))), Some("track")) => track.get("id").cloned().unwrap_or(Value::Null),
        (Some((value, _)), Some(field)) => value.get(field).cloned().unwrap_or(Value::Null),
    }
}

/// Whether two JSON values are the same, treating `1` and `1.0` as equal.
pub fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same_value(a, b))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| same_value(v, w)))
        }
        _ => a == b,
    }
}

/// The `pre` path that a JSON Pointer names in `root`, such as `clips.c_7.volume` for
/// `/tracks/0/clips/1/volume`, so a patch step can be compared with named operations (#58).
/// Deeper fields keep only their first level (`clips.c_7.text`). `None` when the pointer does
/// not name an element with an ID in `root`.
pub fn pointer_to_path(root: &Value, pointer: &str) -> Option<String> {
    let segments: Vec<String> = pointer
        .split('/')
        .skip(1)
        .map(|s| s.replace("~1", "/").replace("~0", "~"))
        .collect();
    let element_id = |list: Option<&Value>, index: &str| -> Option<String> {
        let item = list?.as_array()?.get(index.parse::<usize>().ok()?)?;
        item.get("id")?.as_str().map(str::to_owned)
    };
    let with_field = |base: String, field: Option<&String>| match field {
        Some(f) => format!("{base}.{f}"),
        None => base,
    };
    match segments.as_slice() {
        [settings, field, ..] if settings == "settings" => Some(format!("settings.{field}")),
        [kind, index, rest @ ..] if kind == "assets" || kind == "markers" => {
            let id = element_id(root.get(kind.as_str()), index)?;
            Some(with_field(format!("{kind}.{id}"), rest.first()))
        }
        [tracks, t, rest @ ..] if tracks == "tracks" => {
            let track = root
                .get("tracks")?
                .as_array()?
                .get(t.parse::<usize>().ok()?)?;
            let track_id = track.get("id")?.as_str()?;
            match rest {
                [list, index, field @ ..] if list == "clips" || list == "captions" => {
                    let id = element_id(track.get(list.as_str()), index)?;
                    Some(with_field(format!("{list}.{id}"), field.first()))
                }
                _ => Some(with_field(format!("tracks.{track_id}"), rest.first())),
            }
        }
        _ => None,
    }
}

/// Whether two `pre` paths overlap: the same path, or one is the whole thing the other is part of
/// (`tracks.t_subs.captions` holds `tracks.t_subs.captions@2..5`). Two caption ranges on the same
/// track overlap when they share a moment, so `[1.5, 3)` and `[3, 4)` do not.
pub fn paths_overlap(a: &str, b: &str) -> bool {
    if let (Some((a_list, a_range)), Some((b_list, b_range))) =
        (a.split_once('@'), b.split_once('@'))
        && a_list == b_list
        && let (Some(a), Some(b)) = (CaptionRange::parse(a_range), CaptionRange::parse(b_range))
    {
        return a.from < b.to && b.from < a.to;
    }
    let part = |rest: &str| rest.starts_with('.') || rest.starts_with('@');
    a == b || a.strip_prefix(b).is_some_and(part) || b.strip_prefix(a).is_some_and(part)
}

/// Visits every new thing an operation creates, as `(prefix, slot)` where `slot` is its ID field,
/// so missing IDs can be filled in (`a`, `t`, `c`, `s`, `m`).
pub fn new_id_slots(op: &mut Op, visit: &mut dyn FnMut(&'static str, &mut Option<String>)) {
    fn in_map(
        map: &mut Map<String, Value>,
        prefix: &'static str,
        visit: &mut dyn FnMut(&'static str, &mut Option<String>),
    ) {
        let mut slot = map.get("id").and_then(Value::as_str).map(str::to_owned);
        visit(prefix, &mut slot);
        if let Some(id) = slot {
            // Keep `id` first when it is new, as people write it.
            if !map.contains_key("id") {
                let rest = std::mem::take(map);
                map.insert("id".into(), Value::String(id));
                map.extend(rest);
            } else {
                map.insert("id".into(), Value::String(id));
            }
        }
    }
    match op {
        Op::AddAsset { asset, .. } => in_map(asset, "a", visit),
        Op::AddTrack { track, .. } => in_map(track, "t", visit),
        Op::AddClip { clip, .. } | Op::AddText { clip, .. } => in_map(clip, "c", visit),
        Op::AddCaption { caption, .. } => in_map(caption, "s", visit),
        Op::AddMarker { marker, .. } => in_map(marker, "m", visit),
        Op::SplitClip { new_id, .. } => visit("c", new_id),
        Op::ReplaceCaptions { captions, .. } => {
            for caption in captions.as_array_mut().into_iter().flatten() {
                if let Some(map) = caption.as_object_mut() {
                    in_map(map, "s", visit);
                }
            }
        }
        Op::Batch { ops } => ops.iter_mut().for_each(|op| new_id_slots(op, visit)),
        _ => {}
    }
}

// ---- helpers ---------------------------------------------------------------------------------

/// The part of a subtitle track a ranged `replace_captions` works on: captions whose start is in
/// `[from, to)`. By start alone, so each caption is in exactly one of two adjacent ranges.
#[derive(Clone, Copy)]
struct CaptionRange {
    from: f64,
    to: f64,
}

impl CaptionRange {
    fn holds(self, start: f64) -> bool {
        start >= self.from && start < self.to
    }

    /// `2..5`, as a `pre` path writes it.
    fn parse(text: &str) -> Option<CaptionRange> {
        let (from, to) = text.split_once("..")?;
        Some(CaptionRange {
            from: from.parse().ok()?,
            to: to.parse().ok()?,
        })
    }
}

fn caption_range(from: Option<f64>, to: Option<f64>) -> R<Option<CaptionRange>> {
    match (from, to) {
        (None, None) => Ok(None),
        (Some(from), Some(to)) if from >= 0.0 && to.is_finite() && from < to => {
            Ok(Some(CaptionRange { from, to }))
        }
        (Some(_), Some(_)) => Err(OpError::new(
            "BAD_ARGS",
            "from must be 0 or more and less than to, and both finite",
        )),
        _ => Err(OpError::new(
            "BAD_ARGS",
            "give both from and to, or neither",
        )),
    }
}

fn split(original: &Value, at: f64, new_id: &str) -> R<(Value, Value)> {
    let start = original["start"].as_f64().unwrap_or(0.0);
    let offset = at - start;
    let length = original["duration"]
        .as_f64()
        .or_else(|| Some(original["out"].as_f64()? - original["in"].as_f64().unwrap_or(0.0)));
    let inside = offset > 1e-6 && length.is_none_or(|l| offset < l - 1e-6);
    if !inside {
        return Err(OpError::new(
            "BAD_ARGS",
            format!("split time {at} is not inside the clip"),
        ));
    }
    let mut left = original.clone();
    let mut right = original.clone();
    let (l, r) = (object(&mut left), object(&mut right));
    r.insert("id".into(), json!(new_id));
    r.insert("start".into(), json!(at));
    if let Some(d) = l.get("duration").and_then(Value::as_f64) {
        l.insert("duration".into(), json!(offset));
        r.insert("duration".into(), json!(d - offset));
    } else {
        let cut = l.get("in").and_then(Value::as_f64).unwrap_or(0.0) + offset;
        l.insert("out".into(), json!(cut));
        r.insert("in".into(), json!(cut));
    }
    // A fade in belongs to the start of the clip, a fade out to its end.
    l.shift_remove("fade_out");
    r.shift_remove("fade_in");
    r.shift_remove("transition_in");
    Ok((left, right))
}

fn by_id<'a>(list: Option<&'a Value>, id: &str) -> Option<&'a Value> {
    list?
        .as_array()?
        .iter()
        .find(|v| v.get("id").and_then(Value::as_str) == Some(id))
}

fn position(list: Option<&Value>, id: &str) -> Option<usize> {
    list?
        .as_array()?
        .iter()
        .position(|v| v.get("id").and_then(Value::as_str) == Some(id))
}

fn find_asset(doc: &Map<String, Value>, id: &str) -> Option<usize> {
    position(doc.get("assets"), id)
}

fn find_track(doc: &Map<String, Value>, id: &str) -> Option<usize> {
    position(doc.get("tracks"), id)
}

fn find_marker(doc: &Map<String, Value>, id: &str) -> Option<usize> {
    position(doc.get("markers"), id)
}

fn find_in_tracks(doc: &Map<String, Value>, key: &str, id: &str) -> Option<(usize, usize)> {
    let tracks = doc.get("tracks")?.as_array()?;
    tracks
        .iter()
        .enumerate()
        .find_map(|(t, track)| position(track.get(key), id).map(|i| (t, i)))
}

fn find_clip(doc: &Map<String, Value>, id: &str) -> Option<(usize, usize)> {
    find_in_tracks(doc, "clips", id)
}

fn find_caption(doc: &Map<String, Value>, id: &str) -> Option<(usize, usize)> {
    find_in_tracks(doc, "captions", id)
}

fn asset_user(doc: &Map<String, Value>, asset: &str) -> Option<String> {
    let tracks = doc.get("tracks")?.as_array()?;
    for track in tracks {
        let style_font = track.pointer("/style/font").and_then(Value::as_str);
        if style_font == Some(asset) {
            return Some(format!("track {}", id_of(track)));
        }
        for clip in track
            .get("clips")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let uses = clip.get("asset").and_then(Value::as_str) == Some(asset)
                || clip.pointer("/style/font").and_then(Value::as_str) == Some(asset);
            if uses {
                return Some(format!("clip {}", id_of(clip)));
            }
        }
    }
    None
}

fn track_kind(doc: &Map<String, Value>, t: usize) -> String {
    doc["tracks"][t]["kind"].as_str().unwrap_or("?").to_owned()
}

fn check_lock(doc: &Map<String, Value>, t: usize, checks: Checks) -> R<()> {
    let track = &doc["tracks"][t];
    if checks.locks && track.get("locked").and_then(Value::as_bool) == Some(true) {
        return Err(OpError::new(
            "TRACK_LOCKED",
            format!("track {} is locked; unlock it first", id_of(track)),
        ));
    }
    Ok(())
}

fn check_fields(fields: &Map<String, Value>, allowed: &[&str], op: &str) -> R<()> {
    if fields.is_empty() {
        return Err(OpError::new(
            "BAD_ARGS",
            format!("{op} needs at least one field"),
        ));
    }
    for key in fields.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(OpError::new(
                "BAD_FIELD",
                format!(
                    "{op} cannot change `{key}`; it can change {}",
                    allowed.join(", ")
                ),
            ));
        }
    }
    Ok(())
}

/// Sets fields (`null` removes) and returns the old values (`null` where absent).
fn set_fields(target: &mut Map<String, Value>, fields: &Map<String, Value>) -> Map<String, Value> {
    let mut old = Map::new();
    for (key, value) in fields {
        let before = if value.is_null() {
            target.shift_remove(key)
        } else {
            target.insert(key.clone(), value.clone())
        };
        old.insert(key.clone(), before.unwrap_or(Value::Null));
    }
    old
}

fn list<'a>(doc: &'a mut Map<String, Value>, key: &str) -> &'a mut Vec<Value> {
    let entry = doc.entry(key.to_owned()).or_insert_with(|| json!([]));
    if !entry.is_array() {
        *entry = json!([]);
    }
    entry.as_array_mut().expect("just made an array")
}

fn insert(doc: &mut Map<String, Value>, key: &str, index: Option<usize>, item: Value) {
    let items = list(doc, key);
    let at = index.unwrap_or(items.len()).min(items.len());
    items.insert(at, item);
}

fn take(doc: &mut Map<String, Value>, key: &str, index: usize, prune: bool) -> Value {
    let items = list(doc, key);
    let item = items.remove(index);
    if prune && items.is_empty() {
        doc.shift_remove(key);
    }
    item
}

/// The position that keeps a list sorted by `start`, after items with the same start.
fn sorted_position(list: Option<&Value>, item: &Map<String, Value>) -> usize {
    let start = item.get("start").and_then(Value::as_f64).unwrap_or(0.0);
    let items = list
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    items
        .iter()
        .position(|v| v.get("start").and_then(Value::as_f64).unwrap_or(0.0) > start)
        .unwrap_or(items.len())
}

fn object(value: &mut Value) -> &mut Map<String, Value> {
    if !value.is_object() {
        *value = json!({});
    }
    value.as_object_mut().expect("just made an object")
}

fn into_map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn id_of(value: &Value) -> String {
    value
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn str_id(map: &Map<String, Value>) -> &str {
    map.get("id").and_then(Value::as_str).unwrap_or_default()
}

fn new_id_of(map: &Map<String, Value>, what: &str) -> R<String> {
    match map.get("id").and_then(Value::as_str) {
        Some(id) if !id.is_empty() => Ok(id.to_owned()),
        _ => Err(OpError::new(
            "BAD_ARGS",
            format!("the new {what} needs an id"),
        )),
    }
}

fn non_empty(list: Option<&Value>) -> bool {
    list.and_then(Value::as_array)
        .is_some_and(|l| !l.is_empty())
}

fn not_found(what: &str, id: &str) -> OpError {
    OpError::new("NOT_FOUND", format!("there is no {what} {id}"))
}

fn exists(what: &str, id: &str) -> OpError {
    OpError::new(
        "ID_EXISTS",
        format!(
            "{} with id {id} already exists",
            crate::validate::with_article(what)
        ),
    )
}
