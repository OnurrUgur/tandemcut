# TandemCut v1 plan

Target: **v0.1 in about 12 weeks**, built mostly with AI coding agents (Claude Code), one main maintainer.

The plan is ordered so that something real and showable exists early. The render engine and the agent path come first, because they prove the two claims that make TandemCut different: *light rendering* and *one project for human and agent*. The timeline app comes after, on top of a core that already works.

## Goals for v0.1

A user can:

1. Point an agent at a folder of clips and say "make a 60-second cut with subtitles and music". The agent builds a `.tandem.json` project through the CLI or MCP.
2. Open that project in the TandemCut app, see the timeline, play it, and fix things by hand (trim, move, edit a subtitle line).
3. Ask the agent for another change while the app is open, and see it appear on the timeline.
4. Render a 1080p MP4 while memory use stays flat and the machine stays usable.

Success numbers we will measure and publish (not promises yet, targets):

- Peak memory while rendering a 10-minute 1080p project: **under 500 MB**, and roughly the same for a 60-minute project.
- Render speed on an Apple Silicon laptop: **at least real time** for 1080p30 with subtitles and two video tracks.

## Week by week

Each week ends with something that runs, a short note in the repo, and ideally a clip or GIF we can post.

### Phase 1: core and render (weeks 1–4)

**Week 1: foundation**
- Cargo workspace: `tandemcut-core`, `tandemcut-render`, `tandemcut-cli`. CI on macOS, Linux, Windows (build + tests).
- Repo safety that needs code to exist: CI with `permissions: contents: read` and actions pinned to a commit SHA, the CI check required on `main`, `dependabot.yml` (cargo + github-actions), CodeQL default setup for Rust, `cargo-deny`. Release signing secrets live only in a protected `release` environment.
- Project format v0 as Rust types (serde), JSON Schema generated from them.
- `tandemcut new`, `tandemcut validate`, `tandemcut schema`.
- Confirm the licenses still marked "to confirm" below.

**Week 2: assets and decoding**
- Spike: pick the Rust FFmpeg bindings (candidates: `ffmpeg-next`, `rsmpeg`). Criteria: maintained, works with FFmpeg 7+, dynamic linking on all three OSes.
- `tandemcut add <file>` probes the file (duration, size, fps, audio) and adds it as an asset.
- Frame-accurate seek and decode of a time range.

**Week 3: first streaming render (CPU path)**
- One video track + one audio track: cut, trim, concatenate, encode to H.264/AAC MP4.
- Frames flow through a bounded queue (a few frames at most). Nothing loads the whole video.
- Memory benchmark script in the repo (`bench/`), run in CI on a sample project.

**Week 4: GPU composition + first public demo**
- wgpu compositor: several video and image tracks, scale, position, opacity.
- Frames go decode → GPU texture → compose → read back → encode, with a small ring of buffers.
- **Demo 1:** a short screen recording. Claude Code runs `tandemcut` commands to cut a talking-head clip, then renders it, with a memory graph next to it. Post it, pin it in the README.

### Phase 2: agent and content features (weeks 5–8)

**Week 5: audio**
- Audio mixing: several audio tracks, clip volume, fade in and out, track mute.
- Music track that loops or stops at the end of the video.

**Week 6: edit operations + MCP server**
- All edits as named operations in `tandemcut-core` (`add_clip`, `trim_clip`, `move_clip`, `split_clip`, `delete_clip`, `set_volume`, `add_text`, …), each with validation and an inverse for undo.
- CLI commands are thin wrappers over these operations.
- `tandemcut-mcp`: the same operations as MCP tools over stdio (official Rust MCP SDK, `rmcp`), plus `get_project`, `render_preview_frame` (returns a still image so the agent can look at its own work).

**Week 7: text layers**
- Text clips with font, size, color, outline, position, and animation presets (`fade`, `slide_up`, `pop`).
- Rendering approach: first try generating ASS events and drawing them with libass (one text renderer for both text and subtitles). Fallback if that limits us: `cosmic-text` for layout and our own GPU drawing.

**Week 8: subtitles from speech + second demo**
- `tandemcut transcribe <clip>`: whisper.cpp with word timestamps, stored as captions in the project.
- Caption styles (font, box, highlight current word) rendered with libass. Import and export `.srt` and `.ass`.
- **Demo 2:** "Claude Code edits my video" end to end over MCP: removes silences, adds subtitles and music, renders.

### Phase 3: the timeline app (weeks 9–11)

**Week 9: app shell and preview**
- Tauri v2 app, React + TypeScript frontend.
- Open a project, show tracks and clips on a read-only timeline.
- Preview: the Rust side renders frames at reduced resolution (for example 540p) and sends them to the webview. Play, pause, scrub.

**Week 10: editing on the timeline**
- Drag to move, trim handles, split at playhead, delete, snap to clips and playhead.
- Edit a subtitle line or a text layer in a side panel.
- Every UI edit goes through the same `tandemcut-core` operations as the agent. Undo / redo.

**Week 11: live sync and transitions**
- The app watches the project file. When the agent changes it, the timeline updates and highlights what changed.
- Conflict rule: see [project-format.md](project-format.md#editing-rules-for-humans-and-agents) (`rev` counter, re-read and re-apply on conflict).
- Transitions: a curated set of 10–15 gl-transitions, ported to WGSL, each with its license checked.

### Phase 4: release (week 12)

**Week 12: v0.1**
- Builds for macOS (Apple Silicon first), Linux, Windows (best effort) via GitHub Releases.
- Docs: getting started, CLI reference, MCP setup for Claude Code, format reference.
- `examples/` with two small projects and their assets.
- Launch post with the demos. Open "good first issue" tickets.

### Buffer

The plan has no spare weeks. If something slips, cut in this order: Windows builds, transitions, text animations, ASS export. Do not cut the render benchmark or the live sync: they are the reason to use TandemCut.

## Technology choices

| Area | Choice | Why |
|---|---|---|
| Core language | **Rust** | Predictable memory, no GC pauses, good GPU and FFmpeg bindings, one language from engine to CLI and MCP server. AI coding agents also handle Rust well, and the compiler catches many of their mistakes. |
| Decode / encode | **FFmpeg** (dynamic linking) | Reads almost every format and encodes with hardware encoders (VideoToolbox, NVENC, VAAPI). Writing our own is years of work. |
| GPU | **wgpu** | One API over Metal, Vulkan and DirectX 12. Composition and transitions run as shaders. |
| Subtitles and text | **libass** | The subtitle renderer used by mpv and FFmpeg. Handles fonts, styles, karaoke and animation tags. |
| Speech to text | **whisper.cpp** | Runs locally, fast on Apple Silicon (Metal), word timestamps. No cloud account needed. |
| Transitions | **gl-transitions** (selected ones) | A known collection of GLSL transitions. Each one carries its own license field, so we pick only compatible ones. |
| Agent interface | **CLI + MCP server** (`rmcp`) | The CLI works with any agent that can run a shell. MCP gives Claude Code and others typed tools and live project reads. |
| Project file | **JSON** | Every agent reads and writes JSON reliably, diffs are readable in git, a JSON Schema gives validation and editor autocomplete. Details in [project-format.md](project-format.md). |
| Desktop app | **Tauri v2 + React/TypeScript** | See below. |

### UI: Tauri vs native Rust UI

We considered three options:

- **Tauri v2 (web UI, Rust backend). Chosen.** A timeline is mostly rectangles, drag handles and panels, which HTML/CSS does well. AI agents write React fluently, so it is the fastest path for a vibe-coded project, and many more contributors know it. The app stays small because it uses the system webview, not a bundled Chromium.
  The weak point is preview: pushing frames into a webview costs time. For v1 we preview at reduced resolution, which is enough for editing. If that is not smooth, the fallback is to draw the preview with wgpu in a native child window behind a transparent area of the webview.
- **Native Rust UI (egui, iced, Slint).** Fastest preview, one language. But a polished timeline takes much longer to build, and fewer contributors and AI training examples exist. A good option later, not for a 12-week v1.
- **Electron.** Bundles Chromium, so large and memory-hungry. It works against the "doesn't lock your machine" promise.

## Licenses of what we reuse

TandemCut is dual licensed MIT OR Apache-2.0 (the Rust ecosystem convention). Everything we ship must be compatible with that.

| Library | License | Status | Notes |
|---|---|---|---|
| FFmpeg | LGPL-2.1-or-later | Checked on ffmpeg.org (Dec 2026) | Build without `--enable-gpl` and `--enable-nonfree`, link dynamically, ship the matching source and build config, credit FFmpeg. No libx264 (GPL); use hardware encoders or OpenH264. |
| libass | ISC | Checked (GitHub, latest release 0.17.5 in June 2026) | Permissive. |
| whisper.cpp | MIT | Checked (GitHub) | Model weights are downloaded separately on first use, not shipped in the repo. |
| gl-transitions | Per transition | Checked: each transition has its own `license` field | Only port transitions marked MIT or similar; keep their copyright lines. |
| rmcp (Rust MCP SDK) | To confirm | Official SDK confirmed; license to read from its LICENSE file in week 1 | |
| wgpu | To confirm (expected MIT OR Apache-2.0) | Week 1 | |
| Tauri | To confirm (expected MIT OR Apache-2.0) | Week 1 | |
| FFmpeg Rust bindings | To confirm | Week 2 spike | |

We'll add `cargo-deny` in CI so a dependency with an incompatible license fails the build.

## Risks

| Risk | Impact | What we do |
|---|---|---|
| FFmpeg packaging on three OSes | Install pain, license mistakes | macOS first. Use system or Homebrew FFmpeg for dev builds, a pinned LGPL build for releases, documented build config. |
| Preview performance inside the webview | Choppy playback | Reduced-resolution preview in v1; native preview window as fallback (see above). |
| Human and agent editing at the same moment | Lost edits | All writes go through core operations with a `rev` check; on conflict the writer re-reads and re-applies. Edits are small and frequent, so conflicts should be rare. |
| Scope creep (effects, templates, plugins) | v1 slips | Out-of-scope list in the README. Ideas go to issues labeled `after-v1`. |
| Other projects with the same idea ship first | Less attention | Ship demo 1 by week 4. Focus the pitch on the human + agent loop on one project, which is the hard part to copy. |
| GPU differences between machines | Render bugs | CPU compositing path kept as a reference; golden-frame tests compare GPU output against it. |
| Whisper model size (hundreds of MB) | Slow first run | Download on first `transcribe`, let the user pick model size, cache it. |
| One maintainer | Burnout, slow reviews | Clear issues, good first issues from week 6, keep the core small. |

## After v1 (not planned yet)

Optional Remotion plugin (render a short overlay with alpha and composite it), keyframes, color correction, effect plugins, templates, collaboration over the network.
