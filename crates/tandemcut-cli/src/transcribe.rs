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

use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context, Result, anyhow, bail};
use clap::{ArgGroup, Args};
use serde_json::json;
use tandemcut_core::time::format_time;
use tandemcut_core::transcript::{SpokenWord, captions_op, left_over_into, on_timeline, owner};
use tandemcut_core::{AssetKind, Caption, Clip, Op, Project, Track, TrackKind};
use tandemcut_media::AudioDecoder;
use tandemcut_whisper::engine::{self, Engine, SAMPLE_RATE};
use tandemcut_whisper::models::{self, CheckedModel, Curl, Purpose};

use crate::edit::Plan;
use crate::models as models_cli;
use crate::transcribe_job::Progress;

/// Seconds of source in one chunk, and how much neighbouring chunks overlap.
const CHUNK: f64 = 600.0;
const OVERLAP: f64 = 4.0;
/// The VAD model transcribe uses (the #11 spike's).
const VAD: &str = "silero-v5.1.2";
/// The ID a new subtitle track gets when it is free; see [`Transcription::into_plan`].
const NEW_TRACK: &str = "t_subs";

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("what").required(true).args(["clip", "track"])))]
pub struct TranscribeCmd {
    /// The clip to transcribe.
    #[arg(long, value_name = "CLIP", conflicts_with = "all")]
    pub clip: Option<String>,
    /// Transcribe the clips of this track (with --all).
    #[arg(long, value_name = "TRACK", requires = "all")]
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
    #[arg(long, value_name = "SUBTITLE_TRACK")]
    pub into: Option<String>,
    /// Run as transcription job ID, writing its progress and result into the job's record: the
    /// background process that the MCP server's transcribe tool starts.
    #[arg(long, hide = true, value_name = "ID")]
    pub job: Option<String>,
}

/// Turns 16 kHz mono samples into words, times in seconds from the first sample.
pub(crate) trait Recognize {
    fn recognize(&mut self, samples: &[f32], language: Option<&str>) -> Result<Vec<engine::Word>>;
}

/// The real recognizer: whisper.cpp, loaded once for all clips.
struct Whisper {
    engine: Engine,
    label: String,
    /// Which clip this is, and of how many.
    place: (usize, usize),
    /// The part of the clip the current piece covers.
    part: Part,
    /// The whole percent of the clip shown so far, so it only climbs over the clip's pieces.
    shown: Rc<Cell<i64>>,
    progress: Progress,
    /// The languages whisper.cpp used, in the order first heard.
    heard: Vec<String>,
}

impl Recognize for Whisper {
    fn recognize(&mut self, samples: &[f32], language: Option<&str>) -> Result<Vec<engine::Word>> {
        let options = engine::Options {
            language: language.map(str::to_owned),
            ..engine::Options::default()
        };
        let label = self.label.clone();
        let place = self.place;
        let part = self.part;
        let progress = self.progress.clone();
        let shown = Rc::clone(&self.shown);
        let transcript = self
            .engine
            .transcribe(samples, SAMPLE_RATE, &options, move |done| {
                let mut so_far = shown.get();
                progress.recognizing(&label, place, part.of(done), &mut so_far);
                shown.set(so_far);
            })
            .map_err(|e| anyhow!(e))?;
        if part.to >= 1.0 {
            self.progress.recognized();
        }
        if let Some(language) = transcript.language
            && !self.heard.contains(&language)
        {
            self.heard.push(language);
        }
        Ok(transcript.words)
    }
}

/// A model that could not be fetched, or a downloaded one that changed on disk since. It exits
/// with the code `tandemcut models` uses for the same failure: 5 for a failed download, 2 for a
/// changed file.
#[derive(Debug)]
pub(crate) struct ModelFailure {
    pub(crate) exit: u8,
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

impl std::fmt::Display for ModelFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ModelFailure {}

/// The error for a model that `models::ensure` refused. `downloading` says whether the file was
/// being fetched or was already in the cache.
fn model_failure(e: models::Error, downloading: bool, name: &str) -> anyhow::Error {
    match e {
        models::Error::HashMismatch { .. } if !downloading => ModelFailure {
            exit: crate::edit::EXIT_VALIDATION,
            code: "MODEL_CHANGED",
            message: format!(
                "{e}: the downloaded file changed; fetch it again with \
                 `tandemcut models download {name} --force`"
            ),
        }
        .into(),
        e @ (models::Error::Download { .. } | models::Error::HashMismatch { .. }) => ModelFailure {
            exit: models_cli::EXIT_DOWNLOAD_FAILED,
            code: "DOWNLOAD_FAILED",
            message: e.to_string(),
        }
        .into(),
        e => anyhow!(e),
    }
}

/// Downloads the speech and VAD models on first use and loads them.
fn load_whisper(speech: &models::Model, progress: &Progress) -> Result<Whisper> {
    let vad = models::find(VAD)?;
    let dir = models::models_dir().ok_or(models::Error::NoCacheFolder)?;
    let fetch = |m: &models::Model| -> Result<CheckedModel> {
        let downloading = models::path_in(&dir, m).is_none();
        if downloading {
            progress.download_starts(m);
        }
        let mut shown = 0;
        let checked = models::ensure(&dir, m, &Curl::default(), &mut |bytes| {
            progress.downloaded(m, bytes, &mut shown);
        });
        if downloading {
            progress.download_ends();
        }
        checked.map_err(|e| model_failure(e, downloading, m.name))
    };
    let (speech, vad) = (fetch(speech)?, fetch(vad)?);
    progress.loading();
    let engine = Engine::load(&speech, &vad).map_err(|e| anyhow!(e))?;
    Ok(Whisper {
        engine,
        label: String::new(),
        place: (1, 1),
        part: Part { from: 0.0, to: 1.0 },
        shown: Rc::new(Cell::new(-1)),
        progress: progress.clone(),
        heard: Vec::new(),
    })
}

/// Transcribes with the real speech engine. Everything that can be refused is refused before a
/// model is downloaded or loaded.
pub(crate) fn plan(
    cmd: TranscribeCmd,
    project: &Project,
    project_path: &Path,
    progress: &Progress,
) -> Result<Transcription> {
    let checked = check(&cmd, project, project_path)?;
    let mut whisper = load_whisper(checked.model, progress)?;
    let clips: Vec<&str> = checked.targets.iter().map(|t| t.clip.id.as_str()).collect();
    let mut transcription = run(
        &checked,
        project,
        CHUNK,
        &mut |clip, samples, language, part| {
            if whisper.label != clip {
                whisper.shown.set(-1);
            }
            whisper.label = clip.to_owned();
            whisper.part = part;
            let n = clips.iter().position(|c| *c == clip).map_or(1, |i| i + 1);
            whisper.place = (n, clips.len());
            whisper.recognize(samples, language)
        },
    )?;
    if checked.language.is_none() {
        transcription.detected = whisper.heard;
    }
    Ok(transcription)
}

/// One clip to transcribe.
struct Target<'a> {
    track: &'a Track,
    clip: &'a Clip,
    /// Its media file, found and holding audio.
    file: PathBuf,
}

/// A transcription that passed every check: what is left is recognition.
pub(crate) struct Checked<'a> {
    targets: Vec<Target<'a>>,
    /// The subtitle track to write to, as it is or, when `new_track`, as it will be made.
    subtitles: Track,
    new_track: bool,
    language: Option<String>,
    model: &'static models::Model,
}

/// Checks the command against the project and the media files: the model and language names,
/// the clips, that their files exist and hold audio, the subtitle track, and that no captions
/// of another clip would be replaced.
pub(crate) fn check<'a>(
    cmd: &TranscribeCmd,
    project: &'a Project,
    project_path: &Path,
) -> Result<Checked<'a>> {
    let model = models::find(&cmd.model)?;
    if model.purpose != Purpose::Speech {
        bail!(
            "{} is a VAD model; give a speech model: base, small or medium",
            cmd.model
        );
    }
    let language = match cmd.language.as_str() {
        "auto" | "" => None,
        code if engine::known_language(code) => Some(code.to_owned()),
        code => bail!(
            "{code} is not a language the speech model knows; give a code such as en or tr, or auto"
        ),
    };
    let (subtitles, new_track) = match subtitle_track(project, cmd.into.as_deref())? {
        Some(track) => (track.clone(), false),
        None => (
            serde_json::from_value(new_track_json(NEW_TRACK))
                .context("making the subtitle track")?,
            true,
        ),
    };
    let folder = project_path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let mut targets = targets(cmd, project, &folder)?;
    let mut covered = Vec::new();
    for (i, target) in targets.iter().enumerate() {
        let clip = target.clip;
        let range = captions_op(&subtitles, target.track, clip, &[], project)
            .map_err(|e| anyhow!("{}: {e}", clip.id))?;
        if let Some(Op::ReplaceCaptions {
            from: Some(from),
            to: Some(to),
            ..
        }) = range
        {
            refuse_others_captions(project, &subtitles, target.track, clip, Some((from, to)))?;
            continue;
        }
        // Captions already cover the whole clip, so nothing would be written (#88). Under
        // another clip's captions, that clip may be playing on another track: b-roll.
        refuse_others_captions(project, &subtitles, target.track, clip, None)?;
        let end = clip.end().unwrap_or(clip.start);
        let why = format!(
            "captions on {} already cover its time ({}–{})",
            subtitles.id,
            format_time(clip.start),
            format_time(end)
        );
        if cmd.clip.is_some() {
            bail!(
                "nothing to transcribe in {}: {why}. Remove or shorten them, or write to a \
                 subtitle track of its own with --into",
                clip.id
            );
        }
        eprintln!("Skipping {}: {why}", clip.id);
        covered.push(i);
    }
    for i in covered.into_iter().rev() {
        targets.remove(i);
    }
    if targets.is_empty() {
        bail!(
            "{} has no clips left to transcribe: captions on {} already cover them",
            cmd.track.as_deref().unwrap_or_default(),
            subtitles.id
        );
    }
    Ok(Checked {
        targets,
        subtitles,
        new_track,
        language,
        model,
    })
}

fn new_track_json(id: &str) -> serde_json::Value {
    json!({"id": id, "kind": "subtitle", "name": "Subtitles"})
}

/// The clips to transcribe, in timeline order. `--clip` refuses a clip without sound; `--all`
/// skips it, saying so. A missing or unreadable file is refused either way.
fn targets<'a>(
    cmd: &TranscribeCmd,
    project: &'a Project,
    folder: &Path,
) -> Result<Vec<Target<'a>>> {
    let mut clips: Vec<(&Track, &Clip)> = if let Some(id) = &cmd.clip {
        vec![find_clip(project, id)?]
    } else {
        let id = cmd.track.as_deref().unwrap_or_default();
        let track = project
            .tracks
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| anyhow!("there is no track {id}"))?;
        track.clips().iter().map(|c| (track, c)).collect()
    };
    clips.sort_by(|a, b| a.1.start.total_cmp(&b.1.start));
    let one = cmd.clip.is_some();
    let mut targets = Vec::new();
    for (track, clip) in clips {
        let id = &clip.id;
        let asset = clip.asset.as_deref().and_then(|a| project.asset(a));
        let Some(asset) = asset.filter(|a| matches!(a.kind, AssetKind::Video | AssetKind::Audio))
        else {
            if one {
                bail!("{id} has no sound to transcribe: only video and audio clips have speech");
            }
            continue;
        };
        source_range(clip)?;
        let file = folder.join(&asset.path);
        if !file.is_file() {
            bail!("{id} uses {}, which is missing", file.display());
        }
        let info = tandemcut_media::probe_cached(&file)
            .map_err(|e| anyhow!("{id}: cannot read {}: {e}", file.display()))?
            .info;
        if !info.has_audio {
            if one {
                bail!(
                    "{id} has no sound to transcribe: {} has no audio",
                    asset.path
                );
            }
            eprintln!("Skipping {id}: {} has no audio", asset.path);
            continue;
        }
        targets.push(Target { track, clip, file });
    }
    if targets.is_empty() {
        bail!(
            "{} has no clips with sound to transcribe",
            cmd.track.as_deref().unwrap_or_default()
        );
    }
    Ok(targets)
}

/// The clip `id` and the track it is on.
fn find_clip<'a>(project: &'a Project, id: &str) -> Result<(&'a Track, &'a Clip)> {
    project
        .tracks
        .iter()
        .find_map(|t| t.clips().iter().find(|c| c.id == id).map(|c| (t, c)))
        .ok_or_else(|| anyhow!("there is no clip {id}"))
}

/// Gives a clip's source samples to the recognizer and returns its words.
type RecognizeFn<'a> =
    dyn FnMut(&str, &[f32], Option<&str>, Part) -> Result<Vec<engine::Word>> + 'a;

/// Recognizes one piece of a clip's audio, told which part of the clip it covers.
type RecognizePiece<'a> = dyn FnMut(&[f32], Part) -> Result<Vec<engine::Word>> + 'a;

/// The part of a clip's source range one piece of audio covers, as fractions of the range, so a
/// clip longer than [`CHUNK`] reports one percent over all its pieces rather than one per piece.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Part {
    pub(crate) from: f64,
    pub(crate) to: f64,
}

impl Part {
    /// How far through the clip a piece `done` (0 to 1) through itself is.
    fn of(self, done: f64) -> f64 {
        (self.from + done.clamp(0.0, 1.0) * (self.to - self.from)).clamp(0.0, 1.0)
    }
}

/// What a transcription will write, before the subtitle track it makes has its ID.
pub(crate) struct Transcription {
    ops: Vec<Op>,
    track: String,
    new_track: bool,
    clips: Vec<String>,
    /// Words written as captions.
    written: usize,
    /// Words heard in a clip but left out, since an earlier clip's captions already cover that
    /// time (a transition).
    left_out: usize,
    /// With `--language auto`, the languages the speech model detected, shown in the summary
    /// line so a wrong guess is seen at once.
    detected: Vec<String>,
}

impl Transcription {
    /// The plan to apply. A new subtitle track gets the first free ID in `taken` (every ID the
    /// project uses or ever used, read once the project is open for writing): `t_subs`, or
    /// `t_subs_2`, ... when an undone transcription already used it, since IDs are never reused.
    pub(crate) fn into_plan(mut self, taken: &HashSet<String>) -> Plan {
        if self.new_track {
            let id = tandemcut_core::adding::free_id(NEW_TRACK, taken);
            for op in &mut self.ops {
                match op {
                    Op::AddTrack { track, .. } => {
                        track.insert("id".into(), json!(id));
                    }
                    Op::ReplaceCaptions { track, .. } => track.clone_from(&id),
                    _ => {}
                }
            }
            self.track = id;
        }
        let Transcription {
            ops,
            track,
            clips,
            written,
            left_out,
            detected,
            ..
        } = self;
        let clips = clips.join(", ");
        Plan {
            ops,
            describe: Box::new(move |_| {
                let words = if written == 1 { "word" } else { "words" };
                let mut line =
                    format!("Transcribed {clips}: {written} {words} into captions on {track}");
                if left_out > 0 {
                    let words = if left_out == 1 { "word" } else { "words" };
                    line.push_str(&format!(
                        "; {left_out} {words} left out where an earlier clip's captions already cover the time"
                    ));
                }
                if !detected.is_empty() {
                    line.push_str(&format!(" (language detected: {})", detected.join(", ")));
                }
                line
            }),
        }
    }
}

/// Recognizes the checked clips and makes their operations.
pub(crate) fn run(
    checked: &Checked<'_>,
    project: &Project,
    chunk: f64,
    recognize: &mut RecognizeFn<'_>,
) -> Result<Transcription> {
    let mut ops = Vec::new();
    if checked.new_track {
        ops.push(Op::AddTrack {
            track: new_track_json(NEW_TRACK)
                .as_object()
                .cloned()
                .unwrap_or_default(),
            index: None,
        });
    }
    let language = checked.language.as_deref();
    let (mut written, mut left_out) = (0, 0);
    // Captions an earlier operation here already removed or replaced, so none is removed twice.
    let mut gone: HashSet<&str> = HashSet::new();
    for Target { track, clip, file } in &checked.targets {
        let id = &clip.id;
        let (from, to) = source_range(clip)?;
        let words = recognize_range(file, from, to, chunk, &mut |samples, part| {
            recognize(id, samples, language, part)
        })
        .with_context(|| format!("transcribing {id} ({})", file.display()))?;
        let heard = on_timeline(&words, clip).len();
        let Some(op) = captions_op(&checked.subtitles, track, clip, &words, project)
            .map_err(|e| anyhow!("{id}: {e}"))?
        else {
            left_out += heard;
            continue;
        };
        let kept = words_in(&op);
        written += kept;
        left_out += heard.saturating_sub(kept);
        if let Op::ReplaceCaptions {
            from: Some(from),
            to: Some(to),
            ..
        } = op
        {
            for caption in left_over_into(&checked.subtitles, project, from) {
                if gone.insert(&caption.id) {
                    ops.push(Op::RemoveCaption {
                        id: caption.id.clone(),
                        prune: false,
                    });
                }
            }
            gone.extend(
                checked
                    .subtitles
                    .captions()
                    .iter()
                    .filter(|c| c.start >= from && c.start < to)
                    .map(|c| c.id.as_str()),
            );
        }
        ops.push(op);
    }
    Ok(Transcription {
        ops,
        track: checked.subtitles.id.clone(),
        new_track: checked.new_track,
        clips: checked.targets.iter().map(|t| t.clip.id.clone()).collect(),
        written,
        left_out,
        detected: Vec::new(),
    })
}

/// The words in the captions a `replace_captions` writes.
fn words_in(op: &Op) -> usize {
    let Op::ReplaceCaptions { captions, .. } = op else {
        return 0;
    };
    captions
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["words"].as_array())
        .map(Vec::len)
        .sum()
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

/// Refuses to replace captions that belong to another clip: ones in the range `[from, to)`
/// of another clip, or any while a clip the track has captions for plays at the same time on
/// another track (b-roll over an interview). A caption belongs to the clip it names only while
/// that clip plays at the caption's start: once the clip is removed, split (the caption is then
/// under the other half), moved or trimmed away from it, the caption is left over and replaced
/// like one made by hand. Captions of this clip are replaced, so transcribing again is fine.
/// Another clip with sound that the track has no captions for (a music bed) is no reason to
/// refuse.
///
/// `range` is what the operation would replace. `None` means captions already cover the whole
/// clip, so nothing is replaced; the b-roll check then looks at the clip's own time, since a
/// b-roll wholly under one caption of the interview leaves the range empty (#88).
fn refuse_others_captions(
    project: &Project,
    subtitles: &Track,
    clip_track: &Track,
    clip: &Clip,
    range: Option<(f64, f64)>,
) -> Result<()> {
    let fix = "Give it a subtitle track of its own: tandemcut track add --kind subtitle, \
               then --into <that track>";
    // Captions of other clips, each with the clip it names, while that clip plays under it.
    let others: Vec<(&Caption, &str)> = subtitles
        .captions()
        .iter()
        .filter_map(|caption| {
            let owner = owner(project, caption).filter(|o| o.id != clip.id)?;
            Some((caption, owner.id.as_str()))
        })
        .collect();
    let replaced = range.and_then(|(from, to)| {
        others
            .iter()
            .find(|(caption, _)| caption.start >= from && caption.start < to)
    });
    if let Some((_, other)) = replaced {
        bail!(
            "transcribing {} would replace the captions of {other} on {}. {fix}",
            clip.id,
            subtitles.id
        );
    }
    let (from, to) = range.unwrap_or((clip.start, clip.end().unwrap_or(clip.start)));
    let served: HashSet<&str> = others.iter().map(|(_, id)| *id).collect();
    let playing = project
        .tracks
        .iter()
        .filter(|t| t.id != clip_track.id)
        .flat_map(|t| t.clips())
        .find(|c| {
            served.contains(c.id.as_str()) && c.end().is_some_and(|end| c.start < to && from < end)
        });
    if let Some(other) = playing {
        bail!(
            "{} plays at the same time as {} on another track, whose captions are on {}. {fix}",
            clip.id,
            other.id,
            subtitles.id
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
    recognize: &mut RecognizePiece<'_>,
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
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|[l, r]| (l + r) / 2.0),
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
        let span = (to - from).max(f64::EPSILON);
        let part = Part {
            from: ((chunk_start - from) / span).clamp(0.0, 1.0),
            to: if finished {
                1.0
            } else {
                ((chunk_end - from) / span).clamp(0.0, 1.0)
            },
        };
        for word in recognize(&samples, part)? {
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
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    use serde_json::{Value, json};
    use tandemcut_core::{Op, Project, Selector, Session};
    use tandemcut_whisper::engine::{SAMPLE_RATE, Word};
    use tandemcut_whisper::models;

    use super::{Part, TranscribeCmd, Transcription, check, model_failure, recognize_range, run};

    /// A fresh folder for one test, removed when the test ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let dir = std::env::temp_dir().join(format!(
                "tandemcut-transcribe-{name}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Makes `name` in `dir` with the ffmpeg command from a lavfi `source`; false (test skipped)
    /// when the command is missing, as in the media tests.
    fn ffmpeg(dir: &Scratch, name: &str, source: &str) -> bool {
        let made = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", source])
            .arg(dir.path(name))
            .status()
            .is_ok_and(|s| s.success());
        if !made {
            eprintln!("skipped: the ffmpeg command is not installed (macOS: brew install ffmpeg)");
        }
        made
    }

    /// A `seconds` long tone as `name` in `dir`.
    fn tone(dir: &Scratch, name: &str, seconds: u32) -> Option<PathBuf> {
        let source = format!("sine=frequency=440:sample_rate=44100:duration={seconds}");
        ffmpeg(dir, name, &source).then(|| dir.path(name))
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
    fn a_piece_reports_how_far_through_the_whole_clip_it_is() {
        let second = Part {
            from: 0.25,
            to: 0.5,
        };
        assert_eq!(second.of(0.0), 0.25);
        assert_eq!(second.of(0.5), 0.375);
        assert_eq!(second.of(1.0), 0.5);
        assert_eq!(second.of(7.0), 0.5);
    }

    #[test]
    fn overlapping_chunks_give_every_word_once_at_its_source_time() {
        let dir = Scratch::new("chunks");
        let Some(file) = tone(&dir, "twenty.wav", 20) else {
            return;
        };
        let mut lengths = Vec::new();
        let mut parts = Vec::new();
        let words = recognize_range(&file, 2.0, 18.0, 6.0, &mut |samples, part| {
            lengths.push(samples.len());
            parts.push(part);
            Ok(every_second(samples))
        })
        .unwrap();
        // Each piece says which part of the range it covers, so progress runs once from 0 to 1
        // over the whole range rather than once per piece (#118).
        assert!(parts.len() > 1, "{parts:?}");
        assert_eq!(parts[0].from, 0.0);
        assert_eq!(parts.last().unwrap().to, 1.0);
        for pair in parts.windows(2) {
            assert!(
                pair[0].from < pair[1].from && pair[1].from < pair[0].to,
                "{parts:?}"
            );
        }
        assert!(parts.iter().all(|p| p.from < p.to), "{parts:?}");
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
        let dir = Scratch::new("short");
        let Some(file) = tone(&dir, "five.wav", 5) else {
            return;
        };
        let words =
            recognize_range(&file, 1.0, 30.0, 600.0, &mut |s, _| Ok(every_second(s))).unwrap();
        assert_eq!(words.len(), 4, "{words:?}");
        assert!(words.iter().all(|w| w.start >= 1.0 && w.start < 5.0));
    }

    /// A folder holding `tone.wav` (20 s), `silent.mp4` (a video with no audio) and a project
    /// with `tracks`: assets `a_tone` (audio), `a_silent` (video), `a_logo` (an image) and
    /// `a_gone` (an audio file that is missing). `None` without the ffmpeg command.
    fn folder(name: &str, tracks: Value) -> Option<(Scratch, Project, PathBuf)> {
        let dir = Scratch::new(name);
        tone(&dir, "tone.wav", 20)?;
        if !ffmpeg(&dir, "silent.mp4", "testsrc=duration=2:size=64x64:rate=10") {
            return None;
        }
        let project: Project = serde_json::from_value(json!({
            "tandemcut": "0.1",
            "rev": 0,
            "settings": {"width": 1080, "height": 1920, "fps": 30, "sample_rate": 48000},
            "assets": [
                {"id": "a_tone", "kind": "audio", "path": "tone.wav"},
                {"id": "a_silent", "kind": "video", "path": "silent.mp4"},
                {"id": "a_logo", "kind": "image", "path": "logo.png"},
                {"id": "a_gone", "kind": "audio", "path": "gone.wav"}
            ],
            "tracks": tracks,
        }))
        .unwrap();
        let path = dir.path("p.tandem.json");
        Some((dir, project, path))
    }

    fn cmd(clip: Option<&str>, track: Option<&str>, into: Option<&str>) -> TranscribeCmd {
        TranscribeCmd {
            clip: clip.map(Into::into),
            track: track.map(Into::into),
            all: track.is_some(),
            language: "auto".into(),
            model: "small".into(),
            into: into.map(Into::into),
            job: None,
        }
    }

    /// Checks and transcribes with a recognizer that hears `words` (source seconds) in every
    /// chunk.
    fn transcribe(
        project: &Project,
        path: &Path,
        cmd: &TranscribeCmd,
        words: &[(&str, f64)],
    ) -> anyhow::Result<Transcription> {
        let checked = check(cmd, project, path)?;
        run(&checked, project, 600.0, &mut |_, _, _, _| {
            Ok(words.iter().map(|(t, s)| word(t, *s)).collect())
        })
    }

    const HELLO: &[(&str, f64)] = &[("Hello", 1.0), ("there.", 1.3)];

    fn ops(project: &Project, path: &Path, cmd: &TranscribeCmd) -> anyhow::Result<Vec<Op>> {
        Ok(transcribe(project, path, cmd, HELLO)?
            .into_plan(&HashSet::new())
            .ops)
    }

    #[test]
    fn a_clip_gets_a_new_subtitle_track_and_captions_that_name_it() {
        let Some((_dir, project, path)) = folder(
            "new-track",
            json!([
                {"id": "t_1", "kind": "audio", "clips": [
                    {"id": "c_1", "asset": "a_tone", "start": 10, "in": 2, "out": 8}
                ]}
            ]),
        ) else {
            return;
        };
        let ops = ops(&project, &path, &cmd(Some("c_1"), None, None)).unwrap();
        let [
            Op::AddTrack { track, .. },
            Op::ReplaceCaptions {
                track: into,
                captions,
                from,
                to,
                clip,
            },
        ] = ops.as_slice()
        else {
            panic!("{ops:?}");
        };
        assert_eq!(track["id"], "t_subs");
        assert_eq!(into, "t_subs");
        assert_eq!((*from, *to), (Some(10.0), Some(16.0)));
        assert_eq!(clip.as_deref(), Some("c_1"));
        // Source 3.0 is timeline 11.0.
        assert_eq!(captions[0]["text"], "Hello there.");
        assert_eq!(captions[0]["start"], 11.0);
        assert_eq!(captions[0]["clip"], "c_1");
    }

    #[test]
    fn a_new_track_takes_the_first_id_never_used() {
        let Some((_dir, project, path)) = folder(
            "track-id",
            json!([
                {"id": "t_1", "kind": "audio", "clips": [
                    {"id": "c_1", "asset": "a_tone", "start": 0, "in": 0, "out": 5}
                ]}
            ]),
        ) else {
            return;
        };
        let taken: HashSet<String> = ["t_subs".to_owned(), "t_1".to_owned()].into();
        let plan = transcribe(&project, &path, &cmd(Some("c_1"), None, None), HELLO)
            .unwrap()
            .into_plan(&taken);
        let [
            Op::AddTrack { track, .. },
            Op::ReplaceCaptions { track: into, .. },
        ] = plan.ops.as_slice()
        else {
            panic!("{:?}", plan.ops);
        };
        assert_eq!(track["id"], "t_subs_2");
        assert_eq!(into, "t_subs_2");
        assert!((plan.describe)(&[]).contains("on t_subs_2"));
    }

    #[test]
    fn transcribing_again_after_an_undo_makes_a_new_track() {
        let Some((_dir, project, path)) = folder(
            "undo",
            json!([
                {"id": "t_1", "kind": "audio", "clips": [
                    {"id": "c_1", "asset": "a_tone", "start": 0, "in": 0, "out": 5}
                ]}
            ]),
        ) else {
            return;
        };
        tandemcut_core::write_new_file(&path, &project).unwrap();
        let mut tracks = Vec::new();
        for _ in 0..2 {
            let mut session = Session::open(&path, tandemcut_core::Actor::Cli).unwrap();
            let read = session.project().clone();
            let transcription =
                transcribe(&read, &path, &cmd(Some("c_1"), None, None), HELLO).unwrap();
            let plan = transcription.into_plan(&session.taken_ids().unwrap());
            session.apply(plan.ops, read.rev).unwrap();
            let subs = session.project().tracks.last().unwrap();
            tracks.push(subs.id.clone());
            assert_eq!(subs.captions()[0].clip.as_deref(), Some("c_1"));
            session.undo(Selector::Last(None)).unwrap();
        }
        assert_eq!(tracks, ["t_subs", "t_subs_2"]);
    }

    #[test]
    fn all_skips_clips_without_sound_and_one_without_sound_is_refused() {
        let Some((_dir, project, path)) = folder(
            "sound",
            json!([
                {"id": "t_1", "kind": "video", "clips": [
                    {"id": "c_2", "asset": "a_tone", "start": 8, "in": 0, "out": 4},
                    {"id": "c_1", "asset": "a_tone", "start": 0, "in": 0, "out": 4},
                    {"id": "c_logo", "asset": "a_logo", "start": 4, "duration": 2},
                    {"id": "c_silent", "asset": "a_silent", "start": 6, "in": 0, "out": 2}
                ]},
                {"id": "t_2", "kind": "audio", "clips": [
                    {"id": "c_gone", "asset": "a_gone", "start": 0, "in": 0, "out": 4}
                ]}
            ]),
        ) else {
            return;
        };
        let checked = check(&cmd(None, Some("t_1"), None), &project, &path).unwrap();
        let ids: Vec<&str> = checked.targets.iter().map(|t| t.clip.id.as_str()).collect();
        assert_eq!(ids, ["c_1", "c_2"]);
        for (clip, says) in [
            ("c_logo", "no sound"),
            ("c_silent", "silent.mp4 has no audio"),
            ("c_gone", "gone.wav, which is missing"),
            ("c_9", "no clip c_9"),
        ] {
            let error = check(&cmd(Some(clip), None, None), &project, &path)
                .err()
                .unwrap_or_else(|| panic!("{clip} was not refused"));
            let text = format!("{error:#}");
            assert!(text.contains(says), "{clip}: {text}");
            assert_eq!(
                text.matches("No such file").count(),
                0,
                "{clip}: say it once, plainly: {text}"
            );
        }
        // A missing file stops --all too: it is not a clip without sound.
        let error = check(&cmd(None, Some("t_2"), None), &project, &path)
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("missing"), "{error:#}");
    }

    #[test]
    fn an_unknown_language_or_a_vad_model_is_refused_before_any_model_is_loaded() {
        let Some((_dir, project, path)) = folder(
            "names",
            json!([
                {"id": "t_1", "kind": "audio", "clips": [
                    {"id": "c_1", "asset": "a_tone", "start": 0, "in": 0, "out": 5}
                ]}
            ]),
        ) else {
            return;
        };
        let mut wrong = cmd(Some("c_1"), None, None);
        wrong.language = "xx".into();
        let error = check(&wrong, &project, &path).err().unwrap();
        assert!(
            error.to_string().contains("xx is not a language"),
            "{error}"
        );
        let mut vad = cmd(Some("c_1"), None, None);
        vad.model = super::VAD.into();
        let error = check(&vad, &project, &path).err().unwrap();
        assert!(error.to_string().contains("VAD model"), "{error}");
        let mut turkish = cmd(Some("c_1"), None, None);
        turkish.language = "tr".into();
        assert_eq!(
            check(&turkish, &project, &path)
                .unwrap()
                .language
                .as_deref(),
            Some("tr")
        );
    }

    /// An interview `c_1` (0 to 10 s) on `t_main`, a b-roll `c_2` with sound (2 to 5 s) on
    /// `t_broll`, a music bed `c_music` under all of it, and `captions` on `t_subs`.
    fn interview(name: &str, captions: Value) -> Option<(Scratch, Project, PathBuf)> {
        folder(
            name,
            json!([
                {"id": "t_main", "kind": "audio", "clips": [
                    {"id": "c_1", "asset": "a_tone", "start": 0, "in": 0, "out": 10}
                ]},
                {"id": "t_broll", "kind": "video", "clips": [
                    {"id": "c_2", "asset": "a_tone", "start": 2, "in": 0, "out": 3}
                ]},
                {"id": "t_music", "kind": "audio", "clips": [
                    {"id": "c_music", "asset": "a_tone", "start": 0, "in": 0, "out": 12}
                ]},
                {"id": "t_subs", "kind": "subtitle", "captions": captions},
                {"id": "t_subs_2", "kind": "subtitle"}
            ]),
        )
    }

    #[test]
    fn b_roll_over_transcribed_speech_is_refused_unless_it_has_its_own_track() {
        let Some((_dir, project, path)) = interview(
            "b-roll",
            json!([{"id": "s_1", "start": 6.0, "end": 7.0, "text": "Interview", "clip": "c_1"}]),
        ) else {
            return;
        };
        // No caption of c_1 lies in c_2's range, but c_1 plays under it.
        let error = ops(&project, &path, &cmd(Some("c_2"), None, Some("t_subs"))).unwrap_err();
        assert!(
            error.to_string().contains("plays at the same time as c_1"),
            "{error}"
        );
        let ops = ops(&project, &path, &cmd(Some("c_2"), None, Some("t_subs_2"))).unwrap();
        assert!(matches!(&ops[..], [Op::ReplaceCaptions { track, .. }] if track == "t_subs_2"));
        // Several subtitle tracks and no --into: the user picks.
        let error = check(&cmd(Some("c_1"), None, None), &project, &path)
            .err()
            .unwrap();
        assert!(error.to_string().contains("--into"), "{error}");
    }

    #[test]
    fn captions_of_another_clip_in_the_range_are_refused() {
        let Some((_dir, project, path)) = interview(
            "other",
            json!([{"id": "s_1", "start": 3.0, "end": 4.0, "text": "B-roll", "clip": "c_2"}]),
        ) else {
            return;
        };
        let error = ops(&project, &path, &cmd(Some("c_1"), None, Some("t_subs"))).unwrap_err();
        assert!(
            error.to_string().contains("replace the captions of c_2"),
            "{error}"
        );
    }

    #[test]
    fn transcribing_again_over_a_music_bed_or_hand_made_captions_goes_through() {
        let Some((_dir, project, path)) = interview(
            "again",
            json!([
                {"id": "s_1", "start": 1.0, "end": 2.0, "text": "Old", "clip": "c_1"},
                {"id": "s_2", "start": 4.0, "end": 5.0, "text": "Typed by hand"},
                {"id": "s_3", "start": 6.0, "end": 7.0, "text": "Of a removed clip", "clip": "c_7"}
            ]),
        ) else {
            return;
        };
        // c_music plays under c_1 the whole time, and t_subs has captions in c_1's range: its
        // own, hand-made ones and ones of a clip no longer in the project.
        let ops = ops(&project, &path, &cmd(Some("c_1"), None, Some("t_subs"))).unwrap();
        let [Op::ReplaceCaptions { from, to, .. }] = ops.as_slice() else {
            panic!("{ops:?}");
        };
        assert_eq!((*from, *to), (Some(0.0), Some(10.0)));
    }

    #[test]
    fn captions_left_over_from_a_split_or_a_move_are_replaced() {
        // c_1 was transcribed whole (0 to 20 s) and then split at 10 s: c_3 is its right half,
        // and the caption at 12 s still names c_1. The b-roll c_2 (2 to 5 s) was moved there
        // after it was transcribed: its caption at 8 s is left over too.
        let Some((_dir, project, path)) = folder(
            "split",
            json!([
                {"id": "t_main", "kind": "audio", "clips": [
                    {"id": "c_1", "asset": "a_tone", "start": 0, "in": 0, "out": 10},
                    {"id": "c_3", "asset": "a_tone", "start": 10, "in": 10, "out": 20}
                ]},
                {"id": "t_broll", "kind": "video", "clips": [
                    {"id": "c_2", "asset": "a_tone", "start": 2, "in": 0, "out": 3}
                ]},
                {"id": "t_subs", "kind": "subtitle", "captions": [
                    {"id": "s_1", "start": 1.0, "end": 2.0, "text": "Left half", "clip": "c_1"},
                    {"id": "s_2", "start": 8.0, "end": 9.0, "text": "Moved away", "clip": "c_2"},
                    {"id": "s_3", "start": 12.0, "end": 13.0, "text": "Right half", "clip": "c_1"}
                ]}
            ]),
        ) else {
            return;
        };
        let right = ops(&project, &path, &cmd(Some("c_3"), None, None)).unwrap();
        assert!(
            matches!(&right[..], [Op::ReplaceCaptions { .. }]),
            "{right:?}"
        );
        // c_1 still plays at 1 s, under c_2: that caption is c_1's, so c_2 is refused...
        let error = ops(&project, &path, &cmd(Some("c_2"), None, None)).unwrap_err();
        assert!(error.to_string().contains("as c_1"), "{error}");
        // ...and c_2's left-over caption at 8 s does not make c_2 a clip to protect, so c_1,
        // which c_2 plays over, goes through once its own caption is the only other one.
        let mut value = serde_json::to_value(&project).unwrap();
        value["tracks"][2]["captions"]
            .as_array_mut()
            .unwrap()
            .retain(|c| c["id"] != "s_1");
        let later: Project = serde_json::from_value(value).unwrap();
        let left = ops(&later, &path, &cmd(Some("c_1"), None, None)).unwrap();
        assert!(
            matches!(&left[..], [Op::ReplaceCaptions { .. }]),
            "{left:?}"
        );
    }

    #[test]
    fn a_clip_wholly_under_earlier_captions_is_refused_before_recognizing() {
        // One caption of c_1, from 1.5 to 5.5 s, covers the whole b-roll c_2 (2 to 5 s), so no
        // caption starts in c_2's time and nothing would be written.
        let Some((_dir, project, path)) = interview(
            "covered",
            json!([{"id": "s_1", "start": 1.5, "end": 5.5, "text": "Interview", "clip": "c_1"}]),
        ) else {
            return;
        };
        let error = check(&cmd(Some("c_2"), None, Some("t_subs")), &project, &path)
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("plays at the same time as c_1"),
            "{error}"
        );
        // A caption typed by hand over the same time is not c_1's: nothing is written, and the
        // user hears it before a model is fetched.
        let mut value = serde_json::to_value(&project).unwrap();
        value["tracks"][3]["captions"][0]
            .as_object_mut()
            .unwrap()
            .remove("clip");
        let typed: Project = serde_json::from_value(value).unwrap();
        let error = check(&cmd(Some("c_2"), None, Some("t_subs")), &typed, &path)
            .err()
            .unwrap();
        assert!(
            error
                .to_string()
                .contains("nothing to transcribe in c_2: captions on t_subs already cover its time (0:02.000–0:05.000)"),
            "{error}"
        );
        // Of a whole track, a covered clip is skipped and the others are transcribed.
        let ops = ops(&typed, &path, &cmd(None, Some("t_broll"), Some("t_subs")));
        assert!(
            ops.unwrap_err().to_string().contains("no clips left"),
            "a track whose only clip is covered"
        );
    }

    #[test]
    fn a_covered_clip_is_skipped_when_a_whole_track_is_transcribed() {
        let Some((_dir, project, path)) = folder(
            "covered-all",
            json!([
                {"id": "t_1", "kind": "audio", "clips": [
                    {"id": "c_1", "asset": "a_tone", "start": 1, "in": 0, "out": 3},
                    {"id": "c_2", "asset": "a_tone", "start": 10, "in": 0, "out": 5}
                ]},
                {"id": "t_subs", "kind": "subtitle", "captions": [
                    {"id": "s_1", "start": 0.5, "end": 4.5, "text": "Typed by hand"}
                ]}
            ]),
        ) else {
            return;
        };
        let ops = ops(&project, &path, &cmd(None, Some("t_1"), None)).unwrap();
        let [Op::ReplaceCaptions { clip, .. }] = ops.as_slice() else {
            panic!("{ops:?}");
        };
        assert_eq!(clip.as_deref(), Some("c_2"));
    }

    #[test]
    fn a_left_over_caption_that_runs_into_the_clip_is_removed() {
        // c_old was transcribed at 0 to 6 s and then moved to 20 s; c_new now starts at 5 s,
        // and c_old's caption at 4.6 to 5.8 s ("çok güzel") would show over c_new's own.
        let Some((_dir, project, path)) = folder(
            "moved",
            json!([
                {"id": "t_1", "kind": "audio", "clips": [
                    {"id": "c_new", "asset": "a_tone", "start": 5, "in": 0, "out": 5},
                    {"id": "c_old", "asset": "a_tone", "start": 20, "in": 10, "out": 16}
                ]},
                {"id": "t_subs", "kind": "subtitle", "captions": [
                    {"id": "s_1", "start": 1.0, "end": 2.0, "text": "Typed by hand"},
                    {"id": "s_2", "start": 4.6, "end": 5.8, "text": "çok güzel", "clip": "c_old"}
                ]}
            ]),
        ) else {
            return;
        };
        let ops = ops(&project, &path, &cmd(Some("c_new"), None, None)).unwrap();
        let [
            Op::RemoveCaption { id, prune: false },
            Op::ReplaceCaptions { from, to, .. },
        ] = ops.as_slice()
        else {
            panic!("{ops:?}");
        };
        assert_eq!(id, "s_2");
        // The range starts at c_new's start, not past the left-over caption.
        assert_eq!((*from, *to), (Some(5.0), Some(10.0)));

        // Applied, the phrase is gone and c_new's captions start with it.
        std::fs::write(&path, serde_json::to_string(&project).unwrap()).unwrap();
        let opts = crate::edit::EditOpts {
            project: Some(path.clone()),
            base: None,
            json: false,
            dry_run: false,
        };
        let applied = crate::edit::transcribe_with(
            &path,
            &opts,
            &crate::transcribe_job::Progress::Terminal,
            |read| transcribe(read, &path, &cmd(Some("c_new"), None, None), HELLO),
        );
        assert!(applied.is_ok(), "the change applies");
        let read = tandemcut_core::read_file(&path).unwrap();
        let captions: Vec<(&str, f64)> = read.tracks[1]
            .captions()
            .iter()
            .map(|c| (c.text.as_str(), c.start))
            .collect();
        assert_eq!(captions, [("Typed by hand", 1.0), ("Hello there.", 6.0)]);
    }

    #[test]
    fn a_left_over_caption_replaced_by_an_earlier_clip_is_not_removed_again() {
        // The left-over caption starts in c_1's range, which replaces it, and runs into c_2's.
        let Some((_dir, project, path)) = folder(
            "moved-all",
            json!([
                {"id": "t_1", "kind": "audio", "clips": [
                    {"id": "c_1", "asset": "a_tone", "start": 0, "in": 0, "out": 5},
                    {"id": "c_2", "asset": "a_tone", "start": 5, "in": 5, "out": 10},
                    {"id": "c_old", "asset": "a_tone", "start": 20, "in": 0, "out": 5}
                ]},
                {"id": "t_subs", "kind": "subtitle", "captions": [
                    {"id": "s_1", "start": 4.5, "end": 5.5, "text": "Moved away", "clip": "c_old"}
                ]}
            ]),
        ) else {
            return;
        };
        let ops = ops(&project, &path, &cmd(None, Some("t_1"), None)).unwrap();
        assert!(
            !ops.iter().any(|op| matches!(op, Op::RemoveCaption { .. })),
            "{ops:?}"
        );
        let ranges: Vec<(Option<f64>, Option<f64>)> = ops
            .iter()
            .filter_map(|op| match op {
                Op::ReplaceCaptions { from, to, .. } => Some((*from, *to)),
                _ => None,
            })
            .collect();
        assert_eq!(ranges.len(), 3, "{ops:?}");
        assert_eq!(ranges[1], (Some(5.0), Some(10.0)));
    }

    #[test]
    fn a_hand_edit_made_before_transcribing_is_the_base_not_a_conflict() {
        let Some((_dir, project, path)) = folder(
            "hand-edit",
            json!([
                {"id": "t_1", "kind": "audio", "clips": [
                    {"id": "c_1", "asset": "a_tone", "start": 0, "in": 0, "out": 5}
                ]},
                {"id": "t_subs", "kind": "subtitle", "captions": [
                    {"id": "s_1", "start": 1.0, "end": 2.0, "text": "Helo"}
                ]}
            ]),
        ) else {
            return;
        };
        let opts = crate::edit::EditOpts {
            project: Some(path.clone()),
            base: None,
            json: false,
            dry_run: false,
        };
        let run = || {
            crate::edit::transcribe_with(
                &path,
                &opts,
                &crate::transcribe_job::Progress::Terminal,
                |read| transcribe(read, &path, &cmd(Some("c_1"), None, None), HELLO),
            )
            .is_ok()
        };
        let captions = || -> Vec<String> {
            let read = tandemcut_core::read_file(&path).unwrap();
            read.tracks[1]
                .captions()
                .iter()
                .map(|c| c.text.clone())
                .collect()
        };
        // Written by hand, with no log yet.
        std::fs::write(&path, serde_json::to_string(&project).unwrap()).unwrap();
        assert!(run(), "a project written by hand");
        assert_eq!(captions(), ["Hello there."]);
        // A typo put in by hand in the file, in the range transcribe writes.
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replace("Hello there.", "Helo there.")).unwrap();
        assert!(run(), "a caption fixed by hand");
        assert_eq!(captions(), ["Hello there."]);
    }

    #[test]
    fn words_in_a_transition_are_counted_as_left_out() {
        let Some((_dir, project, path)) = folder(
            "left-out",
            json!([
                {"id": "t_1", "kind": "audio", "clips": [
                    {"id": "c_1", "asset": "a_tone", "start": 0, "in": 0, "out": 5},
                    {"id": "c_2", "asset": "a_tone", "start": 4, "in": 0, "out": 6}
                ]}
            ]),
        ) else {
            return;
        };
        // c_2 starts at 4 s, while c_1 still plays until 5 s: c_1 keeps that second.
        let words = [("Early", 0.2), ("Hello", 1.0), ("there.", 1.3)];
        let plan = transcribe(&project, &path, &cmd(Some("c_2"), None, None), &words)
            .unwrap()
            .into_plan(&HashSet::new());
        let line = (plan.describe)(&[]);
        assert!(line.contains(": 2 words into captions"), "{line}");
        assert!(line.contains("; 1 word left out"), "{line}");
    }

    #[test]
    fn a_detected_language_is_shown_in_the_summary_line() {
        let Some((_dir, project, path)) = folder(
            "detected",
            json!([
                {"id": "t_1", "kind": "audio", "clips": [
                    {"id": "c_1", "asset": "a_tone", "start": 0, "in": 0, "out": 5}
                ]}
            ]),
        ) else {
            return;
        };
        let line = |detected: &[&str]| {
            let mut transcription =
                transcribe(&project, &path, &cmd(Some("c_1"), None, None), HELLO).unwrap();
            transcription.detected = detected.iter().map(|l| (*l).to_owned()).collect();
            (transcription.into_plan(&HashSet::new()).describe)(&[])
        };
        assert!(line(&["tr"]).ends_with(" (language detected: tr)"));
        assert!(line(&["tr", "en"]).ends_with(" (language detected: tr, en)"));
        assert!(!line(&[]).contains("language"));
    }

    #[test]
    fn a_model_that_failed_exits_as_tandemcut_models_does() {
        let mismatch = || models::Error::HashMismatch {
            file: "ggml-small-q5_1.bin",
            expected: "aa",
            found: "bb".into(),
        };
        let exit = |e: anyhow::Error| e.downcast::<super::ModelFailure>().map(|f| f.exit).ok();
        assert_eq!(exit(model_failure(mismatch(), false, "small")), Some(2));
        assert_eq!(exit(model_failure(mismatch(), true, "small")), Some(5));
        let download = models::Error::Download {
            url: "https://example.invalid".into(),
            message: "timed out".into(),
        };
        assert_eq!(exit(model_failure(download, true, "small")), Some(5));
        assert_eq!(
            exit(model_failure(models::Error::NoCacheFolder, true, "small")),
            None
        );
        let changed = model_failure(mismatch(), false, "small").to_string();
        assert!(
            changed.contains("models download small --force"),
            "{changed}"
        );
    }
}
