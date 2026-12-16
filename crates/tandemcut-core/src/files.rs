//! Reading and opening the files tandemcut keeps beside a project: the project itself, its log,
//! its lock files and its job records.
//!
//! A project folder can come from someone else, as a cloned repository, so any of those names can
//! be a link to `/dev/zero`, a pipe or a huge file. Read whole, the first never ends, the second
//! waits for a writer forever and the third fills memory; opened to write, a link sends the write
//! (or a lock file's truncation) to wherever it points. So reads take only regular files up to a
//! size, links to one included, and opens for writing refuse anything already there that is not
//! a regular file, links included (#167).
//!
//! The check comes before the open, so a file swapped in between is not caught: that needs
//! someone on this computer already, which these rules are not about.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::path::Path;

/// The largest project file read: far above any real one (a project of 10,000 clips is a few MB).
pub const PROJECT_MAX: u64 = 256 << 20;

/// The largest log read. Every edit adds a line, so this is larger still.
pub const LOG_MAX: u64 = 1 << 30;

/// The largest job record, render or transcription, read. A record is about 500 bytes.
pub const RECORD_MAX: u64 = 1 << 20;

/// The largest result a transcription job prints. A transcript of hours of speech fits.
pub const OUTPUT_MAX: u64 = 64 << 20;

/// The largest lock file read: it holds one job ID.
pub const LOCK_MAX: u64 = 4 << 10;

/// Reads `path` as text when it is a regular file of at most `max` bytes, or a link to one.
/// Anything else is refused with [`ErrorKind::InvalidData`] before it is opened. A missing file
/// is [`ErrorKind::NotFound`], as from [`fs::read_to_string`].
pub fn read_plain(path: &Path, max: u64) -> io::Result<String> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(not_plain(path));
    }
    if meta.len() > max {
        return Err(too_large(path, max));
    }
    let mut text = String::new();
    // A file that grows after the check is still read only up to `max`, and then refused.
    File::open(path)?.take(max + 1).read_to_string(&mut text)?;
    if text.len() as u64 > max {
        return Err(too_large(path, max));
    }
    Ok(text)
}

/// Opens `path` with `options` when it is missing or a regular file, never through a link and
/// never a folder, device or pipe: those are refused with [`ErrorKind::InvalidData`].
pub fn open_plain(path: &Path, options: &OpenOptions) -> io::Result<File> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_file() => Err(not_plain(path)),
        Ok(_) => options.open(path),
        Err(e) if e.kind() == ErrorKind::NotFound => options.open(path),
        Err(e) => Err(e),
    }
}

fn not_plain(path: &Path) -> io::Error {
    io::Error::new(
        ErrorKind::InvalidData,
        format!(
            "{} is not a regular file (a link, folder, device or pipe); tandemcut does not read or write through it, so remove it",
            path.display()
        ),
    )
}

fn too_large(path: &Path, max: u64) -> io::Error {
    io::Error::new(
        ErrorKind::InvalidData,
        format!(
            "{} is larger than {} MB, too large for what it should hold",
            path.display(),
            max.div_ceil(1 << 20)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;

    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp(name: &str) -> Temp {
        let dir =
            std::env::temp_dir().join(format!("tandemcut-files-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    fn fifo(path: &Path) -> bool {
        std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .is_ok_and(|s| s.success())
    }

    #[test]
    fn a_small_regular_file_is_read_and_a_missing_one_is_not_found() {
        let t = temp("read");
        let file = t.0.join("a.json");
        fs::write(&file, "{}").unwrap();
        assert_eq!(read_plain(&file, 2).unwrap(), "{}");
        let missing = read_plain(&t.0.join("b.json"), 2).unwrap_err();
        assert_eq!(missing.kind(), ErrorKind::NotFound);
    }

    #[test]
    fn a_file_over_the_limit_is_refused() {
        let t = temp("large");
        let file = t.0.join("a.json");
        fs::write(&file, "123").unwrap();
        let error = read_plain(&file, 2).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert!(error.to_string().contains("larger than"), "{error}");
    }

    #[test]
    fn a_folder_is_refused_both_ways() {
        let t = temp("folder");
        let dir = t.0.join("a.json");
        fs::create_dir(&dir).unwrap();
        assert_eq!(
            read_plain(&dir, 10).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
        let error = open_plain(&dir, OpenOptions::new().write(true)).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData);
    }

    /// `/dev/zero` never ends and a pipe waits for a writer: both are refused before the open,
    /// so these return at once (a test that hangs here is the failure).
    #[cfg(unix)]
    #[test]
    fn devices_and_pipes_are_refused_before_they_are_opened() {
        let t = temp("devices");
        let zero = t.0.join("zero.json");
        std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
        assert_eq!(
            read_plain(&zero, RECORD_MAX).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
        assert_eq!(
            read_plain(Path::new("/dev/zero"), RECORD_MAX)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidData
        );
        let pipe = t.0.join("pipe.lock");
        if fifo(&pipe) {
            assert_eq!(
                read_plain(&pipe, LOCK_MAX).unwrap_err().kind(),
                ErrorKind::InvalidData
            );
            // Opening a pipe to write blocks until something reads it.
            let error = open_plain(&pipe, OpenOptions::new().write(true)).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData);
        }
    }

    /// A link is followed to read a regular file, but never to write: the write would land in
    /// whatever file it points to.
    #[cfg(unix)]
    #[test]
    fn a_link_is_read_through_but_never_written_through() {
        let t = temp("link");
        let target = t.0.join("someone-elses.txt");
        fs::write(&target, "keep me\n").unwrap();
        let link = t.0.join("film.tandem.lock");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(read_plain(&link, 100).unwrap(), "keep me\n");
        let error = open_plain(
            &link,
            OpenOptions::new().write(true).create(true).truncate(true),
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep me\n");
    }

    #[test]
    fn a_missing_or_regular_file_opens_to_write() {
        let t = temp("open");
        let file = t.0.join("a.lock");
        let options = OpenOptions::new().write(true).create(true).clone();
        open_plain(&file, &options).unwrap();
        assert!(file.is_file());
        open_plain(&file, &options).unwrap();
    }
}
