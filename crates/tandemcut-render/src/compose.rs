//! Layered composition on the CPU (#22): every picture track at once, bottom to top, each placed
//! by its framing and transform and blended by its opacity and its own alpha. It is the reference
//! the GPU compositor must match (D3), so the rule is exact:
//!
//! - **Colour.** Work in BT.709 Y'CbCr, limited range: the output's own code values (0 to 255),
//!   held as `f32`. A video frame comes as NV12 already in limited range (the decoder turns a
//!   full-range source into it) and is used as it is, as the single-clip path always did. An image
//!   comes as RGBA, full-range R'G'B', and is turned into Y'CbCr with the BT.709 matrix after it is
//!   sampled. Y'CbCr is an affine map of R'G'B', so blending here is the same as blending in
//!   gamma-encoded BT.709 R'G'B': no linear light.
//! - **Where.** Luma is composed at the centre of each output pixel, chroma at the centre of each
//!   2 × 2 block (the output's 4:2:0 samples), each from its own sample of every layer there.
//! - **Placement.** Framing gives the part of the source shown and its size on the frame: `fill`
//!   takes the largest part of the frame's shape from the middle and covers the frame, `fit` takes
//!   all of the picture, as large as fits. The transform then scales that by `scale` about its
//!   centre, turns it clockwise by `rotation` degrees, and puts its centre at `x`, `y` (0 to 1 of
//!   the frame's width and height).
//! - **Sampling.** Bilinear, clamped to the edge of the source picture. An NV12 frame's luma plane
//!   is sampled at the source point, its half-size chroma plane at half the point (chroma sited at
//!   the centre of its 2 × 2 block, as a GPU samples a half-size texture with the same normalised
//!   coordinates). An RGBA image's texels are premultiplied by their alpha before they are mixed.
//! - **Edges.** Outside the part shown a layer is transparent. Its coverage ramps from 0 to 1 over
//!   one sample of the plane being composed, centred on the edge: `clamp(d + 0.5, 0, 1)` across
//!   each pair of edges, with `d` the distance inside in samples, multiplied. A layer on whole
//!   pixels has a hard edge.
//! - **Blend.** Premultiplied "over", bottom to top, on the background colour:
//!   `out = f · layer + (1 − f · alpha) · out`, with `f` = coverage × opacity, `alpha` the image's
//!   own (1 for video) and `layer` premultiplied by it. Then each value is rounded to the nearest
//!   code value and clamped to 0 to 255.

use tandemcut_core::Clip;
use tandemcut_media::{Framing, PixelFormat, Plane, VideoFrame, Yuv};

/// How a clip's picture is placed and blended: its framing, transform and opacity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Look {
    pub(crate) framing: Framing,
    /// 1 is the size framing gives.
    pub(crate) scale: f64,
    /// Centre of the picture, 0 to 1 of the frame's width and height.
    pub(crate) x: f64,
    pub(crate) y: f64,
    /// Degrees, clockwise.
    pub(crate) rotation: f64,
    /// 0 to 1.
    pub(crate) opacity: f64,
}

impl Look {
    /// `framing` with no transform, fully opaque.
    #[cfg(test)]
    pub(crate) fn plain(framing: Framing) -> Look {
        Look {
            framing,
            scale: 1.0,
            x: 0.5,
            y: 0.5,
            rotation: 0.0,
            opacity: 1.0,
        }
    }

    /// `clip`'s transform and opacity, on `framing`.
    pub(crate) fn of(clip: &Clip, framing: Framing) -> Look {
        let t = clip.transform.as_ref();
        Look {
            framing,
            scale: t.and_then(|t| t.scale).unwrap_or(1.0),
            x: t.and_then(|t| t.x).unwrap_or(0.5),
            y: t.and_then(|t| t.y).unwrap_or(0.5),
            rotation: t.and_then(|t| t.rotation).unwrap_or(0.0),
            opacity: clip.opacity(),
        }
    }

    /// No transform (or one that changes nothing) and opacity 1: framing alone places it.
    pub(crate) fn is_plain(&self) -> bool {
        self.scale == 1.0
            && self.x == 0.5
            && self.y == 0.5
            && self.rotation.rem_euclid(360.0) == 0.0
            && self.opacity >= 1.0
    }

    /// Whether an opaque picture (a video) with this look covers the whole frame whatever its
    /// size: plain and `fill`. What is below it then never shows.
    pub(crate) fn covers(&self) -> bool {
        self.is_plain() && self.framing == Framing::Fill
    }

    /// Whether it can show at all.
    pub(crate) fn is_visible(&self) -> bool {
        self.opacity > 0.0 && self.scale > 0.0 && self.scale.is_finite()
    }
}

/// `(sin, cos)` of a clockwise turn by `degrees`, exact for quarter turns.
fn sin_cos(degrees: f64) -> (f64, f64) {
    let turn = degrees.rem_euclid(360.0);
    if turn == 0.0 {
        (0.0, 1.0)
    } else if turn == 90.0 {
        (1.0, 0.0)
    } else if turn == 180.0 {
        (0.0, -1.0)
    } else if turn == 270.0 {
        (-1.0, 0.0)
    } else {
        turn.to_radians().sin_cos()
    }
}

/// Where a layer's picture lands: maps points of the output (in output pixels, `(0, 0)` the
/// top-left corner of the frame) to points of the source (in source pixels, likewise).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Mapping {
    /// The part of the source shown: left, top, right, bottom.
    crop: [f64; 4],
    /// Output pixels per source pixel.
    k: f64,
    /// Source point = `m` · output point + `b`.
    m: [[f64; 2]; 2],
    b: [f64; 2],
    /// The corners of the part shown, on the output.
    corners: [[f64; 2]; 4],
}

impl Mapping {
    /// A `source`-sized picture on a `frame`-sized output, as `look` places it.
    pub(crate) fn new(source: (u32, u32), frame: (u32, u32), look: &Look) -> Mapping {
        let (pw, ph) = (f64::from(source.0.max(1)), f64::from(source.1.max(1)));
        let (fw, fh) = (f64::from(frame.0), f64::from(frame.1));
        let (k0, crop) = match look.framing {
            Framing::Fill => {
                let k = (fw / pw).max(fh / ph);
                let (cw, ch) = ((fw / k).min(pw), (fh / k).min(ph));
                (
                    k,
                    [
                        (pw - cw) / 2.0,
                        (ph - ch) / 2.0,
                        (pw + cw) / 2.0,
                        (ph + ch) / 2.0,
                    ],
                )
            }
            Framing::Fit => ((fw / pw).min(fh / ph), [0.0, 0.0, pw, ph]),
        };
        let k = k0 * look.scale;
        let (sin, cos) = sin_cos(look.rotation);
        let centre = [look.x * fw, look.y * fh];
        let middle = [(crop[0] + crop[2]) / 2.0, (crop[1] + crop[3]) / 2.0];
        // Back from the output: take the centre off, turn counterclockwise, divide by the scale.
        let m = [[cos / k, sin / k], [-sin / k, cos / k]];
        let b = [
            middle[0] - m[0][0] * centre[0] - m[0][1] * centre[1],
            middle[1] - m[1][0] * centre[0] - m[1][1] * centre[1],
        ];
        let corner = |u: f64, v: f64| {
            let (dx, dy) = ((u - middle[0]) * k, (v - middle[1]) * k);
            [
                centre[0] + cos * dx - sin * dy,
                centre[1] + sin * dx + cos * dy,
            ]
        };
        Mapping {
            crop,
            k,
            m,
            b,
            corners: [
                corner(crop[0], crop[1]),
                corner(crop[2], crop[1]),
                corner(crop[0], crop[3]),
                corner(crop[2], crop[3]),
            ],
        }
    }

    /// The source point shown at output point `(x, y)`.
    pub(crate) fn source(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.m[0][0] * x + self.m[0][1] * y + self.b[0],
            self.m[1][0] * x + self.m[1][1] * y + self.b[1],
        )
    }

    /// How much of the layer covers the sample at source point `(u, v)`, for a plane with
    /// `per_pixel` samples per output pixel across (1 for luma, ½ for chroma).
    pub(crate) fn coverage(&self, u: f64, v: f64, per_pixel: f64) -> f64 {
        let [left, top, right, bottom] = self.crop;
        let scale = self.k * per_pixel;
        let ramp = |d: f64| (d * scale + 0.5).clamp(0.0, 1.0);
        ramp((u - left).min(right - u)) * ramp((v - top).min(bottom - v))
    }

    /// For a layer at its own size, unturned, on whole pixels: how many pixels its source is
    /// shifted from the output, `source = output + shift`. Every sample then falls on a texel's
    /// centre, where a bilinear sample is that texel alone, so it can be read directly.
    fn shift(&self) -> Option<(i64, i64)> {
        let whole = |b: f64| b.fract() == 0.0 && b.abs() < 1e9;
        (self.m == [[1.0, 0.0], [0.0, 1.0]] && whole(self.b[0]) && whole(self.b[1]))
            .then(|| (self.b[0] as i64, self.b[1] as i64))
    }

    /// The mapping as the GPU compositor takes it: `m`, `b`, output pixels per source pixel,
    /// and the part of the source shown.
    pub(crate) fn parts(&self) -> ([[f64; 2]; 2], [f64; 2], f64, [f64; 4]) {
        (self.m, self.b, self.k, self.crop)
    }

    /// The output pixels the layer may touch, as `(left, top, right, bottom)`, right and bottom
    /// left out; `None` when it is off the frame.
    pub(crate) fn bounds(&self, frame: (u32, u32)) -> Option<(usize, usize, usize, usize)> {
        let (mut x0, mut y0) = (f64::INFINITY, f64::INFINITY);
        let (mut x1, mut y1) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        for [x, y] in self.corners {
            (x0, x1, y0, y1) = (x0.min(x), x1.max(x), y0.min(y), y1.max(y));
        }
        let clamp = |v: f64, most: u32| (v.max(0.0).min(f64::from(most))) as usize;
        // A pixel past the edge still takes part of the ramp.
        let (left, right) = (
            clamp((x0 - 1.0).floor(), frame.0),
            clamp((x1 + 1.0).ceil(), frame.0),
        );
        let (top, bottom) = (
            clamp((y0 - 1.0).floor(), frame.1),
            clamp((y1 + 1.0).ceil(), frame.1),
        );
        (left < right && top < bottom).then_some((left, top, right, bottom))
    }
}

/// Bilinear sample of the `N` bytes per sample of a plane of `w` × `h` samples, at `(x, y)` in
/// samples with their centres on whole numbers, clamped to the edge.
#[inline]
fn bilinear<const N: usize>(plane: &Plane, w: usize, h: usize, x: f64, y: f64) -> [f64; N] {
    let at = |i: usize, j: usize| -> [f64; N] {
        let s = &plane.data[j * plane.stride + i * N..][..N];
        std::array::from_fn(|c| f64::from(s[c]))
    };
    mix(w, h, x, y, at)
}

/// Bilinear sample of an RGBA plane premultiplied by its alpha: `[r, g, b, a]` from 0 to 1.
#[inline]
fn bilinear_premultiplied(plane: &Plane, w: usize, h: usize, x: f64, y: f64) -> [f64; 4] {
    let at = |i: usize, j: usize| -> [f64; 4] {
        let s = &plane.data[j * plane.stride + i * 4..][..4];
        let a = f64::from(s[3]) / 255.0;
        let premultiply = a / 255.0;
        [
            f64::from(s[0]) * premultiply,
            f64::from(s[1]) * premultiply,
            f64::from(s[2]) * premultiply,
            a,
        ]
    };
    mix(w, h, x, y, at)
}

/// The bilinear mix of the four samples around `(x, y)`, read by `at`, clamped to the edge.
/// A point clamped into the plane first takes the same samples with the same weights, and its
/// whole part is then a plain cast: no `floor`, which is a library call on many targets.
#[inline(always)]
fn mix<const N: usize>(
    w: usize,
    h: usize,
    x: f64,
    y: f64,
    at: impl Fn(usize, usize) -> [f64; N],
) -> [f64; N] {
    let (x, y) = (x.clamp(0.0, (w - 1) as f64), y.clamp(0.0, (h - 1) as f64));
    let (i0, j0) = (x as usize, y as usize);
    let (tx, ty) = (x - i0 as f64, y - j0 as f64);
    let (i1, j1) = ((i0 + 1).min(w - 1), (j0 + 1).min(h - 1));
    let (a, b, c, d) = (at(i0, j0), at(i1, j0), at(i0, j1), at(i1, j1));
    std::array::from_fn(|k| {
        let top = a[k] + (b[k] - a[k]) * tx;
        let bottom = c[k] + (d[k] - c[k]) * tx;
        top + (bottom - top) * ty
    })
}

/// Premultiplied BT.709 limited-range Y'CbCr code values of premultiplied full-range R'G'B'
/// (0 to 1) with alpha `a`: `[Y, Cb, Cr]`, as [`Yuv::from_rgb`] gives them for an opaque colour,
/// before rounding.
pub(crate) fn ycbcr_premultiplied([r, g, b, a]: [f64; 4]) -> [f64; 3] {
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    [
        16.0 * a + 219.0 * y,
        128.0 * a + 224.0 * (b - y) / 1.8556,
        128.0 * a + 224.0 * (r - y) / 1.5748,
    ]
}

/// One layer to compose: a decoded frame (NV12 video or RGBA image) and how it is placed.
pub(crate) struct Layer<'a> {
    pub(crate) frame: &'a VideoFrame,
    pub(crate) look: Look,
}

/// Composes layers on NV12 frames of one size. Keeps its working planes between frames.
pub(crate) struct Compositor {
    width: u32,
    height: u32,
    background: Yuv,
    luma: Vec<f32>,
    /// Cb and Cr, side by side, at half size.
    chroma: Vec<f32>,
}

impl Compositor {
    /// Frames of `width` × `height` (both even) with `background` below every layer.
    pub(crate) fn new(width: u32, height: u32, background: Yuv) -> Compositor {
        Compositor {
            width,
            height,
            background,
            luma: Vec::new(),
            chroma: Vec::new(),
        }
    }

    /// `layers`, bottom to top, on the background.
    pub(crate) fn compose(&mut self, layers: &[Layer<'_>]) -> VideoFrame {
        let (w, h) = (self.width as usize, self.height as usize);
        let (cw, ch) = (w / 2, h / 2);
        let Yuv { y, u, v } = self.background;
        self.luma.clear();
        self.luma.resize(w * h, f32::from(y));
        self.chroma.clear();
        self.chroma
            .extend([f32::from(u), f32::from(v)].repeat(cw * ch));
        for layer in layers {
            self.draw(layer);
        }
        // Rounded half up, as `round` rounds a positive number, and clamped to 0 to 255 by the
        // saturating cast.
        let byte = |v: &f32| (v + 0.5) as u8;
        VideoFrame {
            pts: layers.last().map_or(0.0, |l| l.frame.pts),
            width: self.width,
            height: self.height,
            format: PixelFormat::Nv12,
            planes: vec![
                Plane {
                    data: self.luma.iter().map(byte).collect(),
                    stride: w,
                },
                Plane {
                    data: self.chroma.iter().map(byte).collect(),
                    stride: w,
                },
            ],
        }
    }

    fn draw(&mut self, layer: &Layer<'_>) {
        let frame = layer.frame;
        let size = (self.width, self.height);
        let map = Mapping::new((frame.width, frame.height), size, &layer.look);
        let Some((left, top, right, bottom)) = map.bounds(size) else {
            return;
        };
        let opacity = layer.look.opacity.clamp(0.0, 1.0);
        let (pw, ph) = (frame.width as usize, frame.height as usize);
        let (cw, chh) = (pw.div_ceil(2), ph.div_ceil(2));
        let w = self.width as usize;
        // A video on whole pixels reads its texels directly: the bilinear sample, faster.
        let shift = match frame.format {
            PixelFormat::Nv12 => map.shift(),
            PixelFormat::Rgba => None,
        };
        let chroma_shift = shift.filter(|(dx, dy)| dx % 2 == 0 && dy % 2 == 0);
        let texel = |at: i64, most: usize| at.clamp(0, most as i64 - 1) as usize;

        // Luma, at each pixel's centre.
        let plane = &frame.planes[0];
        for y in top..bottom {
            for x in left..right {
                let (u, v) = map.source(x as f64 + 0.5, y as f64 + 0.5);
                let f = map.coverage(u, v, 1.0) * opacity;
                if f <= 0.0 {
                    continue;
                }
                let (value, alpha) = match (frame.format, shift) {
                    (PixelFormat::Nv12, Some((dx, dy))) => {
                        let (i, j) = (texel(x as i64 + dx, pw), texel(y as i64 + dy, ph));
                        (f64::from(plane.data[j * plane.stride + i]), 1.0)
                    }
                    (PixelFormat::Nv12, None) => {
                        let [y] = bilinear::<1>(plane, pw, ph, u - 0.5, v - 0.5);
                        (y, 1.0)
                    }
                    (PixelFormat::Rgba, _) => {
                        let rgba = bilinear_premultiplied(plane, pw, ph, u - 0.5, v - 0.5);
                        (ycbcr_premultiplied(rgba)[0], rgba[3])
                    }
                };
                blend(&mut self.luma[y * w + x], value, f, alpha);
            }
        }

        // Chroma, at the centre of each 2 × 2 block.
        let half = w / 2;
        for j in top / 2..bottom.div_ceil(2).min(self.height as usize / 2) {
            for i in left / 2..right.div_ceil(2).min(half) {
                let (u, v) = map.source((2 * i + 1) as f64, (2 * j + 1) as f64);
                let f = map.coverage(u, v, 0.5) * opacity;
                if f <= 0.0 {
                    continue;
                }
                let ([cb, cr], alpha) = match (frame.format, chroma_shift) {
                    (PixelFormat::Nv12, Some((dx, dy))) => {
                        let chroma = &frame.planes[1];
                        let (ci, cj) =
                            (texel(i as i64 + dx / 2, cw), texel(j as i64 + dy / 2, chh));
                        let at = cj * chroma.stride + 2 * ci;
                        (
                            [f64::from(chroma.data[at]), f64::from(chroma.data[at + 1])],
                            1.0,
                        )
                    }
                    (PixelFormat::Nv12, None) => (
                        bilinear::<2>(&frame.planes[1], cw, chh, u / 2.0 - 0.5, v / 2.0 - 0.5),
                        1.0,
                    ),
                    (PixelFormat::Rgba, _) => {
                        let rgba = bilinear_premultiplied(plane, pw, ph, u - 0.5, v - 0.5);
                        let [_, cb, cr] = ycbcr_premultiplied(rgba);
                        ([cb, cr], rgba[3])
                    }
                };
                let out = &mut self.chroma[2 * (j * half + i)..][..2];
                blend(&mut out[0], cb, f, alpha);
                blend(&mut out[1], cr, f, alpha);
            }
        }
    }
}

/// Premultiplied "over": `value` (premultiplied by `alpha`) at `f` (coverage × opacity) on `out`.
#[inline(always)]
fn blend(out: &mut f32, value: f64, f: f64, alpha: f64) {
    *out = if f == 1.0 && alpha == 1.0 {
        // The same as below, without reading what it hides.
        value as f32
    } else {
        (f * value + (1.0 - f * alpha) * f64::from(*out)) as f32
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(framing: Framing) -> Look {
        Look::plain(framing)
    }

    /// An NV12 frame of one colour.
    fn nv12(width: u32, height: u32, colour: Yuv) -> VideoFrame {
        let (w, h) = (width as usize, height as usize);
        VideoFrame {
            pts: 0.0,
            width,
            height,
            format: PixelFormat::Nv12,
            planes: vec![
                Plane {
                    data: vec![colour.y; w * h],
                    stride: w,
                },
                Plane {
                    data: [colour.u, colour.v].repeat(w.div_ceil(2) * h.div_ceil(2)),
                    stride: w.div_ceil(2) * 2,
                },
            ],
        }
    }

    /// An RGBA frame of one colour.
    fn rgba(width: u32, height: u32, colour: [u8; 4]) -> VideoFrame {
        VideoFrame {
            pts: 0.0,
            width,
            height,
            format: PixelFormat::Rgba,
            planes: vec![Plane {
                data: colour.repeat(width as usize * height as usize),
                stride: width as usize * 4,
            }],
        }
    }

    fn close(got: (f64, f64), want: (f64, f64)) {
        assert!(
            (got.0 - want.0).abs() < 1e-9 && (got.1 - want.1).abs() < 1e-9,
            "{got:?} for {want:?}"
        );
    }

    fn luma(frame: &VideoFrame, x: usize, y: usize) -> u8 {
        frame.planes[0].data[y * frame.planes[0].stride + x]
    }

    fn chroma(frame: &VideoFrame, x: usize, y: usize) -> (u8, u8) {
        let at = (y / 2) * frame.planes[1].stride + x / 2 * 2;
        (frame.planes[1].data[at], frame.planes[1].data[at + 1])
    }

    #[test]
    fn a_plain_layer_of_the_frames_size_maps_each_point_onto_itself() {
        for framing in [Framing::Fill, Framing::Fit] {
            let map = Mapping::new((1920, 1080), (1920, 1080), &look(framing));
            for (x, y) in [(0.5, 0.5), (960.0, 540.0), (1919.5, 3.5), (17.25, 1001.0)] {
                assert_eq!(map.source(x, y), (x, y), "{framing:?}");
            }
            assert_eq!(map.coverage(0.5, 0.5, 1.0), 1.0);
            assert_eq!(map.coverage(1.0, 1.0, 0.5), 1.0);
        }
    }

    #[test]
    fn framing_scales_and_crops_from_the_middle() {
        // 4:3 filled into 16:9: the source's middle band, at 3 output pixels per source pixel.
        let map = Mapping::new((640, 480), (1920, 1080), &look(Framing::Fill));
        assert_eq!(map.crop, [0.0, 60.0, 640.0, 420.0]);
        close(map.source(0.0, 0.0), (0.0, 60.0));
        close(map.source(1920.0, 1080.0), (640.0, 420.0));
        // Vertical fitted into horizontal: a 607.5-pixel-wide band in the middle.
        let map = Mapping::new((1080, 1920), (1920, 1080), &look(Framing::Fit));
        let (u, _) = map.source(960.0 - 303.75, 540.0);
        assert!(u.abs() < 1e-9, "{u}");
        assert_eq!(map.coverage(-1.0, 960.0, 1.0), 0.0);
    }

    #[test]
    fn scale_and_position_put_the_centre_where_x_and_y_say() {
        // A square picture fitted into 200 × 100 is 100 × 100; at half size its centre is at
        // a quarter of the width and half the height.
        let small = Look {
            scale: 0.5,
            x: 0.25,
            y: 0.5,
            ..look(Framing::Fit)
        };
        let map = Mapping::new((100, 100), (200, 100), &small);
        assert_eq!(map.source(50.0, 50.0), (50.0, 50.0));
        // 25 output pixels to the left is the picture's left edge.
        assert_eq!(map.source(25.0, 50.0), (0.0, 50.0));
        assert_eq!(map.coverage(map.source(24.5, 50.0).0, 50.0, 1.0), 0.0);
        assert_eq!(map.coverage(map.source(25.5, 50.0).0, 50.0, 1.0), 1.0);
        assert_eq!(map.bounds((200, 100)), Some((24, 24, 76, 76)));
    }

    #[test]
    fn rotation_turns_clockwise() {
        let turned = Look {
            rotation: 90.0,
            ..look(Framing::Fit)
        };
        let map = Mapping::new((100, 100), (100, 100), &turned);
        // Turned a quarter clockwise, the picture's top is on the right and its left at the top.
        assert_eq!(map.source(90.0, 50.0), (50.0, 10.0));
        assert_eq!(map.source(50.0, 10.0), (10.0, 50.0));
        // A full turn changes nothing; a quarter counterclockwise is three clockwise.
        let full = Look {
            rotation: 360.0,
            ..look(Framing::Fit)
        };
        assert!(full.is_plain());
        let back = Mapping::new(
            (100, 100),
            (100, 100),
            &Look {
                rotation: -90.0,
                ..look(Framing::Fit)
            },
        );
        let three = Mapping::new(
            (100, 100),
            (100, 100),
            &Look {
                rotation: 270.0,
                ..look(Framing::Fit)
            },
        );
        assert_eq!(back, three);
    }

    #[test]
    fn coverage_ramps_over_one_sample_of_its_plane() {
        let small = Look {
            scale: 0.5,
            ..look(Framing::Fit)
        };
        // 100 × 100 at half size in 100 × 100: from 25 to 75 on the output.
        let map = Mapping::new((100, 100), (100, 100), &small);
        let at = |x: f64, per: f64| {
            let (u, v) = map.source(x, 50.0);
            map.coverage(u, v, per)
        };
        assert_eq!(
            (at(24.5, 1.0), at(25.0, 1.0), at(25.5, 1.0)),
            (0.0, 0.5, 1.0)
        );
        // A chroma sample, two pixels wide, on the edge is half covered; one pixel in, whole.
        assert_eq!(
            (at(25.0, 0.5), at(26.0, 0.5), at(24.0, 0.5)),
            (0.5, 1.0, 0.0)
        );
    }

    #[test]
    fn a_layer_on_whole_pixels_reads_the_texels_bilinear_sampling_would() {
        let mut picture = nv12(16, 12, Yuv::from_rgb(0, 0, 0));
        for (i, y) in picture.planes[0].data.iter_mut().enumerate() {
            *y = (i * 37 % 251) as u8;
        }
        // Its own size, centred at (4, 9) on a 16 × 12 frame: moved 4 left and 3 down, past the
        // edges.
        let moved = Look {
            x: 0.25,
            y: 0.75,
            ..look(Framing::Fit)
        };
        let map = Mapping::new((16, 12), (16, 12), &moved);
        let (dx, dy) = map.shift().expect("whole pixels");
        assert_eq!((dx, dy), (4, -3));
        for y in 0..12 {
            for x in 0..16 {
                let (u, v) = map.source(x as f64 + 0.5, y as f64 + 0.5);
                let [sampled] = bilinear::<1>(&picture.planes[0], 16, 12, u - 0.5, v - 0.5);
                let (i, j) = (
                    (x + dx).clamp(0, 15) as usize,
                    (y + dy).clamp(0, 11) as usize,
                );
                assert_eq!(sampled, f64::from(picture.planes[0].data[j * 16 + i]));
            }
        }
        // Scaled by framing, turned or scaled by the transform, it is not on whole pixels.
        assert_eq!(Mapping::new((12, 10), (16, 12), &moved).shift(), None);
        for other in [
            Look {
                rotation: 90.0,
                ..moved
            },
            Look {
                scale: 0.5,
                ..moved
            },
        ] {
            assert_eq!(Mapping::new((16, 12), (16, 12), &other).shift(), None);
        }
    }

    #[test]
    fn colours_match_bt709_limited_range_and_go_back() {
        for (r, g, b) in [
            (0, 0, 0),
            (255, 255, 255),
            (255, 0, 0),
            (0, 255, 0),
            (12, 200, 99),
        ] {
            let rgb = [r, g, b].map(|c| f64::from(c) / 255.0);
            let [y, u, v] = ycbcr_premultiplied([rgb[0], rgb[1], rgb[2], 1.0]);
            assert_eq!(
                [y, u, v].map(|c| c.round() as u8),
                {
                    let c = Yuv::from_rgb(r, g, b);
                    [c.y, c.u, c.v]
                },
                "{r} {g} {b}"
            );
            // And back, with the inverse of the BT.709 matrix.
            let (y, u, v) = ((y - 16.0) / 219.0, (u - 128.0) / 224.0, (v - 128.0) / 224.0);
            let back_r = y + 1.5748 * v;
            let back_b = y + 1.8556 * u;
            let back_g = (y - 0.2126 * back_r - 0.0722 * back_b) / 0.7152;
            for (got, want) in [back_r, back_g, back_b].into_iter().zip(rgb) {
                assert!((got - want).abs() < 1e-12, "{r} {g} {b}: {got} for {want}");
            }
        }
        // Premultiplied: half of white is half of white's distance from black's zero.
        let [y, u, v] = ycbcr_premultiplied([0.5, 0.5, 0.5, 0.5]);
        close((y, u), (8.0 + 109.5, 64.0));
        assert!((v - 64.0).abs() < 1e-9, "{v}");
    }

    #[test]
    fn a_layer_at_half_opacity_is_the_mean_of_it_and_what_is_below() {
        let black = Yuv::from_rgb(0, 0, 0);
        let white = nv12(8, 8, Yuv::from_rgb(255, 255, 255));
        let mut compositor = Compositor::new(8, 8, black);
        let half = Look {
            opacity: 0.5,
            ..look(Framing::Fill)
        };
        let frame = compositor.compose(&[Layer {
            frame: &white,
            look: half,
        }]);
        // (235 + 16) / 2 = 125.5, rounded up; chroma stays grey.
        assert_eq!(luma(&frame, 3, 3), 126);
        assert_eq!(chroma(&frame, 3, 3), (128, 128));
    }

    #[test]
    fn an_image_blends_by_its_own_alpha() {
        let black = Yuv::from_rgb(0, 0, 0);
        let mut compositor = Compositor::new(8, 8, black);
        // Red at alpha 51 (0.2) over black: a fifth of red's distance from black.
        let red = rgba(8, 8, [255, 0, 0, 51]);
        let frame = compositor.compose(&[Layer {
            frame: &red,
            look: look(Framing::Fill),
        }]);
        // Red is Y 63, Cb 102, Cr 240; black is 16, 128, 128.
        let mixed = |red: f64, black: f64| (black + 0.2 * (red - black)).round() as u8;
        assert_eq!(luma(&frame, 4, 4), mixed(63.0, 16.0));
        assert_eq!(
            chroma(&frame, 4, 4),
            (mixed(102.0, 128.0), mixed(240.0, 128.0))
        );
        // Fully transparent shows what is below, whatever its colour.
        let clear = rgba(8, 8, [255, 255, 255, 0]);
        let frame = compositor.compose(&[Layer {
            frame: &clear,
            look: look(Framing::Fill),
        }]);
        assert_eq!(frame, Compositor::new(8, 8, black).compose(&[]));
    }

    #[test]
    fn an_opaque_frame_of_the_outputs_size_comes_through_unchanged() {
        // Luma and chroma that differ at every sample, so a shift or a blur would show.
        let mut picture = nv12(8, 6, Yuv::from_rgb(0, 0, 0));
        for (i, y) in picture.planes[0].data.iter_mut().enumerate() {
            *y = (16 + i * 4) as u8;
        }
        for (i, c) in picture.planes[1].data.iter_mut().enumerate() {
            *c = (40 + i * 7) as u8;
        }
        let under = rgba(4, 4, [0, 255, 0, 255]);
        let mut compositor = Compositor::new(8, 6, Yuv::from_rgb(9, 9, 9));
        let frame = compositor.compose(&[
            Layer {
                frame: &under,
                look: look(Framing::Fit),
            },
            Layer {
                frame: &picture,
                look: look(Framing::Fill),
            },
        ]);
        assert_eq!(frame.planes, picture.planes);
    }

    #[test]
    fn the_background_shows_where_no_layer_is_and_later_layers_go_on_top() {
        let bg = Yuv::from_rgb(10, 20, 30);
        let (red, blue) = (Yuv::from_rgb(255, 0, 0), Yuv::from_rgb(0, 0, 255));
        let bottom = nv12(16, 16, red);
        let top = nv12(16, 16, blue);
        let mut compositor = Compositor::new(32, 16, bg);
        let quarter = |x: f64| Look {
            scale: 0.5,
            x,
            ..look(Framing::Fit)
        };
        // The red one fitted is 16 × 16 in the middle (8 to 24); the blue one, at half size,
        // is 8 × 8 around (12, 8), over the red one's left part.
        let frame = compositor.compose(&[
            Layer {
                frame: &bottom,
                look: look(Framing::Fit),
            },
            Layer {
                frame: &top,
                look: quarter(12.0 / 32.0),
            },
        ]);
        assert_eq!(luma(&frame, 2, 8), bg.y);
        assert_eq!(luma(&frame, 12, 8), blue.y);
        assert_eq!(chroma(&frame, 12, 8), (blue.u, blue.v));
        assert_eq!(luma(&frame, 20, 8), red.y);
        assert_eq!(luma(&frame, 12, 2), red.y);
        assert_eq!(luma(&frame, 28, 8), bg.y);
    }
}
