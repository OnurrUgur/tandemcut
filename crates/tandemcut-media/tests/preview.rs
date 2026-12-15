//! Preview copies (#122): which sources get one, and that the copy shows the source's frames at
//! the source's times.

mod common;

use std::path::{Path, PathBuf};

use common::fixtures;
use tandemcut_media::{
    LONGEST_SIDE, MOST_GAP_WORK, Preview, Pruned, VideoDecoder, VideoFrame, VideoOptions,
    longest_keyframe_gap, make_preview_in, preview_in, prune_previews_in,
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
    let held = std::fs::File::open(&lock).unwrap();
    held.try_lock().unwrap();
    assert_eq!(
        make_preview_in(&source, &cache, ANY).unwrap(),
        Preview::Missing
    );
    // Nor does pruning touch it.
    assert_eq!(prune_previews_in(&cache, 0).unwrap().stale, 0);
    assert!(lock.exists(), "the other process's lock stays");
    drop(held);
    assert!(matches!(
        make_preview_in(&source, &cache, ANY).unwrap(),
        Preview::Ready(_)
    ));
}

#[test]
fn a_killed_process_leaves_no_lock_and_its_part_file_goes() {
    let Some(dir) = fixtures() else { return };
    let cache = cache("killed");
    let source = dir.join("index-long-gop.mp4");
    let Preview::Ready(copy) = make_preview_in(&source, &cache, ANY).unwrap() else {
        panic!("a copy is made");
    };
    let key = copy.path.file_stem().unwrap().to_str().unwrap().to_owned();
    // What a process killed halfway leaves: the lock file, no one holding it, a part file and
    // no note.
    std::fs::remove_file(&copy.path).unwrap();
    std::fs::remove_file(cache.join(format!("{key}.json"))).unwrap();
    let part = cache.join(format!("{key}.999999.part"));
    std::fs::write(&part, vec![0u8; 4096]).unwrap();
    assert!(cache.join(format!("{key}.lock")).exists());
    assert!(matches!(
        make_preview_in(&source, &cache, ANY).unwrap(),
        Preview::Ready(_)
    ));
    assert!(!part.exists(), "the dead process's part file is deleted");
}

#[test]
fn two_names_for_one_file_are_one_source() {
    let Some(dir) = fixtures() else { return };
    let cache = cache("names");
    let work = cache.parent().unwrap().join("files");
    std::fs::create_dir_all(work.join("sub")).unwrap();
    let source = work.join("long.mp4");
    std::fs::copy(dir.join("index-long-gop.mp4"), &source).unwrap();
    let Preview::Ready(copy) = make_preview_in(&source, &cache, ANY).unwrap() else {
        panic!("a copy is made");
    };
    let dotted = work.join("sub/../long.mp4");
    assert_eq!(
        preview_in(&dotted, Some(&cache)),
        Preview::Ready(copy.clone())
    );
    #[cfg(unix)]
    {
        let link = work.join("link.mp4");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&source, &link).unwrap();
        assert_eq!(preview_in(&link, Some(&cache)), Preview::Ready(copy));
    }
    let copies = std::fs::read_dir(&cache)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|x| x == "mov")
        })
        .count();
    assert_eq!(copies, 1);
}

#[test]
fn a_copy_that_failed_is_not_tried_again_until_the_source_changes() {
    let Some(dir) = fixtures() else { return };
    let cache = cache("failed");
    let work = cache.parent().unwrap().join("files");
    std::fs::create_dir_all(&work).unwrap();
    let source = work.join("cut.mp4");
    let whole = std::fs::read(dir.join("index-long-gop.mp4")).unwrap();
    std::fs::write(&source, &whole[..whole.len() / 2]).unwrap();

    assert!(make_preview_in(&source, &cache, ANY).is_err());
    let Preview::Failed(why) = preview_in(&source, Some(&cache)) else {
        panic!("the failure is noted");
    };
    assert!(!why.is_empty());
    // The next call gives the failure without reading the source again.
    assert_eq!(
        make_preview_in(&source, &cache, ANY).unwrap(),
        Preview::Failed(why)
    );
    // A pruning keeps the note: the source is still there, unchanged.
    assert_eq!(prune_previews_in(&cache, 0).unwrap(), Pruned::default());

    // The whole file is another source: it gets its copy.
    std::fs::write(&source, &whole).unwrap();
    assert!(matches!(
        make_preview_in(&source, &cache, ANY).unwrap(),
        Preview::Ready(_)
    ));
}

#[test]
fn pruning_deletes_copies_of_changed_and_gone_sources_and_the_oldest_past_the_size() {
    let Some(dir) = fixtures() else { return };
    let cache = cache("prune");
    let work = cache.parent().unwrap().join("files");
    std::fs::create_dir_all(&work).unwrap();
    let mut copies = Vec::new();
    for name in ["a", "b", "c", "d"] {
        let source = work.join(format!("{name}.mp4"));
        std::fs::copy(dir.join("index-long-gop.mp4"), &source).unwrap();
        let Preview::Ready(copy) = make_preview_in(&source, &cache, ANY).unwrap() else {
            panic!("a copy is made");
        };
        copies.push((source, copy));
    }
    let size = std::fs::metadata(&copies[0].1.path).unwrap().len();
    assert_eq!(
        prune_previews_in(&cache, u64::MAX).unwrap(),
        Pruned::default()
    );

    // `a` is gone, `b` was replaced by another file.
    std::fs::remove_file(&copies[0].0).unwrap();
    std::fs::copy(dir.join("index.mp4"), &copies[1].0).unwrap();
    // `d` was read long ago, `c` just now.
    let note = |copy: &tandemcut_media::PreviewCopy| copy.path.with_extension("json");
    let long_ago = std::time::SystemTime::now() - tandemcut_media::IN_USE * 2;
    std::fs::File::options()
        .write(true)
        .open(note(&copies[3].1))
        .unwrap()
        .set_modified(long_ago)
        .unwrap();

    // Room for one copy: the stale two go, then `d`, used longest ago.
    let pruned = prune_previews_in(&cache, size).unwrap();
    assert_eq!((pruned.stale, pruned.evicted), (2, 1), "{pruned:?}");
    assert!(pruned.bytes >= 3 * size);
    for (source, copy) in &copies[..2] {
        assert!(
            !copy.path.exists() && !note(copy).exists(),
            "{}",
            source.display()
        );
    }
    assert!(!copies[3].1.path.exists() && !note(&copies[3].1).exists());
    assert_eq!(
        preview_in(&copies[2].0, Some(&cache)),
        Preview::Ready(copies[2].1.clone())
    );
    let left: Vec<String> = std::fs::read_dir(&cache)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let key = copies[2]
        .1
        .path
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    // Only `c`'s files are left, its lock file among them.
    assert!(left.iter().all(|f| f.starts_with(&key)), "{left:?}");
}

/// A copy in use is never deleted to make room, even when it alone passes the size: deleting it
/// would only make it again on the next read, the whole source each time (#122 review).
#[test]
fn copies_in_use_stay_past_the_size_and_are_not_made_again() {
    let Some(dir) = fixtures() else { return };
    let cache = cache("in-use");
    let work = cache.parent().unwrap().join("files");
    std::fs::create_dir_all(&work).unwrap();
    let mut copies = Vec::new();
    for name in ["a", "b"] {
        let source = work.join(format!("{name}.mp4"));
        std::fs::copy(dir.join("index-long-gop.mp4"), &source).unwrap();
        let Preview::Ready(copy) = make_preview_in(&source, &cache, ANY).unwrap() else {
            panic!("a copy is made");
        };
        copies.push((source, copy));
    }
    // Room for less than one copy, but both were just made.
    assert_eq!(prune_previews_in(&cache, 1).unwrap(), Pruned::default());
    for (source, copy) in &copies {
        let made = std::fs::metadata(&copy.path).unwrap().modified().unwrap();
        assert_eq!(
            make_preview_in(source, &cache, ANY).unwrap(),
            Preview::Ready(copy.clone())
        );
        assert_eq!(
            std::fs::metadata(&copy.path).unwrap().modified().unwrap(),
            made,
            "the copy was not made again"
        );
    }
}

/// The copy of a damaged source decodes cleanly, so its note keeps where the source is damaged
/// (#106); a whole source's copy notes none.
#[test]
fn a_copy_keeps_where_its_source_is_damaged() {
    let Some(dir) = fixtures() else { return };
    let copies = cache("damaged");
    let Preview::Ready(copy) =
        make_preview_in(&dir.join("video-damaged.mp4"), &copies, ANY).unwrap()
    else {
        panic!("a copy is made");
    };
    let at = copy.damaged.expect("the damage is kept");
    assert!((2.0..3.0).contains(&at), "damaged from {at}");
    let mut decoder = VideoDecoder::open(&copy.path, VideoOptions::default()).unwrap();
    while decoder.next_frame().unwrap().is_some() {}
    assert_eq!(decoder.damaged(), None, "the copy itself is whole");
    assert_eq!(
        preview_in(&dir.join("video-damaged.mp4"), Some(&copies)),
        Preview::Ready(copy)
    );

    let Preview::Ready(whole) = make_preview_in(&dir.join("index.mp4"), &copies, ANY).unwrap()
    else {
        panic!("a copy is made");
    };
    assert_eq!(whole.damaged, None);
}
