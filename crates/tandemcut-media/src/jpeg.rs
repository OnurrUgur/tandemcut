//! Still pictures as JPEG (#18): what `tandemcut frame` writes, so an agent can look at one frame
//! of the edit without a render. FFmpeg's own MJPEG encoder (LGPL) makes the file.

use ffmpeg::format::Pixel;
use ffmpeg::{Rational, codec, encoder, frame};

use crate::{Error, PixelFormat, VideoFrame, ffmpeg};

/// The JPEG quantizer, 2 (best) to 31: 3 keeps text and edges sharp at about a tenth of the
/// raw size.
const QUALITY: i32 = 3;

/// `picture` (NV12, BT.709 limited range, as the render composes it) as the bytes of a JPEG
/// file. JPEG is BT.601 full range, as every viewer reads it: the colours are converted.
pub fn encode_jpeg(picture: &VideoFrame) -> Result<Vec<u8>, Error> {
    crate::init()?;
    let (width, height) = (picture.width, picture.height);
    if picture.format != PixelFormat::Nv12 || width % 2 == 1 || height % 2 == 1 || width == 0 {
        return Err(Error::Media(format!(
            "a JPEG is made from NV12 of even size, not {:?} at {width}×{height}",
            picture.format
        )));
    }
    let mjpeg = encoder::find(codec::Id::MJPEG)
        .ok_or_else(|| Error::Media("this FFmpeg has no MJPEG encoder".into()))?;
    let mut context = codec::Context::new_with_codec(mjpeg).encoder().video()?;
    context.set_width(width);
    context.set_height(height);
    // The JPEG flavour of 4:2:0: full range, which the encoder takes without asking for
    // unofficial settings.
    context.set_format(Pixel::YUVJ420P);
    context.set_color_range(ffmpeg::color::Range::JPEG);
    context.set_colorspace(ffmpeg::color::Space::BT470BG);
    context.set_time_base(Rational::new(1, 25));
    // One quantizer for the whole picture: rate control has nothing to aim at in one frame.
    context.set_qmin(QUALITY);
    context.set_qmax(QUALITY);
    let mut encoder = context.open_as(mjpeg)?;

    let mut frame = frame::Video::new(Pixel::YUVJ420P, width, height);
    to_jpeg_colours(picture, &mut frame);
    frame.set_color_range(ffmpeg::color::Range::JPEG);
    frame.set_color_space(ffmpeg::color::Space::BT470BG);
    frame.set_pts(Some(0));
    encoder.send_frame(&frame)?;
    encoder.send_eof()?;
    let mut bytes = Vec::new();
    let mut packet = ffmpeg::Packet::empty();
    loop {
        match encoder.receive_packet(&mut packet) {
            Ok(()) => bytes.extend_from_slice(packet.data().unwrap_or_default()),
            Err(ffmpeg::Error::Eof) => break,
            Err(e) => return Err(e.into()),
        }
    }
    if bytes.is_empty() {
        return Err(Error::Media("the JPEG encoder gave nothing".into()));
    }
    Ok(bytes)
}

/// Fills `out` (YUVJ420P) with `picture` (NV12): each pixel to RGB through BT.709 limited range,
/// then to BT.601 full range; each chroma sample from the mean RGB of its four pixels.
fn to_jpeg_colours(picture: &VideoFrame, out: &mut frame::Video) {
    let (w, h) = (picture.width as usize, picture.height as usize);
    let (luma, chroma) = (&picture.planes[0], &picture.planes[1]);
    let rgb_at = |x: usize, y: usize| {
        let c = (y / 2) * chroma.stride + (x / 2) * 2;
        rgb_709(
            luma.data[y * luma.stride + x],
            chroma.data[c],
            chroma.data[c + 1],
        )
    };
    let y_stride = out.stride(0);
    let y_plane = out.data_mut(0);
    for y in 0..h {
        for x in 0..w {
            let [r, g, b] = rgb_at(x, y);
            y_plane[y * y_stride + x] = byte(0.299 * r + 0.587 * g + 0.114 * b);
        }
    }
    let (u_stride, v_stride) = (out.stride(1), out.stride(2));
    let mut u = vec![0u8; (w / 2) * (h / 2)];
    let mut v = vec![0u8; (w / 2) * (h / 2)];
    for cy in 0..h / 2 {
        for cx in 0..w / 2 {
            let mut sum = [0.0f32; 3];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let p = rgb_at(cx * 2 + dx, cy * 2 + dy);
                for i in 0..3 {
                    sum[i] += p[i] / 4.0;
                }
            }
            let [r, g, b] = sum;
            u[cy * (w / 2) + cx] = byte(128.0 - 0.168_736 * r - 0.331_264 * g + 0.5 * b);
            v[cy * (w / 2) + cx] = byte(128.0 + 0.5 * r - 0.418_688 * g - 0.081_312 * b);
        }
    }
    for (plane, stride, samples) in [(1, u_stride, &u), (2, v_stride, &v)] {
        let data = out.data_mut(plane);
        for row in 0..h / 2 {
            data[row * stride..][..w / 2].copy_from_slice(&samples[row * (w / 2)..][..w / 2]);
        }
    }
}

/// An NV12 sample (BT.709, limited range) as RGB from 0 to 255.
fn rgb_709(y: u8, u: u8, v: u8) -> [f32; 3] {
    let y = (f32::from(y) - 16.0) * 255.0 / 219.0;
    let u = (f32::from(u) - 128.0) * 255.0 / 224.0;
    let v = (f32::from(v) - 128.0) * 255.0 / 224.0;
    [
        (y + 1.5748 * v).clamp(0.0, 255.0),
        (y - 0.187_324 * u - 0.468_124 * v).clamp(0.0, 255.0),
        (y + 1.8556 * u).clamp(0.0, 255.0),
    ]
}

fn byte(x: f32) -> u8 {
    x.round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Framer, Yuv};

    #[test]
    fn colours_come_back_as_the_rgb_they_were() {
        for rgb in [
            [0, 0, 0],
            [255, 255, 255],
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [51, 102, 153],
        ] {
            let Yuv { y, u, v } = Yuv::from_rgb(rgb[0], rgb[1], rgb[2]);
            let back = rgb_709(y, u, v).map(byte);
            for i in 0..3 {
                assert!(
                    back[i].abs_diff(rgb[i]) <= 2,
                    "{rgb:?} came back as {back:?}"
                );
            }
        }
    }

    #[test]
    fn a_frame_becomes_a_jpeg_of_its_size_and_colour() {
        let framer = Framer::new(64, 32, Yuv::from_rgb(51, 102, 153)).unwrap();
        let bytes = encode_jpeg(&framer.blank()).unwrap();
        assert_eq!(&bytes[..3], &[0xFF, 0xD8, 0xFF], "the JPEG start marker");
        assert_eq!(
            &bytes[bytes.len() - 2..],
            &[0xFF, 0xD9],
            "the JPEG end marker"
        );

        // Decoded again, the picture is the same size and colour.
        let dir = std::env::temp_dir().join(format!("tandemcut-jpeg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("blank.jpg");
        std::fs::write(&path, &bytes).unwrap();
        let options = crate::VideoOptions {
            format: PixelFormat::Rgba,
            threads: 1,
            hardware: crate::Hardware::Off,
        };
        let mut decoder = crate::VideoDecoder::open(&path, options).unwrap();
        let picture = decoder.next_frame().unwrap().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((picture.width, picture.height), (64, 32));
        let px = &picture.planes[0].data[(16 * picture.planes[0].stride) + 32 * 4..][..3];
        for (got, want) in px.iter().zip([51u8, 102, 153]) {
            assert!(got.abs_diff(want) <= 3, "{px:?}");
        }
    }
}
