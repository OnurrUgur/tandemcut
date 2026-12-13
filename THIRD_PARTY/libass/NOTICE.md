# libass and the libraries it uses

TandemCut draws subtitles and text with [libass](https://github.com/libass/libass) (decision D4),
through our own bindings in `crates/tandemcut-ass`. libass and the libraries below are C
libraries, linked dynamically. None of their code is copied into TandemCut.

| Library | What it does for libass | License | Notes |
|---|---|---|---|
| [libass](https://github.com/libass/libass) | Lays out and draws `.ass` subtitles | ISC | |
| [FriBidi](https://github.com/fribidi/fribidi) | Right-to-left and mixed-direction text | LGPL-2.1-or-later | Linked dynamically only (D12). The shipped app names its exact source here (#40), as [FFmpeg's notice](../ffmpeg/BUILD.md) does. |
| [FreeType](https://freetype.org) | Reads fonts and draws glyph outlines | FreeType License (FTL) | Needs the credit line below. |
| [HarfBuzz](https://harfbuzz.github.io) | Shapes text: ligatures, accents, joined scripts | MIT ("Old MIT") | |
| [fontconfig](https://www.freedesktop.org/wiki/Software/fontconfig/) | Finds installed fonts (Linux only; macOS uses CoreText) | MIT-style | |
| [libunibreak](https://github.com/adah1972/libunibreak) | Finds where a line may break (Unicode line breaking) | zlib | Homebrew's libass 0.17.5 links `libunibreak.8.dylib`, and Ubuntu's 0.17.1 links `libunibreak.so.5`. |

FreeType's credit line, as the FTL asks:

> Portions of this software are copyright © 2026 The FreeType Project (www.freetype.org). All
> rights reserved.

The year follows the FTL's template: it is the one in the FreeType we build against, Homebrew's
FreeType 2.15.0 (copyright 1996-2026). The app bundle (#40) sets it from the FreeType it ships.

The release app bundle (#40) ships these libraries with their full license texts next to them and
fills in the exact versions. Developers get them from Homebrew (`brew install libass`) or their
Linux distribution (`libass-dev`).
