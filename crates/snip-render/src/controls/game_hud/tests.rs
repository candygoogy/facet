use super::*;
use crate::renderer::{Backend, Renderer};

fn ms(v: u64) -> Duration {
    Duration::from_millis(v)
}

fn monitor_1080p() -> Rect {
    Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    }
}

fn caps(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn indicator_full_lifecycle_and_zero_hz_holds_and_live() {
    let shortcut = caps(&["Win", "Shift", "R"]);
    let m = measure_game_hud(monitor_1080p(), 100, &shortcut);
    let t0 = Instant::now();
    let mut clock = GameHudClock::new(true, true);

    assert_eq!(clock.phase(t0), GameHudPhase::Idle);
    assert!(clock.snapshot(&m, t0).is_none());
    assert!(!clock.needs_frame(t0));
    assert_eq!(clock.next_due(t0), None);
    assert!(!clock.is_gone(t0));

    clock.start(t0);
    assert_eq!(clock.phase(t0), GameHudPhase::Enter);
    assert!(clock.needs_frame(t0));
    assert_eq!(clock.next_due(t0), None);
    // All there from the fade's end: no frames until the hold's end wakes it.
    assert!(clock.needs_frame(t0 + ms(82)) && !clock.needs_frame(t0 + ms(83)));
    assert_eq!(
        clock.snapshot(&m, t0 + ms(83)),
        clock.snapshot(&m, t0 + ENTER_DURATION)
    );
    assert_eq!(
        clock.next_due(t0 + ms(83)),
        Some(t0 + ENTER_DURATION + START_HOLD)
    );
    // StartHold (250..1750 ms): 0 Hz static with exact wake-up timer.
    let t_hold = t0 + ms(250);
    assert_eq!(clock.phase(t_hold), GameHudPhase::StartHold);
    assert!(!clock.needs_frame(t_hold));
    assert_eq!(clock.next_due(t_hold), Some(t0 + ms(1750)));

    let t_col = t0 + ms(1750);
    assert_eq!(clock.phase(t_col), GameHudPhase::Collapse);
    assert!(clock.needs_frame(t_col));
    let t_live = t0 + ms(2000);
    assert_eq!(clock.phase(t_live), GameHudPhase::Live);
    assert!(!clock.needs_frame(t_live));
    assert_eq!(clock.next_due(t_live), None);

    // Pause cross-fade in Live: animates for 83 ms, then returns to 0 Hz static.
    let t_pause = t_live + ms(500);
    clock.set_paused(true, t_pause);
    assert!(clock.needs_frame(t_pause + ms(30)));
    assert!(!clock.needs_frame(t_pause + ms(83)));
    assert_eq!(clock.next_due(t_pause + ms(83)), None);
    assert_eq!(
        clock.snapshot(&m, t_pause + ms(83)).unwrap().paused_blend,
        1.0
    );

    // Finish(Saved): morphs 250 ms -> FinishHold 1500 ms (0 Hz) -> Leave 167 ms -> Gone.
    let t_fin = t_pause + ms(200);
    clock.finish(GameHudOutcome::Saved, t_fin);
    assert_eq!(clock.phase(t_fin), GameHudPhase::FinishMorph);
    assert!(clock.needs_frame(t_fin));

    let t_fin_hold = t_fin + ms(250);
    assert_eq!(clock.phase(t_fin_hold), GameHudPhase::FinishHold);
    assert!(!clock.needs_frame(t_fin_hold));
    assert_eq!(clock.next_due(t_fin_hold), Some(t_fin_hold + ms(1500)));

    let t_leave = t_fin_hold + ms(1500);
    assert_eq!(clock.phase(t_leave), GameHudPhase::Leave);
    assert!(clock.needs_frame(t_leave));

    let t_gone = t_leave + ms(167);
    assert_eq!(clock.phase(t_gone), GameHudPhase::Gone);
    assert!(clock.is_gone(t_gone));
    assert!(!clock.needs_frame(t_gone));
    assert_eq!(clock.next_due(t_gone), None);
    assert!(clock.snapshot(&m, t_gone).is_none());
}

#[test]
fn toast_only_mode_hides_during_live_and_reenters_on_finish() {
    let shortcut = caps(&["Alt", "F9"]);
    let m = measure_game_hud(monitor_1080p(), 100, &shortcut);
    let t0 = Instant::now();
    let mut clock = GameHudClock::new(false, true);
    clock.start(t0);

    // StartHold ends at 1750 ms -> StartLeave for 167 ms -> HiddenLive at 1917 ms.
    assert_eq!(clock.phase(t0 + ms(1750)), GameHudPhase::StartLeave);
    assert!(clock.needs_frame(t0 + ms(1750)));
    let f_leaving = clock.snapshot(&m, t0 + ms(1833)).unwrap();
    assert!(f_leaving.opacity > 0.4 && f_leaving.opacity < 0.6);

    let t_hidden = t0 + ms(1917);
    assert_eq!(clock.phase(t_hidden), GameHudPhase::HiddenLive);
    assert!(!clock.is_gone(t_hidden));
    assert!(!clock.needs_frame(t_hidden));
    assert_eq!(clock.next_due(t_hidden), None);
    assert!(clock.snapshot(&m, t_hidden).is_none());

    // Pausing while hidden keeps the layer hidden at 0 Hz.
    clock.set_paused(true, t_hidden + ms(100));
    assert!(!clock.needs_frame(t_hidden + ms(110)));
    assert!(clock.snapshot(&m, t_hidden + ms(110)).is_none());

    // Finishing from HiddenLive enters cleanly like Toast (drop-in + linear fade).
    let t_fin = t_hidden + ms(1000);
    clock.finish(GameHudOutcome::Copied, t_fin);
    assert_eq!(clock.phase(t_fin), GameHudPhase::FinishEnter);
    assert!(clock.needs_frame(t_fin));
    let f_re0 = clock.snapshot(&m, t_fin).unwrap();
    assert_eq!(f_re0.opacity, 0.0);
    assert!((f_re0.offset_y + m.enter_travel).abs() < 1e-4);
    assert_eq!(f_re0.pill_rect, m.outcome_rect(GameHudOutcome::Copied));
    assert_eq!(f_re0.dot_alpha, 0.0);
    assert_eq!(f_re0.status_icon_alpha, 1.0);
    assert_eq!(f_re0.outcome_content_alpha, 1.0);

    let t_hold = t_fin + ms(250);
    assert_eq!(clock.phase(t_hold), GameHudPhase::FinishHold);
    assert!(!clock.needs_frame(t_hold));
    assert_eq!(clock.next_due(t_hold), Some(t_hold + ms(1500)));

    let t_gone = t_hold + ms(1500) + ms(167);
    assert!(clock.is_gone(t_gone));
    assert!(clock.snapshot(&m, t_gone).is_none());
}

#[test]
fn early_finish_and_discarded_transitions() {
    let shortcut = caps(&["Win", "Shift", "R"]);
    let m = measure_game_hud(monitor_1080p(), 100, &shortcut);
    let t0 = Instant::now();

    // 1. Early finish(TooShort) mid-Enter -> morphs smoothly, holds 3000 ms.
    let mut c1 = GameHudClock::new(true, true);
    c1.start(t0);
    let t_early = t0 + ms(30);
    let before = c1.snapshot(&m, t_early).unwrap();
    c1.finish(GameHudOutcome::TooShort, t_early);
    assert_eq!(c1.phase(t_early), GameHudPhase::FinishMorph);
    let at_handover = c1.snapshot(&m, t_early).unwrap();
    assert!((at_handover.opacity - before.opacity).abs() < 1e-5);
    assert!((at_handover.offset_y - before.offset_y).abs() < 1e-4);
    assert_eq!(at_handover.pill_rect, before.pill_rect);
    // Settles to TooShort rect at 250 ms and holds 3000 ms (ToastKind::Note).
    let t_hold = t_early + ms(250);
    assert_eq!(c1.phase(t_hold), GameHudPhase::FinishHold);
    assert_eq!(c1.next_due(t_hold), Some(t_hold + ms(3000)));
    assert_eq!(
        c1.snapshot(&m, t_hold).unwrap().pill_rect,
        m.outcome_rect(GameHudOutcome::TooShort)
    );
    assert!(c1.is_gone(t_hold + ms(3000) + ms(167)));

    // 2. Discarded from Live -> fades straight out over 167 ms -> Gone.
    let mut c2 = GameHudClock::new(true, true);
    c2.start(t0);
    let t_disc = t0 + ms(2500);
    c2.finish(GameHudOutcome::Discarded, t_disc);
    assert_eq!(c2.phase(t_disc), GameHudPhase::Leave);
    let f_d0 = c2.snapshot(&m, t_disc).unwrap();
    assert!((f_d0.opacity - GAME_HUD_LIVE_OPACITY).abs() < 1e-5);
    assert_eq!(f_d0.pill_rect, m.badge_rect());
    assert!(c2.is_gone(t_disc + ms(167)));
    assert!(c2.snapshot(&m, t_disc + ms(167)).is_none());

    // 3. Discarded from HiddenLive -> immediately Gone.
    let mut c3 = GameHudClock::new(false, true);
    c3.start(t0);
    let t_hidden = t0 + ms(2200);
    assert_eq!(c3.phase(t_hidden), GameHudPhase::HiddenLive);
    c3.finish(GameHudOutcome::Discarded, t_hidden);
    assert!(c3.is_gone(t_hidden));
    assert!(!c3.needs_frame(t_hidden));
    assert!(c3.snapshot(&m, t_hidden).is_none());
}

#[test]
fn reduced_motion_snaps_transitions_and_preserves_holds() {
    let shortcut = caps(&["Win", "Shift", "R"]);
    let m = measure_game_hud(monitor_1080p(), 100, &shortcut);
    let t0 = Instant::now();

    // Indicator mode with animate = false.
    let mut c = GameHudClock::new(true, false);
    c.start(t0);
    assert_eq!(c.phase(t0), GameHudPhase::StartHold);
    assert!(!c.needs_frame(t0));
    assert_eq!(c.next_due(t0), Some(t0 + ms(1500)));
    let f_start = c.snapshot(&m, t0).unwrap();
    assert_eq!(f_start.opacity, 1.0);
    assert_eq!(f_start.offset_y, 0.0);
    assert_eq!(f_start.pill_rect, m.start_rect());

    // Snaps directly to Live at 1500 ms.
    assert_eq!(c.phase(t0 + ms(1500)), GameHudPhase::Live);
    assert!(!c.needs_frame(t0 + ms(1500)));
    assert_eq!(c.next_due(t0 + ms(1500)), None);
    let f_live = c.snapshot(&m, t0 + ms(1500)).unwrap();
    assert_eq!(f_live.pill_rect, m.badge_rect());
    assert!((f_live.opacity - GAME_HUD_LIVE_OPACITY).abs() < 1e-5);

    // Pause snaps immediately at 0 Hz.
    c.set_paused(true, t0 + ms(2000));
    assert!(!c.needs_frame(t0 + ms(2000)));
    assert_eq!(c.snapshot(&m, t0 + ms(2000)).unwrap().paused_blend, 1.0);

    // Finish(Stopped) holds exact 3000 ms then snaps to Gone.
    let t_fin = t0 + ms(3000);
    c.finish(GameHudOutcome::Stopped, t_fin);
    assert_eq!(c.phase(t_fin), GameHudPhase::FinishHold);
    assert!(!c.needs_frame(t_fin));
    assert_eq!(c.next_due(t_fin), Some(t_fin + ms(3000)));
    assert_eq!(
        c.snapshot(&m, t_fin).unwrap().pill_rect,
        m.outcome_rect(GameHudOutcome::Stopped)
    );
    assert!(c.is_gone(t_fin + ms(3000)));
    assert!(c.snapshot(&m, t_fin + ms(3000)).is_none());

    // Toast-only mode with animate = false snaps to HiddenLive at 1500 ms.
    let mut toast_only = GameHudClock::new(false, false);
    toast_only.start(t0);
    assert_eq!(toast_only.phase(t0 + ms(1499)), GameHudPhase::StartHold);
    assert_eq!(toast_only.phase(t0 + ms(1500)), GameHudPhase::HiddenLive);
    assert!(toast_only.snapshot(&m, t0 + ms(1500)).is_none());
}

#[test]
fn top_right_pinning_invariant_at_100_and_150_dpi() {
    let shortcut = caps(&["Win", "Shift", "R"]);
    let monitors = [
        (
            100u32,
            Rect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
        ),
        (
            150u32,
            Rect {
                left: 1920,
                top: 100,
                right: 5760,
                bottom: 2260,
            },
        ),
    ];

    for (scale, mon) in monitors {
        let m = measure_game_hud(mon, scale, &shortcut);
        let inset = dip_to_px(GAME_HUD_INSET_DIP, scale);
        let shadow = dip_to_px(SHADOW_REACH_DIP, scale);
        let enter = dip_to_px(ENTER_TRAVEL_DIP, scale);
        // Screen-space anchor is pinned exactly 16 DIP from monitor top and right edges.
        assert_eq!(
            m.window_rect.left + m.anchor_right.round() as i32,
            mon.right - inset,
            "scale={scale}"
        );
        assert_eq!(
            m.window_rect.top + m.anchor_top.round() as i32,
            mon.top + inset,
            "scale={scale}"
        );
        // Window has full shadow + enter clearance on all sides.
        assert_eq!(m.anchor_top as i32, shadow + enter, "scale={scale}");
        assert_eq!(
            m.window_rect.right - (m.window_rect.left + m.anchor_right.round() as i32),
            shadow,
            "scale={scale}"
        );
        assert_eq!(
            m.window_rect.bottom
                - (m.window_rect.top + m.anchor_top.round() as i32 + m.pill_height as i32),
            shadow,
            "scale={scale}"
        );

        // Sample every phase and confirm top-right corner stays pinned & inside window.
        let t0 = Instant::now();
        let mut clock = GameHudClock::new(true, true);
        clock.start(t0);
        for dt in [0, 80, 250, 1750, 1800, 1880, 2000] {
            let f = clock.snapshot(&m, t0 + ms(dt)).unwrap();
            assert!((f.pill_rect.right - m.anchor_right).abs() < 1e-4);
            assert!((f.pill_rect.top - m.anchor_top).abs() < 1e-4);
            assert!(f.pill_rect.left >= shadow as f32 - 1.0);
            assert!(f.pill_rect.top + f.offset_y >= shadow as f32 - 1.0);
        }

        let t_fin = t0 + ms(2200);
        clock.finish(GameHudOutcome::TooShort, t_fin);
        for dt in [0, 40, 120, 200, 250, 3250, 3330] {
            let f = clock.snapshot(&m, t_fin + ms(dt)).unwrap();
            assert!((f.pill_rect.right - m.anchor_right).abs() < 1e-4);
            assert!((f.pill_rect.top - m.anchor_top).abs() < 1e-4);
            assert!(f.pill_rect.left >= shadow as f32 - 1.0);
        }
    }
}

#[test]
fn software_renderer_smoke_paint_start_live_and_saved_frames() {
    let shortcut = caps(&["Win", "Shift", "R"]);
    let m = measure_game_hud(monitor_1080p(), 100, &shortcut);
    let renderer = Renderer::new(Backend::Software).unwrap();
    let mut target = renderer.offscreen(m.window_size()).unwrap();
    let backdrop = Backdrop::new(0.0);

    let t0 = Instant::now();
    let mut clock = GameHudClock::new(true, true);
    clock.start(t0);

    let f_start = clock.snapshot(&m, t0 + ms(300)).unwrap();
    let f_collapse = clock.snapshot(&m, t0 + ms(1820)).unwrap();
    let f_live = clock.snapshot(&m, t0 + ms(2100)).unwrap();
    clock.set_paused(true, t0 + ms(2200));
    let f_paused = clock.snapshot(&m, t0 + ms(2400)).unwrap();
    clock.finish(GameHudOutcome::Saved, t0 + ms(2500));
    let f_saved = clock.snapshot(&m, t0 + ms(2800)).unwrap();
    let mut clock_short = GameHudClock::new(true, true);
    clock_short.start(t0);
    clock_short.finish(GameHudOutcome::TooShort, t0 + ms(2100));
    let f_too_short = clock_short.snapshot(&m, t0 + ms(2400)).unwrap();
    let mut clock_stopped = GameHudClock::new(true, true);
    clock_stopped.start(t0);
    clock_stopped.finish(GameHudOutcome::Stopped, t0 + ms(2100));
    let f_stopped = clock_stopped.snapshot(&m, t0 + ms(2400)).unwrap();

    let pixel_at = |bitmap: &snip_geometry::Bitmap, x: usize, y: usize| -> [u8; 4] {
        let idx = (y * bitmap.size.w as usize + x) * 4;
        [
            bitmap.bgra[idx],
            bitmap.bgra[idx + 1],
            bitmap.bgra[idx + 2],
            bitmap.bgra[idx + 3],
        ]
    };

    for (label, frame, dark) in [
        ("start_dark", f_start, true),
        ("start_light", f_start, false),
        ("collapse_dark", f_collapse, true),
        ("collapse_light", f_collapse, false),
        ("live_dark", f_live, true),
        ("live_light", f_live, false),
        ("paused_dark", f_paused, true),
        ("paused_light", f_paused, false),
        ("saved_dark", f_saved, true),
        ("saved_light", f_saved, false),
        ("too_short_dark", f_too_short, true),
        ("too_short_light", f_too_short, false),
        ("stopped_dark", f_stopped, true),
        ("stopped_light", f_stopped, false),
    ] {
        let mut p = target.begin().unwrap();
        p.clear([0, 0, 0, 0]);
        paint_game_hud_with(&mut p, &m, &frame, &shortcut, dark, &backdrop);
        p.finish().unwrap();

        let bitmap = target.read_back().unwrap();
        let painted_pixels = bitmap
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 0)
            .count();
        assert!(
            painted_pixels > 100,
            "{label}: expected painted HUD pixels, got {painted_pixels}"
        );

        if label == "start_dark" || label == "start_light" {
            let sample_x = ((frame.pill_rect.left + frame.pill_rect.right) / 2.0).round() as usize;
            let body_y = frame.pill_rect.top.round() as usize + 4;
            let body_px = pixel_at(&bitmap, sample_x, body_y);
            if dark {
                assert!(
                    body_px[2] < 0x60 && body_px[3] >= 0xe0,
                    "start_dark body pixel should be dark translucent Fluent surface: {body_px:?}"
                );
            } else {
                assert!(
                    body_px[2] > 0xd0 && body_px[3] >= 0xe0,
                    "start_light body pixel should be light translucent Fluent surface: {body_px:?}"
                );
            }
        }
    }
}

// Keep text measurement out of the samples so installed fonts cannot change a frame.
fn clock_sample(clock: &GameHudClock, m: &GameHudMetrics, origin: Instant, now: Instant) -> String {
    let phase = clock.phase(now);
    let due = clock
        .next_due(now)
        .map(|d| d.duration_since(origin).as_nanos());
    let wake = clock.needs_frame(now);
    let gone = clock.is_gone(now);
    let frame = clock.snapshot(m, now).map(|f| {
        let r = f.pill_rect;
        (
            [
                r.left,
                r.top,
                r.right,
                r.bottom,
                f.offset_y,
                f.opacity,
                f.dot_alpha,
                f.status_icon_alpha,
                f.paused_blend,
                f.icon_center_x_offset,
                f.start_content_alpha,
                f.outcome_content_alpha,
            ],
            f.outcome,
            f.morphing,
        )
    });
    format!("{phase:?} {wake} {gone} {due:?} {frame:?}")
}

#[test]
fn interruptions_keep_the_visible_frame_and_wake_at_the_same_boundary() {
    use GameHudOutcome::*;
    let origin = Instant::now();
    let mut m = measure_game_hud(monitor_1080p().translate(-1920, -120), 150, &[]);
    m.anchor_right = 500.0;
    m.start_width = 315.0;
    m.outcome_widths = [219.0, 230.0, 341.0, 403.0, 248.0];
    // Each row gives the run length, phase, wake flag, completion, deadline (ns)
    // and all frame fields. Keep signed zeros to catch changes to the arithmetic too.
    let mut expected = include_str!("clock.txt").lines().flat_map(|line| {
        let (count, row) = line.split_once(' ').unwrap();
        std::iter::repeat_n(row, count.parse().unwrap())
    });
    let mut check = |clock: GameHudClock, start: Instant, boundaries: &[u64]| {
        for &us in boundaries {
            let at = start + Duration::from_micros(us);
            let tick = Duration::from_micros(1);
            for now in [at - tick, at, at + tick] {
                let sample = clock_sample(&clock, &m, origin, now);
                let row = expected.next().unwrap();
                assert_eq!(row, sample, "{clock:?} at {us} us");
            }
        }
    };
    for keep in [true, false] {
        let mut start = GameHudClock::new(keep, true);
        start.start(origin);
        let exit = if keep { 2_000_000 } else { 1_917_000 };
        check(
            start,
            origin,
            &[0, 83_000, 250_000, 1_750_000, 1_833_000, exit],
        );
        let mut pause = start;
        pause.set_paused(true, origin + ms(300));
        check(pause, origin, &[383_000]);
        pause.set_paused(false, origin + ms(340));
        check(pause, origin, &[340_000, 423_000]);
        for (at, after) in [(30, 1530), (600, 1750), (1875, 1895), (2100, 2120)] {
            let mut toggle = start;
            toggle.set_paused(true, origin + ms(at - 10));
            toggle.set_animate(false, origin + ms(at));
            check(toggle, origin, &[at * 1000]);
            toggle.set_animate(true, origin + ms(at + 10));
            check(toggle, origin, &[(at + 10) * 1000, after * 1000]);
        }
        for (at, outcome) in [
            (30, TooShort),
            (1875, SavedAndCopied),
            (2100, Stopped),
            (30, Discarded),
            (1875, Discarded),
            (2100, Discarded),
        ] {
            let mut end = start;
            let stop = origin + ms(at);
            end.set_paused(true, stop - ms(20));
            end.finish(outcome, stop);
            if outcome == Discarded {
                check(end, stop, &[0, 167_000]);
            } else {
                let hold_end = match outcome {
                    SavedAndCopied => 1_750_000,
                    _ => 3_250_000,
                };
                check(
                    end,
                    stop,
                    &[
                        0,
                        83_000,
                        87_500,
                        125_000,
                        225_000,
                        250_000,
                        hold_end,
                        hold_end + 167_000,
                    ],
                );
            }
            if at == 2100 || outcome == SavedAndCopied {
                for off in [30, 500, 1800] {
                    let mut toggle = end;
                    toggle.set_animate(false, stop + ms(off));
                    check(toggle, stop, &[off * 1000]);
                    toggle.set_animate(true, stop + ms(off + 10));
                    check(toggle, stop, &[(off + 10) * 1000]);
                }
            }
        }
        let mut still = GameHudClock::new(keep, false);
        still.start(origin);
        check(still, origin, &[1_500_000]);
        still.finish(Copied, origin + ms(1700));
        check(still, origin, &[3_200_000]);
    }
    assert_eq!(expected.next(), None);
}
