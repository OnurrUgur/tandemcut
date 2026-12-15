//! Subtitles and text layers burned into the picture (#16, #27): each subtitle track as a libass
//! script ([`tandemcut_core::caption::to_ass`]) and each text track as another
//! ([`tandemcut_core::text::to_ass`]), drawn on the composed frames by an [`Overlay`], in the
//! project's track order: over every video track, a later one over an earlier one.
//!
//! The scripts and the font files are worked out with the plan, before anything is decoded. The
//! libass [`Library`], renderers and tracks are made on the thread that composes, because libass
//! takes one thread per library.
//!
//! **The scripts count frames, not seconds.** A caption is on the frame grid as a clip is: it
//! shows on frames `round(start × fps)` to `round(end × fps) − 1` ([`frame_of`]), so a caption and
//! a cut at the same time land on the same frame. ASS times are centiseconds, too coarse to say
//! that at every frame rate: at 120 fps a frame is shorter than one. So the scripts drawn here
//! say "frame 37" as 0.37 s, one centisecond per frame of the timeline, and frame `k` is drawn at
//! `k` centiseconds (see [`Overlay::frame`]). Every frame rate is exact that way, and `--range`
//! needs nothing of its own, since the frames are counted from 0 on the timeline. A text
//! clip's fade (`\fad`) is measured on the same clock, so it lasts the frames its seconds round
//! to; other timed effects (moves, karaoke) would run at the wrong speed here. Exported `.ass`
//! files keep seconds.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tandemcut_ass::{Fonts, Library, Nv12, Renderer, Track, blend_nv12, font_name};
use tandemcut_core::{AssetKind, Project, Track as Timeline, TrackKind};
use tandemcut_media::{Error, PixelFormat, VideoFrame};

use crate::render::frame_of;

/// The subtitle and text tracks to draw, as libass scripts.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Subtitles {
    /// One script per subtitle track with captions and per text track with clips, in the
    /// project's order: a later track draws over an earlier one. Their times count frames (see the module's notes).
    pub scripts: Vec<String>,
    /// The font files the scripts' styles name, once each.
    pub fonts: Vec<PathBuf>,
    /// Where the last caption or text clip ends, in seconds on the timeline, at the frame it is
    /// gone on; 0 without either.
    pub end: f64,
}

impl Subtitles {
    /// The subtitle and text tracks of `project`, asset paths relative to `base`, timed by its
    /// frame rate (above 0, which the plan checks first). Each font a track's or a text clip's
    /// style names is read for the name libass finds it by (see [`font_name`]); a font file that
    /// cannot be read fails the render, as a missing video does.
    pub fn new(project: &Project, base: &Path) -> Result<Subtitles, Error> {
        let mut subtitles = Subtitles::default();
        // `(asset id, name in the scripts)` of the fonts read so far.
        let mut names: Vec<(String, String)> = Vec::new();
        let fps = project.settings.fps;
        for track in &project.tracks {
            let fonts: Vec<&str> = match track.kind {
                TrackKind::Subtitle if !track.captions().is_empty() => track
                    .style
                    .iter()
                    .filter_map(|s| s.font.as_deref())
                    .collect(),
                TrackKind::Text if !track.clips().is_empty() => track
                    .clips()
                    .iter()
                    .filter_map(|c| c.style.as_ref()?.font.as_deref())
                    .collect(),
                _ => continue,
            };
            for id in fonts {
                if names.iter().any(|(read, _)| read == id) {
                    continue;
                }
                let Some(asset) = project.asset(id).filter(|a| a.kind == AssetKind::Font) else {
                    continue;
                };
                let path = base.join(&asset.path);
                let data = std::fs::read(&path)
                    .map_err(|e| Error::Media(format!("the font {}: {e}", path.display())))?;
                // A file libass cannot name is still added: a script naming its file name
                // falls back to another font rather than failing.
                let name = font_name(&data).unwrap_or_else(|| file_stem(&path, id));
                names.push((id.to_owned(), name));
                subtitles.fonts.push(path);
            }
            let name = |id: &str| {
                names
                    .iter()
                    .find(|(read, _)| read == id)
                    .map_or_else(|| id.to_owned(), |(_, name)| name.clone())
            };
            let (script, end) = if track.kind == TrackKind::Text {
                let end = track
                    .clips()
                    .iter()
                    .filter_map(|c| c.end())
                    .map(|t| frame_at(t, fps))
                    .max()
                    .unwrap_or(0);
                let clock = |t: f64| frame_at(t, fps) as f64 / 100.0;
                (
                    tandemcut_core::text::to_ass(project, track, &name, &clock),
                    end,
                )
            } else {
                let (track, end) = in_frames(track, fps);
                (tandemcut_core::caption::to_ass(project, &track, &name), end)
            };
            subtitles.scripts.push(script);
            subtitles.end = subtitles.end.max(end as f64 / fps);
        }
        Ok(subtitles)
    }

    /// A libass library with the fonts added; `None` when there is nothing to draw, so a
    /// render without subtitles does not start libass.
    pub fn library(&self) -> Result<Option<Library>, Error> {
        if self.scripts.is_empty() {
            return Ok(None);
        }
        let mut library = Library::new().map_err(ass)?;
        for path in &self.fonts {
            let data = std::fs::read(path)
                .map_err(|e| Error::Media(format!("the font {}: {e}", path.display())))?;
            library
                .add_font(&path.to_string_lossy(), &data)
                .map_err(ass)?;
        }
        Ok(Some(library))
    }
}

/// The frame of `seconds` at `fps`, as for clips ([`frame_of`]), never before frame 0.
fn frame_at(seconds: f64, fps: f64) -> i64 {
    frame_of(seconds, fps).max(0)
}

/// `track` with every caption and word time turned to its frame (see [`frame_at`]), written as
/// that many centiseconds; and the frame the last caption is gone on.
fn in_frames(track: &Timeline, fps: f64) -> (Timeline, i64) {
    let last = track
        .captions()
        .iter()
        .map(|c| frame_at(c.end, fps))
        .max()
        .unwrap_or(0);
    let mut track = track.clone();
    let to_frames = |seconds: &mut f64| *seconds = frame_at(*seconds, fps) as f64 / 100.0;
    for caption in track.captions.iter_mut().flatten() {
        to_frames(&mut caption.start);
        to_frames(&mut caption.end);
        for word in caption.words.iter_mut().flatten() {
            to_frames(&mut word.start);
            to_frames(&mut word.end);
        }
    }
    (track, last)
}

fn file_stem(path: &Path, id: &str) -> String {
    path.file_stem()
        .map_or_else(|| id.to_owned(), |s| s.to_string_lossy().into_owned())
}

fn ass(error: tandemcut_ass::Error) -> Error {
    Error::Media(format!("subtitles: {error}"))
}

/// Draws the subtitles on frames of one size. A frame with nothing to draw goes on as it is,
/// shared; so does a frame drawn before, when it comes again with the same subtitles.
pub(crate) struct Overlay<'l> {
    /// A renderer per track, so each knows whether its own track changed since its last frame.
    layers: Vec<(Renderer<'l>, Track<'l>)>,
    /// The last frame that came in, and what went out for it.
    last: Option<(Arc<VideoFrame>, Arc<VideoFrame>)>,
}

impl<'l> Overlay<'l> {
    /// Draws `subtitles` on `width` × `height` frames, with fonts from `library` (made by
    /// [`Subtitles::library`]), then the computer's own: a font no one has falls back to the
    /// computer's default rather than failing.
    pub fn new(
        library: &'l Library,
        subtitles: &Subtitles,
        width: u32,
        height: u32,
    ) -> Result<Overlay<'l>, Error> {
        let fonts = Fonts {
            system: true,
            ..Fonts::default()
        };
        let layers = subtitles
            .scripts
            .iter()
            .map(|script| {
                Ok((
                    Renderer::new(library, width, height, &fonts).map_err(ass)?,
                    Track::from_ass(library, script).map_err(ass)?,
                ))
            })
            .collect::<Result<_, Error>>()?;
        Ok(Overlay { layers, last: None })
    }

    /// `frame` with the subtitles showing on frame `index` of the timeline (frame 0 at 0 s).
    pub fn frame(&mut self, frame: Arc<VideoFrame>, index: i64) -> Result<Arc<VideoFrame>, Error> {
        // One centisecond per frame (see the module's notes).
        let ms = index * 10;
        let mut changed = false;
        let mut images = Vec::new();
        for (renderer, track) in &mut self.layers {
            let drawn = renderer.render(track, ms);
            changed |= drawn.changed();
            images.extend(drawn);
        }
        if let Some((input, output)) = &self.last
            && !changed
            && Arc::ptr_eq(input, &frame)
        {
            return Ok(Arc::clone(output));
        }
        let output = if images.is_empty() {
            Arc::clone(&frame)
        } else {
            let mut drawn = VideoFrame::clone(&frame);
            let (width, height) = (drawn.width as usize, drawn.height as usize);
            let [luma, chroma] = &mut drawn.planes[..] else {
                return Err(Error::Media(
                    "subtitles are drawn on NV12 frames only".into(),
                ));
            };
            if frame.format != PixelFormat::Nv12 {
                return Err(Error::Media(
                    "subtitles are drawn on NV12 frames only".into(),
                ));
            }
            blend_nv12(
                images,
                &mut Nv12 {
                    width,
                    height,
                    luma: &mut luma.data,
                    luma_stride: luma.stride,
                    chroma: &mut chroma.data,
                    chroma_stride: chroma.stride,
                },
            );
            Arc::new(drawn)
        };
        // The frame that came in stays held, so another frame cannot take its address.
        self.last = Some((frame, Arc::clone(&output)));
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tandemcut_media::{Framer, Yuv};

    /// The font the libass bindings test with.
    fn dejavu() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../tandemcut-ass/tests/fonts/DejaVuSans.ttf")
    }

    /// A 320 × 180 project with these subtitle tracks, as `(id, style, captions)`, and the
    /// DejaVu font as asset `a_font`.
    fn project(tracks: serde_json::Value) -> Project {
        serde_json::from_value(json!({
            "tandemcut": "0.1",
            "rev": 0,
            "head": "0000000000000000",
            "settings": {"width": 320, "height": 180, "fps": 30.0},
            "assets": [
                {"id": "a_font", "kind": "font", "path": dejavu().to_str().unwrap()}
            ],
            "tracks": tracks
        }))
        .unwrap()
    }

    fn caption(id: &str, start: f64, end: f64, text: &str) -> serde_json::Value {
        json!({"id": id, "start": start, "end": end, "text": text})
    }

    fn one_track() -> Project {
        project(json!([
            {"id": "t_v", "kind": "video", "clips": []},
            {"id": "t_s", "kind": "subtitle",
             "style": {"font": "a_font", "size": 24, "color": "#FFFFFF"},
             "captions": [caption("s_1", 0.5, 1.5, "Merhaba"), caption("s_2", 2.0, 2.5, "dünya")]}
        ]))
    }

    #[test]
    fn each_subtitle_track_with_captions_becomes_a_script_naming_its_font_by_the_name_inside() {
        let p = project(json!([
            {"id": "t_s", "kind": "subtitle", "style": {"font": "a_font"},
             "captions": [caption("s_1", 0.5, 1.5, "bir")]},
            {"id": "t_empty", "kind": "subtitle", "style": {"font": "a_font"}, "captions": []},
            {"id": "t_t", "kind": "subtitle", "style": {"font": "a_font"},
             "captions": [caption("s_2", 3.0, 4.25, "iki")]}
        ]));
        let subtitles = Subtitles::new(&p, Path::new("/")).unwrap();
        assert_eq!(subtitles.scripts.len(), 2);
        assert!(subtitles.scripts[0].contains("track t_s"));
        assert!(subtitles.scripts[1].contains("track t_t"));
        for script in &subtitles.scripts {
            assert!(script.contains("Style: Default,DejaVu Sans,"), "{script}");
        }
        // Read once, though two tracks use it.
        assert_eq!(subtitles.fonts, [dejavu()]);
        // Frame 128 at 30 fps: 4.25 s is frame 127.5, which rounds up.
        assert_eq!(subtitles.end, 128.0 / 30.0);
        assert!(
            subtitles.scripts[1].contains("Dialogue: 0,0:00:00.90,0:00:01.28,"),
            "{}",
            subtitles.scripts[1]
        );
    }

    #[test]
    fn without_subtitles_there_is_nothing_to_draw_and_libass_is_not_started() {
        let p = project(json!([{"id": "t_v", "kind": "video", "clips": []}]));
        let subtitles = Subtitles::new(&p, Path::new("/")).unwrap();
        assert_eq!(subtitles, Subtitles::default());
        assert!(subtitles.library().unwrap().is_none());
    }

    #[test]
    fn a_font_file_that_cannot_be_read_fails_and_is_named() {
        let mut p = one_track();
        p.assets[0].path = "/nowhere/Missing-Font.ttf".into();
        let error = Subtitles::new(&p, Path::new("/")).unwrap_err().to_string();
        assert!(error.contains("/nowhere/Missing-Font.ttf"), "{error}");
    }

    #[test]
    fn a_file_that_is_not_a_font_is_named_by_its_file_name_and_still_draws() {
        let dir = std::env::temp_dir().join(format!("tandemcut-not-a-font-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Odd-Font.ttf"), b"not a font").unwrap();
        let mut p = one_track();
        p.assets[0].path = dir.join("Odd-Font.ttf").to_string_lossy().into_owned();
        let subtitles = Subtitles::new(&p, Path::new("/")).unwrap();
        assert!(subtitles.scripts[0].contains("Style: Default,Odd-Font,"));
        // The computer's own fonts draw it, where it has any; above all, nothing fails.
        let library = subtitles.library().unwrap().unwrap();
        let mut overlay = Overlay::new(&library, &subtitles, 320, 180).unwrap();
        overlay.frame(background(), 30).unwrap();
    }

    /// A 320 × 180 NV12 frame of one colour.
    fn background() -> Arc<VideoFrame> {
        let framer = Framer::new(320, 180, Yuv::from_rgb(0x33, 0x44, 0x55)).unwrap();
        Arc::new(framer.blank())
    }

    fn brightest(frame: &VideoFrame) -> u8 {
        frame.planes[0].data.iter().copied().max().unwrap()
    }

    #[test]
    fn captions_are_drawn_while_they_show_and_frames_are_shared_when_nothing_changes() {
        let subtitles = Subtitles::new(&one_track(), Path::new("/")).unwrap();
        let library = subtitles.library().unwrap().unwrap();
        let mut overlay = Overlay::new(&library, &subtitles, 320, 180).unwrap();
        let blank = background();
        let plain = brightest(&blank);

        // Frames at 30 fps. Before the first caption, at 0.5 s: the frame itself.
        let before = overlay.frame(Arc::clone(&blank), 12).unwrap();
        assert!(Arc::ptr_eq(&before, &blank));

        // The caption: a new frame with white ink, the one that came in untouched.
        let shown = overlay.frame(Arc::clone(&blank), 15).unwrap();
        assert!(!Arc::ptr_eq(&shown, &blank));
        assert!(brightest(&shown) > 200, "{}", brightest(&shown));
        assert_eq!(brightest(&blank), plain);

        // The same frame and the same caption: the frame drawn before.
        let again = overlay.frame(Arc::clone(&blank), 30).unwrap();
        assert!(Arc::ptr_eq(&again, &shown));

        // Another frame under the same caption is drawn on, not swapped for the old one.
        let other = background();
        let drawn = overlay.frame(Arc::clone(&other), 33).unwrap();
        assert!(!Arc::ptr_eq(&drawn, &shown) && !Arc::ptr_eq(&drawn, &other));
        assert_eq!(drawn.planes, shown.planes);

        // A caption is gone on the frame at its end.
        let after = overlay.frame(Arc::clone(&other), 45).unwrap();
        assert!(Arc::ptr_eq(&after, &other));

        // The second caption draws differently from the first.
        let second = overlay.frame(Arc::clone(&other), 60).unwrap();
        assert!(brightest(&second) > 200);
        assert_ne!(second.planes, shown.planes);
    }

    #[test]
    fn a_later_track_draws_over_an_earlier_one() {
        let p = project(json!([
            {"id": "t_a", "kind": "subtitle",
             "style": {"font": "a_font", "size": 40, "color": "#FFFFFF", "y": 0.5},
             "captions": [caption("s_1", 0.0, 1.0, "████")]},
            {"id": "t_b", "kind": "subtitle",
             "style": {"font": "a_font", "size": 40, "color": "#000000", "y": 0.5},
             "captions": [caption("s_2", 0.0, 1.0, "████")]}
        ]));
        let subtitles = Subtitles::new(&p, Path::new("/")).unwrap();
        let library = subtitles.library().unwrap().unwrap();
        let mut overlay = Overlay::new(&library, &subtitles, 320, 180).unwrap();
        let drawn = overlay.frame(background(), 15).unwrap();
        // The middle of the blocks: black from the second track, over the first's white.
        let luma = &drawn.planes[0];
        assert!(
            luma.data[90 * luma.stride + 160] < 30,
            "{}",
            luma.data[90 * luma.stride + 160]
        );
    }

    /// A text track with one white block clip, 0.5 s to 1.5 s at 30 fps, fading in and out.
    fn text_track(position: serde_json::Value) -> Project {
        project(json!([
            {"id": "t_v", "kind": "video", "clips": []},
            {"id": "t_text", "kind": "text", "clips": [{
                "id": "c_1", "start": 0.5, "duration": 1.0, "text": "████",
                "style": {"font": "a_font", "size": 40, "color": "#FFFFFF"},
                "position": position,
                "animation": {"in": "fade", "out": "fade"}
            }]}
        ]))
    }

    /// The mean luma of a 9 × 9 square around `(x, y)`.
    fn luma_at(frame: &VideoFrame, x: usize, y: usize) -> f64 {
        let luma = &frame.planes[0];
        let sum: u32 = (y - 4..=y + 4)
            .flat_map(|r| (x - 4..=x + 4).map(move |c| (r, c)))
            .map(|(r, c)| u32::from(luma.data[r * luma.stride + c]))
            .sum();
        f64::from(sum) / 81.0
    }

    #[test]
    fn a_text_clip_is_drawn_at_its_position_and_fades_on_the_frame_clock() {
        let p = text_track(json!({"x": 0.25, "y": 0.25}));
        let subtitles = Subtitles::new(&p, Path::new("/")).unwrap();
        assert_eq!(subtitles.scripts.len(), 1);
        assert!(subtitles.scripts[0].contains("track t_text"));
        assert_eq!(subtitles.fonts, [dejavu()]);
        // 1.5 s is frame 45.
        assert_eq!(subtitles.end, 1.5);
        // 0.3 s of fade is 9 frames, written as 90 "ms" on the frame clock.
        assert!(
            subtitles.scripts[0].contains("\\fad(90,90)"),
            "{}",
            subtitles.scripts[0]
        );

        let library = subtitles.library().unwrap().unwrap();
        let mut overlay = Overlay::new(&library, &subtitles, 320, 180).unwrap();
        let blank = background();
        let plain = luma_at(&blank, 80, 45);
        // Fully in at frame 30 (1 s): white at (80, 45), the background in the middle.
        let shown = overlay.frame(Arc::clone(&blank), 30).unwrap();
        assert!(
            luma_at(&shown, 80, 45) > 200.0,
            "{}",
            luma_at(&shown, 80, 45)
        );
        assert!((luma_at(&shown, 160, 90) - plain).abs() < 1.0);
        // Before the clip and on the frame it ends: nothing.
        assert!(Arc::ptr_eq(
            &overlay.frame(Arc::clone(&blank), 14).unwrap(),
            &blank
        ));
        assert!(Arc::ptr_eq(
            &overlay.frame(Arc::clone(&blank), 45).unwrap(),
            &blank
        ));
        // Midway through the fade in (frame 15 + 4.5): about halfway to white.
        let midway = luma_at(&overlay.frame(Arc::clone(&blank), 19).unwrap(), 80, 45);
        let full = luma_at(&shown, 80, 45);
        let share = (midway - plain) / (full - plain);
        assert!(
            (0.3..0.7).contains(&share),
            "{midway} between {plain} and {full}: {share}"
        );
    }

    #[test]
    fn text_and_subtitle_tracks_draw_in_the_projects_order() {
        let mut p = text_track(json!({"x": 0.5, "y": 0.5}));
        p.tracks.push(
            serde_json::from_value(json!(
                {"id": "t_s", "kind": "subtitle",
                 "style": {"font": "a_font", "size": 40, "color": "#000000", "y": 0.5},
                 "captions": [caption("s_1", 0.5, 1.5, "████")]}
            ))
            .unwrap(),
        );
        let subtitles = Subtitles::new(&p, Path::new("/")).unwrap();
        assert_eq!(subtitles.scripts.len(), 2);
        let library = subtitles.library().unwrap().unwrap();
        let mut overlay = Overlay::new(&library, &subtitles, 320, 180).unwrap();
        // The captions' black, from the later track, over the text's white.
        let drawn = overlay.frame(background(), 30).unwrap();
        assert!(
            luma_at(&drawn, 160, 90) < 30.0,
            "{}",
            luma_at(&drawn, 160, 90)
        );
    }

    #[test]
    fn frames_of_another_size_get_the_captions_scaled_to_them() {
        let subtitles = Subtitles::new(&one_track(), Path::new("/")).unwrap();
        let library = subtitles.library().unwrap().unwrap();
        let mut small = Overlay::new(&library, &subtitles, 320, 180).unwrap();
        let mut large = Overlay::new(&library, &subtitles, 640, 360).unwrap();
        let ink = |frame: &VideoFrame| frame.planes[0].data.iter().filter(|&&y| y > 150).count();
        let small = ink(&small.frame(background(), 30).unwrap());
        let blank = Arc::new(
            Framer::new(640, 360, Yuv::from_rgb(0x33, 0x44, 0x55))
                .unwrap()
                .blank(),
        );
        let large = ink(&large.frame(blank, 30).unwrap());
        // Twice the size each way: about four times the ink.
        let ratio = large as f64 / small as f64;
        assert!((3.0..5.0).contains(&ratio), "{small} → {large}: {ratio}");
    }
}
