# FFmpeg in TandemCut

TandemCut uses [FFmpeg](https://ffmpeg.org) 9.1 to read and write media. The FFmpeg libraries shipped with TandemCut are licensed under the **GNU Lesser General Public License, version 2.1 or later** (LGPL-2.1-or-later). They are linked dynamically, as separate `.dylib` files, so you can replace them with your own build. TandemCut itself is MIT OR Apache-2.0; see decision D2 in [docs/decisions.md](../../docs/decisions.md).

This file is our LGPL source offer. It names the exact source and configuration of the FFmpeg we ship, so anyone can rebuild the same libraries.

## Source

| | |
|---|---|
| Version | FFmpeg 9.1 (git tag `n9.1`) |
| Tarball | https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz |
| SHA-256 | `1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433` |
| Signature | https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz.asc, by the FFmpeg release signing key `FCF9 86EA 15E6 E293 A564 4F10 B432 2F04 D676 58D8` |
| Changes | None. We ship FFmpeg unmodified. |

## Configuration

[`scripts/build-ffmpeg-lgpl.sh`](../../scripts/build-ffmpeg-lgpl.sh) builds the libraries on macOS (Apple Silicon). It checks the tarball's SHA-256, then runs this configure line:

```sh
./configure \
    --prefix=<repo>/vendor/ffmpeg/9.1 \
    --disable-gpl --disable-nonfree \
    --enable-shared --disable-static \
    --disable-programs --disable-doc --disable-avdevice --disable-network \
    --disable-autodetect --enable-pthreads --enable-zlib \
    --enable-videotoolbox --enable-audiotoolbox \
    --disable-everything \
    --enable-protocol=file,pipe \
    --enable-demuxer=mov,matroska,mp3,wav,aiff,caf,aac,flac,ogg,gif,image2,image_png_pipe,image_jpeg_pipe,image_bmp_pipe,image_webp_pipe,image_tiff_pipe,image_gif_pipe \
    --enable-muxer=mp4,mov,wav,image2 \
    --enable-decoder=h264,hevc,prores,vp9,png,mjpeg,bmp,webp,tiff,gif,aac,alac,mp3,mp3float,flac,vorbis,opus,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_s32be,pcm_f32le,pcm_f32be \
    --enable-hwaccel=h264_videotoolbox,hevc_videotoolbox,prores_videotoolbox,vp9_videotoolbox \
    --enable-encoder=h264_videotoolbox,hevc_videotoolbox,aac,aac_at,png \
    --enable-parser=h264,hevc,vp9,aac,mpegaudio,flac,vorbis,opus,png,mjpeg,bmp,webp,gif \
    --enable-bsf=h264_mp4toannexb,hevc_mp4toannexb,aac_adtstoasc \
    --enable-filter=format,aformat,scale,aresample,null,anull
```

The script then checks two things:

- Every component above is really enabled. `configure` silently skips a name it does not know.
- FFmpeg's configuration reports the LGPL license.

The test `linked_ffmpeg_is_lgpl` in `crates/tandemcut-media` checks the license again at run time, as each linked library reports it. It fails in a release build that links a GPL FFmpeg.

## What is left out, and why

- `--enable-gpl`, `--enable-nonfree`, libx264, libx265 and OpenH264 are left out. H.264 and HEVC are encoded with Apple's VideoToolbox (decision D2).
- The external libraries are zlib (PNG), VideoToolbox and AudioToolbox, all part of macOS. No other external library is linked.
- Network protocols and devices are left out. TandemCut reads and writes local files only.

## Rebuilding

```sh
scripts/build-ffmpeg-lgpl.sh
PKG_CONFIG_PATH="$PWD/vendor/ffmpeg/9.1/lib/pkgconfig" cargo test --release -p tandemcut-media
```

The libraries keep their absolute install path as their install name. The signed app bundle (issue #40) rewrites it with `install_name_tool` when it copies them into `Contents/Frameworks`.

FFmpeg also embeds the configure line, including the absolute `--prefix`, in `libavutil` (`avutil_configuration()`). A build on a developer's machine therefore carries that machine's home path. Release libraries are built in CI (issue #40), where the path is the runner's.
