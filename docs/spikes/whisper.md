# Spike: whisper.cpp word timestamps

Issue #11, decision D5. Code: [`spikes/whisper/`](../../spikes/whisper/). Measured on 2026-12-12.

## Result

**With the `small` model, all three pass criteria hold on synthetic speech. The word timing passes only with whisper.cpp's DTW timestamps and a fixed offset; the plain token timestamps fail.** The recommended setup is:

- `whisper-rs` 0.16;
- DTW word times;
- our own VAD step that transcribes each speech block on its own.

Across six clips (English, Turkish, fast Turkish, Turkish over music, two English speakers, Turkish after 20 s of silence), this setup gives a median start error of 54–65 ms and a p90 of 96–166 ms, once a constant lag of about 150 ms is taken off. It runs at 0.08–0.13× real time and peaks under 600 MB.

The speech is from the macOS synthesizer, which reports the exact start of each word. Real speech is harder, so these errors are a lower bound. The check on the maintainer's recordings is still open (see [What is left](#what-is-left)).

**Recommendation:** the `tandemcut-whisper` crate wraps `whisper-rs` 0.16, which bundles whisper.cpp 1.8.3. We don't need our own bindings or a `whisper-cli` sidecar. `whisper-rs` has the VAD and DTW calls the setup needs, and DTW timing measured the same on 1.8.3, 1.8.4 and 1.9.6. Two traps need care; see [Decision](#decision).

| Pass criterion (`small`, M1 Pro) | Target | Result |
|---|---|---|
| Median word-start error | ≤ 120 ms | **54–65 ms** with DTW and the offset, per clip. Token timestamps: 85–195 ms, over the limit on 4 of 5 clips with either engine |
| p90 word-start error | ≤ 300 ms | **96–166 ms** with DTW and the offset. Token timestamps: 191–457 ms |
| Speed | ≤ 0.3× real time | **0.08–0.13×** (a minute of audio in 5–8 s). `whisper-cli` 1.9.6 with DTW: 0.05–0.08× |
| Peak memory | < 1.5 GB | **539–575 MB** |

## Machine

| | |
|---|---|
| Computer | MacBook Pro, Apple M1 Pro (6 performance + 2 efficiency cores), 16 GB |
| System | macOS 27.2.1, on AC power |
| Engines | `whisper-rs` **0.16.0** (bundles whisper.cpp **1.8.3**), Metal. `whisper-cli` from whisper.cpp **1.9.6** (`96ec4d9`), Metal and Accelerate, built with cmake 4.5.1. Homebrew's `whisper-cli` 1.8.4 for cross-checks |
| Models | `base` q5_1 (57 MB), `small` q5_1 (181 MB), `medium` q5_0 (514 MB), multilingual; Silero VAD v5.1.2. Core ML and q8 were not tried |
| Settings | 4 threads, beam search 5, language given (`en` or `tr`). Token timestamps: split on word, one word per segment, flash attention on. DTW: the model's preset, flash attention off |
| Toolchain | Rust 1.100.0, release build; Swift 6.4.2 for the answer keys |

Every run is its own process, one at a time. The speed numbers come from runs with nothing else heavy on the machine.

## Method

**Clips.** `make_clips.py` speaks two texts with the macOS voices Samantha and Daniel (English) and Yelda (Turkish), one sentence per utterance with 0.25 s between sentences, at 16 kHz mono:

| Clip | What | Length | Words timed |
|---|---|---|---|
| `en` | English, one voice | 69.0 s | 228 of 231 |
| `tr` | Turkish, one voice | 88.5 s | 164 of 164 |
| `tr-fast` | the Turkish text spoken fast (rate 0.62) | 53.3 s | 164 of 164 |
| `tr-music` | `tr` with a synthetic music bed (chords, a pulse, noise) 10 dB under the voice | 88.5 s | 164 of 164 |
| `en-two` | English, a woman and a man taking turns by sentence | 70.4 s | 228 of 231 |
| `tr-silence` | 20 s of silence, then `tr-fast` | 73.3 s | 164 of 164 |
| `tr-pauses` | `tr-fast` with 4 s of silence before every third sentence | 73.3 s | 164 of 164 |

**Answer key.** `AVSpeechSynthesizer` reports a marker for each word with its position in the audio it generates. That gives the exact start of every word, not 50 hand-labelled ones. Two things had to be measured first:

- The position is in bytes, 4 per frame here. It counts from the start of a synthesis chunk, and a long text starts new chunks at some sentence starts. So each sentence is its own utterance.
- A marker can cover two words ("a few"), and the same spot can be marked twice. Words are matched to markers by character position, and a word without its own marker is left out. That is 3 words per English clip.

As a check, for words that follow a pause, the audio's energy rises a median of 10 ms (English) and 20 ms (Turkish) after the marker. So the markers sit at the real onsets.

**Scoring.** `score.py` matches whisper's words to the answer key in order, ignoring case, punctuation and Turkish i/ı. For every matched word it measures `whisper start − true start`. It reports:

- the median and p90 of the absolute error;
- the mean signed error (positive means whisper is late);
- how many of the key's words were matched. This also gives a rough idea of how well the text was recognized.

**Offset.** DTW times lag the true start by a nearly constant amount. To judge an offset fairly, each clip is corrected with the median signed error of the same setup on the other clips, never with its own data. Clips made from the same audio are never used for each other: `tr` and `tr-music` (the same samples, with music added), and `tr-fast`, `tr-silence` and `tr-pauses`.

The clips are still not fully independent: `tr-fast` reuses the `tr` text and voice, and `en-two` reuses the `en` voice for half its sentences. The offsets agree across both languages and all three voices (119–164 ms for `small`), so the effect is small, but the real recordings must confirm them.

**What is not scored.** Only words that whisper got right are timed. Misrecognized words (4–11 of 164 in Turkish with `small`) and made-up words are left out, and they are likely the hardest ones to time. The "words recognized" table shows how many were left out.

## Numbers

### Recommended setup: `whisper-rs`, DTW, own VAD blocks

Median / p90 in ms after the leave-one-out offset; the offset learned is in brackets. Every clip came out as one VAD block (pauses under 2 s are merged), except `tr-pauses` below.

| Clip | `base` | `small` | `medium` |
|---|---|---|---|
| `en` | 65 / 187 (+149) | **56 / 153** (+137) | 65 / 196 (+264) |
| `tr` | 62 / 203 (+136) | **54 / 147** (+119) | 107 / 260 (+234) |
| `tr-fast` | 69 / 120 (+180) | **65 / 97** (+164) | 101 / 161 (+303) |
| `tr-music` | 66 / 245 (+136) | **58 / 154** (+119) | 100 / 265 (+234) |
| `en-two` | 68 / 199 (+148) | **54 / 166** (+136) | 62 / 209 (+264) |
| `tr-silence` | 64 / 116 (+180) | **64 / 96** (+164) | 102 / 161 (+303) |

Without the offset, `small` gives medians of 101–176 ms and p90s of 168–303 ms, with a mean lag of 111–191 ms.

**Several blocks.** `tr-pauses` came out as 6 VAD blocks. With `small` and the 164 ms offset learned from the other audio, the error is 66 / 100 ms and 153 of 164 words are matched. That is the same as without VAD (64 / 97 ms, 153 words), so cutting into blocks lost nothing here. This clip was run by hand, not in the matrix; the README has the command.

**Same timing in every version.** With `small`, the raw DTW numbers through `whisper-rs` (1.8.3) equal those of `whisper-cli` 1.9.6 to the millisecond on all five shared clips; for example, `en` is 148 / 291 ms raw in both. With `base` and `medium` they differ by at most 2 ms. Homebrew's 1.8.4 scores `tr` the same as 1.9.6 too, with the same offset in both.

### Token timestamps (VAD off, no offset)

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

### Speed and memory

| Model | Engine and timestamps | Real-time factor | Peak memory | Model load | CPU (one core = 100%) |
|---|---|---|---|---|---|
| `base` | `whisper-rs`, token | 0.022–0.034× | 250–260 MB | 0.10 s | 78–81% |
| `base` | `whisper-cli`, token | 0.022–0.034× | 272–283 MB | 0.04 s | 86–90% |
| `small` | `whisper-rs`, token | 0.041–0.063× | 509–515 MB | 0.15 s | 44–47% |
| `small` | `whisper-cli`, token | 0.042–0.063× | 533–538 MB | 0.08 s | 51–55% |
| `small` | **`whisper-rs`, DTW, VAD blocks** | **0.078–0.128×** | **539–575 MB** | 0.15 s | 46–48% |
| `small` | `whisper-cli`, DTW | 0.051–0.080× | 552–583 MB | 0.08 s | – |
| `medium` | `whisper-rs`, token | 0.094–0.137× | 1,152–1,161 MB | 0.27 s | 22–25% |
| `medium` | `whisper-cli`, token | 0.099–0.145× | 1,176–1,181 MB | 0.19 s | 28–31% |
| `medium` | `whisper-cli`, DTW | 0.120–0.172× | 1,189–1,206 MB | 0.19 s | – |

With token timestamps the two engines are equally fast: both run the same Metal kernels. DTW needs flash attention off. That costs 18–43% in 1.9.6, and about twice the time in 1.8.3. The slowest clip is `tr-fast`, which has the most words per second. In `whisper-cli`, VAD changes the time by −0.004 to +0.006× and adds 3–12 MB.

## Findings

### 1. `whisper-rs`'s VAD setting does nothing

whisper.cpp applies VAD only inside `whisper_full()` and `whisper_full_parallel()`, which use the context's own state. `whisper_full_with_state()` skips it, in 1.8.3 and in 1.9.6. `whisper-rs` 0.16 always calls `whisper_full_with_state()` (`WhisperState::full`), so `FullParams::enable_vad(true)` does nothing: every VAD-on run gave exactly the same words and times as VAD off, and nothing warns about it. `whisper-rs`'s separate VAD API (`WhisperVadContext`) does work, and the recommended setup uses that.

### 2. Token timestamps mis-time words after a long silence, in every version

On `tr-silence` with token timestamps and no VAD, the first word comes out at 0.0 s instead of 20.0 s, and the next words are spread across the silence:

| Engine, model | First words (start in s) |
|---|---|
| `whisper-rs` (1.8.3), `base` | Bu 0.0, gün 0.19, size 0.57 … videoyu 5.94, nasıl 10.47, keseceğimizi 14.36 |
| `whisper-cli` 1.8.4, `small` | Bugün 0.0, size 2.95, ağır 4.92, bir 7.87 |
| `whisper-cli` 1.9.6, `small` | Bugün 0.0, size 2.77, ağır 4.99, bir 7.20 |

DTW puts the first word at 20.1 s in 1.8.3, 1.8.4 and 1.9.6, and so does working VAD. (1.9.6 with `base` got 19.9 s, but only because it filled the silence with made-up text; see finding 3.) So this argues for DTW and VAD, not for one version over another.

### 3. Without VAD, Whisper can make up text in silence

On the same clip, 1.9.6 with `base` and no VAD wrote `[...müzik çalıyor...]` ("music playing") over the 20 s of silence. `small` did not in this test, and 1.8.4 with `base` did not either, so it depends on the model and the run. With our VAD blocks, nothing is written there, and `small` matches 160 words of 164 instead of 152 without VAD. Talking-head footage has pauses, so VAD stays on.

### 4. whisper.cpp's own VAD breaks DTW times

whisper.cpp maps segment and token times back to the original timeline after its VAD, but not the DTW times (`t_dtw`). With VAD on in `whisper-cli` 1.9.6, DTW times run early by up to 2.6 s, and they drift further with every removed pause (mean −0.3 to −1.1 s in the runs). This is an upstream bug.

Running VAD ourselves avoids it: each speech block is transcribed on its own, and the block's start is added. This is the recommended setup above.

### 5. DTW lags by a near-constant amount that depends on the model

The lag is about 150 ms for `small` (119–164 ms across clips), 136–180 ms for `base`, and 234–303 ms for `medium`. Taking it off leaves errors well inside the target. Token timestamps lag by −150 to +190 ms depending on the clip, so no fixed offset fixes them.

DTW needs flash attention off. With it on, whisper.cpp logs `dtw_token_timestamps is not supported with flash_attn - disabling` and returns `t_dtw = -1` for every token. That warning is easy to miss: `whisper-rs` drops whisper.cpp's log unless a logger is installed, and `whisper-cli` prints it among the load messages.

### 6. `medium` is not better at timing

`medium` recognizes 2–7 more Turkish words than `small`, but its DTW timing is worse (median 62–107 ms against 54–65 ms), and it uses twice the memory and time. `base` misses 14–29 of the 164 Turkish words. `small` is the default.

## Decision

**D5 stays as decided: our own thin crate around whisper.cpp. It is built on `whisper-rs` 0.16, so we write no bindings of our own.** The `tandemcut-whisper` crate (#15) should:

1. **Depend on `whisper-rs` 0.16** with the `metal` feature. It bundles whisper.cpp 1.8.3 (MIT) and is Unlicense, both on our allow-list.
2. **Run VAD itself.** Use `WhisperVadContext::segments_from_samples` with Silero v5.1.2. Merge segments less than 2 s apart into blocks, and pad each block by 0.2 s; these are starting values. **Never** use `FullParams::enable_vad`: it does nothing (finding 1).
3. **Transcribe each block on its own** with DTW: `DtwParameters` with the model's preset, flash attention off, beam 5, the language from the project or `auto`. A word starts at its first token's `t_dtw`, minus the model's offset, plus the block's start.
4. **Default to `small`.** Use offsets of 145 ms for `small`, 155 ms for `base` and 270 ms for `medium` until the real recordings refine them.
5. **Route whisper.cpp's log into ours,** through `whisper-rs`'s `tracing_backend` feature, so warnings like the flash-attention one (finding 5) are seen.

The spike's `whisper-spike --dtw small --vad-blocks <vad model>` is this setup; the VAD blocks and the DTW words take about 85 lines (`spikes/whisper/src/main.rs`).

Why not the others:

- **Our own bindings to whisper.cpp 1.9.6:** they would give the same timing. The only gain measured is speed (DTW in 1.9.6 takes about 35% less time), and every setup is already far below the limit. If `whisper-rs` falls behind on something we need, the crate's API stays the same and only its insides change.
- **A `whisper-cli` sidecar:** it is one more binary to sign and ship (#40). Progress would come from parsing its log, and its built-in VAD breaks DTW (finding 4), so it would still need our own VAD step with temporary files. In-process, we get a progress callback and can stop a job cleanly.

## What is left

- **Real recordings (#11 stays open).** The issue asks for five clips of 1–2 minutes recorded by the maintainer: English, Turkish, a fast speaker, music under the voice, two speakers. Label about 50 word starts in each, and score them with `score.py`, which takes any answer key in the same format. This confirms the error numbers and the DTW offsets on real voices. Synthetic speech is clean and regular, so expect larger errors.
- **For #15, not measured here:**
  - language detection (`auto`);
  - sources longer than 90 s, and memory for a 30-minute source;
  - word end times;
  - context lost between VAD blocks on real speech (none was lost on `tr-pauses`);
  - Core ML, q8 models and `large-v3-turbo`.
- **Upstream.** Two issues are worth reporting to whisper.cpp:
  - DTW times are not mapped back after VAD (finding 4);
  - `whisper_full_with_state` ignores the VAD setting (finding 1).
