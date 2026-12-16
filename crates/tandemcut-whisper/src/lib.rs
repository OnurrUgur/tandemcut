//! Thin wrapper around whisper.cpp for speech to text with word timestamps, plus model
//! download on first use. Models are never stored in the repo. See decision D5.

pub mod engine;
pub mod models;

/// The linked whisper.cpp's version, as it reports itself.
pub fn version() -> &'static str {
    whisper_rs::get_whisper_version()
}
