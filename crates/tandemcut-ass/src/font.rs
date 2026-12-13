//! The name libass finds a font file by, read from the file's `name` table.
//!
//! A project names a font by its asset, not by the name inside the file, but a script names it
//! by that name. libass matches a script's font name against the family and full names a font
//! gives for Windows (platform 3), so those are what [`font_name`] reads.

#![forbid(unsafe_code)]

/// Name IDs in the `name` table.
const FAMILY: u16 = 1;
const SUBFAMILY: u16 = 2;
const FULL_NAME: u16 = 4;
const TYPOGRAPHIC_SUBFAMILY: u16 = 17;

/// Style names of a family's plain face, the one a collection is named by when it has one.
const PLAIN: [&str; 4] = ["regular", "normal", "roman", "book"];

/// Fonts read from a collection at most; real ones hold a few dozen.
const MAX_FACES: usize = 256;

/// Platforms in the `name` table.
const MACINTOSH: u16 = 1;
const WINDOWS: u16 = 3;

/// US English, the language most fonts give their names in first.
const WINDOWS_ENGLISH: u16 = 0x0409;

/// The name a script can give to draw with this font file (TrueType, OpenType or a collection):
/// its full name, such as `Inter Bold`, which names this one file even when the family has
/// others, else its family name. A collection, such as `Avenir Next.ttc`, is named by its plain
/// face (style `Regular`, `Normal`, `Roman` or `Book`, read from the typographic style when the
/// face gives one) when it has one, else by its first;
/// libass adds every face of it. `None` when `data` is not a font or gives neither name.
pub fn font_name(data: &[u8]) -> Option<String> {
    let faces: Vec<_> = faces(data)?
        .into_iter()
        .filter_map(|face| names(data, face))
        .collect();
    // A family of more than four weights calls every other weight `Regular` in ID 2, the
    // legacy style; ID 17 gives its real style (`Demi Bold`), where the face has one.
    let plain = faces.iter().find(|names| {
        best(names, TYPOGRAPHIC_SUBFAMILY)
            .or_else(|| best(names, SUBFAMILY))
            .is_some_and(|style| PLAIN.contains(&&*style.trim().to_lowercase()))
    });
    let names = plain.or(faces.first())?;
    [FULL_NAME, FAMILY]
        .into_iter()
        // A comma would end the font field of a script's `Style:` line.
        .find_map(|id| best(names, id).filter(|n| !n.trim().is_empty() && !n.contains(',')))
}

/// One record of the `name` table, with its text.
struct Name<'a> {
    platform: u16,
    encoding: u16,
    language: u16,
    id: u16,
    text: &'a [u8],
}

/// The record to read for `id`: Windows Unicode in US English first, then in any language,
/// then Macintosh Roman when it is plain ASCII.
fn best(names: &[Name<'_>], id: u16) -> Option<String> {
    let windows = |n: &&Name<'_>| {
        n.id == id && n.platform == WINDOWS && matches!(n.encoding, 1 | 10) && !n.text.is_empty()
    };
    let english = names
        .iter()
        .filter(windows)
        .find(|n| n.language == WINDOWS_ENGLISH);
    let windows = english
        .or_else(|| names.iter().find(windows))
        .and_then(|n| utf16(n.text));
    windows.or_else(|| {
        names
            .iter()
            .filter(|n| n.id == id && n.platform == MACINTOSH && n.encoding == 0)
            .find(|n| n.text.is_ascii())
            .map(|n| String::from_utf8_lossy(n.text).into_owned())
    })
}

/// Big-endian UTF-16, as Windows names are.
fn utf16(bytes: &[u8]) -> Option<String> {
    if bytes.len() % 2 == 1 {
        return None;
    }
    let units = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]));
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .ok()
}

/// Where each font of the file starts: 0 for one font, the offsets a collection lists for one.
fn faces(data: &[u8]) -> Option<Vec<usize>> {
    if data.get(..4)? != b"ttcf" {
        return Some(vec![0]);
    }
    // The tag and version, then the count and an offset per font.
    let count = usize::try_from(u32_at(data, 8)?).ok()?.min(MAX_FACES);
    Some(
        (0..count)
            .map_while(|i| usize::try_from(u32_at(data, 12 + 4 * i)?).ok())
            .collect(),
    )
}

/// The records of the `name` table of the font starting at `font`.
fn names(data: &[u8], font: usize) -> Option<Vec<Name<'_>>> {
    let tables = u16_at(data, font + 4)?;
    let table = (0..usize::from(tables)).find_map(|i| {
        let record = font + 12 + 16 * i;
        (data.get(record..record + 4)? == b"name").then_some(record)
    })?;
    let start = usize::try_from(u32_at(data, table + 8)?).ok()?;
    let length = usize::try_from(u32_at(data, table + 12)?).ok()?;
    let name = data.get(start..start.checked_add(length)?)?;
    let count = u16_at(name, 2)?;
    let strings = usize::from(u16_at(name, 4)?);
    (0..usize::from(count))
        .map(|i| {
            let record = 6 + 12 * i;
            let field = |n: usize| u16_at(name, record + 2 * n);
            let (length, offset) = (usize::from(field(4)?), usize::from(field(5)?));
            let at = strings + offset;
            Some(Name {
                platform: field(0)?,
                encoding: field(1)?,
                language: field(2)?,
                id: field(3)?,
                // A record whose text runs past the table is left empty rather than refused.
                text: name.get(at..at + length).unwrap_or_default(),
            })
        })
        .collect()
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        data.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        data.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEJAVU: &[u8] = include_bytes!("../tests/fonts/DejaVuSans.ttf");

    #[test]
    fn a_font_is_named_by_its_full_name() {
        assert_eq!(font_name(DEJAVU).as_deref(), Some("DejaVu Sans"));
    }

    /// A font file with only the tables given: `(tag, contents)`.
    fn font(tables: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut out = vec![0, 1, 0, 0];
        out.extend((tables.len() as u16).to_be_bytes());
        out.extend([0; 6]);
        let mut at = 12 + 16 * tables.len();
        for (tag, contents) in tables {
            out.extend(*tag);
            out.extend([0; 4]);
            out.extend((at as u32).to_be_bytes());
            out.extend((contents.len() as u32).to_be_bytes());
            at += contents.len();
        }
        for (_, contents) in tables {
            out.extend(contents);
        }
        out
    }

    /// A `name` table of `(platform, encoding, language, id, text bytes)` records.
    fn name_table(records: &[(u16, u16, u16, u16, Vec<u8>)]) -> Vec<u8> {
        let strings = 6 + 12 * records.len();
        let mut out = Vec::new();
        out.extend(0u16.to_be_bytes());
        out.extend((records.len() as u16).to_be_bytes());
        out.extend((strings as u16).to_be_bytes());
        let mut offset = 0;
        for (platform, encoding, language, id, text) in records {
            for field in [
                *platform,
                *encoding,
                *language,
                *id,
                text.len() as u16,
                offset,
            ] {
                out.extend(field.to_be_bytes());
            }
            offset += text.len() as u16;
        }
        for (.., text) in records {
            out.extend(text);
        }
        out
    }

    fn utf16be(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_be_bytes).collect()
    }

    #[test]
    fn the_full_name_comes_before_the_family_and_english_before_other_languages() {
        let data = font(&[
            (b"cmap", vec![0; 8]),
            (
                b"name",
                name_table(&[
                    (3, 1, 0x0409, 1, utf16be("Inter")),
                    (3, 1, 0x041f, 4, utf16be("Inter Kalın")),
                    (3, 1, 0x0409, 4, utf16be("Inter Bold")),
                ]),
            ),
        ]);
        assert_eq!(font_name(&data).as_deref(), Some("Inter Bold"));
    }

    #[test]
    fn without_a_full_name_the_family_is_used_and_any_language_does() {
        let data = font(&[(
            b"name",
            name_table(&[(3, 1, 0x041f, 1, utf16be("Çay Sans"))]),
        )]);
        assert_eq!(font_name(&data).as_deref(), Some("Çay Sans"));
    }

    #[test]
    fn a_macintosh_name_is_read_only_when_there_is_no_windows_one_and_it_is_ascii() {
        let mac = |text: &[u8]| font(&[(b"name", name_table(&[(1, 0, 0, 4, text.to_vec())]))]);
        assert_eq!(font_name(&mac(b"Old Font")).as_deref(), Some("Old Font"));
        assert_eq!(font_name(&mac(b"Caf\x8e")), None);
    }

    /// A collection of these fonts: tag, version, count and an offset per font, then the fonts,
    /// whose table offsets count from the start of the file, so they move too.
    fn collection(fonts: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"ttcf".to_vec();
        out.extend([0, 1, 0, 0]);
        out.extend((fonts.len() as u32).to_be_bytes());
        let mut at = 12 + 4 * fonts.len();
        let mut moved = Vec::new();
        for font in fonts {
            out.extend((at as u32).to_be_bytes());
            let mut font = font.clone();
            let tables = usize::from(u16::from_be_bytes([font[4], font[5]]));
            for i in 0..tables {
                let field = 12 + 16 * i + 8;
                let offset = u32::from_be_bytes(font[field..field + 4].try_into().unwrap());
                font[field..field + 4].copy_from_slice(&(offset + at as u32).to_be_bytes());
            }
            at += font.len();
            moved.extend(font);
        }
        out.extend(moved);
        out
    }

    /// A font with this full name and style.
    fn face(full: &str, style: &str) -> Vec<u8> {
        font(&[(
            b"name",
            name_table(&[
                (3, 1, 0x0409, 2, utf16be(style)),
                (3, 1, 0x0409, 4, utf16be(full)),
            ]),
        )])
    }

    #[test]
    fn a_collection_is_named_by_its_plain_face_else_by_its_first() {
        let avenir = collection(&[
            face("Avenir Next Bold", "Bold"),
            face("Avenir Next Italic", "Italic"),
            face("Avenir Next Regular", "Regular"),
        ]);
        assert_eq!(font_name(&avenir).as_deref(), Some("Avenir Next Regular"));
        // As in Avenir Next.ttc: the legacy style of a middle weight is `Regular` too, and its
        // real style is in ID 17.
        let demi = font(&[(
            b"name",
            name_table(&[
                (3, 1, 0x0409, 2, utf16be("Regular")),
                (3, 1, 0x0409, 4, utf16be("Avenir Next Demi Bold")),
                (3, 1, 0x0409, 17, utf16be("Demi Bold")),
            ]),
        )]);
        let regular = font(&[(
            b"name",
            name_table(&[
                (3, 1, 0x0409, 2, utf16be("Regular")),
                (3, 1, 0x0409, 4, utf16be("Avenir Next Regular")),
                (3, 1, 0x0409, 17, utf16be("Regular")),
            ]),
        )]);
        let avenir = collection(&[face("Avenir Next Bold", "Bold"), demi, regular]);
        assert_eq!(font_name(&avenir).as_deref(), Some("Avenir Next Regular"));
        let book = collection(&[face("Serif Medium", "Medium"), face("Serif Book", " BOOK ")]);
        assert_eq!(font_name(&book).as_deref(), Some("Serif Book"));
        let bold = collection(&[face("Only Bold", "Bold"), face("Only Black", "Black")]);
        assert_eq!(font_name(&bold).as_deref(), Some("Only Bold"));
        // A face that cannot be read is passed over.
        let mut broken = collection(&[face("Broken", "Regular"), face("Second", "Bold")]);
        broken[12..16].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(font_name(&broken).as_deref(), Some("Second"));
        // A collection claiming more fonts than it holds reads those it has.
        let mut short = collection(&[face("Real", "Bold")]);
        short[8..12].copy_from_slice(&5u32.to_be_bytes());
        assert_eq!(font_name(&short).as_deref(), Some("Real"));
        let mut header = b"ttcf".to_vec();
        header.extend([0, 1, 0, 0, 0, 0, 0, 3]);
        assert_eq!(font_name(&header), None);
    }

    #[test]
    fn what_is_not_a_font_or_gives_no_usable_name_has_none() {
        assert_eq!(font_name(b""), None);
        assert_eq!(font_name(b"not a font at all"), None);
        assert_eq!(font_name(&DEJAVU[..200]), None);
        assert_eq!(font_name(&font(&[(b"cmap", vec![0; 8])])), None);
        let named =
            |text: &str| font(&[(b"name", name_table(&[(3, 1, 0x0409, 4, utf16be(text))]))]);
        assert_eq!(font_name(&named("A, B")), None);
        assert_eq!(font_name(&named("  ")), None);
        // An unpaired surrogate is not text.
        let broken = font(&[(b"name", name_table(&[(3, 1, 0x0409, 4, vec![0xd8, 0x00])]))]);
        assert_eq!(font_name(&broken), None);
    }

    #[test]
    fn a_record_that_runs_past_the_table_is_skipped() {
        let mut table = name_table(&[
            (3, 1, 0x0409, 4, utf16be("Cut")),
            (3, 1, 0x0409, 1, utf16be("Family")),
        ]);
        // Make the full name's length run past the end.
        table[6 + 8..6 + 10].copy_from_slice(&500u16.to_be_bytes());
        assert_eq!(
            font_name(&font(&[(b"name", table)])).as_deref(),
            Some("Family")
        );
    }
}
