//! A damaged source (#106): a cut image is refused with a reason, a damaged video still shows and
//! the frame says from when it is damaged. Run as the real binary on the fixtures
//! `scripts/make-test-media.sh` makes; without the `ffmpeg` command these tests say so and pass.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

use serde_json::Value;

/// The fixture folder, made once per test run; `None` when the `ffmpeg` command is missing.
fn fixtures() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let has_ffmpeg = Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !has_ffmpeg {
            eprintln!(
                "skipped: the ffmpeg command is not installed, so the test media cannot be made \
                 (macOS: brew install ffmpeg)"
            );
            return None;
        }
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-test-media");
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/make-test-media.sh");
        let out = Command::new("sh").arg(&script).arg(&dir).output().unwrap();
        assert!(
            out.status.success(),
            "make-test-media.sh failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Some(dir)
    })
    .as_deref()
}

/// A folder with an empty project `film.tandem.json`, a video track `t_1`, an audio track `t_2`,
/// the fixtures in `media/` and a probe cache of its own in `cache/`.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str, media: &Path) -> Scratch {
        let dir =
            std::env::temp_dir().join(format!("tandemcut-damage-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("media")).unwrap();
        for entry in std::fs::read_dir(media).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), dir.join("media").join(entry.file_name())).unwrap();
        }
        let s = Scratch(dir);
        s.ok(&["new", "film"]);
        s.ok(&["track", "add", "--kind", "video"]);
        s.ok(&["track", "add", "--kind", "audio"]);
        s
    }

    fn run(&self, args: &[&str], actor: Option<&str>) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tandemcut"));
        cmd.args(args)
            .current_dir(&self.0)
            .env("TANDEMCUT_CACHE_DIR", self.0.join("cache"))
            .env_remove("TANDEMCUT_ACTOR")
            .env_remove("TANDEMCUT_SESSION");
        if let Some(a) = actor {
            cmd.env("TANDEMCUT_ACTOR", a);
        }
        cmd.output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args, None);
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_cut_image_is_refused_with_a_reason() {
    let Some(media) = fixtures() else { return };
    let s = Scratch::new("image", media);
    s.ok(&["add", "media/image-cut.jpg", "--to-track", "t_1"]);
    let out = s.run(&["frame", "--at", "0.5", "-o", "frame.jpg"], None);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr
            .contains("image-cut.jpg: part of the picture cannot be decoded: the file is damaged"),
        "{stderr}"
    );
    assert!(!s.0.join("frame.jpg").exists());
    #[cfg(target_os = "macos")]
    {
        let out = s.run(&["render", "-o", "film.mp4"], None);
        assert_eq!(
            out.status.code(),
            Some(5),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(said.contains("the file is damaged"), "{said}");
    }
}

/// FFmpeg's HEVC decoder says nothing of damage; a file with a decoded picture hash after each
/// frame (x265 `--hash`) is the one case where it can be found (#131).
#[test]
fn a_damaged_hevc_video_with_picture_hashes_shows_with_a_warning() {
    let Some(media) = fixtures() else { return };
    let s = Scratch::new("hevc", media);
    s.ok(&["add", "media/video-damaged-hevc.mp4", "--to-track", "t_1"]);

    let out = s.run(&["frame", "--at", "2.8", "-o", "late.jpg", "--json"], None);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let printed: Value = serde_json::from_slice(&out.stdout).unwrap();
    let warnings = printed["warnings"].as_array().expect("a warnings list");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let warning = warnings[0].as_str().unwrap();
    let from = warning
        .strip_prefix("the source media/video-damaged-hevc.mp4 is damaged from 0:")
        .and_then(|rest| rest.split(' ').next())
        .and_then(|seconds| seconds.parse::<f64>().ok())
        .unwrap_or_else(|| panic!("{warning}"));
    assert!((2.0..3.0).contains(&from), "{warning}");
    assert!(s.0.join("late.jpg").exists());

    // The frames before the damage pass their hashes: nothing is said.
    let out = s.run(&["frame", "--at", "0.5", "-o", "early.jpg", "--json"], None);
    assert!(out.status.success());
    let printed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(printed.get("warnings"), None, "{printed}");
}

#[test]
fn a_damaged_video_shows_with_a_warning() {
    let Some(media) = fixtures() else { return };
    let s = Scratch::new("video", media);
    s.ok(&["add", "media/video-damaged.mp4", "--to-track", "t_1"]);

    let out = s.run(&["frame", "--at", "2.8", "-o", "late.jpg", "--json"], None);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let printed: Value = serde_json::from_slice(&out.stdout).unwrap();
    let warnings = printed["warnings"].as_array().expect("a warnings list");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let warning = warnings[0].as_str().unwrap();
    // Named as the project names it, from about 60% of the way in: libx264's output, and so
    // the first damaged frame, can differ a little between versions.
    let from = warning
        .strip_prefix("the source media/video-damaged.mp4 is damaged from 0:")
        .and_then(|rest| rest.split(' ').next())
        .and_then(|seconds| seconds.parse::<f64>().ok())
        .unwrap_or_else(|| panic!("{warning}"));
    assert!((2.0..3.0).contains(&from), "{warning}");
    assert!(s.0.join("late.jpg").exists());

    let out = s.run(&["frame", "--at", "2.8", "-o", "text.jpg"], None);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("warning: the source"));

    // Before the damaged keyframe interval nothing is said.
    let out = s.run(&["frame", "--at", "0.5", "-o", "early.jpg", "--json"], None);
    assert!(out.status.success());
    let printed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(printed.get("warnings"), None, "{printed}");

    #[cfg(target_os = "macos")]
    {
        let out = s.run(&["render", "-o", "film.mp4"], None);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&out.stderr)
                .contains("the source media/video-damaged.mp4 is damaged")
        );
    }
}
