//! The streaming render pipeline: a CPU reference path first, then the wgpu compositor, plus
//! the audio mixer. Frames flow through bounded queues and are never buffered in full. Used for
//! both export and preview. See decisions D3 and D10.

pub mod audio;
mod captions;
mod compose;
mod gpu;
pub mod jobs;
mod render;
mod still;
mod system;

pub use gpu::gpu_adapter;
pub use render::{
    Engine, Progress, RenderOptions, Rendered, STOPPED, check_output, default_engine, engine_here,
    render, render_until,
};
pub use still::{
    MOST_ON_A_SHEET, Sheet, Still, contact_sheet, size_for_width, still, video_files, write_jpeg,
};
pub use system::{Memory, lower_process_priority};
