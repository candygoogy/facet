//! The watch on the foreground window and the activation.

use super::*;

const OTHER: isize = 0x200;

/// The watch's step by the activation, whether the overlay had the focus, and what is in
/// front; the second item: whether the full-screen check was asked (only for a focused
/// overlay that lost the focus to another program).
#[test]
fn the_watch_step_by_activation_focus_and_what_is_in_front() {
    use Activation::{Focused, Unfocused};
    use WatchStep::{Close, FocusLeft, KeysFromHook, Stay};
    let closes = Close(CloseReason::ForegroundChanged);
    // (activation, had_focus, foreground, full_screen)
    let cases = [
        // Unfocused: another window in front closes it, snip's own other windows too
        // (as before); its program in front, one of ours (a click activated it) or none (a
        // switch under way) keeps it.
        ((Unfocused, false, OTHER, false), (closes, false)),
        ((Unfocused, false, OTHER, true), (closes, false)),
        ((Unfocused, false, SNIP, false), (closes, false)),
        ((Unfocused, false, GAME, true), (Stay, false)),
        ((Unfocused, false, OURS, false), (Stay, false)),
        ((Unfocused, false, 0, false), (Stay, false)),
        // Focused but never got the focus: its keys come from the hook.
        ((Focused, false, GAME, false), (KeysFromHook, false)),
        ((Focused, false, GAME, true), (KeysFromHook, false)),
        // Lost the focus: to a full-screen program, keys from the hook; to another program
        // (Alt+Tab, the Win key, the taskbar, as Snipping Tool's),
        // cancelled; to another of snip's windows, it stays.
        ((Focused, true, GAME, true), (KeysFromHook, true)),
        ((Focused, true, OTHER, false), (FocusLeft, true)),
        ((Focused, true, SNIP, true), (Stay, false)),
        // In front, or no window in front: it stays without a full-screen check.
        ((Focused, true, OURS, true), (Stay, false)),
        ((Focused, false, 0, true), (Stay, false)),
    ];
    for ((activation, had_focus, foreground, full_screen), want) in cases {
        assert_eq!(
            step(activation, had_focus, foreground, full_screen),
            want,
            "{:?}",
            (activation, had_focus, foreground, full_screen)
        );
    }
}

/// A hidden overlay open with `activation`, with a selection, which had the focus
/// (`had_focus`); snip's windows are `OURS` (taken for the overlay's) and `SNIP`, and
/// no program is full screen.
fn overlay_for_focus(activation: Activation, had_focus: bool) -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    {
        let mut state = overlay.state.borrow_mut();
        state.owns_window = |w| w == OURS || w == SNIP;
        state.full_screen_check = || None;
    }
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with(frozen, Vec::new(), Mode::Rectangle, true, activation)
        .unwrap();
    settle_frames(&mut overlay);
    {
        let mut state = overlay.state.borrow_mut();
        let s = state.session.as_mut().unwrap();
        s.had_focus = had_focus;
        s.shown_over = GAME;
    }
    overlay
}

#[test]
fn losing_the_activation_to_another_program_cancels_the_overlay_as_esc_does() {
    let mut overlay = overlay_for_focus(Activation::Focused, true);
    overlay.state.borrow_mut().focus_moved(OTHER, false);
    assert!(!overlay.is_open());
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Cancelled, _))
    ));
    settle_frames(&mut overlay);
}

#[test]
fn losing_the_activation_to_snips_own_window_or_to_none_keeps_the_overlay() {
    let mut overlay = overlay_for_focus(Activation::Focused, true);
    for foreground in [SNIP, OURS, 0] {
        overlay.state.borrow_mut().focus_moved(foreground, false);
        overlay.state.borrow_mut().focus_moved(foreground, true);
        assert!(overlay.is_open(), "{foreground:#x}");
    }
    assert_eq!(overlay.activation(), Some(Activation::Focused));
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[test]
fn an_overlay_that_never_had_the_focus_is_not_cancelled_by_an_activation_change() {
    // Opened without the focus, over a full-screen program: in front, it stays.
    let overlay = overlay_for_focus(Activation::Unfocused, false);
    overlay.state.borrow_mut().focus_moved(GAME, false);
    overlay.state.borrow_mut().focus_moved(OTHER, false);
    assert!(overlay.is_open());
    assert_eq!(overlay.activation(), Some(Activation::Unfocused));
    overlay.state.borrow_mut().close();
    // Focused, but Windows refused it the focus: its keys come from the hook.
    let mut overlay = overlay_for_focus(Activation::Focused, false);
    overlay.state.borrow_mut().focus_moved(OTHER, false);
    assert!(overlay.is_open());
    overlay.state.borrow_mut().focus_moved(OTHER, true);
    assert!(overlay.is_open());
    assert_eq!(overlay.activation(), Some(Activation::Unfocused));
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

/// Refused the foreground over a window that is no shell surface (Raycast's launcher, whose
/// helper ranks above snip), the overlay takes its keys from the hook. The launcher then
/// hides itself and Windows hands the foreground to the window below: no switch of the
/// user's, so the overlay stays, over that window; after the user's first key, a change
/// is theirs and closes it.
#[test]
fn a_launcher_that_hides_itself_as_the_overlay_shows_does_not_close_the_overlay() {
    const LAUNCHER: isize = 0x500;
    const BELOW: isize = 0x600;
    let mut overlay = overlay_for_focus(Activation::Focused, false);
    let hwnd = {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || LAUNCHER;
        let target = state.windows[0].hwnd;
        let s = state.session.as_mut().unwrap();
        s.shown_over = LAUNCHER;
        s.shell = ShellCheck::Pending {
            target: target.0 as isize,
        };
        target
    };
    overlay.state.borrow_mut().on_shell_timer(hwnd);
    assert!(overlay.is_open());
    assert_eq!(overlay.activation(), Some(Activation::Unfocused));
    // The launcher hid itself: the window below is in front, on the next watch ticks too.
    overlay.state.borrow_mut().foreground = || BELOW;
    for _ in 0..2 {
        overlay.state.borrow_mut().focus_moved(BELOW, true);
        assert!(overlay.is_open());
    }
    // A key in the overlay: a change from now on is the user's.
    let mut state = overlay.state.borrow_mut();
    state.session.as_mut().unwrap().handover = None;
    state.focus_moved(OTHER, true);
    drop(state);
    assert!(!overlay.is_open());
    settle_frames(&mut overlay);
}

/// Opened under Start with Win still held: the foreground is tried a few times, an Esc
/// waits until Win, Ctrl and Alt are up and goes only to the surface in front, once per
/// gap; once Start has gone the overlay takes the foreground, and it gives up in time.
#[test]
fn an_overlay_opened_under_start_dismisses_it_then_takes_the_foreground() {
    use super::shell::{DismissStep, DismissView, dismiss_step};
    let ms = Duration::from_millis;
    let under_start = DismissView {
        elapsed: ms(15),
        since_escape: None,
        escapes: 0,
        focus_tries: 0,
        since_gone: None,
        ours: false,
        shell: true,
        none: false,
        modifiers: true,
    };
    assert_eq!(dismiss_step(under_start), DismissStep::TakeForeground);
    let held = DismissView {
        focus_tries: 3,
        ..under_start
    };
    assert_eq!(dismiss_step(held), DismissStep::Wait);
    let released = DismissView {
        modifiers: false,
        ..held
    };
    assert_eq!(dismiss_step(released), DismissStep::SendEscape);
    let sent = DismissView {
        escapes: 1,
        since_escape: Some(ms(15)),
        ..released
    };
    assert_eq!(dismiss_step(sent), DismissStep::Wait);
    let again = DismissView {
        since_escape: Some(ms(400)),
        ..sent
    };
    assert_eq!(dismiss_step(again), DismissStep::SendEscape);
    let enough = DismissView {
        escapes: 2,
        since_escape: Some(ms(900)),
        ..sent
    };
    assert_eq!(dismiss_step(enough), DismissStep::Wait);
    // Start went: a switch under way, then the user's program in front, then the overlay.
    let switching = DismissView {
        shell: false,
        none: true,
        since_gone: Some(ms(10)),
        ..sent
    };
    assert_eq!(dismiss_step(switching), DismissStep::Wait);
    // Search can leave no window in front for nearly 2 s after it closes (2026-12-17):
    // past a short wait the overlay takes the foreground, which Windows allows then.
    let nothing_in_front = DismissView {
        since_gone: Some(ms(50)),
        ..switching
    };
    assert_eq!(dismiss_step(nothing_in_front), DismissStep::TakeForeground);
    let gone = DismissView {
        none: false,
        ..switching
    };
    assert_eq!(dismiss_step(gone), DismissStep::TakeForeground);
    assert_eq!(
        dismiss_step(DismissView { ours: true, ..gone }),
        DismissStep::Done
    );
    assert_eq!(
        dismiss_step(DismissView {
            elapsed: Duration::from_secs(2),
            ..released
        }),
        DismissStep::GiveUp
    );
}

/// Brought in front past Start or Search, the overlay then loses the foreground as the
/// shell hands it back to the program that had it before: during that
/// handover a focus loss takes the foreground back instead of cancelling; after it, or
/// with no dismissal, a focus loss cancels as before.
#[test]
fn a_focus_loss_during_the_shell_handover_takes_the_foreground_back_instead_of_cancelling() {
    use super::shell::{HANDOVER_GRACE, in_handover};
    assert_eq!(
        step_in(Activation::Focused, true, OTHER, false, true).0,
        WatchStep::Retake
    );
    // Refused once, its keys from the hook over that window: another change still retakes.
    assert_eq!(
        step_in(Activation::Unfocused, true, OTHER, false, true).0,
        WatchStep::Retake
    );
    // What stays, stays: snip's own windows, none in front, a full-screen program.
    assert_eq!(
        step_in(Activation::Focused, true, SNIP, false, true).0,
        WatchStep::Stay
    );
    assert_eq!(
        step_in(Activation::Focused, true, 0, false, true).0,
        WatchStep::Stay
    );
    assert_eq!(
        step_in(Activation::Focused, true, GAME, true, true).0,
        WatchStep::KeysFromHook
    );
    // Outside the handover a focus loss cancels, as Alt+Tab does.
    assert_eq!(
        step_in(Activation::Focused, true, OTHER, false, false).0,
        WatchStep::FocusLeft
    );
    assert!(in_handover(Duration::ZERO));
    assert!(in_handover(Duration::from_millis(421)));
    assert!(!in_handover(HANDOVER_GRACE));
}

/// Esc closes the overlay and says where it came from: the keyboard hook for an overlay
/// without the focus (over a full-screen game), the overlay's window otherwise.
#[test]
fn esc_says_whether_it_came_from_the_hook_or_the_window() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
    let esc = snip_win::OverlayKey {
        vk: VK_ESCAPE.0,
        ctrl: false,
        ctrl_used: false,
        shift: false,
        alt: false,
    };
    let mut overlay = overlay_for_focus(Activation::Unfocused, false);
    overlay.on_hook_key(esc);
    assert!(!overlay.is_open());
    assert_eq!(
        overlay.state.borrow().cancelled_by,
        Some("Esc from the keyboard hook")
    );
    settle_frames(&mut overlay);
    let mut overlay = overlay_for_focus(Activation::Focused, true);
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert!(!overlay.is_open());
    assert_eq!(
        overlay.state.borrow().cancelled_by,
        Some("Esc in the overlay's window")
    );
    settle_frames(&mut overlay);
}

/// An unfocused overlay promotes itself to focused through the helper thread when
/// `promote_to_focused` runs (or when the cursor-trap detector fires), clearing the trap so
/// it never triggers again.
#[test]
fn cursor_trap_promotes_unfocused_overlay_to_focused_and_stops_firing() {
    thread_local! {
        static PROMOTE_FG: Cell<isize> = const { Cell::new(0) };
        static PROMOTE_REQ: RefCell<Option<snip_win::ForegroundRequest>> = const { RefCell::new(None) };
    }
    fn setup_helper(overlay: &Overlay) {
        PROMOTE_FG.set(GAME);
        PROMOTE_REQ.with(|r| *r.borrow_mut() = None);
        let mut state = overlay.state.borrow_mut();
        state.foreground = || PROMOTE_FG.get();
        state.take_foreground_on_helper = |req| {
            PROMOTE_REQ.with(|r| *r.borrow_mut() = Some(req));
            true
        };
    }
    fn complete_helper(overlay: &Overlay) {
        let req = PROMOTE_REQ
            .with(|r| r.borrow_mut().take())
            .expect("promotion must be queued on helper");
        PROMOTE_FG.set(req.hwnd);
        overlay
            .state
            .borrow_mut()
            .on_foreground_done(req.wparam, true);
    }

    // Direct promotion: Unfocused -> Focused, cursor_trap cleared.
    let mut overlay = overlay_for_focus(Activation::Unfocused, false);
    setup_helper(&overlay);
    assert_eq!(overlay.activation(), Some(Activation::Unfocused));
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .cursor_trap
            .is_some()
    );
    overlay.state.borrow_mut().promote_to_focused();
    complete_helper(&overlay);
    assert_eq!(overlay.activation(), Some(Activation::Focused));
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .cursor_trap
            .is_none()
    );
    // Calling promote_to_focused again once already focused is a no-op.
    overlay.state.borrow_mut().promote_to_focused();
    assert!(PROMOTE_REQ.with(|r| r.borrow().is_none()));
    assert_eq!(overlay.activation(), Some(Activation::Focused));
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);

    // Triggered via pinned raw deltas on an unfocused overlay: promotes cleanly and stops.
    let mut overlay = overlay_for_focus(Activation::Unfocused, false);
    setup_helper(&overlay);
    let t0 = Instant::now();
    let center = Point { x: 640, y: 360 };
    for i in 0..5 {
        overlay.state.borrow_mut().on_cursor_trap_raw_delta(
            10,
            0,
            center,
            t0 + Duration::from_millis(i * 20),
        );
    }
    complete_helper(&overlay);
    assert_eq!(overlay.activation(), Some(Activation::Focused));
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .cursor_trap
            .is_none()
    );
    // Subsequent trap-like moves and raw deltas do nothing now that it is focused.
    for i in 0..5 {
        overlay.state.borrow_mut().on_cursor_trap_raw_delta(
            20,
            0,
            center,
            t0 + Duration::from_millis(120 + i * 10),
        );
    }
    assert_eq!(overlay.activation(), Some(Activation::Focused));
    assert!(overlay.is_open());
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);

    // Triggered via rapid snap-back moves in `on_move`: promotes cleanly and clears the trap.
    let mut overlay = overlay_for_focus(Activation::Unfocused, false);
    setup_helper(&overlay);
    for p in [
        Point { x: 640, y: 360 },
        Point { x: 665, y: 360 },
        Point { x: 640, y: 360 },
        Point { x: 670, y: 360 },
        Point { x: 640, y: 360 },
        Point { x: 668, y: 360 },
        Point { x: 640, y: 360 },
    ] {
        overlay.state.borrow_mut().on_move(p, false);
    }
    complete_helper(&overlay);
    assert_eq!(overlay.activation(), Some(Activation::Focused));
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .cursor_trap
            .is_none()
    );
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);

    // Focused overlays never allocate a cursor-trap detector.
    let mut overlay = overlay_for_focus(Activation::Focused, true);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .cursor_trap
            .is_none()
    );
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[test]
fn promote_to_focused_notifies_key_routing_sync() {
    let mut overlay = overlay_for_focus(Activation::Unfocused, false);
    let changes: Rc<RefCell<Vec<Activation>>> = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&changes);
    overlay.set_on_activation_change(move |a| log.borrow_mut().push(a));

    // Unfocused -> Focused via cursor-trap breakout must notify Core immediately once
    // foreground ownership is confirmed.
    overlay.promote_to_focused_for_tests();
    assert_eq!(overlay.activation(), Some(Activation::Focused));
    assert!(overlay.state.borrow().session.as_ref().unwrap().had_focus);
    assert_eq!(*changes.borrow(), vec![Activation::Focused]);

    // Focused -> Unfocused via watch_step (full-screen game reclaims focus) must also notify.
    overlay.state.borrow_mut().full_screen_check = || Some(GAME);
    overlay.state.borrow_mut().focus_moved(GAME, true);
    assert_eq!(overlay.activation(), Some(Activation::Unfocused));
    assert_eq!(
        *changes.borrow(),
        vec![Activation::Focused, Activation::Unfocused]
    );

    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[test]
fn promote_to_focused_when_foreground_refused_falls_back_cleanly() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

    let monitor_bounds = rect(0, 0, 1280, 720);

    struct GameRefusesOps;
    impl snip_win::TestForegroundOps for GameRefusesOps {
        fn get_foreground(&mut self) -> isize {
            GAME
        }
        fn is_window_visible(&mut self, _hwnd: isize) -> bool {
            true
        }
        fn window_thread(&mut self, _hwnd: isize) -> u32 {
            200
        }
        fn current_thread(&self) -> u32 {
            100
        }
        fn attach_thread_input(&mut self, _from: u32, _to: u32, _attach: bool) -> bool {
            true
        }
        fn set_foreground(&mut self, _hwnd: isize) -> bool {
            false
        }
        fn sleep(&mut self, _d: Duration) {}
    }

    thread_local! {
        static REFUSE_REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    let drive_refusals = |overlay: &mut Overlay| {
        overlay.state.borrow_mut().promote_to_focused();
        let mut attempts = 0;
        while let Some(req) = REFUSE_REQS.with(|q| q.borrow_mut().pop()) {
            attempts += 1;
            let mut ops = GameRefusesOps;
            let (set, post, _) = snip_win::run_foreground_helper_for_test(&req, &mut ops);
            assert!(!set && post);
            overlay
                .state
                .borrow_mut()
                .on_foreground_done(req.wparam, set);
        }
        assert_eq!(attempts, FOREGROUND_HELPER_MAX_ATTEMPTS);
    };

    // 0. Failed helper enqueue (no worker reply) stays safely unfocused with hook Esc, never
    //    committing a refusal action without a verified final worker reply.
    {
        let mut overlay = overlay_for_focus(Activation::Unfocused, false);
        {
            let mut state = overlay.state.borrow_mut();
            state.foreground = || GAME;
            state.take_foreground_on_helper = |_| false;
            state.session.as_mut().unwrap().shown_over = GAME;
        }
        overlay.state.borrow_mut().promote_to_focused();
        assert!(overlay.is_open());
        assert_eq!(overlay.activation(), Some(Activation::Unfocused));
        assert!(overlay.take_result().is_none());
        overlay.state.borrow_mut().close();
        settle_frames(&mut overlay);
    }

    // 1. Screenshot overlay: final worker reply confirming game still owns foreground falls
    //    back to instant full-monitor capture instead of soft-locking.
    REFUSE_REQS.with(|q| q.borrow_mut().clear());
    let mut overlay = overlay_for_focus(Activation::Unfocused, false);
    let changes: Rc<RefCell<Vec<Activation>>> = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&changes);
    overlay.set_on_activation_change(move |a| log.borrow_mut().push(a));
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || GAME;
        state.take_foreground = |_| false;
        state.take_foreground_on_helper = |req| {
            REFUSE_REQS.with(|q| q.borrow_mut().push(req));
            true
        };
        state.session.as_mut().unwrap().shown_over = GAME;
    }

    drive_refusals(&mut overlay);
    assert!(!overlay.is_open());
    assert!(changes.borrow().is_empty());
    let (result, _) = overlay
        .take_result()
        .expect("screenshot fallback must deliver Copy result");
    assert!(matches!(
        result,
        OverlayResult::Copy(Region::Rect(r), None) if r == monitor_bounds
    ));
    settle_frames(&mut overlay);

    // 2. Video overlay: final worker reply confirming game still owns foreground falls back to
    //    instant full-monitor quiet recording (`quiet_game = true`, `countdown = false`).
    REFUSE_REQS.with(|q| q.borrow_mut().clear());
    let (mut overlay, layout) = hidden_overlay(monitor_bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || GAME;
        state.owns_window = |w| w == OURS || w == SNIP;
        state.full_screen_check = || None;
        state.take_foreground = |_| false;
        state.take_foreground_on_helper = |req| {
            REFUSE_REQS.with(|q| q.borrow_mut().push(req));
            true
        };
    }
    overlay.set_video(true, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with(
            frozen,
            Vec::new(),
            Mode::Rectangle,
            false,
            Activation::Unfocused,
        )
        .unwrap();
    settle_frames(&mut overlay);
    let video_changes: Rc<RefCell<Vec<Activation>>> = Rc::new(RefCell::new(Vec::new()));
    let vlog = Rc::clone(&video_changes);
    overlay.set_on_activation_change(move |a| vlog.borrow_mut().push(a));

    drive_refusals(&mut overlay);
    assert!(!overlay.is_open());
    assert!(video_changes.borrow().is_empty());
    let (result, _) = overlay
        .take_result()
        .expect("video fallback must deliver Record result");
    assert!(matches!(
        result,
        OverlayResult::Record(crate::record_flow::RecordSelection::Zone { zone, .. })
            if zone == monitor_bounds
    ));
    assert!(!overlay.take_record_from_start_bar());
    assert!(overlay.take_record_quiet_game());
    assert_eq!(overlay.take_record_countdown_override(), Some(false));
    settle_frames(&mut overlay);

    // 3. Text extractor overlay: refused foreground keeps Unfocused + CursorTrap + Esc.
    REFUSE_REQS.with(|q| q.borrow_mut().clear());
    let (mut overlay, layout) = hidden_overlay(monitor_bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || GAME;
        state.owns_window = |w| w == OURS || w == SNIP;
        state.full_screen_check = || None;
        state.take_foreground = |_| false;
        state.take_foreground_on_helper = |req| {
            REFUSE_REQS.with(|q| q.borrow_mut().push(req));
            true
        };
    }
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_extractor(
            frozen,
            ExtractorOptions {
                auto_copy: false,
                remove_line_breaks: true,
            },
            Activation::Unfocused,
        )
        .unwrap();
    settle_frames(&mut overlay);
    drive_refusals(&mut overlay);
    assert!(overlay.is_open());
    assert_eq!(overlay.activation(), Some(Activation::Unfocused));
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .cursor_trap
            .is_some()
    );
    overlay.on_hook_key(snip_win::OverlayKey {
        vk: VK_ESCAPE.0,
        ctrl: false,
        ctrl_used: false,
        shift: false,
        alt: false,
    });
    assert!(!overlay.is_open());
    settle_frames(&mut overlay);
}

#[test]
fn watch_step_fallback_to_unfocused_arms_cursor_trap_and_syncs_routing() {
    let mut overlay = overlay_for_focus(Activation::Focused, true);
    let changes: Rc<RefCell<Vec<Activation>>> = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&changes);
    overlay.set_on_activation_change(move |a| log.borrow_mut().push(a));
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .cursor_trap
            .is_none()
    );

    // Full-screen game reclaims focus -> KeysFromHook downgrades to Unfocused, arms
    // CursorTrap, and notifies Core to turn key routing on.
    overlay.state.borrow_mut().full_screen_check = || Some(GAME);
    overlay.state.borrow_mut().focus_moved(GAME, true);
    assert_eq!(overlay.activation(), Some(Activation::Unfocused));
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .cursor_trap
            .is_some()
    );
    assert_eq!(*changes.borrow(), vec![Activation::Unfocused]);

    // The newly armed cursor trap breaks back out to Focused via the helper and notifies Core.
    thread_local! {
        static WATCH_FG: Cell<isize> = const { Cell::new(0) };
        static WATCH_REQ: RefCell<Option<snip_win::ForegroundRequest>> = const { RefCell::new(None) };
    }
    WATCH_FG.set(GAME);
    WATCH_REQ.with(|r| *r.borrow_mut() = None);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || WATCH_FG.get();
        state.take_foreground_on_helper = |req| {
            WATCH_REQ.with(|r| *r.borrow_mut() = Some(req));
            true
        };
    }
    let t0 = Instant::now();
    let center = Point { x: 640, y: 360 };
    for i in 0..5 {
        overlay.state.borrow_mut().on_cursor_trap_raw_delta(
            10,
            0,
            center,
            t0 + Duration::from_millis(i * 20),
        );
    }
    let req = WATCH_REQ
        .with(|r| r.borrow_mut().take())
        .expect("cursor-trap promotion queued on helper");
    WATCH_FG.set(req.hwnd);
    overlay
        .state
        .borrow_mut()
        .on_foreground_done(req.wparam, true);
    assert_eq!(overlay.activation(), Some(Activation::Focused));
    assert_eq!(
        *changes.borrow(),
        vec![Activation::Unfocused, Activation::Focused]
    );
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[test]
fn opening_focused_releases_cursor_clip_while_unfocused_does_not() {
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static CLIPS_FREED: Cell<u32> = const { Cell::new(0) };
    }
    fn count_free_clip() {
        CLIPS_FREED.set(CLIPS_FREED.get() + 1);
    }

    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    FG.set(GAME);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || FG.get();
        state.take_foreground = |hwnd| {
            FG.set(hwnd);
            true
        };
        state.free_clip = count_free_clip;
    }

    CLIPS_FREED.set(0);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with(
            frozen,
            Vec::new(),
            Mode::Rectangle,
            false,
            Activation::Unfocused,
        )
        .unwrap();
    settle_frames(&mut overlay);
    assert_eq!(
        CLIPS_FREED.get(),
        0,
        "unfocused overlay must not clear ClipCursor"
    );
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);

    CLIPS_FREED.set(0);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with(
            frozen,
            Vec::new(),
            Mode::Rectangle,
            false,
            Activation::Focused,
        )
        .unwrap();
    settle_frames(&mut overlay);
    assert_eq!(
        CLIPS_FREED.get(),
        1,
        "focused overlay must explicitly clear ClipCursor on open"
    );
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[test]
fn capture_changed_and_cancel_mode_clear_active_press() {
    use windows::Win32::UI::WindowsAndMessaging::{WM_CANCELMODE, WM_CAPTURECHANGED};

    let mut overlay = overlay_for_focus(Activation::Unfocused, false);
    overlay.state.borrow_mut().foreground = || GAME;
    let hwnd = overlay.state.borrow().windows[0].hwnd;

    // Start a selection drag, then simulate Windows/game stealing capture (WM_CAPTURECHANGED).
    overlay.state.borrow_mut().on_down(Point { x: 200, y: 200 });
    assert_eq!(
        overlay.state.borrow().session.as_ref().unwrap().press,
        Some(Press::Selection)
    );
    overlay
        .state
        .borrow_mut()
        .handle_message(hwnd, WM_CAPTURECHANGED, WPARAM(0), LPARAM(0));
    assert_eq!(
        overlay.state.borrow().session.as_ref().unwrap().press,
        None,
        "WM_CAPTURECHANGED must clear active press so drag state never sticks"
    );

    // Start another drag, then simulate WM_CANCELMODE.
    overlay.state.borrow_mut().on_down(Point { x: 220, y: 220 });
    assert_eq!(
        overlay.state.borrow().session.as_ref().unwrap().press,
        Some(Press::Selection)
    );
    overlay
        .state
        .borrow_mut()
        .handle_message(hwnd, WM_CANCELMODE, WPARAM(0), LPARAM(0));
    assert_eq!(
        overlay.state.borrow().session.as_ref().unwrap().press,
        None,
        "WM_CANCELMODE must clear active press so drag state never sticks"
    );

    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[test]
fn shell_anim_hold_tracks_settle_deadline_and_drops_guard_immediately() {
    use super::shell::{ANIMATION_SETTLE, ShellAnimHold};

    struct MockGuard(Rc<Cell<bool>>);
    impl Drop for MockGuard {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }

    let dropped = Rc::new(Cell::new(false));
    let t0 = Instant::now();
    let mut hold = ShellAnimHold::while_dismissing(MockGuard(Rc::clone(&dropped)));

    // While dismissing: no deadline yet, never ready to release.
    assert!(!hold.ready_to_release(t0));
    assert!(!hold.ready_to_release(t0 + Duration::from_secs(10)));
    assert_eq!(hold.remaining_ms(t0), None);
    assert!(!dropped.get());

    // After settle_from: not ready before ANIMATION_SETTLE, ready at ANIMATION_SETTLE.
    hold.settle_from(t0);
    let before_deadline = t0 + (ANIMATION_SETTLE - Duration::from_millis(1));
    let just_before = t0 + (ANIMATION_SETTLE - Duration::from_micros(100));
    let at_deadline = t0 + ANIMATION_SETTLE;
    assert!(!hold.ready_to_release(t0));
    assert!(!hold.ready_to_release(before_deadline));
    assert!(hold.ready_to_release(at_deadline));
    assert!(hold.ready_to_release(at_deadline + Duration::from_millis(25)));

    assert!(hold.remaining_ms(t0).is_some_and(|ms| ms >= 1));
    assert_eq!(hold.remaining_ms(just_before), Some(1));
    assert_eq!(hold.remaining_ms(at_deadline), Some(1));
    assert!(!dropped.get());

    // Dropping the hold drops the inner guard immediately.
    drop(hold);
    assert!(dropped.get());
}

#[test]
fn begin_shell_entrance_unveils_and_starts_dim_fade_after_shell_hold() {
    let mut overlay = overlay_for_focus(Activation::Focused, false);
    {
        let mut st = overlay.state.borrow_mut();
        st.session.as_mut().unwrap().stage = Stage::Before;
        st.session.as_mut().unwrap().animations = true;
        st.windows[0].veiled = true;
        st.windows[0].fade = None;
        st.windows[0].stale = true;
        st.paint().unwrap();
        assert!(
            st.windows[0].veiled,
            "marks must stay veiled while Stage::Before holds entrance for a shell surface"
        );
        assert!(
            st.windows[0].fade.is_none(),
            "dim entrance fade must not start while Stage::Before holds entrance"
        );
    }
    let now = Instant::now();
    overlay.state.borrow_mut().begin_shell_entrance(now);
    {
        let st = overlay.state.borrow();
        assert!(matches!(
            st.session.as_ref().unwrap().stage,
            Stage::Entering { .. }
        ));
        assert!(
            !st.windows[0].veiled,
            "begin_shell_entrance must unveil the capture bar once the shell surface is gone"
        );
        assert!(
            st.windows[0].fade.is_some(),
            "begin_shell_entrance must kick off the dim entrance fade"
        );
    }
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[test]
fn closing_while_windows_hidden_skips_exit_fade() {
    let mut overlay = overlay_for_focus(Activation::Unfocused, false);
    {
        let mut st = overlay.state.borrow_mut();
        let s = st.session.as_mut().unwrap();
        s.animations = true;
        s.windows_hidden = true;
        s.post_show_pending = true;
    }
    overlay.state.borrow_mut().close_cancelled(Closing::User);
    {
        let st = overlay.state.borrow();
        assert!(st.session.is_none());
        assert!(
            st.exit.is_none(),
            "cancelling while windows are still hidden must hide at once without an invisible exit fade"
        );
    }
    settle_frames(&mut overlay);
}

#[test]
fn shown_over_captures_previous_foreground_before_taking_focus_and_restores_on_handoff() {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
    };

    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static RESTORED: Cell<isize> = const { Cell::new(0) };
        static CLIPS_FREED: Cell<u32> = const { Cell::new(0) };
    }
    fn current_fg() -> isize {
        FG.get()
    }
    fn take_fg_ok(hwnd: isize) -> bool {
        FG.set(hwnd);
        true
    }
    fn take_fg_fail(_hwnd: isize) -> bool {
        false
    }
    fn record_restore(hwnd: isize) {
        RESTORED.set(hwnd);
    }
    fn count_free_clip() {
        CLIPS_FREED.set(CLIPS_FREED.get() + 1);
    }

    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = current_fg;
        state.take_foreground = take_fg_ok;
        state.restore_foreground = record_restore;
        state.free_clip = count_free_clip;
    }
    overlay.set_video(true, true);
    overlay.set_record_countdown(true);

    // 1. Focused open records GAME as shown_over BEFORE take_foreground overwrites FG with
    //    the overlay's own HWND, and calls free_clip once.
    FG.set(GAME);
    RESTORED.set(0);
    CLIPS_FREED.set(0);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with(
            frozen,
            Vec::new(),
            Mode::Rectangle,
            false,
            Activation::Focused,
        )
        .unwrap();
    settle_frames(&mut overlay);
    let overlay_hwnd = overlay.state.borrow().windows[0].hwnd;
    assert_eq!(FG.get(), overlay_hwnd.0 as isize);
    assert_eq!(
        overlay.state.borrow().session.as_ref().unwrap().shown_over,
        GAME,
        "shown_over must hold the previous foreground window, not the overlay's own HWND"
    );
    assert_eq!(CLIPS_FREED.get(), 1);

    // Entering recording handoff exit immediately sets WS_EX_TRANSPARENT | WS_EX_NOACTIVATE
    // and restores foreground to GAME at 0 ms.
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(800, 600), true);
    overlay.state.borrow_mut().on_up(at(800, 600));
    settle_frames(&mut overlay);
    let start = toolbar_button(&overlay, ControlId::RecStart);
    click_at(&mut overlay, start);
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Record(_), _))
    ));
    assert_eq!(
        RESTORED.get(),
        GAME,
        "recording handoff must restore foreground to shown_over immediately"
    );
    // SAFETY: `overlay_hwnd` is a live overlay window owned by this test.
    let style = unsafe { GetWindowLongPtrW(overlay_hwnd, GWL_EXSTYLE) };
    assert_ne!(style & WS_EX_TRANSPARENT.0 as isize, 0);
    assert_ne!(style & WS_EX_NOACTIVATE.0 as isize, 0);

    // Next show() clears WS_EX_TRANSPARENT cleanly, and a refused take_foreground skips
    // free_clip so the foreground app's clip rect is undisturbed.
    overlay.end_exit();
    overlay.state.borrow_mut().take_foreground = take_fg_fail;
    FG.set(GAME);
    CLIPS_FREED.set(0);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with(
            frozen,
            Vec::new(),
            Mode::Rectangle,
            false,
            Activation::Focused,
        )
        .unwrap();
    // SAFETY: `overlay_hwnd` is a live overlay window owned by this test.
    let style_after = unsafe { GetWindowLongPtrW(overlay_hwnd, GWL_EXSTYLE) };
    assert_eq!(style_after & WS_EX_TRANSPARENT.0 as isize, 0);
    assert_eq!(
        CLIPS_FREED.get(),
        0,
        "free_clip must not run when take_foreground failed"
    );
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

/// A confirmed pin changes no style until Core has shown the pin: click-through, the
/// overlay's windows would hand the pointer to the program under them while the pin's
/// windows show, and a pointer changing its shape holds those up. The hand-back, which
/// follows the pin at once, lets clicks through and goes non-activating in one step. A copy
/// lets clicks through at the confirm, as before
/// ([`screenshot_confirm_hands_the_foreground_back_while_fading`]).
#[test]
fn a_confirmed_pin_lets_clicks_through_only_once_the_pin_is_shown() {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
    };
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
    overlay.set_unified_overlay(true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    let hwnd = overlay.state.borrow().windows[0].hwnd;
    // SAFETY: a live overlay window owned by this test.
    let style_of = || unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let both = (WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0) as isize;
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(600, 400), true);
    overlay.state.borrow_mut().on_up(at(600, 400));
    settle_frames(&mut overlay);
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'T'), CTRL));
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Pin(..), _))
    ));
    assert!(overlay.state.borrow().exit.is_some(), "fading");
    assert_eq!(
        style_of() & both,
        0,
        "the pointer's window while the pin is made"
    );
    overlay.hand_back_now();
    assert_eq!(style_of() & both, both, "click-through from the hand-back");
    overlay.end_exit();
    assert_eq!(style_of() & both, 0, "cleared with the hide");
}

/// A confirmed screenshot changes nothing but click-through until Core has put it on the
/// clipboard; then ([`Overlay::hand_back_now`]) it goes non-activating and gives the
/// foreground back to the program it opened over from the helper thread ([`hand_back`])
/// while it fades. When the helper skipped the hand-back (the foreground is still the
/// overlay's at the fade's end), the hide gives it back itself.
#[test]
fn screenshot_confirm_hands_the_foreground_back_while_fading() {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
    };

    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static RESTORED: Cell<isize> = const { Cell::new(0) };
        static HANDED: RefCell<Option<(isize, Vec<isize>)>> = const { RefCell::new(None) };
        static HELPER_HANDS: Cell<bool> = const { Cell::new(true) };
        static RESIZED: RefCell<Vec<(isize, Rect)>> = const { RefCell::new(Vec::new()) };
    }
    fn record_resize(hwnd: HWND, at: Rect, _flags: SET_WINDOW_POS_FLAGS) -> bool {
        RESIZED.with(|r| r.borrow_mut().push((hwnd.0 as isize, at)));
        true
    }
    fn current_fg() -> isize {
        FG.get()
    }
    fn take_fg_ok(hwnd: isize) -> bool {
        FG.set(hwnd);
        true
    }
    fn record_restore(hwnd: isize) {
        RESTORED.set(hwnd);
        FG.set(hwnd);
    }
    fn record_hand_back(target: isize, ours: Vec<isize>, _revoke: snip_win::RestoreRevoke) {
        if HELPER_HANDS.get() {
            FG.set(target);
        }
        HANDED.set(Some((target, ours)));
    }

    for helper_hands in [true, false] {
        let case = format!("helper_hands={helper_hands}");
        HELPER_HANDS.set(helper_hands);
        let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
        {
            let mut state = overlay.state.borrow_mut();
            state.foreground = current_fg;
            state.take_foreground = take_fg_ok;
            state.restore_foreground = record_restore;
            state.hand_back = record_hand_back;
            state.place = record_resize;
        }
        FG.set(GAME);
        RESTORED.set(0);
        HANDED.set(None);
        let frozen = grey_frozen(&mut overlay, &layout);
        overlay
            .show_with(
                frozen,
                Vec::new(),
                Mode::Rectangle,
                false,
                Activation::Focused,
            )
            .unwrap();
        settle_frames(&mut overlay);
        let overlay_hwnd = overlay.state.borrow().windows[0].hwnd;
        let bounds = rect(0, 0, 1280, 720);
        RESIZED.take();

        overlay.state.borrow_mut().on_down(at(100, 100));
        overlay.state.borrow_mut().on_move(at(500, 400), true);
        overlay.state.borrow_mut().on_up(at(500, 400));
        assert!(matches!(
            overlay.take_result(),
            Some((OverlayResult::Copy(..), _))
        ));
        assert!(overlay.state.borrow().exit.is_some(), "{case}: fading");
        // Before the clipboard: no hand-back work at all, as when the foreground is kept.
        let style_of = || {
            // SAFETY: `overlay_hwnd` is a live overlay window owned by this test.
            unsafe { GetWindowLongPtrW(overlay_hwnd, GWL_EXSTYLE) }
        };
        assert_ne!(style_of() & WS_EX_TRANSPARENT.0 as isize, 0, "{case}");
        assert_eq!(style_of() & WS_EX_NOACTIVATE.0 as isize, 0, "{case}");
        assert_eq!(HANDED.take(), None, "{case}: nothing before the clipboard");
        assert_eq!(RESIZED.take(), vec![], "{case}: nor a resize");
        // On the clipboard: Core says so. The window is a pixel shorter, so Windows no
        // longer takes it for a full-screen program, before the foreground goes back.
        // The edge strip shows the row it gives up first, its dim on the window's.
        overlay.hand_back_now();
        let strip = overlay.state.borrow().windows[0].strip.unwrap();
        let shrunk = vec![
            (strip.0 as isize, rect(0, 719, 1280, 720)),
            (overlay_hwnd.0 as isize, rect(0, 0, 1280, 719)),
        ];
        assert_eq!(RESIZED.take(), shrunk, "{case}");
        {
            let st = overlay.state.borrow();
            let w = &st.windows[0];
            assert!(w.strip_shown, "{case}");
            assert!(
                matches!(w.stack.dim_set(), snip_render::DimSet::Fading { .. }),
                "the dim fades out"
            );
            assert_eq!(w.stack.strip_dim(), Some(w.stack.dim_set()));
        }
        let style = style_of();
        assert_ne!(style & WS_EX_TRANSPARENT.0 as isize, 0, "{case}");
        assert_ne!(
            style & WS_EX_NOACTIVATE.0 as isize,
            0,
            "{case}: non-activating while handing back"
        );
        assert_eq!(
            HANDED.take(),
            Some((GAME, vec![overlay_hwnd.0 as isize])),
            "the confirm hands the foreground back to the program it opened over"
        );
        // Once only.
        overlay.hand_back_now();
        assert_eq!(HANDED.take(), None, "{case}");
        assert_eq!(
            RESTORED.get(),
            0,
            "{case}: no synchronous SetForegroundWindow on the UI thread"
        );

        // The fade's end gives it back only if the helper did not (never a second time),
        // and clears the styles.
        overlay.end_exit();
        assert_eq!(
            RESTORED.get(),
            if helper_hands { 0 } else { GAME },
            "{case}"
        );
        assert_eq!(HANDED.take(), None, "{case}");
        // The strip goes with the hide; the window is whole again once hidden, off the next
        // show's way.
        assert!(!overlay.state.borrow().windows[0].strip_shown);
        assert_eq!(
            RESIZED.take(),
            vec![(overlay_hwnd.0 as isize, bounds)],
            "{case}"
        );
        // SAFETY: `overlay_hwnd` is a live overlay window owned by this test.
        let hidden_style = unsafe { GetWindowLongPtrW(overlay_hwnd, GWL_EXSTYLE) };
        assert_eq!(hidden_style & WS_EX_TRANSPARENT.0 as isize, 0);
        assert_eq!(hidden_style & WS_EX_NOACTIVATE.0 as isize, 0);
    }
}

#[test]
fn esc_cancel_with_fade_sets_click_through_noactivate_and_restores_foreground() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
    };

    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static RESTORED: Cell<isize> = const { Cell::new(0) };
    }
    fn current_fg() -> isize {
        FG.get()
    }
    fn take_fg_ok(hwnd: isize) -> bool {
        FG.set(hwnd);
        true
    }
    fn record_restore(hwnd: isize) {
        RESTORED.set(hwnd);
        FG.set(hwnd);
    }

    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = current_fg;
        state.take_foreground = take_fg_ok;
        state.restore_foreground = record_restore;
    }

    FG.set(GAME);
    RESTORED.set(0);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with(
            frozen,
            Vec::new(),
            Mode::Rectangle,
            false,
            Activation::Focused,
        )
        .unwrap();
    settle_frames(&mut overlay);
    let overlay_hwnd = overlay.state.borrow().windows[0].hwnd;

    // Pressing Esc starts a cancel exit fade, immediately setting both
    // WS_EX_TRANSPARENT and WS_EX_NOACTIVATE and restoring foreground to GAME.
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Cancelled, _))
    ));
    assert_eq!(
        RESTORED.get(),
        GAME,
        "Esc cancel fade must restore foreground to shown_over immediately"
    );
    // SAFETY: `overlay_hwnd` is a live overlay window owned by this test.
    let style = unsafe { GetWindowLongPtrW(overlay_hwnd, GWL_EXSTYLE) };
    assert_ne!(style & WS_EX_TRANSPARENT.0 as isize, 0);
    assert_ne!(style & WS_EX_NOACTIVATE.0 as isize, 0);

    overlay.end_exit();
    // SAFETY: `overlay_hwnd` is a live overlay window owned by this test.
    let hidden_style = unsafe { GetWindowLongPtrW(overlay_hwnd, GWL_EXSTYLE) };
    assert_eq!(hidden_style & WS_EX_TRANSPARENT.0 as isize, 0);
    assert_eq!(hidden_style & WS_EX_NOACTIVATE.0 as isize, 0);
}

/// An open whose first frame ends the session at once (Full screen with Quick markup off
/// copies) still takes the foreground first and hands it back to the program it opened
/// over, with the first frame before the foreground switch. Full screen in combined capture mode's Record makes its result
/// before any window shows: the focus never leaves that program.
#[test]
fn an_open_that_ends_at_once_gives_the_focus_back_to_the_program_it_opened_over() {
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static RESTORED: Cell<isize> = const { Cell::new(0) };
    }
    fn current_fg() -> isize {
        FG.get()
    }
    fn take_fg_ok(hwnd: isize) -> bool {
        FG.set(hwnd);
        true
    }
    fn record_restore(hwnd: isize) {
        RESTORED.set(hwnd);
        FG.set(hwnd);
    }
    for record in [true, false] {
        let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
        {
            let mut state = overlay.state.borrow_mut();
            state.pointer_now = || Some(Point { x: 400, y: 300 });
            state.foreground = current_fg;
            state.take_foreground = take_fg_ok;
            state.restore_foreground = record_restore;
        }
        if record {
            overlay.set_video(true, true);
            overlay.set_unified_overlay(true);
            overlay.set_record_countdown(false);
        }
        FG.set(GAME);
        RESTORED.set(0);
        let frozen = grey_frozen(&mut overlay, &layout);
        overlay
            .show(frozen, Vec::new(), Mode::FullScreen, false)
            .unwrap();
        settle_frames(&mut overlay);
        let result = overlay.take_result().map(|(r, _)| r);
        if record {
            assert!(
                matches!(result, Some(OverlayResult::Record(_))),
                "{result:?}"
            );
        } else {
            assert!(
                matches!(result, Some(OverlayResult::Copy(..))),
                "{result:?}"
            );
        }
        let restored = if record { 0 } else { GAME };
        assert_eq!(RESTORED.get(), restored, "record {record}");
        assert_eq!(FG.get(), GAME, "record {record}");
        overlay.end_exit();
        settle_frames(&mut overlay);
    }
}

thread_local! {
    /// The window the test overlay is in front with, and the calls made to take or set
    /// the focus.
    static FRONT: Cell<isize> = const { Cell::new(0) };
    static TAKES: Cell<u32> = const { Cell::new(0) };
    static FOCUS_SETS: Cell<u32> = const { Cell::new(0) };
}

/// The helper's switch went through and the window is in front: its answer leaves the focus
/// to the activation (no `SetFocus` on the UI thread) and the session has the focus; should
/// the focus not come, the watch sets it.
#[test]
fn the_helpers_answer_leaves_the_focus_to_the_activation() {
    let overlay = overlay_for_focus(Activation::Focused, false);
    TAKES.set(0);
    FOCUS_SETS.set(0);
    let target = overlay.state.borrow().windows[0].hwnd;
    FRONT.set(target.0 as isize);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || FRONT.get();
        state.take_foreground = |_| {
            TAKES.set(TAKES.get() + 1);
            true
        };
        state.set_focus = |_| FOCUS_SETS.set(FOCUS_SETS.get() + 1);
        let session_id = state.session.as_ref().unwrap().session_id;
        state.foreground_pending = Some(ForegroundPending {
            generation: 7,
            session_id,
            target,
            shown_over: GAME,
            since: Instant::now(),
            attempts: 1,
            purpose: ForegroundPurpose::Show,
            over_game: false,
            reply: snip_win::ForegroundReplySlot::new(),
        });
        state.on_foreground_done(7, true);
        assert!(state.session.as_ref().unwrap().had_focus);
    }
    assert_eq!(TAKES.get(), 0, "not taken on the UI thread");
    // The focus did not come (the test's `GetFocus` says none): the watch sets it.
    overlay.state.borrow_mut().repair_focus();
    assert_eq!(FOCUS_SETS.get(), 1);
    // It came: nothing to do.
    overlay.state.borrow_mut().focus_now = || FRONT.get();
    overlay.state.borrow_mut().repair_focus();
    assert_eq!(FOCUS_SETS.get(), 1);
}
