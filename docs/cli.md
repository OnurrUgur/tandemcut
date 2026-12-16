# The `tandemcut` command line

<!-- Made by `tandemcut help-markdown > docs/cli.md`; do not edit by hand. -->

TandemCut: a video editor where you and your AI agent edit the same project.

Edit commands exit with 0 when the change was made, 1 for invalid input, 2 when the change would make the project invalid, 3 on a conflict with another change, and 4 when a track is locked. Set TANDEMCUT_ACTOR (for example agent:claude-code) to sign your changes in the log; unsigned changes are logged as cli. Set TANDEMCUT_SESSION (any ID you choose, such as one per task) to log several commands as one session that `tandemcut undo --session <ID>` takes back.

Every command also takes `-h` or `--help`; `tandemcut --version` prints the version.

## Commands

- [`tandemcut new`](#tandemcut-new)
- [`tandemcut validate`](#tandemcut-validate)
- [`tandemcut schema`](#tandemcut-schema)
- [`tandemcut log`](#tandemcut-log)
- [`tandemcut summary`](#tandemcut-summary)
- [`tandemcut frame`](#tandemcut-frame)
- [`tandemcut render`](#tandemcut-render)
  - [`tandemcut render status`](#tandemcut-render-status)
  - [`tandemcut render cancel`](#tandemcut-render-cancel)
- [`tandemcut mcp`](#tandemcut-mcp)
- [`tandemcut undo`](#tandemcut-undo)
- [`tandemcut redo`](#tandemcut-redo)
- [`tandemcut completions`](#tandemcut-completions)
- [`tandemcut clip`](#tandemcut-clip)
  - [`tandemcut clip add`](#tandemcut-clip-add)
  - [`tandemcut clip trim`](#tandemcut-clip-trim)
  - [`tandemcut clip split`](#tandemcut-clip-split)
  - [`tandemcut clip move`](#tandemcut-clip-move)
  - [`tandemcut clip rm`](#tandemcut-clip-rm)
  - [`tandemcut clip set`](#tandemcut-clip-set)
- [`tandemcut text`](#tandemcut-text)
  - [`tandemcut text add`](#tandemcut-text-add)
  - [`tandemcut text set`](#tandemcut-text-set)
- [`tandemcut track`](#tandemcut-track)
  - [`tandemcut track add`](#tandemcut-track-add)
  - [`tandemcut track rm`](#tandemcut-track-rm)
  - [`tandemcut track set`](#tandemcut-track-set)
- [`tandemcut marker`](#tandemcut-marker)
  - [`tandemcut marker add`](#tandemcut-marker-add)
  - [`tandemcut marker rm`](#tandemcut-marker-rm)
- [`tandemcut subs`](#tandemcut-subs)
  - [`tandemcut subs import`](#tandemcut-subs-import)
  - [`tandemcut subs export`](#tandemcut-subs-export)
  - [`tandemcut subs style`](#tandemcut-subs-style)
- [`tandemcut settings`](#tandemcut-settings)
- [`tandemcut probe`](#tandemcut-probe)
- [`tandemcut doctor`](#tandemcut-doctor)
- [`tandemcut models`](#tandemcut-models)
  - [`tandemcut models list`](#tandemcut-models-list)
  - [`tandemcut models download`](#tandemcut-models-download)
- [`tandemcut transcribe`](#tandemcut-transcribe)
- [`tandemcut add`](#tandemcut-add)
- [`tandemcut apply`](#tandemcut-apply)

## `tandemcut new`

Create an empty project file, \<NAME>.tandem.json.

```text
tandemcut new [OPTIONS] <NAME>
```

Arguments:

- `<NAME>`: Project name; the file is written as \<NAME>.tandem.json.

Options:

- `--preset <PRESET>`: Output size: vertical 1080x1920 (9:16), horizontal 1920x1080 (16:9), square 1080x1080. One of `vertical`, `horizontal`, `square`. Default: `vertical`.
- `--fps <FPS>`: Frames per second. Default: `30`.

```text
Example:
  tandemcut new my-video --preset vertical --fps 30
```

## `tandemcut validate`

Check a project file. Exits with 0 when it is valid, 1 when it is not.

```text
tandemcut validate [OPTIONS] [FILE]
```

Arguments:

- `[FILE]`: The project file. Default: the only \*.tandem.json in the current folder.

Options:

- `--json`: Print the problems as a JSON array of {path, code, message} (an empty array when valid). Warnings stay on stderr.

```text
Fields that do nothing, such as a title's style.y, are printed as warnings on stderr; they do not make the file invalid.

Examples:
  tandemcut validate
  tandemcut validate my-video.tandem.json --json
```

## `tandemcut schema`

Print the JSON Schema of the project format.

```text
tandemcut schema
```

```text
Example:
  tandemcut schema > tandemcut.schema.json
```

## `tandemcut log`

List the logged changes, newest last: who changed what, and what was undone.

```text
tandemcut log [OPTIONS]
```

Options:

- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.
- `--by <WHO>`: Only changes by `agent` (any agent), `human` (human:app, the app), or one author such as `agent:claude-code` or `cli` (a command run without TANDEMCUT_ACTOR).
- `--last <N>`: How many of the newest changes to show. Default: `20`.
- `--json`: Print the changes as a JSON array of {rev, at, by, session, batch, op, summary, undone}.

```text
Examples:
  tandemcut log
  tandemcut log --by agent --last 5
  tandemcut log --json

Times are UTC.
```

## `tandemcut summary`

Show what is in the project: each track's clips with their times and files, captions, gaps and overlaps, markers and the last changes. Changes nothing.

```text
tandemcut summary [OPTIONS]
```

Options:

- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.
- `--json`: Print every clip as JSON (times in seconds) instead of the short text.

```text
Examples:
  tandemcut summary
  tandemcut summary --json

Times are m:ss.mmm on the timeline; "at" is the part of the source file used. A long track shows its first and last clips; --json lists every clip, with times in seconds.
```

## `tandemcut frame`

Write one frame of the edit, or a contact sheet of frames across it, as a JPEG: what the render would show there, captions included, without rendering. Changes nothing. A video with keyframes far apart is read from its preview copy once that is ready: close to the render's frame, but not bit for bit the same.

```text
tandemcut frame [OPTIONS] --output <FILE> <--at <AT>|--sheet <N>>
```

Options:

- `--at <AT>`: The time of the frame, as 62.5, 1:02.5 or 1:01:02.5: the frame of the timeline it falls on.
- `--sheet <N>`: A contact sheet of N frames (1 to 100) spread evenly across the edit, each labelled with its time.
- `--width <WIDTH>`: Width in pixels; the height keeps the project's shape. Default: 960 for a frame, 1920 for a sheet.
- `-o, --output <FILE>`: The JPEG file to write; an existing one is replaced. Required.
- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.
- `--json`: Print what was written as JSON.

```text
Examples:
  tandemcut frame --at 0:12.5 -o frame.jpg
  tandemcut frame --at 3 --width 480 -o small.jpg
  tandemcut frame --sheet 12 -o sheet.jpg

A time shows the frame of the timeline it falls on (at 30 fps, 0:12.51 is the frame at 0:12.500). A sheet takes each frame from the middle of its share of the edit and labels it with its time.
```

## `tandemcut render`

Render the project to an MP4, as a job other shells can follow and cancel: `render status` and `render cancel`. The render works on the project as it is when it starts.

```text
tandemcut render [OPTIONS]
tandemcut render <COMMAND>
```

Options:

- `-o, --output <FILE>`: The MP4 file to write; an existing one is replaced only when the render succeeds. Default: \<name>.mp4 next to the project file.
- `--preset <PRESET>`: Picture size: 1080p or 720p sets the shorter side and keeps the project's shape. Default: the project's own size. One of `1080p`, `720p`.
- `--engine <ENGINE>`: What composes the layers: gpu (Metal, Vulkan or DirectX 12) or cpu (the reference). Default: gpu when this computer has a GPU, else cpu. One of `gpu`, `cpu`.
- `--detach`: Start the render in the background, print its job ID and return. The render goes on when the terminal closes.
- `--json`: Print the job's record as JSON: one line each time it changes, at most twice a second.
- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.

```text
Examples:
  tandemcut render
  tandemcut render -o out/film.mp4 --preset 720p
  tandemcut render --detach
  tandemcut render status
  tandemcut render cancel j19c1f2a3b4c00042

Edits made while it renders change nothing in it. One render per project at a time: another exits with 3. A render that fails exits with 5 and one that is cancelled with 6; neither writes the output. Jobs are kept in .<name>.tandem.jobs/ next to the project.
```

### `tandemcut render status`

Show where a render job is: state, percent, speed, time left, peak memory and output.

```text
tandemcut render status [OPTIONS] [JOB]
```

Arguments:

- `[JOB]`: The job ID that `render --detach` printed. Default: the newest job.

Options:

- `--json`: Print the job's record as JSON.
- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.

```text
Examples:
  tandemcut render status
  tandemcut render status j19c1f2a3b4c00042 --json

Without an ID it shows the newest job. Exits with 0 whatever the job's state; 1 when there is no such job.
```

### `tandemcut render cancel`

Stop a render job. Nothing is written to its output; a file already there stays as it was.

```text
tandemcut render cancel [OPTIONS] <JOB>
```

Arguments:

- `<JOB>`: The job ID that `render --detach` printed.

Options:

- `--json`: Print the job's record as JSON.
- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.

```text
Example:
  tandemcut render cancel j19c1f2a3b4c00042

Waits up to 15 seconds for the job to stop. Exits with 1 when the job had already ended or never started.
```

## `tandemcut mcp`

Serve every edit as a tool to an MCP client, such as Claude Code, over stdin and stdout.

```text
tandemcut mcp [OPTIONS]
```

Options:

- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.
- `--allow-media <DIR>`: A folder outside the current one whose media the agent may use too. Repeat it for more. Without it, the agent reaches only files inside the folder the server starts in. Can be given more than once.

```text
Example (Claude Code):
  claude mcp add tandemcut -- tandemcut mcp

The server works on --project, or on the only *.tandem.json in the folder it starts in; the agent can also call open_project or new_project. The agent reaches only media inside that folder, and inside each --allow-media folder. Changes are logged as agent:<client name>, or TANDEMCUT_ACTOR when set.
```

## `tandemcut undo`

Take back a change: the newest one, the newest by an author, one batch, one change, or a whole session. If a later change touched the same things, nothing changes (exit 3).

```text
tandemcut undo [OPTIONS]
```

Options:

- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.
- `--by <WHO>`: Undo the newest change by `agent`, `human`, or one author such as `agent:claude-code`. With --batch, --rev or --session it is a check instead: the undo only goes ahead when that author made the change.
- `--batch <ID>`: Undo one batch (one command), by the ID `tandemcut log --json` shows.
- `--rev <N>`: Undo one change, by its number in `tandemcut log`.
- `--session <ID>`: Undo everything one session (an agent connection, one CLI command) changed.
- `--json`: Print the result as JSON: {"ok", "rev", "undone": [changes]} or {"ok": false, "error"}.

```text
Examples:
  tandemcut undo
  tandemcut undo --by agent
  tandemcut undo --rev 18
  tandemcut undo --session s3f9c2a7b1d04e6a8

Undo is itself a logged change, so it shows in tandemcut log and can be redone.
```

## `tandemcut redo`

Take back the newest undo, as long as nothing but undo and redo happened since.

```text
tandemcut redo [OPTIONS]
```

Options:

- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.
- `--json`: Print the result as JSON: {"ok", "rev", "redone": [changes]} or {"ok": false, "error"}.

```text
Example:
  tandemcut redo
```

## `tandemcut completions`

Print a shell completion script for bash, zsh, fish, elvish or PowerShell.

```text
tandemcut completions <SHELL>
```

Arguments:

- `<SHELL>`: The shell to complete in. One of `bash`, `elvish`, `fish`, `powershell`, `zsh`.

```text
Examples:
  zsh:   mkdir -p ~/.zfunc && tandemcut completions zsh > ~/.zfunc/_tandemcut
         then in ~/.zshrc, before compinit: fpath=(~/.zfunc $fpath)
  bash:  tandemcut completions bash > ~/.local/share/bash-completion/completions/tandemcut
  fish:  tandemcut completions fish > ~/.config/fish/completions/tandemcut.fish

Completes commands and options, and the clip, track, asset, marker and render job IDs of
the project: --project when it is on the line, else the only *.tandem.json in the folder.
```

## `tandemcut clip`

Add, trim, split, move, remove or change clips.

```text
tandemcut clip [OPTIONS] <COMMAND>
```

Options:

- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.
- `--base <REV>`: The revision (`rev`) you read before deciding this change. If someone changed the file since, the change still applies when what it touches is unchanged; otherwise the command exits with 3 and shows the other change. Default: the file's current revision.
- `--json`: Print the result as JSON: {"ok", "rev", "changed", "created_ids", "warnings"} or {"ok": false, "error"}. `changed` is false when the edit set what was already there: nothing was logged.
- `--dry-run`: Print the change as a JSON Patch (RFC 6902) and write nothing.

### `tandemcut clip add`

Add a media clip (with --asset) or a text clip (with --text) to a track.

```text
tandemcut clip add [OPTIONS] --track <TRACK>
```

Options:

- `--track <TRACK>`: The track to add to. Required.
- `--asset <ASSET>`: Media clips: the asset to use.
- `--text <TEXT>`: Text clips: the text to show (the track must be a text track).
- `--start <START>`: Where the clip begins on the timeline. Default: the end of the track.
- `--in <SOURCE_IN>`: Video and audio clips: start of the used part of the source. Default: 0.
- `--out <SOURCE_OUT>`: Video and audio clips: end of the used part of the source (or give --duration).
- `--duration <DURATION>`: Length on the timeline. Needed for text and image clips; for video and audio clips, the same as --out minus --in.
- `--id <ID>`: The new clip's ID. Default: the next free c_\<n>.

Also takes the options of `tandemcut clip`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Examples:
  tandemcut clip add --track t_main --asset a_interview --in 12.5 --out 1:04.2
  tandemcut clip add --track t_titles --text "Day one" --start 0 --duration 2.5
  tandemcut clip add --track t_main --asset a_logo --start 4 --duration 3
```

### `tandemcut clip trim`

Change where a clip starts, or which part of its source it uses.

```text
tandemcut clip trim [OPTIONS] <CLIP>
```

Arguments:

- `<CLIP>`: The clip ID.

Options:

- `--start <START>`: Where the clip begins on the timeline.
- `--in <SOURCE_IN>`: Video and audio clips: start of the used part of the source.
- `--out <SOURCE_OUT>`: Video and audio clips: end of the used part of the source.
- `--duration <DURATION>`: Text and image clips: length on the timeline.

Also takes the options of `tandemcut clip`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Example:
  tandemcut clip trim c_12 --out 9.4
```

### `tandemcut clip split`

Cut a clip in two at a project time.

```text
tandemcut clip split [OPTIONS] --at <AT> <CLIP>
```

Arguments:

- `<CLIP>`: The clip ID.

Options:

- `--at <AT>`: Project time of the cut; must be inside the clip. Required.
- `--new-id <NEW_ID>`: ID of the right part. Default: the next free c_\<n>.

Also takes the options of `tandemcut clip`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Example:
  tandemcut clip split c_3 --at 0:42.150
```

### `tandemcut clip move`

Move a clip to another time, another track, or both.

```text
tandemcut clip move [OPTIONS] <CLIP>
```

Arguments:

- `<CLIP>`: The clip ID.

Options:

- `--start <START>`: The new start on the timeline.
- `--track <TRACK>`: The track to move to (same kind as the clip's track).

Also takes the options of `tandemcut clip`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Example:
  tandemcut clip move c_3 --start 1:10 --track t_broll
```

### `tandemcut clip rm`

Remove a clip.

```text
tandemcut clip rm [OPTIONS] <CLIP>
```

Arguments:

- `<CLIP>`: The clip ID.

Also takes the options of `tandemcut clip`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Example:
  tandemcut clip rm c_3
```

### `tandemcut clip set`

Change a clip's volume, opacity, fades, text or any other field.

```text
tandemcut clip set [OPTIONS] <CLIP>
```

Arguments:

- `<CLIP>`: The clip ID.

Options:

- `--volume <VOLUME>`: 0 to 2; 1 is unchanged.
- `--opacity <OPACITY>`: 0 to 1.
- `--fade-in <FADE_IN>`: How long the clip takes to fade in from its start; 0 for none.
- `--fade-out <FADE_OUT>`: How long the clip takes to fade out before its end; 0 for none.
- `--transition <fade:SECONDS|none>`: A cross-fade from the clip before it on its track, as fade:SECONDS, or none to remove it. The clip moves, if it must, to overlap that clip by those seconds (with none, to start where it ends).
- `--text <TEXT>`: Text clips: the text shown.
- `--framing <FRAMING>`: Video and image clips with another shape than the project: fill or fit. One of `fill` (Cover the frame and crop the edges (default for video).), `fit` (Show the whole picture, with bars where the tracks below or the background show through (default for images).).
- `--set <KEY=JSON>`: Any field as KEY=JSON, for example transform={"scale":1.2}. Repeat for several. Can be given more than once.

Also takes the options of `tandemcut clip`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Examples:
  tandemcut clip set c_5 --volume 0.4 --fade-out 0.5
  tandemcut clip set c_6 --transition fade:0.5
  tandemcut clip set c_9 --text "Day two"
  tandemcut clip set c_5 --set 'transform={"scale":1.2}'  # null removes a field
```

## `tandemcut text`

Add or change titles and labels: text clips on a text track.

```text
tandemcut text [OPTIONS] <COMMAND>
```

Options:

- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.
- `--base <REV>`: The revision (`rev`) you read before deciding this change. If someone changed the file since, the change still applies when what it touches is unchanged; otherwise the command exits with 3 and shows the other change. Default: the file's current revision.
- `--json`: Print the result as JSON: {"ok", "rev", "changed", "created_ids", "warnings"} or {"ok": false, "error"}. `changed` is false when the edit set what was already there: nothing was logged.
- `--dry-run`: Print the change as a JSON Patch (RFC 6902) and write nothing.

### `tandemcut text add`

Add a title or label. Without --track it goes on the only text track, which is made if the project has none.

```text
tandemcut text add [OPTIONS] --duration <DURATION> <TEXT>
```

Arguments:

- `<TEXT>`: The text shown.

Options:

- `--at <AT>`: Where the text appears on the timeline. Default: the end of the track.
- `--duration <DURATION>`: How long the text stays. Required.
- `--track <TRACK>`: The text track. Default: the only one.
- `--size <SIZE>`: Font size in pixels at the output size.
- `--color <COLOR>`: Text color, #RRGGBB or #RRGGBBAA.
- `--outline <OUTLINE>`: Width of a black outline in pixels; 0 for none.
- `--font <ASSET>`: A font asset's ID.
- `--family <FAMILY>`: A font installed on the computer, by family name, such as Helvetica.
- `--x <X>`: Center of the text across the frame, from 0 (left) to 1 (right). Default 0.5.
- `--y <Y>`: Center of the text down the frame, from 0 (top) to 1 (bottom). Default 0.5.
- `--fade <FADE>`: Fade the text in, out, both or neither (0.3 s, at most half the clip). One of `in`, `out`, `both`, `none`.
- `--id <ID>`: The new clip's ID. Default: the next free c_\<n>.

Also takes the options of `tandemcut text`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Examples:
  tandemcut text add "3 tips" --at 0.5 --duration 2.5
  tandemcut text add "3 tips for\nfaster edits" --duration 3 --size 72 --color '#FFD400' --y 0.15 --fade both

Write \n in the text for a new line. Defaults: centered, white, 1/20 of the output height, no outline, no fade.
```

### `tandemcut text set`

Change a title's text, timing, look or place. Fields you leave out stay as they are.

```text
tandemcut text set [OPTIONS] <CLIP>
```

Arguments:

- `<CLIP>`: The text clip's ID.

Options:

- `--text <TEXT>`: The text shown.
- `--at <AT>`: Where the text appears on the timeline.
- `--duration <DURATION>`: How long the text stays.
- `--size <SIZE>`: Font size in pixels at the output size.
- `--color <COLOR>`: Text color, #RRGGBB or #RRGGBBAA.
- `--outline <OUTLINE>`: Width of a black outline in pixels; 0 for none.
- `--font <ASSET>`: A font asset's ID.
- `--family <FAMILY>`: A font installed on the computer, by family name, such as Helvetica.
- `--x <X>`: Center of the text across the frame, from 0 (left) to 1 (right). Default 0.5.
- `--y <Y>`: Center of the text down the frame, from 0 (top) to 1 (bottom). Default 0.5.
- `--fade <FADE>`: Fade the text in, out, both or neither (0.3 s, at most half the clip). One of `in`, `out`, `both`, `none`.

Also takes the options of `tandemcut text`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Examples:
  tandemcut text set c_7 --text "4 tips"
  tandemcut text set c_7 --x 0.25 --y 0.8 --outline 3 --fade in
```

## `tandemcut track`

Add, remove, rename, mute or lock tracks.

```text
tandemcut track [OPTIONS] <COMMAND>
```

Options:

- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.
- `--base <REV>`: The revision (`rev`) you read before deciding this change. If someone changed the file since, the change still applies when what it touches is unchanged; otherwise the command exits with 3 and shows the other change. Default: the file's current revision.
- `--json`: Print the result as JSON: {"ok", "rev", "changed", "created_ids", "warnings"} or {"ok": false, "error"}. `changed` is false when the edit set what was already there: nothing was logged.
- `--dry-run`: Print the change as a JSON Patch (RFC 6902) and write nothing.

### `tandemcut track add`

Add an empty track.

```text
tandemcut track add [OPTIONS] --kind <KIND>
```

Options:

- `--kind <KIND>`: What the track holds; clips on it must be of this kind. One of `video`, `audio`, `text`, `subtitle`. Required.
- `--name <NAME>`: A name to show in the app. Default: none.
- `--id <ID>`: The new track's ID. Default: the next free t_\<n>.
- `--index <INDEX>`: Position in the track list, from 0 (bottom of the stack). Default: on top.

Also takes the options of `tandemcut track`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Example:
  tandemcut track add --kind video --name "B-roll"
```

### `tandemcut track rm`

Remove an empty track.

```text
tandemcut track rm [OPTIONS] <TRACK>
```

Arguments:

- `<TRACK>`: The track ID.

Also takes the options of `tandemcut track`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Example:
  tandemcut track rm t_4
```

### `tandemcut track set`

Rename, mute or lock a track. A locked track refuses every other change.

```text
tandemcut track set [OPTIONS] <TRACK>
```

Arguments:

- `<TRACK>`: The track ID.

Options:

- `--name <NAME>`: The new name.
- `--muted [<MUTED>]`: Silence the track (--muted, or --muted false to hear it again). One of `true`, `false`.
- `--locked [<LOCKED>]`: Refuse every other change to the track (--locked, or --locked false to allow them). One of `true`, `false`.

Also takes the options of `tandemcut track`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Examples:
  tandemcut track set t_intro --locked
  tandemcut track set t_music --muted false --name Music
```

## `tandemcut marker`

Add or remove timeline markers.

```text
tandemcut marker [OPTIONS] <COMMAND>
```

Options:

- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.
- `--base <REV>`: The revision (`rev`) you read before deciding this change. If someone changed the file since, the change still applies when what it touches is unchanged; otherwise the command exits with 3 and shows the other change. Default: the file's current revision.
- `--json`: Print the result as JSON: {"ok", "rev", "changed", "created_ids", "warnings"} or {"ok": false, "error"}. `changed` is false when the edit set what was already there: nothing was logged.
- `--dry-run`: Print the change as a JSON Patch (RFC 6902) and write nothing.

### `tandemcut marker add`

Add a marker on the timeline.

```text
tandemcut marker add [OPTIONS] --at <AT>
```

Options:

- `--at <AT>`: Where on the timeline. Required.
- `--label <LABEL>`: A note shown with the marker.
- `--id <ID>`: The new marker's ID. Default: the next free m_\<n>.

Also takes the options of `tandemcut marker`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Example:
  tandemcut marker add --at 1:12.5 --label "cut here"
```

### `tandemcut marker rm`

Remove a marker.

```text
tandemcut marker rm [OPTIONS] <MARKER>
```

Arguments:

- `<MARKER>`: The marker ID.

Also takes the options of `tandemcut marker`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Example:
  tandemcut marker rm m_2
```

## `tandemcut subs`

Import or export .srt subtitles.

```text
tandemcut subs [OPTIONS] <COMMAND>
```

Options:

- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.
- `--base <REV>`: The revision (`rev`) you read before deciding this change. If someone changed the file since, the change still applies when what it touches is unchanged; otherwise the command exits with 3 and shows the other change. Default: the file's current revision.
- `--json`: Print the result as JSON: {"ok", "rev", "changed", "created_ids", "warnings"} or {"ok": false, "error"}. `changed` is false when the edit set what was already there: nothing was logged.
- `--dry-run`: Print the change as a JSON Patch (RFC 6902) and write nothing.

### `tandemcut subs import`

Replace a subtitle track's captions with the cues of a .srt file, as one change.

```text
tandemcut subs import [OPTIONS] <FILE>
```

Arguments:

- `<FILE>`: The .srt file.

Options:

- `--into <SUBTITLE_TRACK>`: The subtitle track to fill.
- `--offset <OFFSET>`: Shift every cue later by this much, or earlier when negative (`--offset -1.5`, `--offset -0:02`).
- `--allow-empty`: Accept a file with no cues, which removes every caption from the track.

Also takes the options of `tandemcut subs`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Example:
  tandemcut subs import talk.srt --into t_subs --offset 2.5

Without --into: the only subtitle track, or a new one (t_subs) when there is none.
```

### `tandemcut subs export`

Write a subtitle track's captions to a .srt file, or to a styled .ass file.

```text
tandemcut subs export [OPTIONS] <FILE>
```

Arguments:

- `<FILE>`: The .srt or .ass file to write.

Options:

- `--track <SUBTITLE_TRACK>`: The subtitle track. Default: the only one.

Also takes the options of `tandemcut subs`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Examples:
  tandemcut subs export talk.srt --track t_subs
  tandemcut subs export talk.ass

The file's extension picks the format. A .ass file carries the track's style: font, size, colors, box, position and the highlighted word.
```

### `tandemcut subs style`

Give a subtitle track the look of a preset. The track's font (asset or family) is kept.

```text
tandemcut subs style [OPTIONS] --preset <PRESET>
```

Options:

- `--preset <PRESET>`: The preset. One of `clean`, `bold-highlight`, `boxed`. Required.
- `--track <SUBTITLE_TRACK>`: The subtitle track. Default: the only one.

Also takes the options of `tandemcut subs`: `--project <FILE>`, `--base <REV>`, `--json`, `--dry-run`.

```text
Example:
  tandemcut subs style --preset bold-highlight

Presets:
  clean           white with a thin outline
  bold-highlight  large capitals, the spoken word in yellow
  boxed           white on a dark box

Sizes follow the project's output height. set_track (through `tandemcut apply`) replaces the whole style, like every object field: to change one field, send the style with all its fields.
```

## `tandemcut settings`

Change the output size, frame rate or background color.

```text
tandemcut settings [OPTIONS]
```

Options:

- `--preset <PRESET>`: Output size: vertical 1080x1920 (9:16), horizontal 1920x1080 (16:9), square 1080x1080. One of `vertical`, `horizontal`, `square`.
- `--fps <FPS>`: Frames per second.
- `--background <BACKGROUND>`: Background color as #RRGGBB, shown where no clip covers the frame.
- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.
- `--base <REV>`: The revision (`rev`) you read before deciding this change. If someone changed the file since, the change still applies when what it touches is unchanged; otherwise the command exits with 3 and shows the other change. Default: the file's current revision.
- `--json`: Print the result as JSON: {"ok", "rev", "changed", "created_ids", "warnings"} or {"ok": false, "error"}. `changed` is false when the edit set what was already there: nothing was logged.
- `--dry-run`: Print the change as a JSON Patch (RFC 6902) and write nothing.

```text
Examples:
  tandemcut settings --preset horizontal
  tandemcut settings --fps 25 --background "#101010"

Changing the size keeps video and image clips on screen: video fills the frame and images fit inside it, unless a clip's framing or transform says otherwise. Text and captions are placed in proportions of the frame, so they move with it, and a caption or title line wider than the frame wraps. A size in pixels (--size, subs style) stays as set, so check a frame after the change. An outline may be at most its text size, and without a size the default size follows the output height, so a smaller output can be refused when an outline is now wider than the text.
```

## `tandemcut probe`

Read what a media file holds: kind, length, size, rotation, frame rate and codecs. Changes nothing.

```text
tandemcut probe [OPTIONS] <FILE>
```

Arguments:

- `<FILE>`: The media file.

Options:

- `--json`: Print the info as JSON.

```text
Examples:
  tandemcut probe media/interview.mp4
  tandemcut probe media/interview.mp4 --json

Results are cached by path, size and modification time in the user cache folder (TANDEMCUT_CACHE_DIR to choose another).
```

## `tandemcut doctor`

Check what this machine can do: FFmpeg and its codecs, libass, whisper.cpp, the speech models and the cache folder. Downloads and writes nothing.

```text
tandemcut doctor [OPTIONS]
```

Options:

- `--json`: Print every check as one JSON object: {"ok", "checks": [{"name", "status", "detail", "fix", "data"}]}. Paths under your home folder start with ~.

```text
Examples:
  tandemcut doctor
  tandemcut doctor --json

One line per check: ok, warn or fail, and what to do. Exits with 1 when a check fails; a warning does not. In a bug report, paste the output of tandemcut doctor --json. It hashes each downloaded model, so it reads those files whole.
```

## `tandemcut models`

List or download the speech models transcribe uses. Changes no project.

```text
tandemcut models <COMMAND>
```

```text
Examples:
  tandemcut models list
  tandemcut models download small

Models go in the user cache folder (TANDEMCUT_CACHE_DIR to choose another), never in a project, and are kept only when their SHA-256 matches the pinned one. Downloads use the curl command.
```

### `tandemcut models list`

List the models, their size and whether they are downloaded.

```text
tandemcut models list [OPTIONS]
```

Options:

- `--json`: Print the list as JSON.
- `--check`: Re-hash each downloaded file against its pinned SHA-256 (reads every file).

### `tandemcut models download`

Download a model into the cache folder, checking its SHA-256.

```text
tandemcut models download [OPTIONS] <NAME>
```

Arguments:

- `<NAME>`: The model's name, from `tandemcut models list`.

Options:

- `--force`: Download again even if the file is already there.

## `tandemcut transcribe`

Make captions from the speech in a clip, or in every clip of a track, with whisper.cpp.

```text
tandemcut transcribe [OPTIONS] <--clip <CLIP>|--track <TRACK>>
```

Options:

- `--clip <CLIP>`: The clip to transcribe.
- `--track <TRACK>`: Transcribe the clips of this track (with --all).
- `--all`: Every clip with sound on --track.
- `--language <LANGUAGE>`: The spoken language as a code (en, tr, ...), or auto to detect it. Default: `auto`.
- `--model <MODEL>`: The speech model, from `tandemcut models list`. Default: `small`.
- `--into <SUBTITLE_TRACK>`: The subtitle track to write to. Default: the only subtitle track, or a new one.
- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.
- `--base <REV>`: The revision (`rev`) you read before deciding this change. If someone changed the file since, the change still applies when what it touches is unchanged; otherwise the command exits with 3 and shows the other change. Default: the file's current revision.
- `--json`: Print the result as JSON: {"ok", "rev", "changed", "created_ids", "warnings"} or {"ok": false, "error"}. `changed` is false when the edit set what was already there: nothing was logged.
- `--dry-run`: Print the change as a JSON Patch (RFC 6902) and write nothing.

```text
Examples:
  tandemcut transcribe --clip c_2
  tandemcut transcribe --track t_1 --all --language tr
  tandemcut transcribe --clip c_7 --into t_subs_2 --model medium

Only the captions inside each clip's time range are replaced, so a cut clip can be transcribed again. The speech and VAD models are downloaded on first use (see tandemcut models). Everything is one change (one undo step).
```

## `tandemcut add`

Add media files to the project as assets, and with --to-track as clips one after another.

```text
tandemcut add [OPTIONS] <FILE>...
```

Arguments:

- `<FILE>...`: The media files: video, audio, images (PNG, JPEG) or fonts.

Options:

- `--to-track <TRACK>`: Also put each file on this track as a clip covering the whole file, one after another. Images get 5 seconds. Fonts cannot go on a track.
- `--at <AT>`: Where the first clip begins on the timeline. Default: the end of the track.
- `--id <ID>`: The asset's ID, with one file. Default: from the file name, such as a_interview.
- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.
- `--base <REV>`: The revision (`rev`) you read before deciding this change. If someone changed the file since, the change still applies when what it touches is unchanged; otherwise the command exits with 3 and shows the other change. Default: the file's current revision.
- `--json`: Print the result as JSON: {"ok", "rev", "changed", "created_ids", "warnings"} or {"ok": false, "error"}. `changed` is false when the edit set what was already there: nothing was logged.
- `--dry-run`: Print the change as a JSON Patch (RFC 6902) and write nothing.

```text
Examples:
  tandemcut add media/interview.mp4 media/music.mp3
  tandemcut add media/broll-1.mp4 media/broll-2.mp4 --to-track t_1
  tandemcut add logo.png --to-track t_1 --at 0:10

Kinds come from the file itself. Paths are stored relative to the project file. A clip covers the whole file; an image clip is 5 seconds. Everything is one change (one undo step).
```

## `tandemcut apply`

Apply a list of operations from a JSON file as one change (one undo step).

```text
tandemcut apply [OPTIONS] <FILE>
```

Arguments:

- `<FILE>`: The JSON file of operations, or - for standard input.

Options:

- `--project <FILE>`: The project file. Default: the only \*.tandem.json in the current folder.
- `--base <REV>`: The revision (`rev`) you read before deciding this change. If someone changed the file since, the change still applies when what it touches is unchanged; otherwise the command exits with 3 and shows the other change. Default: the file's current revision.
- `--json`: Print the result as JSON: {"ok", "rev", "changed", "created_ids", "warnings"} or {"ok": false, "error"}. `changed` is false when the edit set what was already there: nothing was logged.
- `--dry-run`: Print the change as a JSON Patch (RFC 6902) and write nothing.

```text
Example (ops.json holds [{"op": "trim_clip", "args": {"id": "c_3", "out": 9.4}}, {"op": "remove_clip", "args": {"id": "c_4"}}]):
  tandemcut apply ops.json --base 12 --json

The file holds one operation, a list, or {"ops": [...]}; - reads standard input. Operations and their arguments: docs/project-format.md.
```

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | The command did what it was asked. |
| 1 | Invalid input, or the command failed; for `validate`, the project has problems. |
| 2 | The change would make the project invalid; for `models list --check` and `transcribe`, a downloaded model file changed. |
| 3 | A conflict with another change; for `render`, another render of the project is running. |
| 4 | A track the change touches is locked. |
| 5 | A model download failed. For `render`, the render failed. |
| 6 | The render was cancelled. |
