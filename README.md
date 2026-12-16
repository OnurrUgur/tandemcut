# TandemCut

**An open source video editor where you and your AI agent edit the same project.**

> Claude cuts my video, I open the same project on the timeline and fix it myself, and rendering doesn't lock up my Mac.

> **Status: pre-alpha.** Nothing here runs yet. This repo holds the plan and the project file format draft. Follow along, open an issue, or tell us what you would use it for.

## Why

AI agents are getting good at editing video: cutting silences, adding subtitles, placing music. But today you usually pick one of two worlds:

- **An agent pipeline** (scripts, code-based video, browser renderers). The agent can drive it, but you can't just open the result on a timeline and drag a clip two frames to the left.
- **A timeline editor.** Great for your hands, but the agent can't read or change the project in a reliable way.

And when it is time to render, many tools hold far too much in memory or run the whole video through a headless browser. Your laptop fans spin up and everything else freezes.

TandemCut joins the two worlds:

1. **One project file, two editors.** The project is a plain, human-readable JSON file. The timeline UI edits it, and the agent edits it through a CLI or an MCP server. Both see each other's changes live.
2. **Rendering that stays light.** A Rust core decodes, composes on the GPU and streams frames straight to the encoder. Memory stays flat, whether the video is 1 minute or 1 hour.
3. **Boring parts from proven libraries.** FFmpeg for decoding and encoding, libass for subtitles, whisper.cpp for speech to text, wgpu for the GPU. We spend our effort on what makes TandemCut different.

## What v1 will do

v1 is small on purpose. It covers what most short and talking-head videos need:

- Cut, trim, split and arrange clips on multiple tracks
- Subtitles, generated from speech with Whisper or imported from `.srt` / `.ass`
- Music and audio tracks with volume and fades
- Text layers with position, style and fade in / out
- Cut and fade transitions
- See and undo every change the agent made
- Render to MP4 (H.264 / AAC) in 9:16, 16:9 or 1:1

Not in v1: effects libraries, templates, color grading, keyframe curves, plugins.

## Planned architecture

```
              ┌──────────────────────┐        ┌──────────────────────┐
  you  ─────▶ │ Timeline app (GPUI)  │        │  CLI  /  MCP server  │ ◀───── AI agent
              └──────────┬───────────┘        └──────────┬───────────┘
                         │      edit operations          │
                         ▼                               ▼
              ┌─────────────────────────────────────────────────────┐
              │  tandemcut-core (Rust)                              │
              │  project model · operations · change log · undo     │
              └──────────────────────────┬──────────────────────────┘
                                         │ reads / writes
                                         ▼
                             my-video.tandem.json  (source of truth)
                                         │
                                         ▼
              ┌─────────────────────────────────────────────────────┐
              │  tandemcut-render (Rust)                            │
              │  FFmpeg decode → wgpu compose → FFmpeg encode       │
              │  frames are streamed, never buffered in full        │
              └─────────────────────────────────────────────────────┘
```

- **tandemcut-core:** the project model, validation and edit operations (add clip, trim, move, add caption…). Every editor goes through the same operations, so the UI and the agent can't produce different kinds of files.
- **tandemcut-render:** the streaming render pipeline, also used for preview.
- **tandemcut-cli:** `tandemcut new`, `add`, `trim`, `transcribe`, `render`, `validate`… Every command works on the project file, so any agent that can run a shell can use it. `tandemcut doctor` checks what your machine can do (FFmpeg and its codecs, the speech models, the cache).
- **tandemcut-mcp:** the same operations as MCP tools, for Claude Code and other MCP clients.
- **app:** the desktop timeline editor, native Rust with [GPUI](https://www.gpui.rs). Preview uses the same renderer as export.

Read more:

- [docs/v1-plan.md](docs/v1-plan.md): the 12-week plan, milestones and risks
- [docs/decisions.md](docs/decisions.md): every technical decision and why
- [docs/project-format.md](docs/project-format.md): the project file format draft
- [docs/cli.md](docs/cli.md): every `tandemcut` command, its options and exit codes
- [docs/mcp-setup.md](docs/mcp-setup.md): connect Claude Code over MCP, the folder layout and five example prompts

## Roadmap (summary)

| Weeks | Milestone |
|---|---|
| 1–4 | Project format, CLI, streaming render, Whisper subtitles. **[Demo 1](https://github.com/OnurrUgur/tandemcut/milestone/1):** an agent cuts a video from the CLI, adds subtitles from speech, and it renders with flat memory. |
| 5–8 | Multi-track GPU composition, audio mixing, MCP server, text, undo. **[Demo 2](https://github.com/OnurrUgur/tandemcut/milestone/2):** Claude Code edits a video end to end over MCP. |
| 9–12 | Timeline app: preview, editing, live sync with agent edits, installable build. **[v0.1](https://github.com/OnurrUgur/tandemcut/milestone/3)**. |

## Contributing

It is very early. The most useful things right now:

- Comment on the [project format](docs/project-format.md). It is the contract between humans and agents, and it is the hardest thing to change later.
- Open an issue with a video you would want to edit this way, and what the agent should do.
- Watch or star the repo to follow progress.

All planned work is in [issues](https://github.com/OnurrUgur/tandemcut/issues), grouped by milestone. Look for [good first issue](https://github.com/OnurrUgur/tandemcut/labels/good%20first%20issue) and read [CONTRIBUTING.md](CONTRIBUTING.md) before you start.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

Third-party libraries keep their own licenses. FFmpeg in particular is LGPL-2.1-or-later and will be linked dynamically, built without GPL or non-free parts; H.264 is encoded with the system's hardware encoder. See [docs/v1-plan.md](docs/v1-plan.md#licenses-of-what-we-reuse).
