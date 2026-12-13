//! `tandemcut frame` (#18), run as the real binary on a project of captions only, so it needs no
//! media made by the `ffmpeg` command. That each frame is the render's own is tested in
//! `tandemcut-render`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A folder with `film.tandem.json`: 640 × 360 at 30 fps, two seconds of captions in the
/// DejaVu font the libass bindings test with.
fn project(name: &str) -> Scratch {
    let dir = std::env::temp_dir().join(format!("tandemcut-frame-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("fonts")).unwrap();
    let font =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../tandemcut-ass/tests/fonts/DejaVuSans.ttf");
    std::fs::copy(font, dir.join("fonts/DejaVuSans.ttf")).unwrap();
    let project = json!({
        "tandemcut": "0.1",
        "rev": 0,
        "head": "0000000000000000",
        "settings": {"width": 640, "height": 360, "fps": 30.0, "background": "#203040"},
        "assets": [{"id": "a_font", "kind": "font", "path": "fonts/DejaVuSans.ttf"}],
        "tracks": [{"id": "t_s", "kind": "subtitle",
                    "style": {"font": "a_font", "size": 48, "color": "#FFFFFF"},
                    "captions": [
                        {"id": "s_1", "start": 0.0, "end": 1.0, "text": "Bir"},
                        {"id": "s_2", "start": 1.0, "end": 2.0, "text": "İki"}
                    ]}]
    });
    std::fs::write(
        dir.join("film.tandem.json"),
        serde_json::to_string_pretty(&project).unwrap(),
    )
    .unwrap();
    Scratch(dir)
}

fn tandemcut(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tandemcut"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn json_of(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{e}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

/// Width and height from a JPEG's start-of-frame marker.
fn jpeg_size(path: &Path) -> (u32, u32) {
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(&bytes[..2], &[0xFF, 0xD8], "not a JPEG");
    let mut i = 2;
    while i + 9 < bytes.len() {
        assert_eq!(bytes[i], 0xFF);
        let marker = bytes[i + 1];
        let length = usize::from(u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]));
        if (0xC0..=0xC3).contains(&marker) {
            let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]);
            let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]);
            return (u32::from(w), u32::from(h));
        }
        i += 2 + length;
    }
    panic!("no start-of-frame marker");
}

#[test]
fn a_frame_is_written_at_the_width_asked_for() {
    let p = project("at");
    let out = tandemcut(&p.0, &["frame", "--at", "0:01.51", "-o", "frame.jpg"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Wrote frame.jpg: frame 45 at 0:01.500, 960x540.\n"
    );
    assert_eq!(jpeg_size(&p.0.join("frame.jpg")), (960, 540));

    let out = tandemcut(
        &p.0,
        &[
            "frame",
            "--at",
            "0.2",
            "--width",
            "321",
            "-o",
            "small.jpeg",
            "--json",
        ],
    );
    assert!(out.status.success());
    assert_eq!(
        json_of(&out),
        json!({"output": "small.jpeg", "width": 320, "height": 180, "frame": 6, "time": 0.2})
    );
    assert_eq!(jpeg_size(&p.0.join("small.jpeg")), (320, 180));
}

#[test]
fn a_sheet_lists_the_times_it_shows() {
    let p = project("sheet");
    let out = tandemcut(
        &p.0,
        &["frame", "--sheet", "4", "-o", "sheet.jpg", "--json"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value = json_of(&out);
    assert_eq!(value["columns"], 2);
    assert_eq!(value["rows"], 2);
    assert_eq!(
        value["times"],
        json!([
            0.23333333333333334,
            0.7333333333333333,
            1.2333333333333334,
            1.7333333333333334
        ])
    );
    let size = (
        value["width"].as_u64().unwrap() as u32,
        value["height"].as_u64().unwrap() as u32,
    );
    assert_eq!(jpeg_size(&p.0.join("sheet.jpg")), size);
    assert!(size.0 <= 1920 && size.0 > 1900, "{size:?}");

    let out = tandemcut(&p.0, &["frame", "--sheet", "2", "-o", "two.jpg"]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Wrote two.jpg: 2 frames, 2 across and 1 down, 1920x550.\n\
         Times, left to right and top to bottom: 0:00.500, 0:01.500\n"
    );
}

#[test]
fn what_cannot_be_shown_is_refused_with_a_reason() {
    let p = project("refused");
    let out = tandemcut(&p.0, &["frame", "--at", "2", "-o", "late.jpg", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let message = json_of(&out)["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        message.contains("past the end of the edit, 0:02.000"),
        "{message}"
    );
    assert!(!p.0.join("late.jpg").exists());

    let out = tandemcut(&p.0, &["frame", "--at", "1", "-o", "frame.png"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("does not end in .jpg"));

    // One of the two, never both or neither.
    for args in [
        &["frame", "--at", "1", "--sheet", "4", "-o", "x.jpg"][..],
        &["frame", "-o", "x.jpg"][..],
        &["frame", "--sheet", "0", "-o", "x.jpg"][..],
    ] {
        assert_eq!(tandemcut(&p.0, args).status.code(), Some(1), "{args:?}");
    }
    // The project is left as it was.
    let after: Value =
        serde_json::from_str(&std::fs::read_to_string(p.0.join("film.tandem.json")).unwrap())
            .unwrap();
    assert_eq!(after["rev"], 0);
}
