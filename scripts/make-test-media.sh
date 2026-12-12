#!/bin/sh
# Makes small test media with the `ffmpeg` command, for the probe tests (#9) and later the decode
# tests (#10). Nothing it makes is committed.
#
#   scripts/make-test-media.sh [OUT_DIR]      default OUT_DIR: target/test-media
#
# The fixtures, by name. Other tests rely on these names and contents: add new ones, never change
# or rename these.
#
#   video.mp4          H.264 640x360, 30 fps, 3 s, with AAC stereo 48 kHz audio (testsrc2 + sine)
#   video-silent.mp4   H.264 320x240, 25 fps, 2 s, no audio
#   video-rotated.mp4  video.mp4 with a display matrix that turns it 90° counterclockwise
#                      (as a phone writes it): 360x640 on screen
#   video-vfr.mp4      H.264 320x240, 3 s at a 30 fps clock with frames 30 to 59 dropped: variable
#                      frame rate
#   audio.wav          PCM 16-bit mono 44.1 kHz, 2 s
#   audio.m4a          AAC stereo 48 kHz, 2 s
#   image.png          PNG 200x100
#   image.jpg          JPEG 200x100
#
# Any FFmpeg 6 or newer works, Homebrew's included: these files are only test input.
set -eu

if ! command -v ffmpeg >/dev/null 2>&1; then
    echo "make-test-media: the ffmpeg command is not installed (macOS: brew install ffmpeg)" >&2
    exit 1
fi

ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT=${1:-"$ROOT/target/test-media"}
mkdir -p "$OUT"

ff() {
    ffmpeg -nostdin -hide_banner -loglevel error -y "$@"
}

ff -f lavfi -i "testsrc2=size=640x360:rate=30:duration=3" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=3" \
    -map 0:v -map 1:a -ac 2 \
    -c:v h264 -pix_fmt yuv420p -c:a aac -b:a 96k -shortest -movflags +faststart \
    "$OUT/video.mp4"

ff -f lavfi -i "testsrc2=size=320x240:rate=25:duration=2" \
    -c:v h264 -pix_fmt yuv420p "$OUT/video-silent.mp4"

ff -display_rotation:v:0 90 -i "$OUT/video.mp4" -c copy "$OUT/video-rotated.mp4"

ff -f lavfi -i "testsrc2=size=320x240:rate=30:duration=3" \
    -vf "select='not(between(n,30,59))'" -fps_mode vfr \
    -c:v h264 -pix_fmt yuv420p "$OUT/video-vfr.mp4"

ff -f lavfi -i "sine=frequency=330:sample_rate=44100:duration=2" \
    -c:a pcm_s16le "$OUT/audio.wav"

ff -f lavfi -i "sine=frequency=550:sample_rate=48000:duration=2" \
    -ac 2 -c:a aac -b:a 96k "$OUT/audio.m4a"

ff -f lavfi -i "testsrc2=size=200x100:rate=1" -frames:v 1 "$OUT/image.png"
ff -f lavfi -i "testsrc2=size=200x100:rate=1" -frames:v 1 -q:v 3 "$OUT/image.jpg"

echo "Test media in $OUT"
