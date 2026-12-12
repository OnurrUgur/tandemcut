"""Runs the speed and memory matrix of issue #11 and writes runs/matrix.json.

    python3 -I run.py [clips/*.wav ...]
    DTW=1 python3 -I run.py      # whisper-cli with DTW token times instead; writes runs/matrix-dtw.json
    PIPELINE=1 python3 -I run.py # whisper-rs, DTW, our own VAD blocks; writes runs/matrix-pipeline.json

For every clip, model and VAD setting it runs both engines:
- `whisper-rs` 0.16 (whisper.cpp 1.8.3) through `target/release/whisper-spike`,
- `whisper-cli` 1.9.6 built in `bin/src-1.9.6` (see README).
Each run is its own process. Models are read from ~/.cache/whisper-cpp. A clip's language comes
from its file name (`en.wav`, `tr-fast.wav`: the part before the first dash).
"""
import glob
import json
import os
import re
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
MODELS = os.path.expanduser("~/.cache/whisper-cpp")
RS = os.path.join(HERE, "target", "release", "whisper-spike")
CLI = os.path.join(HERE, "bin", "src-1.9.6", "build", "bin", "whisper-cli")
VAD = os.path.join(MODELS, "ggml-silero-v5.1.2.bin")
RUNS = os.path.join(HERE, "runs")
MODEL_FILES = {"base": "ggml-base-q5_1.bin", "small": "ggml-small-q5_1.bin", "medium": "ggml-medium-q5_0.bin"}


def wait_until_quiet():
    """Waits until no compiler is running, so builds don't skew the timings."""
    quiet = 0
    while quiet < 3:
        busy = subprocess.run(["pgrep", "-x", "rustc"], capture_output=True).returncode == 0 or \
            subprocess.run(["pgrep", "-x", "cargo"], capture_output=True).returncode == 0
        quiet = 0 if busy else quiet + 1
        time.sleep(5)


def duration(wav):
    out = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", wav],
                         capture_output=True, text=True, check=True).stdout
    return float(out)


def run_rs(model, wav, lang, vad, name):
    out = os.path.join(RUNS, name + ".json")
    args = [RS, os.path.join(MODELS, MODEL_FILES[model]), wav, out, "--lang", lang]
    if vad:
        args += ["--vad", VAD]
    subprocess.run(args, check=True, capture_output=True, timeout=1800)
    with open(out) as f:
        d = json.load(f)
    return {"transcribe_s": d["transcribe_s"], "load_s": d["load_ms"] / 1000, "peak_mb": d["peak_footprint_mb"],
            "cpu_percent": d["cpu_percent_of_one_core"], "words": d["words"], "text": d["text"]}


def run_rs_pipeline(model, wav, lang, vad, name):
    """`whisper-rs` with the recommended pipeline: DTW word times and, with `vad`, our own VAD
    blocks (`--vad-blocks`), each block transcribed on its own."""
    out = os.path.join(RUNS, name + ".json")
    args = [RS, os.path.join(MODELS, MODEL_FILES[model]), wav, out, "--lang", lang, "--dtw", model]
    if vad:
        args += ["--vad-blocks", VAD]
    subprocess.run(args, check=True, capture_output=True, timeout=1800)
    with open(out) as f:
        d = json.load(f)
    return {"transcribe_s": d["transcribe_s"], "load_s": d["load_ms"] / 1000, "peak_mb": d["peak_footprint_mb"],
            "cpu_percent": d["cpu_percent_of_one_core"], "words": d["words"], "text": d["text"],
            "vad_blocks": d["vad_blocks"]}


def run_cli(model, wav, lang, vad, name):
    prefix = os.path.join(RUNS, name)
    args = ["/usr/bin/time", "-l", CLI, "-m", os.path.join(MODELS, MODEL_FILES[model]), "-f", wav, "-l", lang,
            "-t", "4", "-bs", "5", "-ml", "1", "-sow", "-oj", "-of", prefix]
    if vad:
        args += ["--vad", "-vm", VAD]
    p = subprocess.run(args, capture_output=True, text=True, timeout=1800)
    if p.returncode != 0:
        raise RuntimeError(p.stderr[-2000:])
    err = p.stderr

    def ms(label):
        m = re.search(label + r"\s*=\s*([\d.]+)\s*ms", err)
        return float(m.group(1)) / 1000 if m else None

    peak = re.search(r"(\d+)\s+peak memory footprint", err)
    user = re.search(r"([\d.]+) user", err)
    sys_ = re.search(r"([\d.]+) sys", err)
    total, load = ms("total time"), ms("load time")
    with open(prefix + ".json") as f:
        d = json.load(f)
    words = [{"word": s["text"].strip(), "start": s["offsets"]["from"] / 1000, "end": s["offsets"]["to"] / 1000}
             for s in d["transcription"] if s["text"].strip()]
    return {"transcribe_s": total - load, "load_s": load, "peak_mb": int(peak.group(1)) / 1048576 if peak else None,
            "cpu_percent": (float(user.group(1)) + float(sys_.group(1))) / total * 100 if user and sys_ else None,
            "words": words, "text": " ".join(w["word"] for w in words)}


def run_cli_dtw(model, wav, lang, vad, name):
    """whisper-cli with DTW token times: a word starts at its first token's `t_dtw`.

    DTW needs flash attention off in 1.9.6, so this run is slower than the others.
    """
    prefix = os.path.join(RUNS, name)
    args = ["/usr/bin/time", "-l", CLI, "-m", os.path.join(MODELS, MODEL_FILES[model]), "-f", wav, "-l", lang,
            "-t", "4", "-bs", "5", "-dtw", model, "-nfa", "-ojf", "-of", prefix]
    if vad:
        args += ["--vad", "-vm", VAD]
    p = subprocess.run(args, capture_output=True, text=True, timeout=1800)
    if p.returncode != 0:
        raise RuntimeError(p.stderr[-2000:])
    err = p.stderr
    total = re.search(r"total time\s*=\s*([\d.]+)\s*ms", err)
    load = re.search(r"load time\s*=\s*([\d.]+)\s*ms", err)
    peak = re.search(r"(\d+)\s+peak memory footprint", err)
    with open(prefix + ".json") as f:
        d = json.load(f)
    words = []
    for seg in d["transcription"]:
        for t in seg["tokens"]:
            text = t["text"]
            if text.startswith("[_") or t.get("t_dtw", -1) < 0:
                continue
            if text.startswith(" ") or not words:
                words.append({"word": text.strip(), "start": t["t_dtw"] / 100})
            else:
                words[-1]["word"] += text
    words = [w for w in words if w["word"]]
    total_s, load_s = float(total.group(1)) / 1000, float(load.group(1)) / 1000
    return {"transcribe_s": total_s - load_s, "load_s": load_s, "peak_mb": int(peak.group(1)) / 1048576 if peak else None,
            "cpu_percent": None, "words": words, "text": " ".join(w["word"] for w in words)}


# Scored by hand with `score.py --one`, so it doesn't change the offsets the matrices learn.
HAND_ONLY = {"tr-pauses.wav"}


def main():
    os.makedirs(RUNS, exist_ok=True)
    clips = sys.argv[1:] or [c for c in sorted(glob.glob(os.path.join(HERE, "clips", "*.wav")))
                             if os.path.basename(c) not in HAND_ONLY]
    wait_until_quiet()
    results = []
    for wav in clips:
        lang = os.path.basename(wav).split(".")[0].split("-")[0]
        secs = duration(wav)
        for model in MODEL_FILES:
            for vad in (False, True):
                engines = [("whisper-rs", run_rs), ("whisper-cli", run_cli)]
                if os.environ.get("DTW"):
                    engines = [("whisper-cli-dtw", run_cli_dtw)]
                if os.environ.get("PIPELINE"):
                    engines = [("whisper-rs-dtw", run_rs_pipeline)]
                for engine, fn in engines:
                    name = "%s-%s-%s-%s" % (os.path.basename(wav)[:-4], model, "vad" if vad else "novad", engine)
                    r = fn(model, wav, lang, vad, name)
                    r.update(clip=os.path.basename(wav), seconds=secs, model=model, vad=vad, engine=engine,
                             real_time_factor=r["transcribe_s"] / secs)
                    results.append(r)
                    print("%-38s %5.2fx  %6.0f MB  %4d words" % (name, r["real_time_factor"], r["peak_mb"] or -1,
                                                                 len(r["words"])), flush=True)
    out = "matrix-dtw.json" if os.environ.get("DTW") else "matrix.json"
    if os.environ.get("PIPELINE"):
        out = "matrix-pipeline.json"
    with open(os.path.join(RUNS, out), "w") as f:
        json.dump(results, f, indent=1, ensure_ascii=False)


if __name__ == "__main__":
    main()
