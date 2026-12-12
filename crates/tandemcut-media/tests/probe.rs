//! `probe` on the fixtures `scripts/make-test-media.sh` makes (#9). Without the `ffmpeg` command
//! the fixtures cannot be made, and these tests say so and pass.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use tandemcut_media::{Kind, MediaInfo, probe, probe_cached_in};

/// The fixture folder, made once per test run; `None` when the `ffmpeg` command is missing.
fn fixtures() -> Option<&'static Path> {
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

fn info(name: &str) -> Option<MediaInfo> {
    let path = fixtures()?.join(name);
    Some(probe(&path).unwrap_or_else(|e| panic!("{name}: {e}")))
}

fn near(a: Option<f64>, b: f64, tolerance: f64) -> bool {
    a.is_some_and(|a| (a - b).abs() <= tolerance)
}

#[test]
fn a_video_with_sound() {
    let Some(i) = info("video.mp4") else { return };
    assert_eq!(i.kind, Kind::Video);
    assert_eq!((i.width, i.height, i.rotation), (Some(640), Some(360), 0));
    assert!(near(i.duration, 3.0, 0.05), "{i:?}");
    assert!(near(i.frame_rate, 30.0, 0.01), "{i:?}");
    assert!(near(i.real_frame_rate, 30.0, 0.01), "{i:?}");
    assert!(!i.variable_frame_rate, "{i:?}");
    assert_eq!(i.pixel_format.as_deref(), Some("yuv420p"));
    assert_eq!(i.video_codec.as_deref(), Some("h264"));
    assert!(i.has_audio);
    assert_eq!(i.audio_codec.as_deref(), Some("aac"));
    assert_eq!((i.audio_channels, i.sample_rate), (Some(2), Some(48000)));
}

#[test]
fn a_video_without_sound() {
    let Some(i) = info("video-silent.mp4") else {
        return;
    };
    assert_eq!(i.kind, Kind::Video);
    assert_eq!((i.width, i.height), (Some(320), Some(240)));
    assert!(near(i.duration, 2.0, 0.05), "{i:?}");
    assert!(near(i.frame_rate, 25.0, 0.01), "{i:?}");
    assert!(!i.has_audio);
    assert_eq!(
        (i.audio_codec, i.audio_channels, i.sample_rate),
        (None, None, None)
    );
}

/// A phone stores portrait video as landscape frames with a display matrix: the size reported is
/// the size on screen.
#[test]
fn a_rotated_video_reports_its_size_on_screen() {
    let Some(i) = info("video-rotated.mp4") else {
        return;
    };
    assert_eq!(i.rotation, 90, "{i:?}");
    assert_eq!((i.width, i.height), (Some(360), Some(640)), "{i:?}");
    assert!(!i.variable_frame_rate, "{i:?}");
}

#[test]
fn a_variable_frame_rate_is_flagged() {
    let Some(i) = info("video-vfr.mp4") else {
        return;
    };
    assert!(i.variable_frame_rate, "{i:?}");
    assert!(near(i.real_frame_rate, 30.0, 0.01), "{i:?}");
    assert!(near(i.frame_rate, 20.0, 0.5), "{i:?}");
    assert!(near(i.duration, 3.0, 0.1), "{i:?}");
}

#[test]
fn audio_files() {
    let Some(wav) = info("audio.wav") else { return };
    assert_eq!(wav.kind, Kind::Audio);
    assert!(near(wav.duration, 2.0, 0.01), "{wav:?}");
    assert_eq!(wav.audio_codec.as_deref(), Some("pcm_s16le"));
    assert_eq!(
        (wav.audio_channels, wav.sample_rate),
        (Some(1), Some(44100))
    );
    assert_eq!((wav.width, wav.frame_rate), (None, None));

    let m4a = info("audio.m4a").unwrap();
    assert_eq!(m4a.kind, Kind::Audio);
    assert!(near(m4a.duration, 2.0, 0.05), "{m4a:?}");
    assert_eq!(
        (m4a.audio_channels, m4a.sample_rate),
        (Some(2), Some(48000))
    );
}

#[test]
fn images_have_a_size_and_no_length() {
    for name in ["image.png", "image.jpg"] {
        let Some(i) = info(name) else { return };
        assert_eq!(i.kind, Kind::Image, "{name}: {i:?}");
        assert_eq!((i.width, i.height), (Some(200), Some(100)), "{name}");
        assert_eq!((i.duration, i.frame_rate), (None, None), "{name}: {i:?}");
        assert!(!i.has_audio, "{name}");
    }
}

#[test]
fn a_font_is_known_by_its_extension() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("probe-font");
    std::fs::create_dir_all(&dir).unwrap();
    let font = dir.join("Inter.ttf");
    std::fs::write(&font, b"not really a font").unwrap();
    assert_eq!(probe(&font).unwrap().kind, Kind::Font);
}

#[test]
fn a_file_that_is_not_media_is_an_error() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("probe-text");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("notes.txt");
    std::fs::write(&file, "just text").unwrap();
    assert!(probe(&file).is_err());
    assert!(probe(&dir.join("missing.mp4")).is_err());
}

/// The second probe of an unchanged file is read from the cache; a changed file is probed again.
#[test]
fn a_second_probe_comes_from_the_cache() {
    let Some(dir) = fixtures() else { return };
    let cache = Path::new(env!("CARGO_TARGET_TMPDIR")).join("probe-cache");
    let _ = std::fs::remove_dir_all(&cache);
    let work = Path::new(env!("CARGO_TARGET_TMPDIR")).join("probe-cache-files");
    std::fs::create_dir_all(&work).unwrap();
    let file = work.join("clip.wav");
    std::fs::copy(dir.join("audio.wav"), &file).unwrap();

    let first = probe_cached_in(&file, Some(&cache.join("probe"))).unwrap();
    assert!(!first.from_cache);
    let entries: Vec<_> = std::fs::read_dir(cache.join("probe")).unwrap().collect();
    assert_eq!(entries.len(), 1);
    let second = probe_cached_in(&file, Some(&cache.join("probe"))).unwrap();
    assert!(second.from_cache);
    assert_eq!(second.info, first.info);

    // Another file at the same path: another size, so another entry.
    std::fs::copy(dir.join("audio.m4a"), &file).unwrap();
    let third = probe_cached_in(&file, Some(&cache.join("probe"))).unwrap();
    assert!(!third.from_cache);
    assert_eq!(third.info.audio_channels, Some(2));
}
