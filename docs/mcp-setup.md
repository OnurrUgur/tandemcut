# MCP setup

How to connect Claude Code to TandemCut over MCP, where the files go, and what to ask. The agent
then edits the project with typed tools and sees frames of the edit as pictures. For the CLI
workflow and the cutting rules, read the [agent guide](agent-guide.md).

## Install

Build the `tandemcut` command from source. It needs FFmpeg, pkg-config, cmake and libass, as in
[AGENTS.md](../AGENTS.md#build-and-test):

```sh
brew install ffmpeg pkg-config cmake libass
git clone https://github.com/OnurrUgur/tandemcut.git
cd tandemcut
cargo install --locked --path crates/tandemcut-cli
tandemcut --version
```

`cargo install` puts `tandemcut` in `~/.cargo/bin`. That folder must be on your PATH, or Claude
Code cannot start the server.

> **Homebrew: not yet.** The Homebrew cask comes with the signed macOS build
> ([#40](https://github.com/OnurrUgur/tandemcut/issues/40)). This section will give its `brew`
> command then. Until it ships, build from source as above.

## Connect

In your video's folder, add the server and start Claude Code:

```sh
cd ~/Videos/my-video
claude mcp add tandemcut -- tandemcut mcp
claude
```

Claude Code starts `tandemcut mcp` in the folder you start `claude` in. That folder is the
server's folder: the agent creates projects there, reaches media only inside it, and renders
there. Run `claude mcp list` to see that the server connects, or `/mcp` inside Claude Code.

The server works on the only `*.tandem.json` in its folder. With none, the agent makes one with
`new_project`. With several, it picks one with `open_project`, or you fix one for it:

- **`--project <file>`:** the folder holds more than one project, and you want the agent to start
  on one. It is the default the agent works on; it can still switch with `open_project`.
  Example: `claude mcp add tandemcut -- tandemcut mcp --project talk.tandem.json`. A project
  outside the server's folder lets in none of the media next to it; add its folder with
  `--allow-media` too, and expect the agent to name a render output inside the server's folder:
  the default output, next to the project, is refused.
- **`--allow-media <folder>`:** the agent may also read media from a folder outside the server's
  folder, such as a shared music library. Repeat it for more folders. Give an absolute path; each
  folder allows everything under it. Renders still go only to the server's folder. Example:
  `claude mcp add tandemcut -- tandemcut mcp --allow-media ~/Music/library`.

Leave both out when your footage, music and project sit in one folder. That is the safest
setup: the server then reaches nothing else on your disk.

A few more things you can set when you add the server:

- **Where it applies:** without `--scope`, the server is added for the folder you run
  `claude mcp add` in, and only for you. `--scope user` adds it for every folder you start
  `claude` in. `--scope project` writes it to
  `.mcp.json` in the folder, so whoever opens the folder gets the same setup.
- **Your agent's name in the log:** changes are logged as `agent:` plus the name Claude Code
  reports to the server. To choose the name yourself:
  `claude mcp add tandemcut -e TANDEMCUT_ACTOR=agent:claude -- tandemcut mcp`.
- **A change of options:** run `claude mcp remove tandemcut`, then add it again.

## Folder layout

Keep everything for one video in one folder and start `claude` there:

```text
my-video/
  media/
    talk.mp4               your footage
    music.mp3              your music
  talk.tandem.json         the project
  talk.tandem.log.jsonl    the change log: who changed what; undo reads it
  .talk.tandem.last        a copy of the last logged state; never edit or delete it
  .talk.tandem.lock        taken while a tool writes the project; stays as an empty file
  .talk.tandem.turn        taken while a tool waits for the lock; stays as an empty file
  .talk.tandem.jobs/       render and transcribe jobs, with their output
  talk.mp4                 a render, when the agent names no other output
```

- Media paths in the project are relative to the project file, so you can move the whole folder.
  Media from an `--allow-media` folder is stored as a path out of it (`../…`), so move that folder
  along, or keep it where it is.
- Leave the lock and turn files alone: they stay as empty files, and the next tool takes them
  again.
- A render first writes a hidden `.<output>.part-…` file next to its output, and renames it at
  the end. A write of the project or its `.last` copy briefly makes a hidden `…tmp-…` file next
  to it.
- **Preview copies** ([D17](decisions.md#d17-preview-copies-for-sources-with-sparse-keyframes))
  are not in your folder. A video with keyframes far apart (screen recordings, some phone video)
  gets a copy in the user cache folder, `~/Library/Caches/tandemcut/preview/` on macOS
  (`~/.cache/tandemcut/preview/` on Linux, or `preview/` in `TANDEMCUT_CACHE_DIR` when you set
  it). The speech models sit next to it in `models/`. Deleting `preview/` is always safe.

If you keep the folder in git, commit the project, its log and `.talk.tandem.last` together:
undo needs the log, and the check of locked tracks needs the `.last` copy. Ignore the working
state:

```gitignore
.*.tandem.lock
.*.tandem.turn
.*.tandem.jobs/
.*.tmp-*
.*.part-*
```

Big media and renders usually stay out of git too; that is up to you.

## Five example prompts

From simple to full. Each says which tools the agent will use. You don't name the tools; the
agent picks them.

### 1. A cut

> Make a landscape project from media/talk.mp4 and cut it to the part from 0:04 to 0:20.

A new project is vertical (1080×1920) unless you ask for another shape. The agent creates the
project, adds a video track and the file, trims the clip and looks at the first frame.

Tools: `new_project`, `add_track`, `add_media`, `summary`, `trim_clip`, `preview_frame`.

### 2. Captions

> Add English subtitles: large white capitals, the spoken word in yellow.

The agent transcribes the speech on this computer, waits for the job, styles the subtitle track
and checks a frame. The first transcription downloads the speech models (about 190 MB) and takes
minutes.

Tools: `summary`, `transcribe`, `transcribe_status`, `style_captions`, `preview_frame`.

`style_captions` gives the track one of the named looks (`clean`, `bold-highlight`, `boxed`), the
same as `tandemcut subs style`; for anything else the agent writes the style with `set_track`.

### 3. A vertical short with music

> Make a 30-second vertical short of the best parts of media/talk.mp4, with subtitles, and
> media/music.mp3 underneath at 20% that fades out over the last 2 seconds. Render it as
> short.mp4.

The agent makes a vertical project, transcribes, reads the word times, and writes the cut as one
change: the kept parts back to back, the captions at their new times, and the music clip with
its volume and fade. Then it checks a contact sheet and renders.

Tools: `new_project`, `add_track`, `add_media`, `transcribe`, `transcribe_status`,
`get_project`, `apply_batch`, `contact_sheet`, `render_start`, `render_status`.

A client with MCP task support (Claude Code in the terminal) may call `render` instead of
`render_start`, and you see the progress. Landscape footage fills the vertical frame and is
cropped at the sides; ask for `fit` framing to see it whole with bars.

### 4. A look at the edit

> Show me a contact sheet of the edit.

The agent returns a dozen frames from across the edit in one picture, each with its time; Claude
Code shows it in the chat. Ask for one frame at a time for a closer look.

Tools: `contact_sheet`, `preview_frame`.

### 5. Taking it back

> Undo what you did.

One connection is one session: `undo {"session": "this"}` takes back everything the agent
changed since Claude Code started the server, transcriptions included, in one step. After a
restart the connection is new, so the agent reads `history`, which lists the changes under the
ID of the session that made them, and passes that ID: `undo {"session": "<ID>"}`. Reading
`history` is enough for an undo; an edit still needs `summary`. It takes back your own changes
only when you ask. If you changed the same thing since, nothing changes and it tells you (see
`CONFLICT` below).

Tools: `history`, `undo`.

## What the agent can't do yet

- **Rendering off macOS.** The render encodes with VideoToolbox, so it works on a Mac only;
  elsewhere a render fails with `RENDER_FAILED`:
  [#41](https://github.com/OnurrUgur/tandemcut/issues/41).
- **Watching the agent live in the app.** The timeline app is not ready:
  [#34](https://github.com/OnurrUgur/tandemcut/issues/34),
  [#38](https://github.com/OnurrUgur/tandemcut/issues/38).
- **Fast frames from screen recordings at once.** Until a source's preview copy is ready, a frame
  far from a keyframe can take a second or two:
  [#113](https://github.com/OnurrUgur/tandemcut/issues/113).
- **HEIC photos** show only one tile: [#107](https://github.com/OnurrUgur/tandemcut/issues/107).
  **Damage in HEVC video** (iPhone video) is found only in files that carry an MD5 picture
  hash after each frame (x265's `hash=1`), which most cameras do not write; FFmpeg's HEVC
  decoder gives no other sign ([#131](https://github.com/OnurrUgur/tandemcut/issues/131)).
- **The whole Demo 2 scenario** has not been run end to end yet:
  [#125](https://github.com/OnurrUgur/tandemcut/issues/125).

## Troubleshooting

A failed tool call comes back as a tool error with a code. The agent usually handles these
itself; this is what they mean when you see them.

- **`READ_FIRST`**: "read the project first with summary, get_project or open_project; then edit
  with the rev it shows as base, or undo or redo". The agent tried to edit before it read the
  project over this connection, so it cannot know what it would change. It should call `summary`
  and try again. An undo or redo says "read the project or its changes first with history,
  summary, get_project or open_project; then undo or redo": for those, `history` is enough.
  Nothing was changed.
- **`CONFLICT`**: "CONFLICT: what this edit touches changed since your revision.", followed by
  what the file has now and who changed it, and "Nothing was changed." Someone, you in the app or
  another tool, changed the same thing after the agent read it. The agent should read the project
  again and decide again with your change in mind, never repeat its edit over yours. When it
  says you saved the file from an older revision, reload the file in your editor and make your
  edit again.
- **`TRANSCRIBE_BUSY`**: "job … is already transcribing this project …: one transcription per
  project at a time", or "another transcription of this project is running
  (`tandemcut transcribe` from a terminal)". Each transcription loads its own speech model, so one runs per
  project. Wait for the running one to end (`transcribe_status` follows a job); to do several
  clips, the agent gives `transcribe` a whole track in one job.
- **`BAD_INPUT` for a path outside the folder**: "… is not inside the folder the server runs in
  (…) or a folder allowed with --allow-media: the agent reaches no other files." The agent named
  a file, or the project names an asset, outside the server's folder; links and `..` are
  followed before the check. Move or copy the file into the folder, or add the server again with
  `tandemcut mcp --allow-media <folder>`. A render's output must be in the server's folder
  itself: an `--allow-media` folder is for reading only.
- **The server does not connect**: check that `tandemcut --version` runs in a new terminal. If
  `tandemcut` is not on your PATH, give its full path:
  `claude mcp add tandemcut -- ~/.cargo/bin/tandemcut mcp`.
