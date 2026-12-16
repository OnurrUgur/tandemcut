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
#   index.mp4          H.264 lossless 64x48, 30 fps, 4 s (120 frames), a keyframe each second, every
#                      pixel's luma 16 + 2 × the frame's index: a decoder can tell which frame it got
#   index-vfr.mp4      index.mp4 without frames 30 to 59 and without each frame whose index n has
#                      n mod 7 = 3; frames keep their times, so the gaps between them vary
#   index-rotated.mp4  index.mp4 with a display matrix that turns it 90° counterclockwise: 48x64
#   index-vt.mp4       index.mp4's frames as H.264 High 4:2:0 at 128x96, with B-frames: what
#                      VideoToolbox decodes (it refuses index.mp4's lossless profile and small size).
#                      Same luma, within 1
#   index-vt-vfr.mp4   index-vt.mp4 without index-vfr.mp4's dropped frames
#   index-vt-rotated.mp4  index-vt.mp4 turned like index-rotated.mp4: 96x128
#   index-vt-hevc.mp4  index-vt.mp4 as HEVC Main
#   index-vt-open-gop.mp4  index-vt.mp4 with open GOPs: a keyframe each 2 s that is not an IDR, so
#                      the B-frames shown just before it refer to frames before it
#   video-raw-bframes.mp4  H.264 with 3 B-frames, 320x240, 30 fps, 2 s, copied from a raw
#                      stream: its guessed timestamps put the last frame before the one ahead
#   index-vt-open-gop.ts  index-vt-open-gop.mp4 in MPEG-TS, which has no index: a seek lands
#                      between keyframes, and the file starts at 1.47 s
#   video-full-range.mp4  H.264 640x360, 30 fps, 2 s, full range (yuvj420p), as many phones write it
#   video-hevc-10bit.mp4  HEVC Main 10 640x360, 30 fps, 2 s
#   video-hevc-444-full-range.mp4  HEVC 4:4:4 640x360, 30 fps, 2 s, full range
#   sine.wav           PCM 32-bit float mono 48 kHz, 4 s, 0.25 × sin(2π · 440 Hz · t)
#   ramp.wav           PCM 32-bit float mono 48 kHz, 4 s, sample n is (n + 1) / 2^20: a mixer can
#                      tell which source sample it got
#   chirp.ts           H.264 320x240, 30 fps, 8 s, with AAC stereo 48 kHz, in MPEG-TS: the sound
#                      is a chirp, 0.3 × sin(2π (200 t + 150 t²)), so each stretch of it is found in
#                      one place only. The file starts at about 1.4 s and has no index
#   chirp-gap.ts       two MPEG-TS files joined, as a paused recording or cut-and-joined files leave
#                      them: 4 s of chirp.ts's picture and sound, then a jump in the timestamps, then
#                      4 s more whose sound goes on with the chirp from 4 s, starting at about
#                      99.93 s. Nothing in the file covers the time between
#   chirp-jitter.ts    chirp.ts's 8 s of sound alone, made the same way, with every 20th AAC packet
#                      stamped 15 ms late, as timing jitter leaves a file: the sound itself does
#                      not move
#   chirp-late.ts      chirp-jitter.ts with every AAC packet from the 100th on stamped 15 ms late
#                      instead: an offset that persists, so 15 ms of silence before the 100th
#   chirp-back.ts      chirp-jitter.ts with packets 100 to 193 each stamped 15 ms before the last
#                      one ends, and those after them on as the 193rd: 94 overlaps in a row
#   chirp-end.ts       chirp-jitter.ts with only its last AAC packet (the 376th) stamped 12 ms
#                      early, as some encoders leave the last frame of a file
#   chirp-joined.mp4   two MP4 files of AAC stereo 48 kHz joined with FFmpeg's concat demuxer:
#                      4 s of the chirp, then 4 s of a 440 Hz cosine, so the second starts at full
#                      level and a cut at the join would show. The join overlaps by the encoder
#                      delay, about 40 ms, and the first file's padding is near silence
#   sine.mp3           MP3 stereo 48 kHz, 4 s of a 440 Hz cosine, so it starts at full level, from
#                      LAME, whose encoder delay FFmpeg trims off the first frame
#   index-long-gop.mp4  H.264 High 128x96 at a 10 fps clock, with B-frames and one keyframe only,
#                      luma 16 + 2 × the frame's index as in index.mp4, frames 30 to 39 dropped.
#                      The video starts at 0.5 s; AAC stereo 48 kHz audio from 0 to 9 s. A long GOP,
#                      as screen recordings have, for the preview copies (#122)
#   image-cut.jpg      a JPEG 640x480 cut to its first 40%, as a copy that stopped halfway leaves it
#   video-damaged.mp4  H.264 320x240, 25 fps, 4 s, no audio, a keyframe each second, no B-frames,
#                      with 256 bytes about 60% into the stream written over: frames from about
#                      2.4 s are damaged, the rest decode whole
#   video-damaged-hevc.mp4  the same in HEVC, with a decoded picture hash after each frame
#                      (x265 --hash 1, MD5), the one way FFmpeg finds damage in HEVC (#131)
#   demo-clip-1.mp4    H.264 360x640 (vertical, as a phone films), 30 fps, 18 s, with AAC stereo
#                      48 kHz, a 330 Hz tone: one of Demo 2's three clips (#125)
#   demo-clip-2.mp4    demo-clip-1.mp4 with SMPTE bars and a 440 Hz tone
#   demo-clip-3.mp4    demo-clip-1.mp4 with testsrc and a 550 Hz tone
#   demo-music.m4a     AAC stereo 48 kHz, 50 s, a 220 Hz tone that swells twice a second: Demo 2's
#                      music
#   flash-beep-late.mp4  H.264 160x90, 30 fps, 2 s, black (luma 16) but white (235) for frames 15
#                      to 17, from 0.5 s; AAC stereo 48 kHz whose stream starts 0.5 s after the
#                      video (FFmpeg stamps its first packet, the encoder delay, at 0.478 s) with a
#                      1 kHz beep for its first 0.1 s: the beep belongs with the flash (#153)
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

INDEX="color=c=gray:s=64x48:r=30:d=4,format=yuv420p,geq=lum='16+2*N':cb=128:cr=128"
ff -f lavfi -i "$INDEX" -c:v libx264 -qp 0 -g 30 -pix_fmt yuv420p "$OUT/index.mp4"
ff -f lavfi -i "$INDEX,select='not(between(n,30,59))*not(eq(mod(n,7),3))'" -fps_mode vfr \
    -c:v libx264 -qp 0 -g 30 -pix_fmt yuv420p "$OUT/index-vfr.mp4"
ff -display_rotation:v:0 90 -i "$OUT/index.mp4" -c copy "$OUT/index-rotated.mp4"

VT="color=c=gray:s=128x96:r=30:d=4,format=yuv420p,geq=lum='16+2*N':cb=128:cr=128"
ff -f lavfi -i "$VT" -c:v libx264 -profile:v high -qp 8 -g 30 -pix_fmt yuv420p "$OUT/index-vt.mp4"
ff -f lavfi -i "$VT,select='not(between(n,30,59))*not(eq(mod(n,7),3))'" -fps_mode vfr \
    -c:v libx264 -profile:v high -qp 8 -g 30 -pix_fmt yuv420p "$OUT/index-vt-vfr.mp4"
ff -display_rotation:v:0 90 -i "$OUT/index-vt.mp4" -c copy "$OUT/index-vt-rotated.mp4"
ff -f lavfi -i "$VT" -c:v libx265 -x265-params log-level=error:keyint=30:min-keyint=30 -qp 8 \
    -tag:v hvc1 -pix_fmt yuv420p "$OUT/index-vt-hevc.mp4"
ff -f lavfi -i "$VT" -c:v libx264 -profile:v high -qp 8 -x264-params open-gop=1:keyint=60:bframes=3 \
    -pix_fmt yuv420p "$OUT/index-vt-open-gop.mp4"
ff -i "$OUT/index-vt-open-gop.mp4" -c copy "$OUT/index-vt-open-gop.ts"
ff -f lavfi -i "testsrc2=size=320x240:rate=30:duration=2" -c:v libx264 -bf 3 -f h264 \
    "$OUT/video-raw-bframes.h264"
ff -i "$OUT/video-raw-bframes.h264" -c copy "$OUT/video-raw-bframes.mp4"
rm "$OUT/video-raw-bframes.h264"
ff -f lavfi -i "testsrc2=size=640x360:rate=30:duration=2" \
    -c:v libx264 -pix_fmt yuvj420p -color_range pc "$OUT/video-full-range.mp4"
ff -f lavfi -i "testsrc2=size=640x360:rate=30:duration=2" \
    -c:v libx265 -x265-params log-level=error -pix_fmt yuv420p10le -tag:v hvc1 \
    "$OUT/video-hevc-10bit.mp4"
ff -f lavfi -i "testsrc2=size=640x360:rate=30:duration=2" \
    -c:v libx265 -x265-params log-level=error -pix_fmt yuv444p -color_range pc -tag:v hvc1 \
    "$OUT/video-hevc-444-full-range.mp4"

ff -f lavfi -i "aevalsrc=0.25*sin(2*PI*440*t):s=48000:d=4" -c:a pcm_f32le "$OUT/sine.wav"
ff -f lavfi -i "aevalsrc=(n+1)/1048576:s=48000:d=4" -c:a pcm_f32le "$OUT/ramp.wav"
ff -f lavfi -i "testsrc2=size=320x240:rate=30:duration=8" \
    -f lavfi -i "aevalsrc=0.3*sin(2*PI*(200*t+150*t*t)):s=48000:d=8" \
    -map 0:v -map 1:a -ac 2 -c:v libx264 -g 60 -bf 2 -pix_fmt yuv420p -c:a aac -b:a 192k \
    -shortest -f mpegts "$OUT/chirp.ts"
# The second part's timestamps start 100 s later; MPEG-TS starts each file at about 1.4 s.
ff -f lavfi -i "testsrc2=size=320x240:rate=30:duration=4" \
    -f lavfi -i "aevalsrc=0.3*sin(2*PI*(200*t+150*t*t)):s=48000:d=4" \
    -map 0:v -map 1:a -ac 2 -c:v libx264 -g 60 -bf 2 -pix_fmt yuv420p -c:a aac -b:a 192k \
    -shortest -f mpegts "$OUT/chirp-gap-1.ts"
ff -f lavfi -i "testsrc2=size=320x240:rate=30:duration=4" \
    -f lavfi -i "aevalsrc=0.3*sin(2*PI*(200*(t+4)+150*(t+4)*(t+4))):s=48000:d=4" \
    -map 0:v -map 1:a -ac 2 -c:v libx264 -g 60 -bf 2 -pix_fmt yuv420p -c:a aac -b:a 192k \
    -shortest -output_ts_offset 100 -f mpegts "$OUT/chirp-gap-2.ts"
cat "$OUT/chirp-gap-1.ts" "$OUT/chirp-gap-2.ts" > "$OUT/chirp-gap.ts"
rm "$OUT/chirp-gap-1.ts" "$OUT/chirp-gap-2.ts"
ff -f lavfi -i "aevalsrc=0.3*sin(2*PI*(200*t+150*t*t)):s=48000:d=8" -ac 2 -c:a aac -b:a 192k \
    "$OUT/chirp-jitter.m4a"
ff -i "$OUT/chirp-jitter.m4a" -map 0 -c copy \
    -bsf:a "setts=ts=TS+if(eq(mod(N\\,20)\\,10)\\,720\\,0)" -pes_payload_size 0 \
    -f mpegts "$OUT/chirp-jitter.ts"
ff -i "$OUT/chirp-jitter.m4a" -map 0 -c copy \
    -bsf:a "setts=ts=TS+if(gte(N\\,100)\\,720\\,0)" -pes_payload_size 0 \
    -f mpegts "$OUT/chirp-late.ts"
ff -i "$OUT/chirp-jitter.m4a" -map 0 -c copy \
    -bsf:a "setts=ts=TS-720*min(max(N-99\\,0)\\,94)" -pes_payload_size 0 \
    -f mpegts "$OUT/chirp-back.ts"
ff -i "$OUT/chirp-jitter.m4a" -map 0 -c copy \
    -bsf:a "setts=ts=TS-if(eq(N\\,375)\\,576\\,0)" -pes_payload_size 0 \
    -f mpegts "$OUT/chirp-end.ts"
rm "$OUT/chirp-jitter.m4a"
ff -f lavfi -i "aevalsrc=0.3*sin(2*PI*(200*t+150*t*t)):s=48000:d=4" -ac 2 -c:a aac -b:a 192k \
    "$OUT/chirp-join-1.mp4"
ff -f lavfi -i "aevalsrc=0.3*cos(2*PI*440*t):s=48000:d=4" -ac 2 \
    -c:a aac -b:a 192k "$OUT/chirp-join-2.mp4"
printf "file '%s'\nfile '%s'\n" "$OUT/chirp-join-1.mp4" "$OUT/chirp-join-2.mp4" > "$OUT/chirp-join.txt"
ff -f concat -safe 0 -i "$OUT/chirp-join.txt" -c copy "$OUT/chirp-joined.mp4"
rm "$OUT/chirp-join-1.mp4" "$OUT/chirp-join-2.mp4" "$OUT/chirp-join.txt"
ff -f lavfi -i "aevalsrc=0.25*cos(2*PI*440*t):s=48000:d=4" -ac 2 -c:a libmp3lame -b:a 128k \
    "$OUT/sine.mp3"
ff -itsoffset 0.5 -f lavfi \
    -i "color=c=gray:s=128x96:r=10:d=8,format=yuv420p,geq=lum='16+2*N':cb=128:cr=128,select='not(between(n,30,39))'" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=9" \
    -map 0:v -map 1:a -fps_mode vfr -c:v libx264 -profile:v high -qp 8 -g 1000 -keyint_min 1000 \
    -sc_threshold 0 -pix_fmt yuv420p -c:a aac -ac 2 -b:a 96k "$OUT/index-long-gop.mp4"

# Damaged files (#106), cut and overwritten with head and dd. The bytes overwritten are the same
# with any FFmpeg, but libx264's output, and so which frame they hit, can differ a little.
ff -f lavfi -i "testsrc2=size=640x480:rate=1" -frames:v 1 -q:v 3 "$OUT/image-whole.jpg"
SIZE=$(wc -c < "$OUT/image-whole.jpg")
head -c $((SIZE * 2 / 5)) "$OUT/image-whole.jpg" > "$OUT/image-cut.jpg"
rm "$OUT/image-whole.jpg"
ff -f lavfi -i "testsrc2=size=320x240:rate=25:duration=4" \
    -c:v libx264 -g 25 -bf 0 -pix_fmt yuv420p -f h264 "$OUT/video-damaged.h264"
SIZE=$(wc -c < "$OUT/video-damaged.h264")
yes TANDEMCUT-DAMAGE | head -c 256 > "$OUT/damage.bin"
dd if="$OUT/damage.bin" of="$OUT/video-damaged.h264" bs=1 seek=$((SIZE * 3 / 5)) conv=notrunc \
    2>/dev/null
ff -framerate 25 -i "$OUT/video-damaged.h264" -c copy "$OUT/video-damaged.mp4"
# x265's output depends on its threads, from the core count unless set: with 3 or fewer, x265 4.3's
# stream puts a slice header under the overwritten bytes, which FFmpeg drops without a hash check.
ff -f lavfi -i "testsrc2=size=320x240:rate=25:duration=4" -c:v libx265 \
    -x265-params log-level=error:keyint=25:min-keyint=25:bframes=0:hash=1:pools=4:frame-threads=2 \
    -pix_fmt yuv420p -f hevc "$OUT/video-damaged.hevc"
SIZE=$(wc -c < "$OUT/video-damaged.hevc")
dd if="$OUT/damage.bin" of="$OUT/video-damaged.hevc" bs=1 seek=$((SIZE * 3 / 5)) conv=notrunc \
    2>/dev/null
ff -framerate 25 -i "$OUT/video-damaged.hevc" -c copy -tag:v hvc1 "$OUT/video-damaged-hevc.mp4"
rm "$OUT/damage.bin" "$OUT/video-damaged.h264" "$OUT/video-damaged.hevc"

# Demo 2's media (#125): three vertical phone-like clips and a music file, longer than the
# 45-second edit so that the agent trims them.
ff -f lavfi -i "testsrc2=size=360x640:rate=30:duration=18" \
    -f lavfi -i "sine=frequency=330:sample_rate=48000:duration=18" \
    -map 0:v -map 1:a -ac 2 -c:v libx264 -crf 32 -pix_fmt yuv420p -c:a aac -b:a 64k -shortest \
    -movflags +faststart "$OUT/demo-clip-1.mp4"
ff -f lavfi -i "smptebars=size=360x640:rate=30:duration=18" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=18" \
    -map 0:v -map 1:a -ac 2 -c:v libx264 -crf 32 -pix_fmt yuv420p -c:a aac -b:a 64k -shortest \
    -movflags +faststart "$OUT/demo-clip-2.mp4"
ff -f lavfi -i "testsrc=size=360x640:rate=30:duration=18" \
    -f lavfi -i "sine=frequency=550:sample_rate=48000:duration=18" \
    -map 0:v -map 1:a -ac 2 -c:v libx264 -crf 32 -pix_fmt yuv420p -c:a aac -b:a 64k -shortest \
    -movflags +faststart "$OUT/demo-clip-3.mp4"
ff -f lavfi -i "aevalsrc=0.2*sin(2*PI*220*t)*(0.6+0.4*sin(2*PI*2*t)):s=48000:d=50" -ac 2 \
    -c:a aac -b:a 64k "$OUT/demo-music.m4a"

# Audio that starts after the video (#153): the beep plays with the flash, 0.5 s in.
ff -f lavfi \
    -i "color=c=black:s=160x90:r=30:d=2,format=yuv420p,geq=lum='if(between(N\\,15\\,17)\\,235\\,16)':cb=128:cr=128" \
    -itsoffset 0.5 -f lavfi -i "aevalsrc='if(lt(t\\,0.1)\\,0.5*sin(2*PI*1000*t)\\,0)':s=48000:d=1.5" \
    -map 0:v -map 1:a -c:v libx264 -pix_fmt yuv420p -c:a aac -ac 2 -b:a 96k \
    "$OUT/flash-beep-late.mp4"
