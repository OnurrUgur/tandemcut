//! Thin wrapper around whisper.cpp for speech to text with word timestamps, plus model
//! download on first use. Models are never stored in the repo. See decision D5.

pub mod engine;
pub mod models;
