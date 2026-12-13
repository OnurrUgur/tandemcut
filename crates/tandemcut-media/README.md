# tandemcut-media

Thin wrapper over FFmpeg (through `ffmpeg-next`): probe media files, decode a time range frame-accurately, encode H.264/AAC. FFmpeg is LGPL and linked dynamically; see decision D2.

Development links Homebrew's FFmpeg (`brew install ffmpeg pkg-config`). Releases link the LGPL-only build from `scripts/build-ffmpeg-lgpl.sh`; `tests/media.rs` checks the license at run time and fails in a release build against a GPL FFmpeg.

```sh
scripts/build-ffmpeg-lgpl.sh
PKG_CONFIG_PATH="$PWD/vendor/ffmpeg/9.1/lib/pkgconfig" cargo test --release -p tandemcut-media
```

Video decodes in software by default; `VideoOptions::hardware` turns on VideoToolbox, with a fallback to software wherever it cannot decode. To compare their speed on a Mac:

```sh
cargo run --release -p tandemcut-media --example decode_speed [FILE ...]
```
