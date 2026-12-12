# Spike: whisper.cpp word timestamps

Issue #11, decision D5. Code: [`spikes/whisper/`](../../spikes/whisper/). Measured on 2026-12-12.

## Result

**With the `small` model, all three pass criteria hold on synthetic speech. The word timing passes only with whisper.cpp's DTW timestamps and a fixed offset; the plain token timestamps fail.** On five clips (English, Turkish, fast Turkish, Turkish over music, two English speakers), DTW gives a median start error of 40–65 ms and a p90 of 97–151 ms once a constant 150 ms lag is taken off. `small` runs at 0.05–0.08× real time and peaks under 600 MB.

The speech is from the macOS synthesizer, which reports the exact start of each word. Real speech is harder, so these errors are a lower bound. The check on the maintainer's recordings is still open (see [What is left](#what-is-left)).

**Recommendation:** our own thin wrapper over whisper.cpp 1.9.6, not `whisper-rs` and not a `whisper-cli` sidecar. Default `small`, DTW timestamps with a per-model offset, and our own VAD step that cuts the audio into speech blocks. The reasons are in [Findings](#findings).

| Pass criterion (`small`, M1 Pro) | Target | Result |
|---|---|---|
| Median word-start error | ≤ 120 ms | **40–65 ms** with DTW and the offset (per clip). Token timestamps: 85–195 ms, over the limit on 4 of 5 clips with either engine |
| p90 word-start error | ≤ 300 ms | **97–151 ms** with DTW and the offset. Token timestamps: 191–457 ms |
| Speed | ≤ 0.3× real time | **0.05–0.08×** with DTW (a minute of audio in 3–5 s); 0.04–0.07× without |
| Peak memory | < 1.5 GB | **552–594 MB** with DTW; 509–546 MB without |

## Machine

| | |
|---|---|
| Computer | MacBook Pro, Apple M1 Pro (6 performance + 2 efficiency cores), 16 GB |
| System | macOS 27.2.1, on AC power |
| Engines | `whisper-rs` **0.16.0** (bundles whisper.cpp **1.8.3**), Metal, flash attention on. `whisper-cli` from whisper.cpp **1.9.6** (`96ec4d9`), Metal and Accelerate, built with cmake 4.5.1 |
| Models | `base` q5_1 (57 MB), `small` q5_1 (181 MB), `medium` q5_0 (514 MB), multilingual; Silero VAD v5.1.2. Core ML and q8 were not tried |
| Settings | 4 threads, beam search 5, language given (`en` or `tr`), split on word, one word per segment |
| Toolchain | Rust 1.100.0, release build; Swift 6.4.2 for the answer keys |

Every run is its own process, one at a time, with nothing else heavy running.

## Method

**Clips.** `make_clips.py` speaks two texts with the macOS voices Samantha and Daniel (English) and Yelda (Turkish), one sentence per utterance with 0.25 s between sentences, at 16 kHz mono:

| Clip | What | Length | Words timed |
|---|---|---|---|
| `en` | English, one voice | 69.0 s | 228 of 231 |
| `tr` | Turkish, one voice | 88.5 s | 164 of 164 |
| `tr-fast` | the Turkish text spoken fast (rate 0.62) | 53.3 s | 164 of 164 |
| `tr-music` | `tr` with a synthetic music bed (chords, a pulse, noise) 10 dB under the voice | 88.5 s | 164 of 164 |
| `en-two` | English, a woman and a man taking turns by sentence | 70.4 s | 228 of 231 |

**Answer key.** `AVSpeechSynthesizer` reports a marker for each word with its position in the audio it generates. That gives the exact start of every word, not 50 hand-labelled ones. Two things had to be measured first:

- The position is in bytes, 4 per frame here. It counts from the start of a synthesis chunk, and a long text starts new chunks at some sentence starts. So each sentence is its own utterance.
- A marker can cover two words ("a few"), and the same spot can be marked twice. Words are matched to markers by character position, and a word without its own marker is left out. That is 3 words per English clip.

As a check, for words that follow a pause, the audio's energy rises a median of 10 ms (English) and 20 ms (Turkish) after the marker. So the markers sit at the real onsets.

**Scoring.** `score.py` matches whisper's words to the answer key in order (case, punctuation and Turkish i/ı ignored) and measures `whisper start − true start` for every matched word. It reports the median and p90 of the absolute error, the mean signed error (positive means whisper is late), and how many of the key's words were matched. The match count also gives a rough idea of how well the text was recognized.

**Offset.** DTW times lag the true start by a nearly constant amount. To judge an offset fairly, each clip is corrected with the median signed error of the same setup on the other four clips, never with its own data.

## Numbers

### Word start error with DTW timestamps (`whisper-cli` 1.9.6, VAD off)

Median / p90 in ms after the leave-one-out offset; the offset learned is in brackets.

| Clip | `base` | `small` | `medium` |
|---|---|---|---|
| `en` | 72 / 172 (+163) | **65 / 139** (+152) | 79 / 172 (+290) |
| `tr` | 55 / 188 (+150) | **40 / 125** (+141) | 80 / 232 (+263) |
| `tr-fast` | 69 / 120 (+180) | **65 / 97** (+164) | 101 / 161 (+303) |
| `tr-music` | 59 / 242 (+151) | **42 / 132** (+141) | 72 / 241 (+264) |
| `en-two` | 73 / 185 (+163) | **57 / 151** (+152) | 75 / 185 (+290) |

Without the offset, DTW with `small` gives medians of 101–176 ms and p90s of 168–303 ms, with a mean lag of 111–191 ms.

### Word start error with token timestamps (VAD off, no offset)

Median / p90 in ms. A constant offset does not help these: the lag changes sign from clip to clip.

| Clip | `small`, `whisper-rs` (1.8.3) | `small`, `whisper-cli` (1.9.6) | `medium`, `whisper-cli` |
|---|---|---|---|
| `en` | 163 / 403 | 160 / 403 | 88 / 269 |
| `tr` | 106 / 277 | 168 / 339 | 95 / 250 |
| `tr-fast` | 138 / 258 | 141 / 234 | 58 / 159 |
| `tr-music` | 127 / 268 | 85 / 191 | 126 / 296 |
| `en-two` | 194 / 441 | 195 / 457 | 179 / 431 |

### Words recognized (of the words in the answer key)

| Model | English clips | Turkish | Turkish fast | Turkish over music |
|---|---|---|---|---|
| `base` | 228 / 228 | 147–150 / 164 | 135–142 / 164 | 140–143 / 164 |
| `small` | 228 / 228 | 158 / 164 | 153–155 / 164 | 152–153 / 164 |
| `medium` | 228 / 228 | 160 / 164 | 157 / 164 | 158–159 / 164 |

### Speed and memory (all five clips, VAD off)

| Model | Engine | Real-time factor | Peak memory | Model load | CPU (one core = 100%) |
|---|---|---|---|---|---|
| `base` | `whisper-rs` | 0.022–0.034× | 250–260 MB | 0.10 s | 78–81% |
| `base` | `whisper-cli` | 0.022–0.034× | 272–283 MB | 0.04 s | 86–90% |
| `small` | `whisper-rs` | 0.041–0.063× | 509–515 MB | 0.15 s | 44–47% |
| `small` | `whisper-cli` | 0.042–0.063× | 533–538 MB | 0.08 s | 51–55% |
| `small` | `whisper-cli`, DTW | **0.051–0.080×** | **552–583 MB** | 0.08 s | – |
| `medium` | `whisper-rs` | 0.094–0.137× | 1,152–1,161 MB | 0.27 s | 22–25% |
| `medium` | `whisper-cli` | 0.099–0.145× | 1,176–1,181 MB | 0.19 s | 28–31% |
| `medium` | `whisper-cli`, DTW | 0.120–0.172× | 1,189–1,206 MB | 0.19 s | – |

The two engines are equally fast: both run the same Metal kernels. In `whisper-cli`, VAD changes the time by −0.004 to +0.006× and adds 3–12 MB. DTW takes 18–43% longer, because it needs flash attention off.

## Findings

### 1. `whisper-rs` runs without VAD, whatever its settings say

whisper.cpp applies VAD only inside `whisper_full()` and `whisper_full_parallel()`, which use the context's own state. `whisper_full_with_state()` skips it, in 1.8.3 and in 1.9.6. `whisper-rs` 0.16 always calls `whisper_full_with_state()` (`WhisperState::full`), so `enable_vad(true)` does nothing: every VAD-on run above gave exactly the same words and times as VAD off. Nothing warns about it.

### 2. `whisper-rs` is pinned to whisper.cpp 1.8.3, which mis-times words after a silence

`whisper-rs-sys` 0.15 copies its bundled whisper.cpp 1.8.3 in its build script, with no way to point it at another version. On the `tr-fast` clip after 20 s of silence, 1.8.3 (and Homebrew's 1.8.4) put the first word at 0.0 s instead of 20.0 s and spread the next words across the silence (`videoyu` at 5.9 s, `keseceğimizi` at 14.4 s). 1.9.6 places it at 19.9 s. With working VAD, both versions get it right (20.0 s).

### 3. Without VAD, 1.9.6 makes up text in silence

On the same clip, 1.9.6 without VAD wrote `[...müzik çalıyor...]` ("music playing") over the 20 s of silence. With VAD it wrote nothing there. Talking-head footage has pauses, so VAD stays on.

### 4. DTW timestamps break when VAD is on

whisper.cpp maps segment and token times back to the original timeline after VAD, but not the DTW times (`t_dtw`). With VAD on, DTW times run early by up to 2.6 s and drift further with every removed pause (mean −0.3 to −1.1 s in the runs). This is an upstream bug in 1.9.6.

**Workaround, tested:** run VAD ourselves, transcribe each speech block on its own, and add the block's start. On the 20 s silence clip, with one block from 19.77 s to 73.19 s, `small` with DTW put the first word at 20.09 s and matched 160 of 164 words, with a median error of 54 ms and a p90 of 89 ms after the `small` offset. No text was made up.

### 5. DTW lags by a near-constant amount that depends on the model

The lag is about 150 ms for `small` (141–164 ms across clips), 150–180 ms for `base` and 260–300 ms for `medium`. Taking it off leaves errors well inside the target. Token timestamps lag by −150 to +190 ms depending on the clip, so no fixed offset fixes them. DTW also needs flash attention off: with it on, whisper.cpp 1.9.6 returns `t_dtw = -1` for every token without a warning.

### 6. `medium` is not better at timing

`medium` recognizes 2–7 more Turkish words than `small`, but its DTW timing is a little worse and it uses twice the memory and time. `base` misses 14–29 of the 164 Turkish words. `small` is the default.

## Decision

**D5 stays as decided: our own thin wrapper around whisper.cpp, now pinned to 1.9.6.** The `tandemcut-whisper` crate (#15) should:

1. Build whisper.cpp 1.9.6 from source with cmake (Metal on, Core ML off), with bindings to `whisper.h` only.
2. Run VAD itself with whisper.cpp's VAD API (`whisper_vad_segments_from_samples`), merge speech segments less than about 2 s apart into blocks, and pad each block by 0.2 s.
3. Transcribe each block with DTW on (`dtw_aheads_preset` for the model), flash attention off, beam 5, language from the project or auto. Take each word's start from its first token's `t_dtw`, minus the model's offset, plus the block's start.
4. Use `small` by default, with offsets of 150 ms for `small`, 165 ms for `base` and 280 ms for `medium`, until the real recordings refine them.

Why not the others:

- **`whisper-rs` 0.16:** VAD silently does nothing (finding 1), it is pinned to 1.8.3 with the silence bug (finding 2), and it cannot be moved to 1.9.6 without forking `whisper-rs-sys`. It is a good reference for the bindings.
- **`whisper-cli` sidecar:** it works, but it is one more binary to sign and ship (#40). Progress would come from parsing its log, and the DTW and VAD bug (finding 4) still needs our own VAD step, which means cutting temporary files. In-process, we get a progress callback and can stop a job cleanly.

## What is left

- **Real recordings (#11 stays open).** Five clips of 1–2 minutes recorded by the maintainer, as the issue asks: English, Turkish, a fast speaker, music under the voice, two speakers. Label about 50 word starts each, and score them with `score.py` (it takes any answer key in the same format). This confirms the error numbers and the DTW offsets on real voices. Synthetic speech is clean and regular, so expect larger errors.
- **Upstream:** finding 4 (DTW times not remapped after VAD) and finding 1 (VAD ignored by `whisper_full_with_state`) are worth reporting to whisper.cpp.
- **Not measured:** Core ML encoder, q8 models, `large-v3-turbo`, language detection (`auto`), and audio longer than 90 s. #15 handles long sources in 10-minute chunks.
