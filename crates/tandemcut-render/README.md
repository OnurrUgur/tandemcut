# tandemcut-render

The streaming render pipeline: a CPU reference path first, then the wgpu compositor, plus the audio mixer. Frames flow through bounded queues and are never buffered in full. Used for both export and preview. See decisions D3 and D10.

`render()` writes a project's video track and its sound to an MP4 (#12): H.264 on VideoToolbox and
AAC, at QoS "utility", with at most `min(4, cores / 2)` threads and queues of four frames. It
writes to a hidden file next to the output and renames it onto the output only when it succeeds,
removes such files left by killed renders, and refuses an output that is one of the project's
files.

The captions of every subtitle track are burned in after composition (#16): each track becomes a
libass script (`tandemcut_core::caption::to_ass`) and is drawn with `tandemcut-ass` on the compose
thread. A track's font asset is found by the name inside the file (its full name, such as
`Inter Bold`); a font no one has falls back to the computer's default. A frame with no caption
goes on as it is, and a frame that shows again under the same captions is drawn once. Captions are
on the same frame grid as clips, at any frame rate: each shows from frame `round(start × fps)` up
to, not including, `round(end × fps)`. The scripts drawn here count one centisecond per frame,
since ASS centiseconds are too coarse to land between frames (an exported `.ass` keeps seconds).

The benchmark D10 asks for, 10 minutes of 1080p with 20 cuts and a caption every two seconds,
checks every frame and prints speed, memory and CPU:

```sh
cargo test --release -p tandemcut-render --test render -- --ignored --nocapture
```
