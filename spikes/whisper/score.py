"""Scores word start times in runs/matrix.json against clips/<clip>.truth.json (issue #11).

    python3 -I score.py [matrix-dtw.json]

Words are matched in order after normalizing case, accents on i/ı and punctuation; only words
both sides agree on are timed. Writes runs/scores.json and prints, per run: how many truth words
were matched, the median, p90 and mean signed start error (positive = whisper is late).
"""
import difflib
import json
import os
import statistics
import sys
import unicodedata

HERE = os.path.dirname(os.path.abspath(__file__))
RUNS = os.path.join(HERE, "runs")
CLIPS = os.path.join(HERE, "clips")
# Clips made from the same audio; one is never corrected with the other's data.
SAME_AUDIO = [{"tr-fast.wav", "tr-silence.wav", "tr-pauses.wav"}, {"tr.wav", "tr-music.wav"}]


def related(a, b):
    return a == b or any(a in group and b in group for group in SAME_AUDIO)


def norm(word):
    w = word.replace("İ", "i").replace("I", "ı") if any(c in word for c in "çğıöşüÇĞİÖŞÜ") else word
    w = unicodedata.normalize("NFKD", w.lower())
    w = "".join(c for c in w if not unicodedata.combining(c))
    w = w.replace("ı", "i")
    return "".join(c for c in w if c.isalnum())


def percentile(v, p):
    s = sorted(v)
    return s[round((len(s) - 1) * p)]


def score(truth, words):
    a = [norm(w["word"]) for w in truth]
    b = [norm(w["word"]) for w in words]
    errors = []
    for block in difflib.SequenceMatcher(None, a, b, autojunk=False).get_matching_blocks():
        for k in range(block.size):
            t, w = truth[block.a + k], words[block.b + k]
            if a[block.a + k]:
                errors.append(w["start"] - t["start"])
    if not errors:
        return None
    absolute = [abs(e) for e in errors]
    return {"matched": len(errors), "truth_words": len(truth),
            "median_ms": statistics.median(absolute) * 1000, "p90_ms": percentile(absolute, 0.9) * 1000,
            "mean_signed_ms": statistics.mean(errors) * 1000, "max_ms": max(absolute) * 1000,
            "errors_ms": [round(e * 1000, 1) for e in errors]}


def corrected(out):
    """Leave-one-clip-out offset correction: each clip is shifted by the median signed error of
    the same setup on the other clips, so no clip is corrected with its own data (or with a clip
    made from the same audio)."""
    print("\nWith a constant offset learned from the other clips:")
    rows = []
    for s in out:
        others = [e for o in out if (o["model"], o["vad"], o["engine"]) == (s["model"], s["vad"], s["engine"])
                  and not related(o["clip"], s["clip"]) for e in o["errors_ms"]]
        if not others:
            continue
        shift = statistics.median(others)
        absolute = [abs(e - shift) for e in s["errors_ms"]]
        s["corrected"] = {"shift_ms": shift, "median_ms": statistics.median(absolute), "p90_ms": percentile(absolute, 0.9)}
        rows.append(s)
        print("%-12s %-6s %-5s %-15s shift %+4.0f ms  median %4.0f ms  p90 %4.0f ms" % (
            s["clip"][:-4], s["model"], "vad" if s["vad"] else "-", s["engine"], shift,
            s["corrected"]["median_ms"], s["corrected"]["p90_ms"]))


def one(clip, run, shift_ms):
    """Scores one run by hand: `score.py --one tr-pauses runs/pauses.json 164`. The offset is
    taken off before the error is measured."""
    with open(os.path.join(CLIPS, clip + ".truth.json")) as f:
        truth = json.load(f)["words"]
    with open(run) as f:
        words = [dict(w, start=w["start"] - shift_ms / 1000) for w in json.load(f)["words"]]
    s = score(truth, words)
    print("%s  %d/%d matched  median %.0f ms  p90 %.0f ms  bias %+.0f ms  max %.0f ms  (offset %d ms taken off)" % (
        clip, s["matched"], s["truth_words"], s["median_ms"], s["p90_ms"], s["mean_signed_ms"], s["max_ms"],
        shift_ms))


def main():
    if sys.argv[1:2] == ["--one"]:
        one(sys.argv[2], sys.argv[3], int(sys.argv[4]) if len(sys.argv) > 4 else 0)
        return
    name = sys.argv[1] if len(sys.argv) > 1 else "matrix.json"
    with open(os.path.join(RUNS, name)) as f:
        runs = json.load(f)
    out = []
    for r in runs:
        path = os.path.join(CLIPS, r["clip"][:-4] + ".truth.json")
        if not os.path.exists(path):
            continue
        with open(path) as f:
            truth = json.load(f)["words"]
        s = score(truth, r["words"])
        if s is None:
            continue
        s.update(clip=r["clip"], model=r["model"], vad=r["vad"], engine=r["engine"])
        out.append(s)
        print("%-12s %-6s %-5s %-15s %3d/%3d  median %4.0f ms  p90 %4.0f ms  bias %+5.0f ms  max %5.0f ms" % (
            r["clip"][:-4], r["model"], "vad" if r["vad"] else "-", r["engine"], s["matched"], s["truth_words"],
            s["median_ms"], s["p90_ms"], s["mean_signed_ms"], s["max_ms"]))
    corrected(out)
    with open(os.path.join(RUNS, name.replace("matrix", "scores")), "w") as f:
        json.dump(out, f, indent=1)


if __name__ == "__main__":
    main()
