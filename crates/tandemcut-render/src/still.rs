//! Single frames of the edit without a render (#18): one frame at a time, or a contact sheet of
//! frames spread over the timeline, each labelled with its time. An agent looks at these to check
//! an edit. Each frame is made as the render makes it ([`compose_at`]): the same clips on every
//! track, the same source frames, placed and blended the same way, and the same captions.

use std::path::Path;
use std::sync::Arc;

use tandemcut_core::Project;
use tandemcut_core::time::format_time;
use tandemcut_media::{Error, Framer, VideoFrame, Yuv, encode_jpeg};

use crate::render::{
    Damage, Engine, Plan, RenderOptions, compose_at, frame_of, in_file, part_file,
};

/// Space around and between the frames of a contact sheet, in pixels. Even, so frames start on
/// a chroma sample.
const GAP: u32 = 8;

/// The colour between the frames of a contact sheet: near black, apart from any video's black.
const SHEET_BACKGROUND: (u8, u8, u8) = (24, 24, 24);

/// Most frames on one contact sheet.
pub const MOST_ON_A_SHEET: u32 = 100;

/// One frame of the edit.
#[derive(Debug, Clone, PartialEq)]
pub struct Still {
    /// The frame's time on the timeline: the frame [`still`] was asked for falls on.
    pub time: f64,
    /// The frame's number on the timeline's frame grid.
    pub frame: i64,
    /// NV12, BT.709 limited range, as the render writes it.
    pub picture: VideoFrame,
    /// Damaged video read for it, one line each, as [`crate::Rendered::warnings`].
    pub warnings: Vec<String>,
}

/// A contact sheet: frames spread over the timeline, left to right, then top to bottom.
#[derive(Debug, Clone, PartialEq)]
pub struct Sheet {
    /// Time on the timeline of each frame shown, in order.
    pub times: Vec<f64>,
    pub columns: u32,
    pub rows: u32,
    /// Size of each frame on the sheet.
    pub tile: (u32, u32),
    /// NV12, BT.709 limited range.
    pub picture: VideoFrame,
    /// Damaged video read for it, one line each, as [`crate::Rendered::warnings`].
    pub warnings: Vec<String>,
}

/// The project's video files, where they are on disk (relative to `base`, the project's folder),
/// for [`tandemcut_media::start_previews`]: the files whose preview copies `still` and
/// `contact_sheet` read once they are ready (#122).
pub fn video_files(project: &Project, base: &Path) -> Vec<std::path::PathBuf> {
    project
        .assets
        .iter()
        .filter(|asset| asset.kind == tandemcut_core::AssetKind::Video)
        .map(|asset| base.join(&asset.path))
        .collect()
}

/// The size of a picture `width` wide in the project's shape: both even, at least 2.
pub fn size_for_width(project: &Project, width: u32) -> (u32, u32) {
    let (w, h) = (
        project.settings.width.max(1),
        project.settings.height.max(1),
    );
    let width = (width / 2 * 2).max(2);
    let height = (f64::from(width) * f64::from(h) / f64::from(w) / 2.0).round() as u32 * 2;
    (width, height.max(2))
}

/// The frame of the edit showing at `at` seconds (the frame of the timeline `at` falls on, or the
/// last frame for a time just before the end), at `size` (the project's when `None`; both even), with its captions.
pub fn still(
    project: &Project,
    base: &Path,
    at: f64,
    size: Option<(u32, u32)>,
) -> Result<Still, Error> {
    if !at.is_finite() || at < 0.0 {
        return Err(Error::Media(format!(
            "the time must be 0 or later, not {at}"
        )));
    }
    let plan = whole(project, base, size)?;
    let mut frame = frame_of(at, plan.fps);
    let end = plan.time(plan.frames);
    if frame - plan.first == plan.frames as i64 && at < end {
        // Inside the edit, though nearer its end than its last frame's start: that last frame.
        frame -= 1;
    }
    let n = frame - plan.first;
    if n < 0 || n as u64 >= plan.frames {
        return Err(Error::Media(format!(
            "{} is past the end of the edit, {}: its last frame is at {}",
            format_time(at),
            format_time(end),
            format_time(plan.time(plan.frames - 1))
        )));
    }
    let n = n as u64;
    let damage = Damage::default();
    let picture = compose_at(
        &plan,
        &[n],
        tandemcut_media::preview_dir().as_deref(),
        &damage,
    )?
    .pop()
    .expect("one frame asked for");
    Ok(Still {
        time: plan.time(n),
        frame,
        picture: Arc::unwrap_or_clone(picture),
        warnings: damage.warnings(base),
    })
}

/// `count` frames (1 to [`MOST_ON_A_SHEET`]) spread evenly over the edit, each from the middle of
/// its share of the timeline, on one sheet about `width` pixels wide. Each carries its time in
/// its top-left corner, clear of the captions at the bottom.
pub fn contact_sheet(
    project: &Project,
    base: &Path,
    count: u32,
    width: u32,
) -> Result<Sheet, Error> {
    if !(1..=MOST_ON_A_SHEET).contains(&count) {
        return Err(Error::Media(format!(
            "a contact sheet holds 1 to {MOST_ON_A_SHEET} frames, not {count}"
        )));
    }
    let (columns, rows) = grid(count, project.settings.width, project.settings.height);
    let tile_width = width.saturating_sub(GAP * (columns + 1)) / columns / 2 * 2;
    if tile_width < 16 {
        return Err(Error::Media(format!(
            "a sheet {width} pixels wide is too narrow for {columns} frames side by side"
        )));
    }
    let tile = size_for_width(project, tile_width);
    let plan = whole(project, base, Some(tile))?;
    // The middle frame of each share of the timeline; fewer when the edit has fewer frames.
    let mut wanted: Vec<u64> = (0..u64::from(count))
        .map(|i| (2 * i + 1) * plan.frames / (2 * u64::from(count)))
        .collect();
    wanted.dedup();
    let (columns, rows) = if wanted.len() < count as usize {
        grid(
            wanted.len() as u32,
            project.settings.width,
            project.settings.height,
        )
    } else {
        (columns, rows)
    };
    let damage = Damage::default();
    let tiles = compose_at(
        &plan,
        &wanted,
        tandemcut_media::preview_dir().as_deref(),
        &damage,
    )?;

    let sheet_size = (
        columns * tile.0 + GAP * (columns + 1),
        rows * tile.1 + GAP * (rows + 1),
    );
    let (r, g, b) = SHEET_BACKGROUND;
    let mut picture = Framer::new(sheet_size.0, sheet_size.1, Yuv::from_rgb(r, g, b))?.blank();
    let times: Vec<f64> = wanted.iter().map(|&n| plan.time(n)).collect();
    for (i, (frame, time)) in tiles.iter().zip(&times).enumerate() {
        let (column, row) = (i as u32 % columns, i as u32 / columns);
        let left = GAP + column * (tile.0 + GAP);
        let top = GAP + row * (tile.1 + GAP);
        paste(&mut picture, frame, left, top);
        label(&mut picture, (left, top), tile, &format_time(*time));
    }
    Ok(Sheet {
        times,
        columns,
        rows,
        tile,
        picture,
        warnings: damage.warnings(base),
    })
}

/// Writes `picture` to `output` as a JPEG. Like the render, it writes a hidden file next to the
/// output first and renames it onto the output, and refuses an output that is one of the
/// project's files.
pub fn write_jpeg(
    project: &Project,
    base: &Path,
    picture: &VideoFrame,
    output: &Path,
) -> Result<(), Error> {
    let bytes = encode_jpeg(picture)?;
    let part = part_file(project, base, output)?;
    let written = std::fs::write(&part, bytes)
        .and_then(|()| std::fs::rename(&part, output))
        .map_err(|e| in_file("the output", output, e.into()));
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written
}

/// The plan of the whole edit at `size`, on the CPU: one frame gains nothing from the GPU, and a
/// long-running caller such as the MCP server would keep a GPU device open only for stills.
fn whole(project: &Project, base: &Path, size: Option<(u32, u32)>) -> Result<Plan, Error> {
    let options = RenderOptions {
        size,
        engine: Some(Engine::Cpu),
        // The plan writes nothing; it only needs an output to be a plan of a render.
        ..RenderOptions::new("still.mp4")
    };
    Plan::new(project, base, &options)
}

/// Columns and rows for `count` frames of `width` × `height`: as many columns as make the sheet
/// about square.
fn grid(count: u32, width: u32, height: u32) -> (u32, u32) {
    let shape = f64::from(height.max(1)) / f64::from(width.max(1));
    let columns = (f64::from(count) * shape)
        .sqrt()
        .ceil()
        .clamp(1.0, f64::from(count)) as u32;
    (columns, count.div_ceil(columns))
}

/// Copies `tile` onto `sheet` with its top-left corner at `(left, top)`, both even.
fn paste(sheet: &mut VideoFrame, tile: &VideoFrame, left: u32, top: u32) {
    let (left, top) = (left as usize, top as usize);
    let (w, h) = (tile.width as usize, tile.height as usize);
    for (plane, (rows, from_row, from_column)) in [(h, top, left), (h / 2, top / 2, left)]
        .into_iter()
        .enumerate()
    {
        let (to, from) = (&mut sheet.planes[plane], &tile.planes[plane]);
        for r in 0..rows {
            to.data[(from_row + r) * to.stride + from_column..][..w]
                .copy_from_slice(&from.data[r * from.stride..][..w]);
        }
    }
}

/// Glyphs of the characters of a time, five pixels wide and seven high, a row per byte with the
/// leftmost pixel in bit 4.
fn glyph(c: char) -> [u8; 7] {
    match c {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        _ => [0; 7],
    }
}

/// Draws `text` in white on a black box in the top-left corner of the frame of `size` at
/// `(left, top)` (both even): a pixel of the glyphs for each 100 pixels of the frame's width, so
/// the label takes about half of it. What does not fit on the frame is left out.
fn label(sheet: &mut VideoFrame, (left, top): (u32, u32), size: (u32, u32), text: &str) {
    let scale = (size.0 / 100).max(1) as usize;
    let pad = 2 * scale;
    let chars = text.chars().count();
    let even = |x: usize| x.div_ceil(2) * 2;
    let box_w = even(pad * 2 + chars * 6 * scale - scale).min(size.0 as usize);
    let box_h = even(pad * 2 + 7 * scale).min(size.1 as usize);
    let (left, top) = (left as usize, top as usize);
    let (black, white) = (Yuv::from_rgb(0, 0, 0), Yuv::from_rgb(255, 255, 255));
    let luma = &mut sheet.planes[0];
    for y in top..top + box_h {
        luma.data[y * luma.stride + left..][..box_w].fill(black.y);
    }
    for (i, c) in text.chars().enumerate() {
        for (row, bits) in glyph(c).iter().enumerate() {
            for column in 0..5 {
                if bits & (0x10 >> column) == 0 {
                    continue;
                }
                let x = left + pad + (i * 6 + column) * scale;
                let y = top + pad + row * scale;
                if x + scale > left + box_w || y + scale > top + box_h {
                    continue;
                }
                for dy in 0..scale {
                    luma.data[(y + dy) * luma.stride + x..][..scale].fill(white.y);
                }
            }
        }
    }
    // Grey, without colour: black and white share their chroma.
    let chroma = &mut sheet.planes[1];
    for y in top / 2..(top + box_h) / 2 {
        for pair in chroma.data[y * chroma.stride + left..][..box_w].chunks_exact_mut(2) {
            pair.copy_from_slice(&[black.u, black.v]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    /// A 320 × 180 project at 30 fps whose only pictures are captions, `(start, end, text)`, in
    /// the DejaVu font the libass bindings test with.
    fn captions(captions: &[(f64, f64, &str)]) -> Project {
        let font = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tandemcut-ass/tests/fonts/DejaVuSans.ttf");
        let captions: Vec<_> = captions
            .iter()
            .enumerate()
            .map(|(i, (start, end, text))| {
                json!({"id": format!("s_{i}"), "start": start, "end": end, "text": text})
            })
            .collect();
        serde_json::from_value(json!({
            "tandemcut": "0.1",
            "rev": 0,
            "head": "0000000000000000",
            "settings": {"width": 320, "height": 180, "fps": 30.0, "background": "#334455"},
            "assets": [{"id": "a_font", "kind": "font", "path": font.to_str().unwrap()}],
            "tracks": [{"id": "t_s", "kind": "subtitle",
                        "style": {"font": "a_font", "size": 40, "color": "#FFFFFF"},
                        "captions": captions}]
        }))
        .unwrap()
    }

    fn luma_at(picture: &VideoFrame, x: usize, y: usize) -> u8 {
        picture.planes[0].data[y * picture.planes[0].stride + x]
    }

    /// A 320 × 180 project at 30 fps on black showing the picture at `path` for 3 s, fitted:
    /// 270 × 180 in the middle for the 3:2 JPEG fixtures.
    fn image(path: &Path) -> Project {
        serde_json::from_value(json!({
            "tandemcut": "0.1",
            "rev": 0,
            "head": "0000000000000000",
            "settings": {"width": 320, "height": 180, "fps": 30.0, "background": "#000000"},
            "assets": [{"id": "a_img", "kind": "image", "path": path.to_str().unwrap()}],
            "tracks": [{"id": "t_v", "kind": "video", "clips": [
                {"id": "c_1", "asset": "a_img", "start": 0, "duration": 3.0}
            ]}]
        }))
        .unwrap()
    }

    #[test]
    fn a_jpeg_shows_upright_at_any_time_of_its_clip() {
        let fixtures =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tandemcut-media/tests/fixtures");
        // Red, green, blue and white quarters (top left, top right, bottom left, bottom right),
        // so their lumas go up in the order blue, red, green, white.
        for name in ["baseline.jpg", "progressive.jpg", "exif-6.jpg"] {
            let p = image(&fixtures.join(name));
            for at in [0.0, 1.0, 2.5] {
                let picture = still(&p, Path::new("/"), at, None).unwrap().picture;
                let [red, green, blue, white] = [(92, 45), (227, 45), (92, 135), (227, 135)]
                    .map(|(x, y)| luma_at(&picture, x, y));
                assert!(
                    blue < red && red < green && green < white,
                    "{name} at {at}: red {red}, green {green}, blue {blue}, white {white}"
                );
                assert!(
                    luma_at(&picture, 10, 90) < 20,
                    "{name} at {at}: the bar beside it"
                );
            }
        }
    }

    #[test]
    fn an_image_that_does_not_decode_names_its_file() {
        let dir =
            std::env::temp_dir().join(format!("tandemcut-still-image-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = dir.join("notes.jpg");
        std::fs::write(&text, "not a picture\n".repeat(200)).unwrap();
        let missing = dir.join("missing.jpg");
        for path in [&text, &missing] {
            let error = still(&image(path), Path::new("/"), 1.0, None)
                .unwrap_err()
                .to_string();
            assert!(
                error.starts_with(&format!("the image {}: ", path.display())),
                "{error}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_time_shows_the_frame_it_falls_on() {
        let p = captions(&[(0.5, 1.0, "Merhaba")]);
        let base = Path::new("/");
        // 0.51 s is on frame 15 (0.5 s), where the caption starts; 0.48 s is on frame 14.
        let on = still(&p, base, 0.51, None).unwrap();
        assert_eq!((on.frame, on.time), (15, 0.5));
        assert_eq!(on.picture, still(&p, base, 0.5, None).unwrap().picture);
        let before = still(&p, base, 0.48, None).unwrap();
        assert_eq!(before.frame, 14);
        assert_ne!(before.picture.planes, on.picture.planes);
        assert_eq!((on.picture.width, on.picture.height), (320, 180));

        let small = still(&p, base, 0.5, Some((160, 90))).unwrap();
        assert_eq!((small.picture.width, small.picture.height), (160, 90));
    }

    #[test]
    fn a_time_past_the_end_is_refused() {
        let p = captions(&[(0.5, 1.0, "Merhaba")]);
        let base = Path::new("/");
        assert_eq!(still(&p, base, 0.98, None).unwrap().frame, 29);
        // Nearer the end than frame 29's start, but still inside the edit.
        assert_eq!(still(&p, base, 0.99, None).unwrap().frame, 29);
        let error = still(&p, base, 1.0, None).unwrap_err().to_string();
        assert!(
            error.contains("past the end of the edit, 0:01.000"),
            "{error}"
        );
        assert!(still(&p, base, -1.0, None).is_err());
        assert!(still(&p, base, f64::NAN, None).is_err());
    }

    #[test]
    fn a_sheet_shows_each_frame_with_its_time() {
        let p = captions(&[(0.0, 1.0, "Bir"), (1.0, 2.0, "İki")]);
        let base = Path::new("/");
        let sheet = contact_sheet(&p, base, 4, 640).unwrap();
        // Four frames from the middles of four half seconds.
        assert_eq!(
            sheet.times,
            [
                0.23333333333333334,
                0.7333333333333333,
                1.2333333333333334,
                1.7333333333333334
            ]
        );
        assert_eq!((sheet.columns, sheet.rows), (2, 2));
        assert_eq!(sheet.tile, (308, 174));
        assert_eq!(
            (sheet.picture.width, sheet.picture.height),
            (2 * 308 + 3 * GAP, 2 * 174 + 3 * GAP)
        );
        for (i, time) in sheet.times.iter().enumerate() {
            let frame = still(&p, base, *time, Some(sheet.tile)).unwrap().picture;
            let (left, top) = (
                (GAP + (i as u32 % 2) * (308 + GAP)) as usize,
                (GAP + (i as u32 / 2) * (174 + GAP)) as usize,
            );
            // Below the label, the tile is the frame itself.
            for y in 40..174 {
                for x in (0..308).step_by(3) {
                    assert_eq!(
                        luma_at(&sheet.picture, left + x, top + y),
                        luma_at(&frame, x, y),
                        "tile {i} at {x}, {y}"
                    );
                }
            }
            // The label: a black box with white letters.
            let label: Vec<u8> = (0..40)
                .map(|x| luma_at(&sheet.picture, left + x, top + 8))
                .collect();
            assert!(label.contains(&16) && label.contains(&235), "{label:?}");
        }
        // The gap between the tiles is the sheet's own colour.
        let (r, g, b) = SHEET_BACKGROUND;
        assert_eq!(luma_at(&sheet.picture, 2, 100), Yuv::from_rgb(r, g, b).y);
    }

    #[test]
    fn a_short_edit_fills_a_sheet_with_the_frames_it_has() {
        // Three frames.
        let p = captions(&[(0.0, 0.1, "Kısa")]);
        let sheet = contact_sheet(&p, Path::new("/"), 12, 960).unwrap();
        assert_eq!(sheet.times.len(), 3);
        assert_eq!((sheet.columns, sheet.rows), (2, 2));
    }

    #[test]
    fn a_sheet_holds_one_to_a_hundred_frames_and_needs_room() {
        let p = captions(&[(0.0, 1.0, "Bir")]);
        let base = Path::new("/");
        assert!(contact_sheet(&p, base, 0, 960).is_err());
        assert!(contact_sheet(&p, base, MOST_ON_A_SHEET + 1, 960).is_err());
        let error = contact_sheet(&p, base, 12, 60).unwrap_err().to_string();
        assert!(error.contains("too narrow"), "{error}");
        // Labels wider than the tiles are cut off, not drawn past them.
        assert!(contact_sheet(&p, base, 100, 400).is_ok());
    }

    #[test]
    fn a_sheet_is_about_square() {
        // Vertical, horizontal and square frames.
        assert_eq!(grid(12, 1080, 1920), (5, 3));
        assert_eq!(grid(12, 1920, 1080), (3, 4));
        assert_eq!(grid(12, 1080, 1080), (4, 3));
        assert_eq!(grid(1, 1920, 1080), (1, 1));
        assert_eq!(grid(2, 1080, 1920), (2, 1));
    }

    #[test]
    fn a_width_keeps_the_projects_shape_on_even_sizes() {
        let mut project = Project::new(tandemcut_core::Preset::Horizontal, 30.0);
        assert_eq!(size_for_width(&project, 960), (960, 540));
        assert_eq!(size_for_width(&project, 961), (960, 540));
        project.settings.width = 1080;
        project.settings.height = 1920;
        assert_eq!(size_for_width(&project, 480), (480, 854));
    }

    #[test]
    fn every_character_of_a_time_has_a_glyph() {
        for c in "0123456789:.".chars() {
            assert_ne!(glyph(c), [0; 7], "{c:?}");
        }
    }
}
