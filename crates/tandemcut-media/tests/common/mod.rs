//! The test media `scripts/make-test-media.sh` makes, shared by the tests of this crate.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The fixture folder, made once per test run; `None` when the `ffmpeg` command is missing.
pub fn fixtures() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let has_ffmpeg = std::process::Command::new("ffmpeg")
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
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("test-media");
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/make-test-media.sh");
        let out = std::process::Command::new("sh")
            .arg(&script)
            .arg(&dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "make-test-media.sh failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Some(dir)
    })
    .as_deref()
}
