//! The streaming render pipeline: a CPU reference path first, then the wgpu compositor, plus
//! the audio mixer. Frames flow through bounded queues and are never buffered in full. Used for
//! both export and preview. See decisions D3 and D10.

pub mod audio;
mod captions;
mod render;
mod system;

pub use render::{Progress, RenderOptions, Rendered, render};
pub use system::Memory;
