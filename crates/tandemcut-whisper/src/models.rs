//! The models transcribe needs, downloaded on first use into the user cache folder (#15, D5).
//!
//! A model reaches its final file name only after its SHA-256 matched the pinned table, so a
//! file under that name is a checked one; a broken or half-finished download never is.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

/// What a model is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// Speech to text.
    Speech,
    /// Finding the parts with speech (voice activity detection).
    Vad,
}

/// One downloadable model file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Model {
    /// The name the CLI takes: `small`, `silero-v5.1.2`.
    pub name: &'static str,
    pub purpose: Purpose,
    /// The Hugging Face repository it comes from.
    pub repo: &'static str,
    pub file: &'static str,
    /// SHA-256 of the file, lower-case hex.
    pub sha256: &'static str,
    /// Exact size in bytes, as Hugging Face serves it; for listing and progress only (the hash
    /// is what is checked).
    pub bytes: u64,
}

impl Model {
    /// Where the file is downloaded from.
    pub fn url(&self) -> String {
        format!(
            "https://huggingface.co/{}/resolve/main/{}",
            self.repo, self.file
        )
    }
}

/// The model transcribe uses unless told otherwise (#11's spike).
pub const DEFAULT: &str = "small";

/// The pinned models. Hashes are the ones the #11 spike checked against the repositories' file
/// lists (`spikes/whisper/README.md`); a new entry needs a hash read from its repository.
pub const MODELS: &[Model] = &[
    Model {
        name: "base",
        purpose: Purpose::Speech,
        repo: "ggerganov/whisper.cpp",
        file: "ggml-base-q5_1.bin",
        sha256: "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898",
        bytes: 59_707_625,
    },
    Model {
        name: "small",
        purpose: Purpose::Speech,
        repo: "ggerganov/whisper.cpp",
        file: "ggml-small-q5_1.bin",
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
        bytes: 190_085_487,
    },
    Model {
        name: "medium",
        purpose: Purpose::Speech,
        repo: "ggerganov/whisper.cpp",
        file: "ggml-medium-q5_0.bin",
        sha256: "19fea4b380c3a618ec4723c3eef2eb785ffba0d0538cf43f8f235e7b3b34220f",
        bytes: 539_212_467,
    },
    Model {
        name: "silero-v5.1.2",
        purpose: Purpose::Vad,
        repo: "ggml-org/whisper-vad",
        file: "ggml-silero-v5.1.2.bin",
        sha256: "29940d98d42b91fbd05ce489f3ecf7c72f0a42f027e4875919a28fb4c04ea2cf",
        bytes: 885_098,
    },
];

/// Something went wrong finding, downloading or checking a model.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no model called {name:?}; the models are {}", MODELS.iter().map(|m| m.name).collect::<Vec<_>>().join(", "))]
    Unknown { name: String },
    #[error("there is no cache folder: no home folder was found (set TANDEMCUT_CACHE_DIR)")]
    NoCacheFolder,
    #[error("{file} did not match its pinned SHA-256 (expected {expected}, got {found})")]
    HashMismatch {
        file: &'static str,
        expected: &'static str,
        found: String,
    },
    #[error("downloading {url} failed: {message}")]
    Download { url: String, message: String },
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The model called `name`.
pub fn find(name: &str) -> Result<&'static Model, Error> {
    MODELS
        .iter()
        .find(|m| m.name == name)
        .ok_or_else(|| Error::Unknown { name: name.into() })
}

/// The folder models go in: `<user cache>/tandemcut/models`, or `$TANDEMCUT_CACHE_DIR/models`,
/// the same root the probe cache uses. `None` when there is no home folder.
pub fn models_dir() -> Option<PathBuf> {
    let base = match std::env::var_os("TANDEMCUT_CACHE_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => directories::BaseDirs::new()?.cache_dir().join("tandemcut"),
    };
    Some(base.join("models"))
}

/// Where `model` lives in `dir`, and whether it is there. Only checked files get that name.
pub fn path_in(dir: &Path, model: &Model) -> Option<PathBuf> {
    let path = dir.join(model.file);
    path.is_file().then_some(path)
}

/// Whether the file at `path` has `model`'s pinned hash. Reads the whole file.
pub fn verify(path: &Path, model: &Model) -> io::Result<bool> {
    Ok(hash_file(path)? == model.sha256)
}

fn hash_file(path: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut std::fs::File::open(path)?, &mut HashWriter(&mut hash))?;
    Ok(hex(hash))
}

/// A model file known to be `model`'s: it came out of [`ensure`] or [`download`], which only
/// name checked files, or [`CheckedModel::verify`] hashed it. The engine loads only these,
/// because whisper.cpp aborts the whole process on some broken or mismatched files instead of
/// returning an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedModel {
    model: Model,
    path: PathBuf,
}

impl CheckedModel {
    /// Hashes the file at `path` and returns it as `model` only if it matches (reads the whole
    /// file). For a file outside the cache folder; the cache's files come from [`ensure`].
    pub fn verify(model: &Model, path: &Path) -> Result<CheckedModel, Error> {
        let found = hash_file(path)?;
        if found != model.sha256 {
            return Err(Error::HashMismatch {
                file: model.file,
                expected: model.sha256,
                found,
            });
        }
        Ok(CheckedModel {
            model: *model,
            path: path.to_owned(),
        })
    }

    pub fn model(&self) -> &Model {
        &self.model
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Fetches a URL's bytes. The real one runs `curl`; tests use a fake.
pub trait Source {
    /// Writes the body of `url` to `out`, failing on an HTTP error.
    fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<(), Error>;
}

/// Downloads with the `curl` command, which ships with macOS, so no HTTP library is linked.
/// HTTPS only, redirects followed (Hugging Face sends files from its CDN).
pub struct Curl {
    program: PathBuf,
}

impl Default for Curl {
    /// The `curl` found on `PATH`.
    fn default() -> Curl {
        Curl::at("curl")
    }
}

impl Curl {
    /// Runs the `curl` at `program` (tests pass a fake one).
    pub fn at(program: impl Into<PathBuf>) -> Curl {
        Curl {
            program: program.into(),
        }
    }
}

/// The arguments `Curl` runs `curl` with: fail on HTTP errors, HTTPS only (redirects too), and
/// give up on a connection that takes 20 s to open or moves under 1 KB/s for a minute, so a
/// stalled download ends instead of hanging.
pub fn curl_args(url: &str) -> Vec<String> {
    [
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--retry",
        "2",
        "--connect-timeout",
        "20",
        "--speed-limit",
        "1024",
        "--speed-time",
        "60",
        url,
    ]
    .map(String::from)
    .to_vec()
}

impl Source for Curl {
    fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<(), Error> {
        let failed = |message: String| Error::Download {
            url: url.into(),
            message,
        };
        let mut child = Command::new(&self.program)
            .args(curl_args(url))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| failed(format!("cannot run curl: {e}")))?;
        let mut stdout = child.stdout.take().expect("piped");
        let copied = io::copy(&mut stdout, out);
        // If writing failed (a full disk), curl is still writing to the pipe: close it and stop
        // curl, or both sides wait for each other forever.
        drop(stdout);
        if copied.is_err() {
            let _ = child.kill();
        }
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        let status = child.wait()?;
        copied?;
        if !status.success() {
            return Err(failed(stderr.trim().to_owned()));
        }
        Ok(())
    }
}

/// Makes sure `model` is in `dir` and returns it. A file already there is hashed again (a file
/// damaged after its download would make whisper.cpp abort the process) and refused with
/// `HashMismatch` if it changed; `download` replaces it. Otherwise the model is fetched into a
/// temporary file beside it, hashed on the way, and renamed only when the hash matches.
/// `progress` gets the bytes written so far, rising.
pub fn ensure(
    dir: &Path,
    model: &Model,
    source: &dyn Source,
    progress: &mut dyn FnMut(u64),
) -> Result<CheckedModel, Error> {
    if let Some(path) = path_in(dir, model) {
        return CheckedModel::verify(model, &path);
    }
    download(dir, model, source, progress)
}

/// Fetches `model` into `dir` even if a file is there, replacing it once the new one checks out.
pub fn download(
    dir: &Path,
    model: &Model,
    source: &dyn Source,
    progress: &mut dyn FnMut(u64),
) -> Result<CheckedModel, Error> {
    std::fs::create_dir_all(dir)?;
    remove_stale_parts(dir, model, &process_alive)?;
    let target = dir.join(model.file);
    let part = dir.join(format!("{}.part-{}", model.file, std::process::id()));
    let result = (|| {
        let mut file = std::fs::File::create(&part)?;
        let mut hash = Sha256::new();
        let mut writer = Counting {
            file: &mut file,
            hash: &mut hash,
            written: 0,
            progress,
        };
        source.fetch(&model.url(), &mut writer)?;
        file.sync_all()?;
        let found = hex(hash);
        if found != model.sha256 {
            return Err(Error::HashMismatch {
                file: model.file,
                expected: model.sha256,
                found,
            });
        }
        std::fs::rename(&part, &target)?;
        Ok(CheckedModel {
            model: *model,
            path: target.clone(),
        })
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// Removes `model`'s part files (`<file>.part-<pid>`) left by downloads that were killed, which
/// can be hundreds of megabytes. A part file whose process is still `alive` is another download
/// running now, so it is kept.
pub fn remove_stale_parts(
    dir: &Path,
    model: &Model,
    alive: &dyn Fn(u32) -> bool,
) -> io::Result<()> {
    let prefix = format!("{}.part-", model.file);
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|n| n.strip_prefix(&prefix))
            .and_then(|pid| pid.parse::<u32>().ok())
        else {
            continue;
        };
        if pid != std::process::id() && !alive(pid) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(())
}

/// Whether a process with this id is running, asked with `kill -0` so no system library is
/// linked. When that can't be asked, the process counts as running and its file is kept.
fn process_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_or(true, |status| status.success())
}

/// Writes to the file and the hash at once, and reports how far it got.
struct Counting<'a> {
    file: &'a mut std::fs::File,
    hash: &'a mut Sha256,
    written: u64,
    progress: &'a mut dyn FnMut(u64),
}

impl Write for Counting<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.file.write(buf)?;
        self.hash.update(&buf[..n]);
        self.written += n as u64;
        (self.progress)(self.written);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

struct HashWriter<'a>(&'a mut Sha256);

impl Write for HashWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn hex(hash: Sha256) -> String {
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}
