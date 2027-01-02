//! The overlay's messages give way, the Windows way: a flyout, a menu or a drop-down that
//! opens takes the toast's place at once. Window mode's "There are no windows to select"
//! is the toast's look in the toast's place, and stays while there are no windows; a
//! window that hides itself from screenshots is told there first.

use snip_render::{BarToast, NO_WINDOWS_TEXT, ToastKind, ToastMessage, ToastSide};

use super::super::extractor::notice_view;
use super::*;

/// A hidden overlay in Window mode with no window to pick, with Windows' "Animation
/// effects" as `animations`.
fn no_windows(animations: bool) -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), animations);
    show_grey(&mut overlay, &layout, Mode::Window, false);
    settle_frames(&mut overlay);
    overlay
}

/// The notice as it shows now (its text kept for the test's run).
fn notice(overlay: &Overlay) -> Option<BarToast<'static>> {
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    notice_view(
        s.notice.as_ref(),
        s.bar.rect,
        s.animations,
        &state.layout,
        Instant::now(),
    )
    .map(|n| BarToast {
        message: ToastMessage {
            kind: n.message.kind,
            text: String::leak(n.message.text.to_owned()),
        },
        anchor: n.anchor,
        rest: n.rest,
        offset: n.offset,
        opacity: n.opacity,
        scale: n.scale,
    })
}

#[test]
fn no_windows_note_returns_after_the_menu_and_clears_in_rectangle_mode() {
    let mut overlay = no_windows(false);
    let n = notice(&overlay).expect("the notice shows");
    assert_eq!(n.message.kind, ToastKind::Note);
    assert_eq!(n.message.text, NO_WINDOWS_TEXT);
    overlay
        .state
        .borrow_mut()
        .session
        .as_mut()
        .unwrap()
        .notice
        .as_mut()
        .unwrap()
        .since -= Duration::from_secs(60);
    settle_frames(&mut overlay);
    assert_eq!(notice(&overlay).map(|n| n.rest), Some(n.rest));
    // The mode menu opening takes its place; closing it brings it back.
    let menu = bar_point(&overlay, ControlId::ModeMenu);
    click_at(&mut overlay, menu);
    settle_frames(&mut overlay);
    assert_eq!(notice(&overlay), None);
    click_at(&mut overlay, menu);
    settle_frames(&mut overlay);
    assert_eq!(notice(&overlay).map(|n| n.rest), Some(n.rest));
    // Another mode: it goes.
    click_at(&mut overlay, menu);
    let rectangle = bar_point(&overlay, ControlId::ModeRectangle);
    click_at(&mut overlay, rectangle);
    settle_frames(&mut overlay);
    assert_eq!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .selection
            .mode(),
        Mode::Rectangle
    );
    assert_eq!(notice(&overlay), None);
}

#[test]
fn the_notice_comes_in_and_leaves_as_the_toast_does() {
    let mut overlay = no_windows(true);
    end_fades(&mut overlay);
    let n = notice(&overlay).expect("the notice shows");
    assert_eq!((n.offset, n.opacity), (0, 255), "in after its entrance");
    let menu = bar_point(&overlay, ControlId::ModeMenu);
    click_at(&mut overlay, menu);
    turn(&mut overlay);
    // Leaving: it fades out in place over 167 ms, with frames.
    let leaving = notice(&overlay).expect("still fading out");
    assert_eq!(leaving.now(), n.now());
    assert!(overlay.frame_waits().is_some());
    let gone = run_until(&mut overlay, Duration::from_secs(1), |o| {
        o.state.borrow().session.as_ref().unwrap().notice.is_none()
    });
    assert!(gone, "forgotten once faded out");
}

/// A hidden overlay in `mode` (no windows to pick), shown, without "Animation effects".
fn shown_in(mode: Mode) -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    show_grey(&mut overlay, &layout, mode, false);
    settle_frames(&mut overlay);
    overlay
}

#[test]
fn unfocused_input_logs_no_location_or_handle() {
    let events = crate::logging::events(|| {
        log_unfocused_button(HWND(7654321usize as *mut _), WM_LBUTTONDOWN);
    });
    assert!(events.contains("button=") && events.contains("captured="));
    assert!(!events.contains("7654321") && !events.contains(" x=") && !events.contains(" y="));
}

/// What the scan at the open finds: a game that hides itself from screenshots.
fn a_game_hides_itself(overlay: &mut Overlay) {
    overlay
        .state
        .borrow_mut()
        .hidden_found(Some(snip_win::HiddenWindow {
            name: "Battlefield\u{2122} 6".to_owned(),
            titled: true,
            pid: 7,
            hides: snip_win::Hides::Excluded,
        }));
    settle_frames(overlay);
}

/// A window over the screen that hides itself from screenshots, as the scan at the open
/// found it, is named in the notice under the capture bar, a problem, ahead of "There are
/// no windows to select". A drag that starts on it captures as anywhere else.
#[test]
fn a_window_hiding_itself_is_named_under_the_capture_bar_and_takes_no_clicks() {
    let mut overlay = shown_in(Mode::Window);
    assert_eq!(notice(&overlay).unwrap().message.text, NO_WINDOWS_TEXT);
    let lines = crate::logging::events(|| a_game_hides_itself(&mut overlay));
    assert!(lines.contains("hides itself") && !lines.contains("Battlefield"));
    let n = notice(&overlay).expect("the notice shows");
    let bar = overlay.state.borrow().session.as_ref().unwrap().bar.rect;
    assert_eq!(n.message.kind, ToastKind::Problem);
    assert_eq!(
        n.message.text,
        "\u{201C}Battlefield\u{2122} 6\u{201D} hides itself from screenshots, so what\u{2019}s \
         behind it shows instead"
    );
    assert_eq!((n.anchor.bar, n.anchor.side), (bar, ToastSide::Below));
    assert_eq!((n.offset, n.opacity), (0, 255));

    let mut overlay = shown_in(Mode::Rectangle);
    assert_eq!(notice(&overlay), None);
    a_game_hides_itself(&mut overlay);
    let on = notice(&overlay).expect("the notice shows").rest.centre();
    let to = at(on.x + 300, on.y + 200);
    overlay.state.borrow_mut().on_move(on, false);
    overlay.state.borrow_mut().on_down(on);
    overlay.state.borrow_mut().on_move(to, true);
    overlay.state.borrow_mut().on_up(to);
    let captured = copied(&mut overlay).map(|r| r.bounds());
    // The pixel under the pointer at the release is in.
    assert_eq!(captured, Some(rect(on.x, on.y, to.x + 1, to.y + 1)));
}

fn log_tail<'a>(line: &'a str, marker: &str) -> &'a str {
    line.split_once(marker)
        .map(|(_, r)| r.trim())
        .expect("marker not found in captured log")
}

#[test]
fn log_fade_keeps_first_present_first_gap_and_longest_gap() {
    use crate::frame_pacing::FrameTimes;
    use crate::turn_watch::Activity;
    use windows::Win32::UI::WindowsAndMessaging::WM_SETCURSOR;

    let t0 = Instant::now();
    let at = |ms| t0 + Duration::from_millis(ms);
    let times = |sig_ms: u64, paint_us: u64, pres_us: u64, com_us: u64| FrameTimes {
        signal: Some(at(sig_ms)),
        messages: 3,
        handling: Duration::from_micros(500),
        paint: Duration::from_micros(paint_us),
        present: Duration::from_micros(pres_us),
        commit: Duration::from_micros(com_us),
    };
    let freq = crate::vblank_guard::qpc_freq();
    let swap = |p, r, secs: i64| crate::fixtures::sample(p, r, secs * freq);

    let mut fade = FadeFrames::shown_at(t0);
    fade.started(
        at(10),
        times(8, 1200, 800, 300),
        Duration::from_millis(3),
        10 * freq,
        13 * freq,
        Some(42),
    );
    fade.observe_first_sync(swap(42, 100, 20));
    let mut act1 = Activity::ZERO;
    act1.waited = Duration::from_millis(12);
    act1.message(WM_SETCURSOR, Duration::from_millis(4));
    act1.drain = Duration::from_millis(1);
    fade.record(at(35), act1, swap(43, 101, 25), true);
    let mut act2 = Activity::ZERO;
    act2.waited = Duration::from_millis(50);
    fade.record(at(95), act2, swap(44, 104, 38), false);

    let raw = crate::logging::events(|| {
        super::super::logging::log_fade("entrance", Duration::from_millis(250), &fade, true);
    });
    let line = raw
        .lines()
        .find(|l| l.contains("overlay animation"))
        .expect("overlay animation line");
    assert_eq!(
        log_tail(line, "overlay animation"),
        "phase=\"entrance\" compositor_ms=250.0 frames=2 ms=60.0 longest_gap_ms=60.0 \
         complete=true dxgi_refreshes=3 dxgi_missed=2 dxgi_worst_gap=3 \
         first_present_at_ms=10.0 first_present_busy_ms=3.0 first_present_paint_ms=1.2 \
         first_present_call_ms=0.8 first_present_commit_ms=0.3 first_present_sync_ms=10000.0 \
         first_present_commit_to_sync_ms=7000.0 first_repaint_highlight=true first_gap_ms=25.0 \
         first_gap_at_ms=35.0 first_gap_prev_busy_ms=3.0 first_gap_waited_ms=12.0 \
         first_gap_procs_ms=4.0 first_gap_drain_ms=1.0 first_gap_other_ms=5.0 \
         first_gap_msgs=WM_SETCURSOR*1:4.00"
    );
}

#[test]
fn log_drag_keeps_reader_and_compositor_fields_in_order() {
    use crate::compositor_stats::{CompositorSample, DetailedCounts};
    use crate::frame_pacing::FrameTimes;

    let t0 = Instant::now();
    let at = |ms| t0 + Duration::from_millis(ms);
    let times = |sig_ms: u64, paint_us: u64, pres_us: u64, com_us: u64| FrameTimes {
        signal: Some(at(sig_ms)),
        messages: 2,
        handling: Duration::from_micros(400),
        paint: Duration::from_micros(paint_us),
        present: Duration::from_micros(pres_us),
        commit: Duration::from_micros(com_us),
    };
    let freq = crate::vblank_guard::qpc_freq();
    let swap = |p, r, secs: i64| crate::fixtures::sample(p, r, secs * freq);

    let mut drag = DragFrames::default();
    drag.compositor_start = Some(CompositorSample {
        qpc: snip_ipc::update::counter(),
        counts: Some(DetailedCounts {
            frame: 100,
            presents: 50,
            refreshes: 200,
            ..DetailedCounts::default()
        }),
    });
    drag.record_timed(
        at(0),
        Duration::from_millis(1),
        1000,
        times(0, 600, 300, 100),
    );
    drag.record_swap(0, swap(10, 100, 100));
    drag.pointer_still(at(15));
    drag.record_timed(
        at(20),
        Duration::from_millis(2),
        2000,
        times(18, 900, 400, 200),
    );
    drag.record_swap(0, swap(11, 103, 106));
    drag.waited_for_vblank();
    drag.paced_by_input();

    let raw = crate::logging::events(|| super::super::logging::log_drag(Some(drag)));
    let line = raw
        .lines()
        .find(|l| l.contains("overlay drag"))
        .expect("overlay drag line");
    let (prefix, comp_tail) = log_tail(line, "overlay drag")
        .split_once(" comp_ms=")
        .expect("detailed drag emits comp_ms");
    assert_eq!(
        prefix,
        "frames=2 ms=20.0 longest_gap_ms=20.0 paint_ms_p50=1.0 paint_ms_p95=2.0 \
         dirty_px_p95=2000 dxgi_refreshes=3 dxgi_new_frames=1 dxgi_missed=2 dxgi_worst_gap=3 \
         dxgi_pauses=0 dxgi_unavailable=0 dxgi_resets=0 dxgi_refresh_ms_first=2000.0 \
         dxgi_refresh_ms_mean=2000.0 dxgi_active_refresh_ms_mean=2000.0 \
         worst_gap_signal_ms=18.0 worst_gap_wait_ms=2.0 worst_gap_prev_wait_ms=0.0 \
         worst_gap_handling_ms=0.4 worst_gap_messages=2 worst_gap_paint_ms=0.9 \
         worst_gap_present_ms=0.4 worst_gap_commit_ms=0.2 worst_gap_prev_present_ms=0.4 \
         worst_gap_still_looks=1 worst_gap_since_still_ms=5.0 vblank_waits=1 vrr_frames=1"
    );
    let comp_keys: Vec<&str> = std::iter::once("comp_ms")
        .chain(
            comp_tail
                .split_whitespace()
                .skip(1)
                .filter_map(|t| t.split_once('=').map(|(k, _)| k)),
        )
        .collect();
    if comp_keys.len() > 1 {
        assert_eq!(
            comp_keys,
            [
                "comp_ms",
                "comp_frames",
                "display_presents",
                "display_refreshes"
            ]
        );
    } else {
        assert_eq!(comp_keys, ["comp_ms"]);
    }
}

#[test]
fn show_step_by_step_keeps_required_fields_in_order() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    let show_raw = crate::logging::events(|| {
        overlay
            .show(frozen, Vec::new(), Mode::Rectangle, false)
            .unwrap();
    });
    let step_line = show_raw
        .lines()
        .find(|l| l.contains("overlay: shown, step by step"))
        .expect("step by step log");
    let keys: Vec<&str> = log_tail(step_line, "overlay: shown, step by step")
        .split_whitespace()
        .filter_map(|t| t.split_once('=').map(|(k, _)| k))
        .collect();
    assert_eq!(
        keys,
        [
            "setup_ms",
            "show_windows_ms",
            "take_foreground_ms",
            "paint_ms",
            "present_ms",
            "unveil_wait_ms",
            "unveil_pending",
            "bars_ms",
            "set_cursor_ms",
            "total_ms",
            "first_frame_ms",
            "first_frame_early",
            "activated_in_show",
            "foreground_on_helper",
            "activation",
        ]
    );
}

#[test]
fn log_highlight_keeps_required_fields_in_order() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    let t0 = Instant::now();
    let at = |ms| t0 + Duration::from_millis(ms);
    {
        let mut st = overlay.state.borrow_mut();
        st.shown_pointer_ms = Some(1.5);
        let s = st.session.as_mut().unwrap();
        s.zone_log.attempt = 7;
        s.zone_log.trigger = Some(t0);
        s.zone_log.moved = Some(at(5));
        s.zone_log.eligible = Some(at(10));
        s.zone_log.hit = Some(at(12));
        s.zone_log.lit = Some(at(15));
        s.zone_log.submitted = Some(at(20));
        s.zone_log.outcome = Some("copy");
        s.zone_log.flight_steps = 3;
        s.zone_log.flight_gap = Some(Duration::from_millis(8));
        s.highlight.record(at(20), Duration::from_millis(1), 500);
        s.highlight_whole = 1;
        s.highlight_timing.record(true, true);
        s.highlight_timing.record(false, false);
        s.hover_latched = 4;
    }
    let hl_raw = crate::logging::events(|| {
        let st = overlay.state.borrow();
        let s = st.session.as_ref().unwrap();
        super::super::logging::log_highlight(s, &st);
    });
    let hl_line = hl_raw
        .lines()
        .find(|l| l.contains("overlay highlight"))
        .expect("overlay highlight line");
    let expected_run = format!("run={}", crate::app::run_token());
    assert_eq!(
        log_tail(hl_line, "overlay highlight"),
        format!(
            "{expected_run} attempt=7 mode=Rectangle zones=Parts light=Settled \
             progress=source=off list=off wake_failed=false move_ms=5 eligible_ms=10 \
             hit_ms=12 light_ms=15 submitted_ms=20 reason=\"submitted\" outcome=\"copy\" \
             frames=1 flight_steps=3 flight_worst_gap_ms=8.0 shown_pointer_ms=1.5 whole=1 \
             paint_ms_p50=1.0 paint_ms_p95=1.0 dirty_px_p95=500 at_once=1 deferred=1 \
             by_clock=1 by_message=1 hover_latched=4"
        )
    );
}
