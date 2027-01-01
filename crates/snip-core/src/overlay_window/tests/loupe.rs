//! The magnifier while selecting: the lens, while
//! Ctrl is held or, set to *Auto*, as the pointer slows down.

use snip_render::LensZoom;
use snip_settings::MagnifierMode;

use super::super::loupe::{CTRL_HINT, CTRL_HOLD, CtrlHold, HINT_TIMES, schedule_lens};
use super::*;

/// A hidden overlay over a grey 1280 x 720 screen in `mode`, Quick markup on, the
/// magnifier while selecting set to `magnifier`, its first frames shown, Ctrl up.
fn lens_overlay(mode: Mode, magnifier: MagnifierMode) -> Overlay {
    CTRL_HELD.set(false);
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_selection_magnifier(magnifier);
    show_grey(&mut overlay, &layout, mode, true);
    settle_frames(&mut overlay);
    overlay
}

fn loupe_at(overlay: &Overlay) -> Option<Point> {
    overlay.state.borrow().lens_at()
}

fn loupe_showing(overlay: &Overlay) -> bool {
    let state = overlay.state.borrow();
    state.session.as_ref().unwrap().lens.shown()
}

/// Ctrl goes down or up, as its key message and the keyboard say.
fn ctrl(overlay: &mut Overlay, down: bool) {
    CTRL_HELD.set(down);
    overlay.state.borrow_mut().on_ctrl(down);
    turn(overlay);
}

/// The lens's timer fires `after` from now.
fn timer_after(overlay: &mut Overlay, after: Duration) {
    overlay
        .state
        .borrow_mut()
        .on_loupe_timer(Instant::now() + after);
    turn(overlay);
}

/// The lens's timer fires once the drag has rested for `rested`, counted from its last move
/// as the lens counts it, not from now: how long the test took since then does not matter.
fn timer_after_rest(overlay: &mut Overlay, rested: Duration) {
    let mut state = overlay.state.borrow_mut();
    let moved = state.session.as_ref().unwrap().loupe_pace.last().unwrap();
    state.on_loupe_timer(moved + rested);
    drop(state);
    turn(overlay);
}

/// The pointer rests: the magnifier's timer fires, long after its dwell.
fn rest(overlay: &mut Overlay) {
    timer_after(overlay, Duration::from_secs(1));
}

/// Whether the lens's timer is set.
fn timer_set(overlay: &Overlay) -> bool {
    let state = overlay.state.borrow();
    state.session.as_ref().unwrap().lens_timer.is_some()
}

fn hover(overlay: &mut Overlay, p: Point) {
    overlay.state.borrow_mut().on_move(p, false);
    settle_frames(overlay);
}

#[test]
fn it_shows_only_while_a_drag_counts() {
    let mut overlay = lens_overlay(Mode::Rectangle, MagnifierMode::Auto);
    // Hovering over the picture with the crosshair: never.
    hover(&mut overlay, at(600, 400));
    assert_eq!(loupe_at(&overlay), None);
    assert!(!loupe_showing(&overlay));
    // A click, and a drag short of the minimum size: never, not even for a frame.
    overlay.state.borrow_mut().on_down(at(300, 300));
    assert_eq!(loupe_at(&overlay), None);
    overlay.state.borrow_mut().on_move(at(301, 302), true);
    turn(&mut overlay);
    assert_eq!(loupe_at(&overlay), None);
    assert!(!loupe_showing(&overlay));
    overlay.state.borrow_mut().on_up(at(301, 302));
    settle_frames(&mut overlay);
    assert!(!loupe_showing(&overlay));
    // A drag past the minimum size: from there on, at the corner that moves.
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_move(at(700, 500), true);
    // A held press keeps asking for frames: one turn paints its next. The pointer moved
    // fast: hidden, its timer set for when it rests.
    turn(&mut overlay);
    assert_eq!(loupe_at(&overlay), None);
    assert!(timer_set(&overlay));
    rest(&mut overlay);
    assert_eq!(loupe_at(&overlay), Some(at(700, 500)));
    assert!(loupe_showing(&overlay));
    // Released: the selection is made (Quick markup on); hidden.
    overlay.state.borrow_mut().on_up(at(700, 500));
    settle_frames(&mut overlay);
    assert_eq!(loupe_at(&overlay), None);
    assert!(!loupe_showing(&overlay));
}

#[test]
fn never_in_window_mode_nor_with_the_setting_off() {
    let drag = |overlay: &mut Overlay| {
        overlay.state.borrow_mut().on_down(at(300, 300));
        for p in [at(400, 320), at(550, 420), at(700, 500)] {
            overlay.state.borrow_mut().on_move(p, true);
        }
        turn(overlay);
        // No timer where it never shows; the rest that would show it shows nothing.
        let timer = timer_set(overlay);
        rest(overlay);
        timer
    };
    let mut window = lens_overlay(Mode::Window, MagnifierMode::Auto);
    assert!(!drag(&mut window));
    assert_eq!(loupe_at(&window), None);
    assert!(!loupe_showing(&window));
    let mut off = lens_overlay(Mode::Rectangle, MagnifierMode::Off);
    assert!(!drag(&mut off));
    assert_eq!(loupe_at(&off), None);
    assert!(!loupe_showing(&off));
    // Freeform has it, as Rectangle.
    let mut freeform = lens_overlay(Mode::Freeform, MagnifierMode::Auto);
    assert!(drag(&mut freeform));
    assert_eq!(loupe_at(&freeform), Some(at(700, 500)));
    assert!(loupe_showing(&freeform));
}

#[test]
fn it_reads_the_pointer_s_pixel_of_the_whole_desktop() {
    // A monitor left of the main one: the desktop's top-left is -1920, 0.
    let layout = Layout::new(vec![
        Monitor {
            id: MonitorId(1),
            bounds: rect(-1920, 0, 0, 1080),
            scale_percent: 100,
            hdr: false,
        },
        Monitor {
            id: MonitorId(2),
            bounds: rect(0, 0, 1920, 1080),
            scale_percent: 150,
            hdr: false,
        },
    ])
    .unwrap();
    assert_eq!(
        super::super::loupe::readout(at(-1920, 0), &layout),
        at(0, 0)
    );
    assert_eq!(
        super::super::loupe::readout(at(10, 20), &layout),
        at(1930, 20)
    );
}

/// Speed: with no magnifier on hover, a hover move over the picture paints nothing.
#[test]
fn a_hover_move_paints_nothing() {
    let mut overlay = lens_overlay(Mode::Rectangle, MagnifierMode::Auto);
    hover(&mut overlay, at(600, 400));
    overlay.state.borrow_mut().marks_px = 0;
    hover(&mut overlay, at(610, 405));
    assert_eq!(overlay.state.borrow().marks_px, 0);
}

// The pace: the magnifier shows once the pointer slows down near its target.

use super::super::loupe::{DWELL, Pace, REST_DWELL};

/// `pace` after the pointer's samples `(x, time in ms)` along a row, at 100 %.
fn paced(pace: &mut Pace, t0: Instant, samples: &[(i32, u64)]) {
    for &(x, ms) in samples {
        pace.sample(at(x, 300), 100, t0 + Duration::from_millis(ms));
    }
}

#[test]
fn the_pace_shows_it_only_once_the_pointer_has_been_slow_for_the_dwell() {
    let t0 = Instant::now();
    let mut pace = Pace::default();
    // Fast, 8 px every 8 ms (1000 DIP/s, a 125 Hz mouse): hidden.
    paced(
        &mut pace,
        t0,
        &[(0, 0), (8, 8), (16, 16), (24, 24), (32, 32)],
    );
    assert!(!pace.shown());
    // Slow, 1 px every 8 ms (125 DIP/s): still hidden short of the dwell...
    let slow: Vec<(i32, u64)> = (1..=25).map(|i| (32 + i, 32 + 8 * i as u64)).collect();
    paced(&mut pace, t0, &slow[..12]);
    assert!(!pace.shown());
    assert_eq!(pace.due(), Some(t0 + Duration::from_millis(64) + DWELL));
    // ...shown once it has stayed slow for it.
    paced(&mut pace, t0, &slow[12..]);
    assert!(pace.shown());
    // Sped up past the hide speed: hidden again.
    paced(
        &mut pace,
        t0,
        &[(65, 240), (81, 248), (97, 256), (113, 264)],
    );
    assert!(!pace.shown());
}

#[test]
fn the_pace_starts_each_drag_without_samples_or_dwell_from_the_last() {
    let now = Instant::now();
    let mut pace = Pace::default();
    paced(&mut pace, now, &[(0, 0), (8, 8), (16, 16), (24, 24)]);
    assert!(pace.tick(now + Duration::from_secs(1)));
    assert!(pace.shown());
    pace.forget();
    assert_eq!(pace, Pace::default());
    let mut fresh = Pace::default();
    for ms in 0..100 {
        let p = at(ms - 50, 100);
        let t = now + Duration::from_millis(2000 + ms as u64);
        let scale = if ms < 50 { 100 } else { 150 };
        pace.sample(p, scale, t);
        fresh.sample(p, scale, t);
        assert_eq!(pace, fresh);
    }
}

#[test]
fn the_pace_counts_dips_not_pixels() {
    let t0 = Instant::now();
    // 3 px every 8 ms: 375 px/s. At 100 % that is between the two speeds (no show); at
    // 200 % it is 187 DIP/s, slow (shown after the dwell).
    let samples: Vec<(i32, u64)> = (0..=20).map(|i| (3 * i, 8 * i as u64)).collect();
    let mut at_100 = Pace::default();
    paced(&mut at_100, t0, &samples);
    assert!(!at_100.shown());
    let mut at_200 = Pace::default();
    for &(x, ms) in &samples {
        at_200.sample(at(x, 300), 200, t0 + Duration::from_millis(ms));
    }
    assert!(at_200.shown());
}

#[test]
fn a_nudge_shows_it_at_once() {
    let t0 = Instant::now();
    let mut pace = Pace::default();
    paced(&mut pace, t0, &[(0, 0), (8, 8), (16, 16), (24, 24)]);
    pace.nudge();
    assert!(pace.shown());
    // The nudge's own move, right after the fast ones, does not take it away.
    paced(&mut pace, t0, &[(25, 26)]);
    assert!(pace.shown());
}

#[test]
fn a_fast_flick_ending_in_a_quick_stop_and_release_never_shows() {
    let t0 = Instant::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);
    // 125 Hz (8 ms), 1500 DIP/s at 150 % scale (18 px per 8 ms) for ~300 ms, then stop and
    // release within 80 ms: never shows.
    let mut pace = Pace::default();
    for i in 0..=38_u64 {
        pace.sample(at(18 * i as i32, 300), 150, ms(8 * i));
        assert!(!pace.shown(), "showed during fast flick at {} ms", 8 * i);
    }
    let stopped_at = 8 * 38;
    for dt in [16, 40, 60, 80] {
        assert!(!pace.tick(ms(stopped_at + dt)));
        assert!(!pace.shown(), "showed {dt} ms after stop");
    }
    // Even with a brief 2-report deceleration tail before stopping and releasing 80 ms
    // later, it still does not flash.
    let mut with_tail = Pace::default();
    for i in 0..=37_u64 {
        with_tail.sample(at(18 * i as i32, 300), 150, ms(8 * i));
        assert!(!with_tail.shown());
    }
    let last_x = 18 * 37;
    let last_t = 8 * 37;
    with_tail.sample(at(last_x + 6, 300), 150, ms(last_t + 8)); // 500 DIP/s
    with_tail.sample(at(last_x + 8, 300), 150, ms(last_t + 16)); // 167 DIP/s
    assert!(!with_tail.shown());
    assert!(!with_tail.tick(ms(last_t + 16 + 80)));
    assert!(!with_tail.shown());
}

#[test]
fn small_jitter_near_a_settled_point_never_toggles() {
    let t0 = Instant::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);
    // Settle at (500, 300) at 150 % scale (2 DIP = 3 px).
    let mut pace = Pace::default();
    pace.sample(at(500, 300), 150, ms(0));
    assert!(pace.tick(ms(REST_DWELL.as_millis() as u64)));
    assert!(pace.shown());
    // ±2 DIP oscillation every 8 ms (4 DIP / 8 ms = 500 DIP/s) for 400 ms: never toggles.
    let mut t = 200_u64;
    for i in 0..50 {
        t += 8;
        let dx = if i % 2 == 0 { 3 } else { -3 };
        pace.sample(at(500 + dx, 300), 150, ms(t));
        assert!(pace.shown(), "toggled off during ±2 DIP 500 DIP/s jitter");
    }
    // Varying 300–600 DIP/s micro-corrections within ±2 DIP (dt = 7..12 ms): never toggles.
    let offsets = [
        (3, 0, 7),
        (-3, 2, 8),
        (2, -3, 10),
        (-2, 1, 7),
        (3, 2, 12),
        (-3, -2, 8),
    ];
    for &(dx, dy, dt) in &offsets {
        t += dt;
        pace.sample(at(500 + dx, 300 + dy), 150, ms(t));
        assert!(pace.shown(), "toggled off during 300–600 DIP/s corrections");
    }
    // A pause followed by two messages arriving 2 ms apart (coalesced/delayed burst of
    // 2 DIP): never hides it.
    t += 120;
    pace.sample(at(503, 300), 150, ms(t));
    t += 2;
    pace.sample(at(506, 300), 150, ms(t));
    assert!(pace.shown(), "hid on a 2 ms delayed message burst");
}

#[test]
fn a_fast_turn_does_not_show_it_and_disarm_clears_pre_drag_dwell() {
    let t0 = Instant::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);
    // Reversing direction at 1000 DIP/s (8 DIP / 8 ms) never looks slow.
    let mut pace = Pace::default();
    let mut x = 0_i32;
    for i in 0..=20_u64 {
        x += if i <= 10 { 8 } else { -8 };
        pace.sample(at(x, 300), 100, ms(8 * i));
        assert!(!pace.shown(), "showed during fast U-turn at {} ms", 8 * i);
    }
    // Pre-drag trembling while disarmed does not pre-flip `shown`, while still keeping the
    // last sample time (for the Ctrl hint).
    let mut pre = Pace::default();
    pre.sample(at(300, 300), 100, ms(0));
    pre.disarm();
    for i in 1..=20_u64 {
        pre.sample(at(300 + (i % 2) as i32, 300), 100, ms(8 * i));
        pre.disarm();
        assert!(!pre.shown());
    }
    assert_eq!(pre.last(), Some(ms(160)));
    // Once armed and moving at medium speed (500 DIP/s), it stays hidden.
    for i in 1..=10_u64 {
        pre.sample(at(300 + 4 * i as i32, 300), 100, ms(160 + 8 * i));
        assert!(!pre.shown());
    }
}

// While Ctrl is held (the default).

#[test]
fn ctrl_shows_the_lens_at_the_pointer_and_a_lost_release_is_corrected() {
    let mut overlay = lens_overlay(Mode::Rectangle, MagnifierMode::Ctrl);
    hover(&mut overlay, at(600, 400));
    assert_eq!(loupe_at(&overlay), None);
    // Ctrl, then C (Ctrl+C, nothing selected): no lens, not even once 90 ms have passed.
    ctrl(&mut overlay, true);
    overlay.state.borrow_mut().on_key(u16::from(b'C'), CTRL);
    timer_after(&mut overlay, Duration::from_secs(1));
    assert_eq!(loupe_at(&overlay), None);
    ctrl(&mut overlay, false);
    // Held 90 ms: at the pointer's pixel.
    ctrl(&mut overlay, true);
    assert_eq!(loupe_at(&overlay), None);
    assert!(timer_set(&overlay));
    overlay.state.borrow_mut().marks_px = 0;
    timer_after(&mut overlay, CTRL_HOLD);
    settle_frames(&mut overlay);
    assert_eq!(loupe_at(&overlay), Some(at(600, 400)));
    assert!(loupe_showing(&overlay));
    // Painted, though nothing else changed.
    assert!(overlay.state.borrow().marks_px > 0);
    // Released: gone.
    ctrl(&mut overlay, false);
    assert_eq!(loupe_at(&overlay), None);
    assert!(!loupe_showing(&overlay));
    // A move with Ctrl held: at once, where the pointer is.
    ctrl(&mut overlay, true);
    hover(&mut overlay, at(610, 405));
    assert_eq!(loupe_at(&overlay), Some(at(610, 405)));
    // Ctrl let go while the overlay saw no key message: the next move reads it, and the
    // lens goes.
    CTRL_HELD.set(false);
    hover(&mut overlay, at(611, 405));
    assert_eq!(loupe_at(&overlay), None);
    assert!(!loupe_showing(&overlay));
}

#[test]
fn the_lens_follows_the_moving_corner_never_the_whole_selection_nor_the_bar() {
    let mut overlay = lens_overlay(Mode::Rectangle, MagnifierMode::Ctrl);
    hover(&mut overlay, at(300, 300));
    ctrl(&mut overlay, true);
    timer_after(&mut overlay, CTRL_HOLD);
    // Over the capture bar: none.
    let bar = overlay.state.borrow().session.as_ref().unwrap().bar.rect;
    let on_bar = at((bar.left + bar.right) / 2, (bar.top + bar.bottom) / 2);
    hover(&mut overlay, on_bar);
    assert_eq!(loupe_at(&overlay), None);
    // Drawing a selection: at its moving corner.
    hover(&mut overlay, at(300, 300));
    assert_eq!(loupe_at(&overlay), Some(at(300, 300)));
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_move(at(700, 500), true);
    assert_eq!(loupe_at(&overlay), Some(at(700, 500)));
    overlay.state.borrow_mut().on_up(at(700, 500));
    settle_frames(&mut overlay);
    // The right edge grabbed 2 px outside it: that edge's pixel on the pointer's row.
    overlay.state.borrow_mut().on_down(at(702, 400));
    overlay.state.borrow_mut().on_move(at(802, 410), true);
    assert_eq!(loupe_at(&overlay), Some(at(800, 410)));
    overlay.state.borrow_mut().on_up(at(802, 410));
    settle_frames(&mut overlay);
    // Moving the whole selection: none.
    overlay.state.borrow_mut().on_down(at(500, 400));
    overlay.state.borrow_mut().on_move(at(450, 350), true);
    assert_eq!(loupe_at(&overlay), None);
    overlay.state.borrow_mut().on_up(at(450, 350));
    settle_frames(&mut overlay);
    // Window mode: none, Ctrl or not.
    let mut window = lens_overlay(Mode::Window, MagnifierMode::Ctrl);
    hover(&mut window, at(300, 300));
    ctrl(&mut window, true);
    hover(&mut window, at(310, 300));
    timer_after(&mut window, CTRL_HOLD);
    assert_eq!(loupe_at(&window), None);
    CTRL_HELD.set(false);
}

#[test]
fn ctrl_wheel_steps_the_zoom_while_the_lens_shows_and_it_is_kept() {
    let mut overlay = lens_overlay(Mode::Rectangle, MagnifierMode::Ctrl);
    hover(&mut overlay, at(600, 400));
    // No lens: the wheel is not the overlay's.
    assert!(!overlay.state.borrow_mut().lens_wheel(120));
    ctrl(&mut overlay, true);
    hover(&mut overlay, at(601, 400));
    let zoom = |o: &Overlay| o.state.borrow().session.as_ref().unwrap().lens.zoom();
    assert_eq!(zoom(&overlay), LensZoom::X6);
    assert!(overlay.state.borrow_mut().lens_wheel(120));
    assert_eq!(zoom(&overlay), LensZoom::X10);
    // A smooth wheel's parts of a notch add up.
    assert!(overlay.state.borrow_mut().lens_wheel(-60));
    assert_eq!(zoom(&overlay), LensZoom::X10);
    assert!(overlay.state.borrow_mut().lens_wheel(-60 - 120));
    assert_eq!(zoom(&overlay), LensZoom::X4);
    // Kept for the next capture.
    assert_eq!(overlay.state.borrow().lens_zoom, LensZoom::X4);
    CTRL_HELD.set(false);
}

#[test]
fn the_ctrl_hint_shows_on_a_resting_drag_up_to_three_times_and_ctrl_ends_it() {
    let hint = |o: &Overlay| {
        let state = o.state.borrow();
        let s = state.session.as_ref().unwrap();
        s.hint.as_ref().map(|(t, _)| t.text.to_string())
    };
    let drag = |o: &mut Overlay, to: Point| {
        o.state.borrow_mut().on_down(at(300, 300));
        o.state.borrow_mut().on_move(to, true);
        turn(o);
    };
    // Each capture's first rest shows it, and counts it, up to three.
    for shown in 0..HINT_TIMES {
        let mut overlay = lens_overlay(Mode::Rectangle, MagnifierMode::Ctrl);
        overlay.set_magnifier_hint_shown(shown);
        drag(&mut overlay, at(700, 500));
        // Not before the drag has rested 350 ms.
        timer_after_rest(&mut overlay, Duration::from_millis(300));
        assert_eq!(hint(&overlay), None);
        timer_after_rest(&mut overlay, Duration::from_millis(400));
        assert_eq!(hint(&overlay).as_deref(), Some(CTRL_HINT));
        assert_eq!(overlay.take_magnifier_hint_change(), Some(shown + 1));
        // Once per capture: the next rest of this one shows none.
        overlay.state.borrow_mut().on_up(at(700, 500));
        settle_frames(&mut overlay);
        overlay.state.borrow_mut().hide_hint();
        drag(&mut overlay, at(650, 450));
        timer_after_rest(&mut overlay, Duration::from_secs(1));
        assert_eq!(hint(&overlay), None);
        assert_eq!(overlay.take_magnifier_hint_change(), None);
    }
    // Shown three times: never again.
    let mut done = lens_overlay(Mode::Rectangle, MagnifierMode::Ctrl);
    done.set_magnifier_hint_shown(HINT_TIMES);
    drag(&mut done, at(700, 500));
    timer_after_rest(&mut done, Duration::from_secs(1));
    assert_eq!(hint(&done), None);
    assert_eq!(done.take_magnifier_hint_change(), None);
    // Ctrl showing the lens ends it for good: the count becomes 3 at once.
    let mut fresh = lens_overlay(Mode::Rectangle, MagnifierMode::Ctrl);
    fresh.set_magnifier_hint_shown(0);
    drag(&mut fresh, at(700, 500));
    ctrl(&mut fresh, true);
    fresh.state.borrow_mut().on_move(at(701, 500), true);
    assert_eq!(loupe_at(&fresh), Some(at(701, 500)));
    assert_eq!(fresh.take_magnifier_hint_change(), Some(HINT_TIMES));
    CTRL_HELD.set(false);
}

/// A selection drawn from 300,300 to 700,500 and released: it stands (Quick markup on).
fn standing(overlay: &mut Overlay) {
    pointer_drag(overlay, at(300, 300), at(700, 500));
    settle_frames(overlay);
}

/// Where Ctrl would show the lens, as the slow pointer reads it.
fn ctrl_target(overlay: &Overlay) -> Option<Point> {
    overlay.state.borrow().ctrl_target()
}
