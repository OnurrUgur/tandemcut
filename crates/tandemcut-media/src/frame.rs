//! Placing a picture on a frame of another size and shape (#12): the CPU path's scaling, through
//! swscale.

use ffmpeg::format::Pixel;
use ffmpeg::software::scaling;

use crate::{Error, PixelFormat, Plane, VideoFrame, ffmpeg};

/// How a picture covers a frame of another shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    /// Covers the whole frame; the edges that stick out are cut off, as much on each side.
    Fill,
    /// Shows the whole picture, as large as fits, centred; the rest is the background.
    Fit,
}

/// A colour as NV12 stores it: luma, then the two chroma values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Yuv {
    pub y: u8,
    pub u: u8,
    pub v: u8,
}

impl Yuv {
    /// `(r, g, b)` (0 to 255) in BT.709, limited range: what the MP4 writer tags its video as.
    pub fn from_rgb(r: u8, g: u8, b: u8) -> Yuv {
        let [r, g, b] = [r, g, b].map(|c| f64::from(c) / 255.0);
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let u = (b - y) / 1.8556;
        let v = (r - y) / 1.5748;
        let byte = |x: f64| x.round().clamp(0.0, 255.0) as u8;
        Yuv {
            y: byte(16.0 + 219.0 * y),
            u: byte(128.0 + 224.0 * u),
            v: byte(128.0 + 224.0 * v),
        }
    }
}

/// Puts NV12 pictures on NV12 frames of one size. Keeps its swscale context while the pictures
/// keep their size.
pub struct Framer {
    width: u32,
    height: u32,
    background: Yuv,
    scaler: Option<Scaler>,
}

struct Scaler {
    /// Size of the part of the picture that is scaled, and the size it is scaled to.
    from: (u32, u32),
    to: (u32, u32),
    context: scaling::Context,
}

/// Where a picture goes on the frame: the part of it that is shown, and where that lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    /// Shown part of the picture: left, top, width, height. All even.
    pub crop: (u32, u32, u32, u32),
    /// Where it lands on the frame: left, top, width, height. All even.
    pub target: (u32, u32, u32, u32),
}

impl Framer {
    /// Frames of `width` × `height` (both even), with `background` where no picture is.
    pub fn new(width: u32, height: u32, background: Yuv) -> Result<Framer, Error> {
        if width == 0 || height == 0 || width % 2 == 1 || height % 2 == 1 {
            return Err(Error::Media(format!(
                "the frame size must be even, not {width}×{height}"
            )));
        }
        Ok(Framer {
            width,
            height,
            background,
            scaler: None,
        })
    }

    /// A frame of the background colour only.
    pub fn blank(&self) -> VideoFrame {
        let (w, h) = (self.width as usize, self.height as usize);
        let Yuv { y, u, v } = self.background;
        let chroma = [u, v].repeat(w / 2 * (h / 2));
        VideoFrame {
            pts: 0.0,
            width: self.width,
            height: self.height,
            format: PixelFormat::Nv12,
            planes: vec![
                Plane {
                    data: vec![y; w * h],
                    stride: w,
                },
                Plane {
                    data: chroma,
                    stride: w,
                },
            ],
        }
    }

    /// Where [`Framer::place`] puts a `from`-sized picture on a `to`-sized frame with
    /// `framing`, rounded to even pixels. The layered render checks its own rule against it, to
    /// use the framer only where the two agree (#22).
    pub fn placement(from: (u32, u32), to: (u32, u32), framing: Framing) -> Placement {
        placement(from, to, framing)
    }

    /// `picture` (NV12) placed on a frame, as `framing` says. Its `pts` is kept.
    pub fn place(&mut self, picture: &VideoFrame, framing: Framing) -> Result<VideoFrame, Error> {
        if picture.format != PixelFormat::Nv12 {
            return Err(Error::Media("the framer takes NV12 pictures".into()));
        }
        let p = placement(
            (picture.width, picture.height),
            (self.width, self.height),
            framing,
        );
        let (_, _, cw, ch) = p.crop;
        let (tx, ty, tw, th) = p.target;
        let shown = if (cw, ch) == (tw, th) {
            crop(picture, p.crop)
        } else {
            self.scale(picture, p.crop, (tw, th))?
        };
        let mut frame = if p.target == (0, 0, self.width, self.height) {
            shown
        } else {
            let mut frame = self.blank();
            paste(&mut frame, &shown, (tx, ty));
            frame
        };
        frame.pts = picture.pts;
        Ok(frame)
    }

    /// The `crop` part of `picture`, scaled to `to`.
    fn scale(
        &mut self,
        picture: &VideoFrame,
        crop: (u32, u32, u32, u32),
        to: (u32, u32),
    ) -> Result<VideoFrame, Error> {
        let from = (crop.2, crop.3);
        if self
            .scaler
            .as_ref()
            .is_none_or(|s| s.from != from || s.to != to)
        {
            let context = scaling::Context::get(
                Pixel::NV12,
                from.0,
                from.1,
                Pixel::NV12,
                to.0,
                to.1,
                scaling::Flags::BICUBIC | scaling::Flags::ACCURATE_RND,
            )?;
            self.scaler = Some(Scaler { from, to, context });
        }
        let scaler = self.scaler.as_mut().expect("made above");
        let part = crop_into_ffmpeg(picture, crop);
        let mut out = ffmpeg::frame::Video::new(Pixel::NV12, to.0, to.1);
        scaler.context.run(&part, &mut out)?;
        Ok(from_ffmpeg(&out, picture.pts))
    }
}

/// Where a `from`-sized picture goes on a `to`-sized frame.
fn placement(from: (u32, u32), to: (u32, u32), framing: Framing) -> Placement {
    let (pw, ph) = (f64::from(from.0), f64::from(from.1));
    let (fw, fh) = (f64::from(to.0), f64::from(to.1));
    let even = |x: f64| ((x / 2.0).round() as u32 * 2).max(2);
    match framing {
        Framing::Fill => {
            // The largest part of the picture with the frame's shape.
            let scale = (fw / pw).max(fh / ph);
            let (cw, ch) = (even(fw / scale).min(from.0), even(fh / scale).min(from.1));
            let (cw, ch) = (cw - cw % 2, ch - ch % 2);
            let cx = (from.0 - cw) / 2 / 2 * 2;
            let cy = (from.1 - ch) / 2 / 2 * 2;
            Placement {
                crop: (cx, cy, cw, ch),
                target: (0, 0, to.0, to.1),
            }
        }
        Framing::Fit => {
            let scale = (fw / pw).min(fh / ph);
            let (tw, th) = (even(pw * scale).min(to.0), even(ph * scale).min(to.1));
            let tx = (to.0 - tw) / 2 / 2 * 2;
            let ty = (to.1 - th) / 2 / 2 * 2;
            Placement {
                crop: (0, 0, from.0 - from.0 % 2, from.1 - from.1 % 2),
                target: (tx, ty, tw, th),
            }
        }
    }
}

/// The `(x, y, w, h)` part of an NV12 picture (`x`, `y` even).
fn crop(picture: &VideoFrame, (x, y, w, h): (u32, u32, u32, u32)) -> VideoFrame {
    let (x, y, w, h) = (x as usize, y as usize, w as usize, h as usize);
    let luma = &picture.planes[0];
    let chroma = &picture.planes[1];
    let mut planes = vec![
        Plane {
            data: Vec::with_capacity(w * h),
            stride: w,
        },
        Plane {
            data: Vec::with_capacity(w * h / 2),
            stride: w,
        },
    ];
    for r in y..y + h {
        planes[0]
            .data
            .extend_from_slice(&luma.data[r * luma.stride + x..][..w]);
    }
    for r in y / 2..(y + h) / 2 {
        planes[1]
            .data
            .extend_from_slice(&chroma.data[r * chroma.stride + x..][..w]);
    }
    VideoFrame {
        pts: picture.pts,
        width: w as u32,
        height: h as u32,
        format: PixelFormat::Nv12,
        planes,
    }
}

/// The `(x, y, w, h)` part of an NV12 picture, in an FFmpeg frame.
fn crop_into_ffmpeg(
    picture: &VideoFrame,
    (x, y, w, h): (u32, u32, u32, u32),
) -> ffmpeg::frame::Video {
    let mut frame = ffmpeg::frame::Video::new(Pixel::NV12, w, h);
    let (x, y, w, h) = (x as usize, y as usize, w as usize, h as usize);
    for (i, rows) in [(0, y..y + h), (1, y / 2..(y + h) / 2)] {
        let plane = &picture.planes[i];
        let stride = frame.stride(i);
        let data = frame.data_mut(i);
        for (out, r) in rows.enumerate() {
            data[out * stride..][..w].copy_from_slice(&plane.data[r * plane.stride + x..][..w]);
        }
    }
    frame
}

/// An FFmpeg NV12 frame as a [`VideoFrame`], rows packed.
fn from_ffmpeg(frame: &ffmpeg::frame::Video, pts: f64) -> VideoFrame {
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let planes = [(0, h), (1, h / 2)]
        .into_iter()
        .map(|(i, rows)| {
            let stride = frame.stride(i);
            let data = frame.data(i);
            let mut out = Vec::with_capacity(w * rows);
            for r in 0..rows {
                out.extend_from_slice(&data[r * stride..][..w]);
            }
            Plane {
                data: out,
                stride: w,
            }
        })
        .collect();
    VideoFrame {
        pts,
        width: w as u32,
        height: h as u32,
        format: PixelFormat::Nv12,
        planes,
    }
}

/// Copies `picture` onto `frame` with its top left corner at `(x, y)` (both even).
fn paste(frame: &mut VideoFrame, picture: &VideoFrame, (x, y): (u32, u32)) {
    let (x, y) = (x as usize, y as usize);
    let w = picture.width as usize;
    for (i, top) in [(0, y), (1, y / 2)] {
        let rows = if i == 0 {
            picture.height as usize
        } else {
            picture.height as usize / 2
        };
        let from = &picture.planes[i];
        let to = &mut frame.planes[i];
        for r in 0..rows {
            to.data[(top + r) * to.stride + x..][..w]
                .copy_from_slice(&from.data[r * from.stride..][..w]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_cuts_the_edges_that_stick_out() {
        // 4:3 into 16:9: the top and bottom go.
        let p = placement((640, 480), (1920, 1080), Framing::Fill);
        assert_eq!(p.crop, (0, 60, 640, 360));
        assert_eq!(p.target, (0, 0, 1920, 1080));
        // Vertical into horizontal: a band from the middle.
        let p = placement((1080, 1920), (1920, 1080), Framing::Fill);
        assert_eq!(p.crop, (0, 656, 1080, 608));
        // Same shape: all of it.
        let p = placement((3840, 2160), (1920, 1080), Framing::Fill);
        assert_eq!(p.crop, (0, 0, 3840, 2160));
    }

    #[test]
    fn fit_shows_all_of_the_picture_with_bars() {
        let p = placement((1080, 1920), (1920, 1080), Framing::Fit);
        assert_eq!(p.crop, (0, 0, 1080, 1920));
        assert_eq!(p.target, (656, 0, 608, 1080));
        let p = placement((1920, 1080), (1920, 1080), Framing::Fit);
        assert_eq!(p.target, (0, 0, 1920, 1080));
    }

    #[test]
    fn colours_become_bt709_limited_range() {
        assert_eq!(
            Yuv::from_rgb(0, 0, 0),
            Yuv {
                y: 16,
                u: 128,
                v: 128
            }
        );
        assert_eq!(
            Yuv::from_rgb(255, 255, 255),
            Yuv {
                y: 235,
                u: 128,
                v: 128
            }
        );
        // BT.709 red: Y 63, Cb 102, Cr 240.
        assert_eq!(
            Yuv::from_rgb(255, 0, 0),
            Yuv {
                y: 63,
                u: 102,
                v: 240
            }
        );
    }

    #[test]
    fn a_picture_is_placed_scaled_and_cropped() {
        let mut framer = Framer::new(8, 4, Yuv::from_rgb(0, 0, 0)).unwrap();
        // 8×8, left half dark, right half light: filled into 8×4, the middle rows show.
        let mut picture = Framer::new(8, 8, Yuv::from_rgb(0, 0, 0)).unwrap().blank();
        for r in 0..8 {
            for c in 4..8 {
                picture.planes[0].data[r * 8 + c] = 200;
            }
        }
        let frame = framer.place(&picture, Framing::Fill).unwrap();
        assert_eq!((frame.width, frame.height), (8, 4));
        assert_eq!(frame.planes[0].data[0], 16);
        assert_eq!(frame.planes[0].data[7], 200);
        // Fit into 16×4: scaled to 4×4, centred, with background around it.
        let mut framer = Framer::new(16, 4, Yuv::from_rgb(255, 255, 255)).unwrap();
        let frame = framer.place(&picture, Framing::Fit).unwrap();
        assert_eq!((frame.width, frame.height), (16, 4));
        assert_eq!(frame.planes[0].data[0], 235);
        assert_eq!(frame.planes[0].data[15], 235);
        assert!(frame.planes[0].data[6] < 60, "{}", frame.planes[0].data[6]);
        assert!(frame.planes[0].data[9] > 150, "{}", frame.planes[0].data[9]);
    }
}
