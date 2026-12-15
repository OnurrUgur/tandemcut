//! The streaming render pipeline: a CPU reference path first, then the wgpu compositor, plus
//! the audio mixer. Frames flow through bounded queues and are never buffered in full. Used for
//! both export and preview. See decisions D3 and D10.

pub mod audio;
mod captions;
mod compose;
pub mod jobs;
mod render;
mod still;
mod system;

pub use render::{Progress, RenderOptions, Rendered, STOPPED, check_output, render, render_until};
pub use still::{
    MOST_ON_A_SHEET, Sheet, Still, contact_sheet, size_for_width, still, video_files, write_jpeg,
};
pub use system::{Memory, lower_process_priority};
