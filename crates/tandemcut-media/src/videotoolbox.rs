//! VideoToolbox, Apple's hardware video decoder, through FFmpeg (#10). `ffmpeg-next` has no API
//! for hardware decoding, so this module makes the few FFmpeg calls itself, and one `sysctl` read,
//! and needs `unsafe`. It, `log.rs` and `demux.rs` are the only places in the crate that do.
#![allow(unsafe_code)]

use std::ffi::{c_char, c_int, c_void};
use std::ptr;
use std::sync::{Once, OnceLock};

use ffmpeg::ffi;
use ffmpeg_next as ffmpeg;

const DEVICE: ffi::AVHWDeviceType = ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX;

/// Sets an unopened decoder `context` up to decode on VideoToolbox. False when FFmpeg has no
/// VideoToolbox decoder for the codec, the device does not open, or this Mac is a virtual machine
/// and the codec is not HEVC: the caller decodes in software.
///
/// A codec FFmpeg can send to VideoToolbox may still be refused once the stream's profile, size
/// or pixel format is known. FFmpeg then decodes in software in the same context, and the frames
/// do not come out as [`is_hardware`]; the caller checks that.
pub(crate) fn attach(context: &mut ffmpeg::codec::Context) -> bool {
    let Some(codec) = ffmpeg::decoder::find(context.id()) else {
        return false;
    };
    if !has_videotoolbox(codec) {
        return false;
    }
    if context.id() != ffmpeg::codec::Id::HEVC && in_a_virtual_machine() {
        static SAID: Once = Once::new();
        SAID.call_once(|| {
            tracing::info!(
                "this Mac is a virtual machine, where VideoToolbox gives H.264 wrong colours (#85): \
                 only HEVC decodes on VideoToolbox here, everything else in software"
            );
        });
        return false;
    }
    let mut device: *mut ffi::AVBufferRef = ptr::null_mut();
    // SAFETY: `device` is a valid place for the new reference, which FFmpeg sets only on success.
    let r = unsafe {
        ffi::av_hwdevice_ctx_create(&mut device, DEVICE, ptr::null(), ptr::null_mut(), 0)
    };
    if r < 0 || device.is_null() {
        tracing::debug!(
            "VideoToolbox device does not open ({})",
            ffmpeg::Error::from(r)
        );
        return false;
    }
    // SAFETY: the context is not opened yet, so setting its device is allowed. It takes over
    // the reference and frees it with the context. Nothing set it before.
    unsafe { (*context.as_mut_ptr()).hw_device_ctx = device };
    true
}

unsafe extern "C" {
    /// From libSystem: reads a kernel value by name.
    fn sysctlbyname(
        name: *const c_char,
        old: *mut c_void,
        old_size: *mut usize,
        new: *mut c_void,
        new_size: usize,
    ) -> c_int;
}

/// Whether this Mac is a virtual machine (`kern.hv_vmm_present`), as CI's hosted runner is. There,
/// VideoToolbox decodes H.264 with wrong chroma: up to 89 off, from the first frame on, with the
/// luma right. HEVC was checked and is right.
fn in_a_virtual_machine() -> bool {
    static VIRTUAL: OnceLock<bool> = OnceLock::new();
    *VIRTUAL.get_or_init(|| {
        let mut value: c_int = 0;
        let mut size = std::mem::size_of::<c_int>();
        // SAFETY: the name is a C string; `value` has room for the `size` bytes the call may
        // write, and nothing is set.
        let r = unsafe {
            sysctlbyname(
                c"kern.hv_vmm_present".as_ptr(),
                (&raw mut value).cast(),
                &mut size,
                ptr::null_mut(),
                0,
            )
        };
        r == 0 && value != 0
    })
}

/// Whether FFmpeg can decode `codec` on a VideoToolbox device.
fn has_videotoolbox(codec: ffmpeg::Codec) -> bool {
    (0..)
        .map_while(|i| {
            // SAFETY: `codec` is a valid decoder; FFmpeg returns null past the last
            // configuration and otherwise a pointer to a static one.
            unsafe { ffi::avcodec_get_hw_config(codec.as_ptr(), i).as_ref() }
        })
        .any(|config| {
            config.device_type == DEVICE
                && config.methods & ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32 != 0
        })
}

/// Whether `frame` is a VideoToolbox picture, still in video memory.
pub(crate) fn is_hardware(frame: &ffmpeg::frame::Video) -> bool {
    frame.format() == ffmpeg::format::Pixel::VIDEOTOOLBOX
}

/// Copies a VideoToolbox picture into memory (NV12 for 8-bit 4:2:0 video, P010 for 10-bit),
/// keeping its times and color properties.
pub(crate) fn download(
    frame: &ffmpeg::frame::Video,
) -> Result<ffmpeg::frame::Video, ffmpeg::Error> {
    let mut out = ffmpeg::frame::Video::empty();
    // SAFETY: both frames are valid. `out` is empty, so the transfer allocates its planes.
    let r = unsafe { ffi::av_hwframe_transfer_data(out.as_mut_ptr(), frame.as_ptr(), 0) };
    if r < 0 {
        return Err(ffmpeg::Error::from(r));
    }
    if frame.color_range() == ffmpeg::color::Range::JPEG
        && let Some(planar) = full_range_planar(&out)
    {
        out = planar;
    }
    // SAFETY: both frames are valid; this copies times and properties, not pictures.
    let r = unsafe { ffi::av_frame_copy_props(out.as_mut_ptr(), frame.as_ptr()) };
    if r < 0 {
        return Err(ffmpeg::Error::from(r));
    }
    Ok(out)
}

/// VideoToolbox hands out 8-bit full-range video (0 to 255, common from phones) as NV12, NV16 or
/// NV24 marked full range. swscale reads the range from the format alone and has no full-range NV
/// format, so the picture moves into `yuvj420p`, `yuvj422p` or `yuvj444p`: what the software path
/// reads full range as. `None` for other formats.
fn full_range_planar(frame: &ffmpeg::frame::Video) -> Option<ffmpeg::frame::Video> {
    use ffmpeg::format::Pixel;
    let planar = match frame.format() {
        Pixel::NV12 => Pixel::YUVJ420P,
        Pixel::NV16 => Pixel::YUVJ422P,
        Pixel::NV24 => Pixel::YUVJ444P,
        _ => return None,
    };
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let mut out = ffmpeg::frame::Video::new(planar, w as u32, h as u32);
    let (from, to) = (frame.stride(0), out.stride(0));
    let luma = out.data_mut(0);
    for y in 0..h {
        luma[y * to..][..w].copy_from_slice(&frame.data(0)[y * from..][..w]);
    }
    // NV planes interleave U and V; split them.
    let (cw, ch) = (out.plane_width(1) as usize, out.plane_height(1) as usize);
    let from = frame.stride(1);
    for (plane, offset) in [(1, 0), (2, 1)] {
        let to = out.stride(plane);
        let chroma = out.data_mut(plane);
        for y in 0..ch {
            let uv = &frame.data(1)[y * from..][..cw * 2];
            for (x, c) in chroma[y * to..][..cw].iter_mut().enumerate() {
                *c = uv[2 * x + offset];
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The FFmpeg this crate runs with can send H.264 and HEVC to VideoToolbox: for the release
    /// build, `scripts/build-ffmpeg-lgpl.sh` enables it (a probe test checks the script).
    /// Agrees with the `sysctl` command, which says 1 in a virtual machine and 0 on a real Mac.
    #[test]
    fn knows_a_virtual_machine() {
        let out = std::process::Command::new("sysctl")
            .args(["-n", "kern.hv_vmm_present"])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).trim() == "1";
        assert_eq!(in_a_virtual_machine(), said);
    }

    #[test]
    fn the_linked_ffmpeg_decodes_h264_and_hevc_on_videotoolbox() {
        crate::init().unwrap();
        for id in [ffmpeg::codec::Id::H264, ffmpeg::codec::Id::HEVC] {
            let codec = ffmpeg::decoder::find(id).expect("a decoder");
            assert!(has_videotoolbox(codec), "no VideoToolbox for {id:?}");
        }
    }
}
