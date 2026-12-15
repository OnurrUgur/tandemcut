//! Preview copies (#122): which sources get one, and that the copy shows the source's frames at
//! the source's times.

mod common;

use std::path::{Path, PathBuf};

use common::fixtures;
use tandemcut_media::{
    LONGEST_SIDE, MOST_GAP_WORK, Preview, VideoDecoder, VideoFrame, VideoOptions,
    longest_keyframe_gap, make_preview_in, preview_in,
};

/// A gap of any length gets a copy: the fixtures are too small to need one.
const ANY: f64 = 0.0;

/// A cache folder of its own for each test, as `<cache>/preview`.
fn cache(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("preview")
        .join(name);
    let _ = std::fs::remove_dir_all(&root);
    root.join("preview")
}

/// The mean luma of a frame: in the index fixtures, 16 + 2 × the frame's index.
fn luma(frame: &VideoFrame) -> f64 {
    let plane = &frame.planes[0];
    let mut sum = 0u64;
    for row in 0..frame.height as usize {
        for &y in &plane.data[row * plane.stride..][..frame.width as usize] {
            sum += u64::from(y);
        }
    }
    sum as f64 / (f64::from(frame.width) * f64::from(frame.height))
}

/// Every frame of `path`, in order.
fn all_frames(path: &Path) -> Vec<VideoFrame> {
    let mut decoder = VideoDecoder::open(path, VideoOptions::default()).unwrap();
    let mut frames = vec![decoder.seek(0.0).unwrap().unwrap()];
    while let Some(frame) = decoder.next_frame().unwrap() {
        frames.push(frame);
    }
    frames
}

#[test]
fn the_longest_keyframe_gap_counts_to_the_end() {
    let Some(dir) = fixtures() else { return };
    // One keyframe at 0.5 s, the last frame showing until 8.5 s.
    let gap = longest_keyframe_gap(&dir.join("index-long-gop.mp4"))
        .unwrap()
        .unwrap();
    assert!((gap - 8.0).abs() < 0.11, "{gap}");
    // A keyframe each second.
    let gap = longest_keyframe_gap(&dir.join("index.mp4"))
        .unwrap()
        .unwrap();
    assert!((gap - 1.0).abs() < 0.04, "{gap}");
    assert_eq!(longest_keyframe_gap(&dir.join("audio.wav")).unwrap(), None);
}

#[test]
fn sources_with_little_work_between_keyframes_audio_and_images_get_no_copy() {
    let Some(dir) = fixtures() else { return };
    let cache = cache("not-needed");
    // index-long-gop.mp4's 8 s gap is little work at 128 × 96 and 10 fps.
    for (name, most_work) in [
        ("index.mp4", 2.0 * 30.0 * 64.0 * 48.0),
        ("index-long-gop.mp4", MOST_GAP_WORK),
        ("audio.wav", ANY),
        ("image.png", ANY),
    ] {
        let source = dir.join(name);
        assert_eq!(
            preview_in(&source, Some(&cache)),
            Preview::Missing,
            "{name}"
        );
        assert_eq!(
            make_preview_in(&source, &cache, most_work).unwrap(),
            Preview::NotNeeded,
            "{name}"
        );
        assert_eq!(
            preview_in(&source, Some(&cache)),
            Preview::NotNeeded,
            "{name}"
        );
    }
    assert!(
        !std::fs::read_dir(&cache).unwrap().any(|e| e
            .unwrap()
            .path()
            .extension()
            .is_some_and(|x| x == "mov")),
        "no copy is written"
    );
}

#[test]
fn the_copy_shows_the_sources_frame_at_every_time() {
    let Some(dir) = fixtures() else { return };
    let source = dir.join("index-long-gop.mp4");
    let cache = cache("long-gop");
    let Preview::Ready(copy) = make_preview_in(&source, &cache, ANY).unwrap() else {
        panic!("a source with an 8 s GOP gets a copy");
    };
    assert_eq!(
        preview_in(&source, Some(&cache)),
        Preview::Ready(copy.clone())
    );
    assert_eq!((copy.width, copy.height), (128, 96));
    assert!(!copy.scaled);
    assert!(copy.width.max(copy.height) <= LONGEST_SIDE);

    // The 8 s gap is gone: a keyframe every 5 frames, half a second at 10 fps. Across the second
    // of dropped frames the gap can still reach 0.4 + 1.1 s.
    let gap = longest_keyframe_gap(&copy.path).unwrap().unwrap();
    assert!(gap <= 1.51, "the copy's longest keyframe gap is {gap} s");

    let frames = all_frames(&source);
    let copied = all_frames(&copy.path);
    assert_eq!(frames.len(), 70);
    assert_eq!(copied.len(), frames.len(), "every frame is copied");
    for (theirs, ours) in frames.iter().zip(&copied) {
        assert!(
            (ours.pts + copy.shift - theirs.pts).abs() < 1e-4,
            "a frame at {} in the source is at {} + {} in the copy",
            theirs.pts,
            ours.pts,
            copy.shift
        );
        assert!(
            (luma(ours) - luma(theirs)).abs() < 2.0,
            "the frame at {}: luma {} in the copy, {} in the source",
            theirs.pts,
            luma(ours),
            luma(theirs)
        );
    }

    // A seek finds the same frame, between frames and across the dropped ones too.
    let mut decoder = VideoDecoder::open(&copy.path, VideoOptions::default()).unwrap();
    let mut original = VideoDecoder::open(&source, VideoOptions::default()).unwrap();
    for t in [0.0, 0.55, 3.42, 3.95, 4.05, 6.3, 8.45, 9.0] {
        let ours = decoder.seek(t - copy.shift).unwrap().unwrap();
        let theirs = original.seek(t).unwrap().unwrap();
        assert!((ours.pts + copy.shift - theirs.pts).abs() < 1e-4, "at {t}");
        assert!((luma(&ours) - luma(&theirs)).abs() < 2.0, "at {t}");
    }
}

#[test]
fn a_copy_is_made_once_and_again_for_a_changed_file() {
    let Some(dir) = fixtures() else { return };
    let cache = cache("again");
    let work = cache.parent().unwrap().join("files");
    std::fs::create_dir_all(&work).unwrap();
    let source = work.join("long.mp4");
    std::fs::copy(dir.join("index-long-gop.mp4"), &source).unwrap();

    let Preview::Ready(first) = make_preview_in(&source, &cache, ANY).unwrap() else {
        panic!("a copy is made");
    };
    let made = std::fs::metadata(&first.path).unwrap().modified().unwrap();
    assert_eq!(
        make_preview_in(&source, &cache, ANY).unwrap(),
        Preview::Ready(first.clone())
    );
    assert_eq!(
        std::fs::metadata(&first.path).unwrap().modified().unwrap(),
        made,
        "the second call keeps the copy"
    );

    // Another file at the same path is another source.
    std::fs::copy(dir.join("index.mp4"), &source).unwrap();
    assert_eq!(preview_in(&source, Some(&cache)), Preview::Missing);
    assert_eq!(
        make_preview_in(&source, &cache, MOST_GAP_WORK).unwrap(),
        Preview::NotNeeded
    );

    // A copy deleted from the cache is made again.
    std::fs::copy(dir.join("index-long-gop.mp4"), &source).unwrap();
    let Preview::Ready(copy) = make_preview_in(&source, &cache, ANY).unwrap() else {
        panic!("a copy is made");
    };
    std::fs::remove_file(&copy.path).unwrap();
    assert_eq!(preview_in(&source, Some(&cache)), Preview::Missing);
    assert!(matches!(
        make_preview_in(&source, &cache, ANY).unwrap(),
        Preview::Ready(_)
    ));
}

#[test]
fn a_copy_another_process_is_making_is_left_to_it() {
    let Some(dir) = fixtures() else { return };
    let cache = cache("locked");
    let source = dir.join("index-long-gop.mp4");
    // Find the copy's name, then take its lock as another process would.
    let Preview::Ready(copy) = make_preview_in(&source, &cache, ANY).unwrap() else {
        panic!("a copy is made");
    };
    let key = copy.path.file_stem().unwrap().to_str().unwrap().to_owned();
    std::fs::remove_file(&copy.path).unwrap();
    let lock = cache.join(format!("{key}.lock"));
    std::fs::write(&lock, "").unwrap();
    assert_eq!(
        make_preview_in(&source, &cache, ANY).unwrap(),
        Preview::Missing
    );
    assert!(lock.exists(), "the other process's lock stays");
    std::fs::remove_file(&lock).unwrap();
    assert!(matches!(
        make_preview_in(&source, &cache, ANY).unwrap(),
        Preview::Ready(_)
    ));
}
