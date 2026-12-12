#!/bin/sh
# Builds FFmpeg 9.1 as LGPL-only shared libraries for TandemCut releases (decision D2).
#
#   scripts/build-ffmpeg-lgpl.sh
#
# Output: vendor/ffmpeg/9.1/{lib,include,lib/pkgconfig} (gitignored). Build and test against it with
#   PKG_CONFIG_PATH="$PWD/vendor/ffmpeg/9.1/lib/pkgconfig" cargo test --release -p tandemcut-media
#
# Development does not need this: `brew install ffmpeg pkg-config` is enough, but Homebrew's FFmpeg
# contains GPL parts, so it is never shipped. THIRD_PARTY/ffmpeg/BUILD.md records this exact
# configuration; it is our LGPL source offer. Keep the two in step.
#
# Never add --enable-gpl, --enable-nonfree, libx264, libx265 or OpenH264: H.264 and HEVC are
# encoded with VideoToolbox.
set -eu

VERSION=9.1
SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433
URL="https://ffmpeg.org/releases/ffmpeg-$VERSION.tar.xz"

ROOT=$(cd "$(dirname "$0")/.." && pwd)
PREFIX="$ROOT/vendor/ffmpeg/$VERSION"
WORK="${TMPDIR:-/tmp}/tandemcut-ffmpeg-$VERSION"
TARBALL="$WORK/ffmpeg-$VERSION.tar.xz"

if [ "$(uname -s)" != Darwin ]; then
    echo "This script builds the macOS release libraries; run it on a Mac." >&2
    exit 1
fi

mkdir -p "$WORK"
if [ ! -f "$TARBALL" ]; then
    echo "Downloading $URL"
    curl -fL --retry 3 -o "$TARBALL.part" "$URL"
    mv "$TARBALL.part" "$TARBALL"
fi
if ! echo "$SHA256  $TARBALL" | shasum -a 256 -c -; then
    rm -f "$TARBALL"
    echo "The tarball does not match the pinned SHA-256; deleted it. Not building." >&2
    exit 1
fi

rm -rf "$WORK/src"
mkdir -p "$WORK/src"
tar -xJf "$TARBALL" -C "$WORK/src" --strip-components 1
cd "$WORK/src"

# Only what TandemCut reads and writes. Media files: mov/mp4, matroska/webm, mp3, wav, aiff, caf,
# aac, flac, ogg, and png, jpeg, bmp, webp, tiff and gif pictures in; mp4/mov and png out. H.264 and
# HEVC are encoded with VideoToolbox. The pictures must match IMAGE_CODECS in
# crates/tandemcut-media/src/probe.rs; a test there checks it.
PROTOCOLS="file pipe"
DEMUXERS="mov matroska mp3 wav aiff caf aac flac ogg gif image2 image_png_pipe image_jpeg_pipe
    image_bmp_pipe image_webp_pipe image_tiff_pipe image_gif_pipe"
MUXERS="mp4 mov wav image2"
DECODERS="h264 hevc prores vp9 png mjpeg bmp webp tiff gif aac alac mp3 mp3float flac vorbis opus
    pcm_s16le pcm_s16be pcm_s24le pcm_s24be pcm_s32le pcm_s32be pcm_f32le pcm_f32be"
HWACCELS="h264_videotoolbox hevc_videotoolbox prores_videotoolbox vp9_videotoolbox"
ENCODERS="h264_videotoolbox hevc_videotoolbox aac aac_at png"
PARSERS="h264 hevc vp9 aac mpegaudio flac vorbis opus png mjpeg bmp webp gif"
BSFS="h264_mp4toannexb hevc_mp4toannexb aac_adtstoasc"
FILTERS="format aformat scale aresample null anull"

list() { echo $1 | tr ' ' ','; }

# --disable-autodetect keeps the build the same on every machine: each external library it needs
# is enabled by name.
./configure \
    --prefix="$PREFIX" \
    --disable-gpl \
    --disable-nonfree \
    --enable-shared \
    --disable-static \
    --disable-programs \
    --disable-doc \
    --disable-avdevice \
    --disable-network \
    --disable-autodetect \
    --enable-pthreads \
    --enable-zlib \
    --enable-videotoolbox \
    --enable-audiotoolbox \
    --disable-everything \
    --enable-protocol="$(list "$PROTOCOLS")" \
    --enable-demuxer="$(list "$DEMUXERS")" \
    --enable-muxer="$(list "$MUXERS")" \
    --enable-decoder="$(list "$DECODERS")" \
    --enable-hwaccel="$(list "$HWACCELS")" \
    --enable-encoder="$(list "$ENCODERS")" \
    --enable-parser="$(list "$PARSERS")" \
    --enable-bsf="$(list "$BSFS")" \
    --enable-filter="$(list "$FILTERS")"

# configure ignores a name it does not know, so check that every component is really in.
missing=""
check() {
    kind=$1
    shift
    for name in "$@"; do
        macro="CONFIG_$(echo "${name}_$kind" | tr '[:lower:]' '[:upper:]') 1"
        grep -q "#define $macro\$" config_components.h || missing="$missing ${name}_$kind"
    done
}
check protocol $PROTOCOLS
check demuxer $DEMUXERS
check muxer $MUXERS
check decoder $DECODERS
check hwaccel $HWACCELS
check encoder $ENCODERS
check parser $PARSERS
check bsf $BSFS
check filter $FILTERS
if [ -n "$missing" ]; then
    echo "Not enabled by configure:$missing" >&2
    exit 1
fi
case "$(grep 'define FFMPEG_LICENSE' config.h)" in
    *'"LGPL'*) ;;
    *) echo "Not an LGPL configuration: $(grep 'define FFMPEG_LICENSE' config.h)" >&2; exit 1 ;;
esac

make -j"$(sysctl -n hw.ncpu)"
rm -rf "$PREFIX"
make install
echo "Built LGPL FFmpeg $VERSION into $PREFIX"
