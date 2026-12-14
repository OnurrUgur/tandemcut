//! The orientation a JPEG's EXIF data gives its picture (#99). Cameras and phones store a photo
//! as the sensor saw it and say in EXIF how to turn it upright. FFmpeg reads JPEG pictures but
//! does not put this on the stream, so it is read here, from the file's segments before the
//! picture data.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// How to show a stored picture upright: mirror it left to right first when `mirror`, then turn
/// it counterclockwise by `rotation` degrees (0, 90, 180 or 270), as `MediaInfo::rotation` counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Orientation {
    pub rotation: u32,
    pub mirror: bool,
}

impl Orientation {
    /// The EXIF `Orientation` tag's value (1 to 8) as a mirror and a turn. EXIF names each by
    /// what turns the stored picture upright: 6 is "turn 90° clockwise", 5 is "mirror, then turn
    /// 270° clockwise".
    fn from_tag(value: u16) -> Option<Orientation> {
        let (mirror, rotation) = match value {
            1 => (false, 0),
            2 => (true, 0),
            3 => (false, 180),
            4 => (true, 180),
            5 => (true, 90),
            6 => (false, 270),
            7 => (true, 270),
            8 => (false, 90),
            _ => return None,
        };
        Some(Orientation { rotation, mirror })
    }
}

/// The orientation in the EXIF data of the JPEG at `path`; `None` when the file is not a JPEG,
/// has no EXIF orientation, or it cannot be read. Only the segments before the picture data are
/// read.
pub(crate) fn jpeg_orientation(path: &Path) -> Option<Orientation> {
    let mut file = BufReader::new(File::open(path).ok()?);
    let mut marker = [0u8; 2];
    file.read_exact(&mut marker).ok()?;
    if marker != [0xFF, 0xD8] {
        return None;
    }
    loop {
        file.read_exact(&mut marker).ok()?;
        if marker[0] != 0xFF {
            return None;
        }
        match marker[1] {
            // Fill bytes before a marker.
            0xFF => {
                file.seek_relative(-1).ok()?;
                continue;
            }
            // Start of scan or end of image: the picture data, and no EXIF before it.
            0xDA | 0xD9 => return None,
            // Markers with no length field: TEM and the restart markers RST0 to RST7.
            0x01 | 0xD0..=0xD7 => continue,
            _ => {}
        }
        let mut length = [0u8; 2];
        file.read_exact(&mut length).ok()?;
        let length = usize::from(u16::from_be_bytes(length)).checked_sub(2)?;
        if marker[1] == 0xE1 {
            let mut segment = vec![0u8; length];
            file.read_exact(&mut segment).ok()?;
            if let Some(tiff) = segment.strip_prefix(b"Exif\0\0") {
                return orientation_in_tiff(tiff);
            }
        } else {
            file.seek(SeekFrom::Current(length as i64)).ok()?;
        }
    }
}

/// The `Orientation` tag (0x0112) of the first image directory of EXIF's TIFF data.
fn orientation_in_tiff(tiff: &[u8]) -> Option<Orientation> {
    let little = match tiff.get(..4)? {
        [b'I', b'I', 42, 0] => true,
        [b'M', b'M', 0, 42] => false,
        _ => return None,
    };
    let u16_at = |at: usize| -> Option<u16> {
        let bytes: [u8; 2] = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let u32_at = |at: usize| -> Option<u32> {
        let bytes: [u8; 4] = tiff.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    };
    let directory = usize::try_from(u32_at(4)?).ok()?;
    let entries = usize::from(u16_at(directory)?);
    (0..entries).find_map(|i| {
        let entry = directory.checked_add(2 + 12 * i)?;
        // Tag 0x0112, of type SHORT (3), with one value: it sits in the entry's value field.
        (u16_at(entry)? == 0x0112 && u16_at(entry + 2)? == 3)
            .then(|| u16_at(entry + 8))
            .flatten()
            .and_then(Orientation::from_tag)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A JPEG start, an APP1 segment with EXIF holding one IFD entry, and a start of scan.
    fn jpeg_with(tiff: &[u8]) -> Vec<u8> {
        let mut segment = b"Exif\0\0".to_vec();
        segment.extend_from_slice(tiff);
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00];
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&u16::try_from(segment.len() + 2).unwrap().to_be_bytes());
        out.extend_from_slice(&segment);
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02]);
        out
    }

    fn tiff(little: bool, tag: u16, kind: u16, value: u16) -> Vec<u8> {
        let u16b = |v: u16| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let u32b = |v: u32| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let mut out = if little {
            b"II".to_vec()
        } else {
            b"MM".to_vec()
        };
        out.extend_from_slice(&u16b(42));
        out.extend_from_slice(&u32b(8));
        out.extend_from_slice(&u16b(1));
        out.extend_from_slice(&u16b(tag));
        out.extend_from_slice(&u16b(kind));
        out.extend_from_slice(&u32b(1));
        out.extend_from_slice(&u16b(value));
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&u32b(0));
        out
    }

    fn read(bytes: &[u8], name: &str) -> Option<Orientation> {
        let dir = std::env::temp_dir().join(format!("tandemcut-exif-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        let found = jpeg_orientation(&path);
        std::fs::remove_file(&path).unwrap();
        found
    }

    #[test]
    fn every_orientation_reads_in_both_byte_orders() {
        for little in [true, false] {
            for value in 1..=8 {
                let found = read(&jpeg_with(&tiff(little, 0x0112, 3, value)), "o.jpg");
                assert_eq!(
                    found,
                    Orientation::from_tag(value),
                    "{value}, little {little}"
                );
            }
        }
        assert_eq!(
            Orientation::from_tag(6),
            Some(Orientation {
                rotation: 270,
                mirror: false
            })
        );
    }

    #[test]
    fn markers_without_a_length_are_stepped_over() {
        // TEM and a restart marker before the EXIF segment.
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0x01, 0xFF, 0xD3];
        bytes.extend_from_slice(&jpeg_with(&tiff(true, 0x0112, 3, 6))[2..]);
        assert_eq!(read(&bytes, "markers.jpg"), Orientation::from_tag(6));
    }

    #[test]
    fn no_orientation_is_none() {
        assert_eq!(
            read(&jpeg_with(&tiff(true, 0x010F, 3, 6)), "other-tag.jpg"),
            None
        );
        assert_eq!(
            read(&jpeg_with(&tiff(true, 0x0112, 4, 6)), "long.jpg"),
            None
        );
        assert_eq!(
            read(&jpeg_with(&tiff(true, 0x0112, 3, 9)), "nine.jpg"),
            None
        );
        assert_eq!(read(&[0xFF, 0xD8, 0xFF, 0xDA, 0, 2], "no-exif.jpg"), None);
        assert_eq!(read(b"\x89PNG\r\n\x1a\n", "not.jpg"), None);
        // Cut off inside the EXIF segment.
        let whole = jpeg_with(&tiff(false, 0x0112, 3, 6));
        assert_eq!(read(&whole[..20], "short.jpg"), None);
    }
}
