//! System sound through the real speakers. Never the microphone (decision D3).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, missing_docs)]

use std::process::Command;
use std::time::Duration;

use snip_media::audio::{AudioCapture, AudioSourceState, RATE, now};
use snip_media::marks::TONE_HZ;
use snip_media::timeline::TICKS_PER_SECOND;

/// Goertzel power of `hz` in mono `x` at `RATE`.
fn power(x: &[f32], hz: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * hz / f64::from(RATE);
    let c = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &v in x {
        let s = f64::from(v) + c * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    s1 * s1 + s2 * s2 - c * s1 * s2
}

/// `pattern.exe` in this test build's profile folder (`target/<profile>/pattern.exe`).
fn pattern_exe() -> std::path::PathBuf {
    snip_media::test_programs::test_program("pattern.exe").unwrap_or_else(|e| panic!("{e}"))
}

#[test]
#[ignore = "desktop: plays the test tone through the speakers; run with --ignored when the user is away"]
fn system_sound_hears_the_pattern_tone() {
    let _one = crate::DESKTOP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut pattern = Command::new(pattern_exe())
        .args(["--video", "--seconds", "5"])
        .spawn()
        .expect("build snip-e2e's pattern.exe first");
    std::thread::sleep(Duration::from_millis(800));
    let mut audio = AudioCapture::open(true, false);
    assert_eq!(audio.system_state(), AudioSourceState::Active);
    let start = audio.started_at();
    std::thread::sleep(Duration::from_millis(2_300));
    let samples = audio.read(start + 2 * TICKS_PER_SECOND);
    let _ = pattern.kill();
    let _ = pattern.wait();
    assert_eq!(samples.len(), 2 * RATE as usize * 2);
    assert!(now() > start);

    let mono: Vec<f32> = samples.chunks(2).map(|f| (f[0] + f[1]) / 2.0).collect();
    let window = RATE as usize / 50; // 20 ms, inside the 50 ms tone
    let (mut tone, mut off) = (0.0f64, 0.0f64);
    for w in mono.chunks(window / 2) {
        if w.len() < window / 2 {
            break;
        }
        tone = tone.max(power(w, f64::from(TONE_HZ)));
        off = off.max(power(w, f64::from(TONE_HZ) * 1.7));
    }
    assert!(tone > 1.0, "no {TONE_HZ} Hz tone heard (power {tone})");
    assert!(
        tone > off * 10.0,
        "tone {tone} not above the off-band {off}"
    );
}
