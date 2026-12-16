//! `tandemcut doctor`: what this machine can do, one line per check, and the same as JSON for a
//! bug report (#128). It reads and hashes, and downloads and writes nothing.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use clap::Args;
use serde_json::{Value, json};
use tandemcut_media::features;
use tandemcut_whisper::models::{self, Purpose};

#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Print every check as one JSON object: {"ok", "checks": [{"name", "status", "detail",
    /// "fix", "data"}]}. Paths under your home folder start with ~.
    #[arg(long)]
    pub json: bool,
}

/// How a check came out. Only `Fail` makes the command exit with 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Warn => "warn",
            Status::Fail => "fail",
        }
    }
}

/// One line of the report.
#[derive(Debug, Clone)]
pub struct Check {
    pub name: String,
    pub status: Status,
    /// What was found, in a sentence.
    pub detail: String,
    /// What to do about a warning or a failure.
    pub fix: Option<String>,
    /// The facts behind it, for `--json`.
    pub data: Value,
}

impl Check {
    fn new(name: impl Into<String>, status: Status, detail: impl Into<String>) -> Check {
        Check {
            name: name.into(),
            status,
            detail: detail.into(),
            fix: None,
            data: Value::Null,
        }
    }

    fn fix(mut self, fix: impl Into<String>) -> Check {
        self.fix = Some(fix.into());
        self
    }

    fn data(mut self, data: Value) -> Check {
        self.data = data;
        self
    }
}

/// Where the checks look: the cache folder and the cap on preview copies. Tests set them.
pub struct Setup {
    /// `<user cache>/tandemcut`, or `TANDEMCUT_CACHE_DIR`; `None` without a home folder.
    pub cache: Option<PathBuf>,
    /// The size preview copies are pruned to ([`tandemcut_media::MOST_BYTES`]).
    pub most_preview_bytes: u64,
}

/// Below this much free space on the cache's disk, renders and preview copies may run out.
const LOW_DISK_BYTES: u64 = 5 << 30;

pub fn doctor(args: DoctorArgs) -> ExitCode {
    let setup = Setup {
        cache: models::models_dir().and_then(|dir| dir.parent().map(Path::to_path_buf)),
        most_preview_bytes: tandemcut_media::MOST_BYTES,
    };
    let checks = checks(&setup);
    let failed = checks.iter().any(|c| c.status == Status::Fail);
    if args.json {
        let list: Vec<Value> = checks
            .iter()
            .map(|c| {
                json!({
                    "name": c.name,
                    "status": c.status.as_str(),
                    "detail": c.detail,
                    "fix": c.fix,
                    "data": c.data,
                })
            })
            .collect();
        let report = json!({"ok": !failed, "checks": list});
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        for c in &checks {
            println!("{:<4}  {}: {}", c.status.as_str(), c.name, c.detail);
            if let Some(fix) = &c.fix {
                println!("      {fix}");
            }
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Every check, in the order they print.
pub fn checks(setup: &Setup) -> Vec<Check> {
    let mut checks = vec![system()];
    checks.extend(ffmpeg());
    checks.push(libass());
    checks.push(whisper());
    let models_dir = setup.cache.as_ref().map(|c| c.join("models"));
    checks.extend(speech_models(models_dir.as_deref()));
    checks.extend(cache(setup));
    checks
}

fn system() -> Check {
    let os = match std::env::consts::OS {
        "macos" => {
            let version = command_output("sw_vers", &["-productVersion"]);
            format!(
                "macOS {}",
                version.as_deref().unwrap_or("(version unknown)")
            )
        }
        other => other.to_owned(),
    };
    let cpu = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "Apple silicon".to_owned(),
        ("macos", "x86_64") => "Intel".to_owned(),
        (_, arch) => arch.to_owned(),
    };
    Check::new("system", Status::Ok, format!("{os}, {cpu}")).data(json!({
        "os": std::env::consts::OS,
        "os_version": os,
        "arch": std::env::consts::ARCH,
        "tandemcut": env!("CARGO_PKG_VERSION"),
    }))
}

fn ffmpeg() -> Vec<Check> {
    if let Err(e) = tandemcut_media::init() {
        return vec![
            Check::new("ffmpeg", Status::Fail, format!("FFmpeg did not start: {e}"))
                .fix("Reinstall FFmpeg (development: brew install ffmpeg)."),
        ];
    }
    let (major, minor, micro) = features::avformat_version();
    let versions = format!(
        "libavutil {}, libavformat {major}.{minor}.{micro}",
        tandemcut_media::avutil_version()
    );
    let mut checks = vec![Check::new("ffmpeg", Status::Ok, versions).data(json!({
        "libavutil": tandemcut_media::avutil_version(),
        "libavformat": format!("{major}.{minor}.{micro}"),
    }))];

    let license = tandemcut_media::license();
    let libraries: Value = license
        .libraries
        .iter()
        .map(|(library, license)| (library.to_string(), json!(license)))
        .collect::<serde_json::Map<_, _>>()
        .into();
    // The configure line names the build's `--prefix`, which for an FFmpeg built or installed
    // under the home folder holds the user name.
    let configuration = hide_homes(license.configuration, &homes());
    let data = json!({"libraries": libraries, "configuration": configuration});
    checks.push(if license.is_lgpl() {
        Check::new("ffmpeg license", Status::Ok, "LGPL, the kind a release ships").data(data)
    } else {
        Check::new(
            "ffmpeg license",
            Status::Warn,
            "GPL: fine for development, never shipped",
        )
        .fix("Releases bundle an LGPL FFmpeg (scripts/build-ffmpeg-lgpl.sh); nothing to do on a development machine.")
        .data(data)
    });

    checks.push(missing(
        "decoders",
        features::DECODERS,
        features::has_decoder,
        Status::Warn,
        "files in these formats cannot be read",
    ));
    checks.push(missing(
        "encoders",
        features::ENCODERS,
        features::has_encoder,
        Status::Fail,
        "TandemCut writes with them, H.264 and HEVC only through macOS's VideoToolbox",
    ));
    checks.push(missing(
        "muxers",
        features::MUXERS,
        features::has_muxer,
        Status::Fail,
        "render writes mp4 and preview copies mov",
    ));

    let (since_major, since_minor) = features::HEIC_GRIDS_SINCE;
    checks.push(if features::reads_heic_grids() {
        Check::new("heic grids", Status::Ok, "iPhone HEIC photos read whole")
    } else {
        Check::new(
            "heic grids",
            Status::Warn,
            format!(
                "libavformat {major}.{minor} reads one tile of an iPhone HEIC photo, not the whole picture"
            ),
        )
        .fix(format!(
            "FFmpeg 7.1 or later (libavformat {since_major}.{since_minor}) reads them whole (#107); until then, convert HEIC photos to JPEG."
        ))
    });
    checks
}

/// One check for a list of FFmpeg parts: `ok` when all are there, `bad` naming the missing.
fn missing(
    name: &'static str,
    wanted: &[&str],
    has: fn(&str) -> bool,
    bad: Status,
    why: &str,
) -> Check {
    let absent: Vec<&str> = wanted.iter().copied().filter(|n| !has(n)).collect();
    let data = json!({"wanted": wanted, "missing": absent});
    if absent.is_empty() {
        let all = match wanted.len() {
            2 => "both there".to_owned(),
            n => format!("all {n} there"),
        };
        return Check::new(name, Status::Ok, all).data(data);
    }
    let only_apple = absent.iter().all(|n| n.ends_with("_videotoolbox"));
    let fix = if only_apple && !cfg!(target_os = "macos") {
        "Render runs on macOS only: VideoToolbox is Apple's."
    } else {
        "Use the FFmpeg a release bundles, or one built with these (development: brew install ffmpeg)."
    };
    Check::new(name, bad, format!("missing {}: {why}", absent.join(", ")))
        .fix(fix)
        .data(data)
}

fn libass() -> Check {
    let raw = tandemcut_ass::version();
    Check::new("libass", Status::Ok, libass_version(raw)).data(json!({"version": raw}))
}

/// libass numbers its versions `0xMmmpp` and a build number, read as decimal digits:
/// `0x01703000` is 0.17.3.
fn libass_version(raw: u32) -> String {
    let hex = format!("{raw:08x}");
    let part = |range: std::ops::Range<usize>| {
        hex.get(range).and_then(|digits| digits.parse::<u32>().ok())
    };
    match (part(0..1), part(1..3), part(3..5)) {
        (Some(major), Some(minor), Some(patch)) => format!("{major}.{minor}.{patch}"),
        _ => format!("0x{hex}"),
    }
}

fn whisper() -> Check {
    let version = tandemcut_whisper::version();
    Check::new("whisper.cpp", Status::Ok, version).data(json!({"version": version}))
}

/// One check per model. A model transcribe needs by default that is missing is a warning (it
/// is downloaded on first use); a downloaded file whose hash changed is a failure.
fn speech_models(dir: Option<&Path>) -> Vec<Check> {
    let Some(dir) = dir else {
        return vec![
            Check::new(
                "models",
                Status::Warn,
                "no cache folder: there is no home folder",
            )
            .fix("Set TANDEMCUT_CACHE_DIR to a folder for models and caches."),
        ];
    };
    if let Err(e) = std::fs::read_dir(dir)
        && e.kind() == std::io::ErrorKind::PermissionDenied
    {
        return vec![
            Check::new(
                "models",
                Status::Warn,
                format!("cannot read {}: {e}", home_relative(dir)),
            )
            .fix("Check the folder's permissions: transcribe cannot read or download models into it."),
        ];
    }
    models::MODELS
        .iter()
        .map(|model| {
            let needed = model.name == models::DEFAULT || model.purpose == Purpose::Vad;
            let data = json!({"name": model.name, "file": model.file, "needed": needed});
            let name = format!("model {}", model.name);
            let check = |status, detail: &str| Check::new(name.clone(), status, detail);
            match models::path_in(dir, model) {
                None if needed => check(
                    Status::Warn,
                    "not downloaded; transcribe downloads it on first use",
                )
                .fix(format!("tandemcut models download {}", model.name)),
                None => check(Status::Ok, "not downloaded (not needed by default)"),
                Some(path) => match models::verify(&path, model) {
                    Ok(true) => check(Status::Ok, "downloaded, hash checked"),
                    Ok(false) => check(
                        Status::Fail,
                        "downloaded, but the file changed since: its SHA-256 does not match",
                    )
                    .fix(format!("tandemcut models download {} --force", model.name)),
                    Err(e) => check(Status::Fail, &format!("cannot read the file: {e}"))
                        .fix(format!("tandemcut models download {} --force", model.name)),
                },
            }
            .data(data)
        })
        .collect()
}

/// The cache folder's size, the preview copies against their cap, and the free disk space.
fn cache(setup: &Setup) -> Vec<Check> {
    let Some(root) = &setup.cache else {
        return Vec::new();
    };
    let shown = home_relative(root);
    if root.exists() && !root.is_dir() {
        return vec![
            Check::new("cache", Status::Fail, format!("{shown} is a file, not a folder"))
                .fix(format!(
                    "Remove {shown}, or set TANDEMCUT_CACHE_DIR to a folder: probing, preview copies and model downloads all need it."
                ))
                .data(json!({"path": shown})),
        ];
    }
    if !root.exists() {
        // The disk it will be made on: the nearest folder that exists.
        let disk = root.ancestors().find(|p| p.is_dir()).unwrap_or(root);
        return vec![
            Check::new("cache", Status::Ok, format!("{shown}: not made yet"))
                .data(json!({"path": shown, "bytes": 0})),
            disk_space(disk),
        ];
    }
    if let Err(e) = std::fs::read_dir(root) {
        return vec![
            Check::new("cache", Status::Warn, format!("cannot read {shown}: {e}"))
                .fix("Check the folder's permissions: probing, preview copies and models are kept in it.")
                .data(json!({"path": shown})),
            disk_space(root),
        ];
    }
    let total = folder_bytes(root);
    let mut checks = vec![
        Check::new("cache", Status::Ok, format!("{shown}: {}", size(total)))
            .data(json!({"path": shown, "bytes": total})),
    ];

    let previews = folder_bytes(&root.join("preview"));
    let data = json!({"bytes": previews, "most_bytes": setup.most_preview_bytes});
    checks.push(if previews <= setup.most_preview_bytes {
        Check::new(
            "preview copies",
            Status::Ok,
            format!("{} of {}", size(previews), size(setup.most_preview_bytes)),
        )
        .data(data)
    } else {
        Check::new(
            "preview copies",
            Status::Warn,
            format!(
                "{}, over the {} they are pruned to",
                size(previews),
                size(setup.most_preview_bytes)
            ),
        )
        .fix(format!(
            "The next copy prunes them, keeping any read in the last hour; deleting {}/preview is always safe.",
            shown
        ))
        .data(data)
    });

    checks.push(disk_space(root));
    checks
}

/// The free space on the disk that holds `path`.
fn disk_space(path: &Path) -> Check {
    match free_bytes(path) {
        Some(free) if free >= LOW_DISK_BYTES => {
            Check::new("disk space", Status::Ok, format!("{} free", size(free)))
                .data(json!({"free_bytes": free}))
        }
        Some(free) => Check::new(
            "disk space",
            Status::Warn,
            format!("{} free on the cache's disk", size(free)),
        )
        .fix("Free some space: renders and preview copies need room.")
        .data(json!({"free_bytes": free})),
        None => Check::new("disk space", Status::Warn, "could not read the free space")
            .fix("Check it in Finder or with `df -h`."),
    }
}

/// The bytes of every file under `dir`, links not followed; 0 when it is missing.
fn folder_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => folder_bytes(&entry.path()),
            Ok(kind) if kind.is_file() => entry.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

/// The free bytes on the disk that holds `path`, read with `df`, which macOS and Linux both have.
fn free_bytes(path: &Path) -> Option<u64> {
    let mut df = Command::new("df");
    df.arg("-Pk").arg(path);
    let text = run_briefly(df)?;
    let line = text.lines().nth(1)?;
    let kilobytes: u64 = line.split_whitespace().nth(3)?.parse().ok()?;
    Some(kilobytes * 1024)
}

fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command.args(args);
    let text = run_briefly(command)?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// How long `df` and `sw_vers` may take: a hung network disk must not block `doctor`.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

/// What `command` prints (a few lines: it is read once the command ends), when it ends well
/// within [`COMMAND_TIMEOUT`]; killed past it.
fn run_briefly(mut command: Command) -> Option<String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if started.elapsed() > COMMAND_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    let mut text = String::new();
    std::io::Read::read_to_string(child.stdout.as_mut()?, &mut text).ok()?;
    Some(text)
}

/// The home folder, as `$HOME` gives it and as the user record does (which the cache path comes
/// from when `$HOME` is unset or empty), each also with links resolved; longest first.
fn homes() -> Vec<PathBuf> {
    let from_env = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| !home.as_os_str().is_empty());
    let from_user = directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf());
    let mut homes: Vec<PathBuf> = Vec::new();
    for home in from_env.into_iter().chain(from_user) {
        let real = home.canonicalize().ok();
        for home in std::iter::once(home).chain(real) {
            // `/` is no one's home: stripping it would hide nothing worth hiding.
            if home.parent().is_some() && !homes.contains(&home) {
                homes.push(home);
            }
        }
    }
    homes.sort_by_key(|home| std::cmp::Reverse(home.as_os_str().len()));
    homes
}

/// `path` with the home folder written as `~`, so a pasted report carries no user name.
fn home_relative(path: &Path) -> String {
    home_relative_in(path, &homes())
}

fn home_relative_in(path: &Path, homes: &[PathBuf]) -> String {
    let real = path.canonicalize().ok();
    for candidate in std::iter::once(path).chain(real.as_deref()) {
        for home in homes {
            if let Ok(rest) = candidate.strip_prefix(home) {
                return if rest.as_os_str().is_empty() {
                    "~".to_owned()
                } else {
                    Path::new("~").join(rest).display().to_string()
                };
            }
        }
    }
    path.display().to_string()
}

/// `text` with every home folder in it written as `~`, where it stands as a whole path part
/// (`/Users/ann/x`, not `/Users/anna`).
fn hide_homes(text: &str, homes: &[PathBuf]) -> String {
    let mut text = text.to_owned();
    for home in homes {
        let Some(home) = home.to_str() else { continue };
        let mut hidden = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(at) = rest.find(home) {
            let after = &rest[at + home.len()..];
            let whole = after
                .chars()
                .next()
                .is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.')));
            hidden.push_str(&rest[..at]);
            hidden.push_str(if whole { "~" } else { home });
            rest = after;
        }
        hidden.push_str(rest);
        text = hidden;
    }
    text
}

/// A size in the largest unit that keeps it at least 1: `512 B`, `3.2 MB`, `10.0 GB`.
fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tandemcut-doctor-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn named<'a>(checks: &'a [Check], name: &str) -> &'a Check {
        checks.iter().find(|c| c.name == name).unwrap()
    }

    #[test]
    fn preview_copies_over_the_cap_are_a_warning() {
        let root = scratch("cap");
        std::fs::create_dir_all(root.join("preview")).unwrap();
        std::fs::write(root.join("preview/copy.mov"), vec![0u8; 100]).unwrap();
        let under = cache(&Setup {
            cache: Some(root.clone()),
            most_preview_bytes: 100,
        });
        assert_eq!(named(&under, "preview copies").status, Status::Ok);
        assert_eq!(named(&under, "cache").data["bytes"], 100);
        let over = cache(&Setup {
            cache: Some(root.clone()),
            most_preview_bytes: 99,
        });
        let check = named(&over, "preview copies");
        assert_eq!(check.status, Status::Warn, "{}", check.detail);
        assert!(
            check.detail.contains("100 B, over the 99 B"),
            "{}",
            check.detail
        );
        assert!(
            check
                .fix
                .as_deref()
                .unwrap()
                .contains("preview is always safe")
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_cache_not_made_yet_is_fine() {
        let root = scratch("none").join("cache");
        let checks = cache(&Setup {
            cache: Some(root),
            most_preview_bytes: 1,
        });
        assert_eq!(checks.len(), 2, "the cache and the disk it will be made on");
        assert_eq!(checks[0].status, Status::Ok);
        assert!(checks[0].detail.ends_with("not made yet"));
        assert_eq!(checks[1].name, "disk space");
    }

    #[test]
    fn a_cache_that_is_a_file_fails() {
        let root = scratch("file").join("cache");
        std::fs::write(&root, b"").unwrap();
        let checks = cache(&Setup {
            cache: Some(root.clone()),
            most_preview_bytes: 1,
        });
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, Status::Fail, "{}", checks[0].detail);
        assert!(checks[0].detail.ends_with("is a file, not a folder"));
        assert!(
            checks[0]
                .fix
                .as_deref()
                .unwrap()
                .contains("TANDEMCUT_CACHE_DIR")
        );
        let _ = std::fs::remove_file(root);
    }

    #[test]
    fn home_folders_are_written_as_a_tilde() {
        let homes = [PathBuf::from("/Users/ann.b"), PathBuf::from("/Users/ann")];
        assert_eq!(
            home_relative_in(Path::new("/Users/ann/Library/Caches/tandemcut"), &homes),
            "~/Library/Caches/tandemcut"
        );
        assert_eq!(home_relative_in(Path::new("/Users/ann"), &homes), "~");
        assert_eq!(
            home_relative_in(Path::new("/Users/anna/x"), &homes),
            "/Users/anna/x"
        );
        assert_eq!(
            hide_homes(
                "--prefix=/Users/ann/vendor/ffmpeg/7.1 --extra-cflags=-I/Users/ann.b/inc --cc=/Users/anna/cc",
                &homes
            ),
            "--prefix=~/vendor/ffmpeg/7.1 --extra-cflags=-I~/inc --cc=/Users/anna/cc"
        );
    }

    /// A home reached through a link (or given by `$HOME` as one) still reads as `~`.
    #[cfg(unix)]
    #[test]
    fn a_linked_home_is_written_as_a_tilde() {
        let root = scratch("link");
        std::fs::create_dir_all(root.join("real/cache")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("home")).unwrap();
        let homes = [root.join("real").canonicalize().unwrap()];
        assert_eq!(
            home_relative_in(&root.join("home/cache"), &homes),
            "~/cache"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn libass_versions_read_as_decimal_digits() {
        assert_eq!(libass_version(0x0170_3000), "0.17.3");
        assert_eq!(libass_version(0x0160_0010), "0.16.0");
    }

    #[test]
    fn sizes_use_the_largest_whole_unit() {
        assert_eq!(size(512), "512 B");
        assert_eq!(size(1536), "1.5 KB");
        assert_eq!(size(10 << 30), "10.0 GB");
    }
}
