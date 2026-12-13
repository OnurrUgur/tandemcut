//! Model download (#15) with a fake source: no network.

use std::cell::Cell;
use std::io::Write;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tandemcut_whisper::models::{self, Error, Model, Purpose, Source};

/// Serves fixed bytes four at a time, optionally failing before chunk `fail_at`.
struct Fake {
    body: Vec<u8>,
    fail_at: Option<usize>,
    calls: Cell<usize>,
}

impl Fake {
    fn new(body: &[u8]) -> Fake {
        Fake {
            body: body.to_vec(),
            fail_at: None,
            calls: Cell::new(0),
        }
    }
}

impl Source for Fake {
    fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<(), Error> {
        self.calls.set(self.calls.get() + 1);
        for (i, chunk) in self.body.chunks(4).enumerate() {
            if self.fail_at == Some(i) {
                return Err(Error::Download {
                    url: url.into(),
                    message: "connection reset".into(),
                });
            }
            out.write_all(chunk)?;
        }
        Ok(())
    }
}

const BODY: &[u8] = b"a small model file, a few dozen bytes long";

/// A model whose pinned hash is that of `BODY`.
fn model() -> Model {
    let digest: String = Sha256::digest(BODY)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Model {
        name: "tiny-test",
        purpose: Purpose::Speech,
        repo: "example/models",
        file: "ggml-tiny-test.bin",
        sha256: Box::leak(digest.into_boxed_str()),
        bytes: BODY.len() as u64,
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tandemcut-models-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn a_download_with_the_right_hash_is_kept_and_reports_rising_progress() {
    let dir = scratch("ok");
    let m = model();
    let mut seen = Vec::new();
    let path = models::download(&dir, &m, &Fake::new(BODY), &mut |b| seen.push(b)).unwrap();
    assert_eq!(path.model(), &m);
    let path = path.path().to_path_buf();
    assert_eq!(path, dir.join(m.file));
    assert_eq!(std::fs::read(&path).unwrap(), BODY);
    assert_eq!(files(&dir), [m.file]);
    assert!(seen.len() > 1, "{seen:?}");
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "{seen:?}");
    assert_eq!(*seen.last().unwrap(), BODY.len() as u64);
    assert!(models::verify(&path, &m).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_wrong_hash_is_refused_and_nothing_is_left() {
    let dir = scratch("bad-hash");
    let m = model();
    let err = models::download(&dir, &m, &Fake::new(b"something else"), &mut |_| {}).unwrap_err();
    match err {
        Error::HashMismatch {
            expected, found, ..
        } => {
            assert_eq!(expected, m.sha256);
            assert_ne!(found, m.sha256);
        }
        other => panic!("expected a hash mismatch, got {other:?}"),
    }
    assert!(files(&dir).is_empty(), "{:?}", files(&dir));
    assert!(models::path_in(&dir, &m).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_broken_download_leaves_no_file_and_keeps_a_good_one() {
    let dir = scratch("partial");
    let m = model();
    let mut broken = Fake::new(BODY);
    broken.fail_at = Some(3);
    let err = models::download(&dir, &m, &broken, &mut |_| {}).unwrap_err();
    assert!(matches!(err, Error::Download { .. }), "{err:?}");
    assert!(files(&dir).is_empty(), "{:?}", files(&dir));

    // With a good copy in place, a failed re-download leaves it untouched.
    models::download(&dir, &m, &Fake::new(BODY), &mut |_| {}).unwrap();
    models::download(&dir, &m, &broken, &mut |_| {}).unwrap_err();
    assert_eq!(files(&dir), [m.file]);
    assert_eq!(std::fs::read(dir.join(m.file)).unwrap(), BODY);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ensure_downloads_only_once() {
    let dir = scratch("ensure");
    let m = model();
    let source = Fake::new(BODY);
    let first = models::ensure(&dir, &m, &source, &mut |_| {}).unwrap();
    let second = models::ensure(&dir, &m, &source, &mut |_| {}).unwrap();
    assert_eq!(first, second);
    assert_eq!(source.calls.get(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ensure_refuses_a_cached_file_damaged_after_its_download() {
    let dir = scratch("ensure-damaged");
    let m = model();
    let source = Fake::new(BODY);
    let path = models::ensure(&dir, &m, &source, &mut |_| {}).unwrap();
    std::fs::write(path.path(), &BODY[..10]).unwrap();
    let err = models::ensure(&dir, &m, &source, &mut |_| {}).unwrap_err();
    assert!(matches!(err, Error::HashMismatch { .. }), "{err}");
    assert_eq!(
        source.calls.get(),
        1,
        "a damaged file is reported, not fetched again"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn verify_catches_a_file_changed_on_disk() {
    let dir = scratch("verify");
    let m = model();
    let path = models::download(&dir, &m, &Fake::new(BODY), &mut |_| {})
        .unwrap()
        .path()
        .to_path_buf();
    std::fs::write(&path, b"changed on disk").unwrap();
    assert!(!models::verify(&path, &m).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_pinned_table_is_well_formed_and_unknown_names_are_refused() {
    assert!(models::find(models::DEFAULT).is_ok());
    for m in models::MODELS {
        assert_eq!(models::find(m.name).unwrap(), m);
        assert_eq!(m.sha256.len(), 64, "{}", m.name);
        assert!(
            m.sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert!(
            m.url().starts_with("https://huggingface.co/"),
            "{}",
            m.url()
        );
        assert!(m.url().ends_with(m.file));
    }
    assert!(models::MODELS.iter().any(|m| m.purpose == Purpose::Vad));
    let err = models::find("huge").unwrap_err();
    assert!(matches!(err, Error::Unknown { .. }));
    let text = err.to_string();
    assert!(
        text.contains("\"huge\"") && text.contains("small"),
        "{text}"
    );
}

#[test]
fn curl_is_https_only_and_gives_up_on_a_stalled_connection() {
    let args = models::curl_args("https://huggingface.co/x");
    let joined = args.join(" ");
    for flag in [
        "--fail",
        "--proto =https",
        "--proto-redir =https",
        "--connect-timeout 20",
        "--speed-limit 1024 --speed-time 60",
    ] {
        assert!(joined.contains(flag), "{flag} missing: {joined}");
    }
    assert_eq!(
        args.last().map(String::as_str),
        Some("https://huggingface.co/x")
    );
}

#[test]
fn part_files_of_killed_downloads_are_removed_and_running_ones_kept() {
    let dir = scratch("stale");
    std::fs::create_dir_all(&dir).unwrap();
    let m = model();
    let own = std::process::id();
    for name in [
        "ggml-tiny-test.bin.part-999991".to_owned(),
        "ggml-tiny-test.bin.part-4242".to_owned(),
        format!("ggml-tiny-test.bin.part-{own}"),
        "ggml-other.bin.part-999991".to_owned(),
        "ggml-tiny-test.bin".to_owned(),
    ] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    models::remove_stale_parts(&dir, &m, &|pid| pid == 4242).unwrap();
    let mut kept = vec![
        "ggml-other.bin.part-999991".to_owned(),
        "ggml-tiny-test.bin".to_owned(),
        "ggml-tiny-test.bin.part-4242".to_owned(),
        format!("ggml-tiny-test.bin.part-{own}"),
    ];
    kept.sort();
    assert_eq!(files(&dir), kept);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_download_cleans_up_after_one_that_was_killed() {
    let dir = scratch("killed");
    std::fs::create_dir_all(&dir).unwrap();
    // No process has this id (it is above the usual limits), so the file is a killed one's.
    std::fs::write(dir.join("ggml-tiny-test.bin.part-4000000000"), b"half").unwrap();
    models::download(&dir, &model(), &Fake::new(BODY), &mut |_| {}).unwrap();
    assert_eq!(files(&dir), ["ggml-tiny-test.bin"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_file_outside_the_cache_is_checked_before_it_counts_as_the_model() {
    let dir = scratch("outside");
    std::fs::create_dir_all(&dir).unwrap();
    let good = dir.join("mine.bin");
    std::fs::write(&good, BODY).unwrap();
    let checked = models::CheckedModel::verify(&model(), &good).unwrap();
    assert_eq!(checked.path(), good);
    assert_eq!(checked.model(), &model());
    let cut = dir.join("cut.bin");
    std::fs::write(&cut, &BODY[..10]).unwrap();
    let err = models::CheckedModel::verify(&model(), &cut).unwrap_err();
    assert!(matches!(err, Error::HashMismatch { .. }), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}
