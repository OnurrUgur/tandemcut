---
name: tandemcut
description: Edit a TandemCut video project (a *.tandem.json file) with the tandemcut CLI. Cut a talking-head video using the word times of its captions (remove silences, retakes and filler words, or make a short cut of the best parts), check the edit with summary and frame, and render it to an MP4. Use when the user asks to cut, trim, subtitle or render a video with TandemCut.
---

# TandemCut

How to edit a video with TandemCut as an agent. This is the skill copy of
[docs/agent-guide.md](https://github.com/OnurrUgur/tandemcut/blob/main/docs/agent-guide.md); from the
first section on the two are the same, and a test keeps it that way.

## Install

- The CLI: build it from the repository with `cargo install --locked --path crates/tandemcut-cli`
  (it needs FFmpeg, as in the repository's
  [AGENTS.md](https://github.com/OnurrUgur/tandemcut/blob/main/AGENTS.md#build-and-test)), then
  check that `tandemcut --version` runs.
- The skill, for Claude Code: copy the repository's `skills/tandemcut` folder to
  `~/.claude/skills/tandemcut` (for every project) or to `.claude/skills/tandemcut` in one
  project's folder. Claude Code then uses it when you ask it to cut a video with TandemCut.
- The MCP server, for Claude Code: `claude mcp add tandemcut -- tandemcut mcp`, then start
  `claude` in the video's folder (`tandemcut mcp --help` lists the server's options).
  [MCP setup](https://github.com/OnurrUgur/tandemcut/blob/main/docs/mcp-setup.md) says when to add
  `--project` or `--allow-media`, where the files go and what to ask.

## Before you start

- Sign your changes and group them: `export TANDEMCUT_ACTOR=agent:<your-name>` (letters, digits,
  `-`, `_` and `.`) and `export TANDEMCUT_SESSION=<one-id-per-task>`, such as `claude-trim-intro`.
  The person then sees your changes as yours, and `tandemcut undo --session <ID>` takes back your
  whole task in one step. Unsigned changes are logged as `cli`.
- Run commands in the project's folder, or pass `--project <file>`. `tandemcut <command> --help`
  shows every option with examples.
- Times are seconds (`62.5`) or `m:ss.mmm` (`1:02.5`). Times on the timeline are where a clip
  plays; `in` and `out` are the part of the source file it uses.

## Workflow

1. Create the project and a video track, then add the footage:

   ```sh
   tandemcut new talk --preset vertical          # or horizontal, square
   tandemcut track add --kind video --name Main --id t_main
   tandemcut add media/take.mp4 --to-track t_main
   ```

2. Transcribe the speech. The first run downloads the speech models (about 190 MB), even with
   `--dry-run`; `tandemcut models list` shows whether they are there. The captions go to the
   project's subtitle track, or a new one, `t_subs`.

   ```sh
   tandemcut transcribe --track t_main --all --language en
   ```

3. Read what is there: `tandemcut summary` lists tracks, clips, captions and the last changes, and
   gives the revision (`rev`). Word times are in the project file itself, which is plain JSON:
   each caption on the subtitle track has `text`, `start`, `end` and `words`, each word with
   `text`, `start` and `end` on the timeline. For a clip at `start` that uses its source from
   `in`, a timeline time `t` is `in + (t − start)` in the source.
4. Plan the cut from the word times (see [Cutting](#cutting) below) and write it as one list of
   operations in a file: remove the old clip, add one clip per kept part back to back, and put the
   captions at their new times. Apply it as one change, against the revision you read:

   ```sh
   tandemcut apply cut.json --base 5
   ```

   ```json
   [
     {"op": "remove_clip", "args": {"id": "c_1"}},
     {"op": "add_clip", "args": {"track": "t_main", "clip": {"asset": "a_take", "start": 0, "in": 1.25, "out": 6.4}}},
     {"op": "add_clip", "args": {"track": "t_main", "clip": {"asset": "a_take", "start": 5.15, "in": 8.7, "out": 15.3}}},
     {"op": "replace_captions", "args": {"track": "t_subs", "captions": [
       {"start": 0.15, "end": 5, "text": "Three things I wish I knew", "words": [
         {"text": "Three", "start": 0.15, "end": 0.6}, {"text": "knew", "start": 4.4, "end": 5}]},
       {"start": 5.3, "end": 11.6, "text": "The first is about light", "words": [
         {"text": "The", "start": 5.3, "end": 5.5}, {"text": "light", "start": 11.1, "end": 11.6}]}
     ]}}
   ]
   ```

   (The words are shortened here; write every word.) Each clip's `start` is the previous clip's
   `start` plus its `out − in`; write numbers with at most three decimals. A new clip or caption
   without an `id` gets the next free one, and `--json` lists them as `created_ids`.
   `replace_captions` replaces the track's whole caption list, so the captions never show at their
   old times. Leave out a caption's `clip` field: it only records which clip `transcribe` made the
   caption from, and those clips are gone.
   Instead of moving the captions yourself, you can leave that operation out and run
   `tandemcut transcribe --track t_main --all` again after the cut; until you do one or the other,
   the old captions stay at their old times, past the end of the cut and over the wrong footage.
5. Check without rendering. `tandemcut summary` should show the clips back to back, with the
   captions ending before the last clip does. `tandemcut frame --sheet 12 -o sheet.jpg` writes a
   contact sheet of the edit, and `tandemcut frame --at 0:04.5 -o frame.jpg` one frame, captions
   included; open the JPEGs and look at them. `tandemcut validate` checks only that the file is
   valid, not that the edit looks right.
6. Render in the background and follow it:

   ```sh
   tandemcut render --detach -o talk-cut.mp4     # prints the job ID
   tandemcut render status --json                # the newest job; repeat until it has ended
   tandemcut render cancel <JOB>                 # if you need to stop it
   ```

   Without `-o` the MP4 is `<name>.mp4` next to the project, and a render refuses to write over a
   file the project uses: name the output after the cut, not after the footage. If `render
   --detach` exits with anything but 0, read its message: the render did not start. `render
   status` exits with 0 whatever state the job is in, so read its `state`: `queued` or `running`
   (wait a few seconds and ask again), `done` (the MP4 is at `output`; `tandemcut probe <output>`
   shows its length), `failed` (`error` says why) or `cancelled`. Edits made while it renders
   change nothing in it. Layers are composed on the GPU when the computer has one and every
   picture fits in it, else on the CPU; `render --detach --engine cpu` uses the CPU anyway (the
   job's `engine` says which).

   Over MCP, `render_start {"output": "talk-cut.mp4"}` does the same as `render --detach` and
   returns the job ID, `render_status {"job": "<JOB>"}` (the newest job without one) shows where it
   is, and `render_cancel {"job": "<JOB>"}` stops it. The output goes in the folder the server
   runs in, never in a folder the server was only allowed to read media from. Read the reply's
   `state` as above; a render that failed or was cancelled is a tool error that says why. A
   `Warning:` line after the status names a source the render found damaged: look at frames near
   that time before you share the MP4. A client that supports MCP tasks (Claude Code in the
   terminal) can call `render` instead: it runs as a task, sends progress (percent, fps, time
   left) and ends with the output path, how long it took and the peak memory. Without task
   support `render` is the same as `render_start`.

## Cutting

Every cut is the same steps; what changes is which words you drop.

1. **Choose the words to drop.** For each recipe below, a different set.
2. **Group the words you keep into parts.** A new part starts after a dropped word, and wherever
   one kept word ends more than 0.6 seconds before the next one starts. So every cut also removes
   the silences longer than 0.6 seconds, and whatever comes before the first kept word and after
   the last one.
3. **Pad each part:** 0.15 seconds before its first word and after its last one, so speech does
   not start or stop abruptly, but never past the middle of the gap to the word next to it,
   kept or dropped, and never outside the clip.
4. **Place the parts** as clips back to back from 0, and move each kept word by the same amount
   as its part: its new time is the part's new `start` plus its source time minus the part's
   `in`. Keep the words of each caption together as that caption, from its first kept word's
   `start` to its last kept word's `end`, with `text` made of its kept words; drop a caption that
   has no words left. Then write the operations (workflow step 4) and check (step 5).

### Recipe: remove silences longer than 0.6 seconds

Drop no words: step 2 alone cuts out every silence longer than 0.6 seconds.

### Recipe: remove filler words and retakes

Drop filler words (um, uh, er, "you know") and the first take of anything said twice: a sentence
that stops and starts again, or is said again in other words. A first take runs from where the
speaker starts that sentence to where they start it again, fillers included. Keep the last take; it
is usually the better one.

### Recipe: a 60-second cut of the best parts

Read the captions as text and keep whole sentences: the hook first, then the points that carry the
message, then the ending. Drop everything else, filler words and first takes included. Add up the
lengths of the parts and drop the weakest sentences until the total is at most 60 seconds. Keep
the sentences in their original order unless the story needs another. Then check that `summary`
gives a length of at most 1:00.

### Fades and cross-fades

`clip set <id> --fade-in 0.5 --fade-out 0.5` fades a clip's picture and sound in and out; the tracks
below, or the background color, show through the picture as it fades. A fade lasts at most the clip.
`clip set <id> --transition fade:0.5` cross-fades it from the clip before it on its track and moves
it, if it must, to overlap that clip by 0.5 seconds; the line it prints says where it went and any
gap that opened after it. `--transition none` removes the cross-fade and puts the clip where the one
before it ends. A transition lasts no longer than either clip, and a clip overlaps only the clip
right before it. As the CLI overlaps the two clips by the whole transition, it also needs the
transition to be shorter than the clip before it, which would otherwise start together with this
one. Over MCP, `set_clip` sets `transition_in` but doesn't move the clip: send it with `move_clip`
(to where the clip before it ends, minus the duration) in one `apply_batch`, in either order.

## Titles

A title, a lower third or a label is a text clip on a text track. `text add` puts one on the only
text track, and makes one (`t_text`) when the project has none:

```sh
tandemcut text add "3 tips for\nfaster edits" --at 0.5 --duration 2.5 --size 72 --y 0.15 --fade both
tandemcut text set c_7 --color "#FFD400" --outline 3     # what you leave out stays as it is
```

`\n` starts a new line, and a line wider than the frame wraps at a space. By default the text is
centered, white, 1/20 of the output height (96 px on a vertical video) and has no outline; `--x`
and `--y` put its center, from 0 (left/top) to 1 (right/bottom). `--fade`
fades it in, out or both over 0.3 seconds. `--family` names a font installed on the computer,
`--font` a font asset. Over MCP, `add_text` and `set_text` take `text`, `style`, `position` and
`animation` as the project file has them; `set_text` replaces a whole `style`, so send the fields
you keep too. A title is placed by `position`: `style.y`, `box`, `uppercase`, `highlight` and
`max_chars` are for captions, and the reply warns when a title sets them. Look at a frame in
the middle of the title before you render.

Captions have three looks, `clean`, `bold-highlight` and `boxed`: `tandemcut subs style --preset
bold-highlight`, or over MCP `style_captions {"preset": "bold-highlight"}`, sizes one for the
output and keeps the track's font, a font asset or an installed family. `style_captions` is a
change of its own, not an `apply_batch` operation. `bold-highlight` colors the spoken word, so it
needs captions with word times. After a change of size, set the look again.

## Changing the shape

`tandemcut settings --preset vertical` (or `horizontal`, `square`; over MCP `set_settings
{"preset": "square"}`, or `width` and `height`) changes the output size. Video and image
clips stay on screen by their `framing`: video fills the frame and crops the edges, images fit
inside it. A caption or title line wider than the new frame wraps into lines of even length,
and one that fits stays as it is; a track's `max_chars` still breaks its captions at that many
characters. Default sizes
follow the output height, but a size you set in pixels (`text add --size`, `subs style --preset`,
`style_captions`) stays as it is, so a style made for vertical looks bigger in horizontal: set it
again after the change, and look at a frame with captions and titles before you render.

## Rules

- **Prefer the CLI.** Every command checks the change and logs it under your name. Use `apply`
  for several operations that belong together: they become one change, so one undo takes them all
  back. The operations and their arguments are listed in
  [the project format](https://github.com/OnurrUgur/tandemcut/blob/main/docs/project-format.md#editing-rules-for-humans-and-agents).
- **Pass `--base <rev>`**, the revision you read, on every edit. If the person changed the same
  thing since, the command exits with 3 and shows their change instead of overwriting it. Then run
  `tandemcut summary` again, plan again from what is there now, and retry with the new revision.
  The revision goes up by one for each operation, so after an `apply` of five operations it is
  five higher: take the next `--base` from what the command prints (`--json` gives `rev`).
- **Editing the JSON yourself is allowed**, as one write. Run `tandemcut validate` afterwards.
  `summary` then says the file was edited by hand; the next edit, `undo` or `redo` logs your edit
  as one change by `external`. Every hand edit is logged as `external`, the person's too, so take
  back only the `external` change logged right after your own write in this task: find its number
  with `tandemcut log` and run `tandemcut undo --rev <N>`. If you are not sure the change is
  yours, ask the person. `undo --session` never takes back a direct edit. If the person has
  unsaved changes in the app when your edit is logged, the app shows them a conflict.
- **Never touch a locked track**, with a command or in the file. `summary` marks it `(locked)`,
  and a command that changes it exits with 4. A hand edit that changes it is refused too: the
  next command exits with 4 and names the track, nothing is logged, and the file keeps the edit
  until you take that part out again. The check compares the file with `.film.tandem.last`, the
  copy of the last logged state: never delete or edit that file, since without it a hand edit is
  not checked against locks at all. The person locked it on purpose: leave it, and tell them if
  your task needs it.
- **Exit codes:** 0 done, 1 invalid input, 2 the change would make the project invalid, 3 a
  conflict (or a render already running), 4 a locked track, 5 a download or render failed, 6 a
  render was cancelled. Add `--json` to any edit for a result you can parse.
- **Undo your own mistakes** with `tandemcut undo --by agent:<your-name>`, or the whole task with
  `tandemcut undo --session <ID>`. An undo that would change a track the person has locked since
  exits with 4; leave it, and tell them. Never undo the person's changes unless they ask.
