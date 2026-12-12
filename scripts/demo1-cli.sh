#!/bin/sh
# Builds a small Demo 1 project from scratch with edit commands only, the way an agent would:
# a talking-head cut with a mistake removed, a title, music under it, and a locked intro.
# Usage: scripts/demo1-cli.sh [folder]   (TANDEMCUT=path/to/tandemcut to use a specific binary)
set -eu

tc=${TANDEMCUT:-tandemcut}
dir=${1:-demo1}
mkdir -p "$dir"
cd "$dir"
export TANDEMCUT_ACTOR=${TANDEMCUT_ACTOR:-agent:demo-script}
# One session for the whole script, so `tandemcut undo --session demo1` takes it all back.
export TANDEMCUT_SESSION=${TANDEMCUT_SESSION:-demo1}

"$tc" new demo --preset vertical --fps 30

# Media files are referenced by path; they do not need to exist to edit the project.
"$tc" apply - <<'OPS'
[
  {"op": "add_asset", "args": {"asset": {"id": "a_talk", "kind": "video", "path": "media/talk.mp4"}}},
  {"op": "add_asset", "args": {"asset": {"id": "a_music", "kind": "audio", "path": "media/music.mp3"}}}
]
OPS

"$tc" track add --kind video --name Main --id t_main
"$tc" track add --kind text --name Titles --id t_titles
"$tc" track add --kind audio --name Music --id t_music

# The whole take, then cut out a fluffed sentence between 0:12.4 and 0:15.
"$tc" clip add --track t_main --asset a_talk --in 3 --out 0:40 --id c_take
"$tc" clip split c_take --at 0:12.4 --new-id c_rest
"$tc" clip split c_rest --at 0:15 --new-id c_after
"$tc" clip rm c_rest
"$tc" clip move c_after --start 0:12.4

"$tc" clip add --track t_titles --text "Day one" --start 0 --duration 2.5
"$tc" clip add --track t_music --asset a_music --in 0 --out 34.4 --start 0 --id c_music
"$tc" clip set c_music --volume 0.3 --fade-out 1.5
"$tc" marker add --at 0:12.4 --label "removed a fluffed sentence"
"$tc" track set t_titles --locked

"$tc" validate
