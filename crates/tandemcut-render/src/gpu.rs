//! The GPU compositor (#22, D3): the layers of a frame composed on the GPU with wgpu, by the
//! rule of [`crate::compose`], which stays the reference. The two agree to PSNR ≥ 40 dB on every
//! plane (the golden-frame tests below); they differ only where a sample lands near a half and
//! the GPU's `f32` geometry and 8-bit image texels round it the other way from the CPU's `f64`
//! geometry and 16-bit images made ready.
//!
//! - **Upload.** An NV12 frame becomes two textures (luma, and chroma as two channels at half
//!   size), an RGBA image one, of its own 8-bit texels. Slots keep textures from frame
//!   to frame, matched to the layers by the frame they hold: a frame that shows again (a still
//!   image, a held video frame) is not uploaded again, even when a layer below it has gone. A
//!   frame that composes no layers lets every slot go
//!   ([`GpuCompositor::forget_images`]), as the CPU lets go of its images made ready.
//! - **Compose.** Compute shaders (`compose.wgsl`) work in BT.709 limited-range Y'CbCr floats, as
//!   the CPU does: the background, then each layer bottom to top, sampled bilinearly from the raw
//!   texels and blended with premultiplied "over", then rounded and packed into NV12 bytes. So
//!   the conversion to NV12 is done on the GPU, and only the 1.5 bytes a pixel the encoder needs
//!   come back.
//! - **Read back.** Through a ring of [`RING`] staging buffers, each mapped asynchronously once
//!   its frame is submitted: up to three frames are on the GPU while the caller hands the oldest
//!   to the encoder.
//!
//! One device serves the whole process ([`shared`]); every render's compositor has buffers of
//! its own on it. The engine is chosen on the adapter alone ([`adapter`]), before any device
//! starts. What wgpu reports outside an error scope, and the device's loss, end the render with
//! an error ([`Trouble`]), and a frame waits at most [`READ_BACK_WAIT`] to come back. Captions
//! are drawn afterwards on the CPU, as for the CPU engine, so both engines draw them the same.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use tandemcut_media::{Error, PixelFormat, Plane, VideoFrame, Yuv};

use crate::compose::{Look, Mapping};

/// Frames on the GPU at once, each with a staging buffer of its own to be read back through.
pub(crate) const RING: usize = 3;

/// The longest [`GpuCompositor::take`] waits for a frame. Measured on the M1 Pro: 7 ms for a
/// 1080p frame, 296 ms for an 8K frame of 7 layers; a software adapter is slower, by an amount
/// not measured.
const READ_BACK_WAIT: Duration = Duration::from_secs(10);

/// Bytes of the shader's `Frame` and `Layer` uniforms.
const FRAME_UNIFORM: u64 = 32;
const LAYER_UNIFORM: u64 = 80;

/// What a GPU takes: frames and pictures up to the sizes its limits allow.
pub(crate) struct Capacity {
    /// The adapter's name, to say which GPU refused.
    name: String,
    limits: wgpu::Limits,
}

impl Capacity {
    /// Whether frames of `width` × `height` fit in this GPU's buffers, or why not.
    pub(crate) fn frame_fits(&self, width: u32, height: u32) -> Result<(), String> {
        let pixels = u64::from(width) * u64::from(height);
        // Luma as `f32` is the largest buffer.
        if pixels * 4 > self.limits.max_storage_buffer_binding_size
            || pixels * 4 > self.limits.max_buffer_size
        {
            return Err(format!(
                "{width}×{height} is too large for the GPU {}",
                self.name
            ));
        }
        Ok(())
    }

    /// The longest side of a picture this GPU takes.
    pub(crate) fn max_picture_side(&self) -> u32 {
        self.limits.max_texture_dimension_2d
    }

    /// Whether a picture of `width` × `height` fits in a texture of this GPU, or why not, as
    /// "a {width}×{height} picture does not fit …".
    pub(crate) fn picture_fits(&self, width: u32, height: u32) -> Result<(), String> {
        let max = self.max_picture_side();
        if width == 0 || height == 0 || width > max || height > max {
            return Err(format!(
                "a {width}×{height} picture does not fit in a texture of the GPU {} (at most {max} a side)",
                self.name
            ));
        }
        Ok(())
    }
}

/// The GPU adapter of this process, found once without starting a device on it (#140): the
/// engine is chosen by it alone, so `render --detach` does not start a device in the process
/// that only starts the job.
pub(crate) struct Adapter {
    adapter: wgpu::Adapter,
    name: String,
    backend: wgpu::Backend,
    device_type: wgpu::DeviceType,
    /// The limits of the device [`shared`] starts on it, which asks for all the adapter allows.
    pub(crate) capacity: Capacity,
}

/// The process's GPU adapter, found on first use; why there is none, when there is none.
pub(crate) fn adapter() -> Result<&'static Adapter, String> {
    static ADAPTER: OnceLock<Result<Adapter, String>> = OnceLock::new();
    ADAPTER
        .get_or_init(Adapter::find)
        .as_ref()
        .map_err(Clone::clone)
}

impl Adapter {
    fn find() -> Result<Adapter, String> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .map_err(|e| format!("no GPU adapter: {e}"))?;
        let info = adapter.get_info();
        if !adapter
            .get_downlevel_capabilities()
            .flags
            .contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)
        {
            return Err(format!("the GPU {} has no compute shaders", info.name));
        }
        let capacity = Capacity {
            name: info.name.clone(),
            limits: adapter.limits(),
        };
        Ok(Adapter {
            adapter,
            name: info.name,
            backend: info.backend,
            device_type: info.device_type,
            capacity,
        })
    }
}

/// What wgpu reported outside the error scopes of [`GpuCompositor::submit`]: an error no scope
/// caught (an out-of-memory error while a frame was read back, say), and the loss of the
/// device. Without handlers of its own, wgpu panics on the first and the job ends as "killed
/// or crashed" (#140); here both come back as an [`Error`] at the next `submit` or `take`.
#[derive(Default)]
struct Trouble {
    /// The first error no scope caught, until it is reported: once, to whichever render of the
    /// process asks first.
    uncaught: Option<String>,
    /// Why the device was lost. It stays lost: every later call fails.
    lost: Option<String>,
}

/// The wgpu device the GPU compositors of this process share, with the compositor's pipelines.
pub(crate) struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// The adapter's name, backend and kind.
    name: String,
    capacity: Capacity,
    trouble: Arc<Mutex<Trouble>>,
    frame_layout: wgpu::BindGroupLayout,
    layer_layout: wgpu::BindGroupLayout,
    clear: wgpu::ComputePipeline,
    layer: wgpu::ComputePipeline,
    pack: wgpu::ComputePipeline,
    /// The planes below a cross-fade, kept between its two layers (#28).
    kept_layout: wgpu::BindGroupLayout,
    keep_below: wgpu::ComputePipeline,
    swap_change: wgpu::ComputePipeline,
    add_change: wgpu::ComputePipeline,
    /// A 1 × 1 texture bound as an image's second plane, which it does not have.
    blank: wgpu::TextureView,
}

/// The process's GPU, started on first use on [`adapter`]; why there is none, when there is
/// none.
pub(crate) fn shared() -> Result<&'static Gpu, String> {
    static GPU: OnceLock<Result<Gpu, String>> = OnceLock::new();
    GPU.get_or_init(Gpu::new).as_ref().map_err(Clone::clone)
}

/// The GPU adapter the GPU engine renders on, as "name (backend, type)", or why there is none.
/// `WGPU_BACKEND` (such as `vulkan` or `metal`) limits where it looks.
pub fn gpu_adapter() -> Result<String, String> {
    adapter().map(|a| format!("{} ({:?}, {:?})", a.name, a.backend, a.device_type))
}

/// Whether the GPU is real hardware: a software adapter (such as Mesa's lavapipe) composes no
/// faster than the CPU engine, so the default leaves it alone.
pub(crate) fn has_hardware_gpu() -> bool {
    adapter().is_ok_and(|a| a.device_type != wgpu::DeviceType::Cpu)
}

/// wgpu's multi-line error text ("Validation Error\n\nCaused by:\n  …") as one line, for the
/// CLI's `error:` line and the job's record.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `call` (a [`wgpu::Device::poll`]), with a panic in it as an error that names the GPU. wgpu
/// 31 panics on a wait error other than a timeout or a wrong submission, such as a device lost
/// on Vulkan or DX12, which would end the whole process rather than the render.
fn unpanicked<T>(gpu: &Gpu, call: impl FnOnce() -> T) -> Result<T, Error> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)).map_err(|panic| {
        if let Err(trouble) = gpu.trouble() {
            return trouble;
        }
        let why = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("no reason given");
        Error::Media(format!("the GPU {} was lost: {}", gpu.name, one_line(why)))
    })
}

/// Waits for a wgpu future. On the native backends they are ready at once or after a
/// [`wgpu::Device::poll`], so polling on this thread is all an executor would do.
fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
        std::thread::yield_now();
    }
}

impl Gpu {
    fn new() -> Result<Gpu, String> {
        let found = adapter()?;
        let (device, queue) = block_on(found.adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("tandemcut compositor"),
            // As large as the adapter allows: textures and buffers grow with the picture.
            required_limits: found.capacity.limits.clone(),
            ..Default::default()
        }))
        .map_err(|e| format!("the GPU {} did not start: {e}", found.name))?;
        Ok(Gpu::on(device, queue, found.name.clone()))
    }

    /// An error wgpu reported outside a scope, or the device's loss, as an [`Error`] that
    /// names the GPU.
    fn trouble(&self) -> Result<(), Error> {
        let mut trouble = self.trouble.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(why) = &trouble.lost {
            return Err(Error::Media(format!(
                "the GPU {} was lost: {why}",
                self.name
            )));
        }
        if let Some(error) = trouble.uncaught.take() {
            return Err(Error::Media(format!(
                "the GPU {} failed: {error}",
                self.name
            )));
        }
        Ok(())
    }

    /// The compositor's pipelines on `device`.
    fn on(device: wgpu::Device, queue: wgpu::Queue, name: String) -> Gpu {
        let trouble = Arc::new(Mutex::new(Trouble::default()));
        let caught = Arc::clone(&trouble);
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            let mut trouble = caught.lock().unwrap_or_else(PoisonError::into_inner);
            trouble
                .uncaught
                .get_or_insert_with(|| one_line(&error.to_string()));
        }));
        let lost = Arc::clone(&trouble);
        device.set_device_lost_callback(move |reason, message| {
            let mut trouble = lost.lock().unwrap_or_else(PoisonError::into_inner);
            trouble.lost.get_or_insert(match reason {
                wgpu::DeviceLostReason::Destroyed => "the device was destroyed".to_string(),
                wgpu::DeviceLostReason::Unknown if message.is_empty() => {
                    "no reason given".to_string()
                }
                wgpu::DeviceLostReason::Unknown => one_line(&message),
            });
        });
        let capacity = Capacity {
            name: name.clone(),
            limits: device.limits(),
        };
        let entry = |binding: u32, ty: wgpu::BindingType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty,
            count: None,
        };
        let uniform = |size: u64| wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: wgpu::BufferSize::new(size),
        };
        let storage = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: false },
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let texture = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Uint,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("frame"),
            entries: &[
                entry(0, uniform(FRAME_UNIFORM)),
                entry(1, storage),
                entry(2, storage),
                entry(3, storage),
            ],
        });
        let layer_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("layer"),
            entries: &[
                entry(0, uniform(LAYER_UNIFORM)),
                entry(1, texture),
                entry(2, texture),
            ],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("compose.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("compose.wgsl").into()),
        });
        let pipeline = |entry: &str, groups: &[Option<&wgpu::BindGroupLayout>]| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(entry),
                bind_group_layouts: groups,
                immediate_size: 0,
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let clear = pipeline("clear", &[Some(&frame_layout)]);
        let layer = pipeline("compose_layer", &[Some(&frame_layout), Some(&layer_layout)]);
        let pack = pipeline("pack", &[Some(&frame_layout)]);
        let kept_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kept"),
            entries: &[entry(0, storage), entry(1, storage)],
        });
        let kept = [Some(&frame_layout), None, Some(&kept_layout)];
        let keep_below = pipeline("keep_below", &kept);
        let swap_change = pipeline("swap_change", &kept);
        let add_change = pipeline("add_change", &kept);
        let blank = device
            .create_texture(&texture_descriptor(wgpu::TextureFormat::Rg8Uint, 1, 1))
            .create_view(&Default::default());
        Gpu {
            device,
            queue,
            name,
            capacity,
            trouble,
            frame_layout,
            layer_layout,
            clear,
            layer,
            pack,
            kept_layout,
            keep_below,
            swap_change,
            add_change,
            blank,
        }
    }
}

fn texture_descriptor(
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
) -> wgpu::TextureDescriptor<'static> {
    wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    }
}

/// The textures of one layer, kept from frame to frame.
struct Slot {
    /// The frame last uploaded to them.
    frame: Arc<VideoFrame>,
    textures: Vec<wgpu::Texture>,
    params: wgpu::Buffer,
    group: wgpu::BindGroup,
}

impl Slot {
    /// Whether its textures have the size and format of `frame`'s planes.
    fn fits(&self, frame: &VideoFrame) -> bool {
        let planes = planes(frame);
        self.textures.len() == planes.len()
            && self
                .textures
                .iter()
                .zip(&planes)
                .all(|(t, p)| t.format() == p.0 && t.width() == p.1 && t.height() == p.2)
    }
}

/// The textures `frame` is uploaded to: format, width, height and bytes a texel of each plane.
fn planes(frame: &VideoFrame) -> Vec<(wgpu::TextureFormat, u32, u32, u32)> {
    let (w, h) = (frame.width, frame.height);
    match frame.format {
        PixelFormat::Nv12 => vec![
            (wgpu::TextureFormat::R8Uint, w, h, 1),
            (
                wgpu::TextureFormat::Rg8Uint,
                w.div_ceil(2),
                h.div_ceil(2),
                2,
            ),
        ],
        PixelFormat::Rgba => vec![(wgpu::TextureFormat::Rgba8Uint, w, h, 4)],
    }
}

/// A layer that shows in a frame, before it has a slot: its frame, the bytes of its `Layer`
/// uniform, its blocks to dispatch, across and down, and whether it is blended with the layer
/// drawn before it.
struct Showing<'a> {
    frame: &'a Arc<VideoFrame>,
    params: Vec<u8>,
    blocks: (u32, u32),
    with_previous: bool,
}

/// A frame on the GPU, on its way back.
struct InFlight {
    buffer: usize,
    /// `None` where the backend cannot wait for one submission: the poll waits for all.
    submission: Option<wgpu::SubmissionIndex>,
    mapped: mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
    pts: f64,
}

/// Composes layers on NV12 frames of one size on the GPU, as [`crate::compose::Compositor`]
/// does on the CPU. Frames are submitted and taken back in order; up to [`RING`] at once.
pub(crate) struct GpuCompositor {
    gpu: &'static Gpu,
    width: u32,
    height: u32,
    frame_group: wgpu::BindGroup,
    packed: wgpu::Buffer,
    /// Bytes of an NV12 frame, and of the buffers that hold one: a multiple of 4.
    bytes: usize,
    padded: u64,
    /// Workgroups of the `pack` dispatch, across and down.
    pack_groups: (u32, u32),
    slots: Vec<Slot>,
    /// Frames written to a slot's textures, for the tests.
    #[cfg(test)]
    uploads: usize,
    ring: Vec<wgpu::Buffer>,
    next_buffer: usize,
    in_flight: VecDeque<InFlight>,
    /// The planes below a cross-fade and their bind group, made at the first one (#28): most
    /// renders have none, and they take 6 bytes a pixel.
    kept: Option<wgpu::BindGroup>,
    /// The longest [`GpuCompositor::take`] waits: [`READ_BACK_WAIT`].
    wait: Duration,
}

impl GpuCompositor {
    /// Frames of `width` × `height` (both even) with `background` below every layer, on the
    /// process's GPU. Fails when there is none, or the frame is too large for it.
    pub(crate) fn new(width: u32, height: u32, background: Yuv) -> Result<GpuCompositor, Error> {
        GpuCompositor::on(shared().map_err(Error::Media)?, width, height, background)
    }

    /// [`GpuCompositor::new`] on `gpu`.
    fn on(
        gpu: &'static Gpu,
        width: u32,
        height: u32,
        background: Yuv,
    ) -> Result<GpuCompositor, Error> {
        let device = &gpu.device;
        gpu.capacity
            .frame_fits(width, height)
            .map_err(|why| Error::Media(format!("{why}: use --engine cpu")))?;
        let pixels = u64::from(width) * u64::from(height);
        let limits = device.limits();
        let bytes = (pixels * 3 / 2) as usize;
        let padded = (bytes as u64).div_ceil(4) * 4;
        let words = padded / 4;
        let groups = words.div_ceil(64);
        let across = groups.min(u64::from(limits.max_compute_workgroups_per_dimension));
        let pack_groups = (across as u32, groups.div_ceil(across) as u32);

        let storage = |label: &str, size: u64, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::STORAGE | usage,
                mapped_at_creation: false,
            })
        };
        let luma = storage("luma", pixels * 4, wgpu::BufferUsages::empty());
        let chroma = storage("chroma", pixels * 2, wgpu::BufferUsages::empty());
        let packed = storage("packed", padded, wgpu::BufferUsages::COPY_SRC);
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frame"),
            size: FRAME_UNIFORM,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut values = Vec::with_capacity(FRAME_UNIFORM as usize);
        for v in [width, height, words as u32, pack_groups.0 * 64] {
            values.extend(v.to_le_bytes());
        }
        let Yuv { y, u, v } = background;
        for v in [f32::from(y), f32::from(u), f32::from(v), 0.0] {
            values.extend(v.to_le_bytes());
        }
        gpu.queue.write_buffer(&uniform, 0, &values);
        let frame_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("frame"),
            layout: &gpu.frame_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: luma.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: chroma.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: packed.as_entire_binding(),
                },
            ],
        });
        let ring = (0..RING)
            .map(|_| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("read back"),
                    size: padded,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            })
            .collect();
        Ok(GpuCompositor {
            gpu,
            width,
            height,
            frame_group,
            packed,
            bytes,
            padded,
            pack_groups,
            slots: Vec::new(),
            #[cfg(test)]
            uploads: 0,
            ring,
            next_buffer: 0,
            in_flight: VecDeque::new(),
            kept: None,
            wait: READ_BACK_WAIT,
        })
    }

    /// Whether [`RING`] frames are on the GPU: take one back before submitting another.
    pub(crate) fn full(&self) -> bool {
        self.in_flight.len() >= RING
    }

    /// Frames submitted and not taken back yet.
    #[cfg(test)]
    pub(crate) fn pending(&self) -> usize {
        self.in_flight.len()
    }

    /// Lets go of every layer's textures and the frame last uploaded to them, for a frame that
    /// composes no layers, as the CPU lets go of its images made ready: a photo is held, here
    /// and on the GPU, only while it shows. A frame still on the GPU keeps what it uses (wgpu
    /// holds a submission's resources until it is done).
    pub(crate) fn forget_images(&mut self) {
        self.slots = Vec::new();
    }

    /// How many layer slots it holds, each with its textures.
    #[cfg(test)]
    pub(crate) fn slots_held(&self) -> usize {
        self.slots.len()
    }

    /// Starts composing `layers`, bottom to top, on the background. The frame comes back, in
    /// order, from [`GpuCompositor::take`]. Fails when the ring is full: take one back first.
    pub(crate) fn submit(&mut self, layers: &[(Arc<VideoFrame>, Look)]) -> Result<(), Error> {
        if self.full() {
            return Err(Error::Media(
                "the GPU compositor's ring is full: take a frame back first".into(),
            ));
        }
        let gpu = self.gpu;
        gpu.trouble()?;
        let device = &gpu.device;
        let out_of_memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);

        // Each layer that shows: its frame, its uniform's bytes, its blocks to dispatch, and
        // whether it is blended with the one drawn before it (only while that one shows, as on
        // the CPU).
        let mut shown: Vec<Showing<'_>> = Vec::with_capacity(layers.len());
        let mut previous_shows = false;
        for (frame, look) in layers {
            let map = Mapping::new((frame.width, frame.height), (self.width, self.height), look);
            let Some((left, top, right, bottom)) = map.bounds((self.width, self.height)) else {
                previous_shows = false;
                continue;
            };
            let with_previous = look.with_previous && previous_shows;
            previous_shows = true;
            let first = ((left / 2) as u32, (top / 2) as u32);
            let blocks = (
                (right.div_ceil(2) - left / 2) as u32,
                (bottom.div_ceil(2) - top / 2) as u32,
            );
            let (m, b, k, crop) = map.parts();
            let mut values = Vec::with_capacity(LAYER_UNIFORM as usize);
            let opacity = look.opacity.clamp(0.0, 1.0);
            for v in [
                m[0][0], m[0][1], m[1][0], m[1][1], b[0], b[1], k, opacity, crop[0], crop[1],
                crop[2], crop[3],
            ] {
                values.extend((v as f32).to_le_bytes());
            }
            let kind = u32::from(frame.format == PixelFormat::Rgba);
            for v in [left, top, right, bottom] {
                values.extend((v as u32).to_le_bytes());
            }
            for v in [kind, first.0, first.1, 0] {
                values.extend(v.to_le_bytes());
            }
            shown.push(Showing {
                frame,
                params: values,
                blocks,
                with_previous,
            });
        }
        let frames: Vec<&Arc<VideoFrame>> = shown.iter().map(|s| s.frame).collect();
        let slots = self.place(&frames);
        let mut drawn: Vec<(usize, (u32, u32), bool)> = Vec::with_capacity(shown.len());
        for (layer, slot) in shown.into_iter().zip(slots) {
            self.upload(slot, layer.frame)?;
            gpu.queue
                .write_buffer(&self.slots[slot].params, 0, &layer.params);
            drawn.push((slot, layer.blocks, layer.with_previous));
        }
        if drawn.iter().any(|d| d.2) && self.kept.is_none() {
            let pixels = u64::from(self.width) * u64::from(self.height);
            let storage = |label: &str, size: u64| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size,
                    usage: wgpu::BufferUsages::STORAGE,
                    mapped_at_creation: false,
                })
            };
            let (luma, chroma) = (
                storage("luma kept", pixels * 4),
                storage("chroma kept", pixels * 2),
            );
            self.kept = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("kept"),
                layout: &gpu.kept_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: luma.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: chroma.as_entire_binding(),
                    },
                ],
            }));
        }

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("compose"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("compose"),
                timestamp_writes: None,
            });
            pass.set_bind_group(0, &self.frame_group, &[]);
            pass.set_pipeline(&gpu.clear);
            pass.dispatch_workgroups(
                (self.width / 2).div_ceil(8),
                (self.height / 2).div_ceil(8),
                1,
            );
            let whole = ((self.width / 2).div_ceil(8), (self.height / 2).div_ceil(8));
            for (i, &(slot, (across, down), with_previous)) in drawn.iter().enumerate() {
                // A cross-fade adds what each of its two layers changes against the same planes
                // below them, as `paint` in `compose.rs` does.
                let pairs = drawn.get(i + 1).is_some_and(|next| next.2);
                let kept = self.kept.as_ref();
                if pairs && let Some(kept) = kept {
                    pass.set_bind_group(2, kept, &[]);
                    pass.set_pipeline(&gpu.keep_below);
                    pass.dispatch_workgroups(whole.0, whole.1, 1);
                }
                pass.set_pipeline(&gpu.layer);
                pass.set_bind_group(1, &self.slots[slot].group, &[]);
                pass.dispatch_workgroups(across.div_ceil(8), down.div_ceil(8), 1);
                if pairs && let Some(kept) = kept {
                    pass.set_bind_group(2, kept, &[]);
                    pass.set_pipeline(&gpu.swap_change);
                    pass.dispatch_workgroups(whole.0, whole.1, 1);
                }
                if with_previous && let Some(kept) = kept {
                    pass.set_bind_group(2, kept, &[]);
                    pass.set_pipeline(&gpu.add_change);
                    pass.dispatch_workgroups(whole.0, whole.1, 1);
                }
            }
            pass.set_pipeline(&gpu.pack);
            pass.dispatch_workgroups(self.pack_groups.0, self.pack_groups.1, 1);
        }
        let buffer = self.next_buffer;
        self.next_buffer = (buffer + 1) % RING;
        encoder.copy_buffer_to_buffer(&self.packed, 0, &self.ring[buffer], 0, self.padded);
        let submission = gpu.queue.submit([encoder.finish()]);
        let (mapped_in, mapped) = mpsc::channel();
        self.ring[buffer].map_async(wgpu::MapMode::Read, .., move |result| {
            let _ = mapped_in.send(result);
        });

        let failed = block_on(validation.pop()).or(block_on(out_of_memory.pop()));
        gpu.trouble()?;
        if let Some(e) = failed {
            return Err(Error::Media(format!("the GPU compositor failed: {e}")));
        }
        self.in_flight.push_back(InFlight {
            buffer,
            submission,
            mapped,
            pts: layers.last().map_or(0.0, |l| l.0.pts),
        });
        Ok(())
    }

    /// The oldest frame submitted, waiting for the GPU to finish it: at most [`READ_BACK_WAIT`],
    /// so a GPU that hangs ends the render with an error rather than holding it for good.
    pub(crate) fn take(&mut self) -> Result<VideoFrame, Error> {
        let Some(frame) = self.in_flight.pop_front() else {
            return Err(Error::Media("no frame is on the GPU".into()));
        };
        let gpu = self.gpu;
        gpu.trouble()?;
        let deadline = Instant::now() + self.wait;
        let too_long = || {
            Error::Media(format!(
                "the GPU {} did not finish a frame in {} s",
                gpu.name,
                self.wait.as_secs_f64()
            ))
        };
        let waited = unpanicked(gpu, || {
            gpu.device.poll(wgpu::PollType::Wait {
                submission_index: frame.submission,
                timeout: Some(self.wait),
            })
        })?;
        gpu.trouble()?;
        match waited {
            Ok(_) => {}
            Err(wgpu::PollError::Timeout) => return Err(too_long()),
            Err(e) => {
                return Err(Error::Media(format!(
                    "the GPU {} did not finish a frame: {e}",
                    gpu.name
                )));
            }
        }
        // The map's callback runs in the poll that saw the frame finish.
        let mapped = loop {
            match frame.mapped.try_recv() {
                Ok(result) => break result,
                Err(mpsc::TryRecvError::Empty) => {
                    if Instant::now() >= deadline {
                        return Err(too_long());
                    }
                    unpanicked(gpu, || gpu.device.poll(wgpu::PollType::Poll))?
                        .map_err(|e| Error::Media(format!("the GPU stopped: {e}")))?;
                    gpu.trouble()?;
                    std::thread::yield_now();
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(Error::Media("a frame's read-back was dropped".into()));
                }
            }
        };
        mapped.map_err(|e| Error::Media(format!("cannot read a frame back from the GPU: {e}")))?;
        let buffer = &self.ring[frame.buffer];
        let (luma, chroma) = {
            let view = buffer
                .get_mapped_range(..)
                .map_err(|e| Error::Media(format!("cannot read a frame back from the GPU: {e}")))?;
            let n = self.width as usize * self.height as usize;
            (view[..n].to_vec(), view[n..self.bytes].to_vec())
        };
        buffer.unmap();
        let w = self.width as usize;
        Ok(VideoFrame {
            pts: frame.pts,
            width: self.width,
            height: self.height,
            format: PixelFormat::Nv12,
            planes: vec![
                Plane {
                    data: luma,
                    stride: w,
                },
                Plane {
                    data: chroma,
                    stride: w,
                },
            ],
        })
    }

    /// `layers` composed at once: [`GpuCompositor::submit`], then [`GpuCompositor::take`].
    /// Frames already on the GPU are dropped.
    #[cfg(test)]
    pub(crate) fn compose(
        &mut self,
        layers: &[(Arc<VideoFrame>, Look)],
    ) -> Result<VideoFrame, Error> {
        while self.pending() > 0 {
            self.take()?;
        }
        self.submit(layers)?;
        self.take()
    }

    /// The slot of each of `frames`, a frame's layers bottom to top, matched by what they show
    /// rather than where they are drawn (#140): the slot that holds the frame already, so it is
    /// not uploaded again; else one free with textures of its size and format, written over;
    /// else any one free, its textures made anew; else a new one (`self.slots.len()` and up).
    /// So a lower layer that goes away does not send the layers above it to other slots. The
    /// compositor does not see tracks, and a transition shows two layers of one track, so the
    /// frames are what it keys by.
    fn place(&self, frames: &[&Arc<VideoFrame>]) -> Vec<usize> {
        let mut free = vec![true; self.slots.len()];
        let mut placed: Vec<Option<usize>> = vec![None; frames.len()];
        let mut pick = |placed: &mut Vec<Option<usize>>,
                        fits: &dyn Fn(&Slot, &VideoFrame) -> bool| {
            for (i, frame) in frames.iter().enumerate() {
                if placed[i].is_some() {
                    continue;
                }
                let found = (0..self.slots.len()).find(|&s| free[s] && fits(&self.slots[s], frame));
                if let Some(s) = found {
                    free[s] = false;
                    placed[i] = Some(s);
                }
            }
        };
        pick(&mut placed, &|slot, frame| {
            std::ptr::eq(Arc::as_ptr(&slot.frame), frame)
        });
        pick(&mut placed, &|slot, frame| slot.fits(frame));
        pick(&mut placed, &|_, _| true);
        let mut next = self.slots.len();
        placed
            .into_iter()
            .map(|p| {
                p.unwrap_or_else(|| {
                    next += 1;
                    next - 1
                })
            })
            .collect()
    }

    /// Puts `frame` in slot `slot`'s textures, unless it is the frame already there, making the
    /// textures anew when its size or format changed.
    fn upload(&mut self, slot: usize, frame: &Arc<VideoFrame>) -> Result<(), Error> {
        let gpu = self.gpu;
        let (w, h) = (frame.width, frame.height);
        gpu.capacity
            .picture_fits(w, h)
            .map_err(|why| Error::Media(format!("{why}: use --engine cpu")))?;
        let planes = planes(frame);
        if let Some(s) = self.slots.get(slot)
            && Arc::ptr_eq(&s.frame, frame)
        {
            return Ok(());
        }
        let same_shape = self.slots.get(slot).is_some_and(|s| s.fits(frame));
        if !same_shape {
            let textures: Vec<wgpu::Texture> = planes
                .iter()
                .map(|&(format, w, h, _)| {
                    gpu.device.create_texture(&texture_descriptor(format, w, h))
                })
                .collect();
            let views: Vec<wgpu::TextureView> = textures
                .iter()
                .map(|t| t.create_view(&Default::default()))
                .collect();
            let params = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("layer"),
                size: LAYER_UNIFORM,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("layer"),
                layout: &gpu.layer_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: params.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&views[0]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(
                            views.get(1).unwrap_or(&gpu.blank),
                        ),
                    },
                ],
            });
            let made = Slot {
                frame: Arc::clone(frame),
                textures,
                params,
                group,
            };
            if slot < self.slots.len() {
                self.slots[slot] = made;
            } else {
                self.slots.push(made);
            }
        }
        #[cfg(test)]
        {
            self.uploads += 1;
        }
        let s = &mut self.slots[slot];
        s.frame = Arc::clone(frame);
        for ((texture, &(_, w, h, bytes)), plane) in
            s.textures.iter().zip(&planes).zip(&frame.planes)
        {
            let row = (w * bytes) as usize;
            let needed = plane.stride * (h as usize - 1) + row;
            if plane.stride < row || plane.data.len() < needed {
                return Err(Error::Media(format!(
                    "a decoded {}×{} frame is shorter than its size says",
                    frame.width, frame.height
                )));
            }
            gpu.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &plane.data[..needed],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(plane.stride as u32),
                    rows_per_image: Some(h),
                },
                wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::compose::{Compositor, Layer, framer_places_exactly};
    use tandemcut_media::Framing;

    /// The PSNR the GPU's frames must reach against the CPU's, on every plane (D3).
    pub(crate) const PSNR: f64 = 40.0;

    /// The GPU compositor's frames for these tests, or `None` with a note when this computer
    /// has no GPU adapter.
    pub(crate) fn gpu_or_skip(width: u32, height: u32, background: Yuv) -> Option<GpuCompositor> {
        has_gpu_or_skip().then(|| GpuCompositor::new(width, height, background).unwrap())
    }

    /// Whether this computer has a GPU adapter; a note when it has none. With
    /// `TANDEMCUT_GPU_TESTS=require` (as CI sets it where it installs a GPU driver), none fails
    /// the test instead, so the GPU tests cannot pass there by skipping.
    pub(crate) fn has_gpu_or_skip() -> bool {
        match shared() {
            Ok(_) => true,
            Err(why) if std::env::var("TANDEMCUT_GPU_TESTS").as_deref() == Ok("require") => {
                panic!("TANDEMCUT_GPU_TESTS=require, but {why}")
            }
            Err(why) => {
                eprintln!("skipped: {why}");
                false
            }
        }
    }

    /// PSNR of `b` against `a`, in dB, for each plane: infinite when they are the same.
    pub(crate) fn psnr(a: &VideoFrame, b: &VideoFrame) -> Vec<f64> {
        assert_eq!((a.width, a.height), (b.width, b.height));
        let (w, h) = (a.width as usize, a.height as usize);
        // Bytes of each row, and rows, of the luma plane and the chroma plane.
        [(w, h), (w, h / 2)]
            .iter()
            .enumerate()
            .map(|(i, &(row, rows))| {
                let (p, q) = (&a.planes[i], &b.planes[i]);
                let mut sum = 0.0;
                for y in 0..rows {
                    for x in 0..row {
                        let d = f64::from(p.data[y * p.stride + x])
                            - f64::from(q.data[y * q.stride + x]);
                        sum += d * d;
                    }
                }
                let mse = sum / (row * rows) as f64;
                10.0 * (255.0 * 255.0 / mse).log10()
            })
            .collect()
    }

    /// How close the tests hold the GPU's frames to the CPU's. D3's contract is [`PSNR`], but
    /// real shader bugs stay above it: premultiplying after mixing is up to 13 code values off
    /// at alpha edges, a chroma ramp at luma scale is 41.8 dB, `floor` in place of rounding
    /// 51.1 dB. Metal is 57 dB at worst and never more than 1 off; these leave a little room
    /// for other drivers' `f32` rounding and catch all three.
    pub(crate) const TEST_PSNR: f64 = 55.0;
    /// See [`TEST_PSNR`]: the most code values a GPU sample may be from the CPU's.
    pub(crate) const MOST_OFF: u8 = 2;

    /// The largest difference between `a` and `b` for each plane, in code values.
    pub(crate) fn most_off(a: &VideoFrame, b: &VideoFrame) -> Vec<u8> {
        assert_eq!((a.width, a.height), (b.width, b.height));
        let (w, h) = (a.width as usize, a.height as usize);
        [(w, h), (w, h / 2)]
            .iter()
            .enumerate()
            .map(|(i, &(row, rows))| {
                let (p, q) = (&a.planes[i], &b.planes[i]);
                (0..rows)
                    .flat_map(|y| (0..row).map(move |x| (y, x)))
                    .map(|(y, x)| p.data[y * p.stride + x].abs_diff(q.data[y * q.stride + x]))
                    .max()
                    .unwrap_or(0)
            })
            .collect()
    }

    /// Checks the GPU's frame against the CPU's, plane by plane: [`TEST_PSNR`], well above D3's
    /// [`PSNR`], and no sample more than [`MOST_OFF`] away.
    pub(crate) fn assert_close(cpu: &VideoFrame, gpu: &VideoFrame, what: &str) {
        const { assert!(TEST_PSNR >= PSNR) };
        let planes = ["luma", "chroma"];
        for ((plane, db), off) in planes.iter().zip(psnr(cpu, gpu)).zip(most_off(cpu, gpu)) {
            assert!(
                db >= TEST_PSNR,
                "{what}: {plane} PSNR {db:.1} dB, under {TEST_PSNR} dB (D3's contract is {PSNR} dB)"
            );
            assert!(
                off <= MOST_OFF,
                "{what}: a {plane} sample is {off} off the CPU's, more than {MOST_OFF} ({db:.1} dB)"
            );
        }
    }

    /// An NV12 frame whose luma and chroma change at every sample, with sharp steps, so a shift
    /// by half a sample or a wrong edge shows.
    fn nv12(width: u32, height: u32, seed: u32) -> VideoFrame {
        let (w, h) = (width as usize, height as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let luma = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let ramp = (x * 180 / w + y * 40 / h) as u32;
                let step = if (x / 7 + y / 5 + seed as usize).is_multiple_of(3) {
                    30
                } else {
                    0
                };
                (16 + (ramp + step + seed * 13) % 220) as u8
            })
            .collect();
        let chroma = (0..cw * ch)
            .flat_map(|i| {
                let (x, y) = (i % cw, i / cw);
                [
                    (40 + (x * 170 / cw + seed as usize * 7) % 180) as u8,
                    (220 - (y * 150 / ch + x % 9 * 3) % 190) as u8,
                ]
            })
            .collect();
        VideoFrame {
            pts: 0.0,
            width,
            height,
            format: PixelFormat::Nv12,
            planes: vec![
                Plane {
                    data: luma,
                    stride: w,
                },
                Plane {
                    data: chroma,
                    stride: cw * 2,
                },
            ],
        }
    }

    /// An RGBA image with colour and alpha that change across it, fully clear and fully opaque
    /// parts included, in rows padded past their width as a decoder may pad them.
    fn rgba(width: u32, height: u32) -> VideoFrame {
        let (w, h) = (width as usize, height as usize);
        let stride = w * 4 + 12;
        let mut data = vec![0; stride * h];
        for y in 0..h {
            for x in 0..w {
                let a = match (x * 4 / w, y * 3 / h) {
                    (0, _) => 0,
                    (3, _) | (_, 2) => 255,
                    _ => (x * 255 / w) as u8,
                };
                let at = y * stride + x * 4;
                data[at..at + 4].copy_from_slice(&[
                    (x * 255 / w) as u8,
                    (y * 255 / h) as u8,
                    ((x + y) * 3 % 256) as u8,
                    a,
                ]);
            }
        }
        VideoFrame {
            pts: 0.0,
            width,
            height,
            format: PixelFormat::Rgba,
            planes: vec![Plane { data, stride }],
        }
    }

    fn look(framing: Framing) -> Look {
        Look::plain(framing)
    }

    /// A frame's layers, bottom to top.
    type Layers = Vec<(Arc<VideoFrame>, Look)>;

    /// `layers` composed by both engines on a `width` × `height` frame.
    fn both(
        gpu: &mut GpuCompositor,
        width: u32,
        height: u32,
        background: Yuv,
        layers: &[(Arc<VideoFrame>, Look)],
    ) -> (VideoFrame, VideoFrame) {
        let drawn: Vec<Layer<'_>> = layers
            .iter()
            .map(|(frame, look)| Layer { frame, look: *look })
            .collect();
        let cpu = Compositor::new(width, height, background).compose(&drawn);
        (cpu, gpu.compose(layers).unwrap())
    }

    #[test]
    fn the_gpu_shaders_compile_for_every_backend_wgpu_checks_here() {
        // Without a GPU too: naga, wgpu's own compiler, parses and validates them, and writes
        // them as SPIR-V, as the Vulkan backend would.
        let module = naga::front::wgsl::parse_str(include_str!("compose.wgsl"))
            .unwrap_or_else(|e| panic!("{}", e.emit_to_string(include_str!("compose.wgsl"))));
        let info = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("{e:?}"));
        naga::back::spv::write_vec(&module, &info, &Default::default(), None).unwrap();
        let entries: Vec<&str> = module
            .entry_points
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(
            entries,
            [
                "clear",
                "compose_layer",
                "keep_below",
                "swap_change",
                "add_change",
                "pack"
            ]
        );
    }

    #[test]
    fn the_gpu_compositor_drives_wgpu_as_it_allows_on_the_noop_backend() {
        // wgpu's noop backend runs nothing but checks every call as a real device does: the
        // layouts against the shaders, the buffers' uses, the copies and the mapping. It reads
        // back what its buffers held, zeros.
        let gpu = noop();
        let (w, h) = (34, 18);
        let mut compositor = GpuCompositor::on(gpu, w, h, Yuv::from_rgb(1, 2, 3)).unwrap();
        let video = Arc::new(nv12(21, 13, 0));
        let image = Arc::new(rgba(9, 7));
        for i in 0..2 * RING {
            if compositor.full() {
                compositor.take().unwrap();
            }
            let turned = Look {
                rotation: 30.0 * i as f64,
                scale: 0.5,
                ..look(Framing::Fit)
            };
            let layers = match i % 3 {
                0 => vec![(Arc::clone(&video), look(Framing::Fill))],
                1 => vec![
                    (Arc::clone(&video), look(Framing::Fill)),
                    (Arc::clone(&image), turned),
                ],
                _ => vec![(Arc::new(nv12(21, 13, 1)), turned)],
            };
            compositor.submit(&layers).unwrap();
        }
        // Letting the slots go with frames still on the GPU: they keep what they use, and the
        // image is held nowhere else; the next frame makes its slots anew.
        assert!(compositor.pending() > 0);
        assert_eq!(compositor.slots_held(), 2);
        compositor.forget_images();
        assert_eq!(compositor.slots_held(), 0);
        assert_eq!(Arc::strong_count(&image), 1);
        compositor.take().unwrap();
        compositor
            .submit(&[
                (Arc::clone(&video), look(Framing::Fill)),
                (Arc::clone(&image), look(Framing::Fit)),
            ])
            .unwrap();
        assert_eq!(compositor.slots_held(), 2);
        while compositor.pending() > 0 {
            let frame = compositor.take().unwrap();
            assert_eq!((frame.width, frame.height), (w, h));
            assert_eq!(frame.planes[0].data.len(), (w * h) as usize);
            assert_eq!(frame.planes[1].data.len(), (w * h / 2) as usize);
        }
        // A cross-fade: its planes kept between the two layers, made at the first one.
        let fading = |opacity: f64, with_previous: bool| Look {
            opacity,
            with_previous,
            ..look(Framing::Fill)
        };
        for _ in 0..2 {
            let frame = compositor
                .compose(&[
                    (Arc::clone(&video), fading(0.4, false)),
                    (Arc::clone(&image), fading(0.6, true)),
                ])
                .unwrap();
            assert_eq!(frame.planes[0].data.len(), (w * h) as usize);
        }
        // Too large for a texture of the device: refused, not a panic.
        let limits = gpu.device.limits();
        let huge = VideoFrame {
            width: limits.max_texture_dimension_2d + 2,
            ..nv12(2, 2, 0)
        };
        let error = compositor
            .submit(&[(Arc::new(huge), look(Framing::Fill))])
            .unwrap_err();
        assert!(error.to_string().contains("--engine cpu"), "{error}");
    }

    /// A GPU on wgpu's noop backend, for the tests that need no frame's values.
    fn noop() -> &'static Gpu {
        let (device, queue) = wgpu::Device::noop(&wgpu::DeviceDescriptor::default());
        Box::leak(Box::new(Gpu::on(device, queue, "noop".into())))
    }

    #[test]
    fn an_error_outside_the_scopes_ends_the_render_with_an_error_not_a_panic() {
        let gpu = noop();
        let mut compositor = GpuCompositor::on(gpu, 16, 8, Yuv::from_rgb(0, 0, 0)).unwrap();
        let layers = [(Arc::new(nv12(16, 8, 0)), look(Framing::Fill))];
        compositor.compose(&layers).unwrap();
        // A write at an offset wgpu refuses, outside any error scope: wgpu's own handler would
        // panic here. The next frame fails with it, once.
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 16,
            usage: wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        gpu.queue.write_buffer(&buffer, 3, &[0; 4]);
        let error = compositor.submit(&layers).unwrap_err().to_string();
        assert!(error.starts_with("the GPU noop failed: "), "{error}");
        compositor.compose(&layers).unwrap();
        // A frame on the GPU when the device is lost does not come back, and nothing after it.
        compositor.submit(&layers).unwrap();
        gpu.device.destroy();
        let error = compositor.take().unwrap_err().to_string();
        assert_eq!(
            error, "the GPU noop was lost: the device was destroyed",
            "{error}"
        );
        let error = compositor.submit(&layers).unwrap_err().to_string();
        assert!(error.starts_with("the GPU noop was lost"), "{error}");
    }

    #[test]
    fn a_panic_in_a_poll_ends_the_render_with_an_error_naming_the_gpu() {
        // What wgpu 31 does when a wait finds the device lost on Vulkan or DX12.
        let gpu = noop();
        let error = unpanicked(gpu, || -> () {
            panic!("Error in Device::poll: Parent device is lost\n\nCaused by:\n  lost")
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains(&format!("the GPU {} ", gpu.name)), "{error}");
        assert!(!error.contains('\n'), "{error}");
        assert_eq!(unpanicked(gpu, || 7).unwrap(), 7);
    }

    #[test]
    fn wgpu_error_text_goes_on_one_line() {
        assert_eq!(
            one_line("Validation Error\n\nCaused by:\n  In a set_pipeline command\n"),
            "Validation Error Caused by: In a set_pipeline command"
        );
    }

    #[test]
    fn a_frame_the_gpu_does_not_finish_in_time_is_an_error() {
        let mut compositor = GpuCompositor::on(noop(), 16, 8, Yuv::from_rgb(0, 0, 0)).unwrap();
        compositor.wait = Duration::from_millis(50);
        compositor
            .submit(&[(Arc::new(nv12(16, 8, 0)), look(Framing::Fill))])
            .unwrap();
        // A read-back that never comes, as from a GPU that hangs.
        let (_held, never) = mpsc::channel();
        compositor.in_flight[0].mapped = never;
        let started = Instant::now();
        let error = compositor.take().unwrap_err().to_string();
        assert_eq!(error, "the GPU noop did not finish a frame in 0.05 s");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_layer_keeps_its_textures_when_a_layer_below_it_goes() {
        let mut compositor = GpuCompositor::on(noop(), 34, 18, Yuv::from_rgb(0, 0, 0)).unwrap();
        let video = Arc::new(nv12(21, 13, 0));
        let logo = Arc::new(rgba(9, 7));
        let badge = Arc::new(rgba(5, 3));
        let fit = look(Framing::Fit);
        let all = [
            (Arc::clone(&video), fit),
            (Arc::clone(&logo), fit),
            (Arc::clone(&badge), fit),
        ];
        compositor.compose(&all).unwrap();
        assert_eq!((compositor.uploads, compositor.slots_held()), (3, 3));
        // The video goes: the two images above it stay in their slots, not uploaded again (by
        // draw position, both would move down a slot and be uploaded anew).
        compositor
            .compose(&[(Arc::clone(&logo), fit), (Arc::clone(&badge), fit)])
            .unwrap();
        assert_eq!((compositor.uploads, compositor.slots_held()), (3, 3));
        // A new video frame takes the free slot of its size: written, with no new slot.
        compositor
            .compose(&[
                (Arc::new(nv12(21, 13, 1)), fit),
                (Arc::clone(&logo), fit),
                (Arc::clone(&badge), fit),
            ])
            .unwrap();
        assert_eq!((compositor.uploads, compositor.slots_held()), (4, 3));
        // The same image on two layers: one slot holds it, the other is written.
        compositor
            .compose(&[(Arc::clone(&logo), fit), (Arc::clone(&logo), fit)])
            .unwrap();
        assert_eq!((compositor.uploads, compositor.slots_held()), (5, 3));
    }

    #[test]
    fn gpu_golden_frames_match_the_cpu_reference() {
        let (w, h) = (320, 180);
        let background = Yuv::from_rgb(0x33, 0x44, 0x55);
        let video = Arc::new(nv12(w, h, 1));
        let wide = Arc::new(nv12(213, 97, 2));
        let tall = Arc::new(nv12(90, 161, 3));
        let image = Arc::new(rgba(120, 75));
        let tiny = Arc::new(rgba(3, 2));
        // Lone plain frames the framer would move (D3, "Fast path"), so the render composes them
        // on either engine: a phone clip held upright, a 4:3 clip filled, an odd size.
        let portrait = Arc::new(nv12(180, 320, 4));
        let four_three = Arc::new(nv12(240, 180, 5));
        let odd = Arc::new(nv12(179, 99, 6));
        for (source, framing) in [
            (&portrait, Framing::Fill),
            (&portrait, Framing::Fit),
            (&four_three, Framing::Fill),
            (&odd, Framing::Fill),
        ] {
            let size = (source.width, source.height);
            assert!(!framer_places_exactly(size, (w, h), framing), "{size:?}");
        }
        let Some(mut gpu) = gpu_or_skip(w, h, background) else {
            return;
        };
        let cases: Vec<(&str, Layers)> = vec![
            ("background alone", vec![]),
            (
                "a video of the frame's size",
                vec![(Arc::clone(&video), look(Framing::Fill))],
            ),
            (
                "odd-sized video filled",
                vec![(Arc::clone(&wide), look(Framing::Fill))],
            ),
            (
                "odd-sized video fitted",
                vec![(Arc::clone(&tall), look(Framing::Fit))],
            ),
            (
                "a portrait video filled",
                vec![(Arc::clone(&portrait), look(Framing::Fill))],
            ),
            (
                "a portrait video fitted",
                vec![(Arc::clone(&portrait), look(Framing::Fit))],
            ),
            (
                "a 4:3 video filled",
                vec![(Arc::clone(&four_three), look(Framing::Fill))],
            ),
            (
                "an odd-sized video filled, and fitted over it at half opacity",
                vec![
                    (Arc::clone(&odd), look(Framing::Fill)),
                    (
                        Arc::clone(&odd),
                        Look {
                            opacity: 0.5,
                            ..look(Framing::Fit)
                        },
                    ),
                ],
            ),
            (
                "half opacity over a video",
                vec![
                    (Arc::clone(&video), look(Framing::Fill)),
                    (
                        Arc::clone(&wide),
                        Look {
                            opacity: 0.5,
                            ..look(Framing::Fit)
                        },
                    ),
                ],
            ),
            (
                "a cross-fade of a fitted video into an image, over a video below both",
                vec![
                    (Arc::clone(&video), look(Framing::Fill)),
                    (
                        Arc::clone(&tall),
                        Look {
                            opacity: 0.6,
                            ..look(Framing::Fit)
                        },
                    ),
                    (
                        Arc::clone(&image),
                        Look {
                            opacity: 0.4,
                            with_previous: true,
                            scale: 0.8,
                            rotation: 12.0,
                            ..look(Framing::Fit)
                        },
                    ),
                ],
            ),
            (
                "a cross-fade from a video outside the frame: a fade-in over the video below",
                vec![
                    (Arc::clone(&video), look(Framing::Fill)),
                    (
                        Arc::clone(&wide),
                        Look {
                            x: 5.0,
                            opacity: 0.5,
                            ..look(Framing::Fill)
                        },
                    ),
                    (
                        Arc::clone(&tall),
                        Look {
                            opacity: 0.5,
                            with_previous: true,
                            ..look(Framing::Fit)
                        },
                    ),
                ],
            ),
            (
                "moved on whole pixels, past the edge",
                vec![(
                    Arc::clone(&video),
                    Look {
                        x: 0.25,
                        y: 0.8,
                        ..look(Framing::Fill)
                    },
                )],
            ),
            (
                "scaled, moved and turned",
                vec![
                    (Arc::clone(&video), look(Framing::Fill)),
                    (
                        Arc::clone(&tall),
                        Look {
                            scale: 0.7,
                            x: 0.3,
                            y: 0.55,
                            rotation: 23.0,
                            opacity: 0.9,
                            ..look(Framing::Fit)
                        },
                    ),
                ],
            ),
            (
                "an image's own alpha, turned a quarter",
                vec![
                    (Arc::clone(&wide), look(Framing::Fill)),
                    (
                        Arc::clone(&image),
                        Look {
                            rotation: 90.0,
                            scale: 0.8,
                            ..look(Framing::Fit)
                        },
                    ),
                ],
            ),
            (
                "an image enlarged from a few pixels, at three quarters",
                vec![(
                    Arc::clone(&tiny),
                    Look {
                        opacity: 0.75,
                        ..look(Framing::Fill)
                    },
                )],
            ),
            (
                "four layers, small and big, bottom to top",
                vec![
                    (Arc::clone(&image), look(Framing::Fill)),
                    (
                        Arc::clone(&video),
                        Look {
                            scale: 0.5,
                            x: 0.7,
                            y: 0.3,
                            rotation: -30.0,
                            ..look(Framing::Fill)
                        },
                    ),
                    (
                        Arc::clone(&tiny),
                        Look {
                            scale: 0.2,
                            x: 0.1,
                            y: 0.9,
                            ..look(Framing::Fit)
                        },
                    ),
                    (
                        Arc::clone(&image),
                        Look {
                            scale: 1.6,
                            rotation: 180.0,
                            opacity: 0.4,
                            ..look(Framing::Fit)
                        },
                    ),
                ],
            ),
            (
                "off the frame",
                vec![(
                    Arc::clone(&image),
                    Look {
                        x: 3.0,
                        ..look(Framing::Fit)
                    },
                )],
            ),
        ];
        for (what, layers) in &cases {
            let (cpu, gpu_frame) = both(&mut gpu, w, h, background, layers);
            assert_close(&cpu, &gpu_frame, what);
        }
    }

    #[test]
    fn gpu_frames_of_an_odd_shape_at_a_large_size_match_the_cpu_reference() {
        // 1080p, and a narrow frame whose chroma rows are not a multiple of four bytes.
        for (w, h, background) in [
            (1920, 1080, Yuv::from_rgb(0, 0, 0)),
            (34, 18, Yuv::from_rgb(200, 30, 90)),
        ] {
            let Some(mut gpu) = gpu_or_skip(w, h, background) else {
                return;
            };
            let layers = vec![
                (Arc::new(nv12(1280, 720, 4)), look(Framing::Fill)),
                (
                    Arc::new(rgba(400, 300)),
                    Look {
                        scale: 0.45,
                        x: 0.62,
                        y: 0.41,
                        rotation: 7.5,
                        opacity: 0.85,
                        ..look(Framing::Fit)
                    },
                ),
            ];
            let (cpu, gpu_frame) = both(&mut gpu, w, h, background, &layers);
            assert_close(&cpu, &gpu_frame, &format!("{w}×{h}"));
        }
    }

    #[test]
    fn gpu_frames_come_back_in_order_through_the_ring() {
        let (w, h) = (64, 48);
        let background = Yuv::from_rgb(10, 20, 30);
        let Some(mut gpu) = gpu_or_skip(w, h, background) else {
            return;
        };
        // More frames than the ring holds, each different, some layers kept from the last frame.
        let image = Arc::new(rgba(40, 30));
        let pictures: Vec<Layers> = (0..2 * RING as u32 + 1)
            .map(|i| {
                vec![
                    (Arc::new(nv12(w, h, i)), look(Framing::Fill)),
                    (
                        Arc::clone(&image),
                        Look {
                            rotation: f64::from(i) * 10.0,
                            ..look(Framing::Fit)
                        },
                    ),
                ]
            })
            .collect();
        let mut back = Vec::new();
        for layers in &pictures {
            if gpu.full() {
                back.push(gpu.take().unwrap());
            }
            gpu.submit(layers).unwrap();
        }
        assert_eq!(gpu.pending(), RING);
        while gpu.pending() > 0 {
            back.push(gpu.take().unwrap());
        }
        assert_eq!(back.len(), pictures.len());
        for (i, (frame, layers)) in back.iter().zip(&pictures).enumerate() {
            let drawn: Vec<Layer<'_>> = layers
                .iter()
                .map(|(frame, look)| Layer { frame, look: *look })
                .collect();
            let cpu = Compositor::new(w, h, background).compose(&drawn);
            assert_close(&cpu, frame, &format!("frame {i}"));
        }
    }
}
