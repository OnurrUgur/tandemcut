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
//!   coordinates; taken so for every source for now, though H.264 and HEVC are usually
//!   left-sited). An RGBA image's texels are premultiplied by their alpha before they are mixed
//!   (each texel is premultiplied and turned into Y'CbCr once, while the image shows, and kept as
//!   16-bit fixed point: Y'CbCr in steps of 1/256 of a code value, alpha exactly. The same thing,
//!   since the turn is affine, up to that step).
//! - **Edges.** Outside the part shown a layer is transparent. Its coverage ramps from 0 to 1 over
//!   one sample of the plane being composed, centred on the edge: `clamp(d + 0.5, 0, 1)` across
//!   each pair of edges, with `d` the distance inside in samples, multiplied. A layer on whole
//!   pixels has a hard edge.
//! - **Blend.** Premultiplied "over", bottom to top, on the background colour:
//!   `out = f · layer + (1 − f · alpha) · out`, with `f` = coverage × opacity, `alpha` the image's
//!   own (1 for video) and `layer` premultiplied by it. Then each value is rounded to the nearest
//!   code value and clamped to 0 to 255 (from `f32`, so a value within about 10⁻⁵ of an exact .5
//!   tie may round either way; where an image shows, within 1/512, half its fixed-point step).
//!
//! How it is computed changes none of that, to the bit: a layer that is not turned (or turned a
//! half turn) has each output column read the same source columns and each output row the same
//! source rows, so their bilinear taps, weights and coverage are worked out once per geometry
//! ([`Taps`]) and not at every sample; and the frame's rows are split over a few threads, each
//! sample computed as on one thread.

use std::ops::Range;
use std::sync::Arc;

use tandemcut_core::Clip;
use tandemcut_media::{Framing, PixelFormat, Plane, VideoFrame, Yuv, default_threads};

use crate::system::Priority;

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
    /// 0 to 1: the clip's opacity times its fade at this frame.
    pub(crate) opacity: f64,
    /// Blended with the layer just below it against what is below both, as one cross-fade:
    /// the incoming clip of a transition, over the outgoing one on the same track (#28).
    pub(crate) with_previous: bool,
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
            with_previous: false,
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
            with_previous: false,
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

    /// The look with its opacity and blend left out: what places the picture, which a layout
    /// is kept for while a fade changes only the opacity.
    pub(crate) fn geometry(&self) -> Look {
        Look {
            opacity: 1.0,
            with_previous: false,
            ..*self
        }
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
        self.cover_across(u, per_pixel) * self.cover_down(v, per_pixel)
    }

    /// The part of [`Mapping::coverage`] across the picture: at source column `u`.
    fn cover_across(&self, u: f64, per_pixel: f64) -> f64 {
        let [left, _, right, _] = self.crop;
        ramp((u - left).min(right - u), self.k * per_pixel)
    }

    /// The part of [`Mapping::coverage`] down the picture: at source row `v`.
    fn cover_down(&self, v: f64, per_pixel: f64) -> f64 {
        let [_, top, _, bottom] = self.crop;
        ramp((v - top).min(bottom - v), self.k * per_pixel)
    }

    /// Not turned, or turned a half turn: each output column then shows one source column
    /// whatever the row, and each output row one source row.
    fn is_upright(&self) -> bool {
        self.m[0][1] == 0.0 && self.m[1][0] == 0.0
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

/// The coverage ramp at `d` samples inside an edge, for `scale` samples per source pixel.
#[inline(always)]
fn ramp(d: f64, scale: f64) -> f64 {
    (d * scale + 0.5).clamp(0.0, 1.0)
}

/// Whether the single-clip path's [`Framer`](tandemcut_media::Framer), which crops and scales on
/// even pixels, places a `source`-sized picture on a `frame`-sized output with plain `framing`
/// exactly where [`Mapping`] puts it: the picture is already the output's size, or the part shown
/// and where it lands come out whole and even with no rounding (1280 × 720 or 3840 × 2160 on
/// 1920 × 1080). Otherwise the framer would move the picture by up to a few pixels, and a frame
/// that changes path (a logo coming in over a phone clip) would jump, so the frame is composed.
pub(crate) fn framer_places_exactly(
    source: (u32, u32),
    frame: (u32, u32),
    framing: Framing,
) -> bool {
    if source == frame {
        return true;
    }
    let (pw, ph) = (u64::from(source.0), u64::from(source.1));
    let (fw, fh) = (u64::from(frame.0), u64::from(frame.1));
    if pw == 0 || ph == 0 {
        return false;
    }
    // `n / d` when it is a whole, even number.
    let even = |n: u64, d: u64| (n.is_multiple_of(d) && (n / d).is_multiple_of(2)).then_some(n / d);
    // Centred on even pixels: half the space left over is even.
    let centred = |whole: u64, part: u64| (whole - part).is_multiple_of(4);
    match framing {
        Framing::Fill => {
            // The source's whole width when the frame is the wider shape, else its whole height;
            // the other side keeps the frame's shape.
            let shown = if fw * ph >= fh * pw {
                (even(pw, 1), even(fh * pw, fw))
            } else {
                (even(fw * ph, fh), even(ph, 1))
            };
            matches!(shown, (Some(cw), Some(ch)) if centred(pw, cw) && centred(ph, ch))
        }
        Framing::Fit => {
            // As wide as the frame when the source is the wider shape, else as tall.
            let target = if fw * ph <= fh * pw {
                (even(fw, 1), even(ph * fw, pw))
            } else {
                (even(pw * fh, ph), even(fh, 1))
            };
            pw % 2 == 0
                && ph % 2 == 0
                && matches!(target, (Some(tw), Some(th)) if centred(fw, tw) && centred(fh, th))
        }
    }
}

/// One axis of a bilinear sample: the two samples it mixes (the same one at the edge), how far
/// the point is from the first, and the layer's coverage along that axis there.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Tap {
    near: usize,
    far: usize,
    t: f64,
    cover: f64,
}

impl Tap {
    /// At `x` in samples, with their centres on whole numbers, on an axis of `n` samples,
    /// clamped to the edge. A point clamped into the plane first takes the same samples with the
    /// same weights, and its whole part is then a plain cast: no `floor`, which is a library call
    /// on many targets.
    #[inline(always)]
    fn at(x: f64, n: usize, cover: f64) -> Tap {
        let x = x.clamp(0.0, (n - 1) as f64);
        let near = x as usize;
        Tap {
            near,
            far: (near + 1).min(n - 1),
            t: x - near as f64,
            cover,
        }
    }
}

/// The bilinear mix of the four samples `across` and `down` name, read by `at`.
#[inline(always)]
fn lerp<const N: usize>(
    across: &Tap,
    down: &Tap,
    at: impl Fn(usize, usize) -> [f64; N],
) -> [f64; N] {
    let (a, b) = (at(across.near, down.near), at(across.far, down.near));
    let (c, d) = (at(across.near, down.far), at(across.far, down.far));
    std::array::from_fn(|k| {
        let top = a[k] + (b[k] - a[k]) * across.t;
        let bottom = c[k] + (d[k] - c[k]) * across.t;
        top + (bottom - top) * down.t
    })
}

/// Bilinear sample of the `N` bytes per sample of a plane of `w` × `h` samples, at `(x, y)` in
/// samples with their centres on whole numbers, clamped to the edge.
#[cfg(test)]
fn bilinear<const N: usize>(plane: &Plane, w: usize, h: usize, x: f64, y: f64) -> [f64; N] {
    lerp(&Tap::at(x, w, 0.0), &Tap::at(y, h, 0.0), |i, j| {
        read::<N>(plane, i, j)
    })
}

/// Sample `(i, j)` of a plane with `N` bytes per sample.
#[inline(always)]
fn read<const N: usize>(plane: &Plane, i: usize, j: usize) -> [f64; N] {
    let s = &plane.data[j * plane.stride + i * N..][..N];
    std::array::from_fn(|c| f64::from(s[c]))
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

/// A prepared image's texel: premultiplied Y', Cb, Cr in [`STEP`]s and alpha in [`OPAQUE`]ths.
type Texel = [u16; 4];

/// The step of a prepared image's Y'CbCr: 1/256 of a code value. Its largest value, 240, is
/// 61 440 steps. A power of two, so a mix of steps scaled by it is the mix of the values.
const STEP: f64 = 1.0 / 256.0;

/// A prepared image's alpha when opaque: its 8 bits times 257, so `alpha / OPAQUE` is exactly
/// the image's own `alpha / 255`.
const OPAQUE: f64 = 65535.0;

/// An RGBA image made ready to sample: every texel premultiplied by its alpha and turned into
/// Y'CbCr code values once, `[Y, Cb, Cr, alpha]` as a [`Texel`], so a sample only reads and
/// mixes. Y'CbCr is an affine map of R'G'B', so mixing these is the same as mixing the
/// premultiplied R'G'B' and turning the result, up to the fixed-point step: a value comes out
/// within 1/512 of a code value of it. 8 bytes a texel: 98 MB for a 12-megapixel photo.
struct Prepared {
    /// The decoded images showing that it is made from: one, or more with the same pixels (the
    /// same image on two tracks), each known by its pointer.
    sources: Vec<Arc<VideoFrame>>,
    texels: Vec<Texel>,
}

impl Prepared {
    fn new(image: &Arc<VideoFrame>) -> Prepared {
        let (w, h) = (image.width as usize, image.height as usize);
        let plane = &image.planes[0];
        let mut texels = Vec::with_capacity(w * h);
        // Rounded to the nearest step (all of them are positive).
        let fixed = |v: f64| (v / STEP + 0.5) as u16;
        for row in plane.data.chunks(plane.stride).take(h) {
            texels.extend(row[..w * 4].chunks_exact(4).map(|s| {
                let a = f64::from(s[3]) / 255.0;
                let premultiply = a / 255.0;
                let [y, cb, cr] = ycbcr_premultiplied([
                    f64::from(s[0]) * premultiply,
                    f64::from(s[1]) * premultiply,
                    f64::from(s[2]) * premultiply,
                    a,
                ]);
                [fixed(y), fixed(cb), fixed(cr), u16::from(s[3]) * 257]
            }));
        }
        Prepared {
            sources: vec![Arc::clone(image)],
            texels,
        }
    }

    /// Whether `image` is one of the decoded images it is made from.
    fn is_of(&self, image: &Arc<VideoFrame>) -> bool {
        self.sources.iter().any(|s| Arc::ptr_eq(s, image))
    }

    /// Whether `image`, another decoded image, has the same pixels, so this serves it too.
    fn has_pixels_of(&self, image: &VideoFrame) -> bool {
        let mine = &self.sources[0];
        let (w, h) = (mine.width as usize, mine.height as usize);
        let (a, b) = (&mine.planes[0], &image.planes[0]);
        (mine.width, mine.height, mine.format) == (image.width, image.height, image.format)
            && (0..h).all(|j| a.data[j * a.stride..][..w * 4] == b.data[j * b.stride..][..w * 4])
    }
}

/// One layer to compose: a decoded frame (NV12 video or RGBA image) and how it is placed.
pub(crate) struct Layer<'a> {
    pub(crate) frame: &'a Arc<VideoFrame>,
    pub(crate) look: Look,
}

/// Where a layer of one geometry lands, worked out once and kept while a layer of that geometry
/// shows: its mapping, the pixels it may touch and, upright, its [`Taps`].
struct Layout {
    /// The geometry: source size and format, and look.
    key: (u32, u32, PixelFormat, Look),
    map: Mapping,
    bounds: Option<(usize, usize, usize, usize)>,
    /// `None` when the layer is turned.
    taps: Option<Taps>,
}

impl Layout {
    fn new(frame: &VideoFrame, size: (u32, u32), look: Look) -> Layout {
        let map = Mapping::new((frame.width, frame.height), size, &look);
        let bounds = map.bounds(size);
        let taps = bounds
            .filter(|_| map.is_upright())
            .map(|bounds| Taps::new(&map, bounds, frame, size));
        Layout {
            key: (frame.width, frame.height, frame.format, look.geometry()),
            map,
            bounds,
            taps,
        }
    }
}

/// For an upright layer: the bilinear taps and the coverage of each output column and row it
/// touches, for luma and chroma, the same at every row and column. Each is what the sample at
/// that column and row would compute, to the bit: the source column depends on the output
/// column alone (the other term is ±0), the source row on the output row alone.
struct Taps {
    luma_across: Vec<Tap>,
    luma_down: Vec<Tap>,
    chroma_across: Vec<Tap>,
    chroma_down: Vec<Tap>,
}

impl Taps {
    fn new(
        map: &Mapping,
        (left, top, right, bottom): (usize, usize, usize, usize),
        frame: &VideoFrame,
        (w, h): (u32, u32),
    ) -> Taps {
        let (pw, ph) = (frame.width as usize, frame.height as usize);
        // A video's chroma from its half-size plane at half the point, an image's from its
        // full-size texels.
        let image = frame.format == PixelFormat::Rgba;
        let (cw, ch) = if image {
            (pw, ph)
        } else {
            (pw.div_ceil(2), ph.div_ceil(2))
        };
        let chroma = |s: f64| if image { s - 0.5 } else { s / 2.0 - 0.5 };
        let across = |x: f64| map.source(x, 0.5).0;
        let down = |y: f64| map.source(0.5, y).1;
        let (half_w, half_h) = (w as usize / 2, h as usize / 2);
        Taps {
            luma_across: (left..right)
                .map(|x| {
                    let u = across(x as f64 + 0.5);
                    Tap::at(u - 0.5, pw, map.cover_across(u, 1.0))
                })
                .collect(),
            luma_down: (top..bottom)
                .map(|y| {
                    let v = down(y as f64 + 0.5);
                    Tap::at(v - 0.5, ph, map.cover_down(v, 1.0))
                })
                .collect(),
            chroma_across: (left / 2..right.div_ceil(2).min(half_w))
                .map(|i| {
                    let u = across((2 * i + 1) as f64);
                    Tap::at(chroma(u), cw, map.cover_across(u, 0.5))
                })
                .collect(),
            chroma_down: (top / 2..bottom.div_ceil(2).min(half_h))
                .map(|j| {
                    let v = down((2 * j + 1) as f64);
                    Tap::at(chroma(v), ch, map.cover_down(v, 0.5))
                })
                .collect(),
        }
    }
}

/// What a layer is sampled from.
#[derive(Clone, Copy)]
enum Samples<'a> {
    /// NV12: its luma plane, and its chroma plane at half size.
    Video { luma: &'a Plane, chroma: &'a Plane },
    /// An RGBA image made ready, `width` texels wide.
    Image { texels: &'a [Texel], width: usize },
}

/// A layer on its way to the working planes.
struct Drawn<'a> {
    layout: &'a Layout,
    samples: Samples<'a>,
    /// Source size, in pixels.
    size: (usize, usize),
    opacity: f64,
    /// Blended with the layer drawn just before it against what was below both (#28).
    with_previous: bool,
}

/// Rows of the working planes for one thread: luma rows `rows`, held in `luma`, and chroma rows
/// `chroma_rows` (Cb and Cr side by side), held in `chroma`; both `width` values a row.
struct Band<'a> {
    width: usize,
    /// Chroma rows in the frame.
    chroma_height: usize,
    luma: &'a mut [f32],
    rows: Range<usize>,
    chroma: &'a mut [f32],
    chroma_rows: Range<usize>,
}

/// The luma sample of `samples` at `across` and `down`, and its alpha.
#[inline(always)]
fn luma_at(samples: Samples<'_>, across: &Tap, down: &Tap) -> (f64, f64) {
    match samples {
        Samples::Video { luma, .. } => {
            let [y] = lerp(across, down, |i, j| read::<1>(luma, i, j));
            (y, 1.0)
        }
        Samples::Image { texels, width } => {
            let [y, a] = lerp(across, down, |i, j| {
                let t = texels[j * width + i];
                [f64::from(t[0]), f64::from(t[3])]
            });
            (y * STEP, a / OPAQUE)
        }
    }
}

/// The chroma sample of `samples` at `across` and `down`, and its alpha.
#[inline(always)]
fn chroma_at(samples: Samples<'_>, across: &Tap, down: &Tap) -> ([f64; 2], f64) {
    match samples {
        Samples::Video { chroma, .. } => (lerp(across, down, |i, j| read::<2>(chroma, i, j)), 1.0),
        Samples::Image { texels, width } => {
            let [cb, cr, a] = lerp(across, down, |i, j| {
                let t = texels[j * width + i];
                [f64::from(t[1]), f64::from(t[2]), f64::from(t[3])]
            });
            ([cb * STEP, cr * STEP], a / OPAQUE)
        }
    }
}

impl Drawn<'_> {
    /// This layer on `band`, by its taps where it has them and `per_sample` is false.
    fn draw(&self, band: &mut Band<'_>, per_sample: bool) {
        match &self.layout.taps {
            Some(taps) if !per_sample => self.draw_upright(taps, band),
            _ => self.draw_each(band),
        }
    }

    /// An upright layer, from its taps: the same values [`Drawn::draw_each`] computes.
    fn draw_upright(&self, taps: &Taps, band: &mut Band<'_>) {
        let Some((left, top, right, bottom)) = self.layout.bounds else {
            return;
        };
        let w = band.width;
        for y in band.rows.start.max(top)..band.rows.end.min(bottom) {
            let down = &taps.luma_down[y - top];
            let out = &mut band.luma[(y - band.rows.start) * w..][..w];
            for (out, across) in out[left..right].iter_mut().zip(&taps.luma_across) {
                let f = across.cover * down.cover * self.opacity;
                if f <= 0.0 {
                    continue;
                }
                let (value, alpha) = luma_at(self.samples, across, down);
                blend(out, value, f, alpha);
            }
        }
        let (top_c, left_c) = (top / 2, left / 2);
        let bottom_c = bottom.div_ceil(2).min(band.chroma_height);
        for j in band.chroma_rows.start.max(top_c)..band.chroma_rows.end.min(bottom_c) {
            let down = &taps.chroma_down[j - top_c];
            let out = &mut band.chroma[(j - band.chroma_rows.start) * w..][..w];
            let row = out[2 * left_c..].chunks_exact_mut(2);
            for (out, across) in row.zip(&taps.chroma_across) {
                let f = across.cover * down.cover * self.opacity;
                if f <= 0.0 {
                    continue;
                }
                let ([cb, cr], alpha) = chroma_at(self.samples, across, down);
                blend(&mut out[0], cb, f, alpha);
                blend(&mut out[1], cr, f, alpha);
            }
        }
    }

    /// Any layer, each sample worked out on its own: the rule as written, and the path a turned
    /// layer takes.
    fn draw_each(&self, band: &mut Band<'_>) {
        let Some((left, top, right, bottom)) = self.layout.bounds else {
            return;
        };
        let map = &self.layout.map;
        let (pw, ph) = self.size;
        let (cw, chh) = (pw.div_ceil(2), ph.div_ceil(2));
        let w = band.width;
        // A layer on whole pixels reads its luma texels directly: the bilinear sample, faster.
        // An image's chroma, sampled from its full-size texels, is not on them.
        let shift = map.shift();
        let chroma_shift = shift.filter(|(dx, dy)| dx % 2 == 0 && dy % 2 == 0);
        let texel = |at: i64, most: usize| at.clamp(0, most as i64 - 1) as usize;
        // A sample on a texel's centre: that texel alone.
        let on = |i: usize| Tap {
            near: i,
            far: i,
            t: 0.0,
            cover: 1.0,
        };

        // Luma, at each pixel's centre.
        for y in band.rows.start.max(top)..band.rows.end.min(bottom) {
            for x in left..right {
                let (u, v) = map.source(x as f64 + 0.5, y as f64 + 0.5);
                let f = map.coverage(u, v, 1.0) * self.opacity;
                if f <= 0.0 {
                    continue;
                }
                let (value, alpha) = match shift {
                    Some((dx, dy)) => {
                        let (i, j) = (texel(x as i64 + dx, pw), texel(y as i64 + dy, ph));
                        luma_at(self.samples, &on(i), &on(j))
                    }
                    None => luma_at(
                        self.samples,
                        &Tap::at(u - 0.5, pw, 0.0),
                        &Tap::at(v - 0.5, ph, 0.0),
                    ),
                };
                blend(
                    &mut band.luma[(y - band.rows.start) * w + x],
                    value,
                    f,
                    alpha,
                );
            }
        }

        // Chroma, at the centre of each 2 × 2 block.
        let bottom_c = bottom.div_ceil(2).min(band.chroma_height);
        for j in band.chroma_rows.start.max(top / 2)..band.chroma_rows.end.min(bottom_c) {
            for i in left / 2..right.div_ceil(2).min(w / 2) {
                let (u, v) = map.source((2 * i + 1) as f64, (2 * j + 1) as f64);
                let f = map.coverage(u, v, 0.5) * self.opacity;
                if f <= 0.0 {
                    continue;
                }
                let ([cb, cr], alpha) = match (self.samples, chroma_shift) {
                    (Samples::Video { .. }, Some((dx, dy))) => {
                        let (ci, cj) =
                            (texel(i as i64 + dx / 2, cw), texel(j as i64 + dy / 2, chh));
                        chroma_at(self.samples, &on(ci), &on(cj))
                    }
                    (Samples::Video { .. }, None) => chroma_at(
                        self.samples,
                        &Tap::at(u / 2.0 - 0.5, cw, 0.0),
                        &Tap::at(v / 2.0 - 0.5, chh, 0.0),
                    ),
                    (Samples::Image { .. }, _) => chroma_at(
                        self.samples,
                        &Tap::at(u - 0.5, pw, 0.0),
                        &Tap::at(v - 0.5, ph, 0.0),
                    ),
                };
                let out = &mut band.chroma[(j - band.chroma_rows.start) * w + 2 * i..][..2];
                blend(&mut out[0], cb, f, alpha);
                blend(&mut out[1], cr, f, alpha);
            }
        }
    }
}

/// Frames of at least this many pixels have their rows split over threads.
const SPLIT_FROM: usize = 1 << 16;

/// Composes layers on NV12 frames of one size. Keeps its working planes between frames, and the
/// images and layouts of the last frame while they show.
pub(crate) struct Compositor {
    width: u32,
    height: u32,
    background: Yuv,
    luma: Vec<f32>,
    /// Cb and Cr, side by side, at half size.
    chroma: Vec<f32>,
    /// The images of the last frame composed, ready to sample, kept while they show.
    images: Vec<Prepared>,
    /// The layouts of the last frame composed, kept while a layer of their geometry shows.
    layouts: Vec<Layout>,
    /// Threads a frame's rows are split over, and the fewest pixels a frame must have for that.
    threads: usize,
    split_from: usize,
    /// Every layer composed sample by sample, as the rule is written: the reference the
    /// faster paths are tested against.
    #[cfg(test)]
    per_sample: bool,
    /// Images made ready so far.
    #[cfg(test)]
    prepared: usize,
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
            images: Vec::new(),
            layouts: Vec::new(),
            // As many as the render's own stages may use (D10).
            threads: default_threads(),
            split_from: SPLIT_FROM,
            #[cfg(test)]
            per_sample: false,
            #[cfg(test)]
            prepared: 0,
        }
    }

    /// Lets go of the images made ready, for a frame that composes none: an image is kept only
    /// while it shows (a 12-megapixel photo takes 98 MB).
    pub(crate) fn forget_images(&mut self) {
        self.images = Vec::new();
    }

    /// How many images it holds made ready.
    #[cfg(test)]
    pub(crate) fn images_held(&self) -> usize {
        self.images.len()
    }

    /// `layers`, bottom to top, on the background.
    pub(crate) fn compose(&mut self, layers: &[Layer<'_>]) -> VideoFrame {
        let (w, h) = (self.width as usize, self.height as usize);
        let ch = h / 2;
        // Every value is written, the background first, as the rows are painted.
        self.luma.resize(w * h, 0.0);
        self.chroma.resize(w * ch, 0.0);
        let (mut luma, mut chroma) = (vec![0; w * h], vec![0; w * ch]);
        self.prepare(layers);
        // Each layout kept while a layer of its geometry shows.
        let mut last = std::mem::take(&mut self.layouts);
        let layouts: Vec<Layout> = layers
            .iter()
            .map(|layer| {
                let key = (
                    layer.frame.width,
                    layer.frame.height,
                    layer.frame.format,
                    layer.look.geometry(),
                );
                match last.iter().position(|l| l.key == key) {
                    Some(i) => last.swap_remove(i),
                    None => Layout::new(layer.frame, (self.width, self.height), layer.look),
                }
            })
            .collect();
        drop(last);
        // A layer blended with the one below it stays so only while that one is drawn: one that
        // lands outside the frame adds nothing, so blending against what was below it is the
        // same as drawing over it.
        let mut kept = Vec::with_capacity(layers.len());
        let mut previous_kept = false;
        for (layer, layout) in layers.iter().zip(&layouts) {
            let shows = layout.bounds.is_some();
            if shows {
                kept.push((layer, layout, layer.look.with_previous && previous_kept));
            }
            previous_kept = shows;
        }
        let drawn: Vec<Drawn<'_>> = kept
            .into_iter()
            .map(|(layer, layout, with_previous)| {
                let frame = layer.frame;
                let samples = match frame.format {
                    PixelFormat::Rgba => Samples::Image {
                        texels: &self
                            .images
                            .iter()
                            .find(|p| p.is_of(frame))
                            .expect("an image is prepared")
                            .texels,
                        width: frame.width as usize,
                    },
                    PixelFormat::Nv12 => Samples::Video {
                        luma: &frame.planes[0],
                        chroma: &frame.planes[1],
                    },
                };
                Drawn {
                    layout,
                    samples,
                    size: (frame.width as usize, frame.height as usize),
                    opacity: layer.look.opacity.clamp(0.0, 1.0),
                    with_previous,
                }
            })
            .collect();
        let bands = if w * h >= self.split_from {
            self.threads.clamp(1, ch.max(1))
        } else {
            1
        };
        #[cfg(test)]
        let per_sample = self.per_sample;
        #[cfg(not(test))]
        let per_sample = false;
        paint(
            &drawn,
            (w, h),
            self.background,
            (&mut self.luma, &mut self.chroma),
            (&mut luma, &mut chroma),
            bands,
            per_sample,
        );
        drop(drawn);
        self.layouts = layouts;
        VideoFrame {
            pts: layers.last().map_or(0.0, |l| l.frame.pts),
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
        }
    }

    /// Makes each image in `layers` ready once, and again only after a frame without it. The same
    /// pixels are made ready once, however many layers show them: a render shows one decoded
    /// copy of a file on two tracks (#137), but a still decodes it for each track, and two files
    /// can hold the same pixels. Those of the last frame that are not shown now are let go.
    fn prepare(&mut self, layers: &[Layer<'_>]) {
        let mut last = std::mem::take(&mut self.images);
        let mut images: Vec<Prepared> = Vec::new();
        for layer in layers {
            let image = layer.frame;
            if image.format != PixelFormat::Rgba || images.iter().any(|p| p.is_of(image)) {
                continue;
            }
            if let Some(i) = last.iter().position(|p| p.is_of(image)) {
                images.push(last.swap_remove(i));
            } else if let Some(p) = images.iter_mut().find(|p| p.has_pixels_of(image)) {
                p.sources.push(Arc::clone(image));
            } else if let Some(i) = last.iter().position(|p| p.has_pixels_of(image)) {
                let mut p = last.swap_remove(i);
                p.sources.push(Arc::clone(image));
                images.push(p);
            } else {
                images.push(Prepared::new(image));
                #[cfg(test)]
                {
                    self.prepared += 1;
                }
            }
        }
        drop(last);
        // Only the decoded images that show are held.
        for p in &mut images {
            p.sources
                .retain(|s| layers.iter().any(|l| Arc::ptr_eq(l.frame, s)));
        }
        self.images = images;
    }
}

/// `layers`, bottom to top, on `background`, on the working planes (luma, then Cb and Cr side
/// by side) of a `w` × `h` frame, then rounded into `out`'s. The rows are split into `bands`
/// bands, each on its own thread (the last on this one). Every sample is computed as on one
/// thread, so the result does not depend on `bands`.
fn paint(
    layers: &[Drawn<'_>],
    (w, h): (usize, usize),
    background: Yuv,
    (luma, chroma): (&mut [f32], &mut [f32]),
    out: (&mut [u8], &mut [u8]),
    bands: usize,
    per_sample: bool,
) {
    let ch = h / 2;
    let Yuv { y, u, v } = background;
    let draw = |mut band: Band<'_>, (luma_out, chroma_out): (&mut [u8], &mut [u8])| {
        band.luma.fill(f32::from(y));
        for pair in band.chroma.chunks_exact_mut(2) {
            pair.copy_from_slice(&[f32::from(u), f32::from(v)]);
        }
        // A cross-fade adds what each of its two layers changes against the same planes below
        // them: `below` is kept before the first, the first's change moves into `change`, the
        // planes go back to `below` for the second, then the first's change is added.
        let mut below: Option<(Vec<f32>, Vec<f32>)> = None;
        for (i, layer) in layers.iter().enumerate() {
            let pairs = layers.get(i + 1).is_some_and(|next| next.with_previous);
            if pairs {
                below = Some((band.luma.to_vec(), band.chroma.to_vec()));
            }
            layer.draw(&mut band, per_sample);
            if pairs && let Some((luma, chroma)) = &mut below {
                for (planes, kept) in [(&mut *band.luma, luma), (&mut *band.chroma, chroma)] {
                    for (value, kept) in planes.iter_mut().zip(kept.iter_mut()) {
                        (*value, *kept) = (*kept, *value - *kept);
                    }
                }
            }
            if layer.with_previous
                && let Some((luma, chroma)) = below.take()
            {
                for (planes, change) in [(&mut *band.luma, luma), (&mut *band.chroma, chroma)] {
                    for (value, change) in planes.iter_mut().zip(change) {
                        *value += change;
                    }
                }
            }
        }
        // Rounded half up, as `round` rounds a positive number, and clamped to 0 to 255 by the
        // saturating cast.
        for (planes, bytes) in [(&*band.luma, luma_out), (&*band.chroma, chroma_out)] {
            for (value, byte) in planes.iter().zip(bytes) {
                *byte = (value + 0.5) as u8;
            }
        }
    };
    // The threads started work at this one's priority: on macOS a new thread would not.
    let priority = Priority::current();
    std::thread::scope(|scope| {
        let (mut luma, mut chroma) = (luma, chroma);
        let (mut luma_out, mut chroma_out) = out;
        for n in 0..bands {
            let rows = n * h / bands..(n + 1) * h / bands;
            let chroma_rows = n * ch / bands..(n + 1) * ch / bands;
            let (band_luma, rest) = std::mem::take(&mut luma).split_at_mut(rows.len() * w);
            luma = rest;
            let (band_chroma, rest) =
                std::mem::take(&mut chroma).split_at_mut(chroma_rows.len() * w);
            chroma = rest;
            let (out_luma, rest) = std::mem::take(&mut luma_out).split_at_mut(rows.len() * w);
            luma_out = rest;
            let (out_chroma, rest) =
                std::mem::take(&mut chroma_out).split_at_mut(chroma_rows.len() * w);
            chroma_out = rest;
            let out = (out_luma, out_chroma);
            let band = Band {
                width: w,
                chroma_height: ch,
                luma: band_luma,
                rows,
                chroma: band_chroma,
                chroma_rows,
            };
            if n + 1 == bands {
                draw(band, out);
            } else {
                priority.spawn_in(scope, move || draw(band, out));
            }
        }
    });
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
    use tandemcut_media::Framer;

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
        let white = Arc::new(nv12(8, 8, Yuv::from_rgb(255, 255, 255)));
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
    fn a_cross_fade_mixes_both_clips_over_what_is_below_them() {
        // Two clips of one track fitted into a square frame over a green video below them:
        // a wide red one (bars above and below) fading out, a tall blue one (bars at the sides)
        // fading in. Each shows at its weight over the green, wherever the other shows or not.
        let black = Yuv::from_rgb(0, 0, 0);
        let (green, red, blue) = (
            Yuv::from_rgb(0, 200, 0),
            Yuv::from_rgb(220, 0, 0),
            Yuv::from_rgb(0, 0, 230),
        );
        let below = Arc::new(nv12(40, 40, green));
        let wide = Arc::new(nv12(40, 20, red));
        let tall = Arc::new(nv12(20, 40, blue));
        let fit = |opacity: f64, with_previous: bool| Look {
            opacity,
            with_previous,
            ..look(Framing::Fit)
        };
        let mix = |a: u8, b: u8, x: f64| f64::from(a) * (1.0 - x) + f64::from(b) * x;
        for x in [0.0, 0.25, 0.5, 1.0] {
            let mut compositor = Compositor::new(40, 40, black);
            let frame = compositor.compose(&[
                Layer {
                    frame: &below,
                    look: look(Framing::Fill),
                },
                Layer {
                    frame: &wide,
                    look: fit(1.0 - x, false),
                },
                Layer {
                    frame: &tall,
                    look: fit(x, true),
                },
            ]);
            let near = |got: u8, want: f64, at: &str| {
                assert!(
                    (f64::from(got) - want).abs() <= 0.5 + 1e-9,
                    "at {x} {at}: got {got}, want {want}"
                );
            };
            // Both clips: their mix, with nothing of the green.
            near(luma(&frame, 20, 20), mix(red.y, blue.y, x), "the middle");
            // The red alone (in the blue's side bars): red and green.
            near(luma(&frame, 2, 20), mix(green.y, red.y, 1.0 - x), "a side");
            // The blue alone (in the red's bars): blue and green.
            near(luma(&frame, 20, 2), mix(green.y, blue.y, x), "the top");
            // Neither: the green.
            near(luma(&frame, 2, 2), f64::from(green.y), "a corner");
            let (cb, _) = chroma(&frame, 10, 10);
            let want = f64::from(red.u) * (1.0 - x) + f64::from(blue.u) * x;
            near(cb, want, "the middle's Cb");
        }
        // Drawn over each other instead, the red would show under the blue halfway through.
        let mut compositor = Compositor::new(40, 40, black);
        let over = compositor.compose(&[
            Layer {
                frame: &below,
                look: look(Framing::Fill),
            },
            Layer {
                frame: &wide,
                look: fit(0.5, false),
            },
            Layer {
                frame: &tall,
                look: fit(0.5, false),
            },
        ]);
        assert_ne!(
            f64::from(luma(&over, 20, 20)),
            mix(red.y, blue.y, 0.5).round()
        );
    }

    #[test]
    fn a_cross_fade_from_a_clip_that_does_not_show_is_a_fade_in() {
        // The outgoing clip lands outside the frame: the incoming one fades in over the
        // background, as it would with nothing before it.
        let black = Yuv::from_rgb(0, 0, 0);
        let white = Arc::new(nv12(8, 8, Yuv::from_rgb(255, 255, 255)));
        let away = Look {
            x: 5.0,
            opacity: 0.5,
            ..look(Framing::Fill)
        };
        let incoming = Look {
            opacity: 0.5,
            with_previous: true,
            ..look(Framing::Fill)
        };
        let frame = Compositor::new(8, 8, black).compose(&[
            Layer {
                frame: &white,
                look: away,
            },
            Layer {
                frame: &white,
                look: incoming,
            },
        ]);
        assert_eq!(luma(&frame, 3, 3), 126);
    }

    #[test]
    fn an_image_blends_by_its_own_alpha() {
        let black = Yuv::from_rgb(0, 0, 0);
        let mut compositor = Compositor::new(8, 8, black);
        // Red at alpha 51 (0.2) over black: a fifth of red's distance from black.
        let red = Arc::new(rgba(8, 8, [255, 0, 0, 51]));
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
        let clear = Arc::new(rgba(8, 8, [255, 255, 255, 0]));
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
        let picture = Arc::new(picture);
        let under = Arc::new(rgba(4, 4, [0, 255, 0, 255]));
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

    /// Bilinear sample of an RGBA plane, each texel premultiplied by its alpha as it is read:
    /// `[r, g, b, a]` from 0 to 1. The rule as D3 states it, to check the prepared images by.
    fn bilinear_premultiplied(plane: &Plane, w: usize, h: usize, x: f64, y: f64) -> [f64; 4] {
        lerp(&Tap::at(x, w, 0.0), &Tap::at(y, h, 0.0), |i, j| {
            let s = &plane.data[j * plane.stride + i * 4..][..4];
            let a = f64::from(s[3]) / 255.0;
            let premultiplied = |c: u8| f64::from(c) / 255.0 * a;
            [
                premultiplied(s[0]),
                premultiplied(s[1]),
                premultiplied(s[2]),
                a,
            ]
        })
    }

    #[test]
    fn an_image_made_ready_once_composes_as_premultiplying_each_sample_does() {
        // Colour and alpha that differ at every texel, transparent ones included.
        let image = |w: u32, h: u32| {
            let mut image = rgba(w, h, [0, 0, 0, 0]);
            for (i, c) in image.planes[0].data.iter_mut().enumerate() {
                *c = (i * 97 % 256) as u8;
            }
            Arc::new(image)
        };
        let (small, full) = (image(23, 17), image(40, 30));
        let background = Yuv::from_rgb(30, 160, 90);
        let (fw, fh) = (40, 30);
        let turned = Look {
            scale: 0.7,
            rotation: 33.0,
            opacity: 0.6,
            x: 0.4,
            ..look(Framing::Fit)
        };
        // The frame's size, moved 16 pixels left and 12 down: on whole pixels, partly off it.
        let moved = Look {
            x: 0.1,
            y: 0.9,
            ..look(Framing::Fit)
        };
        assert!(Mapping::new((40, 30), (fw, fh), &moved).shift().is_some());
        let layers = [
            (&small, look(Framing::Fit)),
            (&small, look(Framing::Fill)),
            (&small, turned),
            (&full, moved),
            (
                &full,
                Look {
                    opacity: 0.5,
                    ..moved
                },
            ),
            // Half a pixel off, at 0.7: every sample mixes four texels.
            (
                &full,
                Look {
                    x: 0.5 + 0.5 / 40.0,
                    y: 0.5 - 0.5 / 30.0,
                    opacity: 0.7,
                    ..look(Framing::Fit)
                },
            ),
            // Upright, a half turn, as the taps take it.
            (
                &small,
                Look {
                    rotation: 180.0,
                    scale: 0.9,
                    ..look(Framing::Fit)
                },
            ),
        ];
        let mut compositor = Compositor::new(fw, fh, background);
        let mut ties = 0;
        for (image, l) in layers {
            let f = compositor.compose(&[Layer {
                frame: image,
                look: l,
            }]);
            let (w, h) = (image.width, image.height);
            let map = Mapping::new((w, h), (fw, fh), &l);
            let want = |x: f64, y: f64, per_pixel: f64, c: usize, below: u8| {
                let (u, v) = map.source(x, y);
                let f = map.coverage(u, v, per_pixel) * l.opacity;
                let rgba = bilinear_premultiplied(
                    &image.planes[0],
                    w as usize,
                    h as usize,
                    u - 0.5,
                    v - 0.5,
                );
                let value = ycbcr_premultiplied(rgba)[c];
                f * value + (1.0 - f * rgba[3]) * f64::from(below)
            };
            let mut check = |got: u8, want: f64| {
                if got != (want + 0.5) as u8 {
                    // Only a value within half the fixed-point step of a tie may round the other
                    // way.
                    assert!(
                        (want.fract() - 0.5).abs() <= 0.5 / 256.0 + 1e-9,
                        "{got} for {want} ({l:?})"
                    );
                    ties += 1;
                }
            };
            for y in 0..fh as usize {
                for x in 0..fw as usize {
                    let want = want(x as f64 + 0.5, y as f64 + 0.5, 1.0, 0, background.y);
                    check(luma(&f, x, y), want);
                }
            }
            for j in 0..fh as usize / 2 {
                for i in 0..fw as usize / 2 {
                    let (x, y) = ((2 * i + 1) as f64, (2 * j + 1) as f64);
                    let (cb, cr) = chroma(&f, 2 * i, 2 * j);
                    check(cb, want(x, y, 0.5, 1, background.u));
                    check(cr, want(x, y, 0.5, 2, background.v));
                }
            }
        }
        // Of the 12 600 values, 2 round the other way today; a few more would still keep to
        // the rule, many more would mean the step is coarser than it says.
        assert!(ties <= 6, "{ties} samples round the other way");
    }

    #[test]
    fn the_framer_is_used_only_where_it_places_the_picture_exactly() {
        let hd = (1920, 1080);
        for (source, framing, exact) in [
            ((1920, 1080), Framing::Fill, true),
            ((1280, 720), Framing::Fill, true),
            ((1280, 720), Framing::Fit, true),
            ((3840, 2160), Framing::Fill, true),
            ((3840, 2160), Framing::Fit, true),
            // 4:3 fitted: 1440 × 1080 with bars of 240.
            ((640, 480), Framing::Fit, true),
            // A phone clip held upright: fitted 607.5 wide, filled from a 405-pixel band.
            ((720, 1280), Framing::Fit, false),
            ((720, 1280), Framing::Fill, false),
            ((1080, 1920), Framing::Fit, false),
            // 4:3 filled: an 810-row band from row 135, odd.
            ((1440, 1080), Framing::Fill, false),
            ((1279, 719), Framing::Fill, false),
            ((1366, 768), Framing::Fill, false),
        ] {
            assert_eq!(
                framer_places_exactly(source, hd, framing),
                exact,
                "{source:?} {framing:?}"
            );
        }
        // Exactly where the exact mapping's crop and corners are all on even pixels, as the
        // framer's always are; and exactly where the framer's own placement is the mapping's,
        // so a change to its rounding shows here.
        let sources = (1..=48).flat_map(|w| (1..=48).map(move |h| (w, h)));
        let hd_sources = [
            (1280, 720),
            (3840, 2160),
            (640, 480),
            (720, 1280),
            (1080, 1920),
            (1440, 1080),
            (1279, 719),
            (1366, 768),
            (4032, 3024),
            (1080, 1350),
            (1922, 1080),
            (1920, 1084),
        ];
        let cases = [(32, 18), (18, 32), (24, 24)]
            .into_iter()
            .flat_map(|frame| sources.clone().map(move |s| (s, frame)))
            .chain(hd_sources.into_iter().map(|s| (s, hd)));
        for (source, frame) in cases {
            for framing in [Framing::Fill, Framing::Fit] {
                let map = Mapping::new(source, frame, &look(framing));
                let even = map
                    .crop
                    .into_iter()
                    .chain(map.corners.into_iter().flatten())
                    .all(|v| v.fract() == 0.0 && v % 2.0 == 0.0);
                let exact = framer_places_exactly(source, frame, framing);
                assert_eq!(
                    exact,
                    even || source == frame,
                    "{source:?} on {frame:?}, {framing:?}"
                );
                let placed = Framer::placement(source, frame, framing);
                let ((cx, cy, cw, ch), (tx, ty, tw, th)) = (placed.crop, placed.target);
                let [top_left, _, _, bottom_right] = map.corners;
                let framer = [cx, cy, cx + cw, cy + ch].map(f64::from) == map.crop
                    && [tx, ty, tx + tw, ty + th].map(f64::from)
                        == [top_left[0], top_left[1], bottom_right[0], bottom_right[1]];
                assert_eq!(
                    exact,
                    framer || source == frame,
                    "{source:?} on {frame:?}, {framing:?}: the framer puts it at {placed:?}"
                );
            }
        }
    }

    #[test]
    fn luma_and_chroma_are_sampled_at_their_own_sites() {
        // Luma and chroma that differ at every sample, so a sample taken at the wrong place
        // shows.
        let mut p = nv12(8, 4, Yuv::from_rgb(0, 0, 0));
        for (i, y) in p.planes[0].data.iter_mut().enumerate() {
            *y = (16 + (i % 8) * 25 + i / 8) as u8;
        }
        for (i, c) in p.planes[1].data.iter_mut().enumerate() {
            *c = (40 + i * 11) as u8;
        }
        let p = Arc::new(p);
        let (y0, c0) = (&p.planes[0].data, &p.planes[1].data);
        let mean = |a: u8, b: u8| (u16::from(a) + u16::from(b)).div_ceil(2) as u8;
        let black = Yuv { y: 0, u: 0, v: 0 };
        // One pixel right: luma is the texel to the left; chroma, half a chroma sample left, is
        // the mean of two.
        let one = Look {
            x: 0.5 + 1.0 / 8.0,
            ..look(Framing::Fill)
        };
        let f = Compositor::new(8, 4, black).compose(&[Layer {
            frame: &p,
            look: one,
        }]);
        for x in 1..8 {
            assert_eq!(luma(&f, x, 1), y0[8 + x - 1], "luma {x}");
        }
        for i in 1..4 {
            let want = (
                mean(c0[2 * (i - 1)], c0[2 * i]),
                mean(c0[2 * (i - 1) + 1], c0[2 * i + 1]),
            );
            assert_eq!(chroma(&f, 2 * i, 0), want, "chroma {i}");
        }
        // Half a pixel right: luma is the mean of two texels.
        let half = Look {
            x: 0.5 + 0.5 / 8.0,
            ..look(Framing::Fill)
        };
        let f = Compositor::new(8, 4, black).compose(&[Layer {
            frame: &p,
            look: half,
        }]);
        for x in 1..8 {
            assert_eq!(luma(&f, x, 1), mean(y0[8 + x - 1], y0[8 + x]), "luma {x}");
        }
    }

    #[test]
    fn the_background_shows_where_no_layer_is_and_later_layers_go_on_top() {
        let bg = Yuv::from_rgb(10, 20, 30);
        let (red, blue) = (Yuv::from_rgb(255, 0, 0), Yuv::from_rgb(0, 0, 255));
        let bottom = Arc::new(nv12(16, 16, red));
        let top = Arc::new(nv12(16, 16, blue));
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

    /// An NV12 frame whose luma and chroma differ at every sample, so a sample taken from the
    /// wrong place shows.
    fn busy_video(width: u32, height: u32) -> Arc<VideoFrame> {
        let mut frame = nv12(width, height, Yuv::from_rgb(0, 0, 0));
        for (i, y) in frame.planes[0].data.iter_mut().enumerate() {
            *y = (16 + i * 37 % 211) as u8;
        }
        for (i, c) in frame.planes[1].data.iter_mut().enumerate() {
            *c = (20 + i * 53 % 217) as u8;
        }
        Arc::new(frame)
    }

    /// An RGBA image whose colour and alpha differ at every texel, transparent ones included.
    fn busy_image(width: u32, height: u32) -> Arc<VideoFrame> {
        let mut image = rgba(width, height, [0, 0, 0, 0]);
        for (i, c) in image.planes[0].data.iter_mut().enumerate() {
            *c = (i * 97 % 256) as u8;
        }
        Arc::new(image)
    }

    /// A layer's picture and look.
    type Shown<'a> = (&'a Arc<VideoFrame>, Look);

    #[test]
    fn taps_and_split_rows_compose_every_sample_as_the_rule_does() {
        let portrait = busy_video(36, 64);
        let four_three = busy_video(72, 54);
        let (odd, odd_wide) = (busy_video(37, 23), busy_video(101, 57));
        let own = busy_video(96, 54);
        let (badge, photo, wide_image) =
            (busy_image(23, 17), busy_image(31, 40), busy_image(96, 54));
        let plain = look;
        let with = |base: Look, change: &dyn Fn(&mut Look)| {
            let mut l = base;
            change(&mut l);
            l
        };
        let faint = with(plain(Framing::Fit), &|l| l.opacity = 0.6);
        let faint_fill = with(plain(Framing::Fill), &|l| l.opacity = 0.7);
        let moved = with(plain(Framing::Fill), &|l| {
            (l.scale, l.x, l.y, l.opacity) = (0.7, 0.3, 0.6, 0.8);
        });
        let half_turn = with(plain(Framing::Fit), &|l| {
            (l.rotation, l.scale) = (180.0, 0.9)
        });
        let turned = with(plain(Framing::Fit), &|l| {
            (l.rotation, l.scale, l.opacity) = (33.0, 0.8, 0.9);
        });
        let quarter = with(plain(Framing::Fill), &|l| {
            (l.rotation, l.scale) = (90.0, 0.6)
        });
        // On whole pixels: 24 left and 13 down, and one pixel right (odd for chroma).
        let shifted = with(plain(Framing::Fit), &|l| (l.x, l.y) = (0.25, 0.75));
        let one_right = with(plain(Framing::Fit), &|l| l.x = 0.5 + 1.0 / 96.0);
        let half_right = with(plain(Framing::Fit), &|l| {
            (l.x, l.opacity) = (0.5 + 0.5 / 96.0, 0.9);
        });
        let corner = with(plain(Framing::Fit), &|l| {
            (l.scale, l.x, l.y) = (0.3, 0.85, 0.2)
        });
        let cases: Vec<(&str, Vec<Shown<'_>>)> = vec![
            ("portrait fit", vec![(&portrait, plain(Framing::Fit))]),
            ("portrait fill", vec![(&portrait, plain(Framing::Fill))]),
            ("4:3 fill", vec![(&four_three, plain(Framing::Fill))]),
            ("odd fill", vec![(&odd, plain(Framing::Fill))]),
            ("odd fit", vec![(&odd, plain(Framing::Fit))]),
            ("odd wide fill", vec![(&odd_wide, plain(Framing::Fill))]),
            ("opacity", vec![(&portrait, faint)]),
            ("scaled and moved", vec![(&odd_wide, moved)]),
            ("half turn", vec![(&portrait, half_turn)]),
            ("turned", vec![(&four_three, turned)]),
            ("quarter turn", vec![(&odd, quarter)]),
            ("whole pixels", vec![(&own, shifted)]),
            ("one pixel right", vec![(&own, one_right)]),
            ("half a pixel right", vec![(&own, half_right)]),
            ("image fit", vec![(&badge, plain(Framing::Fit))]),
            ("image fill", vec![(&photo, faint_fill)]),
            ("image on whole pixels", vec![(&wide_image, shifted)]),
            ("image half a pixel right", vec![(&wide_image, half_right)]),
            ("image turned", vec![(&photo, turned)]),
            (
                "layers",
                vec![
                    (&portrait, plain(Framing::Fill)),
                    (&four_three, moved),
                    (&badge, corner),
                    (&odd, turned),
                    (&photo, half_turn),
                    (&badge, faint),
                    (&wide_image, one_right),
                ],
            ),
        ];
        let background = Yuv::from_rgb(30, 160, 90);
        for (fw, fh) in [(96, 54), (54, 96)] {
            for (name, case) in &cases {
                let layers: Vec<Layer<'_>> = case
                    .iter()
                    .map(|&(frame, look)| Layer { frame, look })
                    .collect();
                let mut reference = Compositor::new(fw, fh, background);
                (reference.per_sample, reference.threads) = (true, 1);
                let want = reference.compose(&layers);
                let mut fast = Compositor::new(fw, fh, background);
                (fast.threads, fast.split_from) = (3, 0);
                for _ in 0..2 {
                    // Twice: the second from the images and layouts kept.
                    let got = fast.compose(&layers);
                    assert!(got.planes == want.planes, "{name} on {fw} × {fh}");
                }
                // Each upright layer took its taps, each turned one the rule sample by sample.
                for (layer, layout) in layers.iter().zip(&fast.layouts) {
                    let turn = layer.look.rotation.rem_euclid(180.0);
                    assert_eq!(layout.taps.is_some(), turn == 0.0, "{name}");
                }
            }
        }
    }

    #[test]
    fn the_same_image_on_two_layers_is_made_ready_once() {
        assert_eq!(size_of::<Texel>(), 8);
        let image = busy_image(23, 17);
        // The same file on another track is decoded again: other memory, the same pixels.
        let again = Arc::new(VideoFrame::clone(&image));
        let mut other = VideoFrame::clone(&image);
        other.planes[0].data[200] ^= 1;
        let other = Arc::new(other);
        let (left, right) = (
            Look {
                scale: 0.5,
                x: 0.3,
                ..look(Framing::Fit)
            },
            Look {
                scale: 0.5,
                x: 0.7,
                opacity: 0.8,
                ..look(Framing::Fit)
            },
        );
        let background = Yuv::from_rgb(10, 20, 30);
        let mut compositor = Compositor::new(40, 20, background);
        let both = compositor.compose(&[
            Layer {
                frame: &image,
                look: left,
            },
            Layer {
                frame: &again,
                look: right,
            },
        ]);
        assert_eq!((compositor.prepared, compositor.images_held()), (1, 1));
        // As if both layers were the one decoded image.
        let one = Compositor::new(40, 20, background).compose(&[
            Layer {
                frame: &image,
                look: left,
            },
            Layer {
                frame: &image,
                look: right,
            },
        ]);
        assert_eq!(both, one);
        // Still shown on one track, it stays ready; one byte apart is another image.
        compositor.compose(&[Layer {
            frame: &again,
            look: right,
        }]);
        assert_eq!(compositor.prepared, 1);
        assert_eq!(compositor.images[0].sources.len(), 1);
        compositor.compose(&[
            Layer {
                frame: &again,
                look: left,
            },
            Layer {
                frame: &other,
                look: right,
            },
        ]);
        assert_eq!((compositor.prepared, compositor.images_held()), (2, 2));
        // Gone from the frame, it is let go.
        compositor.compose(&[Layer {
            frame: &other,
            look: right,
        }]);
        assert_eq!(compositor.images_held(), 1);
        compositor.compose(&[]);
        assert_eq!(compositor.images_held(), 0);
        compositor.compose(&[Layer {
            frame: &other,
            look: right,
        }]);
        compositor.forget_images();
        assert_eq!(compositor.images_held(), 0);
    }
}
