//! Renders a 1080p30 project of a given length, cut from one source, for the memory benchmark
//! (`bench/memory.sh`, #13). Prints one line of JSON with what the render did. Exits with 2 on
//! bad input and 1 when the render fails.
//!
//! ```sh
//! cargo run --release -p tandemcut-render --example render_memory -- SOURCE MINUTES OUTPUT
//! ```
//!
//! The project is 30-second clips of SOURCE, each from its own place in it (the same places on
//! every run): a cut every 30 s, about the 20 cuts in 10 minutes of D10's benchmark.

use std::path::Path;

use serde_json::json;
use tandemcut_core::Project;
use tandemcut_render::{RenderOptions, render};

/// Seconds of each clip.
const CLIP: f64 = 30.0;

/// Stops on bad input, with exit status 2.
fn bad_input(message: impl std::fmt::Display) -> ! {
    eprintln!("render_memory: {message}");
    eprintln!("usage: render_memory SOURCE MINUTES OUTPUT   (MINUTES: a whole number, 1 or more)");
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [source, minutes, output] = &args[..] else {
        bad_input("three arguments are needed");
    };
    let minutes = match minutes.parse::<u32>() {
        Ok(m) if m >= 1 => m,
        _ => bad_input(format!(
            "MINUTES must be a whole number, 1 or more, not {minutes:?}"
        )),
    };
    let source = std::fs::canonicalize(source)
        .unwrap_or_else(|e| bad_input(format!("the source {source}: {e}")));
    let length = match tandemcut_media::probe(&source) {
        Ok(info) => info.duration.unwrap_or(0.0),
        Err(e) => bad_input(format!("the source {}: {e}", source.display())),
    };
    if length <= CLIP {
        bad_input(format!("the source must be longer than {CLIP} s"));
    }

    // xorshift: the same in-points on every run.
    let mut state: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % 1_000_000) as f64 / 1_000_000.0
    };
    let total = f64::from(minutes) * 60.0;
    let mut clips = Vec::new();
    let mut start = 0.0;
    while start < total - 1e-9 {
        let take = CLIP.min(total - start);
        let at = ((length - take) * next() * 1000.0).floor() / 1000.0;
        clips.push(json!({
            "id": format!("c_{}", clips.len()),
            "asset": "a_src",
            "start": start,
            "in": at,
            "out": at + take,
        }));
        start += take;
    }
    let cuts = clips.len() - 1;
    let project: Project = serde_json::from_value(json!({
        "tandemcut": "0.1",
        "rev": 0,
        "head": "0000000000000000",
        "settings": {"width": 1920, "height": 1080, "fps": 30, "sample_rate": 48000},
        "assets": [{"id": "a_src", "kind": "video", "path": source}],
        "tracks": [{"id": "t_v", "kind": "video", "clips": clips}]
    }))
    .expect("a valid project");

    let rendered = render(
        &project,
        Path::new("/"),
        &RenderOptions::new(output),
        |_| {},
    )
    .unwrap_or_else(|e| {
        eprintln!("render failed: {e}");
        std::process::exit(1);
    });
    let seconds = rendered.elapsed.as_secs_f64();
    println!(
        "{}",
        json!({
            "minutes": minutes,
            "cuts": cuts,
            "frames": rendered.frames,
            "seconds": (seconds * 10.0).round() / 10.0,
            "fps": (rendered.frames as f64 / seconds).round() as u64,
            "peak_bytes": rendered.peak_memory,
        })
    );
}
