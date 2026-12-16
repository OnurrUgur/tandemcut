# Demo 2 rehearsal

Demo 2 (#33) is one recorded run: an agent makes a 45-second vertical video over MCP, and a person
undoes one of its changes. This rehearsal plays that run as a test, call by call, before the
recording: [`crates/tandemcut-cli/tests/demo2.rs`](../../crates/tandemcut-cli/tests/demo2.rs)
(#125). Run it with `cargo test -p tandemcut-cli --test demo2`.

The test lives in `tandemcut-cli`, not `tandemcut-mcp`: `render` and the person's `undo` need the
real `tandemcut` program, and only the CLI crate's tests have it (`CARGO_BIN_EXE_tandemcut`). It
talks to `tandemcut mcp` over stdio as a client without MCP tasks, the way Claude Code connects.

## The media

`scripts/make-test-media.sh` makes it with `ffmpeg`: three vertical clips (`demo-clip-1.mp4` to
`demo-clip-3.mp4`, 360 × 640, 18 s each, a tone each) and `demo-music.m4a` (50 s). The clips have
tones, not speech, so the captions are fixed text with word times (`replace_captions`), not
`transcribe`: CI downloads no model. The recording itself uses real clips and `transcribe`.

## The calls, in order

What came back on Linux, on 16 December 2026. Revs are the project's revision after the call.

| # | Call | Answer |
|---|------|--------|
| 1 | `new_project {"name": "demo", "preset": "vertical", "fps": 30}` | `Created and opened demo.tandem.json (1080x1920, 30 fps, rev 0).` |
| | `set_settings {"background": "#101014"}` | `Done (rev 1).` |
| 2 | `add_track` video `t_main`, audio `t_music` | `Done (rev 2). Created t_main.`, then rev 3 |
| | `add_media` the three clips onto `t_main` | `Done (rev 9). Created a_demo-clip-1, c_1, a_demo-clip-2, c_2, a_demo-clip-3, c_3.`, then a line a clip: `c_1 0:00.000–0:18.000 a_demo-clip-1 (0:18.000 long)`, 18–36 and 36–54 s for the others. |
| | `add_media` the music onto `t_music` | `Done (rev 11). Created a_demo-music, c_4.` and the music's place and length. |
| 3 | `apply_batch`: three `trim_clip` to 15 s each, `move_clip` c_2 to 30 and c_3 to 15, `trim_clip` the music to 45 s | `Done (rev 17).` Moving c_3 to 15 s alone would overlap c_2, so the moves go in one batch. |
| 4 | `add_track` subtitle `t_subs`, then `style_captions {"track": "t_subs", "preset": "bold-highlight"}` | `Done (rev 18). Created t_subs.`, then rev 19 with size 84, `#FFD400` and 16 characters a line |
| | `replace_captions` three captions with word times | `Done (rev 20). Created s_1, s_2, s_3.` |
| 5 | `add_track` text `t_title`, then `add_text` "One day, three places", 0–4 s, size 110, outline 6, position (0.5, 0.15) | `Done (rev 22). Created c_title.` |
| 6 | `set_clip {"id": "c_4", "volume": 0.2, "fade_out": 3}` | `Done (rev 23).` |
| | `summary` | `0:45.000 long`, the clips in the order c_1, c_3, c_2, the captions, the title and the last five changes. |
| 7 | `contact_sheet {"n": 9}` | A JPEG, 960 × 1256, and the nine times. |
| | `preview_frame {"time": 1}` | A JPEG, `Frame 30 at 0:01.000 (rev 23), 960x1706.` The title, and the caption with PLACES in yellow. |
| 8 | `render_start {"output": "demo.mp4", "preset": "1080p"}`, then `render_status` until done | macOS only: the file is 45 s long and over 100 kB, and its frame at 1 s has the title where the preview has it. |
| 9 | The person: `tandemcut undo --rev 22` | `Undid #22: removed clip c_title. Now at rev 24.` |
| | `summary` | `t_title text: empty`, and in the last changes `#22 … added text c_title  (undone)` and `#24 cli undid #22`. |
| | `history {"last": 3}` | The same, with the times. |

The test checks each step: the clips' places after `add_media` and after the batch, the length in
`summary`, the pictures, the title in the frame before the undo and gone after it (the bottom
half of the frame unchanged), and on macOS the rendered file.

The person needs the title's rev for the undo: `tandemcut log` shows it. `tandemcut undo --by
agent` would take back the music change, the agent's newest.

## Gaps

Every step works today. These are the places where an agent needed a workaround or could
misread an answer:

1. **No caption preset over MCP** (#148, fixed). The agent had to write `bold-highlight`'s sizes
   by hand, and they depend on the project's height. `style_captions` now names the preset.
2. **`set_settings` takes no preset name** (#149, fixed). `new_project` and `tandemcut settings`
   did; now `set_settings {"preset": "square"}` does too. Demo 2 starts vertical, so the run
   does not need it; a "make it square" would.
3. **A text clip's `style.y` is ignored without a word** (#150, fixed). The first try put the
   title at `style.y` 0.15; it said `Done` and showed in the middle. A text clip is placed by
   `position`, and the reply now warns about `style.y` and the other caption-only fields.
4. **`add_media` does not say how long the clips are** (#151, fixed). The agent needed a
   `summary` or `get_project` before it could plan the cut. The reply now gives each clip's place
   and length, and `added` in `structuredContent` the numbers.

Not gaps, but worth knowing for the recording:

- `add_media` and `apply_batch` move the rev by one per operation (rev 3 to 9 for three files),
  while each is one change and one undo step. `undo` takes the whole call back.
- The 1080p render takes about 8 s on an M1 Pro, and the whole test about 17 s.
- Over MCP, `transcribe` downloads about 190 MB of models on its first call. Download them before
  the recording, and rehearse the `transcribe_status` loop; this test uses fixed captions instead.
- Picking the best parts from the transcript is not rehearsed: the cut uses fixed in and out points.
- #33's "Undo the title." can read as a request to the agent (MCP `undo`); here the person undoes
  it from the CLI. There is no undo by clip, so the person needs `tandemcut log` to find the
  change's number (#22 here).
