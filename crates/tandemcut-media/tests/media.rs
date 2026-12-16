use std::io::Write;
use std::sync::{Arc, Mutex};

use tandemcut_media::ffmpeg;

#[test]
fn init_can_be_called_again() {
    tandemcut_media::init().unwrap();
    tandemcut_media::init().unwrap();
}

/// Releases must ship an LGPL FFmpeg (D2, D12). Homebrew's FFmpeg is GPL, so in a debug build this
/// only prints a note; a release build (`cargo test --release`), or `TANDEMCUT_REQUIRE_LGPL=1`,
/// makes it fail. Build the LGPL libraries with `scripts/build-ffmpeg-lgpl.sh`.
#[test]
fn linked_ffmpeg_is_lgpl() {
    tandemcut_media::init().unwrap();
    let license = tandemcut_media::license();
    for (library, text) in &license.libraries {
        assert!(!text.is_empty(), "{library} reports no license");
    }
    if license.is_lgpl() {
        return;
    }
    let required = !cfg!(debug_assertions) || std::env::var_os("TANDEMCUT_REQUIRE_LGPL").is_some();
    let report = format!(
        "the linked FFmpeg is not LGPL-only, so it must not be shipped:\n{:#?}",
        license
    );
    if required {
        panic!("{report}");
    }
    eprintln!("note (debug build, development FFmpeg): {report}");
}

/// Everything Demo 1 reads and writes, so a too-small release build fails here, not in a render.
#[test]
fn the_codecs_tandemcut_uses_are_linked() {
    tandemcut_media::init().unwrap();
    use tandemcut_media::features::{DECODERS, ENCODERS, MUXERS};
    let missing: Vec<String> = DECODERS
        .iter()
        .filter(|name| ffmpeg::decoder::find_by_name(name).is_none())
        .map(|name| format!("decoder {name}"))
        .chain(
            ENCODERS
                .iter()
                .filter(|name| ffmpeg::encoder::find_by_name(name).is_none())
                .map(|name| format!("encoder {name}")),
        )
        .chain(
            MUXERS
                .iter()
                .filter(|name| !tandemcut_media::features::has_muxer(name))
                .map(|name| format!("muxer {name}")),
        )
        .collect();
    assert!(missing.is_empty(), "not in the linked FFmpeg: {missing:?}");
}

/// The lookups `tandemcut doctor` uses answer by name, and no for a name FFmpeg lacks.
#[test]
fn features_are_looked_up_by_name() {
    use tandemcut_media::features;
    tandemcut_media::init().unwrap();
    assert!(features::has_muxer("mp4"));
    assert!(!features::has_muxer("no-such-muxer"));
    assert!(!features::has_muxer("mp\0"));
    assert!(features::has_decoder("png"));
    assert!(!features::has_decoder("no-such-decoder"));
    assert!(!features::has_encoder("no-such-encoder"));
    let (major, minor, _) = features::avformat_version();
    assert_eq!(
        features::reads_heic_grids(),
        (major, minor) >= features::HEIC_GRIDS_SINCE
    );
}

#[test]
fn ffmpeg_logs_reach_tracing() {
    tandemcut_media::init().unwrap();
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        tandemcut_media::log_through_ffmpeg(
            ffmpeg::util::log::Level::Warning,
            "a warning from FFmpeg",
        );
        tandemcut_media::log_through_ffmpeg(ffmpeg::util::log::Level::Error, "and an error");
    });
    let text = captured.text();
    assert!(
        text.contains("WARN ffmpeg: a warning from FFmpeg"),
        "got: {text:?}"
    );
    assert!(text.contains("ERROR ffmpeg: and an error"), "got: {text:?}");
}

#[test]
fn ffmpeg_lines_tracing_does_not_want_are_dropped() {
    tandemcut_media::init().unwrap();
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_max_level(tracing::Level::ERROR)
        .with_ansi(false)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        tandemcut_media::log_through_ffmpeg(ffmpeg::util::log::Level::Warning, "not wanted");
    });
    assert_eq!(captured.text(), "");
}

#[test]
fn a_cut_long_line_does_not_swallow_the_next_one() {
    tandemcut_media::init().unwrap();
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let long = "x".repeat(1500);
    tracing::subscriber::with_default(subscriber, || {
        tandemcut_media::log_through_ffmpeg(ffmpeg::util::log::Level::Warning, &long);
        tandemcut_media::log_through_ffmpeg(ffmpeg::util::log::Level::Error, "second line");
    });
    let text = captured.text();
    assert!(text.contains("ERROR ffmpeg: second line"), "got: {text:?}");
    assert_eq!(text.lines().count(), 2, "got: {text:?}");
}

/// A `tracing_subscriber` writer that keeps what it gets.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}
