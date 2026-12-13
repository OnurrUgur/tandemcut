//! Our own small `bindgen` bindings to libass, used to draw subtitles and text layers. libass
//! is ISC; FriBidi in its dependency chain is LGPL and linked dynamically. See decision D4.
//!
//! [`Library`] holds fonts, [`Track`] holds one `.ass` script, and a [`Renderer`] draws a track
//! at a time as [`Image`]s: alpha bitmaps with one color each. [`blend_nv12`] puts them on a
//! frame of the CPU render path.
//!
//! None of these types is `Send`: libass allows one thread per library at a time, so the render
//! stage that draws subtitles creates its own.

// The one crate that calls C directly; every `unsafe` block below says why it is sound.
#![allow(unsafe_code)]

use std::ffi::{CString, c_char, c_int, c_void};
use std::marker::PhantomData;
use std::path::Path;
use std::ptr::{self, NonNull};

mod sys {
    #![allow(
        non_camel_case_types,
        non_upper_case_globals,
        non_snake_case,
        dead_code
    )]
    #![allow(clippy::all, clippy::pedantic)]
    include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
}

mod font;

pub use font::font_name;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("libass could not start")]
    Init,
    #[error("libass could not start a renderer")]
    Renderer,
    #[error("libass could not read the subtitles")]
    Read,
    #[error("text for libass cannot contain a NUL character")]
    Nul,
}

/// libass's version as it numbers it, `0xMMmmpppp` with a build number in the low bits, as linked
/// at run time.
pub fn version() -> u32 {
    // SAFETY: takes nothing and returns a number.
    let version = unsafe { sys::ass_library_version() };
    version as u32
}

/// Fonts, and the shared state of the tracks and renderers made from it.
pub struct Library {
    raw: NonNull<sys::ASS_Library>,
}

impl Library {
    pub fn new() -> Result<Library, Error> {
        // SAFETY: takes nothing; a null return is handled.
        let raw = NonNull::new(unsafe { sys::ass_library_init() }).ok_or(Error::Init)?;
        // SAFETY: `raw` is a live library. The callback ignores its arguments, so it is sound
        // whatever type this platform gives `va_list`.
        unsafe { sys::ass_set_message_cb(raw.as_ptr(), quiet(), ptr::null_mut()) };
        Ok(Library { raw })
    }

    /// Makes a font file's contents available to tracks by the family name inside the file.
    /// `name` only labels it in libass's messages.
    pub fn add_font(&mut self, name: &str, data: &[u8]) -> Result<(), Error> {
        let name = CString::new(name).map_err(|_| Error::Nul)?;
        let size = c_int::try_from(data.len()).map_err(|_| Error::Read)?;
        // SAFETY: `raw` is live; libass copies `name` and `data` before returning.
        unsafe {
            sys::ass_add_font(
                self.raw.as_ptr(),
                name.as_ptr(),
                data.as_ptr().cast::<c_char>(),
                size,
            );
        }
        Ok(())
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: every renderer and track borrows the library, so none is left.
        unsafe { sys::ass_library_done(self.raw.as_ptr()) };
    }
}

/// A callback that drops libass's messages: its default one writes font lookups to stderr.
fn quiet<A>() -> Option<unsafe extern "C" fn(c_int, *const c_char, A, *mut c_void)> {
    unsafe extern "C" fn ignore<A>(_: c_int, _: *const c_char, _: A, _: *mut c_void) {}
    Some(ignore::<A>)
}

/// How a renderer finds fonts that a track names.
#[derive(Debug, Clone, Default)]
pub struct Fonts<'a> {
    /// The font file to draw with when no font of the named family is found.
    pub fallback_file: Option<&'a Path>,
    /// The family to look for when no font of the named family is found.
    pub fallback_family: Option<&'a str>,
    /// Whether to look among the fonts installed on the computer (CoreText on macOS, fontconfig
    /// elsewhere), after the library's own. Without it, only the library's fonts and
    /// `fallback_file` are used, which draws the same everywhere.
    pub system: bool,
}

/// One `.ass` script.
pub struct Track<'l> {
    raw: NonNull<sys::ASS_Track>,
    /// The library it was read with, which a renderer must share (see [`Renderer::render`]).
    library: NonNull<sys::ASS_Library>,
    _library: PhantomData<&'l Library>,
}

impl<'l> Track<'l> {
    /// Reads a script in the `.ass` format, such as `tandemcut_core::caption::to_ass` writes.
    pub fn from_ass(library: &'l Library, ass: &str) -> Result<Track<'l>, Error> {
        // libass may write into the buffer while it reads, and older releases want it ended
        // with a NUL; a copy covers both.
        let mut buffer = Vec::with_capacity(ass.len() + 1);
        buffer.extend_from_slice(ass.as_bytes());
        buffer.push(0);
        // SAFETY: `library` is live; the buffer is valid, NUL-ended and writable, and is not
        // used by libass after it returns. A null codepage means UTF-8.
        let raw = unsafe {
            sys::ass_read_memory(
                library.raw.as_ptr(),
                buffer.as_mut_ptr().cast::<c_char>(),
                ass.len(),
                ptr::null_mut(),
            )
        };
        Ok(Track {
            raw: NonNull::new(raw).ok_or(Error::Read)?,
            library: library.raw,
            _library: PhantomData,
        })
    }

    /// How many events (lines shown for a time) the script has.
    pub fn events(&self) -> usize {
        // SAFETY: `raw` is a live track; `n_events` is a plain field.
        let count = unsafe { self.raw.as_ref().n_events };
        usize::try_from(count).unwrap_or(0)
    }
}

impl Drop for Track<'_> {
    fn drop(&mut self) {
        // SAFETY: `raw` is live and freed once; images borrowing it are gone (see `render`).
        unsafe { sys::ass_free_track(self.raw.as_ptr()) };
    }
}

/// Glyphs kept in each renderer's cache. libass keeps 10,000 by default.
const GLYPH_CACHE_ITEMS: c_int = 1000;

/// Megabytes of drawn glyphs each renderer keeps (half that again for combined images). With
/// libass's far larger default, the ten-minute 1080p benchmark with 300 captions peaked about
/// 50 MB higher than without captions; with 16 it stayed within a few MB, at the same speed,
/// since a caption's glyphs are needed again only while it shows.
const BITMAP_CACHE_MB: c_int = 16;

/// Draws tracks on frames of one size. Its glyph caches are kept small, so memory stays level
/// through a long render.
pub struct Renderer<'l> {
    raw: NonNull<sys::ASS_Renderer>,
    library: NonNull<sys::ASS_Library>,
    _library: PhantomData<&'l Library>,
}

impl<'l> Renderer<'l> {
    /// A renderer for `width` × `height` frames. The script's `PlayResX` and `PlayResY` are
    /// scaled to that size.
    pub fn new(
        library: &'l Library,
        width: u32,
        height: u32,
        fonts: &Fonts<'_>,
    ) -> Result<Renderer<'l>, Error> {
        let (w, h) = (
            c_int::try_from(width).map_err(|_| Error::Renderer)?,
            c_int::try_from(height).map_err(|_| Error::Renderer)?,
        );
        let file = fonts
            .fallback_file
            .map(|p| CString::new(p.to_string_lossy().into_owned()))
            .transpose()
            .map_err(|_| Error::Nul)?;
        let family = fonts
            .fallback_family
            .map(CString::new)
            .transpose()
            .map_err(|_| Error::Nul)?;
        let provider = if fonts.system {
            sys::ASS_DefaultFontProvider_ASS_FONTPROVIDER_AUTODETECT
        } else {
            sys::ASS_DefaultFontProvider_ASS_FONTPROVIDER_NONE
        };
        // SAFETY: `library` is live; a null return is handled.
        let raw = NonNull::new(unsafe { sys::ass_renderer_init(library.raw.as_ptr()) })
            .ok_or(Error::Renderer)?;
        let renderer = Renderer {
            raw,
            library: library.raw,
            _library: PhantomData,
        };
        // SAFETY: `raw` is a live renderer; the strings outlive the call, and libass copies
        // them. `update` 1 builds fontconfig's cache now rather than on the first frame.
        unsafe {
            sys::ass_set_frame_size(raw.as_ptr(), w, h);
            sys::ass_set_storage_size(raw.as_ptr(), w, h);
            sys::ass_set_cache_limits(raw.as_ptr(), GLYPH_CACHE_ITEMS, BITMAP_CACHE_MB);
            sys::ass_set_fonts(
                raw.as_ptr(),
                file.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                family.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
                provider as c_int,
                ptr::null(),
                1,
            );
        }
        Ok(renderer)
    }

    /// The images that show `track` at `ms` milliseconds, bottom first. They stay valid until
    /// the next call, which the borrows enforce.
    ///
    /// # Panics
    ///
    /// When `track` was read with another [`Library`] than this renderer's. The borrows only
    /// make both outlive their libraries, so this is checked here.
    pub fn render<'r>(&'r mut self, track: &'r mut Track<'l>, ms: i64) -> Images<'r> {
        assert_eq!(
            self.library, track.library,
            "the track was read with another libass library than the renderer's"
        );
        let mut change: c_int = 0;
        // SAFETY: renderer and track are live (each borrows its library) and come from the
        // same library (checked above); libass owns the returned list until the next call on
        // this renderer.
        let first = unsafe {
            sys::ass_render_frame(self.raw.as_ptr(), track.raw.as_ptr(), ms, &raw mut change)
        };
        Images {
            next: first,
            changed: change != 0,
            _frame: PhantomData,
        }
    }
}

impl Drop for Renderer<'_> {
    fn drop(&mut self) {
        // SAFETY: `raw` is live and freed once; images borrowing it are gone.
        unsafe { sys::ass_renderer_done(self.raw.as_ptr()) };
    }
}

/// The images of one rendered moment.
pub struct Images<'r> {
    next: *const sys::ASS_Image,
    changed: bool,
    _frame: PhantomData<&'r ()>,
}

impl Images<'_> {
    /// Whether the picture may differ from the one drawn by the previous call. `false` means
    /// the previous frame's subtitles can be reused.
    pub fn changed(&self) -> bool {
        self.changed
    }
}

impl<'r> Iterator for Images<'r> {
    type Item = Image<'r>;

    fn next(&mut self) -> Option<Image<'r>> {
        loop {
            // SAFETY: the list belongs to the renderer, which `'r` keeps borrowed and unused.
            let image = unsafe { self.next.as_ref() }?;
            self.next = image.next;
            let (Ok(width), Ok(height), Ok(stride)) = (
                usize::try_from(image.w),
                usize::try_from(image.h),
                usize::try_from(image.stride),
            ) else {
                continue;
            };
            if width == 0 || height == 0 || image.bitmap.is_null() {
                continue;
            }
            // The last row may be cut short of the stride.
            let len = stride * (height - 1) + width;
            // SAFETY: libass gives `stride * (h - 1) + w` readable bytes, alive while `'r` is.
            let bitmap = unsafe { std::slice::from_raw_parts(image.bitmap, len) };
            return Some(Image {
                x: image.dst_x,
                y: image.dst_y,
                width,
                height,
                stride,
                bitmap,
                color: Rgba::from_libass(image.color),
            });
        }
    }
}

/// An alpha bitmap drawn in one color.
#[derive(Debug, Clone, Copy)]
pub struct Image<'r> {
    /// Top left corner on the frame.
    pub x: i32,
    pub y: i32,
    pub width: usize,
    pub height: usize,
    /// Bytes from one row of `bitmap` to the next.
    pub stride: usize,
    /// Coverage, 0 (none) to 255 (full), row by row.
    pub bitmap: &'r [u8],
    pub color: Rgba,
}

/// A color with its opacity, 255 opaque.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    /// libass hands colors as `0xRRGGBBTT`, where `TT` is transparency (0 opaque), the reverse
    /// of the `&HAABBGGRR` order its scripts are written in.
    fn from_libass(color: u32) -> Rgba {
        let [r, g, b, t] = color.to_be_bytes();
        Rgba {
            r,
            g,
            b,
            a: 255 - t,
        }
    }

    /// Luma and the two chroma values in BT.709, limited range: what the MP4 writer tags its
    /// video as.
    fn yuv(self) -> [u8; 3] {
        let [r, g, b] = [self.r, self.g, self.b].map(|c| f64::from(c) / 255.0);
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let u = (b - y) / 1.8556;
        let v = (r - y) / 1.5748;
        let byte = |x: f64| x.round().clamp(0.0, 255.0) as u8;
        [
            byte(16.0 + 219.0 * y),
            byte(128.0 + 224.0 * u),
            byte(128.0 + 224.0 * v),
        ]
    }
}

/// An NV12 frame to draw on: a luma plane, then a plane of interleaved chroma pairs at half the
/// width and height.
pub struct Nv12<'f> {
    pub width: usize,
    pub height: usize,
    pub luma: &'f mut [u8],
    pub luma_stride: usize,
    pub chroma: &'f mut [u8],
    pub chroma_stride: usize,
}

/// Draws `images` on `frame` in order, each over what is there. A pixel's alpha is its coverage
/// times the image's opacity; luma takes it pixel by pixel, and each chroma pair takes the mean
/// alpha of the 2 × 2 pixels it covers (premultiplied: the color weighs in only where there is
/// ink). At the right or bottom edge of an odd-sized frame a chroma pair covers fewer pixels, and
/// the mean is over those. Parts outside the frame are left out.
pub fn blend_nv12<'r>(images: impl IntoIterator<Item = Image<'r>>, frame: &mut Nv12<'_>) {
    let (w, h) = (frame.width, frame.height);
    // Per chroma sample: summed alpha of its four pixels, for the current image.
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut cover: Vec<u16> = Vec::new();
    for image in images {
        let [y_ink, u_ink, v_ink] = image.color.yuv();
        let opacity = u32::from(image.color.a);
        if opacity == 0 {
            continue;
        }
        // The part of the image on the frame, in frame pixels.
        let left = i64::from(image.x).max(0);
        let top = i64::from(image.y).max(0);
        let right = (i64::from(image.x) + image.width as i64).min(w as i64);
        let bottom = (i64::from(image.y) + image.height as i64).min(h as i64);
        if left >= right || top >= bottom {
            continue;
        }
        let (left, top, right, bottom) =
            (left as usize, top as usize, right as usize, bottom as usize);
        let (cx0, cy0) = (left / 2, top / 2);
        let (cx1, cy1) = (right.div_ceil(2), bottom.div_ceil(2));
        let cwidth = cx1 - cx0;
        cover.clear();
        cover.resize(cwidth * (cy1 - cy0), 0);
        for fy in top..bottom {
            let row = (fy as i64 - i64::from(image.y)) as usize * image.stride;
            let luma = &mut frame.luma[fy * frame.luma_stride..];
            for fx in left..right {
                let coverage =
                    u32::from(image.bitmap[row + (fx as i64 - i64::from(image.x)) as usize]);
                if coverage == 0 {
                    continue;
                }
                let alpha = (coverage * opacity + 127) / 255;
                luma[fx] = mix(luma[fx], y_ink, alpha);
                cover[(fy / 2 - cy0) * cwidth + (fx / 2 - cx0)] += alpha as u16;
            }
        }
        for cy in cy0..cy1.min(ch) {
            let pairs = &mut frame.chroma[cy * frame.chroma_stride..];
            for cx in cx0..cx1.min(cw) {
                let sum = u32::from(cover[(cy - cy0) * cwidth + (cx - cx0)]);
                if sum == 0 {
                    continue;
                }
                // Pixels under this chroma pair that exist: 4, or fewer at an odd edge.
                let pixels = ((w - 2 * cx).min(2) * (h - 2 * cy).min(2)) as u32;
                let alpha = (sum + pixels / 2) / pixels;
                pairs[2 * cx] = mix(pairs[2 * cx], u_ink, alpha);
                pairs[2 * cx + 1] = mix(pairs[2 * cx + 1], v_ink, alpha);
            }
        }
    }
}

/// `under` covered by `ink` at `alpha` (0 to 255), rounded.
fn mix(under: u8, ink: u8, alpha: u32) -> u8 {
    ((u32::from(under) * (255 - alpha) + u32::from(ink) * alpha + 127) / 255) as u8
}

/// What the borrows forbid, checked by the compiler: each block below must fail to compile, and
/// the first one shows the same calls used rightly.
///
/// ```
/// use tandemcut_ass::{Fonts, Library, Renderer, Track};
/// # fn main() -> Result<(), tandemcut_ass::Error> {
/// let mut library = Library::new()?;
/// library.add_font("font", &[])?;
/// let mut track = Track::from_ass(&library, "[Script Info]\nScriptType: v4.00+\n")?;
/// let mut renderer = Renderer::new(&library, 64, 64, &Fonts::default())?;
/// let images: Vec<_> = renderer.render(&mut track, 0).collect();
/// drop(images);
/// let again = renderer.render(&mut track, 1).count();
/// # let _ = again;
/// # Ok(())
/// # }
/// ```
///
/// Images of one moment are gone once the renderer draws the next:
///
/// ```compile_fail
/// # use tandemcut_ass::{Fonts, Library, Renderer, Track};
/// # fn main() -> Result<(), tandemcut_ass::Error> {
/// # let library = Library::new()?;
/// # let mut track = Track::from_ass(&library, "[Script Info]\nScriptType: v4.00+\n")?;
/// # let mut renderer = Renderer::new(&library, 64, 64, &Fonts::default())?;
/// let first = renderer.render(&mut track, 0);
/// let second = renderer.render(&mut track, 1);
/// drop(first);
/// # drop(second);
/// # Ok(())
/// # }
/// ```
///
/// Images do not outlive their renderer:
///
/// ```compile_fail
/// # use tandemcut_ass::{Fonts, Library, Renderer, Track};
/// # fn main() -> Result<(), tandemcut_ass::Error> {
/// # let library = Library::new()?;
/// # let mut track = Track::from_ass(&library, "[Script Info]\nScriptType: v4.00+\n")?;
/// let images: Vec<_> = {
///     let mut renderer = Renderer::new(&library, 64, 64, &Fonts::default())?;
///     renderer.render(&mut track, 0).collect()
/// };
/// # drop(images);
/// # Ok(())
/// # }
/// ```
///
/// Nor their track:
///
/// ```compile_fail
/// # use tandemcut_ass::{Fonts, Library, Renderer, Track};
/// # fn main() -> Result<(), tandemcut_ass::Error> {
/// # let library = Library::new()?;
/// # let mut renderer = Renderer::new(&library, 64, 64, &Fonts::default())?;
/// let mut track = Track::from_ass(&library, "[Script Info]\nScriptType: v4.00+\n")?;
/// let images = renderer.render(&mut track, 0);
/// drop(track);
/// # drop(images);
/// # Ok(())
/// # }
/// ```
///
/// A library outlives its tracks:
///
/// ```compile_fail
/// # use tandemcut_ass::{Library, Track};
/// # fn main() -> Result<(), tandemcut_ass::Error> {
/// let library = Library::new()?;
/// let track = Track::from_ass(&library, "[Script Info]\nScriptType: v4.00+\n")?;
/// drop(library);
/// # drop(track);
/// # Ok(())
/// # }
/// ```
///
/// And its renderers:
///
/// ```compile_fail
/// # use tandemcut_ass::{Fonts, Library, Renderer};
/// # fn main() -> Result<(), tandemcut_ass::Error> {
/// let library = Library::new()?;
/// let renderer = Renderer::new(&library, 64, 64, &Fonts::default())?;
/// drop(library);
/// # drop(renderer);
/// # Ok(())
/// # }
/// ```
///
/// Fonts are added before tracks or renderers are made, not while they live:
///
/// ```compile_fail
/// # use tandemcut_ass::{Library, Track};
/// # fn main() -> Result<(), tandemcut_ass::Error> {
/// let mut library = Library::new()?;
/// let track = Track::from_ass(&library, "[Script Info]\nScriptType: v4.00+\n")?;
/// library.add_font("late", &[])?;
/// # drop(track);
/// # Ok(())
/// # }
/// ```
///
/// No libass object goes to another thread:
///
/// ```compile_fail
/// fn send<T: Send>(_: T) {}
/// send(tandemcut_ass::Library::new());
/// ```
///
/// ```compile_fail
/// fn share<T: Sync>(_: &T) {}
/// let library = tandemcut_ass::Library::new().unwrap();
/// share(&library);
/// ```
///
/// ```compile_fail
/// # use tandemcut_ass::{Library, Track};
/// fn send<T: Send>(_: T) {}
/// let library = Library::new().unwrap();
/// send(Track::from_ass(&library, "[Script Info]\nScriptType: v4.00+\n").unwrap());
/// ```
///
/// ```compile_fail
/// # use tandemcut_ass::{Fonts, Library, Renderer};
/// fn send<T: Send>(_: T) {}
/// let library = Library::new().unwrap();
/// send(Renderer::new(&library, 64, 64, &Fonts::default()).unwrap());
/// ```
///
/// ```compile_fail
/// # use tandemcut_ass::{Fonts, Library, Renderer, Track};
/// fn send<T: Send>(_: T) {}
/// let library = Library::new().unwrap();
/// let mut track = Track::from_ass(&library, "[Script Info]\nScriptType: v4.00+\n").unwrap();
/// let mut renderer = Renderer::new(&library, 64, 64, &Fonts::default()).unwrap();
/// send(renderer.render(&mut track, 0));
/// ```
#[allow(dead_code)]
mod misuse {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "another libass library")]
    fn a_track_from_another_library_is_refused() {
        let (a, b) = (Library::new().unwrap(), Library::new().unwrap());
        let mut track = Track::from_ass(&b, "[Script Info]\nScriptType: v4.00+\n").unwrap();
        let mut renderer = Renderer::new(&a, 64, 64, &Fonts::default()).unwrap();
        let _ = renderer.render(&mut track, 0).count();
    }

    #[test]
    fn libass_colors_turn_transparency_into_opacity() {
        let c = Rgba::from_libass(0x11_22_33_00);
        assert_eq!(
            c,
            Rgba {
                r: 0x11,
                g: 0x22,
                b: 0x33,
                a: 255
            }
        );
        assert_eq!(Rgba::from_libass(0xFF_FF_FF_FF).a, 0);
    }

    #[test]
    fn colors_use_bt709_limited_range() {
        let white = Rgba {
            r: 255,
            g: 255,
            b: 255,
            a: 255,
        };
        let black = Rgba {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
        };
        assert_eq!(white.yuv(), [235, 128, 128]);
        assert_eq!(black.yuv(), [16, 128, 128]);
        // BT.601 would give luma 188 for this yellow.
        let yellow = Rgba {
            r: 0xFF,
            g: 0xD4,
            b: 0x00,
            a: 255,
        };
        assert_eq!(yellow.yuv(), [193, 31, 155]);
    }

    #[test]
    fn an_image_hanging_off_the_frame_is_cut_and_chroma_takes_the_mean_alpha() {
        // A 3 × 3 white square with its top left pixel at (-1, -1): only (0..2, 0..2) lands.
        let bitmap = [255u8; 9];
        let image = Image {
            x: -1,
            y: -1,
            width: 3,
            height: 3,
            stride: 3,
            bitmap: &bitmap,
            color: Rgba {
                r: 255,
                g: 255,
                b: 255,
                a: 255,
            },
        };
        let mut luma = vec![16u8; 4 * 4];
        let mut chroma = vec![128u8; 2 * 2 * 2];
        // Red under it, so the chroma change shows.
        for pair in chroma.chunks_mut(2) {
            pair.copy_from_slice(&[100, 200]);
        }
        let mut frame = Nv12 {
            width: 4,
            height: 4,
            luma: &mut luma,
            luma_stride: 4,
            chroma: &mut chroma,
            chroma_stride: 4,
        };
        blend_nv12([image], &mut frame);
        #[rustfmt::skip]
        assert_eq!(luma, [
            235, 235, 16, 16,
            235, 235, 16, 16,
            16,  16,  16, 16,
            16,  16,  16, 16,
        ]);
        // The top left chroma pair is covered by all four of its pixels, the others by none.
        assert_eq!(chroma, [128, 128, 100, 200, 100, 200, 100, 200]);
    }

    #[test]
    fn at_the_edge_of_an_odd_sized_frame_chroma_takes_the_mean_of_the_pixels_that_exist() {
        // A 3 × 3 frame: its right chroma column covers one luma column, its bottom chroma row
        // one luma row. A white column on the frame's last luma column covers all of them.
        let bitmap = [255u8; 3];
        let image = Image {
            x: 2,
            y: 0,
            width: 1,
            height: 3,
            stride: 1,
            bitmap: &bitmap,
            color: Rgba {
                r: 255,
                g: 255,
                b: 255,
                a: 255,
            },
        };
        let mut luma = vec![16u8; 3 * 3];
        // Chroma rows padded to 4 bytes, red under it.
        let mut chroma = [100u8, 200].repeat(2 * 2);
        let mut frame = Nv12 {
            width: 3,
            height: 3,
            luma: &mut luma,
            luma_stride: 3,
            chroma: &mut chroma,
            chroma_stride: 4,
        };
        blend_nv12([image], &mut frame);
        #[rustfmt::skip]
        assert_eq!(luma, [
            16, 16, 235,
            16, 16, 235,
            16, 16, 235,
        ]);
        // Left pairs: no ink. Right pairs: fully covered, so fully white, the bottom right one
        // (one pixel) as much as the top right one (two).
        assert_eq!(chroma, [100, 200, 128, 128, 100, 200, 128, 128]);
    }
}
