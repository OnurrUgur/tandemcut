//! Reading and writing project files.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::canonical::{normalize_numbers, to_canonical_string};
use crate::model::{FORMAT_VERSION, Project};
use crate::validate::Issue;

/// Why a project file could not be read.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("cannot read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// The text is not JSON, or a field has the wrong shape.
    #[error("{0}")]
    Invalid(Issue),
    #[error(
        "This project was made by a newer TandemCut (format {0}). This version reads format \
         {FORMAT_VERSION}. Update TandemCut to open it."
    )]
    NewerFormat(String),
}

impl LoadError {
    /// The problem as a validation issue, so callers can report every error the same way.
    pub fn to_issue(&self) -> Issue {
        match self {
            LoadError::Invalid(issue) => issue.clone(),
            LoadError::NewerFormat(_) => {
                Issue::new("$.tandemcut", "NEWER_FORMAT", self.to_string())
            }
            LoadError::Io { .. } => Issue::new("$", "IO", self.to_string()),
        }
    }
}

/// Parses a project from JSON text: checks the format version, migrates older formats, then reads
/// the typed project. Errors carry the JSON path of the field that failed.
///
/// A whole number written as a float (`"rev": 17.0`, `"width": 1080.0`) is read as the whole
/// number, because agents often write `.0`; the canonical writer then drops the `.0`.
pub fn parse(text: &str) -> Result<Project, LoadError> {
    let mut value: Value = serde_json::from_str(text).map_err(|e| {
        LoadError::Invalid(Issue::new("$", "NOT_JSON", format!("not valid JSON: {e}")))
    })?;
    normalize_numbers(&mut value);
    let value = migrate(check_version(value)?);
    serde_path_to_error::deserialize(value).map_err(|e| {
        let path = json_path(&e.path().to_string());
        let message = e.into_inner().to_string();
        LoadError::Invalid(Issue::new(path, "BAD_SHAPE", message))
    })
}

/// Reads and parses a project file.
pub fn read_file(path: &Path) -> Result<Project, LoadError> {
    let text = crate::files::read_plain(path, crate::files::PROJECT_MAX).map_err(|source| {
        LoadError::Io {
            path: path.to_owned(),
            source,
        }
    })?;
    parse(&text)
}

/// Writes a project file atomically: a temporary file in the same folder, flushed to disk, then
/// renamed over the target, so a reader never sees half a file.
pub fn write_file(path: &Path, project: &Project) -> std::io::Result<()> {
    write_atomic(path, to_canonical_string(project).as_bytes())
}

/// Writes a new project file and fails with [`std::io::ErrorKind::AlreadyExists`] if `path`
/// exists, even when another process creates it at the same moment. The file appears whole.
pub fn write_new_file(path: &Path, project: &Project) -> std::io::Result<()> {
    let bytes = to_canonical_string(project);
    let (dir, tmp) = temp_path(path)?;
    let result = (|| {
        write_synced(&tmp, bytes.as_bytes())?;
        // A hard link never replaces an existing file, unlike a rename, so there is no window
        // between "does it exist?" and "write it" in which another file could be overwritten.
        match fs::hard_link(&tmp, path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(e),
            // Some file systems have no hard links; create the file exclusively instead.
            Err(_) => {
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)?;
                file.write_all(bytes.as_bytes())?;
                file.sync_all()?;
            }
        }
        sync_dir(dir);
        Ok(())
    })();
    let _ = fs::remove_file(&tmp);
    result
}

/// Writes bytes to `path` through a temporary file and a rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let (dir, tmp) = temp_path(path)?;
    let result = (|| {
        write_synced(&tmp, bytes)?;
        fs::rename(&tmp, path)?;
        sync_dir(dir);
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// The folder of `path` and a temporary file name next to it.
fn temp_path(path: &Path) -> std::io::Result<(&Path, PathBuf)> {
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let name = path.file_name().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no file name")
    })?;
    let tmp = dir.join(format!(
        ".{}.tmp-{}",
        name.to_string_lossy(),
        std::process::id()
    ));
    Ok((dir, tmp))
}

fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Makes a rename or link durable where the platform allows syncing a folder.
fn sync_dir(dir: &Path) {
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Accepts format `0.x`. A newer version, written `"1.0"` or just `"1"`, is refused with a message
/// that says to update TandemCut.
fn check_version(value: Value) -> Result<Value, LoadError> {
    let version = match value.get("tandemcut") {
        Some(Value::String(v)) => v.clone(),
        Some(_) => {
            return Err(LoadError::Invalid(Issue::new(
                "$.tandemcut",
                "BAD_VERSION",
                "the format version must be a string such as \"0.1\"",
            )));
        }
        None if value.is_object() => {
            return Err(LoadError::Invalid(Issue::new(
                "$",
                "BAD_VERSION",
                "missing field \"tandemcut\" (the format version). Is this a TandemCut project?",
            )));
        }
        None => {
            return Err(LoadError::Invalid(Issue::new(
                "$",
                "BAD_SHAPE",
                "a project must be a JSON object",
            )));
        }
    };
    let parts: Vec<&str> = version.split('.').collect();
    let number = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let major = parts
        .first()
        .filter(|m| number(m))
        .and_then(|m| m.parse::<u64>().ok())
        // `"0.1"`, or a newer major alone such as `"1"` (`"0"` alone is not a version).
        .filter(|&m| match parts.len() {
            2 => number(parts[1]),
            1 => m > 0,
            _ => false,
        })
        .ok_or_else(|| {
            LoadError::Invalid(Issue::new(
                "$.tandemcut",
                "BAD_VERSION",
                format!("{version:?} is not a format version such as \"0.1\""),
            ))
        })?;
    if major > 0 {
        return Err(LoadError::NewerFormat(version));
    }
    Ok(value)
}

/// Upgrades an older format to the current one. Format 0.1 is the first, so there is nothing to
/// do yet; `tandemcut migrate` will build on this.
fn migrate(value: Value) -> Value {
    value
}

/// `tracks[0].clips[1].out` → `$.tracks[0].clips[1].out`; `.` → `$`.
fn json_path(serde_path: &str) -> String {
    if serde_path == "." || serde_path.is_empty() {
        "$".to_owned()
    } else {
        format!("$.{serde_path}")
    }
}

/// The single `*.tandem.json` in `dir`, the project every tool uses when none is named. The error
/// says what to do when there is none or there are several.
pub fn find_project(dir: &Path) -> Result<PathBuf, String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("cannot list {}: {e}", dir.display()))?;
    let mut found: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .map(|p| p.strip_prefix("./").map(Path::to_path_buf).unwrap_or(p))
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".tandem.json"))
        })
        .collect();
    found.sort();
    match found.len() {
        0 => Err(
            "no *.tandem.json file in this folder. Give the file, or create one with `tandemcut new <name>`"
                .to_owned(),
        ),
        1 => Ok(found.remove(0)),
        _ => {
            let names: Vec<String> = found
                .iter()
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect();
            Err(format!(
                "several project files in this folder ({}); give the one to use",
                names.join(", ")
            ))
        }
    }
}
