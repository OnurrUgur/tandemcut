# tandemcut-ass

Our own small `bindgen` bindings to libass, used to draw subtitles and text layers. libass is ISC; FriBidi in its dependency chain is LGPL and linked dynamically. See decision D4 and [THIRD_PARTY/libass/NOTICE.md](../../THIRD_PARTY/libass/NOTICE.md).

- `Library`: fonts (`add_font` takes a font file's contents).
- `Track::from_ass`: one `.ass` script, such as `tandemcut_core::caption::to_ass` writes for a subtitle track.
- `Renderer`: draws a track at a time for one frame size, as alpha bitmaps with one color each. `Fonts` says where fonts come from when the named family is missing: a fallback file, a fallback family, and whether to look among the computer's fonts.
- `blend_nv12`: puts those images on an NV12 frame of the CPU render path, colors in BT.709 limited range.

The bindings are generated at build time from the installed headers, found with pkg-config: `brew install libass` on macOS, `libass-dev` on Debian and Ubuntu.

`tests/golden.rs` compares our frames with the ones FFmpeg's own `ass` filter draws from the same script and font, so it needs the `ffmpeg` command.
