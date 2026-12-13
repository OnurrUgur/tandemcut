"""Runs every measurement of issue #6 and writes runs/summary.json.

    python3 -I measure.py <clip.mp4>            # everything
    python3 -I measure.py <clip.mp4> --system   # CPU of the whole system, and ffplay for comparison
    python3 -I measure.py <clip.mp4> --rates    # render rate: GPUI's default (120 Hz here), 60 Hz, 30 Hz

Each scenario is its own process: playback (60 s), 100 scrubs, a drag, at 540p and 1080p,
then five cold starts at 540p. It also tries to sample the CPU time of WindowServer and coreaudiod
around each run; a process `ps` cannot see is reported as null, never as zero.
"""
import json
import os
import resource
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


def run(clip, res, mode, name, seconds=None, timeout=300):
    out = os.path.join(RUNS, name + ".json")
    args = [BIN, clip, res, mode, out] + ([str(seconds)] if seconds is not None else [])
    others = ["WindowServer", "coreaudiod"]
    before, t0 = cpu_seconds(others), time.time()
    env = dict(os.environ, SPIKE_SPAWN_NS=str(time.time_ns()))
    if name.startswith("play-"):
        env["SPIKE_SAVE_FRAME"] = "75"
    subprocess.run(args, env=env, check=True, capture_output=True, timeout=timeout)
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


def system(clip):
    """CPU of the spike plus WindowServer and coreaudiod, then the same for ffplay.

    Writes runs/syscpu.json (playback at 540p and 1080p) and runs/compare.json (ffplay on the
    same clip in a 960x540 window, then the spike at 540p, back to back). Subtract the average of
    the idle readings from the WindowServer and coreaudiod figures.
    """
    others = ["WindowServer", "coreaudiod"]
    out = {"idle": idle_baseline(20)}
    for res in ("540", "1080"):
        r = run(clip, res, "play", "sys-play-" + res, 60)
        out[res] = {k: r[k] for k in ("cpu_percent_of_one_core", "other_processes_cpu_percent_of_one_core",
                                      "dropped_frames", "av_offset_ms_min", "av_offset_ms_max")}
    out["idle_after"] = idle_baseline(20)
    with open(os.path.join(RUNS, "syscpu.json"), "w") as f:
        json.dump(out, f, indent=2)

    out = {"idle": idle_baseline(20)}
    before, t0 = cpu_seconds(others), time.time()
    r0 = resource.getrusage(resource.RUSAGE_CHILDREN)
    subprocess.run(["ffplay", "-autoexit", "-t", "60", "-x", "960", "-y", "540", "-loglevel", "error", clip],
                   check=True, capture_output=True, timeout=120)
    r1 = resource.getrusage(resource.RUSAGE_CHILDREN)
    after, t1 = cpu_seconds(others), time.time()
    own = (r1.ru_utime + r1.ru_stime) - (r0.ru_utime + r0.ru_stime)
    out["ffplay"] = {"own": own / (t1 - t0) * 100, "others": percent(before, after, t1 - t0)}
    r = run(clip, "540", "play", "sys2-play-540", 60)
    out["spike540"] = {"own": r["cpu_percent_of_one_core"],
                       "others": r["other_processes_cpu_percent_of_one_core"], "dropped": r["dropped_frames"]}
    out["idle_after"] = idle_baseline(20)
    with open(os.path.join(RUNS, "compare.json"), "w") as f:
        json.dump(out, f, indent=2)


def hid_idle_seconds():
    """Seconds since the last keyboard, mouse or trackpad input."""
    out = subprocess.run(["ioreg", "-c", "IOHIDSystem"], capture_output=True, text=True).stdout
    for line in out.splitlines():
        if "HIDIdleTime" in line:
            return int(line.split()[-1]) / 1e9
    return None


def rates(clip):
    """Render rate, and its cost, at GPUI's default rate and at 60 and 30 Hz forced (SPIKE_FPS).

    Writes runs/rates.json after every step. The window floats above the others (SPIKE_ON_TOP),
    so switching apps during a run does not cover it; a run with a render gap over 100 ms was
    disturbed anyway. WindowServer and coreaudiod are counted as in --system: their CPU time from
    `ps` around each run, and over 20 s idle periods with no spike running.
    """
    out = {"idle": [], "runs": {}}
    path = os.path.join(RUNS, "rates.json")

    def save():
        with open(path, "w") as f:
            json.dump(out, f, indent=2)

    def idle():
        before = hid_idle_seconds()
        out["idle"].append({**idle_baseline(20), "hid_idle_s_before": before,
                            "hid_idle_s_after": hid_idle_seconds()})
        save()

    def one(name, res, mode, fps, seconds=None):
        env = {"SPIKE_ON_TOP": "1"} | ({} if fps is None else {"SPIKE_FPS": str(fps)})
        os.environ.update(env)
        before = hid_idle_seconds()
        try:
            r = run(clip, res, mode, name, seconds, timeout=150)
        except subprocess.TimeoutExpired:
            r = {"timed_out": True}
        finally:
            for k in env:
                os.environ.pop(k)
        keys = ("timed_out", "requested_frame_rate_hz", "render_interval_ms_p50",
                "render_interval_ms_p95", "render_interval_ms_max", "render_gaps_over_100ms",
                "active_window_render_share", "ordered_front_again", "renders_in_window", "cpu_percent_of_one_core",
                "other_processes_cpu_percent_of_one_core", "dropped_frames", "av_offset_ms_min",
                "av_offset_ms_max", "av_offset_ms_p50", "scrub_ms_p50", "scrub_ms_p95",
                "footprint_mb_peak_lifetime")
        out["runs"][name] = {"hid_idle_s_before": before, "hid_idle_s_after": hid_idle_seconds(),
                             **{k: r[k] for k in keys if k in r}}
        save()
        return not r.get("timed_out") and r.get("render_gaps_over_100ms") == 0

    def measured(name, *a):
        """Runs once more if the first run stalled or its window was hidden for a while."""
        if not one(name, *a):
            one(name + "-retry", *a)

    idle()
    for fps in (None, 60, 30):
        tag = "default" if fps is None else str(fps)
        measured("rate-%s-play-540" % tag, "540", "play", fps, 60)
        measured("rate-%s-scrub-540" % tag, "540", "scrub", fps)
        idle()
    measured("rate-default-play-1080", "1080", "play", None, 60)
    idle()


if __name__ == "__main__":
    if "--rates" in sys.argv[2:]:
        os.makedirs(RUNS, exist_ok=True)
        rates(os.path.abspath(sys.argv[1]))
    elif "--system" in sys.argv[2:]:
        os.makedirs(RUNS, exist_ok=True)
        system(os.path.abspath(sys.argv[1]))
    else:
        main()
