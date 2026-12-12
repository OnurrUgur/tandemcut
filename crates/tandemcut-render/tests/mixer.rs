//! The audio mixer (#23) on the sine and ramp fixtures `scripts/make-test-media.sh` makes. In
//! `ramp.wav`, source sample `n` is `(n + 1) / 2^20`, so a test can tell which sample it got and
//! check boundaries to the sample. Without the `ffmpeg` command the fixtures cannot be made, and
//! these tests say so and pass.

mod common;

use std::path::Path;

use serde_json::{Value, json};
use tandemcut_core::Project;
use tandemcut_render::audio::{Mixer, equal_power, soft_clip};

const RATE: f64 = 48_000.0;
/// One step of the ramp.
const STEP: f32 = 1.0 / 1_048_576.0;

/// A project with the fixtures as assets and these tracks.
fn project(tracks: Value) -> Project {
    serde_json::from_value(json!({
        "tandemcut": "0.1",
        "rev": 0,
        "head": "0000000000000000",
        "settings": {"width": 1080, "height": 1920, "fps": 30, "sample_rate": 48000},
        "assets": [
            {"id": "a_sine", "kind": "audio", "path": "sine.wav"},
            {"id": "a_ramp", "kind": "audio", "path": "ramp.wav"},
            {"id": "a_silent", "kind": "video", "path": "video-silent.mp4"},
            {"id": "a_video", "kind": "video", "path": "video.mp4"}
        ],
        "tracks": tracks
    }))
    .unwrap()
}

fn audio_track(id: &str, clips: Value) -> Value {
    json!({"id": id, "kind": "audio", "clips": clips})
}

/// The whole mix from `from` to `to` seconds, interleaved stereo.
fn mix(mixer: &mut Mixer, from: f64, to: f64) -> Vec<f32> {
    mixer
        .mix(from, to)
        .flat_map(|b| b.unwrap().samples)
        .collect()
}

fn left(samples: &[f32], frame: usize) -> f32 {
    samples[frame * 2]
}

fn fixtures() -> Option<&'static Path> {
    common::fixtures()
}

#[test]
fn clip_boundaries_land_on_exact_samples() {
    let Some(dir) = fixtures() else { return };
    // Source samples 48000.. (1 s in), placed at 0.5 s for 1 s.
    let p = project(json!([audio_track(
        "t_1",
        json!([{"id": "c_1", "asset": "a_ramp", "start": 0.5, "in": 1.0, "out": 2.0}])
    )]));
    let mut mixer = Mixer::new(&p, dir);
    assert_eq!(mixer.duration(), 1.5);
    let out = mix(&mut mixer, 0.0, 2.0);
    assert_eq!(out.len(), 2 * 96_000);
    let first = (0.5 * RATE) as usize;
    let last = (1.5 * RATE) as usize - 1;
    assert_eq!(left(&out, first - 1), 0.0);
    assert_eq!(left(&out, first), 48_001.0 * STEP);
    assert_eq!(
        out[first * 2 + 1],
        48_001.0 * STEP,
        "mono plays on both sides"
    );
    assert_eq!(left(&out, last), 96_000.0 * STEP);
    assert_eq!(left(&out, last + 1), 0.0);
    for n in first..=last {
        assert_eq!(
            left(&out, n),
            (48_001 + n - first) as f32 * STEP,
            "frame {n}"
        );
    }
}

#[test]
fn a_seek_gives_the_samples_a_straight_run_gives() {
    let Some(dir) = fixtures() else { return };
    let p = project(json!([
        audio_track(
            "t_1",
            json!([
                {"id": "c_1", "asset": "a_ramp", "start": 0, "in": 0, "out": 1.3, "fade_out": 0.2},
                {"id": "c_2", "asset": "a_ramp", "start": 1.3, "in": 2.0, "out": 3.0, "fade_in": 0.1}
            ])
        ),
        audio_track(
            "t_2",
            json!([{"id": "c_3", "asset": "a_sine", "start": 0.25, "in": 0.5, "out": 2.5, "volume": 0.5}])
        )
    ]));
    let mut mixer = Mixer::new(&p, dir);
    let straight = mix(&mut mixer, 0.0, 2.3);
    for from in [1.2, 0.3, 1.9999, 0.0] {
        let part = mix(&mut mixer, from, 2.3);
        let skip = (from * RATE).round() as usize * 2;
        assert_eq!(part, straight[skip..], "seek to {from}");
    }
}

#[test]
fn levels_add_up_and_volume_scales_them() {
    let Some(dir) = fixtures() else { return };
    let ramp = |id: &str, volume: f64| json!({"id": id, "asset": "a_ramp", "start": 0, "in": 0, "out": 1, "volume": volume});
    let p = project(json!([
        audio_track("t_1", json!([ramp("c_1", 1.0)])),
        audio_track("t_2", json!([ramp("c_2", 2.0)])),
        audio_track("t_3", json!([ramp("c_3", 0.5)]))
    ]));
    let out = mix(&mut Mixer::new(&p, dir), 0.0, 1.0);
    for n in [0, 1, 999, 47_999] {
        assert_eq!(left(&out, n), (n + 1) as f32 * STEP * 3.5, "frame {n}");
    }
}

#[test]
fn fades_follow_the_equal_power_curve() {
    let Some(dir) = fixtures() else { return };
    let p = project(json!([audio_track(
        "t_1",
        json!([{"id": "c_1", "asset": "a_ramp", "start": 0, "in": 0, "out": 2, "fade_in": 0.5, "fade_out": 1}])
    )]));
    let out = mix(&mut Mixer::new(&p, dir), 0.0, 2.0);
    let expect = |n: usize, gain: f64| {
        let want = (n + 1) as f32 * STEP * gain as f32;
        let got = left(&out, n);
        assert!(
            (got - want).abs() <= want.abs() * 1e-5,
            "frame {n}: {got} vs {want}"
        );
    };
    expect(0, 0.0);
    expect(12_000, equal_power(0.5));
    expect(24_000, 1.0);
    expect(47_999, 1.0);
    // The fade out reaches 0 at the clip's end, one sample after its last.
    expect(95_999, equal_power(1.0 / 48_000.0));
    expect(96_000 - 24_000, equal_power(0.5));
}

/// A transition blends two clips of one track: over the samples they share, the earlier one fades
/// out and the later one fades in on the same curve, so the total power stays the same.
#[test]
fn a_transition_crossfades_the_sound_of_the_two_clips() {
    let Some(dir) = fixtures() else { return };
    let gain_at =
        |out: &[f32], n: usize| f64::from(left(out, n)) / f64::from((n + 1) as f32 * STEP);
    let expect = |got: f64, want: f64, what: &str| {
        assert!((got - want).abs() < 1e-4, "{what}: {got} vs {want}");
    };
    // The ramp plays first; the silent video comes in with a 0.25 s transition at 0.75 s.
    let p = project(json!([{"id": "t_1", "kind": "video", "clips": [
        {"id": "c_1", "asset": "a_ramp", "start": 0, "in": 0, "out": 1},
        {"id": "c_2", "asset": "a_silent", "start": 0.75, "in": 0, "out": 1,
         "transition_in": {"type": "fade", "duration": 0.25}}
    ]}]));
    let out = mix(&mut Mixer::new(&p, dir), 0.0, 1.0);
    expect(gain_at(&out, 35_999), 1.0, "before the transition");
    for n in [36_000, 42_000, 47_999] {
        let x = (48_000 - n) as f64 / 12_000.0;
        expect(
            gain_at(&out, n),
            equal_power(x),
            &format!("fade out at {n}"),
        );
    }

    // The silent video first; the ramp comes in with the transition, from source sample 0.
    let p = project(json!([{"id": "t_1", "kind": "video", "clips": [
        {"id": "c_1", "asset": "a_silent", "start": 0, "in": 0, "out": 1},
        {"id": "c_2", "asset": "a_ramp", "start": 0.75, "in": 0, "out": 1,
         "transition_in": {"type": "fade", "duration": 0.25}}
    ]}]));
    let out = mix(&mut Mixer::new(&p, dir), 0.75, 1.75);
    let gain = |k: usize| f64::from(left(&out, k)) / f64::from((k + 1) as f32 * STEP);
    expect(gain(0), 0.0, "fade in starts at 0");
    for k in [3_000, 6_000, 11_999] {
        let x = k as f64 / 12_000.0;
        expect(gain(k), equal_power(x), &format!("fade in at {k}"));
        // Fade in and fade out over the same samples keep the power.
        let out_x = (12_000 - k) as f64 / 12_000.0;
        expect(
            equal_power(x).powi(2) + equal_power(out_x).powi(2),
            1.0,
            "power",
        );
    }
    expect(gain(12_000), 1.0, "after the transition");
}

#[test]
fn muted_tracks_silent_videos_and_gaps_add_nothing() {
    let Some(dir) = fixtures() else { return };
    let p = project(json!([
        {"id": "t_1", "kind": "audio", "muted": true,
         "clips": [{"id": "c_1", "asset": "a_sine", "start": 0, "in": 0, "out": 1}]},
        {"id": "t_2", "kind": "video",
         "clips": [{"id": "c_2", "asset": "a_silent", "start": 0, "in": 0, "out": 1}]}
    ]));
    let out = mix(&mut Mixer::new(&p, dir), 0.0, 1.0);
    assert!(out.iter().all(|&x| x == 0.0));

    // The audio of a video clip plays; the gap after it is silent.
    let p = project(json!([{"id": "t_1", "kind": "video",
        "clips": [{"id": "c_1", "asset": "a_video", "start": 0, "in": 0, "out": 1}]}]));
    let out = mix(&mut Mixer::new(&p, dir), 0.0, 1.5);
    let peak =
        |range: std::ops::Range<usize>| range.map(|n| left(&out, n).abs()).fold(0.0_f32, f32::max);
    assert!(peak(0..48_000) > 0.05, "{}", peak(0..48_000));
    assert_eq!(peak(48_000..72_000), 0.0);
}

#[test]
fn the_sum_never_passes_full_scale() {
    let Some(dir) = fixtures() else { return };
    // Four sines at volume 2 peak at 2: far past full scale before the soft clipper.
    let clips: Vec<Value> = (1..=4)
        .map(|i| {
            audio_track(
                &format!("t_{i}"),
                json!([{"id": format!("c_{i}"), "asset": "a_sine", "start": 0, "in": 0, "out": 1, "volume": 2}]),
            )
        })
        .collect();
    let out = mix(
        &mut Mixer::new(&project(Value::Array(clips)), dir),
        0.0,
        1.0,
    );
    let peak = out.iter().map(|x| x.abs()).fold(0.0_f32, f32::max);
    assert!(peak <= 1.0 && peak > 0.9, "{peak}");
    // A quiet single sine is untouched.
    let p = project(json!([audio_track(
        "t_1",
        json!([{"id": "c_1", "asset": "a_sine", "start": 0, "in": 0, "out": 1}])
    )]));
    let out = mix(&mut Mixer::new(&p, dir), 0.0, 1.0);
    let peak = out.iter().map(|x| x.abs()).fold(0.0_f32, f32::max);
    assert!(
        (peak - 0.25).abs() < 1e-4 && soft_clip(peak) == peak,
        "{peak}"
    );
}
