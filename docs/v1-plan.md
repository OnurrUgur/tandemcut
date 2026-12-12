# TandemCut v1 plan

Target: **v0.1 in about 12 weeks** (from 14 December 2026), built mostly with AI coding agents, one main maintainer.

The plan is ordered so that something real and showable exists early. The render engine and the agent path come first, because they prove the two claims that make TandemCut different: *light rendering* and *one project for human and agent*. The timeline app comes after, on top of a core that already works. Two risky questions are answered by spikes in the first two weeks: can the native app show a smooth preview with audio in sync, and are Whisper's word timestamps good enough.

The technical choices and their reasons are in [decisions.md](decisions.md). Every piece of work below is a GitHub issue in one of three milestones:

| Milestone | Around | What it proves |
|---|---|---|
| [Demo 1](https://github.com/OnurrUgur/tandemcut/milestone/1) | week 4 (8 Jan 2027) | An agent cuts a talking-head video from the CLI, adds automatic subtitles from speech, and renders while memory stays flat. |
| [Demo 2](https://github.com/OnurrUgur/tandemcut/milestone/2) | week 8 (5 Feb 2027) | Claude Code edits a video end to end over MCP: tracks, music, text, fades, aspect ratios, undo. |
| [v0.1](https://github.com/OnurrUgur/tandemcut/milestone/3) | week 12 (5 Mar 2027) | The timeline app and the agent edit the same project live. Installable macOS build. |

## Goals for v0.1

A user can:

1. Point an agent at a folder of clips and say "make a 60-second cut with subtitles and music". The agent builds a `.tandem.json` project through the CLI or MCP.
2. Open that project in the TandemCut app, see the timeline, play it, and fix things by hand (trim, move, edit a subtitle line).
3. Ask the agent for another change while the app is open, and see it appear on the timeline. See what the agent changed, and undo it.
4. Render a 1080p MP4 in 9:16, 16:9 or 1:1 while memory use stays flat and the machine stays usable.
5. Do all of this within 10 minutes of downloading TandemCut.

Success numbers we will measure and publish (targets, not promises yet):

- Peak memory while rendering a 10-minute 1080p project: **under 500 MB**, and roughly the same for a 60-minute project.
- Render speed on an Apple Silicon laptop: **at least real time** for 1080p30 with subtitles and two video tracks.
- Peak memory compared with CapCut and Remotion on the same project and machine, method published with the numbers.

## Week by week

Each week ends with something that runs, a short note in the repo, and ideally a clip or GIF we can post.

### Demo 1: core, CLI and subtitles (weeks 1–4)

| Week | Work |
|---|---|
| 1 | Cargo workspace and CI. Project format v0.1 as Rust types with JSON Schema; `new`, `validate`, `schema`. **Spike:** native preview with GPUI, wgpu and `cpal` (pass/fail numbers in D6). |
| 2 | FFmpeg setup (Homebrew for development, a pinned LGPL build for releases). `add` probes media. Frame-accurate decoding. **Spike:** Whisper word timestamps on real clips. Edit operations, operation log and file lock (D7). |
| 3 | First streaming render: one video track plus its audio, cut and trim, H.264/AAC through VideoToolbox, bounded queues, low-priority threads. Memory benchmark in CI. CLI edit commands. `transcribe` with whisper.cpp. |
| 4 | libass bindings and captions burned into the render. `.srt` import and export. `summary` and `frame` so an agent can check its work without rendering. Render jobs with progress. Agent guide. **Demo 1 recording.** |

### Demo 2: agent over MCP, full v1 features (weeks 5–8)

| Week | Work |
|---|---|
| 5 | wgpu compositor: several video and image tracks, position, scale, opacity. Audio mixer: several tracks, volume, fades. |
| 6 | MCP server with every operation as a tool, plus `preview_frame` and `summary`. Undo and history from the log (`undo --by agent`). Direct JSON edits detected and logged. |
| 7 | Text layers. Fades between clips and to black. Aspect ratio presets (9:16, 16:9, 1:1) with a reframe rule. Render over MCP with progress. |
| 8 | Caption styles (highlight the current word). Claude Code setup guide. **Demo 2 recording.** |

### v0.1: the timeline app and live sync (weeks 9–12)

| Week | Work |
|---|---|
| 9 | App shell in GPUI: open a project, draw tracks and clips. Preview playback with audio as master clock, play, pause, scrub. |
| 10 | Timeline editing (move, trim, split, delete, snap) through the same operations as the agent. Inspector for text, captions, volume. Import media. |
| 11 | Live sync: watch the file, reload, highlight changed clips, show conflicts, list agent changes with undo. Export from the app. Signing and packaging. |
| 12 | Getting started guide, examples, benchmark comparison, README with demos, good first issues. **v0.1 release.** |

### Buffer

The plan has no spare weeks. If something slips, cut in this order: Windows and Linux builds, word-highlight captions, `.ass` export, fade to black. Do not cut the render benchmark, the operation log or live sync: they are the reason to use TandemCut.

## Licenses of what we reuse

TandemCut is dual licensed MIT OR Apache-2.0. Everything we ship must be compatible with that (policy in [decisions.md](decisions.md#d12-licenses-we-accept), enforced by `cargo-deny` in CI).

| Library | License | Notes |
|---|---|---|
| FFmpeg 9.x | LGPL-2.1-or-later | Built without `--enable-gpl` and `--enable-nonfree`, linked dynamically, source and build config shipped, FFmpeg credited. No libx264 and no bundled OpenH264: H.264 through VideoToolbox on macOS. |
| `ffmpeg-next` | WTFPL | Maintenance-only upstream; we patch small gaps. |
| wgpu | MIT OR Apache-2.0 | |
| GPUI | Apache-2.0 | Version pinned. |
| `cpal` | Apache-2.0 | |
| libass | ISC | Our own bindings. Its dependencies: FriBidi (LGPL, dynamic) and FreeType (FTL, attribution). |
| whisper.cpp | MIT | Model weights downloaded on first use, never in the repo. `whisper-rs` (Unlicense) as a starting point. |
| `rmcp` | Apache-2.0 | Official Rust MCP SDK. |

## Risks

| Risk | Impact | What we do |
|---|---|---|
| Native preview not smooth, or A/V out of sync | The app feels broken | Spike in weeks 1–2 with pass/fail numbers. Fallback: egui. |
| GPUI's API changes | Rework | Pin the version, keep UI code in its own crate. |
| Whisper word timestamps are rough | Weak subtitles in Demo 1 | Spike in week 2; sentence-level captions still work; forced alignment later. |
| FFmpeg packaging and licenses | Install pain, license mistakes | macOS first, Homebrew for development, a pinned LGPL build for releases, documented build config. |
| Human and agent editing at the same moment | Lost work | Operation log with preconditions: stale edits become visible conflicts (D7). |
| Close competitors (OpenCut, Diffusion Studio, OpenChatCut) | Less attention | Ship Demo 1 by week 4. Lead with what they don't do: one plain JSON file, attributed and undoable agent changes, visible conflicts, a light renderer, permissive license. |
| GPU differences between machines | Render bugs | CPU path kept as a reference; golden-frame tests compare GPU output against it. |
| Scope creep (effects, templates, plugins) | v1 slips | Out-of-scope list in the README. Ideas go to issues labeled `after-v1`. Plugin API decided later. |
| One maintainer | Burnout, slow reviews | Detailed issues, good first issues from week 2, a small core. |

## After v1 (not planned yet)

Plugin API, keyframes, color correction, more transitions and effects, templates, collaboration over the network, Windows and Linux as first-class platforms.
