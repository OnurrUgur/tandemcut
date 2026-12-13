# tandemcut-render

The streaming render pipeline: a CPU reference path first, then the wgpu compositor, plus the audio mixer. Frames flow through bounded queues and are never buffered in full. Used for both export and preview. See decisions D3 and D10.

`render()` writes a project's video track and its sound to an MP4 (#12): H.264 on VideoToolbox and
AAC, at QoS "utility", with at most `min(4, cores / 2)` threads and queues of four frames. It
writes to a hidden file next to the output and renames it onto the output only when it succeeds,
removes such files left by killed renders, and refuses an output that is one of the project's
files. The
benchmark D10 asks for, 10 minutes of 1080p with 20 cuts, checks every frame and prints speed,
memory and CPU:

```sh
cargo test --release -p tandemcut-render --test render -- --ignored --nocapture
```
