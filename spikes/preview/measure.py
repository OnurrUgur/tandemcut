"""Runs every measurement of issue #6 and writes runs/summary.json.

    python3 -I measure.py <clip.mp4>

Each scenario is its own process: playback (60 s), 100 scrubs, a drag, at 540p and 1080p,
then five cold starts at 540p. It also tries to sample the CPU time of WindowServer and coreaudiod
around each run; a process `ps` cannot see is reported as null, never as zero.
"""
import json
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
BIN = os.path.join(HERE, "target", "release", "preview-spike")
RUNS = os.path.join(HERE, "runs")


def cpu_seconds(names):
    """Cumulative CPU seconds of the named system processes (None if `ps` doesn't list one)."""
    # The command goes last: in the first column `ps` cuts it to a fixed width.
    out = subprocess.run(["ps", "-A", "-o", "time=,comm="], capture_output=True, text=True).stdout
    total = {n: None for n in names}
    for line in out.splitlines():
        parts = line.split(None, 1)
        if len(parts) != 2:
            continue
        t, comm = parts
        base = os.path.basename(comm.strip())
        if base in total:
            fields = t.split(":")
            h, m, s = (["0"] * (3 - len(fields)) + fields)[-3:]
            total[base] = (total[base] or 0.0) + int(h) * 3600 + int(m) * 60 + float(s)
    return total


def percent(before, after, seconds):
    return {
        n: None if before[n] is None or after[n] is None else (after[n] - before[n]) / seconds * 100
        for n in before
    }


def run(clip, res, mode, name, seconds=None):
    out = os.path.join(RUNS, name + ".json")
    args = [BIN, clip, res, mode, out] + ([str(seconds)] if seconds is not None else [])
    others = ["WindowServer", "coreaudiod"]
    before, t0 = cpu_seconds(others), time.time()
    env = dict(os.environ, SPIKE_SPAWN_NS=str(time.time_ns()))
    if name.startswith("play-"):
        env["SPIKE_SAVE_FRAME"] = "75"
    subprocess.run(args, env=env, check=True, capture_output=True, timeout=300)
    after, t1 = cpu_seconds(others), time.time()
    with open(out) as f:
        result = json.load(f)
    result["other_processes_cpu_percent_of_one_core"] = percent(before, after, t1 - t0)
    with open(out, "w") as f:
        json.dump(result, f, indent=2)
    print(name, {k: result.get(k) for k in (
        "dropped_frames", "av_offset_ms_min", "av_offset_ms_max", "scrub_ms_p50", "scrub_ms_p95",
        "final_frame_ms", "cpu_percent_of_one_core", "footprint_mb_peak_lifetime", "cold_start_ms")
        if k in result}, flush=True)
    return result


def idle_baseline(seconds=10):
    others = ["WindowServer", "coreaudiod"]
    before, t0 = cpu_seconds(others), time.time()
    time.sleep(seconds)
    after, t1 = cpu_seconds(others), time.time()
    return percent(before, after, t1 - t0)


def main():
    clip = os.path.abspath(sys.argv[1])
    os.makedirs(RUNS, exist_ok=True)
    summary = {"idle_other_processes_cpu_percent_of_one_core": idle_baseline()}
    for res in ("540", "1080"):
        summary["play-" + res] = run(clip, res, "play", "play-" + res, 60)
        summary["scrub-" + res] = run(clip, res, "scrub", "scrub-" + res)
        summary["drag-" + res] = run(clip, res, "drag", "drag-" + res)
    summary["cold"] = [run(clip, "540", "play", "cold-%d" % i, 0.1)["cold_start_ms"] for i in range(1, 6)]
    with open(os.path.join(RUNS, "summary.json"), "w") as f:
        json.dump(summary, f, indent=2)


if __name__ == "__main__":
    main()
