//! Project model, validation, edit operations, change log and file lock. Every editor (CLI,
//! MCP server, app) changes a project only through the operations in this crate, so they all
//! produce the same kind of file. See docs/project-format.md and decisions D7 and D8.

pub mod adding;
pub mod canonical;
pub mod caption;
pub mod files;
pub mod history;
pub mod load;
pub mod log;
pub mod model;
pub mod ops;
pub mod session;
pub mod srt;
pub mod summary;
pub mod text;
pub mod time;
pub mod transcribe_job;
pub mod transcript;
pub mod validate;

pub use canonical::{content_hash, to_canonical_string};
pub use history::{ActorFilter, Change, Selector};
pub use load::{LoadError, find_project, parse, read_file, write_file, write_new_file};
pub use log::{Actor, Record};
pub use model::*;
pub use ops::{Op, OpError};
pub use session::{Applied, ApplyError, Conflict, HandEdit, Mismatch, Session, unlogged_edit};
pub use validate::{Issue, unused_fields, validate};

/// The JSON Schema of the project format, generated from the types in [`model`].
pub fn schema() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(Project)).expect("a schema always serializes")
}

/// The schema as the text checked in at `schema/tandemcut-0.1.schema.json`.
pub fn schema_string() -> String {
    let mut text = serde_json::to_string_pretty(&schema()).expect("a schema always serializes");
    text.push('\n');
    text
}

/// The change from `before` to `after` as an RFC 6902 JSON Patch (for `--dry-run` and, later,
/// stored direct edits, #25). `rev` and `head` are bookkeeping and left out.
pub fn json_patch(before: &Project, after: &Project) -> serde_json::Value {
    let value = |p: &Project| {
        let mut p = p.clone();
        p.rev = 0;
        p.head = None;
        let mut v = serde_json::to_value(&p).expect("a project always serializes");
        canonical::normalize_numbers(&mut v);
        v
    };
    serde_json::to_value(json_patch::diff(&value(before), &value(after)))
        .expect("a patch always serializes")
}
