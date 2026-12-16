# Technical decisions

Every important technical choice, with the reason and what would make us change it. Newest changes are noted with a date. Status is **Proposed** until the product owner approves it, then **Accepted**. All decisions below were accepted on 2026-12-12, unless the table gives another status or date. Facts (versions, licenses) were checked on 2026-12-12; sources are listed at the end.

Where this file and [v1-plan.md](v1-plan.md) or the README disagree (UI framework, sync rule, transitions, OpenH264), this file wins. Work items for every decision are GitHub issues, grouped by milestone.

| # | Area | Decision | Status |
|---|---|---|---|
| D1 | Language | Rust for engine, CLI and MCP server | Accepted |
| D2 | Decode / encode | FFmpeg 9.x, LGPL build, dynamic, through `ffmpeg-next` | Accepted |
| D3 | Composition | wgpu; FFmpeg filtergraph render as Demo 1 insurance only | Accepted |
| D4 | Text and subtitles | libass with our own bindings | Accepted |
| D5 | Speech to text | whisper.cpp through `whisper-rs` 0.16, behind our own thin crate; `small`, DTW word times, our own VAD step | Accepted; spike passed on synthetic speech, real recordings pending |
| D6 | Desktop app and preview | Native Rust app with GPUI; same renderer for preview and export; audio clock in Rust | Accepted; spike passed, go (2026-12-15) |
| D7 | Sync between app and agent | `rev` + content hash + operation log with preconditions | Accepted |
| D8 | Undo of agent changes | From the operation log, works across processes | Accepted |
| D9 | Agent interface | CLI + MCP (`rmcp`), preview frame tool, render jobs with progress | Accepted |
| D10 | Keeping the machine usable | Bounded queues, low-priority render threads, hardware encoder | Accepted |
| D11 | v1 scope details | Transitions: cut and fade only. Plugin API: open | Accepted; plugin API still open |
| D12 | Licenses we accept | Permissive only; LGPL only as dynamically linked C libraries | Accepted |
| D13 | Distribution | Signed and notarized macOS app, Homebrew cask | Accepted; signing identity decided in week 11 |
| D14 | Positioning | Our own editor, not a contribution to OpenCut; see Landscape | Accepted |
| D15 | Demo 1 contents | Agent cuts from the CLI, **automatic subtitles from speech**, low-memory render | Accepted |
| D16 | Canonical file layout | Tools always write the project file in one fixed layout | Proposed (2026-12-12) |
| D17 | Fast frames from sparse keyframes | Previews read a cached copy with a keyframe every 0.5 s; renders read the source | Accepted (Onur, 2026-12-15) |
| D18 | Text layers | One ASS event per text clip, drawn by libass with the captions; centered, white, 1/20 of the height, 0.3 s fades | Accepted (2026-12-15) |
| D19 | Fades and cross-fades in the picture | Opacity on a straight line on the frame clock; a transition is one cross-fade over what is below, on both engines | Accepted (2026-12-15) |
| D20 | Audio timing | Audio follows its timestamps: silence for a gap, the overlap dropped, only where an offset persists, with 3 ms fades | Accepted (2026-12-16) |
| D21 | Damage in HEVC | Found by the decoded picture hash where a file has one; a frame that fails it is noted | Accepted (2026-12-16) |

---

## D1. Rust for engine, CLI and MCP server

**Decision.** One Cargo workspace: `tandemcut-core` (project model, operations, log), `tandemcut-render`, `tandemcut-cli`, `tandemcut-mcp`, and the app.

**Why.** Predictable memory with no garbage collector, which the render promise depends on. The best FFmpeg and GPU bindings of any non-C++ language. One language from engine to agent interface. AI coding agents write Rust well, and the compiler catches many of their mistakes.

**Would change it.** Nothing expected.

## D2. FFmpeg for decode and encode

**Decision.** FFmpeg 9.x, built **without** `--enable-gpl` and `--enable-nonfree`, linked dynamically, bound through `ffmpeg-next` 9.1. Encoders:

- macOS: `h264_videotoolbox` (hardware) and AAC through FFmpeg's native `aac` or `aac_at`.
- Windows / Linux (later): `h264_mf`, NVENC, QSV or VAAPI.
- **Not** OpenH264. Cisco's patent cover applies only to its own binary, downloaded separately at the user's choice, with attribution. We cannot bundle it.

**Why.** FFmpeg reads almost every format and gives us hardware encoders. `ffmpeg-next` is the only binding with an FFmpeg 9 release (Nov 2026). It is in maintenance-only mode, so we expect to patch small gaps ourselves. Its license is WTFPL, which is permissive.

**Alternatives.**

- **GStreamer + GES** (`gstreamer-rs`, MIT/Apache bindings). It has clock, seek and audio sync built in, which is its big advantage. Against it: a 100 MB+ framework on macOS, per-plugin GPL auditing, GObject-heavy code that AI agents write poorly, and GES's long history of edge-case bugs (Pitivi). **Fallback** if our own preview clock fails by week 8.
- **MLT** (Kdenlive, Shotcut). No maintained Rust bindings, several GPL modules.
- **Young Rust engines** (`avio`, created March 2026). Reference only.

## D3. GPU composition with wgpu

**Decision.** wgpu 31 (MIT OR Apache-2.0) composes all tracks, text and fades. Frames flow decode → GPU → read back → encode through a queue of a few frames.

As **insurance for Demo 1 only**, the CLI can compile a simple project to an FFmpeg filtergraph and render with it. We delete that path once the wgpu render produces the same frames.

**Why.** One renderer for preview and export, so what you see is what you get. Metal on macOS, Vulkan and DirectX 12 later.

**The CPU reference and its blend rule (#22, 2026-12-15).** The CPU render composes every video track and stays the reference the wgpu path is tested against: same frames to PSNR ≥ 40 dB. The rule both follow, exactly (formulas in `crates/tandemcut-render/src/compose.rs`):

- **Colour.** Blend in gamma-encoded BT.709 Y'CbCr, limited range: the output's own code values, as floats. That is the same as blending in gamma-encoded R'G'B' (one is an affine map of the other), sample by sample: with 4:2:0, chroma blends with the alpha at the block's centre. Not linear light: it is what editors do by default and what libass does for our captions, and it needs no transfer functions or wide intermediates, so two paths can follow it closely. Video comes as NV12 in limited range (FFmpeg turns a full-range source into it when it decodes; the source's matrix is used as it is, as before). Images come as full-range RGBA, keep their alpha, and are turned into Y'CbCr with the BT.709 matrix after sampling.
- **Where and how.** Luma at each pixel's centre, chroma at the centre of each 2 × 2 block, each from its own bilinear sample, clamped to the edge (images premultiplied before filtering). Placement: framing, then `scale` about the centre, `rotation` clockwise, centre at `x`, `y`. A layer's edge ramps over one sample, centred on the edge.
- **Chroma siting.** For now chroma is taken as sited at the centre of its 2 × 2 block, in every source and in the output. H.264 and HEVC sources are usually left-sited, so a transformed layer's chroma lands a quarter pixel off; the GPU path (`compose.wgsl`) does the same, on purpose. Honouring the source's chroma location can come later, in both paths at once.
- **Blend.** Premultiplied "over", first video track at the bottom, on the background colour (two clips of one track that cross-fade blend as one step, D19); round to the nearest code value, clamp to 0 to 255. Captions go on top. Both paths blend in `f32` planes, so a value within about 10⁻⁵ of an exact .5 tie may round either way. On the CPU an image is made ready once while it shows: premultiplied Y'CbCr as 16-bit fixed point in steps of 1/256 of a code value, and its alpha exactly (8 bytes a texel, 98 MB for a 12-megapixel photo), so where an image shows, a CPU value within 1/512 of a tie may round either way. The GPU makes no such image: it samples the image's own 8-bit RGBA texels and turns them into Y'CbCr in `f32` (below). Neither path needs to match the other there; the PSNR bound covers it.
- **Memory and speed (2026-12-15, #136 review).** An image made ready is kept only while it shows, once for the same pixels however many tracks show them, and let go on the first frame that composes no layers (the background alone, or the single-clip fast path below); the GPU engine lets go of its layer textures, and the decoded frames they were uploaded from, on the same frames. On the CPU, a layer that is not turned (or turned a half turn) has its bilinear taps, weights and edge coverage worked out per output column and per row once for its geometry, not at every sample, and a frame's rows are split into up to `min(4, cores / 2)` bands (D10), so compose adds up to that many threads less one, on top of the decode and encode stages', each at the render's priority. On both engines, an image track that no layer shows lets its decoded image go at once; a video track keeps its decoder, which is smaller. An image is decoded once while any track shows it (#137): a track that starts showing a file another track holds, or held until this frame, takes the same decoded frame, whichever track starts first, and an image's decoder goes as soon as its one frame is out, with the copy FFmpeg keeps in it. An image shows its file's first frame whatever the time, so a file with more frames given as `kind: image` (a hand-edited animated GIF) is still and the same in a render, in a frame on its own and on every track. The memory macOS keeps for freed large blocks is #137's other half, measured on the Mac. Neither changes a bit of the CPU's output, which tests check against the rule computed sample by sample.
- **Fast path.** On either engine, a frame whose only layer is a video clip with no transform and opacity 1 is scaled in NV12 by swscale on the CPU and not blended, as before #22, only when swscale puts the picture exactly where the rule does: the frame is already the output's size, or the part shown and where it lands come out whole and even with no rounding (1280 × 720 or 3840 × 2160 on 1920 × 1080). So a single-track render of those is unchanged. Any other lone frame (a phone clip held upright, 4:3 filled into 16:9, an odd size) is composed, because swscale's even-pixel rounding would shift it by up to a few pixels, and the picture would jump when a logo comes in. A frame that switches between the two paths still keeps its place, but its scaling filter changes (bicubic in swscale, bilinear in the rule: about 44 dB apart); at the output's own size both paths give the same picture. Both engines decide with the same test (`framer_places_exactly` in `compose.rs`), so every frame the GPU composes is one the CPU would compose too. Tracks under a `fill` video with no transform and opacity 1 are not decoded there.

**The wgpu compositor (#22, 2026-12-15).** `render --engine gpu|cpu`; the default is the GPU when the computer has a hardware adapter and every frame and picture of the render fits in it, else the CPU with a one-line note (a software adapter such as lavapipe is no faster than the CPU path, so the default leaves it alone). The sizes are read from the files before anything is decoded, so a picture too large for a texture (an image wider than 16,384 pixels on an M1) moves the default render to the CPU, and fails `--engine gpu` at once, not at its first frame. Stills (`frame`, `contact-sheet`, MCP previews) always compose on the CPU: one frame gains nothing from the GPU, and the MCP server would keep a GPU device open for them. How it works (`crates/tandemcut-render/src/gpu.rs`, `compose.wgsl`):

- **Same rule, in compute shaders.** NV12 frames go up as two integer textures (luma, chroma), images as one `Rgba8Uint` texture of their own 8-bit texels; the shaders read raw texels and do the bilinear sampling, premultiplying, turn into Y'CbCr and blending of the CPU rule themselves, in `f32`, then round and pack NV12 bytes on the GPU. Hardware filtering is not used: its weights are coarser and it cannot premultiply before mixing. Textures are kept from frame to frame in slots matched to the layers by the picture they hold (not by draw position: the compositor does not see tracks, and a transition shows two layers of one track), so a picture that shows again is not uploaded again, even when a layer below it has gone, until a frame without layers lets them go (above) (#140). Only 1.5 bytes a pixel come back, through a ring of 3 staging buffers mapped asynchronously, so up to three frames are on the GPU while the encoder takes the oldest.
- **Failures end the render, never the process (#140).** wgpu's own handler panics on an error no error scope caught, so the compositor sets its own and a device-lost callback; what they report comes back as an error naming the GPU at the next frame submitted or taken. A frame waits at most 10 s to come back, so a GPU that hangs ends the job with an error a cancel did not need to reach. The engine is chosen on the adapter alone, its limits being those of the device the compositor asks for, so `render --detach` starts no GPU device in the process that only starts the job; the device starts in the process that renders, which chooses the engine when none was asked for and records it in the job, and an adapter whose device does not start leaves that render to the CPU, with why. A device lost inside wgpu's wait (wgpu 31 panics there on Vulkan and DX12) also ends the render with an error. A file whose size reads as 0 a side (words saved as `.png`) is left to fail as it is decoded, as on the CPU, not refused as a picture too large.
- **What stays on the CPU, on both engines.** The single-clip fast path (where the rule above takes it), the background alone, and the captions and titles (D18): libass bitmaps are blended onto the frame after it comes back, as before, so both engines draw captions exactly the same. Moving captions to the GPU is left for when the preview needs it. The CPU engine's taps and row threads are its own: the GPU engine composes on the GPU and does not use them.
- **Tests.** Golden frames composed on both engines must reach PSNR ≥ 40 dB on each plane (not bit equality: the CPU's 16-bit images and `f64` geometry, the GPU's 8-bit texels and `f32` geometry, may round a sample differently). They skip where wgpu finds no adapter; CI runs them on Linux with Mesa's lavapipe (Vulkan on the CPU), because macOS runners may have no Metal device. wgpu's noop backend checks the API use, and naga the shaders, without a GPU.
- **Dependencies.** wgpu 31 with only the `metal`, `vulkan`, `dx12` and `wgsl` features (no GLES, no WebGPU); naga for the shader test. No new licenses.

## D4. libass for text and subtitles

**Decision.** libass 0.17.5 (ISC) draws subtitles and text layers. We write our own small `bindgen` bindings: the only Rust crate (`libass` 0.2) was last released in 2020.

**Note.** libass's dependency chain is not all permissive: FriBidi is LGPL (link dynamically), FreeType needs attribution. Both go into the license notice.

**Why.** One text renderer for both captions and titles, with styles and karaoke-style word highlight.

## D5. whisper.cpp for automatic subtitles

**Decision.** whisper.cpp (MIT, Metal on Apple Silicon) through `whisper-rs` 0.16 (Unlicense), which bundles whisper.cpp 1.8.3. Our own thin crate wraps it, so the rest of the code never sees `whisper-rs`. Models are downloaded on first use, never shipped in the repo. (Updated after the spike below; the first plan was our own bindings to 1.9.6.)

**Risk.** Word-level timestamps are still marked "experimental" upstream. We test them in week 2 on real talking-head clips. If they are not good enough, we align words with a separate forced-alignment step later; sentence-level captions still work.

**Spike (2026-12-12, #11, [report](spikes/whisper.md)).** On synthetic speech in English and Turkish, `small` passes all three criteria with DTW word times and a fixed offset of about 150 ms: a median word-start error of 54–65 ms and a p90 of 96–166 ms, at 0.08–0.13× real time and under 600 MB. Plain token timestamps miss the 120 ms target. So:

- **The crate wraps `whisper-rs` 0.16**, which bundles whisper.cpp 1.8.3. It has the VAD and DTW calls we need, and DTW timing measured the same on 1.8.3, 1.8.4 and 1.9.6. We write no bindings of our own unless `whisper-rs` falls behind on something we need.
- **We run VAD ourselves** (`WhisperVadContext`) and transcribe each speech block on its own. whisper.cpp's built-in VAD is ignored by `whisper-rs` (it calls `whisper_full_with_state`, which skips VAD), and it doesn't map DTW times back.
- **Not a `whisper-cli` sidecar:** one more binary to sign and ship, and no clean progress or cancel.

The check on the maintainer's real recordings is still open on #11; it sets the final DTW offsets.

**Note (2026-12-13, #81).** Models are downloaded with the system `curl`, not an HTTP crate: it ships with macOS, adds no dependency, and the download code only sees a `Source` trait, so moving to a crate later is a small change. This does not change the decision above.

## D6. Desktop app and preview

**Decision (2026-12-12, product owner).** A native Rust app built with **GPUI**, Zed's UI framework (standalone on crates.io since 9 Dec 2026, Apache-2.0, with accessibility through AccessKit). This replaces Tauri + React from the first plan.

How preview works:

- **One renderer.** The preview uses the same wgpu renderer as export, so what you see is what you export.
- **No copies through a webview.** The composed frame goes straight to the screen as a GPU texture (`gpui_interop`, or GPUI's own surface API). If that interop does not work, a 540p frame copied through the CPU is still cheap (0.78 MB).
- **Audio** is mixed in Rust and played with `cpal`. The audio clock is the master; video drops or repeats frames to follow it.
- **Scrubbing** asks the renderer for an exact frame number. Latest request wins.

**Why.**

1. **Lighter app and preview.** No WebKit process and no frame transport between processes. Cap, the closest open-source reference, moved its editor from Tauri to GPUI in autumn 2026 and reported playback CPU going from 77% to 18% and memory from 3.7 GB to 440 MB (their own numbers, which also include their own code changes).
2. **One language.** Engine, CLI, MCP server and app are all Rust. Contributors use AI coding agents too, and the compiler catches many of their mistakes.
3. Note: **export memory does not depend on this choice.** Export runs in the Rust engine either way. The gain is in the app and the preview.

**Costs we accept.** GPUI's API still changes between releases and it has fewer examples than React. We pin its version and keep the UI code in its own crate.

**Spike (weeks 1–2, 2–3 days).** GPUI window; FFmpeg decodes a 10-minute 1080p clip; wgpu composes two layers; frame shown in GPUI; `cpal` audio; a clap-and-flash test clip. Pass on an M1-class Mac:

- under 1% dropped frames over 60 seconds at 540p (and try 1080p),
- audio and video within ±1 frame (33 ms),
- scrub, click to correct frame on screen: p95 under 120 ms,
- CPU under 35% (the app's own process: see the result below), memory under 600 MB,
- cold start under 1 second.

**Result (2026-12-15): go with GPUI.** The spike ([docs/spikes/preview.md](spikes/preview.md)) met every target at 540p, and 1080p behaved the same. CPU met its target only when counted for the app alone. The app's own process used 24–30% of one core at every render rate. Adding WindowServer and coreaudiod (macOS's screen and sound) gave about 44% at 30 Hz, 58% at 60 Hz and 73% at 120 Hz. By that count FFmpeg's own player, `ffplay`, used 72% for the same clip, so the all-process count is strict for any player with sound. The CPU target is therefore counted for the app's own process. The preview (#35) draws at the video's own frame rate, at most 60 Hz, not at GPUI's default 120 Hz. WindowServer's share and a zero-copy path stay as goals for #35. Onur left this call to Claude, which made it for him.

**If it fails:** the same spike with **egui** (mature, draws wgpu textures directly through paint callbacks). Tauri stays a last resort.

**Rejected.** Tauri + React (lighter than Electron, but the preview has to cross into a webview process; see the first plan). Electron (bundles Chromium). Slint (no MIT/Apache license option). iced (no accessibility found). Dioxus native, Makepad, Xilem (too early).

## D7. Sync between the app and the agent

The product rule: **nobody's work is silently overwritten; a conflict is visible.** The first draft ("if `rev` moved, re-read and re-apply") breaks that rule: it replays an edit that was computed against a clip the other side just changed.

**Decision.** These files next to each other:

| File | What it is |
|---|---|
| `film.tandem.json` | Current state. People and agents read it. Holds `rev` and a content hash of the last logged state. |
| `film.tandem.log.jsonl` | Append-only history, one operation per line. Written in the same step as the JSON. |
| `.film.tandem.lock` | OS lock held during one read-check-write. A writer gives up after waiting 5 s. |
| `.film.tandem.turn` | OS lock held by the writer waiting for `.film.tandem.lock`, until it has it. A writer takes it before the lock, so one that just let go of the lock cannot take it straight back while another waits (#115). |
| `.film.tandem.last` | Copy of the last logged state, written with every change. A direct edit is diffed against it (#25). |

A writer suspended while it waits for the lock (Ctrl-Z, a debugger) keeps holding the turn, so until it resumes every other current editor gives up after 5 s with `LOCK_TIMEOUT` (an older binary, which takes no turn, still gets through). This is narrow, and accepted.

One operation in the log:

```json
{"rev":18,"base":17,"at":"2026-12-12T10:04:11Z","by":"agent:claude-code","op":"trim_clip","args":{"id":"c12","out":9.4},"pre":{"clips.c12.out":10.2},"inv":{"op":"trim_clip","args":{"id":"c12","out":10.2}},"head":"3f9a1c0b7e2d4a65"}
```

Rules:

1. Every operation states what it expects (`pre`). If the file moved on but `pre` still holds, the operation applies. If not, it is **rejected as a conflict** with the other side's change attached. The app shows it; the agent re-plans.
2. **Direct JSON edits** (an agent using a text editor) are allowed. They skip the lock and the log, so we detect them by content hash, not by `rev`. The next writer diffs the file against the last logged state and logs it as one `external_edit` operation (a JSON Patch and its inverse). If the app has unsaved edits at that moment, it shows a conflict. A file saved from an older revision is merged: only what changed since the revision it was opened at counts as the edit, and an edit of something changed since, or a file whose starting state cannot be found, is a conflict, never a silent revert (#58). The last record of each change stores the `head` the file got, so the starting state of an old buffer is found by its `head` even without `.film.tandem.last` and even when its `rev` was raised by hand (#72); a log from before that keeps working without it. A buffer opened at a state logged before #72 has no `head` to find, so with `rev` raised and no `.last` it is still taken for a hand edit of the newest state. An old state is put back with undo, not by saving an old copy. A direct edit that changes a locked track is refused like a command (exit 4), and nothing is logged until it is taken out (#104).
3. Writes are atomic (temp file, then rename). The app watches the file and highlights changed clips by ID.

**Rejected.** A CRDT (Automerge): it merges silently by design, which hides conflicts, and the readable JSON would become a secondary view. A background daemon owning the file: cleanest model, but the CLI would depend on a running process. Possible in v2; the MCP server can grow into it.

**When.** Designed together with the edit operations, not in week 11.

## D8. Undo of agent changes

**Decision.** Undo writes the stored inverse (`inv`) as a new operation, with the original result as its precondition. It works from any process: the app's undo button, or `tandemcut undo --by agent`. The app lists changes by author ("Claude trimmed clip 12") so the person sees what the agent did and can undo one change or a whole agent session.

**Why.** The agent's edits come from separate CLI processes. An in-memory undo stack inside the app cannot undo them.

**Over MCP (#63).** A plain `undo` from an agent takes back that connection's own newest change, even when the person changed something after it, so an agent can never take back the person's work by accident. Undo and redo, like edits, are refused until the agent has read the project. Reading `history` counts as a read for undo and redo, not for edits (#142). An undo conflict lists only other authors' changes, since the agent's own undo records are not something to undo first. The agent may still take back the person's or another session's changes when it names them (`by`, `rev` or `session`), as the CLI can: the maintainer chose to keep this as it is (#63). The tool description tells the agent to do that only when the person asks for it.

**How it is logged (#24).** An undo record is an ordinary record of the inverse operation (`op` is `trim_clip`, not `undo`) with one extra field, `undoes: <rev>`. An inverse of several steps, such as the join that takes back `split_clip`, is one record per step, all with the same `undoes` (#56). An operation that sets what is already there changes nothing and is not logged, so it is never an empty undo step; the CLI says "Nothing changed" and `--json` reports `"changed": false` (#59). Recovery, conflict checks and rebuilding older revisions then work on it with no special case. Its `pre` is what the original change produced, read at that change's revision, so a later change to the same field is a conflict and nothing is written. A redo is the undo of an undo record, so the log is never rewritten. A change is in effect unless a live record undoes it. A batch or a whole session is undone as one batch, all or nothing; a session's undo of its own change is skipped together with that change. Redo is allowed only while nothing but undo and redo happened since. A direct edit of the file is logged with its patch and inverse (#25), so it is undone like any change; only one logged without a copy of the last state (`.film.tandem.last` missing) cannot be undone.

## D9. Agent interface: CLI and MCP

**Decision.**

- Every edit is a named operation in `tandemcut-core`. The CLI and the MCP server are thin wrappers over the same operations, so the agent can do everything a person can.
- MCP server with `rmcp` 3.13 (official Rust SDK, Apache-2.0), stdio transport, started by `tandemcut mcp`. Tool input schemas come from the `tandemcut-core` model types through `schemars`, so a new field reaches the agent without a second copy; no `rmcp` macros. One connection is one session, logged as `agent:<client name>`; edits default to the revision the connection last read, moved forward by its own edits only when nothing else changed in between, so a skipped `base` cannot overwrite a person's change.
- **Check without rendering:** `preview_frame(time, width ≤ 960)` returns a JPEG; `summary` returns a short text timeline. Claude Code shows tool images inline.
- **Render with progress:** `render` runs as an MCP task where the client supports the tasks extension, with progress notifications. Always also `render_start` → job id and `render_status(job)` (percent, fps, time left, peak memory). Job state lives in a file next to the project, so the CLI can read it too. This covers clients without task support. Both start `tandemcut render --detach`, so a render outlives the connection, runs one per project (`RENDER_BUSY`) and is the same job the CLI shows; a task follows the job's file, and cancelling the task cancels the job (#30).
- **Transcribe as a job (#26):** a first transcription downloads about 190 MB of models and then runs for minutes, past what a client waits for one tool call. So the `transcribe` tool starts `tandemcut transcribe` in the background as a job and returns its ID, and `transcribe_status(job)` shows the step (downloading a model, recognizing a clip, writing the captions) with its percent, then the result or the error. The job's record sits next to the render jobs, and the change is checked against the revision the agent read and logged in the agent's own session, as any edit is. Transcriptions run one per project at a time, as renders do, since each loads its own model (`TRANSCRIBE_BUSY`, #118). A job outlives the connection that started it: a client that closes still gets its captions written, and a new connection can read how the job ended.
- **The agent stays in its folder (#117):** every path to media the agent gives or makes a tool read (`add_media`, `add_asset`, an asset in `apply_batch`, the assets behind a picture or a transcription, and the project's media a render over MCP would read, #30) must resolve, links included, inside the folder the server runs in, or the call is `BAD_INPUT` whether or not the file exists. A render's output, given or the default next to the project, is a file the agent makes, so it must be in the server's own folder alone, not in an `--allow-media` folder, which is for reading: it is checked with the rest before the job starts, so a wrong output never becomes a job. A hand-edited project naming a file outside gets the same answer from the picture tools, so editing the JSON is no way around it. More folders come only from the person, with `tandemcut mcp --allow-media <folder>`, and each allows its whole tree. The folder of a `--project` outside the server's folder is not allowed by itself, since it can be a parent of much more (the home folder, `/`) and the agent can switch to another project. A flag, not a setting in the project, because the project file is something the agent can write. Paths are resolved one name at a time, so `missing/../link` still follows the link; a part that exists but cannot be resolved (a dangling link, a loop, a name past the system's path length limit, a file in the middle of the path) makes the path count as outside, since its links cannot be checked.

**Why.** The CLI works with any agent that can run a shell. MCP gives typed tools and images. Current MCP spec: 2026-07-28; Claude Code's task support is in public beta (terminal only), hence the fallback.

## D10. Keeping the machine usable while rendering

**Decision.**

- Bounded queues of a few frames at every stage. Nothing holds the whole video.
- Render threads run at a low priority (macOS QoS "utility") with a capped thread count.
  - Compositing layers on the CPU (#22) splits a frame's rows over up to `min(4, cores / 2)` bands: the composing thread takes one, and helper threads, at the same priority, take the rest. A frame under 65,536 pixels is not split.
- Hardware encoder (VideoToolbox) so the CPU stays free.
- A benchmark in CI records peak memory (RSS) for a 10-minute 1080p project. Target: **under 500 MB**, about the same for 60 minutes.

**Comparison with CapCut and Remotion.** Neither publishes render memory numbers. We measure them ourselves on the same machine and the same project, and publish the method with the numbers.

## D11. v1 scope details

**Decision.** Follow the brief strictly where the first plan went further:

- Transitions: **cut and fade** only (the first plan had 10–15 GPU transitions).
- Text animations: **fade** only.

**Why.** The time goes to sync, undo and preview, which are what make TandemCut different.

**Open: plugins.** The brief mentions contributors who want to add plugins, and puts a plugin store out of scope. Whether v1 has a plugin API is not decided yet (product owner, 2026-12-12). Until then, contributors add features through pull requests, and we keep transitions and text styles as data-driven lists so a plugin API can be added later without changing the project format.

## D14. Positioning

**Decision (2026-12-12, product owner).** We build our own editor rather than adding an agent layer to OpenCut. We compete on what the Landscape section lists as our difference, and we serve Claude Code users first.

## D15. Demo 1 contents

**Decision (2026-12-12, product owner).** Demo 1 (around week 4): an agent cuts a talking-head video from the CLI, adds **automatic subtitles from speech** (whisper.cpp + libass), and renders while a memory graph stays flat. To fit this in four weeks, speech-to-text and subtitle rendering move to weeks 2–4, and multi-track GPU composition moves to week 5.

## D16. Canonical file layout

**Decision (proposed 2026-12-12, issue #4).** Every tool writes the project file in one layout: known fields in declared order, then unknown fields in their original order; two-space indent and a trailing newline; an object or list holding only plain values goes on one line when it fits in 100 characters (counting the indent, key and trailing comma; characters, not bytes, since #53); numbers in shortest form, whole numbers without `.0`. The example in `project-format.md` is in this layout and a test checks that it round-trips byte for byte. `head` is the SHA-256 of this layout without `head` (first 16 hex characters).

**Why.** The same project must give the same bytes, or `head` cannot detect direct edits and every save makes noisy git diffs. Plain pretty-printed JSON would put each caption word on four lines, which makes long subtitle tracks hard to read and review; one line per word, clip or asset keeps them readable.

**Alternatives.** Plain `serde_json` pretty output (simpler, but about three times longer for captions, and `11.0` instead of `11`). Keeping each file's own layout (impossible to do reliably while also guaranteeing a stable hash).

**Would change it.** If people find one-line objects harder to diff than one field per line, drop the one-line rule; the hash changes once.

## D17. Preview copies for sources with sparse keyframes

**Decision (accepted by Onur 2026-12-15, issues #100 and #122).** A video whose longest keyframe gap holds a lot of decoding gets a preview copy: the same frames at the same times, turned upright, at most 1920 pixels on the long side, with a keyframe every 0.5 s and no B-frames. "A lot" is the gap's length × the frame rate × the pixels of a frame, over what 2 s of 1080p at 30 fps holds. The copy is H.264 from VideoToolbox; where there is no VideoToolbox (Linux development builds) it is MJPEG, every frame a keyframe; with neither, no copy is made. Copies and a small note per source live in `<cache>/preview/`, named like probe results by path (canonical, so two names for one file share a copy), size and modification time, so an edited file gets a new copy. `add`, `frame` and the MCP `add_asset` and picture tools start the copy in a background process (`tandemcut preview-copy`) at a low priority, as D10 asks of renders: `nice` 10. Not macOS's background policy, which made a 4K copy about 9 times slower. A copy is written under another name and renamed, the note last; the process that makes it holds an OS lock that goes with it however it ends, so a second process leaves a copy in progress alone and a killed one blocks nothing. A failed copy is noted and not tried again until the source changes. Each new copy prunes the folder: copies of sources that changed or are gone go, and past 10 GB the copies read longest ago, but never one read in the last hour, so a copy in use is not deleted and made again on its next read (copies in use can pass 10 GB). `frame`, `contact_sheet` and the MCP picture tools read the copy once its note says it is ready, and the source until then. The note also keeps where the source is damaged, as decoding it for the copy found, since the copy decodes cleanly and a frame read from it would otherwise hide the damage #106 reports. **A render always reads the source.**

**Why.** Decoding a frame starts at the keyframe before it. Screen recordings and some phone video put keyframes 10 s or more apart, so a frame near the end of a gap took about 2 s in the cloud test (#100), four times the 500 ms target of #18. Skipping non-reference frames while seeking saved about 25%, and only with B-frames; jumping to the nearest keyframe was fast but showed the wrong frame. Only a copy with short gaps met the target: 67 ms at 540p and 124 ms at 1080p in the worst place. Measured in `tandemcut-research/100-ilk-kare-denemesi.md`.

**Cost.** Disk: on the M1 Pro a 30 s H.264 copy was 1.6 times a 1080p source and 0.4 times a 4K one (the copy is at most 1920 wide); a 1080p MJPEG copy of a 10 s test source was 61 MB. Time: the copy decodes and encodes the whole source once, in the background: about 5 s for 30 s of 1080p or 4K on the M1 Pro. A copy is not bit for bit the source, so a preview frame of such a source can differ slightly from the render's (within a few levels of brightness in the tests). The render stays exact.

**Alternatives.** Making the copy on the first `frame` call and waiting for it (the first frame would take as long as the copy). Copies for every video (disk for sources that are already fast). A fixed 2 s gap threshold, as first proposed on #122 (it copies small screen recordings that decode fast anyway, and misses 4K video with 1 s gaps).

**Would change it.** If 10 GB is too much or too little disk, change `MOST_BYTES`. If the threshold copies too much or too little on real footage, change the constant (`MOST_GAP_WORK`).

## D18. Text layers

**Decision (#27).** A text clip becomes one ASS event whose override tags carry its whole look (`\pos`, `\fs`, colors, outline, `\fad`), drawn by libass with the captions, so text and captions look the same in preview and render and need no second text engine. Defaults: centered, white, 1/20 of the output height, no outline; a `fade` takes 0.3 seconds, at most half the clip. The outline is black: the style has no field for its color, and a dark edge keeps light text readable on any picture. `style.family` names an installed font for people who have no font file to add. Lines break where the text has them, so an agent decides the lines, and libass wraps a line wider than the frame (WrapStyle 0), so a title made for a wide project stays on screen after a change to a narrow one (#29). Captions on a track without `max_chars` wrap the same way, so a caption that fits keeps its lines; with `max_chars`, TandemCut breaks them and libass breaks nothing more (WrapStyle 2). The renderer times scripts in frames, so the fade length is measured on the same clock. Golden frames for position, size, outline, a fade midway and two lines are rendered by FFmpeg's `ass` filter and compared with ours (`tandemcut-ass/tests/golden.rs`).

## D19. Fades and cross-fades in the picture

**Decision (#28).** A fade multiplies a clip's opacity by its weight at each frame's time `t = n / fps`: `(t − start) / fade_in` rising and `(end − t) / fade_out` falling, on a straight line, each held between 0 and 1 and multiplied where they overlap, as the sound's gains are; a fade lasts at most the clip, as in the mixer. The clip's first frame is at 0 and the weight reaches 0 at its end, as the sound's fades do (the sound keeps its equal-power curve, which keeps the loudness of a cross-fade even; the picture is a straight line, which keeps the brightness of a cross-fade even). A transition fades the previous clip out and the next one in over what they share, `max(fade, overlap)` each, as the mixer does. Two clips cross-fade as one step against what is below both: `below + wA·(A − below) + wB·(B − below)`, so where the weights add up to 1 nothing below shows, though both clips are drawn with opacity under 1. The CPU and the GPU take the same steps: keep what is below, draw the outgoing clip, keep its change, draw the incoming one, add the kept change back. Each track has two decoders: clips on a cut keep reading in one, and a clip with a transition takes the other, so both clips of a transition decode at once and plain cuts decode as before (#146 review). A clip hides the tracks below it only on frames where its weight is 1. A transition lasts no longer than either clip: past that, the shorter clip would be all fade and the cut would show. A clip overlaps only the clip right before it, which starts first: the picture cross-fades two clips at a time, and a third overlapping clip would let the background through.

## D20. Audio follows its timestamps

**Decision (#94, #154).** The audio decoder keeps the sound at the time its timestamps give. When one frame starts more than 10 ms after the last one ended (a paused recording, files joined), the gap is filled with silence; when it starts more than 10 ms before, the overlap is dropped. Jumps of 10 ms or less are timing jitter and are left alone, so a run of frames that each drift a little plays on without a break. A longer jump moves the sound only when it persists: the frame waits for the next one, and if that one is where the sound would be without the jump (a frame stamped 15 ms late, then one on time again), the jump was jitter too and the frame plays on with no silence and no drop. Only one frame is waited for: two late frames in a row get silence and a drop, with the fades below. A last frame has nothing after it: a gap before it still gets its silence, an overlap of up to 25 ms keeps its sound (the last frame of some AAC encoders looks like a 12 ms overlap), and a longer one is dropped. A seek starts decoding at least 0.1 s, and at least two frames, before the time asked, so the frame there is placed after the one before it, as when reading from the start. Each resync fades: the sound fades out over the 3 ms before a gap's silence and in over the 3 ms after it, and where an overlap is dropped, the 3 ms before the drop cross-fade with the 3 ms that replace them, so the sample count stays as the timestamps give it. The count carries its rounding from one resync to the next, so many short overlaps in a row (a backward jump in an MPEG-TS) come out to the sample. The decoder gets the packets' time base, so FFmpeg moves a frame's timestamp when it trims the encoder delay off it (MP3 from LAME, an MP4 cut without decoding) and the trim is not read as a gap. The same holds at the start of the file (#153): when the sound starts after the time asked (audio that begins after its video, by any amount), silence leads up to it, so every first block starts exactly where it was asked; a file whose sound starts at 0 is decoded as before. Filling in the decoder, not the mixer, fixes the transcriber's times as well. A file with no jump over 10 ms decodes to the same samples as before.

**Why.** Counting samples instead of reading timestamps lost all the sound after a gap in a seek, and played it early when reading straight through. A resync is not free: the overlap's sound is gone (about 38 ms at a join made with FFmpeg's concat demuxer), and the first version, which resynced at every jump and cut the waveform there, clicked at each join and crackled on jittery captures (19 silent runs of 15 ms in 8 s of the jitter fixture). Waiting one frame takes jitter out, and the fades take the step out of what is left: where overlaps are dropped the largest step from one sample to the next now stays within what the sound itself has. One cost stays: where FFmpeg's concat demuxer joins MP4 files, the first file's padding plays as about 8 ms of near silence before the join, since its timestamps say it is sound. Following the timestamps keeps picture and sound together.

**Alternatives.** A 0.1 s threshold, as FFmpeg's `aresample` uses, ignores jitter without dropping anything, but leaves one lost AAC frame (21 ms) unfilled. Stretching the sound to absorb an offset, as `aresample=async` can, avoids the drop but changes pitch and speed around every jump.

## D21. Damage in HEVC sources

**Decision (#131).** The HEVC software decoder opens with `err_detect` set to `crccheck+explode`. Where a file carries an MD5 decoded picture hash after each frame (x265 `--hash 1`; FFmpeg ignores the CRC and checksum kinds), a frame whose picture fails its hash comes out as an error: it is noted as damage, with its time. Before FFmpeg 7.1 the frame is also left out, so the frame before it shows. From 7.1 the HEVC decoder hashes a frame after it went into its picture buffer and gives the error when a frame is received, so the failed frame still comes out, as FFmpeg concealed it; its damage is noted all the same, at the time of the packet sent last: exact with one decode thread (as `render` decodes), and later with frame threads and B-frames (measured on the Mac: up to 5 frames at 4 threads with 3 B-frames, 7 at 8 threads). With frame threads, 7.1 also puts a few frames out of order at the end of a run of failed frames; in the frames just after a decode error (twice the thread count), one stamped less than 0.5 s before the last is dropped, so frame times only go forward. Nothing is dropped anywhere else: a file whose own timestamps go back (a raw H.264 stream copied into MP4) keeps every frame. A file without the hash decodes exactly as before.

**Why.** FFmpeg's HEVC decoder conceals damage without any sign: no error, no corrupt or concealed flag, nothing logged, whatever `err_detect` says (checked on FFmpeg 6.1, with 256 bytes overwritten at points from 20% to 90% of a stream; 3 to 25 frames came out different from the whole file). The hash is the one check it makes. `crccheck` alone only logs a failed hash, which the API cannot see; `explode` turns it into an error. Leaving the frame out, where FFmpeg does, matches what a refused H.264 packet does; dropping it ourselves on 7.1 would mean pairing the error with a frame, which frame threads and reordering make guesswork, and the warning is what tells the person.

**Cost and limits.** Most cameras, and likely iPhone, write no hash, so damage in their HEVC files still goes unreported; the bitstream has no other checksum. VideoToolbox, which renders on a Mac use for HEVC where they can, is not opened with these options. In the Mac review it failed on damaged files with the hash and fell back to software, which warned at the right time, but nothing makes it check. Hashing costs an MD5 over every picture: a file that carries the hash decodes 1.8 to 2 times slower (measured at 1080p and 4K on FFmpeg 9.1); files without it decode as before.

**Would change it.** A decoder (FFmpeg or VideoToolbox) that reports concealment in HEVC.

## D12. Licenses we accept

**Decision.** TandemCut is MIT OR Apache-2.0. In Rust dependencies we accept MIT, Apache-2.0, BSD, ISC, Zlib, Unicode, Unlicense, WTFPL and MPL-2.0. LGPL is accepted only for C libraries linked dynamically (FFmpeg, FriBidi), with their source offered. **No GPL or AGPL code**, including copied snippets: Cap and OpenChatCut are AGPL, so we study their design but do not copy their code. `cargo-deny` enforces this in CI.

## D13. Distribution

**Decision.** v0.1 ships a signed and notarized macOS app (Apple Silicon first) on GitHub Releases plus a Homebrew cask, with FFmpeg's LGPL libraries inside the app bundle and the CLI and MCP server included. This is what makes "first video in 10 minutes" possible.

**Open.** Which Apple Developer ID signs the app. Decided in week 11.

---

## Landscape (checked 2026-12-12)

"Nobody does this" is not true. Projects close to TandemCut:

| Project | What | License | Stars | Overlap |
|---|---|---|---|---|
| OpenCut | Open-source CapCut alternative, now moving to a Rust core; MCP and headless mode on its roadmap | MIT | ~100k | Biggest future threat |
| Diffusion Studio editor | Electron editor "built for agents"; project is code; CLI and MCP | MPL-2.0 | ~3.7k | High: human and agent on one project |
| OpenChatCut | Electron + Remotion; agent edits a draft that the person approves | AGPL-3.0 | ~3.6k | High, but review-then-apply, not live |
| davinci-resolve-mcp | Drives an open DaVinci Resolve | MIT | ~4.7k | Live, but closed host, no conflict model |
| VectCutAPI | Generates CapCut drafts | Apache-2.0 | ~2.4k | Export only |
| Remotion | Video as React code | Source-available, company license from 4 employees | — | A library, not an editor |

What still sets TandemCut apart: a **permissive** desktop editor where your own agent and you edit **one plain JSON file**, every agent change is **attributed, visible and undoable**, conflicts are **shown, never silently merged**, and the renderer **stays light**.

## Sources

- FFmpeg bindings: crates.io/crates/ffmpeg-next (9.1.0, 2026-11-11), crates.io/crates/rsmpeg (0.18.0, 2025-08-24)
- OpenH264 binary license: openh264.org/BINARY_LICENSE.txt
- GStreamer editing services: crates.io/crates/gstreamer-editing-services (0.25.4); MLT: github.com/mltframework/mlt
- wgpu 31.0.1, cpal 0.18.2: crates.io
- libass 0.17.5: github.com/libass/libass; dead crate: crates.io/crates/libass
- whisper.cpp 1.9.6: github.com/ggml-org/whisper.cpp; whisper-rs 0.16: codeberg.org/tazz4843/whisper-rs
- Tauri IPC numbers: github.com/orgs/tauri-apps/discussions/11915; multiwebview API: tauri.app/reference/javascript/api/namespacewebview; transparency bug: github.com/tauri-apps/tauri/issues/13415
- Cap's WebSocket frame transport: github.com/CapSoftware/Cap (tag cap-v0.5.9, `frame_ws.rs`); Cap v0.6 on GPUI: alternativeto.net/news/2026/9
- GPUI standalone: zed.dev/blog/gpui-own-repository (2026-12-09); Slint license: github.com/slint-ui/slint/blob/master/LICENSE.md
- rmcp 3.13.0: crates.io/crates/rmcp; MCP spec 2026-07-28: blog.modelcontextprotocol.io; Claude Code MCP tasks beta: claude.com/changelog (2026-11-06)
- Automerge 0.12.0: crates.io/crates/automerge
- Remotion cache and license: remotion.dev/docs
- Competitors: GitHub pages of each project (stars and licenses checked with the GitHub API)
