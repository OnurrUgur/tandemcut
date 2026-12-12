# Spike: native preview with GPUI, wgpu and cpal

Issue #6, decision D6. Code: [`spikes/preview/`](../../spikes/preview/). Measured on 2026-12-12.

## Result

**Four of the five pass criteria hold at 540p, and 1080p behaves the same. CPU holds only if it is counted for the app alone.** The app's process uses 31% of one core. WindowServer and coreaudiod add about 20 points, so all processes together use about 52%, over the 35% limit. FFmpeg's own player, `ffplay`, uses about 72% for the same clip and window, mostly in its software decoder. **Recommendation: go**, with the CPU limit counted for the app (see [Decision](#decision)). Three findings need work before the app's preview (#35) is built on this; they are below.

| Pass criterion (540p) | Target | 540p | 1080p |
|---|---|---|---|
| Dropped frames over 60 s | under 1% | **0 of 1800 (0%)** | 1 of 1800 (0.06%) |
| A/V offset at each flash, at render | within ±33 ms | **−16 to +15 ms** over all runs (+10.4 to +10.6 ms in the 60 s run) | +14.5 to +14.7 ms |
| Scrub latency, 100 scrubs | p95 under 120 ms | **p50 33 ms, p95 67 ms** | p50 33 ms, p95 67 ms |
| CPU during playback, the app's process | under 35% | **31%** of one core | 34.9% |
| CPU during playback, all processes | under 35% | **about 52%: not met** | about 45% |
| Memory (peak physical footprint) | under 600 MB | **162 MB** | 264 MB |
| Cold start to first frame | under 1 s | **325 to 344 ms** (5 runs) | 330 ms |

Every scrub showed the exact frame it asked for; the player checks the frame index. A 3-minute run at 540p dropped 2 of 5400 frames (0.04%), used 27% CPU, and its memory did not grow (peak 167 MB, 85 MB at the end). Playback CPU at 540p varied between 27% and 33% across all runs.

![Frame 75 at 540p: the test pattern with the semi-transparent rectangle composed on top](preview-frame-540.png)

*Frame 75 as composed at 540p: the clip plus the moving semi-transparent rectangle. The counter in the test pattern shows the frame number.*

## Machine

| | |
|---|---|
| Computer | MacBook Pro, Apple M1 Pro (6 performance + 2 efficiency cores), 16 GB |
| Display | Built-in Liquid Retina XDR, 3024×1964, ProMotion up to 120 Hz |
| System | macOS 27.2.1, on AC power, no thermal or low-power state |
| Toolchain | Rust 1.100.0, release build with debug info |
| Crates | `gpui` and `gpui_platform` **0.3.0** (pinned, with `runtime_shaders`), `wgpu` 31.0.1, `cpal` 0.18.2, `ffmpeg-next` 9.1.0 |
| FFmpeg | 9.1 from Homebrew (the GPL build; the LGPL release build from #7 has the same decoders) |

Nobody was at the Mac during the runs, and a system dialog was in front of the test window. This may explain the 30 Hz frame rate described below.

## Method

**Test clip.** 10 minutes, 1080p30 H.264 at 10 Mb/s with a keyframe every second. It has a moving test pattern, a white frame every 2 s (every 60th frame) and a 1 kHz beep one frame long at the same moment, in 48 kHz AAC. The command is in the spike's [README](../../spikes/preview/README.md).

**Pipeline.**
1. FFmpeg decodes the video to NV12.
2. wgpu (Metal) composes two layers: the frame, scaled to 960×540 or 1920×1080, and a semi-transparent rectangle that moves across it.
3. The result is read back as BGRA.
4. GPUI shows it as a `RenderImage` in a 960×540 pt window.
5. FFmpeg decodes the audio, and `cpal` plays it.

On every GPUI frame the player reads the audio clock and shows the video frame that matches it. That way the audio clock is the master.

**Audio clock.** The media time of the sample now at the speaker. It is computed as: media time of the first sample in the last `cpal` callback, plus the time since that callback, minus the output latency `cpal` reports (13.7 ms here).

**Measurements.** Each scenario runs as its own process and writes its numbers to JSON. `spikes/preview/measure.py` runs them all.

**What the A/V number covers.** The clock is read when GPUI renders the frame, before it is drawn and shown, so the display's own delay (one or two refreshes) is not in the number. And because the player picks the frame that matches the clock, a frame that arrives on time is always within half a render interval of its beep: ±16.7 ms at 30 Hz. So this test fails only when frames arrive late or the clock is wrong. Those were the risks worth testing first. A camera or light sensor at the Mac would measure the offset at the screen; #35 should do that before release.

| What | How |
|---|---|
| Dropped frames | A source frame never shown during the 60 s that start at audio time 2 s. |
| A/V offset | The beep onsets are found in the decoded samples (at 2.00004 s, 4.00004 s, …; 32 found), which also confirms FFmpeg removed the AAC priming. For each flash frame: the audio clock at the GPUI render that shows it, minus that beep's time. Positive means the picture comes after the sound. See "What the A/V number covers" below. |
| Scrub | 100 pseudo-random targets across the whole clip, one every ~150 ms after the previous one is shown. Latency runs from the slider's request (the same function the mouse handler calls) to the GPUI render that shows exactly that frame. Input latency of the OS is not included. A separate run drags: 300 moves of 20 frames each. They were meant to come 10 ms apart, but the player issues them from its render loop, so they came one per render, 33 ms apart. |
| CPU | The spike's own process: `getrusage` user + system time over the measured window. WindowServer and coreaudiod: their CPU time from `ps` before and after the run, minus the same over an idle period. 100% = one core; the machine has 8. |
| Memory | Physical footprint (what Activity Monitor shows as "Memory"), lifetime peak of the process. |
| Cold start | Wall clock from the harness starting the process to the first GPUI render that shows a frame. The time to the screen is one or two refreshes more. |

## Findings

### 1. No zero-copy path to GPUI on macOS yet; frames go through the CPU

GPUI 0.3's own `surface()` element only accepts a `CVPixelBuffer` in `420YpCbCr8BiPlanarFullRange` (NV12); see `gpui_platform_apple/src/metal_renderer.rs`. `gpui_interop` 0.2.1 is built against a GPUI fork (`bite-gpui`), and its macOS backend is not implemented yet. So the spike copies each composed frame through the CPU, as the issue allows. GPUI then uploads it into its own texture atlas.

This costs 2–3 ms per frame for composing and reading back, and the playback CPU still fits the budget. The zero-copy routes for later:
- wgpu renders into an IOSurface-backed NV12 `CVPixelBuffer` (one Metal texture per plane, imported through `wgpu-hal`), which goes to `surface()`;
- or GPUI accepts BGRA surfaces upstream.

Neither is needed for Demo 1.

### 2. GPUI drew this window at 30 Hz on a 120 Hz display

Renders came every 33.3 ms (p95 33.5 ms) in every run. GPUI 0.3 paces a window with a `CADisplayLink` and sets no preferred frame rate range. We could not tell whether macOS lowered the rate because nobody was at the Mac and a system dialog was in front, or whether this is GPUI's default.

At 30 Hz there is exactly one render per video frame. That has three effects:
- One late render means one dropped frame: the drop at 1080p came with a 40 ms render interval.
- The A/V offset depends on where the renders fall relative to the clock. To keep that error centred, the player aims half a render interval ahead. Across all 540p runs the offset ranged from −16 to +15 ms; within one run it can sit at one value for a long time and then jump, as in the 3-minute run (+13 ms, then −16 ms).
- Scrub latency comes in 33 ms steps. Every scrub's frame was ready (seek + decode p95 42 ms) and then waited for the next render.

**Next step:** measure again with someone at the Mac. If the rate is still 30 Hz, set the display link's frame rate range in GPUI (a small upstream patch).

### 3. VideoToolbox is light for playback but too slow for exact-frame scrubbing

FFmpeg's VideoToolbox decoder returns one frame at a time. Reaching an exact frame after a seek means decoding up to a second of frames:

| Scrub decoder (540p, 100 scrubs) | p50 | p95 | CPU while scrubbing |
|---|---|---|---|
| VideoToolbox | 133 ms | 200 ms | 22% |
| VideoToolbox, skipping non-reference frames before the target | 100 ms | 133 ms | 21% |
| FFmpeg software decoder, frame threads | **33 ms** | **67 ms** | 101% |

So the spike uses VideoToolbox for playback (31% CPU) and a second, software decoder for scrubbing. Scrubbing is bursty on the CPU: about 100% of one core while scrubbing about five times a second, and about 260% during a fast drag. In the drag (300 moves, one per render), every move's frame was shown, each 33 ms after its request. Each request was finished before the next came, so the "latest request wins" path was never used; #35 should test a faster drag. This clip has a keyframe every second. Camera files often have one every 2–5 s, and those will scrub slower. #10 and #35 should plan for that: show the nearest keyframe while dragging and the exact frame on release, or use proxies.

### 4. WindowServer and coreaudiod add about 20 points of CPU

The issue counts CPU over all processes. Playing video with sound also costs CPU in WindowServer (it composites the window) and in coreaudiod (it mixes and processes the sound for the built-in speakers). Each 60 s run at 540p, % of one core, measured back to back (`measure.py --system`; one run each):

| | App process | WindowServer, above idle | coreaudiod, above idle | All |
|---|---|---|---|---|
| The spike (VideoToolbox, GPUI) | 30% | 11% | 11% | **about 52%** |
| `ffplay` (FFmpeg's player: software decoder, SDL), same clip, 960×540 window | 56% | 6% | 10% | about 72% |

- coreaudiod's share comes with playing any sound, so it is the same for both players, and egui would pay it too.
- WindowServer's share is higher for the spike than for `ffplay`. GPUI redraws the window on every frame, and the frame goes through its image atlas. Zero copy (finding 1) and redrawing only the video area may lower it; #35 should measure that.
- WindowServer used 10–16% while idle, likely because of the system dialog in front, so the numbers above are ±5 points. Measure again with someone at the Mac.

### 5. Smaller notes

- **Cold start.** The process reaches `main` in about 29 ms. GPUI runs at 80 ms, the window exists at 140 ms, and the first frame is rendered at about 305 ms. That last step includes opening the decoder, the first wgpu device, and compiling GPUI's shaders at run time (`runtime_shaders`).
  - The first launch of a freshly built binary took 0.9–1.7 s while macOS checked the new executable. A notarized app goes through that check once.
- **Metal Toolchain.** Without `runtime_shaders`, GPUI 0.3 compiles its Metal shaders at build time and needs the Metal Toolchain (`xcodebuild -downloadComponent MetalToolchain`). The release build (#40) should install it and precompile.
- **Memory** grows with the output size: GPUI keeps the frame in its atlas, and the queue holds up to 8 composed frames ahead. It does not grow over time.
- **A leak we made, and how it was found.** The first full run showed memory climbing about 1 MB/s (240 MB after 60 s, 339 MB after 3 min). Switching parts off showed decoding alone leaked; `footprint` showed it in the malloc heap; `leaks` showed FFmpeg packet buffers of 64–80 KB. The audio thread reused one `ffmpeg::Packet` for every `read()`, and `av_read_frame` does not release what a reused packet holds. A fresh packet per read fixed it. The numbers above are after the fix. #10 has the note.
- **An earlier measuring bug.** The first version of `measure.py` put the command name first in `ps`'s output, where `ps` cuts it short, so WindowServer and coreaudiod always read as zero. The fixed script puts it last and writes null for a process it cannot find.
- The app is one process; there is no helper or web view process.

## Decision

Go, recommended, with one point for the product owner to decide: **how the CPU limit is counted.**

- Counted for the app's process, the spike meets every criterion with a CPU copy of each frame: 31% at 540p.
- Counted over all processes, as the issue says, it uses about 52% and does not meet the 35% limit. coreaudiod's 11 points come with playing any sound, and egui would pay them too. WindowServer's 11 points are about twice `ffplay`'s, so part of that may be how GPUI draws; #35 should measure whether zero copy lowers it. `ffplay`'s 72% is mostly its software decoder, so it shows that the limit is strict for any player with sound, not that GPUI is light.

The suggestion is to count the limit for the app's process, and to keep WindowServer's share as a target for #35. The open items are the 30 Hz rendering, zero copy and WindowServer's share. They are improvements to make in #35, not reasons to switch. The D6 status change is the product owner's call.
