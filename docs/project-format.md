# TandemCut project format (draft v0.1)

> **Draft.** This will change before v0.1. Comments are very welcome: open an issue with the label `format`.

A TandemCut project is a single JSON file, usually named `<name>.tandem.json`, next to (or above) the media it uses. It is the **source of truth**: the timeline app, the CLI, the MCP server and the renderer all read and write this file, and nothing else.

## Design goals

1. **Readable by people and agents.** Plain JSON, seconds as numbers, short readable IDs, no binary blobs.
2. **One way to say each thing.** Fewer choices mean fewer agent mistakes and smaller diffs.
3. **Safe to edit from two sides.** A revision counter and stable IDs let the app and an agent edit the same file without overwriting each other.
4. **Forward compatible.** Tools keep fields they don't understand.

## Example

A 20-second talking-head clip with music, a title, and generated subtitles.

```json
{
  "$schema": "https://raw.githubusercontent.com/OnurrUgur/tandemcut/main/schema/tandemcut-0.1.schema.json",
  "tandemcut": "0.1",
  "rev": 17,
  "head": "329cf64ec1ba328b",
  "settings": {
    "width": 1080,
    "height": 1920,
    "fps": 30,
    "sample_rate": 48000,
    "background": "#000000"
  },
  "assets": [
    { "id": "a_talk", "kind": "video", "path": "media/talk.mov" },
    { "id": "a_broll", "kind": "video", "path": "media/desk.mp4" },
    { "id": "a_music", "kind": "audio", "path": "media/lofi.mp3" },
    { "id": "a_font", "kind": "font", "path": "fonts/Inter-Bold.ttf" }
  ],
  "tracks": [
    {
      "id": "t_main",
      "kind": "video",
      "name": "Main",
      "clips": [
        { "id": "c_1", "asset": "a_talk", "start": 0, "in": 3.2, "out": 11 },
        {
          "id": "c_2",
          "asset": "a_talk",
          "start": 7.5,
          "in": 14.5,
          "out": 26.7,
          "transition_in": { "type": "fade", "duration": 0.3 }
        }
      ]
    },
    {
      "id": "t_overlay",
      "kind": "video",
      "name": "B-roll",
      "clips": [
        {
          "id": "c_3",
          "asset": "a_broll",
          "start": 4,
          "in": 0,
          "out": 2.5,
          "transform": { "scale": 0.4, "x": 0.7, "y": 0.25 },
          "opacity": 1
        }
      ]
    },
    {
      "id": "t_text",
      "kind": "text",
      "name": "Titles",
      "clips": [
        {
          "id": "c_4",
          "start": 0.5,
          "duration": 2.5,
          "text": "3 tips for faster edits",
          "style": { "font": "a_font", "size": 72, "color": "#FFFFFF", "outline": 4 },
          "position": { "x": 0.5, "y": 0.15 },
          "animation": { "in": "fade", "out": "fade" }
        }
      ]
    },
    {
      "id": "t_subs",
      "kind": "subtitle",
      "name": "Subtitles",
      "style": {
        "font": "a_font",
        "size": 54,
        "color": "#FFFFFF",
        "highlight": "#FFD400",
        "y": 0.78
      },
      "captions": [
        {
          "id": "s_1",
          "start": 0.4,
          "end": 2.1,
          "text": "Here's how I cut videos",
          "words": [
            { "text": "Here's", "start": 0.4, "end": 0.7 },
            { "text": "how", "start": 0.7, "end": 0.9 },
            { "text": "I", "start": 0.9, "end": 1 },
            { "text": "cut", "start": 1, "end": 1.4 },
            { "text": "videos", "start": 1.4, "end": 2.1 }
          ]
        }
      ]
    },
    {
      "id": "t_music",
      "kind": "audio",
      "name": "Music",
      "clips": [
        {
          "id": "c_5",
          "asset": "a_music",
          "start": 0,
          "in": 0,
          "out": 19.7,
          "volume": 0.25,
          "fade_in": 1,
          "fade_out": 2
        }
      ]
    }
  ],
  "markers": [
    { "id": "m_1", "time": 7.5, "label": "second point" }
  ]
}
```

## Concepts

### Revision and head

- `rev`: a counter that goes up by one with every logged change.
- `head`: a content hash of the last logged state (the first 16 hex characters of the SHA-256 of the file in canonical form, without `head`). Tools write it; when the file no longer matches it, someone edited the JSON directly ([D7](decisions.md#d7-sync-between-the-app-and-the-agent)).

### Time

- All times are **seconds as numbers** (`7.8`). The renderer snaps them to the nearest frame of `settings.fps`, clips and captions alike: each shows from frame `round(start × fps)` up to, not including, `round(end × fps)`, so a cut and a caption at the same time land on the same frame.
- `start`: where a clip begins on the timeline.
- `in` / `out`: the part of the source asset that is used. The clip's length on the timeline is `out - in`.
- Text clips and captions have no source, so they use `start` + `duration` (text) or `start` + `end` (captions).
- An image has no source time either, so an image clip also uses `start` + `duration`, with no `in` or `out`.

Why seconds and not frames: agents and people both think in seconds, and the project stays valid if the frame rate changes.

### Assets

Every media file the project uses, listed once.

| Field | Required | Meaning |
|---|---|---|
| `id` | yes | Unique ID, referenced by clips. |
| `kind` | yes | `video`, `audio`, `image`, `font`. An `image` shows its file's first frame for the whole clip: an animated GIF given as `image` is still; give it as `video` to play it. |
| `path` | yes | Relative to the project file. Absolute paths are allowed but make projects non-portable. |

Probe data (duration, size, codecs) is not stored here; tools read it from the file and cache it outside the project.

### Tracks

Tracks are drawn in order: the first video track is at the bottom, later tracks are on top. Every video track shows at once: at each frame, the clip each track shows there is a layer, placed by its `framing` and `transform` and blended over the layers below by its `opacity` and, for an image, its own alpha (a PNG's transparent parts show what is below; video is opaque). The background color is below every layer and shows where none covers the frame, and the captions of subtitle tracks are drawn over all of them. A video clip with `fill`, no `transform` and opacity 1 covers the whole frame, so the tracks below it do not show (and are not decoded) while it does: damage in a source it covers is not reported while it is covered. Audio from all tracks is mixed.

| `kind` | Contains | Notes |
|---|---|---|
| `video` | video and image clips | Clips may carry audio; `volume: 0` mutes it. |
| `audio` | audio clips | |
| `text` | text clips | Titles, lower thirds, labels. |
| `subtitle` | `captions` instead of `clips` | One style for the whole track. |

Common track fields: `id`, `kind`, `name`, `muted` (default `false`), `locked` (default `false`; tools must not change a locked track).

Clips on the same track must not overlap, except during a transition (see below).

### Clips

| Field | On | Meaning |
|---|---|---|
| `id` | all | Unique in the project. |
| `asset` | video, audio | Asset ID. |
| `start`, `in`, `out` | video, audio | See Time. Not on image clips. |
| `start`, `duration` | text, image clips | See Time. |
| `volume` | video, audio | 0 to 2, default 1. |
| `fade_in`, `fade_out` | video, image, audio | Seconds, default 0. A fade weighs the sound on the equal-power curve and the picture's opacity on a straight line, from 0 at the clip's start and to 0 at its end, at each frame's time, lasting at most the clip; the tracks below, or the background color, show through a fading picture ([D19](decisions.md#d19-fades-and-cross-fades-in-the-picture)). |
| `transform` | video, image, text | `{ "scale", "x", "y", "rotation" }`, applied after `framing`: `scale` sizes the framed picture about its center (default 1, above 0 and at most 20), `rotation` turns it clockwise, in degrees (default 0), and `x` and `y` put its center, from 0 (left/top) to 1 (right/bottom) of the frame (default 0.5). Outside the picture the layer is transparent. Default: full frame, centered. |
| `framing` | video, image | When the picture has another shape than the project: `fill` covers the frame and crops the edges (default for video), `fit` shows the whole picture, with bars where the tracks below, or the background color, show through (default for images). `transform` still applies on top, so changing the project's size keeps video and image clips on screen. A caption or title line wider than the frame wraps (see `max_chars` and Text clips), but a size in pixels stays as set: check a frame after the change. |
| `opacity` | video, image, text | 0 to 1, default 1. An image's own alpha applies too. |
| `transition_in` | video | `{ "type", "duration" }`, type `fade` in v1. The clip starts `duration` seconds before the previous clip on the same track ends, and the two cross-fade over what they share: the previous clip fades out and this one in, sound and picture, so the tracks below do not show through. `duration` is more than 0 and no longer than either clip, the previous clip starts first, and a clip overlaps no clip but the one right before it. `tandemcut clip set <id> --transition fade:<seconds>` sets it and moves the clip to overlap the previous one by that much; `--transition none` removes it and moves the clip to start where the previous one ends. The `set_clip` operation does not move the clip: send it with `move_clip` in one batch. |
| `text`, `style`, `position`, `animation` | text | See Text clips below. `animation.in` / `animation.out`: `none` or `fade` in v1. |

### Text clips

A text clip is drawn as one line of an ASS script, as captions are (D4), over every video track; text and subtitle tracks are drawn in the order of the track list, so a later one covers an earlier one.

- `text`: lines break where it has a line break (`\n` in JSON), and libass also wraps a line that would be wider than the frame, at a space. A title made for a wide project so stays on screen after a change to a narrow one (#29). It wraps at the width of the frame, not around its `position`, so a title placed off center (say `x` 0.8) can still reach the edge, and a single word wider than the frame is still cut: break lines yourself where you want them, and check a frame. `{` and `}` show as `(` and `)`, and `\` as `⧵`, so no text can change how the clip is drawn.
- `style`: `font` (a font asset) or `family` (a font installed on the computer, by name; one it does not have falls back to its default font), default Arial; `size` in pixels at the output size, default 1/20 of the output height, at most 4 times the output height; `color`, default white; `outline`, the width of a black edge in pixels, default none, at most the size (the default size when `size` is not set). `y`, `box`, `uppercase`, `highlight` and `max_chars` are for subtitle tracks and do nothing here: an edit that writes them answers with a warning (`UNUSED_FIELD`), and `validate` lists them as warnings, not problems (#150).
- `position`: the center of the text, from 0 (left/top) to 1 (right/bottom). Without it, `transform.x` and `transform.y` place the text, and the default is the middle of the frame. `transform.scale` scales it, and the size times the scale may be at most 4 times the output height, as `size` alone (past that nothing is drawn); `transform.rotation` turns it clockwise.
- `animation`: `fade` takes 0.3 seconds, at most half the clip. `opacity` applies to the text and its outline.

### Captions

`start`, `end`, `text`, optional `words` with per-word times (used for highlight-the-current-word styles), and `clip`, the clip it was transcribed from, when `tandemcut transcribe` made it. Generated by `tandemcut transcribe` or imported from `.srt` / `.ass`. Transcribing a clip keeps the words whose middle falls in the part of the source it uses, at `start + (t − in)` on the timeline, and groups them into captions, broken after a sentence and before a silence longer than 300 ms. A caption is usually at most two lines of 32 characters (42 when the output is wider than tall, or the track's `max_chars`; measured in capitals when the track shows them) and 1 to 3.5 seconds long; words that start together stay in one caption, a word longer than a line gets a line of its own, a caption is shorter than a second when the next one starts sooner or the clip ends, and one word spoken for longer than 3.5 seconds makes a longer one. One `replace_captions` with the clip's time range writes them (#15). Where clips on the same track overlap (a transition), the earlier clip owns the overlap: the range starts where that clip ends, so its captions there are kept. A kept caption that starts before the range and runs into it owns the time it covers too: the range starts where that caption ends. Words whose middle falls before the range start are dropped, and a clip that kept captions cover to its end gets no operation. A straight `"` closes when one is open and opens otherwise; an opening mark with no word after it is dropped.

A subtitle track's `style` sets how all its captions look (#31). Every field is optional:

| Field | Meaning | Default |
|---|---|---|
| `font` | ID of a font asset | the renderer's default font |
| `size` | text size in pixels at the output size, at most 4 times the output height | output height ÷ 30 (64 at 1920) |
| `color` | text color, `#RRGGBB` or `#RRGGBBAA` | `#FFFFFF` |
| `highlight` | color of the word being spoken; needs per-word times | none |
| `outline` | outline width in pixels, at most the size (the default size when `size` is not set) | 0 |
| `y` | center of the caption, from 0 (top) to 1 (bottom) | 0.8 |
| `box` | a box behind the caption: `color`, and `padding` in pixels (default 0) | none |
| `uppercase` | show captions in capital letters | `false` |
| `max_chars` | break lines between words at this many characters (at least 1); a line break in the text is kept, and nothing else wraps | lines as in the text, and a line wider than the frame wraps into lines of even length, so captions fit again after a change of shape; `transcribe` writes lines of 32 characters when the output is not wider than it is tall, 42 when it is |

A subtitle track may also name its `language`, a BCP 47 tag such as `tr` or `en-US`. Capital letters follow it: with `tr` or `az`, `istanbul` becomes `İSTANBUL`; without it, capitals follow the default rules (`ISTANBUL`). Only subtitle tracks take a `style` or a `language`: `set_track` refuses them on other tracks and `validate` reports them.

`tandemcut subs style --preset clean|bold-highlight|boxed` sets a whole style, sized to the output height and keeping the track's font, the font asset and the installed `family` both (#157). The weight comes from the font asset: `bold-highlight` looks bold with a bold font file, and TandemCut does not thicken a regular one. `set_track` replaces the whole `style`, as it does every object field: to change one field, send the style with all its fields. `tandemcut subs export <file>.ass` writes the track with its style as an ASS file: one event each time the spoken word changes, the spoken word in the highlight color (with its transparency), times rounded to hundredths of a second. ASS names fonts by family, which the project does not store, so the font asset's file name stands in for it, with any comma replaced by a space. ASS reads `{`, `}` and `\` in text as commands, so the export writes them as `(`, `)` and `⧵`.

## File layout

Tools always write the file the same way, so the same project gives the same bytes and git diffs stay small ([D16](decisions.md#d16-canonical-file-layout)):

- Known fields in the order shown above, then fields the tool does not know, in their original order.
- Two-space indent and a newline at the end of the file.
- An object or list that holds only plain values is written on one line when that line fits in 100 characters, counting the indent, the key and a trailing comma; everything else gets one field per line. Characters, not bytes, so Turkish or other non-English text is not broken earlier.
- Numbers in their shortest form: `11`, not `11.0`. When reading, a whole number written as `11.0` is accepted wherever a whole number is needed (`rev`, `width`…), because agents often write it that way.

You can write the file any way you like; the next tool that saves it puts it back in this layout.

## Completion in your editor

`tandemcut new` puts a `$schema` link at the top of the file, pointing at [schema/tandemcut-0.1.schema.json](../schema/tandemcut-0.1.schema.json) on GitHub. VS Code and Zed read it on their own: open the project and you get field completion, a short description on hover, and a warning on a wrong value: `"fps": "thirty"`, a track `kind` of `"vidoe"`, or a missing required field such as a misspelled `settings`. Other unknown fields are allowed, because tools keep them (rule 4 below). `tandemcut validate` does the checks the schema can't, such as overlapping clips.

To add it to an older project, put this line first:

```text
"$schema": "https://raw.githubusercontent.com/OnurrUgur/tandemcut/main/schema/tandemcut-0.1.schema.json",
```

Offline, or to pin a version, point it at a local copy (`tandemcut schema > tandemcut.schema.json`, then `"$schema": "./tandemcut.schema.json"`). The link is optional and kept like any other field.

## Editing rules for humans and agents

These rules make it safe for the app and an agent to work on the same file.

1. **Go through the tools when possible.** `tandemcut` CLI commands and MCP tools validate every change and log it. Agents may edit the JSON directly, but should run `tandemcut validate` afterwards. A direct edit is detected by its content hash. The next command that opens the project (any edit, `undo` or `redo`; `tandemcut log` only reads) compares the file with `.film.tandem.last`, a copy of the last logged state written with every change, and logs the difference as one `external_edit` change by `external`, in no session, with the edit as a JSON Patch and its inverse. Then it is an ordinary change: `tandemcut undo` takes it back (undoing a session never does), and a stale change to something the edit touched is a conflict, so it can never overwrite a hand edit. The patch names list items by their place, so undoing it expects each item it touches to still be the same item (the same `id`), and an item the edit removed, added or turned into another, and every item after it in the same list, to be unchanged since, with the list as long as the edit left it; otherwise the undo is a conflict. If the edit leaves the project invalid, a field with the wrong type (`"start": "1:02"`) or broken JSON included, nothing is logged or written and the command fails with the problems (exit code 2, `EDITED_INVALID`) until the file is fixed. A file written before the line width rule changed (#53) is not taken for a hand edit; its next change writes the current layout. An edit that only changed formatting or `rev` logs nothing; the file is written back in its layout. A file saved from an older revision (an editor buffer opened before a later change) is told apart by its `head`, or, without one, by a `rev` below the log's: only what the person changed since that state is taken as the hand edit and applied on top of the newest state, so later changes stay (#58). A stale buffer saved with no change of its own (only reformatted, say) keeps the newest state and logs nothing; putting an older state back is what `undo` is for. A place both sides changed to the same value is no conflict, so saving the same buffer twice works. If the person changed something that was also changed since, or the state the file was opened at cannot be found, nothing is logged or written and the command fails with a conflict (exit code 3, `op` `external_edit`) naming what clashed; the person reloads the file and makes the edit again. A crash while logging a hand edit leaves it logged once: the next command finishes it. A change that stopped after its log write and before the file was written, followed by a save from an older buffer, is finished on `.film.tandem.last` first, so the buffer is merged on top of every logged change (#70); a logged hand edit is applied again from its patch, and changes that no longer apply are logged as `aborted`, so the copy never claims a change it lacks. If the buffer then conflicts, the file and the log stay as they are, but `.film.tandem.last` is already the newest logged state, so the person can reload from it. If `.film.tandem.last` is missing, the edit is logged without a patch: it cannot be undone, and anything made against an older revision is a conflict. That holds even when the old buffer was saved with a raised `rev`: the last log line of every change carries the `head` the file got, so a file whose `head` names an older logged state is a conflict that says which revision the file was opened at (#72). Take the edit back and set `rev` back to that revision: the next command brings the file up to date, and the edit is then made again.
2. **Every change is an operation in the log.** Next to `film.tandem.json` lives `film.tandem.log.jsonl`: one line per change, with who made it, what it expects to find (`pre`) and how to undo it (`inv`); the last line of each change also holds the `head` the file got. A writer takes the lock file `.film.tandem.lock` (queueing at `.film.tandem.turn` first, so writers take turns), checks `pre` against the file on disk, appends the log lines, then writes the JSON; `rev` goes up by one per operation. If a writer dies between the two writes, the next one to open the file applies the logged change again if its `pre` still holds and the result is valid, and otherwise logs it as `aborted`. If the JSON was edited by hand in the meantime, the logged change is `aborted` and the hand edit logged; the one exception is a file saved from an older buffer, where the change is finished on `.film.tandem.last` first and the buffer merged on top (rule 1). If `pre` no longer holds because the other side changed the same thing, the change is **rejected as a conflict**, never silently re-applied. The CLI and MCP server do this for you. Details: [decisions.md, D7](decisions.md#d7-sync-between-the-app-and-the-agent).
3. **IDs are stable and never reused.** Refer to clips by ID, never by position. A deleted ID is not given to a new clip.
4. **Keep unknown fields.** If a tool doesn't understand a field, it writes it back unchanged.
5. **Respect `locked`.** Nothing changes a locked track or its clips and captions; the only change it accepts is `locked` itself. This is how a person says "agent, don't touch my intro". It holds for a direct edit of the file too: one that changes a track locked before and after it is refused by the next command (exit 4, naming the track and what changed), nothing is logged, and the file keeps the edit until it is taken out. A track unlocked in the same edit may change, as with `set_track` and an edit in one `apply` (#104). A save from an older buffer is merged first (rule 1), so only the person's own edit is checked, and `summary` judges the file the same way, so it says what the next command will do. The check compares the file with `.film.tandem.last`: if that copy is missing (deleted, or a project from before it existed), the edit is logged without a patch and not checked against locks, since the log holds changes, not states, and the state before the edit cannot be known. So never delete `.film.tandem.last`. A lock covers the track's own fields and its clips and captions. An asset a locked clip uses, and the project's size and fps, are not part of the track: changing them is allowed (`set_settings` changes size and fps with tracks locked too), even though it can change what the locked track shows.
6. **Write atomically.** Write to a temporary file, then rename, so a reader never sees half a file.

The operations, each logged under its name: `add_asset`, `remove_asset` (only if unused), `add_track`, `remove_track` (only if empty), `set_track` (`name`, `muted`, `locked`, `language`, `style`), `add_clip`, `remove_clip`, `move_clip` (`start` and/or `track`), `trim_clip` (`start`, `in`, `out`, `duration`), `split_clip`, `set_clip` (`volume`, `opacity`, `transform`, `framing`, `fade_in`, `fade_out`, `transition_in`), `add_text`, `set_text` (`text`, `style`, `position`, `animation`, `start`, `duration`), `add_caption`, `set_caption`, `remove_caption`, `replace_captions`, `set_settings`, `add_marker`, `remove_marker`. Setting a field to `null` removes it. `replace_captions` replaces a subtitle track's whole caption list; with `from` and `to` (seconds, `from` 0 or more) it replaces only the captions that start in `[from, to)` (`null` then removes only those), refuses new ones that start outside it, and depends only on the captions in that range, so re-transcribing one clip does not conflict with caption edits elsewhere on the track (#15). With `clip` (an ID) it also depends on that clip's `start`, `in` and `out`, so trimming or moving the clip while it was transcribed is a conflict; the clip must exist. A new thing without an `id` gets the next free one: `a_`, `t_`, `c_`, `s_` or `m_` and a number.

From the command line every operation has a command: `tandemcut clip add|trim|split|move|rm|set`, `tandemcut text add|set` for titles (`add` makes a text track `t_text` when there is none; `set` keeps the style fields it is not given), `tandemcut track add|rm|set`, `tandemcut marker add|rm`, `tandemcut settings --preset vertical|horizontal|square` (also `--fps`, `--background`), `tandemcut subs import|export` for `.srt` files (`export` also writes `.ass`), `tandemcut subs style --preset <name>`, and `tandemcut apply <ops.json>` for a list of operations as one change (one undo step). `tandemcut add <file>...` adds media files as assets through `add_asset`, with the kind read from the file, the path stored relative to the project file and an ID from the file name (`a_interview`, then `a_interview_2`); with `--to-track <id>` each file also becomes a clip covering the whole file at the end of that track, or at `--at`, one after another (an image clip is 5 seconds), all as one change (#9). `tandemcut probe <file>` prints what a file holds: length, size after rotation, rotation (for a JPEG, the one its EXIF orientation gives: frame and render show the picture turned, and mirrored, as EXIF says), average and real frame rate and whether it varies, codecs and audio; probe results never go into the project, they are cached in the user cache folder by path, size and modification time (`TANDEMCUT_CACHE_DIR` sets another folder). `tandemcut models list` shows the speech models (`base`, `small` the default, `medium`, and the Silero VAD model) and whether each is downloaded; `tandemcut models download <name>` fetches one into `models/` in that cache folder and keeps it only if its SHA-256 matches the pinned value, so a file under a model's name is always a checked one, and models are never stored in the repo (`list --check` re-hashes downloaded files and exits 2 if one changed). Downloads run the system `curl`, HTTPS only, and give up on a connection that takes 20 seconds to open or moves under 1 KB/s for a minute; a download that fails or doesn't match its hash exits 5. A download first removes that model's part files left by a download that was killed, keeping those of one still running. `tandemcut doctor` checks what this machine can do, one line each with `ok`, `warn` or `fail` and what to do: the FFmpeg versions and license, the decoders, encoders (`h264_videotoolbox`) and muxers TandemCut uses, whether HEIC tile grids read whole (FFmpeg 7.1 or later, #107), the libass and whisper.cpp versions, each speech model (not downloaded, or its SHA-256 checked as `models list --check` does), the cache folder's size, the preview copies against their 10 GB cap, and the free disk space. `--json` gives it as one object (`ok`, and `checks` of `name`, `status`, `detail`, `fix`, `data`), with paths under the home folder written from `~`, for a bug report. It exits 1 when a check fails, never for a warning, and downloads and writes nothing (#128). `tandemcut transcribe --clip <id>` (or `--track <id> --all` for every clip with sound on a track, in timeline order) writes captions for the part of the source each clip uses: it downloads the speech and VAD models on first use, decodes that part as 16 kHz mono in 10-minute chunks that overlap by 4 seconds (a word belongs to the chunk where it falls before the middle of the overlap, so words at a chunk's edge come from the chunk that hears them whole), and applies all clips as one change against the revision it read before recognizing (a hand edit made before it started is taken in first, as by any command, so it is that revision, not a conflict). `--language` takes a code or `auto` (the default; the summary line then names the language the model detected), `--model` a model name. Captions go to the only subtitle track, to a new one when there is none (`t_subs`, or `t_subs_2`, ... when an undone transcription already used that ID), or to the one `--into` names (required when there are several). Each caption names its clip in `clip`. It refuses a clip whose file is missing or has no audio (`--all` skips one without audio, saying so), an unknown `--language`, and replacing captions of another clip: ones transcribed from another clip in the range it writes, or any while a clip the track has captions for plays at the same time on another track (b-roll over an interview); transcribe that clip into its own subtitle track with `--into`. A caption counts as its clip's only while that clip plays at the caption's start, so captions left over after the clip was removed, split, moved or trimmed are replaced, and one that starts just before the clip and runs into it is removed (`remove_caption`), so its text never shows twice. A clip whose whole time other captions already cover is refused before any recognition: with the b-roll message when they belong to a clip playing on another track, otherwise as nothing to write (`--all` skips it, saying so). Its own earlier captions, ones made by hand or imported, and a music bed the track has no captions for are no reason to refuse. All this is checked before any model is downloaded. A model download that fails exits 5; a downloaded model whose file changed since exits 2, with the command that fetches it again. Words heard where an earlier clip on the same track still plays (a transition) are left out, and the summary line counts them. They take `--project`, `--base <rev>` (the revision you read; a stale change to the same thing is a conflict), `--json` and `--dry-run` (prints a JSON Patch, writes nothing). `TANDEMCUT_ACTOR` (for example `agent:claude-code`) is recorded as `by`; without it a change is logged as `cli`, which neither `--by agent` nor `--by human` matches, and the command prints a hint. `TANDEMCUT_SESSION` makes every command log into one session of that ID, so `undo --session <ID>` takes back an agent's whole task (#55). `subs import` refuses a file with no cues unless `--allow-empty` is given. Exit codes: 0 ok, 1 invalid input or another failure (for `validate`, problems in the project), 2 validation failed (or a changed model file, for `models list --check` and `transcribe`), 3 conflict (or a render already running, for `render`), 4 locked track, 5 a model download failed (or a render failed), 6 a render was cancelled. In conflict messages a long value (a track's whole caption list, say) is shortened; `--json` gives it whole. `scripts/demo1-cli.sh` builds a small project with them. `tandemcut summary` shows what is in the project in a few dozen lines: each track's clips with their timeline times, files and the part of the source used, captions, gaps and overlaps, markers and the last five changes (`--json` lists every clip, with times in seconds). A hand edit not logged yet gets a line of its own, judged as the next change judges it; `--json` gives it as `hand_edit`: `since`, the revision the file says it was edited from, and, when the next change would refuse the edit, `problem`, why, and `code`, the error that change gives: `EDITED_INVALID` (exit 2), `TRACK_LOCKED` (exit 4) or `CONFLICT` (exit 3). Without a hand edit there is no `hand_edit` (#110). `tandemcut frame --at <time> -o frame.jpg` writes the frame the render would show there, captions included, as a JPEG 960 pixels wide (`--width` for another; the height keeps the project's shape), without rendering: the time is put on the frame it falls on, by the same rule as clips and captions, and a time past the end is refused. `tandemcut frame --sheet <N> -o sheet.jpg` writes a contact sheet of N frames (1 to 100), each from the middle of its share of the edit and labelled with its time in its top-left corner, about 1920 pixels wide, with as many columns as make it about square; it prints the times it shows (#18). A video whose keyframes are far apart (some screen recordings and phone video) gets a preview copy with a keyframe every half second, made in the background after `add` or the first `frame`, at a low priority (`nice` 10), and kept in `preview/` in the cache folder; `frame` and the MCP picture tools read it once it is ready, so a frame anywhere in it comes fast, while `render` always reads the source ([D17](decisions.md#d17-preview-copies-for-sources-with-sparse-keyframes), #122). A file has one copy whatever name it is reached by (`..` and links are resolved). One process makes a file's copy at a time, holding an OS lock that goes with it however it ends; the next one deletes what a killed one left. A copy that could not be made is noted and not tried again until the file changes; previews read the file meanwhile. Each time a copy is made the folder is pruned: the copies and notes of files that changed or are gone are deleted, and while the copies add up to more than 10 GB the ones used longest ago go too, apart from any read in the last hour (copies in use can pass 10 GB). Deleting `preview/` is always safe. `tandemcut render` writes the MP4 (`-o`, default `<name>.mp4` next to the project; `--preset 1080p|720p` sets the shorter side and keeps the project's shape) and prints its progress; `--json` prints the job record, one line each time it changes. It renders the project as it is when it starts, so edits made meanwhile change nothing in it, and writes to a hidden part file that is renamed onto the output only at the end: a render that fails or is cancelled leaves an earlier file at the output as it was. Every render is a job, recorded in `.film.tandem.jobs/<job-id>.json` next to the project (`id`, `state` `queued`, `running`, `done`, `failed` or `cancelled`, `percent`, `frame`, `frames`, `fps`, `eta_s`, `peak_rss_mb`, `output`, `width`, `height`, `rev`, `pid`, `started_at`, `ended_at`, `error`), written whole by a rename at most twice a second, so the MCP server and the app follow the same files. `--detach` starts the render as a process of its own, in its own process group so closing the terminal does not end it, from a copy of the project in `<job-id>.project.json`, and prints the job ID. `tandemcut render status [<job-id>]` shows a job (the newest without an ID) and `tandemcut render cancel <job-id>` stops one, from any shell. A job `--detach` started whose process has not written its record yet shows as `queued`, as the newest job too (`{"id", "state"}` with `--json`), and `render cancel` asks it to stop as it starts, so it renders nothing; 45 seconds after it was started (the 15 seconds `--detach` waits and 30 more) a job still without a record counts as never started: `render status` shows it `failed` and `render cancel` exits 1, though it still writes the stop request, so a process that starts after all stops at once without rendering (#135). A snapshot whose write time is in the future (a clock set back, or another computer's clock on a shared folder) counts by how far ahead it is, so a clock far out reads as never started rather than `queued` until that time. One render per project runs at a time: the process that renders holds an OS lock on `render.lock` in the jobs folder for as long as it runs, with its job ID in the file, and another render is refused (exit 3), the background one of `--detach` included. The lock goes with the process however it ends, so a killed render blocks nothing. A job no process holds the lock for while its record says `queued` or `running` was killed (or the Mac shut down) and reads as `failed`, whatever `pid` the record names; cancelling it closes it as `cancelled`. `render cancel` exits 1 when the job is still rendering 15 seconds after it was asked to stop. Only the newest 20 ended jobs are kept. The jobs folder is working state like `.film.tandem.lock`, not part of the project: put `.*.tandem.jobs/` in the `.gitignore` of a project kept in git (#19). A damaged source is said, never shown in silence (#106): a video FFmpeg cannot fully decode still renders and shows, with what FFmpeg could fill in, and `frame` and `render` print `warning: the source <file> is damaged from <time> in the file` (in `--json`, a `warnings` list on the frame or sheet and on the job record); only the part decoded for that frame or render is checked (a frame read from a preview copy, which decodes cleanly, goes by where the copy's maker found the source damaged, so it warns at or after the first time the source was found damaged; past a clean keyframe later in the file it can still warn where the source would not). This works only where FFmpeg's decoder marks what it cannot decode: H.264 and JPEG do. HEVC, the default for iPhone video, marks nothing; there damage is found only in a file that carries an MD5 decoded picture hash after each frame (x265 `--hash 1`): a frame that fails its hash is noted; with FFmpeg before 7.1 it is also left out, so the frame before it shows, and from 7.1 it shows as FFmpeg concealed it (#131). Most cameras write no such hash, and their HEVC files decode as before, damage unreported. VideoToolbox, which `render` on a Mac uses for HEVC where it can, is not opened to check the hash. An image that is cut short or otherwise cannot be decoded whole is refused, by `frame` (exit 1) and `render` (exit 5), with the file named, rather than shown half grey. `tandemcut log` lists the changes in plain words (`#18 12:04 agent:claude-code trimmed c_12 (out 10.2 → 9.4)`); `tandemcut undo` takes back the newest change, or `--by agent`, `--rev <n>`, `--batch <id>` or a whole `--session <id>`; `tandemcut redo` takes back the newest undo. An undo is logged like any change, with `undoes: <rev>` ([D8](decisions.md#d8-undo-of-agent-changes)).

Over MCP, `tandemcut mcp` serves the same operations as tools to an agent on stdin and stdout (for Claude Code: `claude mcp add tandemcut -- tandemcut mcp`). Each operation is a tool with the operation's own arguments plus `base`, for example `trim_clip {"id": "c_12", "out": 9.4, "base": 12}`; `apply_batch` takes several as one change. The read tools are `summary`, `get_project` (the whole file, or one track, clip, caption, asset or marker by `id`), `validate` and `history`, and `undo` and `redo` take changes back: a plain `undo` takes back this connection's own newest change, even when the person changed something after it, and `by`, `rev` or `session` (where `"this"` means this connection) pick another, the person's included; `new_project` and `open_project` choose the file (`open_project` only takes a `*.tandem.json` inside the server's folder), which otherwise is `--project` or the only `*.tandem.json` in the folder. Two more read tools return a picture of the edit as an MCP image (a JPEG, base64) with a line of text, the same pictures `tandemcut frame` writes: `preview_frame {"time": 12.5}` the frame at that time, and `contact_sheet {"n": 12}` n frames (1 to 100) across the edit, with their times. Both take `width`, 16 to 960 pixels and 960 when left out, so the image stays within what an MCP client accepts; the height keeps the project's shape. They read the file as it is on disk, as the render does: they open no session, log nothing and write nothing, and a hand edit not logged yet is in the picture, which the text says (`rev 7 and a hand edit not logged yet`). A time past the end, a missing media file or a sheet too narrow for its frames is `PICTURE_FAILED`; an argument out of range is `BAD_INPUT` (#26). `add_media {"files": ["media/talk.mp4"], "track": "t_main"}` is `tandemcut add` over MCP: it probes each file, adds it as an asset, and with `track` (and `at`, where the first clip begins) as a clip on that track, all as one change through the same planner, with `id` for one file; the reply gives a line a file, as `summary` writes times: each clip's place and length (`c_1 0:00.000–0:18.000 a_talk (0:18.000 long)`), or without a track the asset's length (an image: 5 s as a clip), and `added` in `structuredContent` the same as numbers (`asset`, `kind`, `length`, and `clip`, `start`, `end` for a clip; `length` is `null` for a file with none, such as a font) (#151); the files must be inside the server's folder, as for `open_project`: a path outside it, with `..` and links resolved, is `BAD_INPUT` whether or not it exists, so the answer says nothing about the rest of the disk; a missing file inside it is `NOT_FOUND`, and one that cannot be read as media is `UNREADABLE_MEDIA`. Every tool keeps the agent to that folder, not only `add_media` (#117): `add_asset`, an `add_asset` inside `apply_batch`, and an asset of the project (one a person put there by hand included) that `preview_frame`, `contact_sheet` or `transcribe` would read, must be inside it, with `..` and links resolved, or the call is `BAD_INPUT`, naming the asset, whether or not the file exists, and nothing is changed or shown. A link inside the folder that points out of it is outside, and so is a path through a link that cannot be followed (one that points nowhere, or a path too long to resolve). A person can give the agent more with `tandemcut mcp --allow-media <folder>` (repeat it for several folders), which allows everything under that folder. Nothing else widens it: a project named with `--project` outside the server's folder lets in no media next to it, so give its folder with `--allow-media` too. `style_captions {"preset": "bold-highlight"}` is `tandemcut subs style` over MCP: one `set_track` with the preset's style, sized to the output height and keeping the track's font, on the only subtitle track or the one `track` names (#148); it is a change of its own, not an `apply_batch` operation, and like every edit it answers `READ_FIRST` on a connection that has not read the project (#157). `transcribe {"clip": "c_2"}` (or `{"track": "t_main"}` for every clip with sound on it, with `language`, `model` and `into` as for `tandemcut transcribe`) runs `tandemcut transcribe` in the background as a job, in the agent's session and checked against `base`, and returns its ID once the job is past its checks, so a wrong clip or language is the tool's own error; `transcribe_status {"job": "x…"}` (the newest job without one) shows its step and percent while it runs (`downloading the small model (190 MB), 40%`, `recognizing the speech in c_2`), what it wrote and the new `rev` when it is done, and the command's own error, with `job`, when it failed. One transcription runs per project at a time, a job or one started from a terminal, a dry run included, since each loads its own speech model: another is refused with `TRANSCRIBE_BUSY` (exit 3 from the command), so give `track` to do several clips in one job. The percent is over the whole clip, a clip longer than ten minutes included. A job is a process of its own and does not end with the MCP connection that started it: if the client closes, the job still writes its captions, in that connection's session and as its author, and `transcribe_status` from a new connection shows how it ended. A done job lists the first ten new IDs in `created_ids`, with `created_count` for all of them; `get_project` shows the rest. A job's record is `<id>.transcribe.json` in the render jobs' folder, with the command's output in `<id>.transcribe.out`; one whose process died reads as `KILLED`. `render_start {"output": "cut.mp4", "preset": "720p"}` runs `tandemcut render --detach` for the project and returns the job's record with its ID in `job`, `running` once the render has started, or `queued` when it is still starting after 15 seconds; `output` (default `<name>.mp4` next to the project) must be an `.mp4` file in the server's own folder, never in an `--allow-media` folder, whose parent folder exists and which is not a folder or one of the project's sources, all checked before anything runs, and the project's media must be inside the folders the agent may read, as for `add_media`. A render already running is `RENDER_BUSY`, one that could not start `RENDER_FAILED`, and a server started without the `tandemcut` program (a library user's) answers `UNAVAILABLE`. `render_status {"job": "j…"}` (the newest job without one) gives the job's record as `tandemcut render status --json` does, with a line of text: progress while it runs (`40.0% (frame 24 of 60), 120 fps, about 2 s left`, or `about 2:05 left` past a minute), the output, frames, size, how long it took and peak memory when it is done, then a `Warning:` line for each damaged source it read (the record's `warnings`, #106), and a tool error, `RENDER_FAILED` or `RENDER_CANCELLED` with the job's record and why, when it is not. `render_cancel {"job": "j…"}` stops a job and waits up to 3 seconds for it; a job still starting is asked to stop as it starts, so it renders nothing, and `render_status` answers it `queued`, as the newest job too, until, 45 seconds after it was started, it counts as never started (`RENDER_FAILED`, from `render_cancel` too); a job that has already ended is `ENDED`. `render` takes the same arguments: for a client that declares the MCP tasks extension (`io.modelcontextprotocol/tasks`) it starts the job and returns a task (kept for 24 hours), sends `notifications/progress` with the percent when the call has a progress token (100 when the job is done), and ends with the same reply `render_status` gives, plus `render_s`, how long it took; `tasks/cancel` cancels the job, and a job that ended first gives its own result; a job whose process never wrote its record ends the task with `RENDER_FAILED` after 30 seconds more. A render that cannot start is the tool's own error, not a task. For any other client `render` is `render_start` (#30). One connection is one session, logged as `agent:<client name>` unless `TANDEMCUT_ACTOR` is set. A failed call is a tool error with `structuredContent` `{"ok": false, "error": {"code", "message", ...}}`; a conflict's error lists the other side's changes under `theirs`, in the form `tandemcut log --json` uses. Without `base`, an edit is checked against the revision this connection last read with `summary`, `get_project` or `open_project`, moved forward by its own edits only while nothing else changed in between; so a person's change after that read is a conflict until the agent reads again, never overwritten, and an edit, undo or redo before any read is refused with `READ_FIRST`; for an undo or redo, `history` counts as a read, since it shows whose change is newest, and its text lists the changes under the ID of the session that made them, for `undo {"session": …}` (#142). An undo or redo reply lists only the records it wrote, and an undo conflict lists only other authors' changes. A number in the arguments that is beyond ±1e9 is refused with `BAD_INPUT` before anything runs (#63). A request line that is not valid JSON at all (a number too large for a double, say, or `Infinity`) gets a JSON-RPC parse error, code `-32700`, that names the problem; it carries the request's `id` when that can still be read from the line, and `null` otherwise (#68). A line that is valid JSON but not a JSON-RPC message (a bare value, an object with no `method`, `result` or `error`, or a batch, which MCP no longer allows) gets an Invalid Request error, code `-32600`, with its `id`, or `null` when it has none; every error reply the server sends carries an `id`, `null` when the request's could not be read (#77).

`tandemcut completions <bash|zsh|fish>` prints a completion script for commands, options and IDs: where a command takes a clip, track, asset, marker or render job, the script offers those of the project (`--project` when it is on the line, else the only `*.tandem.json` in the folder), with a few words about each in zsh and fish (`c_1  t_main 0:00.000–0:05.000 a_talk`). The script asks the hidden `tandemcut complete-ids`, which reads only the project file and the job records, so it is quick and prints nothing without a project, and never reads a project or job record that is not a plain file (a pipe or `/dev/zero` would hold up the TAB key); it leaves out an ID a shell could run or split (anything but letters, digits, `_` and `-`, or a first `-`) and blanks control characters in the words about an ID; arguments that take a subtitle track offer only subtitle tracks (#130). For zsh on macOS:

```sh
mkdir -p ~/.zfunc && tandemcut completions zsh > ~/.zfunc/_tandemcut
# in ~/.zshrc, before compinit:
fpath=(~/.zfunc $fpath)
```

The app watches the file. When another writer changes it, the app reloads, highlights the clips whose IDs changed, and lists the change by author so it can be undone.

## Open questions

- **JSON vs JSONC.** Comments would let people leave notes for the agent ("keep this cut tight"). Plain JSON is safer for every tool. A `notes` field on clips and tracks may be enough.
- **Seconds as floats.** Fine for editing; we may need to store rational times (`"1001/30000"`) if precision problems appear.
- **One file vs a folder.** A single file is simple. Very long projects with thousands of captions might want captions in a separate file.
- **Effects.** Out of v1. Likely an `effects: []` list on clips, so adding them later doesn't break the format.

## Versioning

`tandemcut` holds the format version. Minor versions only add optional fields. A major change comes with a migration in `tandemcut migrate`.
