# tandemcut-ass

Our own small `bindgen` bindings to libass, used to draw subtitles and text layers. libass is ISC; FriBidi in its dependency chain is LGPL and linked dynamically. See decision D4 and [THIRD_PARTY/libass/NOTICE.md](../../THIRD_PARTY/libass/NOTICE.md).

- `Library`: fonts (`add_font` takes a font file's contents).
- `Track::from_ass`: one `.ass` script, such as `tandemcut_core::caption::to_ass` writes for a subtitle track.
- `Renderer`: draws a track at a time for one frame size, as alpha bitmaps with one color each. Its glyph caches are kept small (16 MB of drawn glyphs, far below libass's default), so memory stays level through a long render. `Fonts` says where fonts come from when the named family is missing: a fallback file, a fallback family, and whether to look among the computer's fonts.
- `blend_nv12`: puts those images on an NV12 frame of the CPU render path, colors in BT.709 limited range.
- `font_name`: the name a script finds a font file by (its full name, else its family), read from the file's `name` table; a collection (`.ttc`) is named by its Regular face when it has one (by its typographic style, ID 17, where a face gives one), else its first, and libass adds every face. A project names fonts by asset, so the render uses it to write scripts.

The borrows keep libass's rules: a track and a renderer outlive neither their library nor each other's images, fonts are added before anything is made from the library, and nothing goes to another thread. The `compile_fail` doctests on `misuse` in `src/lib.rs` check each of these; `render` panics if a track comes from another library than the renderer's.

The bindings are generated at build time from the installed headers, found with pkg-config: `brew install libass` on macOS, `libass-dev` on Debian and Ubuntu.

Tests draw with the committed font `tests/fonts/DejaVuSans.ttf` (license in `THIRD_PARTY/dejavu`) and system fonts off, so every machine draws the same picture.

- `tests/golden.rs` compares our frames with goldens in `tests/goldens/` that FFmpeg's own `ass` filter drew from the same scripts on Linux. Where FFmpeg has the `ass` filter (Debian and Ubuntu; Homebrew's FFmpeg has none), `cargo test -p tandemcut-ass --test golden -- --ignored` checks the goldens against FFmpeg, and `TANDEMCUT_BLESS_GOLDENS=1` with the same command makes them again.
- `tests/draw.rs` checks `blend_nv12` against a plain floating-point reference blender and checks what each picture must show.
