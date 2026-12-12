//! Reading and writing project files.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::canonical::to_canonical_string;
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
pub fn parse(text: &str) -> Result<Project, LoadError> {
    let value: Value = serde_json::from_str(text).map_err(|e| {
        LoadError::Invalid(Issue::new("$", "NOT_JSON", format!("not valid JSON: {e}")))
    })?;
    let value = migrate(check_version(value)?);
    serde_path_to_error::deserialize(value).map_err(|e| {
        let path = json_path(&e.path().to_string());
        let message = e.into_inner().to_string();
        LoadError::Invalid(Issue::new(path, "BAD_SHAPE", message))
    })
}

/// Reads and parses a project file.
pub fn read_file(path: &Path) -> Result<Project, LoadError> {
    let text = fs::read_to_string(path).map_err(|source| LoadError::Io {
        path: path.to_owned(),
        source,
    })?;
    parse(&text)
}

/// Writes a project file atomically: a temporary file in the same folder, flushed to disk, then
/// renamed over the target, so a reader never sees half a file.
pub fn write_file(path: &Path, project: &Project) -> std::io::Result<()> {
    write_atomic(path, to_canonical_string(project).as_bytes())
}

/// Writes bytes to `path` through a temporary file and a rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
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
    let result = (|| {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        // Make the rename itself durable where the platform allows syncing a folder.
        if let Ok(d) = fs::File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Accepts format `0.x`; a newer major version is refused with a clear message.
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
    let major = version
        .split('.')
        .next()
        .and_then(|m| m.parse::<u64>().ok())
        .filter(|_| version.split('.').count() == 2)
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
