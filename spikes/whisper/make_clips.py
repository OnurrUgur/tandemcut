"""Makes five synthetic test clips with an exact start time for every word (issue #11).

    python3 -I make_clips.py

Writes clips/<name>.wav (16 kHz mono) and clips/<name>.truth.json for:
- en        one English voice at normal speed
- tr        one Turkish voice at normal speed
- tr-fast   the Turkish text spoken fast
- tr-music  the Turkish text with a synthetic music bed 10 dB under the voice
- en-two    English, two voices taking turns sentence by sentence (a man and a woman)
- tr-silence  20 s of silence, then tr-fast: word times after a long pause, made-up text in silence
- tr-pauses   tr-fast with 4 s of silence before every third sentence: several VAD blocks

Word times come from the speech synthesizer's own word markers (tts_truth.swift), so they are
exact for this audio. Synthetic speech is cleaner than a real person: errors measured on these
clips are a lower bound until the maintainer's recordings are labelled.
"""
import array
import json
import math
import os
import random
import re
import subprocess
import wave

HERE = os.path.dirname(os.path.abspath(__file__))
CLIPS = os.path.join(HERE, "clips")
SWIFT = os.path.join(HERE, "tts_truth.swift")
RATE = 16000


def speak(voice, text, name, rate=None):
    """Speaks `text`, returns (16 kHz samples, [(word, start seconds)])."""
    txt, caf, js, wav = (os.path.join(CLIPS, name + ext) for ext in (".txt", ".caf", ".tts.json", ".part.wav"))
    with open(txt, "w") as f:
        f.write(text)
    args = ["swift", SWIFT, voice, txt, caf, js] + ([str(rate)] if rate else [])
    subprocess.run(args, check=True, capture_output=True)
    with open(js) as f:
        d = json.load(f)
    frames, sr = d["frames"], d["sample_rate"]
    # The marker offset is in bytes (measured: 4 per frame, float32 mono) from the start of a
    # synthesis chunk, and a long text restarts the count at some sentence starts. One sentence per
    # utterance keeps it one chunk; check that the count never goes back.
    unit = d["bytes_per_frame"]
    offsets = [w["offset"] for w in d["words"]]
    assert offsets == sorted(offsets), "marker offsets restart inside: " + text
    assert max(offsets) / unit <= frames, "word marker past the end of the audio"
    # A marker can cover two words ("a few") and the same spot can be marked twice, so match
    # markers to the text's words by character position: a word is timed only when a marker
    # starts exactly where it starts, and its time is the earliest such marker.
    starts = {}
    for w in d["words"]:
        t = w["offset"] / unit / sr
        starts[w["location"]] = min(t, starts.get(w["location"], t))
    words = [(m.group(), starts[m.start()]) for m in re.finditer(r"\S+", text) if m.start() in starts]
    subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-i", caf, "-ar", str(RATE), "-ac", "1", "-c:a", "pcm_s16le", wav],
                   check=True)
    with wave.open(wav) as w:
        samples = array.array("h", w.readframes(w.getnframes()))
    for p in (txt, caf, js, wav):
        os.remove(p)
    return samples, words, unit


def speak_text(voices, text, name, rate=None):
    """Speaks `text` one sentence per utterance, cycling through `voices`, with a short gap."""
    sentences = [x for x in re.split(r"(?<=[.!?])\s+", text) if x]
    gap = array.array("h", [0]) * int(0.25 * RATE)
    samples, words = array.array("h"), []
    for i, sentence in enumerate(sentences):
        s, w, unit = speak(voices[i % len(voices)], sentence, "%s-%02d" % (name, i), rate)
        base = len(samples) / RATE
        samples.extend(s)
        samples.extend(gap)
        words += [(word, base + t) for word, t in w]
    return samples, words, unit


def write(name, samples, words, text_words):
    with wave.open(os.path.join(CLIPS, name + ".wav"), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(samples.tobytes())
    with open(os.path.join(CLIPS, name + ".truth.json"), "w") as f:
        json.dump({"clip": name, "seconds": len(samples) / RATE,
                   "words": [{"word": w, "start": round(t, 4)} for w, t in words]}, f, ensure_ascii=False, indent=1)
    print("%-9s %6.1f s  %3d of %3d words timed" % (name, len(samples) / RATE, len(words), text_words))


def silence_then(samples, words, text_words, seconds=20):
    """Writes tr-silence: `seconds` of silence, then the given clip."""
    pad = array.array("h", [0]) * (seconds * RATE)
    write("tr-silence", pad + samples, [(w, t + seconds) for w, t in words], text_words)


def with_pauses(samples, words, text_words, every=3, seconds=4):
    """Writes tr-pauses: `seconds` of silence before every `every`-th sentence. A sentence starts
    at a word after one that ends in . ! or ?; the cut goes 0.1 s before it, inside the gap
    between sentences."""
    starts = [t for (prev, _), (_, t) in zip(words, words[1:]) if prev[-1] in ".!?"]
    cuts = [int((t - 0.1) * RATE) for t in starts[every - 1::every]]
    pad = array.array("h", [0]) * (seconds * RATE)
    out, last, shifted = array.array("h"), 0, []
    for cut in cuts:
        out.extend(samples[last:cut])
        out.extend(pad)
        last = cut
    out.extend(samples[last:])
    for w, t in words:
        shifted.append((w, t + seconds * sum(1 for c in cuts if c / RATE < t)))
    write("tr-pauses", out, shifted, text_words)


def music_bed(n):
    """A synthetic stand-in for music: changing chords, a pulse and a little noise."""
    rnd = random.Random(11)
    out = array.array("f", [0.0]) * n
    for i in range(n):
        t = i / RATE
        step = (0, 5, 7, 3)[int(t / 2) % 4]
        root = 110 * 2 ** (step / 12)
        chord = sum(math.sin(2 * math.pi * root * k * t) / k for k in (1, 1.26, 1.5, 2))
        beat = math.exp(-18 * (t % 0.5)) * (rnd.random() - 0.5) * 2
        out[i] = 0.5 * chord * (0.7 + 0.3 * math.sin(2 * math.pi * 0.25 * t)) + 0.6 * beat
    return out


def rms(v):
    return math.sqrt(sum(x * x for x in v) / len(v))


def main():
    os.makedirs(CLIPS, exist_ok=True)
    en = open(os.path.join(HERE, "texts", "en.txt")).read().strip()
    tr = open(os.path.join(HERE, "texts", "tr.txt")).read().strip()

    s, w, unit = speak_text(["Samantha"], en, "en")
    write("en", s, w, len(en.split()))
    s, w, _ = speak_text(["Yelda"], tr, "tr")
    write("tr", s, w, len(tr.split()))
    speech, words = s, w
    s, w, _ = speak_text(["Yelda"], tr, "tr-fast", rate=0.62)
    write("tr-fast", s, w, len(tr.split()))
    silence_then(s, w, len(tr.split()))
    with_pauses(s, w, len(tr.split()))

    bed = music_bed(len(speech))
    gain = rms(speech) / rms(bed) * 10 ** (-10 / 20)
    mixed = array.array("h", (max(-32768, min(32767, int(a + b * gain))) for a, b in zip(speech, bed)))
    write("tr-music", mixed, words, len(tr.split()))

    two, two_words, _ = speak_text(["Samantha", "Daniel"], en, "en-two")
    write("en-two", two, two_words, len(en.split()))


if __name__ == "__main__":
    main()
