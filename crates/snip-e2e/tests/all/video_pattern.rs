//! The video test pattern.

use snip_e2e::video_pattern::paint_frame;
use snip_media::marks::{MARKS_MIN, read_counter, read_stripe};
use snip_media::test_programs::pattern_had_no_clock;

#[test]
fn frame_painter_draws_the_counter() {
    let width = 800;
    let stride = width as usize * 4;
    let mut bitmap = vec![128u8; stride * MARKS_MIN.h as usize];
    paint_frame(&mut bitmap, stride, width, 137, 60, 1);
    assert_eq!(read_counter(&bitmap, stride), Some(137));
    assert!(!read_stripe(&bitmap, stride, width));
    paint_frame(&mut bitmap, stride, width, 120, 60, 1);
    assert_eq!(read_counter(&bitmap, stride), Some(120));
    assert!(read_stripe(&bitmap, stride, width));
}

/// Six seconds of `pattern.exe --video --log`: its own pacing first, then its tones against
/// its stripes. Six, not three: the pacing is judged only once the display settled, at least
/// 2.5 s in (`video_pattern::SETTLE_MIN`), and a run that never settles fails.
///
/// **Ruling:** the on-screen pattern cannot place its tone
/// within the 5 ms first asked for (it measured 0 to 43 ms off, with the pattern evenly paced).
/// The product's A/V alignment is judged by the deterministic synthetic-clip tests instead
/// (`snip-media/tests/all/encoder.rs`, `assert_clean_two_seconds`: within 25 ms; they measure
/// +10 ms, the known AAC offset). This test's tone
/// check is informational: it prints every tone-minus-stripe offset and fails only past 50 ms,
/// which means the pattern itself is broken. The pacing check stays strict: an unevenly paced
/// pattern must never be read as a recorder's fault.
///
/// On a display without a refresh clock (a virtual one) the even refreshes can't be judged.
/// The test says so (`NOT JUDGED`, shown for a passing run too: `.config/nextest.toml`) and
/// still checks the rest: the frame numbers' steps, the stripes, the tones and their offsets.
#[test]
#[ignore = "desktop: shows the pattern and plays a tone. When the user is away, run `cargo test -p snip-e2e --test all video_pattern::smoke_six_seconds -- --ignored --exact --nocapture`"]
fn smoke_six_seconds() {
    let dir = std::path::Path::new(concat!(
        env!("CARGO_TARGET_TMPDIR"),
        "/snip-video-pattern-smoke"
    ));
    let _ = std::fs::create_dir_all(dir);
    let log = dir.join("pattern.log");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_pattern"))
        .args(["--video", "--seconds", "6", "--log"])
        .arg(&log)
        .output()
        .expect("start pattern.exe");
    // The pattern says on stderr (and exits with 3) when its own pacing was uneven.
    let stderr = String::from_utf8_lossy(&out.stderr);
    let text = std::fs::read_to_string(&log).expect("log");
    let times = |kind: &str| -> Vec<i64> {
        text.lines()
            .filter_map(|l| {
                let mut p = l.split(' ');
                (p.next() == Some(kind)).then(|| p.next_back()?.parse().ok())?
            })
            .collect()
    };
    // The pattern's own pacing first: with frames off their refresh slots, the stripes and
    // tones say nothing about anything.
    let pacing: Vec<u64> = text
        .lines()
        .find_map(|l| l.strip_prefix("pacing "))
        .map(|l| l.split(' ').filter_map(|v| v.parse().ok()).collect())
        .unwrap_or_default();
    eprintln!("pacing (presents judged, slips, readings not judged): {pacing:?}");
    if pattern_had_no_clock(&text) {
        eprintln!(
            "NOT JUDGED: whether the pattern's frames came evenly. This display gives no refresh clock; run the test on a real screen."
        );
        assert_eq!(pacing, [0, 0, 0], "{stderr}");
        assert_eq!(out.status.code(), Some(3), "not a pass either: {stderr}");
    } else {
        assert!(
            matches!(pacing[..], [p, 0, _] if p > 0),
            "the pattern's own frames were not evenly paced, or could not be judged (pacing {pacing:?}: presents judged, slips, readings without a per-present refresh)\n{stderr}"
        );
        assert!(out.status.success(), "{stderr}");
    }
    let (stripes, tones) = (times("stripe"), times("tone"));
    assert_eq!((stripes.len(), tones.len()), (6, 6), "{text}");
    let _ = std::fs::remove_dir_all(dir);
    // Tone minus stripe per pair, in ms: both are real times (the stripe's from the swap
    // chain's statistics, the tone's from the audio clock).
    let offsets: Vec<f64> = stripes
        .iter()
        .zip(&tones)
        .map(|(s, t)| (t - s) as f64 / 10_000.0)
        .collect();
    // Informational (see the ruling above): the numbers, and a bound only a broken pattern
    // passes.
    eprintln!("tone minus stripe (ms): {offsets:.1?}");
    assert!(
        offsets.iter().all(|o| o.abs() <= 50.0),
        "tone minus stripe {offsets:.1?} ms, past the 50 ms bound: the pattern's tone is broken\n{text}{stderr}"
    );
}
