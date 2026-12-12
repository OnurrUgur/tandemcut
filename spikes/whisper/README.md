# Whisper spike (issue #11)

Throwaway code that answers one question: are whisper.cpp's word timestamps good enough, fast enough and light enough for automatic subtitles on an M1 Mac? Results and the decision are in [docs/spikes/whisper.md](../../docs/spikes/whisper.md).

It is not a workspace member. It has its own `Cargo.toml` and lockfile; build it from this folder.

## What is here

| File | What it does |
|---|---|
| `src/main.rs` | `whisper-spike`: transcribes a 16 kHz mono WAV through `whisper-rs` 0.16 (Metal) and writes the words with their start times, the speed and the peak memory as JSON. `--dtw` and `--vad-blocks` run the recommended pipeline. |
| `tts_truth.swift` | Speaks a text with a macOS voice and writes the audio plus the exact start of every word, from the synthesizer's own word markers. |
| `make_clips.py` | Makes the seven test clips and their answer keys with `tts_truth.swift`. |
| `run.py` | Runs every clip through each engine setup, three models, VAD on and off, each in its own process. |
| `score.py` | Matches the words to the answer key and reports the start-time error. |
| `texts/` | The English and Turkish texts the clips are spoken from. |

`clips/`, `runs/`, `bin/` and `target/` are gitignored.

## Set up

Needs `ffmpeg`, `cmake` (Homebrew), and Swift from the Xcode command line tools.

Models go in `~/.cache/whisper-cpp/`, never in the repo. They come from the official repositories on Hugging Face; check each SHA-256 against the repository's file list.

| File | From | SHA-256 |
|---|---|---|
| `ggml-base-q5_1.bin` | `ggerganov/whisper.cpp` | `422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898` |
| `ggml-small-q5_1.bin` | `ggerganov/whisper.cpp` | `ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb` |
| `ggml-medium-q5_0.bin` | `ggerganov/whisper.cpp` | `19fea4b380c3a618ec4723c3eef2eb785ffba0d0538cf43f8f235e7b3b34220f` |
| `ggml-silero-v5.1.2.bin` (VAD) | `ggml-org/whisper-vad` | `29940d98d42b91fbd05ce489f3ecf7c72f0a42f027e4875919a28fb4c04ea2cf` |

```sh
cd ~/.cache/whisper-cpp
curl -fLO https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin
curl -fLO https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v5.1.2.bin
shasum -a 256 ggml-small-q5_1.bin ggml-silero-v5.1.2.bin
```

`whisper-cli` 1.9.6 with Metal, built here (needs `cmake`):

```sh
mkdir -p bin && git clone --depth 1 --branch v1.9.6 https://github.com/ggml-org/whisper.cpp.git bin/src-1.9.6
cmake -S bin/src-1.9.6 -B bin/src-1.9.6/build -DCMAKE_BUILD_TYPE=Release
cmake --build bin/src-1.9.6/build -j 6 --target whisper-cli whisper-vad-speech-segments
```

The spike binary (`whisper-rs` builds its own bundled whisper.cpp 1.8.3 with Metal):

```sh
cargo build --release
```

## Run

```sh
python3 -I make_clips.py                  # clips/*.wav and clips/*.truth.json
python3 -I run.py                         # runs/matrix.json: token timestamps, both engines
DTW=1 python3 -I run.py                   # runs/matrix-dtw.json: whisper-cli with DTW timestamps
PIPELINE=1 python3 -I run.py              # runs/matrix-pipeline.json: whisper-rs, DTW, own VAD blocks
python3 -I score.py                       # runs/scores.json
python3 -I score.py matrix-dtw.json       # runs/scores-dtw.json
python3 -I score.py matrix-pipeline.json  # runs/scores-pipeline.json
```

`run.py` waits until no `rustc` or `cargo` is running, so a build doesn't skew the timings. The three matrices take about 25 minutes together on an M1 Pro.

One clip by hand:

```sh
target/release/whisper-spike ~/.cache/whisper-cpp/ggml-small-q5_1.bin clips/tr.wav runs/one.json --lang tr \
    --dtw small --vad-blocks ~/.cache/whisper-cpp/ggml-silero-v5.1.2.bin
```

`run.py` leaves out `tr-pauses` (several VAD blocks), so it doesn't change the offsets the matrices learn. Score it by hand, with the `small` offset learned from the other audio:

```sh
target/release/whisper-spike ~/.cache/whisper-cpp/ggml-small-q5_1.bin clips/tr-pauses.wav runs/pauses.json --lang tr \
    --dtw small --vad-blocks ~/.cache/whisper-cpp/ggml-silero-v5.1.2.bin
python3 -I score.py --one tr-pauses runs/pauses.json 164
```

Other WAVs must be 16 kHz mono: `ffmpeg -i in.mp4 -ar 16000 -ac 1 -c:a pcm_s16le out.wav`.
