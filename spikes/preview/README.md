# Preview spike (issue #6)

Throwaway code that answers one question: can a GPUI window show a wgpu-composed preview that is smooth, in sync with its audio, and light? The results and the decision are in [docs/spikes/preview.md](../../docs/spikes/preview.md).

It is not a workspace member. It has its own `Cargo.toml` and lockfile; build it from this folder.

## What it does

- **Video:** decodes the clip with FFmpeg (`ffmpeg-next`). Playback uses VideoToolbox. Scrubbing uses FFmpeg's threaded software decoder, which reaches a frame after a seek sooner.
- **Compose:** wgpu (Metal) draws two layers, the frame scaled to 960×540 or 1920×1080 plus a moving semi-transparent rectangle, then reads the result back as BGRA.
- **Show:** the BGRA frame becomes a GPUI `RenderImage`, so it is copied through the CPU. GPUI's zero-copy `surface()` element only takes NV12 `CVPixelBuffer`s; see the report.
- **Audio:** decoded with FFmpeg, played with `cpal`. The audio clock is the master: on every GPUI frame the player picks the video frame that matches the clock, so frames are dropped or repeated to follow it.
- **Scrub:** the slider under the picture asks for an exact frame on every mouse move. The decoder serves only the newest request.

## Test clip

A 10-minute 1080p30 H.264 file with a moving test pattern, a white flash frame every 2 s, and a 1 kHz beep one frame long at the same moment (`clip/` is gitignored):

```sh
mkdir -p clip
ffmpeg -f lavfi -i "testsrc2=size=1920x1080:rate=30:duration=600,drawbox=x=0:y=0:w=iw:h=ih:color=white:t=fill:enable='eq(mod(n\,60)\,0)'" \
       -f lavfi -i "aevalsrc='if(lt(mod(t\,2)\,1/30)\,0.5*sin(2*PI*1000*t)\,0)':s=48000:c=stereo:d=600" \
       -c:v libx264 -preset veryfast -b:v 10M -maxrate 10M -bufsize 20M -g 30 -pix_fmt yuv420p \
       -c:a aac -b:a 192k -movflags +faststart clip/test-1080p30.mp4
```

The `ffmpeg` command line tool is only used to make the clip; Homebrew's is fine.

## Run

```sh
brew install ffmpeg pkg-config
cargo build --release
./target/release/preview-spike clip/test-1080p30.mp4 540 play runs/play.json 60   # 60 s of playback
./target/release/preview-spike clip/test-1080p30.mp4 540 scrub runs/scrub.json    # 100 scrubs
./target/release/preview-spike clip/test-1080p30.mp4 540 drag runs/drag.json      # a 3 s drag
python3 -I measure.py clip/test-1080p30.mp4                                       # everything, both sizes
python3 -I measure.py clip/test-1080p30.mp4 --system                              # whole-system CPU, and ffplay
python3 -I measure.py clip/test-1080p30.mp4 --rates                               # GPUI's default rate, 60 Hz, 30 Hz
```

Each run opens a window, plays or scrubs on its own, writes its numbers to the JSON file and quits. `measure.py` runs every scenario at 540p and 1080p, then five cold starts, and writes `runs/summary.json` (`runs/` is gitignored). With `--system` it measures the CPU of WindowServer and coreaudiod during playback, and of FFmpeg's `ffplay` on the same clip for comparison (`runs/syscpu.json`, `runs/compare.json`). With `--rates` it plays and scrubs at 540p at GPUI's default render rate, then at 60 Hz and 30 Hz, and plays at 1080p at the default rate. Its window floats above the others (`SPIKE_ON_TOP=1`), and between runs it measures WindowServer and coreaudiod while idle (`runs/rates.json`).

Switches, for comparisons: `SPIKE_SOFTWARE_DECODE=1` (playback in software), `SPIKE_SCRUB_HW=1` (scrub with VideoToolbox), `SPIKE_NO_SKIP=1` (don't skip non-reference frames while seeking), `SPIKE_NO_SHOW=1` and `SPIKE_NO_COMPOSE=1` (leave GPUI, or GPUI and wgpu, out of playback; used to find a memory leak), `SPIKE_SAVE_FRAME=<index>` (save that composed frame as a PNG next to the JSON), `SPIKE_FPS=<hz>` (ask macOS to fire GPUI's display link at that rate; see `src/frame_rate.rs`), `SPIKE_ON_TOP=1` (a pop-up level window that other windows cannot cover).

The GPUI dependency uses `runtime_shaders`, so its Metal shaders are compiled at start-up and the build needs no Metal Toolchain download.

## Pinned versions

| Crate | Version |
|---|---|
| gpui, gpui_platform | 0.3.0 |
| wgpu | 31 |
| cpal | 0.18 |
| ffmpeg-next | 9.1 (FFmpeg 9.1) |
