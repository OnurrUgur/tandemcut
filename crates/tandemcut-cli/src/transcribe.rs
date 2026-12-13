//! `tandemcut transcribe`: automatic subtitles from a clip's speech (#15).
//!
//! The clip's source range is decoded to 16 kHz mono in chunks of about ten minutes that overlap
//! by a few seconds, so memory stays bounded on long sources. Each chunk goes through the speech
//! engine; a word in the overlap is kept from the chunk where it lies before the overlap's middle,
//! so it comes once. The words then go to `tandemcut_core::transcript::captions_op`, which maps
//! them to the timeline and writes one `replace_captions` per clip.
//!
//! The speech engine runs before the project is opened for writing: it takes minutes, and other
//! editors keep working meanwhile. The change is then made against the revision that was read,
//! so a change to the same captions in between is a conflict, and anything else goes through.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use clap::{ArgGroup, Args};
use serde_json::json;
use tandemcut_core::transcript::{SpokenWord, captions_op};
use tandemcut_core::{AssetKind, Clip, Op, Project, Track, TrackKind};
use tandemcut_media::AudioDecoder;
use tandemcut_whisper::engine::{self, Engine, SAMPLE_RATE};
use tandemcut_whisper::models::{self, CheckedModel, Curl, Purpose};

use crate::edit::Plan;

/// Seconds of source in one chunk, and how much neighbouring chunks overlap.
const CHUNK: f64 = 600.0;
const OVERLAP: f64 = 4.0;
/// The VAD model transcribe uses (the #11 spike's).
const VAD: &str = "silero-v5.1.2";
/// The subtitle track made when the project has none.
const NEW_TRACK: &str = "t_subs";

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("what").required(true).args(["clip", "track"])))]
pub struct TranscribeCmd {
    /// The clip to transcribe.
    #[arg(long, conflicts_with = "all")]
    pub clip: Option<String>,
    /// Transcribe the clips of this track (with --all).
    #[arg(long, requires = "all")]
    pub track: Option<String>,
    /// Every clip with sound on --track.
    #[arg(long, requires = "track")]
    pub all: bool,
    /// The spoken language as a code (en, tr, ...), or auto to detect it.
    #[arg(long, default_value = "auto")]
    pub language: String,
    /// The speech model, from `tandemcut models list`.
    #[arg(long, default_value = models::DEFAULT)]
    pub model: String,
    /// The subtitle track to write to. Default: the only subtitle track, or a new one.
    #[arg(long)]
    pub into: Option<String>,
}

/// Turns 16 kHz mono samples into words, times in seconds from the first sample.
pub(crate) trait Recognize {
    fn recognize(&mut self, samples: &[f32], language: Option<&str>) -> Result<Vec<engine::Word>>;
}

/// The real recognizer: whisper.cpp, loaded once for all clips.
struct Whisper {
    engine: Engine,
    label: String,
}

impl Recognize for Whisper {
    fn recognize(&mut self, samples: &[f32], language: Option<&str>) -> Result<Vec<engine::Word>> {
        let options = engine::Options {
            language: language.map(str::to_owned),
            ..engine::Options::default()
        };
        let label = self.label.clone();
        let mut shown = -1i64;
        let transcript = self
            .engine
            .transcribe(samples, SAMPLE_RATE, &options, move |done| {
                let percent = (done * 100.0) as i64;
                if percent > shown {
                    shown = percent;
                    eprint!("\r  {label}: {percent:>3}%");
                }
            })
            .map_err(|e| anyhow!(e))?;
        eprintln!();
        Ok(transcript.words)
    }
}

/// Downloads the speech and VAD models on first use and loads them.
fn load_whisper(model: &str) -> Result<Whisper> {
    let speech = models::find(model)?;
    if speech.purpose != Purpose::Speech {
        bail!("{model} is a VAD model; give a speech model: base, small or medium");
    }
    let vad = models::find(VAD)?;
    let dir = models::models_dir().ok_or(models::Error::NoCacheFolder)?;
    let fetch = |m: &models::Model| -> Result<CheckedModel> {
        let downloading = models::path_in(&dir, m).is_none();
        if downloading {
            eprintln!(
                "Downloading the {} model ({} MB) from {}",
                m.name,
                crate::models::megabytes(m),
                m.url()
            );
        }
        let mut shown = 0;
        let checked = models::ensure(&dir, m, &Curl::default(), &mut |bytes| {
            shown = crate::models::report(m, bytes, shown);
        })
        .map_err(|e| match e {
            models::Error::HashMismatch { .. } if !downloading => anyhow!(
                "{e}: the downloaded file changed; fetch it again with \
                 `tandemcut models download {} --force`",
                m.name
            ),
            e => anyhow!(e),
        })?;
        if downloading {
            eprintln!();
        }
        Ok(checked)
    };
    let engine = Engine::load(&fetch(speech)?, &fetch(vad)?).map_err(|e| anyhow!(e))?;
    Ok(Whisper {
        engine,
        label: String::new(),
    })
}

/// Plans a transcription with the real speech engine.
pub(crate) fn plan(cmd: TranscribeCmd, project: &Project, project_path: &Path) -> Result<Plan> {
    // Everything that can be refused is refused before a model is downloaded or loaded.
    let targets = targets(&cmd, project)?;
    subtitle_track(project, cmd.into.as_deref())?;
    let mut whisper = load_whisper(&cmd.model)?;
    plan_with(
        &cmd,
        project,
        project_path,
        &targets,
        CHUNK,
        &mut |clip, samples, language| {
            whisper.label = clip.to_owned();
            whisper.recognize(samples, language)
        },
    )
}

/// The clips to transcribe, in timeline order.
fn targets(cmd: &TranscribeCmd, project: &Project) -> Result<Vec<String>> {
    if let Some(id) = &cmd.clip {
        let (_, clip) = find_clip(project, id)?;
        if !has_sound(project, clip) {
            bail!("{id} has no sound to transcribe: only video and audio clips have speech");
        }
        return Ok(vec![id.clone()]);
    }
    let id = cmd.track.as_deref().unwrap_or_default();
    let track = project
        .tracks
        .iter()
        .find(|t| t.id == id)
        .ok_or_else(|| anyhow!("there is no track {id}"))?;
    let mut clips: Vec<&Clip> = track
        .clips()
        .iter()
        .filter(|c| has_sound(project, c))
        .collect();
    if clips.is_empty() {
        bail!("{id} has no video or audio clips to transcribe");
    }
    clips.sort_by(|a, b| a.start.total_cmp(&b.start));
    Ok(clips.into_iter().map(|c| c.id.clone()).collect())
}

/// The clip `id` and the track it is on.
fn find_clip<'a>(project: &'a Project, id: &str) -> Result<(&'a Track, &'a Clip)> {
    project
        .tracks
        .iter()
        .find_map(|t| t.clips().iter().find(|c| c.id == id).map(|c| (t, c)))
        .ok_or_else(|| anyhow!("there is no clip {id}"))
}

fn has_sound(project: &Project, clip: &Clip) -> bool {
    clip.asset
        .as_deref()
        .and_then(|a| project.asset(a))
        .is_some_and(|a| matches!(a.kind, AssetKind::Video | AssetKind::Audio))
}

/// Gives a clip's source samples to the recognizer and returns the operations.
type RecognizeFn<'a> = dyn FnMut(&str, &[f32], Option<&str>) -> Result<Vec<engine::Word>> + 'a;

pub(crate) fn plan_with(
    cmd: &TranscribeCmd,
    project: &Project,
    project_path: &Path,
    targets: &[String],
    chunk: f64,
    recognize: &mut RecognizeFn<'_>,
) -> Result<Plan> {
    let mut ops = Vec::new();
    let subtitles = match subtitle_track(project, cmd.into.as_deref())? {
        Some(track) => track.clone(),
        None => {
            let track = json!({"id": NEW_TRACK, "kind": "subtitle", "name": "Subtitles"});
            ops.push(Op::AddTrack {
                track: track.as_object().cloned().unwrap_or_default(),
                index: None,
            });
            serde_json::from_value(track).context("making the subtitle track")?
        }
    };
    let language = match cmd.language.as_str() {
        "auto" | "" => None,
        code => Some(code),
    };
    let folder = project_path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let mut words_total = 0;
    for id in targets {
        let (clip_track, clip) = find_clip(project, id)?;
        let asset = clip
            .asset
            .as_deref()
            .and_then(|a| project.asset(a))
            .ok_or_else(|| anyhow!("{id} has no media file"))?;
        let file = folder.join(&asset.path);
        let (from, to) = source_range(clip)?;
        let words = recognize_range(&file, from, to, chunk, &mut |samples| {
            recognize(id, samples, language)
        })
        .with_context(|| format!("transcribing {id} ({})", file.display()))?;
        words_total += words.len();
        let Some(op) = captions_op(&subtitles, clip_track, clip, &words, &project.settings)
            .map_err(|e| anyhow!("{id}: {e}"))?
        else {
            continue;
        };
        refuse_under_other_sound(project, &subtitles, clip_track, clip, &op)?;
        ops.push(op);
    }
    let track = subtitles.id.clone();
    let clips = targets.join(", ");
    Ok(Plan {
        ops,
        describe: Box::new(move |_| {
            format!("Transcribed {clips}: {words_total} words into captions on {track}")
        }),
    })
}

/// The subtitle track to write to: the one `--into` names, the only one, or `None` to make one.
fn subtitle_track<'a>(project: &'a Project, into: Option<&str>) -> Result<Option<&'a Track>> {
    if let Some(id) = into {
        let track = project
            .tracks
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| anyhow!("there is no track {id}"))?;
        if track.kind != TrackKind::Subtitle {
            bail!("{id} is not a subtitle track");
        }
        return Ok(Some(track));
    }
    let tracks: Vec<&Track> = project
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Subtitle)
        .collect();
    match tracks.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(one)),
        several => bail!(
            "several subtitle tracks ({}); choose one with --into",
            several
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The part of the source the clip uses, in seconds.
fn source_range(clip: &Clip) -> Result<(f64, f64)> {
    match (clip.source_in, clip.source_out) {
        (Some(from), Some(to)) if to > from => Ok((from, to)),
        _ => bail!("{} has no source range (in and out)", clip.id),
    }
}

/// A clip whose range is also covered by a clip with sound on another track (b-roll over an
/// interview, say) would replace the captions of that other clip. That is refused when it would
/// remove captions; the way out is a subtitle track of its own (`--into`).
fn refuse_under_other_sound(
    project: &Project,
    subtitles: &Track,
    clip_track: &Track,
    clip: &Clip,
    op: &Op,
) -> Result<()> {
    let Op::ReplaceCaptions {
        from: Some(from),
        to: Some(to),
        ..
    } = op
    else {
        return Ok(());
    };
    let removes = subtitles
        .captions()
        .iter()
        .any(|c| c.start >= *from && c.start < *to);
    let other = project
        .tracks
        .iter()
        .filter(|t| t.id != clip_track.id)
        .flat_map(|t| t.clips())
        .find(|c| has_sound(project, c) && c.end().is_some_and(|end| c.start < *to && *from < end));
    if let (true, Some(other)) = (removes, other) {
        bail!(
            "{} plays at the same time as {} on another track, and transcribing it would replace \
             the captions there. Give it a subtitle track of its own: \
             tandemcut track add --kind subtitle, then --into <that track>",
            clip.id,
            other.id
        );
    }
    Ok(())
}

/// Decodes `file` from `from` to `to` seconds as 16 kHz mono in overlapping chunks of `chunk`
/// seconds, and returns the recognized words with their times in the source.
fn recognize_range(
    file: &Path,
    from: f64,
    to: f64,
    chunk: f64,
    recognize: &mut dyn FnMut(&[f32]) -> Result<Vec<engine::Word>>,
) -> Result<Vec<SpokenWord>> {
    assert!(chunk > OVERLAP, "a chunk must be longer than the overlap");
    let rate = f64::from(SAMPLE_RATE);
    let mut decoder = AudioDecoder::open(file, SAMPLE_RATE)?;
    decoder.seek(from)?;
    let mut words = Vec::new();
    // The source time of `samples[0]`, and where words start to count in this chunk.
    let mut chunk_start = from;
    let mut keep_from = from;
    let mut samples: Vec<f32> = Vec::new();
    let mut finished = false;
    while !finished {
        let chunk_end = (chunk_start + chunk + OVERLAP).min(to);
        let wanted = ((chunk_end - chunk_start) * rate).round() as usize;
        while samples.len() < wanted {
            let Some(block) = decoder.next_block()? else {
                break;
            };
            samples.extend(
                block
                    .samples
                    .chunks_exact(2)
                    .map(|lr| (lr[0] + lr[1]) / 2.0),
            );
        }
        samples.truncate(wanted);
        finished = chunk_end >= to || samples.len() < wanted;
        // A word belongs to this chunk up to the middle of its overlap with the next one.
        let keep_to = if finished {
            f64::INFINITY
        } else {
            chunk_end - OVERLAP / 2.0
        };
        for word in recognize(&samples)? {
            let start = chunk_start + word.start;
            if start >= keep_from && start < keep_to {
                words.push(SpokenWord {
                    text: word.text,
                    start,
                    end: word.end.map(|end| chunk_start + end),
                });
            }
        }
        if !finished {
            // The next chunk starts with this one's overlap.
            let next_start = chunk_end - OVERLAP;
            let drop = ((next_start - chunk_start) * rate).round() as usize;
            samples.drain(..drop.min(samples.len()));
            chunk_start = next_start;
            keep_from = keep_to;
        }
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::{Value, json};
    use tandemcut_core::Op;
    use tandemcut_whisper::engine::{SAMPLE_RATE, Word};

    use super::{TranscribeCmd, plan_with, recognize_range, targets};

    /// A `seconds` long tone as a WAV file, made with the ffmpeg command; `None` (test skipped)
    /// when it is missing, as in the media tests. Tests run in parallel and share the file, so
    /// it is written beside and renamed into place: a reader never sees a half-written file.
    fn tone(name: &str, seconds: u32) -> Option<PathBuf> {
        static WRITES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join("tandemcut-transcribe-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let write = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let part = dir.join(format!("{}-{write}.{name}", std::process::id()));
        let made = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!(
                "sine=frequency=440:sample_rate=44100:duration={seconds}"
            ))
            .arg(&part)
            .status()
            .is_ok_and(|s| s.success());
        if !made {
            eprintln!("skipped: the ffmpeg command is not installed (macOS: brew install ffmpeg)");
            return None;
        }
        std::fs::rename(&part, &path).unwrap();
        Some(path)
    }

    fn word(text: &str, start: f64) -> Word {
        Word {
            text: text.into(),
            start,
            end: None,
        }
    }

    /// Recognizes a word at every second and a half of each chunk, like whisper hearing the
    /// last second and a half of a chunk only partly: those words come out as "cut".
    fn every_second(samples: &[f32]) -> Vec<Word> {
        let seconds = samples.len() as f64 / f64::from(SAMPLE_RATE);
        (0..)
            .map(|i| f64::from(i) + 0.5)
            .take_while(|t| *t < seconds)
            .map(|t| word(if seconds - t < 1.5 { "cut" } else { "w" }, t))
            .collect()
    }

    #[test]
    fn overlapping_chunks_give_every_word_once_at_its_source_time() {
        let Some(file) = tone("twenty.wav", 20) else {
            return;
        };
        let mut lengths = Vec::new();
        let words = recognize_range(&file, 2.0, 18.0, 6.0, &mut |samples| {
            lengths.push(samples.len());
            Ok(every_second(samples))
        })
        .unwrap();
        let starts: Vec<f64> = words.iter().map(|w| w.start).collect();
        let expected: Vec<f64> = (2..18).map(|s| f64::from(s) + 0.5).collect();
        assert_eq!(starts, expected);
        // Words heard at a chunk's end come from the next chunk, which hears them whole; only
        // the end of the range itself has no next chunk.
        let cut: Vec<f64> = words
            .iter()
            .filter(|w| w.text == "cut")
            .map(|w| w.start)
            .collect();
        assert_eq!(cut, [17.5]);
        // 16 s read as 6 s chunks plus 4 s of overlap: 2 to 12 s, then 8 to 18 s.
        let rate = SAMPLE_RATE as usize;
        assert_eq!(lengths, [10 * rate, 10 * rate]);
    }

    #[test]
    fn a_source_shorter_than_its_out_ends_the_last_chunk() {
        let Some(file) = tone("five.wav", 5) else {
            return;
        };
        let words = recognize_range(&file, 1.0, 30.0, 600.0, &mut |s| Ok(every_second(s))).unwrap();
        assert_eq!(words.len(), 4, "{words:?}");
        assert!(words.iter().all(|w| w.start >= 1.0 && w.start < 5.0));
    }

    /// A project in `dir` with `tracks`, an audio asset `a_tone` at `tone.wav` and no subtitle
    /// track unless `tracks` holds one.
    fn project(tracks: Value) -> tandemcut_core::Project {
        serde_json::from_value(json!({
            "tandemcut": "0.1",
            "rev": 3,
            "settings": {"width": 1080, "height": 1920, "fps": 30, "sample_rate": 48000},
            "assets": [
                {"id": "a_tone", "kind": "audio", "path": "tone.wav"},
                {"id": "a_logo", "kind": "image", "path": "logo.png"}
            ],
            "tracks": tracks,
        }))
        .unwrap()
    }

    fn cmd(clip: Option<&str>, track: Option<&str>, into: Option<&str>) -> TranscribeCmd {
        TranscribeCmd {
            clip: clip.map(Into::into),
            track: track.map(Into::into),
            all: track.is_some(),
            language: "auto".into(),
            model: "small".into(),
            into: into.map(Into::into),
        }
    }

    /// Plans with a recognizer that hears "Hello there." 1 s into every chunk.
    fn plan(project: &tandemcut_core::Project, cmd: &TranscribeCmd) -> anyhow::Result<Vec<Op>> {
        let file = tone("tone.wav", 20).ok_or_else(|| anyhow::anyhow!("no ffmpeg"))?;
        let project_path = file.with_file_name("p.tandem.json");
        let targets = targets(cmd, project)?;
        let plan = plan_with(
            cmd,
            project,
            &project_path,
            &targets,
            600.0,
            &mut |_, _, _| Ok(vec![word("Hello", 1.0), word("there.", 1.3)]),
        )?;
        Ok(plan.ops)
    }

    fn has_ffmpeg() -> bool {
        tone("tone.wav", 20).is_some()
    }

    #[test]
    fn a_clip_gets_a_new_subtitle_track_and_captions_in_its_range() {
        if !has_ffmpeg() {
            return;
        }
        let project = project(json!([
            {"id": "t_1", "kind": "audio", "clips": [
                {"id": "c_1", "asset": "a_tone", "start": 10, "in": 2, "out": 8}
            ]}
        ]));
        let ops = plan(&project, &cmd(Some("c_1"), None, None)).unwrap();
        let [
            Op::AddTrack { track, .. },
            Op::ReplaceCaptions {
                track: into,
                captions,
                from,
                to,
            },
        ] = ops.as_slice()
        else {
            panic!("{ops:?}");
        };
        assert_eq!(track["id"], "t_subs");
        assert_eq!(into, "t_subs");
        assert_eq!((*from, *to), (Some(10.0), Some(16.0)));
        // Source 3.0 is timeline 11.0.
        assert_eq!(captions[0]["text"], "Hello there.");
        assert_eq!(captions[0]["start"], 11.0);
    }

    #[test]
    fn all_skips_clips_without_sound_and_a_clip_without_sound_is_refused() {
        let project = project(json!([
            {"id": "t_1", "kind": "video", "clips": [
                {"id": "c_2", "asset": "a_tone", "start": 8, "in": 0, "out": 4},
                {"id": "c_1", "asset": "a_tone", "start": 0, "in": 0, "out": 4},
                {"id": "c_logo", "asset": "a_logo", "start": 4, "duration": 2}
            ]}
        ]));
        assert_eq!(
            targets(&cmd(None, Some("t_1"), None), &project).unwrap(),
            ["c_1", "c_2"]
        );
        let error = targets(&cmd(Some("c_logo"), None, None), &project).unwrap_err();
        assert!(error.to_string().contains("no sound"), "{error}");
        assert!(targets(&cmd(Some("c_9"), None, None), &project).is_err());
    }

    #[test]
    fn b_roll_over_captioned_speech_is_refused_unless_it_has_its_own_track() {
        if !has_ffmpeg() {
            return;
        }
        let project = project(json!([
            {"id": "t_main", "kind": "audio", "clips": [
                {"id": "c_1", "asset": "a_tone", "start": 0, "in": 0, "out": 10}
            ]},
            {"id": "t_broll", "kind": "video", "clips": [
                {"id": "c_2", "asset": "a_tone", "start": 2, "in": 0, "out": 3}
            ]},
            {"id": "t_subs", "kind": "subtitle", "captions": [
                {"id": "s_1", "start": 3.0, "end": 4.0, "text": "Interview"}
            ]},
            {"id": "t_subs_2", "kind": "subtitle"}
        ]));
        let error = plan(&project, &cmd(Some("c_2"), None, Some("t_subs"))).unwrap_err();
        assert!(
            error.to_string().contains("plays at the same time as c_1"),
            "{error}"
        );
        let ops = plan(&project, &cmd(Some("c_2"), None, Some("t_subs_2"))).unwrap();
        assert!(matches!(&ops[..], [Op::ReplaceCaptions { track, .. }] if track == "t_subs_2"));
        // Several subtitle tracks and no --into: the user picks.
        let error = plan(&project, &cmd(Some("c_1"), None, None)).unwrap_err();
        assert!(error.to_string().contains("--into"), "{error}");
    }
}
