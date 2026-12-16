#!/bin/sh
# Peak memory while rendering 1080p30 projects of several lengths (#13, decision D10). macOS only:
# it reads `/usr/bin/time -l`.
#
#   bench/memory.sh [MINUTES ...]        whole minutes, shortest first; default: 1 10 60
#   PROJECTS=single bench/memory.sh      the projects to render; default: single layered
#
# 1. Makes a 5-minute 1080p30 source with the ffmpeg command, once: testsrc2 and a 440 Hz sine,
#    H.264 at 12 Mbit/s with a keyframe every 2 s, AAC. And a 600×300 PNG with alpha. Kept in
#    target/bench-media.
# 2. For each project and length, renders with the render_memory example under
#    `/usr/bin/time -l`:
#    - single: 30-second clips cut from the source (a cut every 30 s), on one track;
#    - layered: #22's project (#140): those clips, a picture in picture of other clips on a
#      second track, the PNG over the whole length and a caption every 4 s. It renders on the
#      engine TandemCut picks: the GPU where the Mac has one, the CPU otherwise.
# 3. Writes bench/results/<date>-<commit>.json and .md and prints the table.
#
# Records the maximum resident set size and the peak memory footprint of each run, and fails
# when the maximum resident set size is
#   - over MAX_PEAK_MB for the single project: by default 300 on a real Mac (#12) and 500 in a
#     virtual machine, such as CI's (D10), where H.264 decodes in software;
#   - over MAX_LAYERED_PEAK_MB, default 500, for the layered project (#22, D10); or
#   - more than MAX_GROWTH_MB, default 50, above the run of the same project before it (10
#     minutes against 1, 60 against 10): memory must stay flat.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
MINUTES=${*:-1 10 60}
PROJECTS=${PROJECTS:-single layered}

# Whole numbers of 1 or more only.
whole() {
    case $2 in
    '' | *[!0-9]* | 0*)
        echo "$1 must be a whole number of 1 or more, not \"$2\"" >&2
        exit 2
        ;;
    esac
}
for m in $MINUTES; do
    whole minutes "$m"
done
for p in $PROJECTS; do
    case $p in
    single | layered) ;;
    *)
        echo "PROJECTS takes single and layered, not \"$p\"" >&2
        exit 2
        ;;
    esac
done
if [ "$(uname)" != Darwin ]; then
    echo "bench/memory.sh runs on macOS only (it reads /usr/bin/time -l)" >&2
    exit 2
fi
command -v ffmpeg >/dev/null || {
    echo "the ffmpeg command is missing (brew install ffmpeg)" >&2
    exit 2
}

VIRTUAL=$(sysctl -n kern.hv_vmm_present 2>/dev/null || echo 0)
if [ -n "${MAX_PEAK_MB:-}" ]; then
    LIMIT_WHY="set by MAX_PEAK_MB"
elif [ "$VIRTUAL" = 1 ]; then
    MAX_PEAK_MB=500
    LIMIT_WHY="the default in a virtual machine, D10"
else
    MAX_PEAK_MB=300
    LIMIT_WHY="the default on a real Mac, #12"
fi
MAX_LAYERED_PEAK_MB=${MAX_LAYERED_PEAK_MB:-500}
MAX_GROWTH_MB=${MAX_GROWTH_MB:-50}
whole MAX_PEAK_MB "$MAX_PEAK_MB"
whole MAX_LAYERED_PEAK_MB "$MAX_LAYERED_PEAK_MB"
whole MAX_GROWTH_MB "$MAX_GROWTH_MB"
echo "limits: peak memory under $MAX_PEAK_MB MB for the single project ($LIMIT_WHY) and $MAX_LAYERED_PEAK_MB MB for the layered one (#22), at most $MAX_GROWTH_MB MB above the run before"

cd "$ROOT"
cargo build --release --locked -p tandemcut-render --example render_memory
BIN="$ROOT/target/release/examples/render_memory"

MEDIA="$ROOT/target/bench-media"
SOURCE="$MEDIA/source-1080p30-5min.mp4"
if [ ! -f "$SOURCE" ]; then
    mkdir -p "$MEDIA"
    echo "making the source: 5 minutes of 1080p30"
    ffmpeg -nostdin -hide_banner -loglevel error -y \
        -f lavfi -i "testsrc2=size=1920x1080:rate=30:duration=300" \
        -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=300" \
        -map 0:v -map 1:a -ac 2 \
        -c:v libx264 -preset ultrafast -g 60 -b:v 12M -maxrate 16M -bufsize 24M -pix_fmt yuv420p \
        -c:a aac -b:a 192k "$SOURCE.part.mp4"
    mv "$SOURCE.part.mp4" "$SOURCE"
fi
IMAGE="$MEDIA/logo-600x300.png"
if [ ! -f "$IMAGE" ]; then
    mkdir -p "$MEDIA"
    ffmpeg -nostdin -hide_banner -loglevel error -y \
        -f lavfi -i "color=c=orange@0.7:s=600x300,format=rgba" -frames:v 1 "$IMAGE.part.png"
    mv "$IMAGE.part.png" "$IMAGE"
fi

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

DATE=$(date -u +%Y-%m-%d)
COMMIT=$(git rev-parse --short HEAD 2>/dev/null || echo unknown)
CPU=$(sysctl -n machdep.cpu.brand_string)
CORES=$(sysctl -n hw.ncpu)
OS=$(sw_vers -productVersion)
if [ "$VIRTUAL" = 1 ]; then
    MACHINE="$CPU, $CORES cores, macOS $OS, virtual machine"
else
    MACHINE="$CPU, $CORES cores, macOS $OS"
fi

RUNS=""
TABLE="| Project | Engine | Minutes | Cuts | Frames | Time | Speed | Peak memory | Peak footprint |
|---|---|---|---|---|---|---|---|---|"
FAILED=""
for p in $PROJECTS; do
    if [ "$p" = layered ]; then
        LIMIT=$MAX_LAYERED_PEAK_MB
        set -- "$IMAGE"
    else
        LIMIT=$MAX_PEAK_MB
        set --
    fi
    PREVIOUS_PEAK=""
    for m in $MINUTES; do
        echo "rendering the $p project, $m minutes"
        # A failed render ends this project's runs, but the rows before it are still written.
        if ! /usr/bin/time -l "$BIN" "$SOURCE" "$m" "$WORK/out.mp4" "$@" >"$WORK/run.json" 2>"$WORK/time.txt"; then
            cat "$WORK/time.txt" >&2
            FAILED="$FAILED
the $p project, $m minutes: the render failed"
            break
        fi
        rm -f "$WORK/out.mp4"
        RUN=$(cat "$WORK/run.json")
        PEAK_BYTES=$(awk '/maximum resident set size/ {print $1}' "$WORK/time.txt")
        if [ -z "$PEAK_BYTES" ]; then
            FAILED="$FAILED
the $p project, $m minutes: /usr/bin/time gave no maximum resident set size"
            break
        fi
        PEAK_MB=$(awk -v b="$PEAK_BYTES" 'BEGIN {printf "%.0f", b / 1048576}')
        # What macOS counts against the process, compressed memory included; older macOS has no line.
        FOOTPRINT_MB=$(awk '/peak memory footprint/ {printf "%.0f", $1 / 1048576}' "$WORK/time.txt")
        field() { echo "$RUN" | sed -n "s/.*\"$1\":\([0-9.]*\).*/\1/p"; }
        ENGINE=$(echo "$RUN" | sed -n 's/.*"engine":"\([a-z]*\)".*/\1/p')
        SECONDS_=$(field seconds)
        SPEED=$(awk -v m="$m" -v s="$SECONDS_" 'BEGIN {printf "%.1f", m * 60 / s}')
        TABLE="$TABLE
| $p | $ENGINE | $m | $(field cuts) | $(field frames) | ${SECONDS_} s | $(field fps) fps, ${SPEED}× real time | $PEAK_MB MB | ${FOOTPRINT_MB:-?} MB |"
        RUNS="$RUNS${RUNS:+,}
    {\"project\": \"$p\", \"engine\": \"$ENGINE\", \"minutes\": $m, \"cuts\": $(field cuts), \"frames\": $(field frames), \"seconds\": $SECONDS_, \"fps\": $(field fps), \"peak_mb\": $PEAK_MB, \"footprint_mb\": ${FOOTPRINT_MB:-null}}"

        if [ "$PEAK_MB" -gt "$LIMIT" ]; then
            FAILED="$FAILED
the $p project, $m minutes: peak memory $PEAK_MB MB is over $LIMIT MB"
        fi
        if [ -n "$PREVIOUS_PEAK" ] && [ "$PEAK_MB" -gt $((PREVIOUS_PEAK + MAX_GROWTH_MB)) ]; then
            FAILED="$FAILED
the $p project, $m minutes: peak memory $PEAK_MB MB is more than $MAX_GROWTH_MB MB above the $PREVIOUS_MINUTES-minute run's $PREVIOUS_PEAK MB"
        fi
        PREVIOUS_PEAK=$PEAK_MB
        PREVIOUS_MINUTES=$m
    done
done

mkdir -p bench/results
OUT="bench/results/$DATE-$COMMIT"
cat >"$OUT.json" <<EOF
{
  "date": "$DATE",
  "commit": "$COMMIT",
  "machine": "$MACHINE",
  "limits": {"max_peak_mb": $MAX_PEAK_MB, "max_layered_peak_mb": $MAX_LAYERED_PEAK_MB, "max_growth_mb": $MAX_GROWTH_MB},
  "virtual_machine": $([ "$VIRTUAL" = 1 ] && echo true || echo false),
  "runs": [$RUNS
  ]
}
EOF
printf '%s\n\n%s\n\n%s\n' "Peak memory while rendering 1080p30, $MACHINE, commit $COMMIT ($DATE):" "$TABLE" \
    "Limits: peak memory (maximum resident set size) under $MAX_PEAK_MB MB for the single project and $MAX_LAYERED_PEAK_MB MB for the layered one, at most $MAX_GROWTH_MB MB above the run of the same project before." >"$OUT.md"
echo
cat "$OUT.md"
echo
echo "written: $OUT.json and $OUT.md"

if [ -n "$FAILED" ]; then
    echo "FAILED:$FAILED" >&2
    exit 1
fi
