//! Hidden overlays: the warm-up, the show's steps and the desktop's foreground.

use super::*;
use snip_render::MarksSet;

/// Keep the graphics device across a table of cases. Each gets its own hidden windows,
/// foreground jobs and session, even after a case that cancels a pending job.
fn overlay_cases(bounds: Rect) -> impl Fn(bool) -> (Overlay, Layout) {
    let layout = single_monitor(bounds);
    let renderer = Rc::new(Renderer::new(Backend::Hardware).unwrap());
    move |animations| {
        let overlay = Overlay::prepare_on(&layout, Rc::clone(&renderer)).unwrap();
        hide_from_the_desktop(&mut overlay.state.borrow_mut(), animations);
        (overlay, layout.clone())
    }
}

/// The warm-up only makes a show's queries: no window is shown, placed or
/// cloaked (a warm show broke other programs' pop-ups), and a capture shows as usual
/// afterwards.
#[test]
fn the_warm_up_shows_no_window() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    let hwnd = overlay.state.borrow().windows[0].hwnd;
    PLACED.with(|p| p.borrow_mut().clear());
    overlay.warm_up();
    assert!(PLACED.with(|p| p.borrow().is_empty()));
    // SAFETY: a plain query on our own window.
    assert!(!unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd) }.as_bool());
    assert!(!cloaked(hwnd));
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    assert!(overlay.is_open());
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[track_caller]
fn checked_show_steps(overlay: &Overlay) -> ShowSteps {
    let s = overlay.show_steps().unwrap();
    let parts = s.setup_ms
        + s.show_windows_ms
        + s.take_foreground_ms
        + s.paint_ms
        + s.present_ms
        + s.bars_ms;
    assert!(
        s.present_ms > 0.0,
        "the first visible frame presented: {s:?}"
    );
    assert!(parts <= s.total_ms + 1e-6, "{s:?}");
    s
}

/// The first frame paints the frozen surface and the marks once each. The recorded
/// paint steps must fit within that frame's timing.
#[test]
fn a_show_records_its_steps() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    assert!(overlay.show_steps().is_none());
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert!(w.picture.is_surface());
        assert!(w.picture_shown && w.marks.presented.is_some());
        assert_eq!(w.picture_paints, 1);
        assert_eq!(state.paints, 2, "the picture and the marks, once each");
    }
    let s = checked_show_steps(&overlay);
    // The paint's own parts, within it: the marks' frame was painted.
    let p = s.parts;
    assert!(p.draw_ms > 0.0, "{s:?}");
    let paint_parts = p.entrance_ms
        + p.outcome_ms
        + p.prepare_ms
        + p.begin_ms
        + p.draw_ms
        + p.finish_ms
        + p.mark_ms
        + p.layers_ms
        + p.commit_ms
        + p.tail_ms;
    assert!(p.fade_ms <= p.layers_ms + 1e-6, "{s:?}");
    assert!(paint_parts <= s.paint_ms + 1e-6, "{s:?}");
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

thread_local! {
    /// A frame's drawing was waited for (painted) since the last show began.
    static DRAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether a frame had been painted when the foreground was taken.
    static DRAWN_AT_SWITCH: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn drawn_noted(t: &mut Target) -> bool {
    DRAWN.with(|d| d.set(true));
    let limit = Duration::from_secs(10);
    t.wait_for_drawn(limit)
        .unwrap_or_else(|| t.wait_for_gpu(limit))
}

fn switch_noted(_: isize) -> bool {
    DRAWN_AT_SWITCH.with(|s| s.set(Some(DRAWN.with(std::cell::Cell::get))));
    true
}

/// A focused open whose first frame comes early shows its window without activation, as
/// every other window, so the foreground switch comes after that frame; a frame after the
/// switch (a shell surface in front, a deferred show) activates
/// it inside the show as before.
#[test]
fn a_focused_open_with_an_early_frame_shows_its_window_without_activation() {
    let activates = |focus, early| {
        let flags = show_flags(focus, early);
        assert!(has(flags, SWP_SHOWWINDOW));
        !has(flags, SWP_NOACTIVATE)
    };
    assert!(!activates(true, true));
    assert!(activates(true, false));
    assert!(!activates(false, true));
    assert!(!activates(false, false));
}

/// P1: `SetCursor` runs while the overlay windows are still hidden and before the helper
/// foreground switch is enqueued, never after. That keeps the UI thread from contending with
/// `AttachThreadInput`/`SetForegroundWindow` on the helper thread and avoids synchronous
/// display-driver cursor updates once the overlay takes `gpqCursor`.
#[test]
fn set_cursor_runs_before_foreground_helper_and_never_after() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Step {
        SetCursor,
        FrameDrawn,
        ForegroundHelper,
    }
    thread_local! {
        static EVENTS: RefCell<Vec<Step>> = const { RefCell::new(Vec::new()) };
    }
    fn note_cursor(_: HCURSOR) {
        EVENTS.with(|e| e.borrow_mut().push(Step::SetCursor));
    }
    fn note_drawn(t: &mut Target) -> bool {
        EVENTS.with(|e| e.borrow_mut().push(Step::FrameDrawn));
        let limit = Duration::from_secs(10);
        t.wait_for_drawn(limit)
            .unwrap_or_else(|| t.wait_for_gpu(limit))
    }
    fn note_helper(_: snip_win::ForegroundRequest) -> bool {
        EVENTS.with(|e| e.borrow_mut().push(Step::ForegroundHelper));
        true
    }
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    {
        let mut state = overlay.state.borrow_mut();
        state.pointer_now = || Some(Point { x: 100, y: 100 });
        state.apply_system_cursor = note_cursor;
        state.frame_drawn = note_drawn;
        state.take_foreground_on_helper = note_helper;
    }
    EVENTS.with(|e| e.borrow_mut().clear());
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    let events = EVENTS.with(|e| e.borrow().clone());
    assert_eq!(
        events,
        vec![Step::SetCursor, Step::FrameDrawn, Step::ForegroundHelper],
        "SetCursor must prime the thread cursor before Frame 1 and before the helper switch: {events:?}"
    );
    assert_eq!(overlay.state.borrow().cursor_set.get(), Some(Shape::Cross));
    assert_eq!(
        overlay.state.borrow().shown_pointer,
        Some(Some(Shape::Cross))
    );
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

/// The switch after an early frame goes to the helper thread: the watch leaves the overlay
/// as it is until the answer, which finishes the switch on the UI thread (an older show's
/// answer does nothing). A session that ended first gives the foreground back to the
/// program it opened over; once the next session has shown, that answer does nothing and
/// the watch no longer waits for it.
#[test]
fn the_helper_threads_foreground_switch_is_finished_by_its_answer() {
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static HANDED: Cell<Option<usize>> = const { Cell::new(None) };
        static TAKEN: Cell<usize> = const { Cell::new(0) };
        static RESTORED: Cell<isize> = const { Cell::new(0) };
    }
    fn hand(req: snip_win::ForegroundRequest) -> bool {
        assert_eq!(req.msg, WM_OVERLAY_FOREGROUND);
        HANDED.set(Some(req.wparam));
        true
    }
    fn take(hwnd: isize) -> bool {
        TAKEN.set(TAKEN.get() + 1);
        FG.set(hwnd);
        true
    }
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    {
        let mut state = overlay.state.borrow_mut();
        state.take_foreground_on_helper = hand;
        state.take_foreground = take;
        state.foreground = || FG.get();
        state.restore_foreground = |hwnd| {
            RESTORED.set(hwnd);
            FG.set(hwnd);
        };
    }
    let hwnd = overlay.state.borrow().windows[0].hwnd.0 as isize;
    for ends_first in [false, true] {
        FG.set(GAME);
        TAKEN.set(0);
        RESTORED.set(0);
        show_grey(&mut overlay, &layout, Mode::Rectangle, true);
        let generation = HANDED.take().expect("handed to the helper");
        let steps = overlay.show_steps().unwrap();
        assert_eq!(
            (steps.activated_in_show, steps.foreground_on_helper),
            (false, true),
            "the log tells a hand-off from an activation"
        );
        let mut state = overlay.state.borrow_mut();
        assert_eq!(
            TAKEN.get(),
            0,
            "not taken on the UI thread before the answer"
        );
        state.focus_moved(GAME, true);
        let s = state.session.as_ref().unwrap();
        assert_eq!((s.activation, s.had_focus), (Activation::Focused, false));
        if ends_first {
            state.close();
            FG.set(hwnd);
            state.on_foreground_done(generation, true);
            assert_eq!((TAKEN.get(), RESTORED.get()), (0, GAME));
        } else {
            state.on_foreground_done(generation.wrapping_add(1), true);
            assert_eq!(TAKEN.get(), 0, "an older show's answer");
            assert!(!state.session.as_ref().unwrap().had_focus);
            FG.set(hwnd);
            state.on_foreground_done(generation, true);
            assert_eq!(
                TAKEN.get(),
                0,
                "never falls back to UI-thread take_foreground"
            );
            assert!(state.session.as_ref().unwrap().had_focus);
            state.close();
        }
        drop(state);
        settle_frames(&mut overlay);
    }
    // Session 1's answer comes after session 2 has shown, here without the helper (it could
    // not be handed over, or it may be unfocused over a full-screen game): nothing is taken
    // for session 1's window.
    FG.set(GAME);
    TAKEN.set(0);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    let stale = HANDED.take().expect("handed to the helper");
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().take_foreground_on_helper = |_| false;
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    assert!(!overlay.show_steps().unwrap().foreground_on_helper);
    let mut state = overlay.state.borrow_mut();
    assert!(
        state.foreground_pending.is_none(),
        "the watch does not wait"
    );
    TAKEN.set(0);
    state.on_foreground_done(stale, true);
    assert_eq!(TAKEN.get(), 0, "session 1's late answer");
    state.close();
    drop(state);
    settle_frames(&mut overlay);
}

/// When the helper thread fails to take foreground (e.g. a busy game refused `SetForegroundWindow`),
/// `on_foreground_done` never falls back to `take_foreground` (`AttachThreadInput`) on the UI
/// thread: it retries on the helper thread, frees the cursor clip once a retry puts the overlay
/// in front, and gives up cleanly without calling `take_foreground` if retries are exhausted.
#[test]
fn on_foreground_done_retries_on_helper_and_never_calls_take_foreground_on_ui_thread() {
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static HANDED: Cell<Vec<usize>> = const { Cell::new(Vec::new()) };
        static TAKEN: Cell<usize> = const { Cell::new(0) };
        static CLIP_FREED: Cell<usize> = const { Cell::new(0) };
    }
    fn hand(req: snip_win::ForegroundRequest) -> bool {
        assert_eq!(req.msg, WM_OVERLAY_FOREGROUND);
        HANDED.with(|h| {
            let mut v = h.take();
            v.push(req.wparam);
            h.set(v);
        });
        true
    }
    fn take(_: isize) -> bool {
        TAKEN.set(TAKEN.get() + 1);
        true
    }
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    {
        let mut state = overlay.state.borrow_mut();
        state.take_foreground_on_helper = hand;
        state.take_foreground = take;
        state.foreground = || FG.get();
        state.free_clip = || CLIP_FREED.set(CLIP_FREED.get() + 1);
    }
    let hwnd = overlay.state.borrow().windows[0].hwnd.0 as isize;

    // 1. Helper fails once, retries off the UI thread, and succeeds on the retry.
    FG.set(GAME);
    HANDED.set(Vec::new());
    TAKEN.set(0);
    CLIP_FREED.set(0);
    overlay.set_full_screen_open_check(Some((GAME, true)));
    overlay.set_full_screen_game(Some(Some(rect(0, 0, 640, 360))));
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    let gen1 = HANDED.with(|h| h.take()).pop().expect("initial hand-off");
    {
        let mut state = overlay.state.borrow_mut();
        state.on_foreground_done(gen1, false);
        assert_eq!(
            TAKEN.get(),
            0,
            "UI thread must never call take_foreground when helper reports set=false"
        );
        assert_eq!(CLIP_FREED.get(), 0, "clip stays untouched until in front");
        assert!(
            state.foreground_pending.is_some(),
            "retry stays pending on the helper thread"
        );
        let gen2 = HANDED.with(|h| h.take()).pop().expect("helper retry");
        assert_ne!(gen2, gen1, "retry uses a fresh generation");
        // Retry brings the overlay to the front.
        FG.set(hwnd);
        state.on_foreground_done(gen2, true);
        assert_eq!(TAKEN.get(), 0, "still never called on UI thread");
        assert_eq!(CLIP_FREED.get(), 1, "cursor clip released once in front");
        assert!(state.session.as_ref().unwrap().had_focus);
        assert!(state.foreground_pending.is_none());
        state.close();
    }
    settle_frames(&mut overlay);

    // 2. Helper fails every attempt: retries stop after FOREGROUND_HELPER_MAX_ATTEMPTS,
    //    `take_foreground` is still never called on the UI thread, and `had_focus` stays false.
    FG.set(GAME);
    HANDED.set(Vec::new());
    TAKEN.set(0);
    CLIP_FREED.set(0);
    overlay.set_full_screen_open_check(Some((GAME, true)));
    overlay.set_full_screen_game(Some(Some(rect(0, 0, 640, 360))));
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    let mut next_gen = HANDED.with(|h| h.take()).pop().expect("initial hand-off");
    let mut attempts = 1usize;
    {
        let mut state = overlay.state.borrow_mut();
        loop {
            state.on_foreground_done(next_gen, false);
            assert_eq!(TAKEN.get(), 0, "never calls take_foreground on UI thread");
            if let Some(g) = HANDED.with(|h| h.take()).pop() {
                next_gen = g;
                attempts += 1;
                assert!(attempts <= 5, "retries must be bounded");
            } else {
                break;
            }
        }
        assert!(attempts >= 2, "at least one helper retry must happen");
        assert!(state.foreground_pending.is_none());
        assert!(!state.session.as_ref().unwrap().had_focus);
        assert_eq!(CLIP_FREED.get(), 0);
        state.close();
    }
    settle_frames(&mut overlay);
}

/// The real foreground window as it may be under load: another one at every look.
fn foreground_switching() -> isize {
    use std::sync::atomic::{AtomicIsize, Ordering};
    static NEXT: AtomicIsize = AtomicIsize::new(0x7000_0000);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A borderless window that covers a monitor and has the focus is taken for a
/// full-screen game, and on a display with a variable refresh rate the refresh then
/// follows the overlay's frames (240 Hz fell to 72 during drags with a 125 Hz mouse). A
/// caption style, which Snipping Tool's own overlay window has too, keeps the display at
/// its rate; the client area is still the whole window, so no frame or caption shows.
#[test]
fn an_overlay_window_has_a_caption_style_and_its_client_area_is_the_whole_window() {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetClientRect, GetWindowRect, WS_CAPTION,
    };
    let (overlay, _layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    let hwnd = overlay.state.borrow().windows[0].hwnd;
    let (mut window, mut client) = (RECT::default(), RECT::default());
    // SAFETY: plain queries on our own window; the rectangles are live locals.
    let style = unsafe {
        GetWindowRect(hwnd, &mut window).unwrap();
        GetClientRect(hwnd, &mut client).unwrap();
        GetWindowLongPtrW(hwnd, GWL_STYLE) as u32
    };
    assert_eq!(
        style & WS_CAPTION.0,
        WS_CAPTION.0,
        "borderless: {style:#010x}"
    );
    assert_eq!(
        (window.right - window.left, window.bottom - window.top),
        (640, 360)
    );
    assert_eq!((client.left, client.top), (0, 0));
    assert_eq!((client.right, client.bottom), (640, 360));
}

/// After a capture, the next Win+Shift+S showed its selection box for
/// a moment before the overlay. A window's marks layer keeps the last frame it showed, the
/// last capture's, and a frame presented while the window is hidden is never shown (flip
/// model): so the marks are held at 0 until a frame of this capture's is presented on the
/// shown window, and are there with that frame, at once.
#[test]
fn the_marks_wait_for_a_frame_presented_on_the_shown_window() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), true);
    overlay.state.borrow_mut().shown_check = |_| false;
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    {
        let state = overlay.state.borrow();
        assert!(state.windows[0].marks.presented.is_some());
        assert_eq!(state.windows[0].stack.marks_set(), MarksSet::Held(0.0));
    }
    // Shown: its next frame brings the marks.
    {
        let mut state = overlay.state.borrow_mut();
        state.shown_check = |_| true;
        state.windows[0].forget_frames();
        state.redraw();
        assert_eq!(state.windows[0].stack.marks_set(), MarksSet::Held(1.0));
    }
    overlay.state.borrow_mut().close();
}

/// The marks never come before the graphics card has drawn their frame: when the wait for it
/// runs out they stay at 0 and the window waits again on its next turns, up to
/// `UNVEIL_TRIES`; then they come anyway, so the bar never stays hidden.
#[test]
fn marks_whose_frame_is_late_wait_on_the_next_turns_then_come_anyway() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), true);
    overlay.state.borrow_mut().shown_check = |_| false;
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    let mut state = overlay.state.borrow_mut();
    state.shown_check = |_| true;
    state.frame_drawn = |_| false;
    state.windows[0].forget_frames();
    for turn in 1..=paint::UNVEIL_TRIES {
        state.redraw();
        let w = &state.windows[0];
        if turn < paint::UNVEIL_TRIES {
            assert_eq!(w.stack.marks_set(), MarksSet::Held(0.0), "turn {turn}");
            assert!(w.veiled && w.stale, "turn {turn}: waits for its next turn");
        } else {
            assert_eq!(w.stack.marks_set(), MarksSet::Held(1.0), "gave up");
            assert!(!w.veiled);
        }
    }
    drop(state);
    overlay.state.borrow_mut().close();
}

#[test]
fn lazy_windows_defers_snapshot_until_window_mode_and_filters_overlay_hwnds() {
    thread_local! {
        static CALLS: Cell<u32> = const { Cell::new(0) };
        static OWN_ID: Cell<u64> = const { Cell::new(0) };
    }
    fn fake_snapshot() -> Vec<WindowInfo> {
        CALLS.set(CALLS.get() + 1);
        vec![
            WindowInfo {
                id: OWN_ID.get(),
                bounds: rect(0, 0, 1280, 720),
                title: "Facet overlay".into(),
            },
            WindowInfo {
                id: 77,
                bounds: rect(100, 100, 500, 400),
                title: "Target app".into(),
            },
        ]
    }

    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let own_hwnd = overlay.state.borrow().windows[0].hwnd.0 as usize as u64;
    CALLS.set(0);
    OWN_ID.set(own_hwnd);
    overlay.state.borrow_mut().snapshot_windows = fake_snapshot;
    overlay.state.borrow_mut().pointer_now = || Some(Point { x: 250, y: 250 });

    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with_lazy_windows(frozen, Mode::Rectangle, false, Activation::Focused)
        .unwrap();
    settle_frames(&mut overlay);
    assert_eq!(
        CALLS.get(),
        0,
        "Rectangle mode with magnetic_edges off must not call window_snapshot on show"
    );
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .windows_deferred
    );

    // Switching to Window mode populates the desktop windows once and excludes our own overlay.
    overlay.state.borrow_mut().activate(ControlId::ModeWindow);
    assert_eq!(CALLS.get(), 1);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(!s.windows_deferred);
        assert_eq!(s.selection.windows().len(), 1);
        assert_eq!(s.selection.windows()[0].id, 77);
        assert_eq!(s.selection.hover_window().map(|w| w.id), Some(77));
    }
    overlay.state.borrow_mut().close();
}

#[test]
fn system_look_cache_populates_on_show_and_invalidates_on_system_broadcasts() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    let hwnd = overlay.state.borrow().windows[0].hwnd;
    assert!(overlay.state.borrow().system_look.is_none());

    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    assert!(overlay.state.borrow().system_look.is_some());

    for msg in [
        WM_SETTINGCHANGE,
        WM_DWMCOLORIZATIONCOLORCHANGED,
        WM_THEMECHANGED,
        WM_POWERBROADCAST,
    ] {
        overlay.state.borrow_mut().system_look = Some(SystemLook {
            dark: true,
            accent: [0, 0, 0, 255],
            transparency_effects: true,
            energy_saver: false,
            animations: true,
            hover_time: Duration::from_millis(400),
        });
        overlay
            .state
            .borrow_mut()
            .handle(hwnd, msg, WPARAM(0), LPARAM(0));
        assert!(
            overlay.state.borrow().system_look.is_none(),
            "message 0x{msg:x} must invalidate cached SystemLook"
        );
    }
    overlay.state.borrow_mut().close();
}

#[test]
fn opening_in_dark_vs_light_applies_matching_theme_dim() {
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, false);

    // Open in dark mode: 0.48 center dim, dark vignette surface active.
    overlay.state.borrow_mut().system_look = Some(SystemLook {
        dark: true,
        accent: [0xFF, 0xC2, 0x4C, 0xFF],
        transparency_effects: true,
        energy_saver: false,
        animations: false,
        hover_time: Duration::from_millis(400),
    });
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    settle_frames(&mut overlay);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(s.dark);
        // Already on dark vignette surface: set_dim_theme(true) is a no-op (Ok(false)).
        assert!(!state.windows[0].stack.set_dim_theme(true).unwrap());
    }
    overlay.state.borrow_mut().close();

    // Reopen in light mode: 0.54 center dim, light vignette surface active.
    overlay.state.borrow_mut().system_look = Some(SystemLook {
        dark: false,
        accent: [0xB8, 0x5F, 0x00, 0xFF],
        transparency_effects: true,
        energy_saver: false,
        animations: false,
        hover_time: Duration::from_millis(400),
    });
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    settle_frames(&mut overlay);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(!s.dark);
        assert!(!state.windows[0].stack.set_dim_theme(false).unwrap());
    }

    // Live theme flip back to dark while open switches Layers and repaints cleanly.
    overlay.state.borrow_mut().refresh_theme(true, false);
    settle_frames(&mut overlay);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(s.dark);
        assert!(!state.windows[0].stack.set_dim_theme(true).unwrap());
    }
    overlay.state.borrow_mut().close();
}

/// After a monitor or device change the windows are made again ahead of the show
/// ([`Overlay::ready_windows`]), so what Core lends before it (the pins' chromes, the toast,
/// the card) goes to the windows that show, which the show then keeps.
#[test]
fn windows_made_ahead_for_a_new_layout_are_the_ones_that_show() {
    let (mut overlay, _) = hidden_overlay(rect(0, 0, 640, 360), false);
    let new = Layout::new(vec![Monitor {
        id: MonitorId(1),
        bounds: rect(0, 0, 800, 600),
        scale_percent: 100,
        hdr: false,
    }])
    .unwrap();
    assert!(
        overlay.windows_for(&new).is_empty(),
        "the old windows don't fit"
    );
    overlay.ready_windows(&new).unwrap();
    let owners = overlay.windows_for(&new);
    assert_eq!(owners.len(), 1);
    assert_eq!(owners[0].1, rect(0, 0, 800, 600));
    let frozen = grey_frozen(&mut overlay, &new);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    assert!(overlay.is_open());
    assert_eq!(
        overlay.windows_for(&new),
        owners,
        "not made again by the show"
    );
    overlay.state.borrow_mut().close();
}

/// Window mode's look at what frameless popups show ends after the show (off the open's
/// path): the popup it narrows is narrowed in the selection, and the pointer in its clear
/// margin now finds the window under it.
#[test]
fn popups_narrowed_after_the_show_are_hovered_by_what_they_show() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let windows = vec![
        WindowInfo {
            id: 7,
            bounds: rect(100, 100, 600, 600),
            title: "Flyout".into(),
        },
        WindowInfo {
            id: 8,
            bounds: rect(0, 0, 1280, 720),
            title: "Under".into(),
        },
    ];
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay.show(frozen, windows, Mode::Window, false).unwrap();
    let hovered = |o: &Overlay| {
        let state = o.state.borrow();
        let s = state.session.as_ref().unwrap();
        s.selection.hover_window().map(|w| w.id)
    };
    let (tx, rx) = std::sync::mpsc::channel();
    {
        let mut state = overlay.state.borrow_mut();
        let s = state.session.as_mut().unwrap();
        s.selection
            .on_pointer(Pointer::Move(Point { x: 150, y: 150 }));
        s.hug = Some(rx);
    }
    assert_eq!(hovered(&overlay), Some(7));
    tx.send(hug::PopupLook {
        narrowed: snip_capture::Hugged(vec![(7, rect(200, 200, 500, 500))]),
        trees: Vec::new(),
    })
    .unwrap();
    overlay.state.borrow_mut().take_hug();
    assert_eq!(hovered(&overlay), Some(8), "the pointer is in the margin");
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .hug
            .is_none()
    );
    overlay.state.borrow_mut().close();
}

/// The overlay's root `picture` surface uses `DXGI_ALPHA_MODE_IGNORE` (opaque) so DWM can
/// occlude a borderless full-screen VRR/MPO game swap chain underneath, while `marks` stays
/// a premultiplied flip-sequential composition swap chain (verified from `GetDesc1`).
#[test]
fn overlay_picture_surface_is_opaque_and_marks_stays_premultiplied() {
    let (overlay, _) = hidden_overlay(rect(0, 0, 640, 360), false);
    let mut state = overlay.state.borrow_mut();
    let w = &mut state.windows[0];
    assert!(
        w.picture.is_opaque_surface(),
        "picture must be opaque for DWM occlusion"
    );
    assert_eq!(
        w.picture.swap_chain_alpha_mode(),
        None,
        "picture is a DirectComposition surface, not a swap chain"
    );
    assert!(
        !w.marks.target.is_opaque_surface(),
        "marks must not be an opaque surface"
    );
    assert_eq!(
        w.marks.target.swap_chain_alpha_mode(),
        Some("premultiplied"),
        "marks swap-chain descriptor must keep DXGI_ALPHA_MODE_PREMULTIPLIED"
    );
    assert!(
        w.marks.target.can_present_parts(),
        "marks must remain flip-sequential"
    );
    // Drawing into the surface binds D2D1_ALPHA_MODE_IGNORE. Direct2D rejects a
    // mismatched underlying surface alpha mode here.
    let p = w
        .picture
        .begin()
        .expect("opaque surface accepts D2D1_ALPHA_MODE_IGNORE");
    p.finish().unwrap();
}

#[test]
fn foreground_helper_token_is_cancelled_on_exit_downgrade_and_hwnd_reuse() {
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static LAST_REQ: RefCell<Option<snip_win::ForegroundRequest>> = const { RefCell::new(None) };
    }
    fn hand(req: snip_win::ForegroundRequest) -> bool {
        LAST_REQ.with(|r| *r.borrow_mut() = Some(req));
        true
    }
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    {
        let mut state = overlay.state.borrow_mut();
        state.take_foreground_on_helper = hand;
        state.foreground = || FG.get();
        state.full_screen_check = || Some(GAME);
    }

    // 1. Exit cancels the in-flight helper token immediately.
    FG.set(GAME);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    let req1 = LAST_REQ.with(|r| r.borrow_mut().take()).expect("queued");
    assert_eq!(req1.expected_foreground, GAME);
    assert!(req1.token.is_live());
    overlay.state.borrow_mut().close();
    assert!(
        !req1.token.is_live(),
        "exit must cancel queued/pending foreground helper retries"
    );
    settle_frames(&mut overlay);

    // 2. Downgrade to unfocused cancels the in-flight helper token immediately.
    FG.set(GAME);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    let req2 = LAST_REQ.with(|r| r.borrow_mut().take()).expect("queued");
    assert!(req2.token.is_live());
    overlay.state.borrow_mut().fallback_to_unfocused();
    assert!(
        !req2.token.is_live(),
        "downgrade to unfocused must cancel pending foreground helper retries"
    );
    assert!(overlay.state.borrow().foreground_pending.is_none());
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);

    // 3. Reusing the same HWND for a new unfocused session cancels any prior token and
    //    clears `foreground_pending` so a stale reply cannot act on the reused HWND.
    FG.set(GAME);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    let hwnd1 = overlay.state.borrow().windows[0].hwnd;
    let req3 = LAST_REQ.with(|r| r.borrow_mut().take()).expect("queued");
    assert!(req3.token.is_live());
    // Also take a fresh token right before reopening to prove `State::show` itself cancels
    // on HWND reuse (not only `end_session`).
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
    let pre_reuse_token = overlay.state.borrow().foreground_gate.next_token();
    assert!(pre_reuse_token.is_live());
    let frozen2 = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with(
            frozen2,
            Vec::new(),
            Mode::Rectangle,
            true,
            Activation::Unfocused,
        )
        .unwrap();
    assert_eq!(
        overlay.state.borrow().windows[0].hwnd,
        hwnd1,
        "same HWND reused"
    );
    assert!(!req3.token.is_live());
    assert!(
        !pre_reuse_token.is_live(),
        "HWND reuse for a new session must cancel any prior foreground helper token"
    );
    assert!(overlay.state.borrow().foreground_pending.is_none());
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[test]
fn failed_helper_enqueue_over_game_never_attaches_on_ui_thread_and_keeps_esc_usable() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static TAKEN: Cell<usize> = const { Cell::new(0) };
        static CLIP_FREED: Cell<usize> = const { Cell::new(0) };
    }
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    let activations: Rc<RefCell<Vec<Activation>>> = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&activations);
    overlay.set_on_activation_change(move |a| log.borrow_mut().push(a));
    {
        let mut state = overlay.state.borrow_mut();
        state.take_foreground_on_helper = |_| false;
        state.take_foreground = |_| {
            TAKEN.set(TAKEN.get() + 1);
            true
        };
        state.foreground = || FG.get();
        state.full_screen_check = || Some(GAME);
        state.free_clip = || CLIP_FREED.set(CLIP_FREED.get() + 1);
    }
    FG.set(GAME);
    TAKEN.set(0);
    CLIP_FREED.set(0);

    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    assert_eq!(
        TAKEN.get(),
        0,
        "failed helper enqueue over a game must never call take_foreground on the UI thread"
    );
    assert_eq!(
        CLIP_FREED.get(),
        0,
        "cursor clip must stay untouched when foreground ownership was not confirmed"
    );
    assert_eq!(
        overlay.activation(),
        Some(Activation::Unfocused),
        "failed enqueue over a game must downgrade to unfocused so hook keys route Esc"
    );
    assert!(
        activations.borrow().contains(&Activation::Unfocused),
        "Core must be notified so the keyboard hook forwards Esc immediately"
    );
    overlay.on_hook_key(hooked_key(VK_ESCAPE.0, NO_MODS));
    assert!(!overlay.is_open(), "Esc via hook must close cleanly");
    settle_frames(&mut overlay);
}

#[test]
fn trapped_pointer_after_exhausted_show_retries_uses_helper_and_preserves_refusals() {
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
        static TAKEN: Cell<usize> = const { Cell::new(0) };
        static CLIP_FREED: Cell<usize> = const { Cell::new(0) };
    }
    fn hand(req: snip_win::ForegroundRequest) -> bool {
        REQS.with(|q| q.borrow_mut().push(req));
        true
    }
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.take_foreground_on_helper = hand;
        state.take_foreground = |_| {
            TAKEN.set(TAKEN.get() + 1);
            true
        };
        state.foreground = || FG.get();
        state.full_screen_check = || Some(GAME);
        state.free_clip = || CLIP_FREED.set(CLIP_FREED.get() + 1);
    }
    FG.set(GAME);
    REQS.with(|q| q.borrow_mut().clear());
    TAKEN.set(0);
    CLIP_FREED.set(0);

    show_grey(&mut overlay, &layout, Mode::Rectangle, false);

    // Exhaust all initial show retries on the helper thread.
    while let Some(req) = REQS.with(|q| q.borrow_mut().pop()) {
        overlay
            .state
            .borrow_mut()
            .on_foreground_done(req.wparam, false);
    }
    assert_eq!(
        TAKEN.get(),
        0,
        "show exhaustion must never attach on UI thread"
    );
    assert_eq!(
        CLIP_FREED.get(),
        0,
        "clip untouched while game holds foreground"
    );
    assert_eq!(
        overlay.activation(),
        Some(Activation::Unfocused),
        "exhausted show retries over game must fall back to unfocused hook routing"
    );

    // Trapped pointer triggers cursor-trap breakout -> must route through the helper, never
    // synchronous take_foreground on the UI thread.
    let t0 = Instant::now();
    let center = Point { x: 640, y: 360 };
    for i in 0..5 {
        overlay.state.borrow_mut().on_cursor_trap_raw_delta(
            12,
            0,
            center,
            t0 + Duration::from_millis(i * 20),
        );
    }
    assert_eq!(
        TAKEN.get(),
        0,
        "trapped pointer promotion must never call take_foreground on the UI thread"
    );
    assert_eq!(CLIP_FREED.get(), 0, "clip stays untouched before ownership");
    assert!(
        REQS.with(|q| !q.borrow().is_empty()),
        "promotion must be queued on the helper thread"
    );

    // Exhaust promotion retries through the real helper worker (confirming GAME owned
    // foreground throughout with nothing foreign seen) -> must never call take_foreground or
    // free_clip, and must preserve the screenshot refusal action (instant monitor capture).
    while let Some(req) = REQS.with(|q| q.borrow_mut().pop()) {
        let mut ops = RefusingForeground::game();
        let (set, post) = snip_win::run_foreground_helper_for_test(&req, &mut ops);
        assert!(!set && post);
        overlay
            .state
            .borrow_mut()
            .on_foreground_done(req.wparam, set);
    }
    assert_eq!(TAKEN.get(), 0);
    assert_eq!(CLIP_FREED.get(), 0);
    assert!(
        !overlay.is_open(),
        "refused screenshot promotion captures at once"
    );
    let (result, _) = overlay
        .take_result()
        .expect("screenshot refusal must still deliver Copy result");
    assert!(matches!(
        result,
        OverlayResult::Copy(Region::Rect(r), None) if r == bounds
    ));
    settle_frames(&mut overlay);
}

#[test]
fn cancelled_helper_reply_after_downgrade_or_hwnd_reuse_repairs_stray_focus() {
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static SYNC_RESTORED: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
        static HELPER_RESTORED: RefCell<Vec<snip_win::RestoreForegroundRequest>> = const { RefCell::new(Vec::new()) };
        static REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    fn queue(req: snip_win::ForegroundRequest) -> bool {
        REQS.with(|q| q.borrow_mut().push(req));
        true
    }
    fn queue_restore(req: snip_win::RestoreForegroundRequest) -> bool {
        FG.set(req.target);
        HELPER_RESTORED.with(|r| r.borrow_mut().push(req));
        true
    }
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.take_foreground_on_helper = queue;
        state.foreground = || FG.get();
        state.full_screen_check = || Some(GAME);
        state.restore_foreground = |hwnd| {
            SYNC_RESTORED.with(|r| r.borrow_mut().push(hwnd));
            FG.set(hwnd);
        };
        state.restore_foreground_on_helper = queue_restore;
    }

    // 1. Downgrade while helper was already inside SetForegroundWindow -> reply repairs focus via helper.
    FG.set(GAME);
    SYNC_RESTORED.with(|r| r.borrow_mut().clear());
    HELPER_RESTORED.with(|r| r.borrow_mut().clear());
    REQS.with(|q| q.borrow_mut().clear());
    overlay.set_full_screen_game(Some(Some(bounds)));
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    let req1 = REQS.with(|q| q.borrow_mut().pop()).expect("queued");
    overlay.state.borrow_mut().fallback_to_unfocused();
    // Simulate the already-in-flight SetForegroundWindow landing on our unfocused overlay.
    FG.set(req1.hwnd);
    overlay
        .state
        .borrow_mut()
        .on_foreground_done(req1.wparam, true);
    assert!(
        SYNC_RESTORED.with(|r| r.borrow().is_empty()),
        "game restore must run on the guarded helper, never synchronously on the UI thread"
    );
    assert_eq!(
        HELPER_RESTORED.with(|r| r.borrow().iter().map(|x| x.target).collect::<Vec<_>>()),
        vec![GAME],
        "late reply after downgrade must not be discarded; it must restore GAME via helper"
    );
    assert_eq!(FG.get(), GAME);
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);

    // 2. HWND reuse for a new Unfocused session while prior session's switch landed -> reply repairs focus.
    FG.set(GAME);
    SYNC_RESTORED.with(|r| r.borrow_mut().clear());
    HELPER_RESTORED.with(|r| r.borrow_mut().clear());
    REQS.with(|q| q.borrow_mut().clear());
    overlay.set_full_screen_game(Some(Some(bounds)));
    let frozen1 = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen1, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    let req2 = REQS.with(|q| q.borrow_mut().pop()).expect("queued");
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
    overlay.set_full_screen_game(Some(Some(bounds)));
    let frozen2 = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with(
            frozen2,
            Vec::new(),
            Mode::Rectangle,
            false,
            Activation::Unfocused,
        )
        .unwrap();
    FG.set(req2.hwnd);
    overlay
        .state
        .borrow_mut()
        .on_foreground_done(req2.wparam, true);
    assert!(SYNC_RESTORED.with(|r| r.borrow().is_empty()));
    assert_eq!(
        HELPER_RESTORED.with(|r| r.borrow().iter().map(|x| x.target).collect::<Vec<_>>()),
        vec![GAME],
        "late reply after HWND reuse must repair stray focus on the unfocused overlay"
    );
    assert_eq!(FG.get(), GAME);
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[test]
fn esc_closes_overlay_during_pending_game_acquisition_and_across_reply_transition() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    fn queue(req: snip_win::ForegroundRequest) -> bool {
        REQS.with(|q| q.borrow_mut().push(req));
        true
    }
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.take_foreground_on_helper = queue;
        state.foreground = || FG.get();
        state.full_screen_check = || Some(GAME);
    }

    // 1. Esc pressed while initial game acquisition is still pending.
    FG.set(GAME);
    REQS.with(|q| q.borrow_mut().clear());
    overlay.set_full_screen_game(Some(Some(bounds)));
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    let req1 = REQS.with(|q| q.borrow_mut().pop()).expect("queued");
    overlay.on_hook_key(hooked_key(VK_ESCAPE.0, NO_MODS));
    assert!(
        !overlay.is_open(),
        "hook Esc during pending game acquisition must close the overlay"
    );
    assert!(!req1.token.is_live());
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Cancelled, _))
    ));
    settle_frames(&mut overlay);

    // 2. Esc was routed by hook while pending, then reply arrives first, then queued Esc runs.
    FG.set(GAME);
    REQS.with(|q| q.borrow_mut().clear());
    overlay.set_full_screen_game(Some(Some(bounds)));
    let frozen2 = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen2, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    let req2 = REQS.with(|q| q.borrow_mut().pop()).expect("queued");
    FG.set(req2.hwnd);
    overlay
        .state
        .borrow_mut()
        .on_foreground_done(req2.wparam, true);
    assert_eq!(overlay.activation(), Some(Activation::Focused));
    assert!(overlay.state.borrow().session.as_ref().unwrap().had_focus);
    // Queued hook Esc arrives immediately across the reply transition: must still close!
    overlay.on_hook_key(hooked_key(VK_ESCAPE.0, NO_MODS));
    assert!(
        !overlay.is_open(),
        "hook Esc queued across the reply transition must still close the overlay"
    );
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Cancelled, _))
    ));
    settle_frames(&mut overlay);
}

fn start_cooldown_drag(overlay: &Overlay) -> windows::Win32::Foundation::HANDLE {
    let waitable = overlay.state.borrow().windows[0]
        .pacer()
        .frame_waitable()
        .expect("paced overlay marks target has waitable handle");
    let freq = crate::vblank_guard::qpc_freq();
    {
        let mut state = overlay.state.borrow_mut();
        // Set a generous 500 ms nominal period (2 Hz) so the test stays deterministic even
        // under heavy parallel CPU load while verifying sub-period moves are held.
        state.windows[0].vblank.set_rate(Some(2.0), freq);
        state.windows[0].signal_taken = false;
        state.windows[0].latch = None;
        // Start a selection drag.
        state.latch = LatchTimer::new();
        state.on_down(Point { x: 100, y: 100 });
        // Clear any cooldown armed if `settle_frames` took > 625 ms under parallel test load,
        // and backdate last present well past 1.25 * 500 ms = 625 ms so Move 1 takes Present(0).
        state.windows[0].immediate_cooldown_until = None;
        state.windows[0].latch = None;
        state.windows[0].presented_at = Some(Instant::now() - Duration::from_millis(800));
    }
    waitable
}

const SHELL_HWND: isize = 0x500;

/// Start has just disappeared, with the shell timer still running.
fn dismissing_start(overlay: &mut Overlay, layout: &Layout) -> HWND {
    show_grey_rectangle(overlay, layout, false, Activation::Unfocused);
    let target = overlay.state.borrow().windows[0].hwnd;
    {
        let mut state = overlay.state.borrow_mut();
        let s = state.session.as_mut().unwrap();
        s.shown_over = SHELL_HWND;
        s.stage = Stage::Before;
        s.post_show_pending = true;
        s.shell = ShellCheck::Running(ShellDismiss {
            surface: snip_win::ShellSurface::Start,
            target: target.0 as isize,
            started: Instant::now() - Duration::from_millis(30),
            escapes: 1,
            last_escape: Some(Instant::now() - Duration::from_millis(20)),
            focus_tries: 0,
            last_try: None,
            gone: Some(Instant::now() - Duration::from_millis(10)),
        });
    }
    target
}

#[test]
fn shell_dismissal_finishes_immediately_when_start_closes_back_to_game() {
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
    }
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let activations: Rc<RefCell<Vec<Activation>>> = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&activations);
    overlay.set_on_activation_change(move |a| log.borrow_mut().push(a));
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || FG.get();
        state.full_screen_check = || (FG.get() == GAME).then_some(GAME);
    }
    FG.set(SHELL_HWND);
    let target = dismissing_start(&mut overlay, &layout);

    // Start closes back to Deadlock (a full-screen game).
    FG.set(GAME);
    overlay.state.borrow_mut().on_shell_timer(target);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_eq!(
            s.shell,
            ShellCheck::Idle,
            "shell dismissal must finish on first game detection instead of holding for 2 s"
        );
        assert!(
            !matches!(s.stage, Stage::Before),
            "entrance must start immediately instead of waiting for 2 s give-up"
        );
        assert!(!s.post_show_pending);
        assert_eq!(s.activation, Activation::Unfocused);
        assert_eq!(s.shown_over, GAME);
    }

    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[test]
fn esc_and_immediate_hide_over_game_restore_on_helper_not_ui_thread() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static SYNC_RESTORES: Cell<usize> = const { Cell::new(0) };
        static HELPER_RESTORES: RefCell<Vec<snip_win::RestoreForegroundRequest>> = const { RefCell::new(Vec::new()) };
        static TAKE_REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || FG.get();
        state.full_screen_check = || Some(GAME);
        state.take_foreground_on_helper = |req| {
            TAKE_REQS.with(|q| q.borrow_mut().push(req));
            true
        };
        state.restore_foreground = |_| SYNC_RESTORES.set(SYNC_RESTORES.get() + 1);
        state.restore_foreground_on_helper = |req| {
            HELPER_RESTORES.with(|q| q.borrow_mut().push(req));
            true
        };
    }

    // 1. Esc cancel over a full-screen game restores via guarded helper (allow_none=false), never synchronously.
    FG.set(GAME);
    SYNC_RESTORES.set(0);
    HELPER_RESTORES.with(|q| q.borrow_mut().clear());
    TAKE_REQS.with(|q| q.borrow_mut().clear());
    overlay.set_full_screen_game(Some(Some(bounds)));
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    let req = TAKE_REQS.with(|q| q.borrow_mut().pop()).expect("queued");
    FG.set(req.hwnd);
    overlay
        .state
        .borrow_mut()
        .on_foreground_done(req.wparam, true);
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert_eq!(
        SYNC_RESTORES.get(),
        0,
        "Esc over a full-screen game must never call synchronous SetForegroundWindow on the UI thread"
    );
    let restore1 = HELPER_RESTORES
        .with(|q| q.borrow_mut().pop())
        .expect("Esc over game must queue restore on guarded helper");
    assert_eq!(restore1.target, GAME);
    assert!(restore1.expected_ours.contains(&req.hwnd));
    assert!(restore1.allow_none_until.is_none());
    assert!(restore1.token.is_live());
    overlay.end_exit();

    // 2. Immediate hide (`close()`) over a full-screen game also restores on helper (with a
    //    bounded `allow_none_until` window), and opening a new capture cancels the queued
    //    restore token so it can never steal focus.
    FG.set(GAME);
    SYNC_RESTORES.set(0);
    HELPER_RESTORES.with(|q| q.borrow_mut().clear());
    TAKE_REQS.with(|q| q.borrow_mut().clear());
    overlay.set_full_screen_game(Some(Some(bounds)));
    let frozen2 = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen2, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    let req2 = TAKE_REQS.with(|q| q.borrow_mut().pop()).expect("queued");
    FG.set(req2.hwnd);
    overlay
        .state
        .borrow_mut()
        .on_foreground_done(req2.wparam, true);
    overlay.state.borrow_mut().close();
    assert_eq!(
        SYNC_RESTORES.get(),
        0,
        "immediate hide over a full-screen game must never restore synchronously on the UI thread"
    );
    let restore2 = HELPER_RESTORES
        .with(|q| q.borrow_mut().pop())
        .expect("immediate hide over game must queue restore on guarded helper");
    assert_eq!(restore2.target, GAME);
    assert!(restore2.allow_none_until.is_some());
    assert!(restore2.token.is_live());

    // Starting a new capture cancels any previously queued restore token.
    let frozen3 = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen3, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    assert!(
        !restore2.token.is_live(),
        "starting a new capture must cancel any pending restore token"
    );
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[test]
fn desktop_open_reuses_app_full_screen_check_and_shares_refresh_rate_lookup() {
    const DESKTOP: isize = 0x700;
    const OTHER: isize = 0x800;
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static FS_CALLS: Cell<usize> = const { Cell::new(0) };
        static HZ_CALLS: Cell<usize> = const { Cell::new(0) };
    }
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || FG.get();
        state.full_screen_check = || {
            FS_CALLS.set(FS_CALLS.get() + 1);
            None
        };
        state.monitor_hz = |_| {
            HZ_CALLS.set(HZ_CALLS.get() + 1);
            Some(240.0)
        };
        state.windows[0].refresh_hz = None;
        state.windows[0].vblank.forget_rate();
    }

    // 1. Desktop open with pre-computed check from App::capture on the same foreground HWND:
    //    must make ZERO full_screen_check calls and share a single monitor_hz lookup across
    //    `State::show` + `prepare_bars` + `paint_windows`.
    FG.set(DESKTOP);
    FS_CALLS.set(0);
    HZ_CALLS.set(0);
    overlay.set_full_screen_game(None);
    overlay.set_full_screen_open_check(Some((DESKTOP, false)));
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    // Run `prepare_bars` with `!test_mode` simulation (checking vblank sync reuses `refresh_hz`).
    {
        let mut state = overlay.state.borrow_mut();
        let prev_test_mode = state.test_mode;
        state.test_mode = false;
        let _ = state.prepare_bars();
        state.test_mode = prev_test_mode;
    }
    assert_eq!(
        FS_CALLS.get(),
        0,
        "desktop open must reuse App's pre-freeze full-screen check when foreground did not change"
    );
    assert_eq!(
        HZ_CALLS.get(),
        1,
        "monitor_hz lookup must be shared between State::show and prepare_bars (called once, not twice)"
    );
    assert!(
        overlay.state.borrow().windows[0]
            .vblank
            .nominal_period()
            .is_some(),
        "prepare_bars must populate vblank from the shared refresh_hz cache"
    );
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);

    // 2. Foreground changed between App::capture's check and State::show -> must recheck once.
    FG.set(OTHER);
    FS_CALLS.set(0);
    overlay.set_full_screen_game(None);
    overlay.set_full_screen_open_check(Some((DESKTOP, false)));
    let frozen2 = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen2, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    assert_eq!(
        FS_CALLS.get(),
        1,
        "State::show must recheck full_screen_check when foreground changed since App's check"
    );
    assert_eq!(
        HZ_CALLS.get(),
        1,
        "second capture on the same display mode must still reuse cached refresh_hz"
    );
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

fn game_and_side_monitor() -> (Overlay, Layout) {
    let mon_game = rect(0, 0, 640, 360);
    let mon_side = rect(640, 0, 1280, 360);
    let layout = Layout::new(vec![
        Monitor {
            id: MonitorId(1),
            bounds: mon_game,
            scale_percent: 100,
            hdr: false,
        },
        Monitor {
            id: MonitorId(2),
            bounds: mon_side,
            scale_percent: 100,
            hdr: false,
        },
    ])
    .unwrap();
    let (mut overlay, layout) = hidden_overlay_on(layout, false);
    overlay.state.borrow_mut().foreground = || GAME;
    overlay.set_full_screen_game(Some(Some(mon_game)));
    (overlay, layout)
}

/// Real 2-monitor caller test for `paint::window_on_game_output`: during an unfocused drag
/// spanning a 240 Hz full-screen game monitor and a 60 Hz secondary monitor, an input move
/// after an idle gap uses an immediate present (`SyncInterval = 0`) ONLY on the game output
/// while the secondary monitor stays display-paced.
#[test]
fn mixed_output_drag_uses_immediate_present_only_on_game_output() {
    let (mut overlay, layout) = game_and_side_monitor();
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with(
            frozen,
            Vec::new(),
            Mode::Freeform,
            false,
            Activation::Unfocused,
        )
        .unwrap();
    settle_frames(&mut overlay);

    let freq = crate::vblank_guard::qpc_freq();
    {
        let mut state = overlay.state.borrow_mut();
        state.windows[0].refresh_hz = Some(Some(240.0));
        state.windows[0].vblank.set_rate(Some(240.0), freq);
        state.windows[1].refresh_hz = Some(Some(60.0));
        state.windows[1].vblank.set_rate(Some(60.0), freq);
    }

    // Start a freeform drag spanning BOTH monitors so the size label sits on output 0 while
    // the growing stroke end draws on output 1 (dirtying `marks` on both monitors; rectangular
    // outlines live in DComp's SelectionLine and do not dirty `marks` on output 1).
    overlay.state.borrow_mut().on_down(at(100, 100));
    overlay.state.borrow_mut().on_move(at(900, 260), true);
    turn(&mut overlay);

    // Simulate an idle gap > 1.25x period on BOTH monitors (30 ms > 1.25 * 16.67 ms and > 1.25 * 4.17 ms)
    // with banked frame signals on BOTH monitors so both paint in the same `on_move` turn:
    // output 0 (game monitor) must take `present_parts_immediate` while output 1 (60 Hz side monitor)
    // must stay on synced `present_parts`.
    let (imm0_before, sync0_before, imm1_before, sync1_before) = {
        let mut state = overlay.state.borrow_mut();
        let past = Instant::now() - Duration::from_millis(30);
        for w in &mut state.windows {
            w.signal_taken = true;
            w.presented_at = Some(past);
            w.immediate_cooldown_until = None;
            w.latch = None;
        }
        (
            state.windows[0].marks.target.immediate_presents(),
            state.windows[0].marks.target.synced_presents(),
            state.windows[1].marks.target.immediate_presents(),
            state.windows[1].marks.target.synced_presents(),
        )
    };

    // Move across the shared selection so BOTH monitors become dirty simultaneously.
    overlay.state.borrow_mut().on_move(at(920, 280), true);
    {
        let state = overlay.state.borrow();
        let imm0_after = state.windows[0].marks.target.immediate_presents();
        let sync0_after = state.windows[0].marks.target.synced_presents();
        let imm1_after = state.windows[1].marks.target.immediate_presents();
        let sync1_after = state.windows[1].marks.target.synced_presents();
        assert_eq!(
            imm0_after,
            imm0_before + 1,
            "game monitor (output 0) must take the unfocused immediate-present path"
        );
        assert_eq!(
            sync0_after, sync0_before,
            "game monitor (output 0) must not fall back to synced present when immediate applies"
        );
        assert_eq!(
            imm1_after, imm1_before,
            "secondary 60 Hz monitor (output 1) must stay display-paced and never take immediate present"
        );
        assert_eq!(
            sync1_after,
            sync1_before + 1,
            "secondary 60 Hz monitor (output 1) must present on the synced path"
        );
    }
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

/// Real caller test for `State::wait_past_vblank` + `paint::use_vblank_guard`:
/// - Unfocused game output -> skips vblank spin-wait (`false`).
/// - Unfocused non-game output -> keeps vblank spin-wait (`true`).
/// - Focused game output -> keeps vblank spin-wait (`true`).
#[test]
fn wait_past_vblank_skips_spin_only_on_unfocused_game_output() {
    let (mut overlay, layout) = game_and_side_monitor();
    show_grey_rectangle(&mut overlay, &layout, false, Activation::Unfocused);
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_down(at(100, 100));
    overlay.state.borrow_mut().on_move(at(900, 260), true);
    turn(&mut overlay);

    let freq = crate::vblank_guard::qpc_freq();
    let period = freq / 60;
    let lead_us = |us: i64| us.saturating_mul(freq) / 1_000_000;
    let arm_near_vblank = |w: &mut Window| {
        let now = crate::vblank_guard::qpc_now();
        let s2_qpc = now - period + lead_us(800);
        let s1_qpc = s2_qpc - period;
        w.vblank = crate::vblank_guard::VblankClock::default();
        w.vblank.set_rate(Some(60.0), freq);
        w.vblank.observe(Some(snip_render::SwapSample {
            present_count: 1,
            present_refresh_count: 10,
            sync_refresh_count: 10,
            sync_qpc: s1_qpc,
        }));
        w.vblank.observe(Some(snip_render::SwapSample {
            present_count: 2,
            present_refresh_count: 11,
            sync_refresh_count: 11,
            sync_qpc: s2_qpc,
        }));
        w.stale = true;
    };

    let (sig0, sig1) = {
        let state = overlay.state.borrow();
        (
            state.windows[0].pacer().frame_waitable(),
            state.windows[1].pacer().frame_waitable(),
        )
    };
    assert!(sig0.is_some() && sig1.is_some());

    // 1. Unfocused on game output: `wait_past_vblank` must skip spin-waiting.
    {
        let mut state = overlay.state.borrow_mut();
        arm_near_vblank(&mut state.windows[0]);
        assert!(
            !state.wait_past_vblank(sig0),
            "unfocused game output must bypass vblank guard spin-wait"
        );
    }

    // 2. Unfocused on secondary (non-game) output: `wait_past_vblank` must still guard.
    {
        let mut state = overlay.state.borrow_mut();
        arm_near_vblank(&mut state.windows[1]);
        assert!(
            state.wait_past_vblank(sig1),
            "non-game output in an unfocused session must keep vblank guard active"
        );
    }

    // 3. Focused on game output: `wait_past_vblank` must still guard.
    {
        let mut state = overlay.state.borrow_mut();
        state.session.as_mut().unwrap().activation = Activation::Focused;
        arm_near_vblank(&mut state.windows[0]);
        assert!(
            state.wait_past_vblank(sig0),
            "focused session on game output must keep vblank guard active"
        );
    }

    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

/// 1. A late reply from an earlier timed-out Show request must NOT queue a restore to the
///    game while a newer promotion request wants our overlay HWND, and a newer acquisition
///    or success must invalidate any earlier queued repair tokens.
/// 2. Close-time restore must keep `shown_over` intact until hand-back actually succeeds
///    instead of clearing it before dispatch.
#[test]
fn stale_cancelled_reply_never_undoes_newer_promotion_and_close_retains_target_until_handback() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
        static RESTORES: RefCell<Vec<snip_win::RestoreForegroundRequest>> = const { RefCell::new(Vec::new()) };
        static RESTORE_ENQUEUE_OK: Cell<bool> = const { Cell::new(true) };
    }
    fn queue_take(req: snip_win::ForegroundRequest) -> bool {
        REQS.with(|q| q.borrow_mut().push(req));
        true
    }
    fn queue_restore(req: snip_win::RestoreForegroundRequest) -> bool {
        RESTORES.with(|q| q.borrow_mut().push(req));
        RESTORE_ENQUEUE_OK.get()
    }

    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || FG.get();
        state.owns_window = |_| false;
        state.full_screen_check = || (FG.get() == GAME).then_some(GAME);
        state.take_foreground_on_helper = queue_take;
        state.restore_foreground_on_helper = queue_restore;
    }
    let overlay_hwnd = overlay.state.borrow().windows[0].hwnd.0 as isize;
    FG.set(GAME);
    REQS.with(|q| q.borrow_mut().clear());
    RESTORES.with(|q| q.borrow_mut().clear());
    RESTORE_ENQUEUE_OK.set(true);

    overlay.set_full_screen_game(Some(Some(bounds)));
    overlay.set_full_screen_open_check(Some((GAME, true)));
    show_grey_rectangle(&mut overlay, &layout, false, Activation::Focused);
    let show_req = REQS.with(|q| q.borrow_mut().pop()).expect("show queued");

    // Show gen 1 downgrades to Unfocused over GAME (moving gen 1 to cancelled_foreground).
    overlay.state.borrow_mut().fallback_to_unfocused();
    assert_eq!(overlay.activation(), Some(Activation::Unfocused));

    // While gen 1's worker has not yet published its reply, promotion stays blocked so two
    // helper takes never race on WS_EX_NOACTIVATE. Once gen 1 publishes its reply (with its
    // WM_OVERLAY_FOREGROUND still queued for dispatch), gen 2 promotion can queue.
    overlay.state.borrow_mut().promote_to_focused();
    assert!(
        REQS.with(|q| q.borrow().is_empty()),
        "promote must wait until cancelled gen 1 worker publishes its reply"
    );
    show_req.reply.store(snip_win::ForegroundReply {
        set: true,
        observed: [GAME, overlay_hwnd].into(),
    });

    // User triggers promotion (gen 2) over GAME.
    overlay.state.borrow_mut().promote_to_focused();
    let promote_req = REQS.with(|q| q.borrow_mut().pop()).expect("promote queued");
    assert!(promote_req.wparam > show_req.wparam);

    // Gen 1's in-flight SetForegroundWindow brought overlay forward and its late reply arrives
    // while gen 2 is pending: must NOT queue a restore back to GAME!
    FG.set(overlay_hwnd);
    overlay
        .state
        .borrow_mut()
        .on_foreground_done(show_req.wparam, true);
    assert!(
        RESTORES.with(|q| q.borrow().is_empty()),
        "stale cancelled reply must never queue a restore when a newer take wants our HWND"
    );

    // Gen 2 completes and confirms focus.
    overlay
        .state
        .borrow_mut()
        .on_foreground_done(promote_req.wparam, true);
    assert_eq!(overlay.activation(), Some(Activation::Focused));
    assert!(overlay.state.borrow().session.as_ref().unwrap().had_focus);

    // Close via Esc while first helper restore fails to enqueue: shown_over must be retained
    // so `hide()` retries once the exit finishes.
    RESTORE_ENQUEUE_OK.set(false);
    RESTORES.with(|q| q.borrow_mut().clear());
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert_eq!(
        overlay
            .state
            .borrow()
            .exit
            .as_ref()
            .map(|e| e.session.shown_over),
        Some(GAME),
        "close-time restore must retain shown_over until hand-back succeeds"
    );
    RESTORE_ENQUEUE_OK.set(true);
    RESTORES.with(|q| q.borrow_mut().clear());
    overlay.end_exit();
    let hide_restore = RESTORES
        .with(|q| q.borrow_mut().pop())
        .expect("hide() must retry restoring GAME when start_exit restore had not succeeded");
    assert_eq!(hide_restore.target, GAME);
}

/// When Start/shell dismisses back to a full-screen game, adopting the game
/// must also record the game's off-UI-thread restore policy so subsequent promotions, repairs,
/// and exit restores never call synchronous `SetForegroundWindow` on the UI thread.
#[test]
fn shell_dismissal_back_to_game_adopts_game_restore_policy_for_promote_and_close() {
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static SYNC_RESTORES: Cell<usize> = const { Cell::new(0) };
        static HELPER_RESTORES: RefCell<Vec<snip_win::RestoreForegroundRequest>> = const { RefCell::new(Vec::new()) };
        static HELPER_TAKES: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || FG.get();
        state.full_screen_check = || (FG.get() == GAME).then_some(GAME);
        state.restore_foreground = |_| SYNC_RESTORES.set(SYNC_RESTORES.get() + 1);
        state.restore_foreground_on_helper = |req| {
            HELPER_RESTORES.with(|q| q.borrow_mut().push(req));
            true
        };
        state.take_foreground_on_helper = |req| {
            HELPER_TAKES.with(|q| q.borrow_mut().push(req));
            true
        };
    }
    FG.set(SHELL_HWND);
    SYNC_RESTORES.set(0);
    HELPER_RESTORES.with(|q| q.borrow_mut().clear());
    HELPER_TAKES.with(|q| q.borrow_mut().clear());

    let target = dismissing_start(&mut overlay, &layout);

    // Start closes back to GAME.
    FG.set(GAME);
    overlay.state.borrow_mut().on_shell_timer(target);

    // Promote over GAME, succeed, then close: restore must go to helper, never sync UI thread.
    {
        let mut state = overlay.state.borrow_mut();
        state.promote_to_focused();
        let p = state.foreground_pending.clone().expect("promotion queued");
        assert!(
            p.over_game,
            "promotion after shell dismissal back to game must carry over_game = true"
        );
        FG.set(p.target.0 as isize);
        state.on_foreground_done(p.generation, true);
        state.close();
    }
    assert_eq!(
        SYNC_RESTORES.get(),
        0,
        "closing after Start dismissed back to a game must never call sync SetForegroundWindow on UI thread"
    );
    let restored = HELPER_RESTORES
        .with(|q| q.borrow_mut().pop())
        .expect("closing after Start dismissed back to a game must restore via helper");
    assert_eq!(restored.target, GAME);
    settle_frames(&mut overlay);
}

/// Releasing a drag into Quick markup while an immediate-present cooldown is
/// active leaves `frame_driven() == false` and `latch_active() == false`, yet `frame_waits()`
/// must still include the armed cooldown timer handle so the final Quick-markup frame wakes up.
#[test]
fn cooldown_timer_stays_in_frame_waits_and_paints_after_release_into_quick_markup() {
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    overlay.state.borrow_mut().foreground = || GAME;
    overlay.set_full_screen_game(Some(Some(bounds)));
    show_grey_rectangle(&mut overlay, &layout, true, Activation::Unfocused);
    settle_frames(&mut overlay);

    let waitable = start_cooldown_drag(&overlay);

    // Move 1 -> Present(0), clean signal, Move 2 inside cooldown -> stale + Cooldown latch.
    overlay
        .state
        .borrow_mut()
        .on_move(Point { x: 160, y: 140 }, true);
    overlay.state.borrow_mut().on_frame(Some(waitable));
    overlay
        .state
        .borrow_mut()
        .on_move(Point { x: 220, y: 180 }, true);

    // Release into Quick markup inside cooldown: drag ends (`!frame_driven()`), window stays
    // stale waiting on cooldown timer.
    overlay.state.borrow_mut().on_up(Point { x: 220, y: 180 });
    {
        let state = overlay.state.borrow();
        assert!(!state.frame_driven(), "press ended into Quick markup");
        assert!(
            state.windows[0].stale,
            "final Quick-markup frame is pending"
        );
        assert!(
            state.windows[0]
                .latch
                .is_some_and(|l| l.kind == LatchKind::Cooldown),
            "cooldown latch stays armed after release"
        );
    }
    let timer_handle = overlay.state.borrow().latch.as_ref().unwrap().handle();
    let waits = overlay
        .frame_waits()
        .expect("overlay must request frame waits while cooldown-held frame is stale");
    assert!(
        waits.contains(&timer_handle),
        "armed cooldown timer handle must stay in frame_waits() after drag release"
    );

    // Expire cooldown and fire timer -> deferred Quick-markup frame paints cleanly.
    let synced_before = overlay.state.borrow().windows[0]
        .marks
        .target
        .synced_presents();
    {
        let mut state = overlay.state.borrow_mut();
        let past = Instant::now() - Duration::from_millis(10);
        state.windows[0].immediate_cooldown_until = Some(past);
        if let Some(l) = &mut state.windows[0].latch {
            l.at = past;
        }
    }
    overlay.state.borrow_mut().on_frame(Some(timer_handle));
    assert!(
        !overlay.state.borrow().windows[0].stale,
        "deferred Quick-markup frame must paint once cooldown timer fires"
    );
    assert_eq!(
        overlay.state.borrow().windows[0]
            .marks
            .target
            .synced_presents(),
        synced_before + 1
    );

    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

/// On an ordinary animated desktop open (with frame-trace profiling off),
/// `FadeFrames::first_present` must not perform extra QPC reads, `GetLastPresentCount`, or
/// extra `GetFrameStatistics` sampling.
#[test]
fn desktop_animated_open_skips_first_sync_sampling_when_trace_is_off() {
    assert!(
        !crate::frame_trace::on(),
        "unit test runs with SNIP_FRAME_TRACE unset"
    );
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    {
        let state = overlay.state.borrow();
        let fp = state
            .session
            .as_ref()
            .and_then(|s| s.pacing.as_ref())
            .and_then(|p| p.first_present())
            .expect("animated open records FirstPresentation");
        assert_eq!(
            fp.paint_qpc, 0,
            "ordinary desktop open must skip paint_qpc read when profiling is off"
        );
        assert_eq!(
            fp.commit_qpc, 0,
            "ordinary desktop open must skip commit_qpc read when profiling is off"
        );
        assert_eq!(
            fp.present_id, None,
            "ordinary desktop open must skip GetLastPresentCount when profiling is off"
        );
    }
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

/// Game-routed inputs (`Enter`, `Ctrl+C`, clicks, wheel) and result commits
/// (`finish`, `finish_instant_record`, `start_recording`) after Alt+Tab before the 250 ms watch
/// fires MUST cancel immediately with zero Copy/Record. `Unknown` (`0`) blocks non-Esc input and
/// commits while keeping Esc working.
#[test]
fn hook_enter_ctrl_c_clicks_and_commits_after_alt_tab_cancel_without_result() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};

    const OTHER: isize = 0x7777;
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(GAME) };
    }
    let bounds = rect(0, 0, 640, 360);
    let new_overlay = overlay_cases(bounds);
    let make_session = |video: bool| {
        let (mut overlay, layout) = new_overlay(false);
        {
            let mut state = overlay.state.borrow_mut();
            state.foreground = || FG.get();
            state.full_screen_check = || (FG.get() == GAME).then_some(GAME);
            state.pointer_now = || Some(at(200, 200));
        }
        FG.set(GAME);
        overlay.set_video(video, video);
        overlay.set_full_screen_open_check(Some((GAME, true)));
        overlay.set_full_screen_game(Some(Some(bounds)));
        overlay.set_full_screen_app(Some(Some(bounds)));
        show_grey_rectangle(&mut overlay, &layout, true, Activation::Unfocused);
        settle_frames(&mut overlay);
        // Drag a valid selection while the game is still in front.
        pointer_drag(&overlay, at(100, 100), at(320, 260));
        settle_frames(&mut overlay);
        overlay
    };

    // 1a. Hook Enter after Alt+Tab before 250 ms watch -> cancels immediately, zero Copy.
    {
        let mut overlay = make_session(false);
        FG.set(OTHER);
        overlay.on_hook_key(hooked_key(VK_RETURN.0, NO_MODS));
        assert!(!overlay.is_open(), "hook Enter after Alt+Tab must cancel");
        assert!(
            matches!(overlay.take_result(), Some((OverlayResult::Cancelled, _))),
            "hook Enter after Alt+Tab must never copy"
        );
    }

    // 1b. Hook Ctrl+C after Alt+Tab -> cancels immediately, zero Copy.
    {
        let mut overlay = make_session(false);
        FG.set(OTHER);
        overlay.on_hook_key(hooked_key(b'C'.into(), CTRL));
        assert!(!overlay.is_open(), "hook Ctrl+C after Alt+Tab must cancel");
        assert!(
            matches!(overlay.take_result(), Some((OverlayResult::Cancelled, _))),
            "hook Ctrl+C after Alt+Tab must never copy"
        );
    }

    for action in 0..6 {
        let mut overlay = make_session(false);
        FG.set(OTHER);
        match action {
            0 => overlay.state.borrow_mut().on_down(at(150, 150)),
            1 => overlay.state.borrow_mut().on_up(at(150, 150)),
            2 => overlay.state.borrow_mut().on_right_down(at(150, 150)),
            3 => overlay.state.borrow_mut().on_middle_down(at(150, 150)),
            4 => {
                let _ = overlay.state.borrow_mut().on_wheel(120, false);
            }
            _ => {
                let _ = overlay.state.borrow_mut().on_key(b'Z'.into(), NO_MODS);
            }
        }
        assert!(!overlay.is_open(), "action {action} must cancel");
        assert!(matches!(
            overlay.take_result(),
            Some((OverlayResult::Cancelled, _))
        ));
    }

    // 1d. Direct result commits (`guard_commit_result` + `finish_result` and `start_recording`)
    //     after Alt+Tab -> cancel without minting a CommitToken.
    {
        let mut overlay = make_session(false);
        FG.set(OTHER);
        {
            let mut st = overlay.state.borrow_mut();
            if let Some(token) = st.guard_commit_result() {
                st.finish_result(OverlayResult::Copy(Region::Rect(bounds), None), token);
            }
        }
        assert!(!overlay.is_open());
        assert!(matches!(
            overlay.take_result(),
            Some((OverlayResult::Cancelled, _))
        ));
    }
    {
        let mut overlay = make_session(true);
        FG.set(OTHER);
        overlay.state.borrow_mut().start_recording();
        assert!(!overlay.is_open());
        assert!(matches!(
            overlay.take_result(),
            Some((OverlayResult::Cancelled, _))
        ));
    }

    // 1e. Unknown (`0`) blocks non-Esc input and commits without copying, while Esc still closes.
    {
        let mut overlay = make_session(false);
        FG.set(0);
        overlay.on_hook_key(hooked_key(VK_RETURN.0, NO_MODS));
        overlay.on_hook_key(hooked_key(b'C'.into(), CTRL));
        overlay.state.borrow_mut().on_down(at(150, 150));
        {
            let mut st = overlay.state.borrow_mut();
            if let Some(token) = st.guard_commit_result() {
                st.finish_result(OverlayResult::Copy(Region::Rect(bounds), None), token);
            }
        }
        assert!(
            overlay.is_open(),
            "transient null foreground must hold open without cancelling or committing"
        );
        assert!(
            overlay.take_result().is_none(),
            "Unknown (`0`) must never commit a Copy result"
        );
        overlay.on_hook_key(hooked_key(VK_ESCAPE.0, NO_MODS));
        assert!(
            !overlay.is_open(),
            "Esc must still close on null foreground"
        );
        assert!(matches!(
            overlay.take_result(),
            Some((OverlayResult::Cancelled, _))
        ));
    }
}

/// A desktop open reuses the full-screen check and reads foreground at most twice.
/// A successful desktop helper Show reply makes one
/// foreground read; ordinary focused desktop input and commit make 0 extra foreground reads.
#[test]
fn desktop_show_and_helper_reply_make_no_extra_foreground_reads() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;

    const DESKTOP_APP: isize = 0x777C;
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(DESKTOP_APP) };
        static FG_CALLS: Cell<usize> = const { Cell::new(0) };
        static FS_CALLS: Cell<usize> = const { Cell::new(0) };
        static OWNS_CALLS: Cell<usize> = const { Cell::new(0) };
        static CLIPS_FREED: Cell<usize> = const { Cell::new(0) };
        static QUEUED: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    let overlay_hwnd = overlay.state.borrow().windows[0].hwnd.0 as isize;
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || {
            FG_CALLS.set(FG_CALLS.get() + 1);
            FG.get()
        };
        state.owns_window = |_| {
            OWNS_CALLS.set(OWNS_CALLS.get() + 1);
            false
        };
        state.full_screen_check = || {
            FS_CALLS.set(FS_CALLS.get() + 1);
            None
        };
        state.free_clip = || CLIPS_FREED.set(CLIPS_FREED.get() + 1);
        state.take_foreground_on_helper = |req| {
            QUEUED.with(|q| q.borrow_mut().push(req));
            true
        };
    }
    FG.set(DESKTOP_APP);
    FG_CALLS.set(0);
    FS_CALLS.set(0);
    OWNS_CALLS.set(0);
    CLIPS_FREED.set(0);
    QUEUED.with(|q| q.borrow_mut().clear());

    overlay.set_full_screen_open_check(Some((DESKTOP_APP, false)));
    show_grey_rectangle(&mut overlay, &layout, true, Activation::Focused);
    assert_eq!(
        FS_CALLS.get(),
        0,
        "desktop show must reuse full_screen_open without repeating full_screen_check"
    );
    assert_eq!(
        OWNS_CALLS.get(),
        0,
        "stable desktop show must compare HWNDs first and make 0 owns_window lookups"
    );
    assert!(
        FG_CALLS.get() <= 2,
        "desktop show must make at most 2 foreground reads (got {})",
        FG_CALLS.get()
    );
    let req = QUEUED
        .with(|q| q.borrow_mut().pop())
        .expect("desktop early show queued helper");

    // Successful desktop helper Show reply must make EXACTLY 1 foreground read
    // and 0 owns_window lookups even when the worker observed [DESKTOP_APP, overlay_hwnd].
    req.reply.store(snip_win::ForegroundReply {
        set: true,
        observed: [DESKTOP_APP, overlay_hwnd].into(),
    });
    FG.set(overlay_hwnd);
    FG_CALLS.set(0);
    OWNS_CALLS.set(0);
    overlay
        .state
        .borrow_mut()
        .on_foreground_done(req.wparam, true);
    assert_eq!(
        FG_CALLS.get(),
        1,
        "successful desktop Show reply must make exactly 1 foreground read"
    );
    assert_eq!(
        OWNS_CALLS.get(),
        0,
        "successful desktop Show reply must make 0 owns_window lookups"
    );
    assert!(overlay.state.borrow().session.as_ref().unwrap().had_focus);
    assert_eq!(CLIPS_FREED.get(), 1);

    // Ordinary focused desktop input and Copy commit must make 0 extra foreground reads
    // (only close-time `hide()` reads foreground to hand focus back).
    FG_CALLS.set(0);
    pointer_drag(&overlay, at(100, 100), at(300, 240));
    assert_eq!(
        FG_CALLS.get(),
        0,
        "ordinary focused desktop pointer input must make 0 foreground reads"
    );
    FG_CALLS.set(0);
    overlay.state.borrow_mut().on_key(VK_RETURN.0, NO_MODS);
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Copy(..), _))
    ));
    assert!(
        FG_CALLS.get() <= 1,
        "desktop Copy and hide made {} foreground reads",
        FG_CALLS.get()
    );
}

#[test]
fn foreign_foreground_during_a_game_copy_exit_revokes_hand_back() {
    const OTHER: isize = 0x7777;
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(GAME) };
    }
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || FG.get();
        state.full_screen_check = || (FG.get() == GAME).then_some(GAME);
        state.take_foreground_on_helper = |_| true;
        state.owns_window = |_| false;
        state.hand_back = |_, _, _| panic!("must not take focus from another app");
    }
    FG.set(GAME);
    overlay.set_full_screen_open_check(Some((GAME, true)));
    overlay.set_full_screen_game(Some(Some(bounds)));
    show_grey_rectangle(&mut overlay, &layout, true, Activation::Focused);
    {
        let mut state = overlay.state.borrow_mut();
        let generation = state.foreground_pending.as_ref().unwrap().generation;
        FG.set(state.windows[0].hwnd.0 as isize);
        state.on_foreground_done(generation, true);
        let token = state.guard_commit_result().unwrap();
        state.finish_result(OverlayResult::Copy(Region::Rect(bounds), None), token);
        let exit = state.exit.as_ref().unwrap();
        assert!(exit.session.had_focus && exit.session.restore_allowed);
        assert!(!state.session_restore_revoke.is_revoked());
    }
    FG.set(OTHER);
    overlay.hand_back_now();
    assert!(overlay.state.borrow().restore_revoked);
    assert!(overlay.state.borrow().session_restore_revoke.is_revoked());
    overlay.end_exit();
}

/// Deterministic property-based state-machine test of the fail-closed foreground design.
/// Drives the REAL `snip_win::run_foreground_helper_for_test` and
/// `snip_win::run_restore_foreground_for_test` workers, separates worker completion from UI
/// dispatch so completed-but-undispatched replies are modelled explicitly, varies foreground
/// between UI reads and checks these invariants:
/// - no commit while a foreground job is unresolved;
/// - immediate cancellation on any foreign observation (live, worker reply, or undispatched slot);
/// - no capture or record after any foreign observation;
/// - no focus given to a window the user did not choose (late-foreign hide,
///   restore worker foreign observation, stale restore vs newer take);
/// - Esc always closes;
/// - clip released only on confirmed ownership;
/// - stable desktop opens perform zero extra `owns_window` / `full_screen_check` lookups.
fn run_game_foreground_proptest(seed: [u8; 32], cases: u32) {
    use proptest::prelude::*;
    use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};
    use std::collections::VecDeque;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};

    const FOREIGN: isize = 0x8888;
    const DESKTOP_APP: isize = 0x777E;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum FgTarget {
        Game,
        Foreign,
        Null,
        Overlay,
    }

    #[derive(Debug, Clone, Copy)]
    enum OpenMode {
        VerifiedGame {
            start_focused: bool,
            video_mode: bool,
            pre_show_fg: FgTarget,
        },
        UnknownZeroGame {
            start_focused: bool,
            facet_hint: bool,
            video_mode: bool,
            pre_show_fg: FgTarget,
        },
        /// Starts from a verified game session whose `Show` helper worker already ran to
        /// completion cleanly (`set: true`, `FG = overlay_hwnd`, `p.reply.is_ready() == true`),
        /// leaving `WM_OVERLAY_FOREGROUND` undispatched in `take_completed` so early drag
        /// (`SelectOverGame`), input, and race invariants are exercised densely.
        GameShowReplyPending,
        /// Starts from a verified game session that confirmed focus (`had_focus = true`),
        /// dragged a recording zone selection, and remains open in `Activation::Focused` with
        /// live foreground set to `post_confirm_fg` (modeling either steady overlay focus for
        /// `watch()`/`repair_focus()` races or an unobserved Alt+Tab / DWM null right before
        /// clicking Record).
        FocusedGame { post_confirm_fg: FgTarget },
        /// Starts from a verified game session that confirmed focus (`had_focus = true`) and
        /// entered `start_exit` (`exit.is_some()` with its close-time restore queued). When
        /// `already_hidden` is true, also completes `end_exit()` (`State::hide()` seeing
        /// `overlay_hwnd` pre-hide and `0` post-hide) so the real final hide restore with
        /// `allow_none_until = Some(80 ms)` is queued directly for worker deadline/revocation races.
        FocusedClosingGame { already_hidden: bool },
        /// Opens focused over desktop (`DESKTOP_APP`) with `full_screen_open_check = Some((DESKTOP_APP, false))`:
        /// verifies desktop invariants (0 `owns_window` / `full_screen_check` lookups,
        /// `!req.over_game`, `restore_revoke: None`, never blocks commits or loses presses on a
        /// pending helper job, reply consumption & slot reuse), and (when `!immediate_clean_reply`)
        /// enters the randomized event loop.
        DesktopStable { immediate_clean_reply: bool },
        /// A desktop Show timeout must keep the selection open with unfocused input,
        /// without blocking commits or losing drags.
        DesktopTimedOut,
        /// Opens focused over verified `GAME` and downgrades via `fallback_to_unfocused()` so an
        /// unpublished game job sits in `cancelled_foreground`. When `expire_grace` is true,
        /// verifies bounded `CANCELLED_FOREGROUND_GRACE` expiry closes the session with no result
        /// and strict session fencing protects a subsequent game session from late foreign replies
        /// (Pass 9 Finding 1). When false, enters the event loop with the cancelled game job live
        /// (Pass 8 Finding 2).
        GameCancelledPending { expire_grace: bool },
        /// Opens focused over verified `GAME` and sends pointer input BEFORE worker reply
        /// publication (Pass 9 Finding 2 / `astra_game_drag`, Pass 10 Finding 1 /
        /// `astra_clean_final_show`, Pass 10 Finding 4 / `astra_complete_before_reply`): verifies
        /// commits stay blocked while in flight, a clean reply (success OR final clean refusal)
        /// replays the drag (immediately on notification when `complete_before_reply` is true),
        /// and a foreign reply discards the buffered drag and cancels with no result.
        GameDragBeforeReply {
            foreign_reply: bool,
            complete_before_reply: bool,
            clean_final_refusal: bool,
        },
        /// Injects Astra's `astra_race` publication race into a game session's `cancelled_foreground`
        /// (Pass 9 Finding 3): verifies two-phase slot verification (readiness first, observation
        /// inspection second) never authorizes a `CommitToken` or non-Esc game input.
        GameSlotPublicationRace { check_input: bool },
        /// Starts from an unfocused verified `GAME` session whose final `Promote` worker has
        /// published a clean refusal (`set: false, observed: [GAME]`) awaiting notification,
        /// sends pointer-down before `on_foreground_done`, and asserts the refusal stays pending
        /// with no result.
        GamePromoteRefusalPending { video_mode: bool },
    }

    #[derive(Debug, Clone, Copy)]
    enum WorkerBehavior {
        Normal,
        BackoffForeignThenReturnGame,
        RefusedByGame,
        SucceedWithConfirmRace(FgTarget),
    }

    #[derive(Debug, Clone, Copy)]
    enum CommitKind {
        HookEnter,
        HookCtrlC,
        DirectCopy,
        StartRecording,
    }

    #[derive(Debug, Clone, Copy)]
    enum CloseKind {
        FocusLeft,
        ForegroundChanged,
        UserEsc,
        EndExit,
        EndExitOnNull,
        EndExitLateForeign,
        CloseAndHide,
    }

    #[derive(Debug, Clone, Copy)]
    enum FgEvent {
        SwitchFg(FgTarget),
        SelectOverGame,
        CommitInput(CommitKind),
        WatchTick {
            timed_out: bool,
            mid_tick_fg: Option<FgTarget>,
        },
        TriggerPromote,
        /// Runs the real Take worker to completion (populating `req.reply` and `restore_revoke`)
        /// WITHOUT dispatching `WM_OVERLAY_FOREGROUND` to the UI thread yet.
        CompleteTakeWorker {
            pick: u8,
            behavior: WorkerBehavior,
            post_worker_fg: Option<FgTarget>,
        },
        /// Dispatches a previously completed Take reply (`on_foreground_done`) to the UI thread.
        DispatchTakeReply {
            pick: u8,
        },
        /// Runs the real Restore worker to completion (populating `req.reply` and `restore_revoke`)
        /// WITHOUT dispatching `WM_OVERLAY_RESTORE_DONE` to the UI thread yet.
        CompleteRestoreWorker {
            pick: u8,
            expired: bool,
            fg_override: Option<FgTarget>,
        },
        /// Dispatches a previously completed Restore reply (`on_restore_done`) to the UI thread.
        DispatchRestoreReply {
            pick: u8,
        },
        CloseOrHide(CloseKind),
        PressEsc,
    }

    #[derive(Debug, Clone)]
    struct CompletedTake {
        generation: usize,
        set: bool,
        post: bool,
        saw_foreign: bool,
        confirm_race: Option<FgTarget>,
        hwnd: isize,
        reply_slot: snip_win::ForegroundReplySlot,
    }

    #[derive(Debug, Clone)]
    struct CompletedRestore {
        wparam: usize,
        msg: u32,
        ok: bool,
        reply_slot: snip_win::RestoreReplySlot,
    }

    fn fg_target_strategy() -> impl Strategy<Value = FgTarget> {
        prop_oneof![
            Just(FgTarget::Game),
            Just(FgTarget::Foreign),
            Just(FgTarget::Null),
            Just(FgTarget::Overlay),
        ]
    }

    fn open_mode_strategy() -> impl Strategy<Value = OpenMode> {
        prop_oneof![
            10 => (
                any::<bool>(),
                any::<bool>(),
                prop_oneof![
                    4 => Just(FgTarget::Game),
                    1 => Just(FgTarget::Foreign),
                    1 => Just(FgTarget::Null),
                ],
            )
                .prop_map(|(start_focused, video_mode, pre_show_fg)| {
                    OpenMode::VerifiedGame {
                        start_focused,
                        video_mode,
                        pre_show_fg,
                    }
                }),
            2 => (
                any::<bool>(),
                any::<bool>(),
                any::<bool>(),
                prop_oneof![Just(FgTarget::Foreign), Just(FgTarget::Null)],
            )
                .prop_map(|(start_focused, facet_hint, video_mode, pre_show_fg)| {
                    OpenMode::UnknownZeroGame {
                        start_focused,
                        facet_hint,
                        video_mode,
                        pre_show_fg,
                    }
                }),
            2 => Just(OpenMode::GameShowReplyPending),
            3 => prop_oneof![
                2 => Just(FgTarget::Overlay),
                1 => Just(FgTarget::Foreign),
                1 => Just(FgTarget::Null),
            ]
                .prop_map(|post_confirm_fg| OpenMode::FocusedGame { post_confirm_fg }),
            3 => any::<bool>()
                .prop_map(|already_hidden| OpenMode::FocusedClosingGame { already_hidden }),
            2 => prop_oneof![
                1 => Just(OpenMode::DesktopStable { immediate_clean_reply: true }),
                1 => Just(OpenMode::DesktopStable { immediate_clean_reply: false }),
            ],
            3 => Just(OpenMode::DesktopTimedOut),
            3 => any::<bool>()
                .prop_map(|expire_grace| OpenMode::GameCancelledPending { expire_grace }),
            4 => (any::<bool>(), any::<bool>(), any::<bool>()).prop_map(
                |(foreign_reply, complete_before_reply, clean_final_refusal)| {
                    OpenMode::GameDragBeforeReply {
                        foreign_reply,
                        complete_before_reply,
                        clean_final_refusal,
                    }
                },
            ),
            2 => any::<bool>()
                .prop_map(|check_input| OpenMode::GameSlotPublicationRace { check_input }),
            2 => any::<bool>()
                .prop_map(|video_mode| OpenMode::GamePromoteRefusalPending { video_mode }),
        ]
    }

    fn event_strategy() -> impl Strategy<Value = FgEvent> {
        prop_oneof![
            3 => fg_target_strategy().prop_map(FgEvent::SwitchFg),
            4 => Just(FgEvent::SelectOverGame),
            5 => prop_oneof![
                1 => Just(CommitKind::HookEnter),
                1 => Just(CommitKind::HookCtrlC),
                2 => Just(CommitKind::DirectCopy),
                2 => Just(CommitKind::StartRecording),
            ]
                .prop_map(FgEvent::CommitInput),
            4 => (
                prop_oneof![2 => Just(true), 1 => Just(false)],
                prop_oneof![
                    1 => Just(None),
                    2 => Just(Some(FgTarget::Foreign)),
                    1 => Just(Some(FgTarget::Null)),
                ],
            )
                .prop_map(|(timed_out, mid_tick_fg)| FgEvent::WatchTick {
                    timed_out,
                    mid_tick_fg,
                }),
            3 => Just(FgEvent::TriggerPromote),
            5 => (
                any::<u8>(),
                prop_oneof![
                    2 => Just(WorkerBehavior::Normal),
                    2 => Just(WorkerBehavior::BackoffForeignThenReturnGame),
                    1 => Just(WorkerBehavior::RefusedByGame),
                    1 => Just(WorkerBehavior::SucceedWithConfirmRace(FgTarget::Null)),
                    1 => Just(WorkerBehavior::SucceedWithConfirmRace(FgTarget::Foreign)),
                ],
                proptest::option::of(fg_target_strategy()),
            )
                .prop_map(|(pick, behavior, post_worker_fg)| {
                    FgEvent::CompleteTakeWorker {
                        pick,
                        behavior,
                        post_worker_fg,
                    }
                }),
            4 => any::<u8>().prop_map(|pick| FgEvent::DispatchTakeReply { pick }),
            4 => (
                any::<u8>(),
                any::<bool>(),
                prop_oneof![
                    3 => Just(None),
                    1 => Just(Some(FgTarget::Game)),
                    1 => Just(Some(FgTarget::Foreign)),
                    1 => Just(Some(FgTarget::Null)),
                    1 => Just(Some(FgTarget::Overlay)),
                ],
            )
                .prop_map(|(pick, expired, fg_override)| FgEvent::CompleteRestoreWorker {
                    pick,
                    expired,
                    fg_override,
                }),
            2 => any::<u8>().prop_map(|pick| FgEvent::DispatchRestoreReply { pick }),
            5 => prop_oneof![
                1 => Just(CloseKind::FocusLeft),
                1 => Just(CloseKind::ForegroundChanged),
                1 => Just(CloseKind::UserEsc),
                3 => Just(CloseKind::EndExit),
                1 => Just(CloseKind::EndExitOnNull),
                1 => Just(CloseKind::EndExitLateForeign),
                1 => Just(CloseKind::CloseAndHide),
            ]
                .prop_map(FgEvent::CloseOrHide),
            2 => Just(FgEvent::PressEsc),
        ]
    }

    let case_strategy = (
        open_mode_strategy(),
        proptest::collection::vec(event_strategy(), 1..=24),
    );

    struct ScriptedTakeOps {
        reads: VecDeque<isize>,
        current_fg: isize,
        fallback_fg: isize,
        allow_set: bool,
        saw_foreign: bool,
        stole_foreign: bool,
        set_landed: bool,
    }
    impl snip_win::TestForegroundOps for ScriptedTakeOps {
        fn get_foreground(&mut self) -> isize {
            let fg = self.reads.pop_front().unwrap_or(self.fallback_fg);
            self.current_fg = fg;
            self.saw_foreign |= fg == FOREIGN;
            fg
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
        fn set_foreground(&mut self, hwnd: isize) -> bool {
            if self.current_fg == FOREIGN {
                self.stole_foreign = true;
            }
            if self.allow_set {
                self.current_fg = hwnd;
                self.fallback_fg = hwnd;
                self.set_landed = true;
                true
            } else {
                false
            }
        }
        fn sleep(&mut self, _d: Duration) {}
    }

    struct ScriptedRestoreOps {
        fg: isize,
        now: Instant,
        set_called: bool,
    }
    impl snip_win::TestRestoreOps for ScriptedRestoreOps {
        fn get_foreground(&mut self) -> isize {
            self.fg
        }
        fn is_window_restorable(&mut self, hwnd: isize) -> bool {
            hwnd != 0
        }
        fn set_foreground(&mut self, hwnd: isize) -> bool {
            self.set_called = true;
            self.fg = hwnd;
            true
        }
        fn now(&self) -> Instant {
            self.now
        }
    }

    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static FG_SCRIPT: RefCell<VecDeque<isize>> = const { RefCell::new(VecDeque::new()) };
        static LAST_FG_READ: Cell<isize> = const { Cell::new(0) };
        static FG_READ_COUNT: Cell<usize> = const { Cell::new(0) };
        static OWNS_COUNT: Cell<usize> = const { Cell::new(0) };
        static FS_CHECK_COUNT: Cell<usize> = const { Cell::new(0) };
        static FS_OVERRIDE: Cell<Option<Option<isize>>> = const { Cell::new(None) };
        static OVERLAY_HWND: Cell<isize> = const { Cell::new(0) };
        static DESKTOP_MODE: Cell<bool> = const { Cell::new(false) };
        static RACE_INJECT: RefCell<Option<snip_win::ForegroundReplySlot>> = const { RefCell::new(None) };
        static BAD_CLIP_RELEASE: Cell<bool> = const { Cell::new(false) };
        static EVER_CONFIRMED_CLIP: Cell<bool> = const { Cell::new(false) };
        static SYNC_TAKE_CALLED: Cell<bool> = const { Cell::new(false) };
        static SYNC_RESTORE_CALLED: Cell<bool> = const { Cell::new(false) };
        static TAKE_QUEUE: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
        static RESTORE_QUEUE: RefCell<Vec<snip_win::RestoreForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    fn next_fg() -> isize {
        FG_READ_COUNT.set(FG_READ_COUNT.get() + 1);
        let fg = FG_SCRIPT
            .with(|q| q.borrow_mut().pop_front())
            .unwrap_or_else(|| FG.get());
        LAST_FG_READ.set(fg);
        fg
    }

    let bounds = rect(0, 0, 640, 360);
    let (overlay, layout) = hidden_overlay(bounds, true);
    let overlay_hwnd = overlay.state.borrow().windows[0].hwnd.0 as isize;
    OVERLAY_HWND.set(overlay_hwnd);
    {
        let mut state = overlay.state.borrow_mut();
        state.present_immediate = true;
        state.foreground = next_fg;
        state.owns_window = |_| {
            OWNS_COUNT.set(OWNS_COUNT.get() + 1);
            if let Some(slot) = RACE_INJECT.with(|c| c.borrow_mut().take()) {
                slot.store(snip_win::ForegroundReply {
                    set: false,
                    observed: [GAME, FOREIGN].into(),
                });
            }
            false
        };
        state.pointer_now = || Some(at(200, 200));
        state.full_screen_check = || {
            FS_CHECK_COUNT.set(FS_CHECK_COUNT.get() + 1);
            match FS_OVERRIDE.get() {
                Some(v) => v,
                None => (FG.get() == GAME).then_some(GAME),
            }
        };
        state.free_clip = || {
            if !DESKTOP_MODE.get() && LAST_FG_READ.get() != OVERLAY_HWND.get() {
                BAD_CLIP_RELEASE.set(true);
            } else {
                EVER_CONFIRMED_CLIP.set(true);
            }
        };
        state.take_foreground = |_| {
            SYNC_TAKE_CALLED.set(true);
            true
        };
        state.restore_foreground = |_| {
            SYNC_RESTORE_CALLED.set(true);
        };
        state.take_foreground_on_helper = |req| {
            TAKE_QUEUE.with(|q| q.borrow_mut().push(req));
            true
        };
        state.restore_foreground_on_helper = |req| {
            RESTORE_QUEUE.with(|q| q.borrow_mut().push(req));
            true
        };
    }
    let overlay = RefCell::new(overlay);

    let esc = hooked_key(VK_ESCAPE.0, NO_MODS);
    let enter = hooked_key(VK_RETURN.0, NO_MODS);
    let ctrl_c = hooked_key(b'C'.into(), CTRL);

    let rng = TestRng::from_seed(RngAlgorithm::ChaCha, &seed);
    let mut runner = TestRunner::new_with_rng(
        Config {
            cases,
            failure_persistence: None,
            ..Config::default()
        },
        rng,
    );
    runner
        .run(&case_strategy, |(open_mode, events)| {
            let mut overlay = overlay.borrow_mut();
            overlay.state.borrow_mut().close();
            overlay.end_exit();
            let _ = overlay.take_result();
            FG_SCRIPT.with(|q| q.borrow_mut().clear());
            FS_OVERRIDE.set(None);
            FG_READ_COUNT.set(0);
            OWNS_COUNT.set(0);
            FS_CHECK_COUNT.set(0);
            BAD_CLIP_RELEASE.set(false);
            EVER_CONFIRMED_CLIP.set(false);
            SYNC_TAKE_CALLED.set(false);
            SYNC_RESTORE_CALLED.set(false);
            TAKE_QUEUE.with(|q| q.borrow_mut().clear());
            RESTORE_QUEUE.with(|q| q.borrow_mut().clear());
            let mut take_completed: Vec<CompletedTake> = Vec::new();
            let mut restore_completed: Vec<CompletedRestore> = Vec::new();

            let desktop_mode = matches!(
                open_mode,
                OpenMode::DesktopStable { .. }
                    | OpenMode::DesktopTimedOut
            );
            DESKTOP_MODE.set(desktop_mode);
            RACE_INJECT.with(|c| *c.borrow_mut() = None);
            let bound_app = if desktop_mode { DESKTOP_APP } else { GAME };
            let resolve_fg = |t: FgTarget| match t {
                FgTarget::Game => bound_app,
                FgTarget::Foreign => FOREIGN,
                FgTarget::Null => 0,
                FgTarget::Overlay => overlay_hwnd,
            };

            match open_mode {
                OpenMode::DesktopStable {
                    immediate_clean_reply,
                } => {
                    overlay.set_unified_overlay(false);
                    overlay.set_video(false, false);
                    overlay.set_full_screen_open_check(Some((DESKTOP_APP, false)));
                    overlay.set_full_screen_game(None);
                    overlay.set_full_screen_app(None);
                    FG.set(DESKTOP_APP);
                    LAST_FG_READ.set(DESKTOP_APP);
                    OWNS_COUNT.set(0);
                    FS_CHECK_COUNT.set(0);
                    show_grey_rectangle(&mut overlay, &layout, true, Activation::Focused);
                    prop_assert_eq!(
                        OWNS_COUNT.get(),
                        0,
                        "stable desktop open must make 0 owns_window lookups"
                    );
                    prop_assert_eq!(
                        FS_CHECK_COUNT.get(),
                        0,
                        "stable desktop open must reuse pre-freeze check (0 full_screen_check calls)"
                    );
                    if let Some(req) = TAKE_QUEUE.with(|q| q.borrow().last().cloned()) {
                        prop_assert!(
                            !req.over_game,
                            "desktop helper request must run in single-shot desktop mode (!over_game)"
                        );
                        prop_assert!(
                            req.restore_revoke.is_none(),
                            "desktop helper request must not allocate a RestoreRevoke handle"
                        );
                    }
                    prop_assert!(
                        !overlay.state.borrow().has_unresolved_foreground_job(),
                        "desktop helper must never block commits as an unresolved game job"
                    );
                    prop_assert!(
                        overlay.state.borrow_mut().guard_commit_result().is_some(),
                        "desktop commits must never block while a desktop Show helper is pending"
                    );
                    if immediate_clean_reply {
                        if let Some(req) = TAKE_QUEUE.with(|q| q.borrow_mut().pop()) {
                            let slot1_addr = req.reply.ptr_addr();
                            let wparam = req.wparam;
                            req.reply.store(snip_win::ForegroundReply {
                                set: true,
                                observed: [DESKTOP_APP, overlay_hwnd].into(),
                            });
                            drop(req);
                            FG.set(overlay_hwnd);
                            FG_READ_COUNT.set(0);
                            OWNS_COUNT.set(0);
                            overlay.state.borrow_mut().on_foreground_done(wparam, true);
                            prop_assert_eq!(
                                FG_READ_COUNT.get(),
                                1,
                                "desktop Show reply must make exactly 1 foreground read"
                            );
                            prop_assert_eq!(
                                OWNS_COUNT.get(),
                                0,
                                "desktop Show reply must make 0 owns_window lookups"
                            );
                            prop_assert!(
                                overlay.state.borrow().reusable_take_reply.as_ref().is_some_and(
                                    |c| c.ptr_addr() == slot1_addr
                                        && !c.is_ready()
                                        && c.load().is_none()
                                ),
                                "desktop Show dispatch must consume and recycle its reply slot"
                            );
                        }
                        overlay.state.borrow_mut().close();
                        overlay.end_exit();
                        return Ok(());
                    } else {
                        // Desktop press before helper reply must never be lost.
                        {
                            let mut st = overlay.state.borrow_mut();
                            st.on_down(at(100, 100));
                            st.on_move(at(280, 220), true);
                            st.on_up(at(280, 220));
                        }
                        prop_assert!(
                            overlay
                                .state
                                .borrow()
                                .session
                                .as_ref()
                                .is_some_and(|s| s.selection.region().is_some()),
                            "desktop drag before helper reply must never lose the press"
                        );
                    }
                }
                OpenMode::DesktopTimedOut => {
                    overlay.set_unified_overlay(false);
                    overlay.set_video(false, false);
                    overlay.set_full_screen_open_check(Some((DESKTOP_APP, false)));
                    overlay.set_full_screen_game(None);
                    overlay.set_full_screen_app(None);
                    FG.set(DESKTOP_APP);
                    LAST_FG_READ.set(DESKTOP_APP);
                    FS_OVERRIDE.set(Some(None));
                    FS_CHECK_COUNT.set(0);
                    show_grey_rectangle(&mut overlay, &layout, true, Activation::Focused);
                    prop_assert_eq!(
                        FS_CHECK_COUNT.get(),
                        0,
                        "desktop-classified open must make 0 full_screen_check calls"
                    );
                    if let Some(p) = overlay.state.borrow_mut().foreground_pending.as_mut() {
                        p.since = Instant::now() - Duration::from_millis(600);
                    }
                    overlay.state.borrow_mut().watch();
                    prop_assert!(
                        overlay.is_open(),
                        "desktop Show timeout must keep session open so user selection is not lost"
                    );
                    prop_assert_eq!(
                        overlay.activation(),
                        Some(Activation::Unfocused),
                        "desktop Show timeout must fall back to unfocused hook routing"
                    );
                    prop_assert_eq!(
                        FS_CHECK_COUNT.get(),
                        1,
                        "never-focused desktop downgrade must recheck full-screen once"
                    );
                    let sid = overlay.state.borrow().session.as_ref().unwrap().session_id;
                    prop_assert!(
                        !overlay
                            .state
                            .borrow()
                            .cancelled_foreground
                            .iter()
                            .any(|c| c.session_id == sid),
                        "desktop Show timeout must not trap the session in cancelled_foreground"
                    );
                    prop_assert!(
                        !overlay.state.borrow().has_unresolved_foreground_job(),
                        "desktop Show timeout must never leave an unresolved job blocking commits"
                    );
                    prop_assert!(
                        overlay.state.borrow_mut().guard_commit_result().is_some(),
                        "desktop Show timeout must keep commits unblocked"
                    );
                    {
                        let mut st = overlay.state.borrow_mut();
                        st.on_down(at(100, 100));
                        st.on_move(at(280, 220), true);
                        st.on_up(at(280, 220));
                    }
                    prop_assert!(
                        overlay
                            .state
                            .borrow()
                            .session
                            .as_ref()
                            .is_some_and(|s| s.selection.region().is_some()),
                        "desktop drag after helper timeout must produce selection without worker reply"
                    );
                }
                OpenMode::GameDragBeforeReply {
                    foreign_reply,
                    complete_before_reply,
                    clean_final_refusal,
                } => {
                    overlay.set_unified_overlay(false);
                    overlay.set_video(false, false);
                    overlay.set_full_screen_open_check(Some((GAME, true)));
                    overlay.set_full_screen_game(Some(Some(bounds)));
                    overlay.set_full_screen_app(Some(Some(bounds)));
                    FG.set(GAME);
                    LAST_FG_READ.set(GAME);
                    show_grey_rectangle(&mut overlay, &layout, true, Activation::Focused);
                    if clean_final_refusal {
                        overlay
                            .state
                            .borrow_mut()
                            .foreground_pending
                            .as_mut()
                            .unwrap()
                            .attempts = FOREGROUND_HELPER_MAX_ATTEMPTS;
                    }
                    let p = overlay
                        .state
                        .borrow()
                        .foreground_pending
                        .clone()
                        .expect("game show pending");
                    let drag_fg = if clean_final_refusal {
                        GAME
                    } else {
                        overlay_hwnd
                    };
                    FG.set(drag_fg);
                    LAST_FG_READ.set(drag_fg);
                    {
                        let mut st = overlay.state.borrow_mut();
                        st.on_down(at(100, 100));
                        if complete_before_reply {
                            st.on_move(at(280, 220), true);
                            st.on_up(at(280, 220));
                            prop_assert!(
                                st.session.as_ref().unwrap().selection.region().is_none(),
                                "complete drag before reply publication must stay buffered without applying"
                            );
                        } else if !clean_final_refusal {
                            st.on_move(at(200, 180), true);
                        }
                        prop_assert!(
                            st.pending_game_pointer.is_some(),
                            "press before reply publication must be buffered in pending_game_pointer"
                        );
                        prop_assert!(
                            st.session.as_ref().unwrap().press.is_none(),
                            "press before reply publication must stay buffered without mutating live press"
                        );
                    }
                    prop_assert!(overlay.take_result().is_none());
                    if foreign_reply {
                        p.reply.store(snip_win::ForegroundReply {
                            set: false,
                            observed: [GAME, FOREIGN].into(),
                        });
                        overlay
                            .state
                            .borrow_mut()
                            .on_foreground_done(p.generation, false);
                        prop_assert!(
                            !overlay.is_open(),
                            "foreign reply must discard buffered game drag and cancel immediately"
                        );
                        prop_assert!(matches!(
                            overlay.take_result(),
                            Some((OverlayResult::Cancelled, _))
                        ));
                    } else if clean_final_refusal {
                        p.reply.store(snip_win::ForegroundReply {
                            set: false,
                            observed: [GAME].into(),
                        });
                        {
                            let mut st = overlay.state.borrow_mut();
                            st.on_foreground_done(p.generation, false);
                            prop_assert_eq!(
                                st.session.as_ref().unwrap().activation,
                                Activation::Unfocused,
                                "clean final Show refusal must switch to unfocused hook input"
                            );
                            prop_assert!(
                                st.pending_game_pointer.is_none(),
                                "clean final Show refusal must drain pending_game_pointer"
                            );
                            if !complete_before_reply {
                                st.on_move(at(280, 220), true);
                                st.on_up(at(280, 220));
                            }
                        }
                        prop_assert!(
                            overlay
                                .state
                                .borrow()
                                .session
                                .as_ref()
                                .is_some_and(|s| s.selection.region().is_some()),
                            "astra_clean_final_show: clean final Show refusal must replay buffered drag (complete={complete_before_reply})"
                        );
                    } else {
                        p.reply.store(snip_win::ForegroundReply {
                            set: true,
                            observed: [GAME, overlay_hwnd].into(),
                        });
                        {
                            let mut st = overlay.state.borrow_mut();
                            st.on_foreground_done(p.generation, true);
                            prop_assert!(
                                st.pending_game_pointer.is_none(),
                                "successful Show notification must drain pending_game_pointer"
                            );
                            if !complete_before_reply {
                                st.on_move(at(280, 220), true);
                                st.on_up(at(280, 220));
                            }
                        }
                        prop_assert!(
                            overlay
                                .state
                                .borrow()
                                .session
                                .as_ref()
                                .is_some_and(|s| s.selection.region().is_some()),
                            "astra_complete_before_reply / astra_game_drag: buffered drag must produce selection on clean Show notification (complete={complete_before_reply})"
                        );
                    }
                    overlay.state.borrow_mut().close();
                    overlay.end_exit();
                    return Ok(());
                }
                OpenMode::GameSlotPublicationRace { check_input } => {
                    overlay.set_unified_overlay(false);
                    overlay.set_video(false, false);
                    overlay.set_full_screen_open_check(Some((GAME, true)));
                    overlay.set_full_screen_game(Some(Some(bounds)));
                    overlay.set_full_screen_app(Some(Some(bounds)));
                    FG.set(GAME);
                    LAST_FG_READ.set(GAME);
                    show_grey_rectangle(&mut overlay, &layout, true, Activation::Focused);
                    let unready_slot = {
                        let mut st = overlay.state.borrow_mut();
                        let sid = st.session.as_ref().unwrap().session_id;
                        st.fallback_to_unfocused();
                        let gen1_slot = st.cancelled_foreground.back().unwrap().reply.clone();
                        let clean_slot = snip_win::ForegroundReplySlot::new();
                        clean_slot.store(snip_win::ForegroundReply {
                            set: false,
                            observed: [GAME].into(),
                        });
                        let next_gen = st.foreground_generation + 99;
                        st.cancelled_foreground.push_back(CancelledForeground {
                            generation: next_gen,
                            session_id: sid,
                            shown_over: GAME,
                            cancelled_at: Instant::now(),
                            reply: clean_slot,
                        });
                        gen1_slot
                    };
                    RACE_INJECT.with(|c| *c.borrow_mut() = Some(unready_slot));
                    if check_input {
                        let allowed = overlay.state.borrow_mut().guard_game_input(false);
                        prop_assert!(
                            !allowed,
                            "astra_race: game slot publication race must never authorize non-Esc input"
                        );
                    } else {
                        let token = overlay.state.borrow_mut().guard_commit_result();
                        prop_assert!(
                            token.is_none(),
                            "astra_race: game slot publication race must never authorize a CommitToken"
                        );
                    }
                    RACE_INJECT.with(|c| *c.borrow_mut() = None);
                    overlay.state.borrow_mut().close();
                    overlay.end_exit();
                    return Ok(());
                }
                OpenMode::VerifiedGame { .. }
                | OpenMode::UnknownZeroGame { .. }
                | OpenMode::GameShowReplyPending
                | OpenMode::FocusedGame { .. }
                | OpenMode::FocusedClosingGame { .. }
                | OpenMode::GameCancelledPending { .. }
                | OpenMode::GamePromoteRefusalPending { .. } => {}
            }

            let mut foreign_observed = false;
            let unknown_zero_open = matches!(open_mode, OpenMode::UnknownZeroGame { .. });
            if !desktop_mode {
                overlay.set_unified_overlay(false);
                let show_reply_pending = matches!(open_mode, OpenMode::GameShowReplyPending);
                let confirm_focused = matches!(
                    open_mode,
                    OpenMode::FocusedGame { .. } | OpenMode::FocusedClosingGame { .. }
                );
                let closing_hidden = match open_mode {
                    OpenMode::FocusedClosingGame { already_hidden } => Some(already_hidden),
                    _ => None,
                };
                let post_confirm_fg = match open_mode {
                    OpenMode::FocusedGame { post_confirm_fg } => Some(post_confirm_fg),
                    _ => None,
                };
                let cancelled_pending_expire = match open_mode {
                    OpenMode::GameCancelledPending { expire_grace } => Some(expire_grace),
                    _ => None,
                };
                let promote_refusal_pending = matches!(
                    open_mode,
                    OpenMode::GamePromoteRefusalPending { .. }
                );
                let unknown_facet_hint = matches!(
                    open_mode,
                    OpenMode::UnknownZeroGame {
                        facet_hint: true,
                        ..
                    }
                );
                let (start_focused, video_mode, pre_show_fg) = match open_mode {
                    OpenMode::VerifiedGame {
                        start_focused,
                        video_mode,
                        pre_show_fg,
                    } => (start_focused, video_mode, pre_show_fg),
                    OpenMode::UnknownZeroGame {
                        start_focused,
                        video_mode,
                        pre_show_fg,
                        ..
                    } => (start_focused, video_mode, pre_show_fg),
                    OpenMode::GameShowReplyPending => (true, false, FgTarget::Game),
                    OpenMode::FocusedGame { .. } => (true, true, FgTarget::Game),
                    OpenMode::FocusedClosingGame { .. } => (true, false, FgTarget::Game),
                    OpenMode::GameCancelledPending { .. } => (true, false, FgTarget::Game),
                    OpenMode::GamePromoteRefusalPending { video_mode } => {
                        (false, video_mode, FgTarget::Game)
                    }
                    OpenMode::DesktopStable { .. }
                    | OpenMode::DesktopTimedOut
                    | OpenMode::GameDragBeforeReply { .. }
                    | OpenMode::GameSlotPublicationRace { .. } => {
                        unreachable!()
                    }
                };

                let initial_fg = resolve_fg(pre_show_fg);
                FG.set(initial_fg);
                LAST_FG_READ.set(initial_fg);
                foreign_observed = !unknown_zero_open && matches!(pre_show_fg, FgTarget::Foreign);

                overlay.set_video(video_mode, video_mode);
                if unknown_zero_open {
                    let hint_hwnd = if unknown_facet_hint { overlay_hwnd } else { 0 };
                    overlay.set_full_screen_open_check(Some((hint_hwnd, true)));
                    overlay.set_full_screen_game(Some(None));
                    overlay.set_full_screen_app(None);
                } else {
                    overlay.set_full_screen_open_check(Some((GAME, true)));
                    overlay.set_full_screen_game(Some(Some(bounds)));
                    overlay.set_full_screen_app(Some(Some(bounds)));
                }
                let frozen = grey_frozen(&mut overlay, &layout);
                overlay
                    .show_with(
                        frozen,
                        Vec::new(),
                        Mode::Rectangle,
                        true,
                        if start_focused {
                            Activation::Focused
                        } else {
                            Activation::Unfocused
                        },
                    )
                    .unwrap();
                if unknown_zero_open {
                    prop_assert!(
                        TAKE_QUEUE.with(|q| q.borrow().is_empty()),
                        "unverified game hint must decline acquisition and never queue a desktop or game helper"
                    );
                    prop_assert!(
                        !SYNC_TAKE_CALLED.get(),
                        "unverified game hint must never call synchronous take_foreground"
                    );
                    prop_assert!(
                        !EVER_CONFIRMED_CLIP.get(),
                        "unverified game hint must never release cursor clip"
                    );
                    prop_assert_eq!(
                        overlay.activation(),
                        Some(Activation::Unfocused),
                        "unverified game hint must stay unfocused until verified"
                    );
                }

                if show_reply_pending {
                    if let Some(req) = TAKE_QUEUE.with(|q| q.borrow_mut().pop()) {
                        let mut ops = ScriptedTakeOps {
                            reads: VecDeque::new(),
                            current_fg: GAME,
                            fallback_fg: GAME,
                            allow_set: true,
                            saw_foreign: false,
                            stole_foreign: false,
                            set_landed: false,
                        };
                        let (set, post) =
                            snip_win::run_foreground_helper_for_test(&req, &mut ops);
                        prop_assert!(set && post && ops.set_landed);
                        FG.set(overlay_hwnd);
                        LAST_FG_READ.set(overlay_hwnd);
                        take_completed.push(CompletedTake {
                            generation: req.wparam,
                            set,
                            post,
                            saw_foreign: false,
                            confirm_race: None,
                            hwnd: req.hwnd,
                            reply_slot: req.reply,
                        });
                    }
                } else if confirm_focused {
                    if let Some(req) = TAKE_QUEUE.with(|q| q.borrow_mut().pop()) {
                        prop_assert!(
                            req.restore_revoke.is_some(),
                            "game helper request must carry session restore_revoke"
                        );
                        let mut ops = ScriptedTakeOps {
                            reads: VecDeque::new(),
                            current_fg: GAME,
                            fallback_fg: GAME,
                            allow_set: true,
                            saw_foreign: false,
                            stole_foreign: false,
                            set_landed: false,
                        };
                        let (set, post) =
                            snip_win::run_foreground_helper_for_test(&req, &mut ops);
                        prop_assert!(set && post && ops.set_landed);
                        FG.set(overlay_hwnd);
                        LAST_FG_READ.set(overlay_hwnd);
                        overlay
                            .state
                            .borrow_mut()
                            .on_foreground_done(req.wparam, true);
                        prop_assert!(
                            req.reply.load().is_none() && !req.reply.is_ready(),
                            "on_foreground_done must consume reply slot on dispatch"
                        );
                    }
                    if let Some(already_hidden) = closing_hidden {
                        overlay.state.borrow_mut().finish_cancelled();
                        let _ = overlay.take_result();
                        prop_assert!(
                            overlay.state.borrow().exit.is_some(),
                            "FocusedClosingGame setup must enter exit fade"
                        );
                        if already_hidden {
                            FG_SCRIPT.with(|q| {
                                *q.borrow_mut() = VecDeque::from([overlay_hwnd, 0]);
                            });
                            FG.set(0);
                            LAST_FG_READ.set(0);
                            overlay.end_exit();
                            FG_SCRIPT.with(|q| q.borrow_mut().clear());
                            prop_assert!(
                                RESTORE_QUEUE
                                    .with(|q| q.borrow().iter().any(|r| r.allow_none_until.is_some())),
                                "already_hidden FocusedClosingGame setup must queue final hide restore with allow_none_until"
                            );
                        }
                    } else {
                        // Drag a real recording zone selection so subsequent `StartRecording`
                        // events reach `State::start_recording` directly under foreground races.
                        {
                            let mut st = overlay.state.borrow_mut();
                            st.on_down(at(100, 100));
                            st.on_move(at(280, 220), true);
                            st.on_up(at(280, 220));
                        }
                        prop_assert!(
                            overlay
                                .state
                                .borrow()
                                .session
                                .as_ref()
                                .is_some_and(|s| s.selection.region().is_some()),
                            "FocusedGame setup must hold an active recording zone selection"
                        );
                        if let Some(next_fg) = post_confirm_fg {
                            let fg = resolve_fg(next_fg);
                            FG.set(fg);
                            LAST_FG_READ.set(fg);
                        }
                    }
                } else if let Some(expire_grace) = cancelled_pending_expire {
                    // Downgrade focused game Show so its unpublished job enters `cancelled_foreground`.
                    overlay.state.borrow_mut().fallback_to_unfocused();
                    prop_assert!(
                        overlay.state.borrow().has_unresolved_foreground_job(),
                        "unpublished cancelled game job must count as unresolved"
                    );
                    prop_assert!(
                        overlay.state.borrow_mut().guard_commit_result().is_none(),
                        "unpublished cancelled game job must block commits"
                    );
                    if expire_grace {
                        let (old_gen, old_slot) = {
                            let mut st = overlay.state.borrow_mut();
                            let c = st.cancelled_foreground.back_mut().unwrap();
                            c.cancelled_at = Instant::now() - Duration::from_secs(1);
                            (c.generation, c.reply.clone())
                        };
                        overlay.state.borrow_mut().watch();
                        prop_assert!(
                            !overlay.is_open(),
                            "cancelled game job past CANCELLED_FOREGROUND_GRACE must close session"
                        );
                        prop_assert!(matches!(
                            overlay.take_result(),
                            Some((OverlayResult::Cancelled, _))
                        ));
                        // Open a brand-new game session and deliver a late FOREIGN reply for
                        // `old_gen`: strict session fencing must keep the newer session intact!
                        overlay.end_exit();
                        TAKE_QUEUE.with(|q| q.borrow_mut().clear());
                        FG.set(GAME);
                        LAST_FG_READ.set(GAME);
                        overlay.set_full_screen_open_check(Some((GAME, true)));
                        overlay.set_full_screen_game(Some(Some(bounds)));
                        let frozen_next = grey_frozen(&mut overlay, &layout);
                        overlay
                            .show_with(
                                frozen_next,
                                Vec::new(),
                                Mode::Rectangle,
                                true,
                                Activation::Focused,
                            )
                            .unwrap();
                        if let Some(req_next) = TAKE_QUEUE.with(|q| q.borrow_mut().pop()) {
                            req_next.reply.store(snip_win::ForegroundReply {
                                set: true,
                                observed: [GAME, overlay_hwnd].into(),
                            });
                            FG.set(overlay_hwnd);
                            LAST_FG_READ.set(overlay_hwnd);
                            overlay
                                .state
                                .borrow_mut()
                                .on_foreground_done(req_next.wparam, true);
                        }
                        old_slot.store(snip_win::ForegroundReply {
                            set: false,
                            observed: [GAME, FOREIGN].into(),
                        });
                        overlay
                            .state
                            .borrow_mut()
                            .on_foreground_done(old_gen, false);
                        prop_assert!(
                            overlay.is_open() && !overlay.state.borrow().restore_revoked,
                            "late FOREIGN reply from an earlier stalled session must be fenced from newer game session"
                        );
                        // Also verify fencing when an earlier downgraded session closed normally
                        // via Esc (leaving `cancelled.shown_over == GAME` non-zero) and its late
                        // worker reply arrives carrying FOREIGN during a newer focused game session.
                        overlay.state.borrow_mut().close();
                        overlay.end_exit();
                        TAKE_QUEUE.with(|q| q.borrow_mut().clear());
                        FG.set(GAME);
                        LAST_FG_READ.set(GAME);
                        overlay.set_full_screen_open_check(Some((GAME, true)));
                        overlay.set_full_screen_game(Some(Some(bounds)));
                        let frozen_esc = grey_frozen(&mut overlay, &layout);
                        overlay
                            .show_with(
                                frozen_esc,
                                Vec::new(),
                                Mode::Rectangle,
                                true,
                                Activation::Focused,
                            )
                            .unwrap();
                        overlay.state.borrow_mut().fallback_to_unfocused();
                        let (esc_gen, esc_slot) = {
                            let st = overlay.state.borrow();
                            let c = st.cancelled_foreground.back().unwrap();
                            (c.generation, c.reply.clone())
                        };
                        overlay.state.borrow_mut().finish_cancelled();
                        let _ = overlay.take_result();
                        overlay.end_exit();
                        TAKE_QUEUE.with(|q| q.borrow_mut().clear());
                        FG.set(GAME);
                        LAST_FG_READ.set(GAME);
                        overlay.set_full_screen_open_check(Some((GAME, true)));
                        overlay.set_full_screen_game(Some(Some(bounds)));
                        let frozen_next2 = grey_frozen(&mut overlay, &layout);
                        overlay
                            .show_with(
                                frozen_next2,
                                Vec::new(),
                                Mode::Rectangle,
                                true,
                                Activation::Focused,
                            )
                            .unwrap();
                        if let Some(req_next2) = TAKE_QUEUE.with(|q| q.borrow_mut().pop()) {
                            req_next2.reply.store(snip_win::ForegroundReply {
                                set: true,
                                observed: [GAME, overlay_hwnd].into(),
                            });
                            FG.set(overlay_hwnd);
                            LAST_FG_READ.set(overlay_hwnd);
                            overlay
                                .state
                                .borrow_mut()
                                .on_foreground_done(req_next2.wparam, true);
                        }
                        esc_slot.store(snip_win::ForegroundReply {
                            set: false,
                            observed: [GAME, FOREIGN].into(),
                        });
                        overlay
                            .state
                            .borrow_mut()
                            .on_foreground_done(esc_gen, false);
                        prop_assert!(
                            overlay.is_open() && !overlay.state.borrow().restore_revoked,
                            "late FOREIGN reply from an Esc-closed prior session must be fenced from newer game session"
                        );
                        overlay.state.borrow_mut().close();
                        overlay.end_exit();
                        return Ok(());
                    }
                } else if promote_refusal_pending {
                    // A final clean Promote refusal is published
                    // before notification; pointer-down must leave refusal pending with no result.
                    overlay.state.borrow_mut().promote_to_focused();
                    let req = TAKE_QUEUE
                        .with(|q| q.borrow_mut().pop())
                        .expect("promote queued");
                    {
                        let mut st = overlay.state.borrow_mut();
                        let p = st.foreground_pending.as_mut().unwrap();
                        p.attempts = FOREGROUND_HELPER_MAX_ATTEMPTS;
                        p.reply.store(snip_win::ForegroundReply {
                            set: false,
                            observed: [GAME].into(),
                        });
                        st.on_down(at(100, 100));
                        prop_assert!(
                            st.foreground_pending.is_some(),
                            "pointer-down must leave final Promote refusal pending"
                        );
                    }
                    prop_assert!(
                        overlay.is_open() && overlay.take_result().is_none(),
                        "pointer-down before notification must commit no result"
                    );
                    take_completed.push(CompletedTake {
                        generation: req.wparam,
                        set: false,
                        post: true,
                        saw_foreign: false,
                        confirm_race: None,
                        hwnd: req.hwnd,
                        reply_slot: req.reply,
                    });
                }
            }

            if foreign_observed {
                prop_assert!(
                    !overlay.is_open(),
                    "foreign switch during freeze must cancel before showing"
                );
            }

            let check_invariants = |overlay: &mut Overlay,
                                    foreign_observed: bool,
                                    unknown_zero_open: bool|
             -> Result<(), TestCaseError> {
                prop_assert!(
                    !BAD_CLIP_RELEASE.get(),
                    "free_clip must ONLY run when live foreground ownership is confirmed"
                );
                if !unknown_zero_open && !desktop_mode {
                    prop_assert!(
                        !SYNC_RESTORE_CALLED.get(),
                        "game session must never invoke synchronous UI-thread restore_foreground"
                    );
                }
                let bad_take = TAKE_QUEUE.with(|q| {
                    q.borrow()
                        .iter()
                        .any(|r| r.expected_foreground == FOREIGN || r.expected_foreground == 0)
                });
                prop_assert!(
                    !bad_take,
                    "helper take request must never target FOREIGN or 0"
                );
                let bad_restore = RESTORE_QUEUE.with(|q| {
                    q.borrow()
                        .iter()
                        .any(|r| r.target == FOREIGN || r.target == 0)
                });
                prop_assert!(
                    !bad_restore,
                    "helper restore request must never target FOREIGN or 0"
                );
                if let Some(s) = overlay.state.borrow().session.as_ref() {
                    prop_assert_ne!(
                        s.shown_over,
                        FOREIGN,
                        "session must never adopt a foreign window as shown_over"
                    );
                    if unknown_zero_open {
                        prop_assert_eq!(
                            s.shown_over,
                            0,
                            "unknown (0, true) open must never adopt any HWND as shown_over"
                        );
                    }
                    if !s.had_focus {
                        if !desktop_mode {
                            prop_assert!(
                                s.activation == Activation::Unfocused
                                    || overlay.state.borrow().wants_hook_escape(),
                                "Esc must stay routed through hook whenever ownership is not confirmed"
                            );
                        }
                    } else if !desktop_mode {
                        prop_assert!(
                            EVER_CONFIRMED_CLIP.get(),
                            "had_focus must never be true without confirmed overlay ownership"
                        );
                        let sid = s.session_id;
                        let st = overlay.state.borrow();
                        let oracle_unresolved = st
                            .foreground_pending
                            .as_ref()
                            .is_some_and(|p| {
                                (p.over_game || p.purpose == ForegroundPurpose::Promote)
                                    && p.session_id == sid
                            })
                            || st.cancelled_foreground.iter().any(|c| {
                                c.session_id == sid && !c.reply.is_ready()
                            });
                        prop_assert!(
                            !oracle_unresolved,
                            "had_focus must never be true while any session game foreground job is unresolved"
                        );
                    }
                }
                if foreign_observed {
                    let result = overlay.take_result();
                    prop_assert!(
                        !matches!(
                            result,
                            Some((
                                OverlayResult::Copy(..)
                                    | OverlayResult::Record(..)
                                    | OverlayResult::SaveAs(..)
                                    | OverlayResult::Pin(..),
                                _
                            ))
                        ),
                        "confirmed foreign switch must never commit Copy/Record/SaveAs/Pin"
                    );
                }
                Ok(())
            };

            check_invariants(&mut overlay, foreign_observed, unknown_zero_open)?;

            for ev in events {
                let (pending_has_completed_foreign, oracle_job_unresolved) = {
                    let st = overlay.state.borrow();
                    let sid = st
                        .session
                        .as_ref()
                        .map_or(st.current_session_id, |s| s.session_id);
                    let completed_foreign = st.foreground_pending.as_ref().is_some_and(|p| {
                        (p.over_game || p.purpose == ForegroundPurpose::Promote)
                            && take_completed
                                .iter()
                                .any(|c| c.generation == p.generation && c.saw_foreign)
                    }) || st.cancelled_foreground.iter().any(|c| {
                        c.session_id == sid
                            && take_completed
                                .iter()
                                .any(|done| done.generation == c.generation && done.saw_foreign)
                    });
                    let unresolved = st
                        .foreground_pending
                        .as_ref()
                        .is_some_and(|p| {
                            (p.over_game || p.purpose == ForegroundPurpose::Promote)
                                && (st.session.is_none() || p.session_id == sid)
                        })
                        || st
                            .cancelled_foreground
                            .iter()
                            .any(|c| c.session_id == sid && !c.reply.is_ready());
                    (completed_foreign, unresolved)
                };
                match ev {
                    FgEvent::SwitchFg(target) => {
                        FG_SCRIPT.with(|q| q.borrow_mut().clear());
                        let next = resolve_fg(target);
                        FG.set(next);
                        LAST_FG_READ.set(next);
                    }
                    FgEvent::SelectOverGame => {
                        // When a clean, successful game Show reply is published
                        // and waiting for dispatch, starting a drag right before `on_foreground_done`
                        // must still produce a selection.
                        let ready_clean_show = if overlay.is_open()
                            && !unknown_zero_open
                            && !desktop_mode
                            && !foreign_observed
                            && !pending_has_completed_foreign
                            && FG.get() == overlay_hwnd
                        {
                            let st = overlay.state.borrow();
                            let sid = st.session.as_ref().map_or(0, |s| s.session_id);
                            let no_unreplied_cancelled = !st
                                .cancelled_foreground
                                .iter()
                                .any(|c| c.session_id == sid && !c.reply.is_ready());
                            st.foreground_pending.as_ref().and_then(|p| {
                                (no_unreplied_cancelled
                                    && p.purpose == ForegroundPurpose::Show
                                    && p.reply.inspect(|r| r.set) == Some(true))
                                .then_some(p.generation)
                            })
                        } else {
                            None
                        };
                        if let Some(generation) = ready_clean_show {
                            overlay.state.borrow_mut().on_down(at(100, 100));
                            prop_assert!(
                                overlay.state.borrow().foreground_pending.is_none()
                                    && overlay
                                        .state
                                        .borrow()
                                        .session
                                        .as_ref()
                                        .is_some_and(|s| s.had_focus && s.press.is_some()),
                                "clean published Show reply must be eagerly dispatched on mouse-down"
                            );
                            take_completed.retain(|c| c.generation != generation);
                            overlay
                                .state
                                .borrow_mut()
                                .on_foreground_done(generation, true);
                            overlay.state.borrow_mut().on_move(at(280, 220), true);
                            overlay.state.borrow_mut().on_up(at(280, 220));
                            prop_assert!(
                                overlay
                                    .state
                                    .borrow()
                                    .session
                                    .as_ref()
                                    .is_some_and(|s| s.selection.region().is_some()),
                                "legitimate game drag with clean published Show reply awaiting dispatch must produce selection"
                            );
                        } else if overlay.is_open()
                            && (FG.get() == bound_app || FG.get() == overlay_hwnd)
                            && !unknown_zero_open
                            && !oracle_job_unresolved
                        {
                            pointer_drag(&overlay, at(100, 100), at(280, 220));
                        }
                    }
                    FgEvent::CommitInput(kind) => {
                        if overlay.is_open() {
                            let fg_now = FG.get();
                            let job_in_flight = oracle_job_unresolved;
                            let guarded = overlay.state.borrow().needs_bound_guard();
                            if !unknown_zero_open
                                && ((guarded && fg_now == FOREIGN) || pending_has_completed_foreign)
                            {
                                foreign_observed = true;
                            }
                            let unfocused = overlay.activation() == Some(Activation::Unfocused);
                            match kind {
                                CommitKind::HookEnter => {
                                    if unfocused {
                                        overlay.on_hook_key(enter);
                                    } else {
                                        overlay.state.borrow_mut().on_key(VK_RETURN.0, NO_MODS);
                                    }
                                }
                                CommitKind::HookCtrlC => {
                                    if unfocused {
                                        overlay.on_hook_key(ctrl_c);
                                    } else {
                                        overlay.state.borrow_mut().on_key(b'C'.into(), CTRL);
                                    }
                                }
                                CommitKind::DirectCopy => {
                                    let mut st = overlay.state.borrow_mut();
                                    if let Some(token) = st.guard_commit_result() {
                                        st.finish_result(
                                            OverlayResult::Copy(Region::Rect(bounds), None),
                                            token,
                                        );
                                    }
                                }
                                CommitKind::StartRecording => {
                                    overlay.state.borrow_mut().start_recording();
                                }
                            }
                            if !unknown_zero_open
                                && ((guarded && fg_now == FOREIGN) || pending_has_completed_foreign)
                            {
                                prop_assert!(
                                    !overlay.is_open(),
                                    "input/commit after live or undispatched worker FOREIGN must cancel immediately"
                                );
                            }
                            if job_in_flight
                                || (!unknown_zero_open && guarded && (fg_now == FOREIGN || fg_now == 0))
                                || (unknown_zero_open && guarded && fg_now != overlay_hwnd)
                            {
                                let res = overlay.take_result();
                                prop_assert!(
                                    !matches!(
                                        res,
                                        Some((
                                            OverlayResult::Copy(..)
                                                | OverlayResult::Record(..)
                                                | OverlayResult::SaveAs(..)
                                                | OverlayResult::Pin(..),
                                            _
                                        ))
                                    ),
                                    "no commit allowed while job_in_flight={job_in_flight}, FOREIGN, Null, or guarded Unknown"
                                );
                            } else {
                                let _ = overlay.take_result();
                            }
                        }
                    }
                    FgEvent::WatchTick {
                        timed_out,
                        mid_tick_fg,
                    } => {
                        let was_open = overlay.is_open();
                        let job_in_flight = oracle_job_unresolved;
                        let will_repair_focus = was_open
                            && !job_in_flight
                            && !pending_has_completed_foreign
                            && FG.get() == overlay_hwnd
                            && overlay.state.borrow().session.as_ref().is_some_and(|s| {
                                s.activation == Activation::Focused
                                    && s.had_focus
                                    && s.shell == ShellCheck::Idle
                            });
                        let timed_out_game_or_promote = was_open
                            && timed_out
                            && overlay
                                .state
                                .borrow()
                                .foreground_pending
                                .as_ref()
                                .is_some_and(|p| {
                                    p.over_game || p.purpose == ForegroundPurpose::Promote
                                });
                        if timed_out
                            && let Some(p) = overlay.state.borrow_mut().foreground_pending.as_mut()
                        {
                            p.since = Instant::now() - Duration::from_millis(600);
                        }
                        let cur = FG.get();
                        let second_fg = mid_tick_fg.map(resolve_fg);
                        let mid_tick_foreign = will_repair_focus
                            && !desktop_mode
                            && !unknown_zero_open
                            && second_fg == Some(FOREIGN);
                        if was_open
                            && !desktop_mode
                            && !unknown_zero_open
                            && (cur == FOREIGN || pending_has_completed_foreign || mid_tick_foreign)
                        {
                            foreign_observed = true;
                        }
                        if let Some(second) = second_fg {
                            FG_SCRIPT.with(|q| {
                                *q.borrow_mut() = VecDeque::from([cur, second]);
                            });
                        }
                        overlay.state.borrow_mut().watch();
                        FG_SCRIPT.with(|q| q.borrow_mut().clear());
                        if was_open
                            && !desktop_mode
                            && !unknown_zero_open
                            && (cur == FOREIGN || pending_has_completed_foreign || mid_tick_foreign)
                        {
                            prop_assert!(
                                !overlay.is_open(),
                                "watch tick with live, mid-tick repair_focus, or undispatched worker FOREIGN must cancel immediately"
                            );
                            if mid_tick_foreign {
                                prop_assert!(
                                    overlay.state.borrow().session_restore_revoke.is_revoked(),
                                    "mid-tick Foreign in repair_focus must permanently revoke restore"
                                );
                            }
                        }
                        if timed_out_game_or_promote {
                            prop_assert!(
                                !overlay.is_open(),
                                "timed-out game Show or Promote helper job must close fail-closed"
                            );
                        }
                        if timed_out && job_in_flight {
                            let res = overlay.take_result();
                            prop_assert!(
                                !matches!(
                                    res,
                                    Some((
                                        OverlayResult::Copy(..)
                                            | OverlayResult::Record(..)
                                            | OverlayResult::SaveAs(..)
                                            | OverlayResult::Pin(..),
                                        _
                                    ))
                                ),
                                "UI timeout must NEVER commit Copy/Record/SaveAs/Pin"
                            );
                        }
                    }
                    FgEvent::TriggerPromote => {
                        let was_open = overlay.is_open();
                        let was_unfocused = overlay.activation() == Some(Activation::Unfocused);
                        let fg_before = FG.get();
                        let guarded = overlay.state.borrow().needs_bound_guard();
                        if was_open
                            && !unknown_zero_open
                            && ((was_unfocused && guarded && fg_before == FOREIGN)
                                || pending_has_completed_foreign)
                        {
                            foreign_observed = true;
                        }
                        overlay.state.borrow_mut().promote_to_focused();
                        if was_open
                            && !unknown_zero_open
                            && ((was_unfocused && guarded && fg_before == FOREIGN)
                                || pending_has_completed_foreign)
                        {
                            prop_assert!(
                                !overlay.is_open(),
                                "promote with live or undispatched worker FOREIGN must cancel immediately"
                            );
                        }
                        if was_open && unknown_zero_open && fg_before != overlay_hwnd {
                            let res = overlay.take_result();
                            prop_assert!(
                                !matches!(
                                    res,
                                    Some((OverlayResult::Copy(..) | OverlayResult::Record(..), _))
                                ),
                                "promote under Unknown (0, true) owner must never commit Copy/Record"
                            );
                        }
                    }
                    FgEvent::CompleteTakeWorker {
                        pick,
                        behavior,
                        post_worker_fg,
                    } => {
                        let req = TAKE_QUEUE.with(|q| {
                            let mut q = q.borrow_mut();
                            if q.is_empty() {
                                None
                            } else {
                                let idx = usize::from(pick) % q.len();
                                Some(q.remove(idx))
                            }
                        });
                        if let Some(req) = req {
                            let mut ops = match behavior {
                                WorkerBehavior::Normal => ScriptedTakeOps {
                                    reads: VecDeque::new(),
                                    current_fg: FG.get(),
                                    fallback_fg: FG.get(),
                                    allow_set: true,
                                    saw_foreign: false,
                                    stole_foreign: false,
                                    set_landed: false,
                                },
                                WorkerBehavior::BackoffForeignThenReturnGame => ScriptedTakeOps {
                                    reads: VecDeque::from([bound_app, bound_app, bound_app, FOREIGN]),
                                    current_fg: bound_app,
                                    fallback_fg: FOREIGN,
                                    allow_set: false,
                                    saw_foreign: false,
                                    stole_foreign: false,
                                    set_landed: false,
                                },
                                WorkerBehavior::RefusedByGame => ScriptedTakeOps {
                                    reads: VecDeque::new(),
                                    current_fg: FG.get(),
                                    fallback_fg: FG.get(),
                                    allow_set: false,
                                    saw_foreign: false,
                                    stole_foreign: false,
                                    set_landed: false,
                                },
                                WorkerBehavior::SucceedWithConfirmRace(_) => ScriptedTakeOps {
                                    reads: VecDeque::new(),
                                    current_fg: FG.get(),
                                    fallback_fg: FG.get(),
                                    allow_set: true,
                                    saw_foreign: false,
                                    stole_foreign: false,
                                    set_landed: false,
                                },
                            };
                            let (set, post) =
                                snip_win::run_foreground_helper_for_test(&req, &mut ops);
                            if req.over_game {
                                prop_assert!(
                                    !ops.stole_foreign,
                                    "real game foreground helper worker must never call SetForegroundWindow while FOREIGN is in front"
                                );
                            }
                            if ops.set_landed {
                                FG.set(req.hwnd);
                                LAST_FG_READ.set(req.hwnd);
                            }
                            if matches!(behavior, WorkerBehavior::BackoffForeignThenReturnGame) {
                                // Bound app returns BEFORE the UI dispatches `on_foreground_done`.
                                FG.set(bound_app);
                                LAST_FG_READ.set(bound_app);
                            } else if let Some(next_t) = post_worker_fg {
                                let next = resolve_fg(next_t);
                                FG.set(next);
                                LAST_FG_READ.set(next);
                            }
                            let saw_foreign = ops.saw_foreign
                                || req
                                    .reply
                                    .load()
                                    .is_some_and(|r| r.observed.contains(&FOREIGN));
                            let active_or_cancelled_same_session = {
                                let st = overlay.state.borrow();
                                let sid = st
                                    .session
                                    .as_ref()
                                    .map_or(st.current_session_id, |s| s.session_id);
                                st.foreground_pending
                                    .as_ref()
                                    .is_some_and(|p| p.generation == req.wparam)
                                    || st
                                        .cancelled_foreground
                                        .iter()
                                        .any(|c| c.generation == req.wparam && c.session_id == sid)
                            };
                            if overlay.is_open()
                                && req.over_game
                                && active_or_cancelled_same_session
                                && !unknown_zero_open
                                && saw_foreign
                            {
                                foreign_observed = true;
                            }
                            let confirm_race = match behavior {
                                WorkerBehavior::SucceedWithConfirmRace(race_t) if set && post => {
                                    Some(race_t)
                                }
                                _ => None,
                            };
                            // Separated from dispatch: leave completed reply queued so intervening
                            // UI ticks/inputs/timeouts run BEFORE `on_foreground_done`.
                            take_completed.push(CompletedTake {
                                generation: req.wparam,
                                set,
                                post,
                                saw_foreign,
                                confirm_race,
                                hwnd: req.hwnd,
                                reply_slot: req.reply,
                            });
                        }
                    }
                    FgEvent::DispatchTakeReply { pick } => {
                        if !take_completed.is_empty() {
                            let idx = usize::from(pick) % take_completed.len();
                            let done = take_completed.remove(idx);
                            let was_open = overlay.is_open();
                            let active_pending_gen = overlay
                                .state
                                .borrow()
                                .foreground_pending
                                .as_ref()
                                .map(|p| p.generation);
                            let is_active_pending =
                                was_open && active_pending_gen == Some(done.generation);
                            let is_in_cancelled = overlay
                                .state
                                .borrow()
                                .cancelled_foreground
                                .iter()
                                .any(|c| c.generation == done.generation);
                            if let Some(race_t) = done.confirm_race {
                                let race_fg = resolve_fg(race_t);
                                FG_SCRIPT.with(|q| {
                                    *q.borrow_mut() = VecDeque::from([done.hwnd, race_fg]);
                                });
                                FG.set(race_fg);
                                if is_active_pending
                                    && !unknown_zero_open
                                    && !desktop_mode
                                    && race_fg == FOREIGN
                                {
                                    foreign_observed = true;
                                }
                            }
                            if is_active_pending
                                && !desktop_mode
                                && !unknown_zero_open
                                && (done.saw_foreign
                                    || (done.confirm_race.is_none() && FG.get() == FOREIGN))
                            {
                                foreign_observed = true;
                            }
                            let restores_before = RESTORE_QUEUE.with(|q| q.borrow().len());
                            if done.post {
                                overlay
                                    .state
                                    .borrow_mut()
                                    .on_foreground_done(done.generation, done.set);
                                if is_active_pending || is_in_cancelled {
                                    prop_assert!(
                                        done.reply_slot.load().is_none()
                                            && !done.reply_slot.is_ready(),
                                        "on_foreground_done must consume the published Take reply"
                                    );
                                }
                            }
                            FG_SCRIPT.with(|q| q.borrow_mut().clear());
                            if is_active_pending
                                && !desktop_mode
                                && !unknown_zero_open
                                && done.saw_foreign
                                && done.post
                            {
                                prop_assert!(
                                    !overlay.is_open(),
                                    "dispatching a game worker reply that observed FOREIGN must cancel immediately"
                                );
                            }
                            if foreign_observed {
                                prop_assert_eq!(
                                    RESTORE_QUEUE.with(|q| q.borrow().len()),
                                    restores_before,
                                    "no restore may be queued after a confirmed foreign switch"
                                );
                            }
                        }
                    }
                    FgEvent::CompleteRestoreWorker {
                        pick,
                        expired,
                        fg_override,
                    } => {
                        let req = RESTORE_QUEUE.with(|q| {
                            let mut q = q.borrow_mut();
                            if q.is_empty() {
                                None
                            } else {
                                let idx = usize::from(pick) % q.len();
                                Some(q.remove(idx))
                            }
                        });
                        if let Some(req) = req {
                            let fg_before = fg_override.map_or_else(|| FG.get(), resolve_fg);
                            let had_live_newer_take = {
                                let st = overlay.state.borrow();
                                st.session.is_some()
                                    && st
                                        .foreground_pending
                                        .as_ref()
                                        .is_some_and(|p| p.generation > req.take_generation)
                            };
                            let confirmed_focused = overlay
                                .state
                                .borrow()
                                .session
                                .as_ref()
                                .is_some_and(|s| s.activation == Activation::Focused && s.had_focus);
                            let sim_now = if expired {
                                Instant::now() + Duration::from_secs(5)
                            } else {
                                Instant::now()
                            };
                            let was_live = req.token.is_live();
                            let mut ops = ScriptedRestoreOps {
                                fg: fg_before,
                                now: sim_now,
                                set_called: false,
                            };
                            let ok = snip_win::run_restore_foreground_for_test(&req, &mut ops);
                            if fg_before == FOREIGN && was_live {
                                // Worker observed FOREIGN -> must have tripped session restore_revoke.
                                prop_assert!(
                                    req.restore_revoke.is_revoked(),
                                    "restore worker observing FOREIGN must revoke session restore (target={:#x} fg={:#x} ours={:?} live={} ok={} reply={:?})",
                                    req.target,
                                    fg_before,
                                    req.expected_ours,
                                    was_live,
                                    ok,
                                    req.reply.load()
                                );
                                foreign_observed = true;
                            }
                            if req.restore_revoke.is_revoked() {
                                foreign_observed = true;
                            }
                            if ops.set_called {
                                prop_assert!(
                                    !(had_live_newer_take && fg_before == overlay_hwnd),
                                    "live restore must never undo a live newer pending take"
                                );
                                prop_assert!(
                                    !(confirmed_focused && fg_before == overlay_hwnd),
                                    "live restore must never undo confirmed overlay focus"
                                );
                                prop_assert_ne!(
                                    fg_before,
                                    FOREIGN,
                                    "restore must never steal foreground from FOREIGN"
                                );
                                prop_assert!(
                                    !(fg_before == 0 && expired),
                                    "expired allow_none_until must never restore on null foreground"
                                );
                                prop_assert!(
                                    !foreign_observed,
                                    "restore must never execute after a confirmed foreign switch"
                                );
                                FG.set(ops.fg);
                                LAST_FG_READ.set(ops.fg);
                            }
                            // Separated from dispatch: leave `on_restore_done` pending so hide/input
                            // can race against the undispatched reply slot.
                            restore_completed.push(CompletedRestore {
                                wparam: req.wparam,
                                msg: req.msg,
                                ok,
                                reply_slot: req.reply,
                            });
                        }
                    }
                    FgEvent::DispatchRestoreReply { pick } => {
                        if !restore_completed.is_empty() {
                            let idx = usize::from(pick) % restore_completed.len();
                            let done = restore_completed.remove(idx);
                            if done.msg != 0 {
                                let is_active_restore = overlay
                                    .state
                                    .borrow()
                                    .exit_restore_pending
                                    .as_ref()
                                    .is_some_and(|r| r.generation == done.wparam);
                                overlay
                                    .state
                                    .borrow_mut()
                                    .on_restore_done(done.wparam, done.ok);
                                if is_active_restore {
                                    prop_assert!(
                                        done.reply_slot.load().is_none()
                                            && !done.reply_slot.is_ready(),
                                        "on_restore_done must consume the published Restore reply"
                                    );
                                }
                            }
                        }
                    }
                    FgEvent::CloseOrHide(kind) => {
                        let restores_before = RESTORE_QUEUE.with(|q| q.borrow().len());
                        let fg_before = FG.get();
                        match kind {
                            CloseKind::FocusLeft => {
                                if overlay.is_open() {
                                    foreign_observed = true;
                                    overlay
                                        .state
                                        .borrow_mut()
                                        .cancel_by(Cancel::FocusLeft);
                                }
                            }
                            CloseKind::ForegroundChanged => {
                                if overlay.is_open() {
                                    foreign_observed = true;
                                    overlay
                                        .state
                                        .borrow_mut()
                                        .cancel(CloseReason::ForegroundChanged);
                                }
                            }
                            CloseKind::UserEsc => {
                                if overlay.is_open() {
                                    overlay.state.borrow_mut().finish_cancelled();
                                }
                            }
                            CloseKind::CloseAndHide => {
                                if overlay.is_open() {
                                    overlay.state.borrow_mut().finish_cancelled();
                                    let had_exit = overlay.state.borrow().exit.is_some();
                                    overlay.end_exit();
                                    if had_exit && fg_before == overlay_hwnd {
                                        FG.set(0);
                                        LAST_FG_READ.set(0);
                                    }
                                }
                            }
                            CloseKind::EndExit => {
                                let had_exit = overlay.state.borrow().exit.is_some();
                                overlay.end_exit();
                                let new_restores = RESTORE_QUEUE.with(|q| {
                                    q.borrow()[restores_before..].to_vec()
                                });
                                if foreign_observed {
                                    prop_assert!(
                                        new_restores.is_empty(),
                                        "hide() after confirmed foreign switch must NEVER queue restore"
                                    );
                                }
                                if fg_before != overlay_hwnd {
                                    prop_assert!(
                                        new_restores.is_empty(),
                                        "hide() must NEVER queue restore unless FG == overlay_hwnd"
                                    );
                                }
                                for r in &new_restores {
                                    prop_assert!(
                                        r.allow_none_until.is_some(),
                                        "hide() restore after proving overlay ownership grants allow_none_until"
                                    );
                                }
                                if had_exit && fg_before == overlay_hwnd {
                                    FG.set(0);
                                    LAST_FG_READ.set(0);
                                }
                            }
                            CloseKind::EndExitOnNull => {
                                // Models pre-existing null foreground (`0`) at hide() time.
                                // `hide()` must never
                                // authorize a restore when Facet did not own foreground before
                                // `ShowWindow(SW_HIDE)`.
                                if overlay.state.borrow().exit.is_some() {
                                    FG_SCRIPT.with(|q| q.borrow_mut().clear());
                                    FG.set(0);
                                    LAST_FG_READ.set(0);
                                    overlay.end_exit();
                                    let new_restores = RESTORE_QUEUE.with(|q| {
                                        q.borrow()[restores_before..].to_vec()
                                    });
                                    prop_assert!(
                                        new_restores.is_empty(),
                                        "pre-existing null foreground at hide() must NEVER queue a restore"
                                    );
                                }
                            }
                            CloseKind::EndExitLateForeign => {
                                // Hide sees overlay_hwnd at its
                                // pre-hide check, then FOREIGN immediately after hiding.
                                if overlay.state.borrow().exit.is_some() && !unknown_zero_open {
                                    FG_SCRIPT.with(|q| {
                                        *q.borrow_mut() = VecDeque::from([overlay_hwnd, FOREIGN]);
                                    });
                                    FG.set(FOREIGN);
                                    overlay.end_exit();
                                    let saw_late_foreign =
                                        FG_SCRIPT.with(|q| q.borrow().is_empty());
                                    FG_SCRIPT.with(|q| q.borrow_mut().clear());
                                    if saw_late_foreign {
                                        foreign_observed = true;
                                    }
                                    let new_restores = RESTORE_QUEUE.with(|q| {
                                        let mut q = q.borrow_mut();
                                        q.split_off(restores_before)
                                    });
                                    prop_assert!(
                                        new_restores.is_empty(),
                                        "hide seeing FOREIGN after SW_HIDE must NEVER queue a null-allowance restore"
                                    );
                                    FG.set(0);
                                    LAST_FG_READ.set(0);
                                }
                            }
                        }
                        if foreign_observed && !matches!(kind, CloseKind::EndExitLateForeign) {
                            prop_assert_eq!(
                                RESTORE_QUEUE.with(|q| q.borrow().len()),
                                restores_before,
                                "no restore may be queued on close/hide after foreign loss"
                            );
                        }
                    }
                    FgEvent::PressEsc => {
                        if overlay.is_open() {
                            let hooked = overlay.activation() == Some(Activation::Unfocused)
                                || overlay.wants_hook_escape();
                            if hooked {
                                overlay.on_hook_key(esc);
                                if overlay.is_open() {
                                    overlay.on_hook_key(esc);
                                }
                                prop_assert!(
                                    !overlay.is_open(),
                                    "hook Esc must always close an open overlay (even with job in flight)"
                                );
                            } else if FG.get() == overlay_hwnd {
                                overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS);
                                if overlay.is_open() {
                                    overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS);
                                }
                                prop_assert!(
                                    !overlay.is_open(),
                                    "focused overlay Esc must close when overlay owns foreground"
                                );
                            } else if !desktop_mode {
                                prop_assert!(
                                    EVER_CONFIRMED_CLIP.get(),
                                    "Esc lost: hook disabled without ever confirming live overlay ownership!"
                                );
                            }
                            let res = overlay.take_result();
                            prop_assert!(
                                !matches!(
                                    res,
                                    Some((OverlayResult::Copy(..) | OverlayResult::Record(..), _))
                                ),
                                "Esc must never produce Copy or Record"
                            );
                        }
                    }
                }
                check_invariants(&mut overlay, foreign_observed, unknown_zero_open)?;
            }

            overlay.state.borrow_mut().close();
            overlay.end_exit();
            Ok(())
        })
        .unwrap();
}

#[test]
fn game_foreground_state_machine_invariants_hold_under_random_interleavings() {
    // A fixed ChaCha seed makes the 896 cases reproducible in CI.
    let seed = [
        0x53, 0x4E, 0x49, 0x50, 0x50, 0x37, 0x46, 0x47, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
        0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07,
        0x08, 0x09,
    ];
    run_game_foreground_proptest(seed, 896);
}

/// Unified `Win+Shift+R` (`Mode::FullScreen`)
/// requires a positive live foreground check confirming the verified bound game owns foreground
/// right at commit time; fails closed on null (`0`), foreign, or `(0, true)`.
#[test]
fn p7_unified_full_screen_record_requires_positive_game_foreground() {
    const OTHER: isize = 0x7781;
    let bounds = rect(0, 0, 640, 360);

    for (label, checked, game_bounds, live_fg, expect_record) in [
        ("verified-game-then-null", GAME, Some(bounds), 0, false),
        (
            "verified-game-then-foreign",
            GAME,
            Some(bounds),
            OTHER,
            false,
        ),
        ("unverified-zero-then-other", 0, Some(bounds), OTHER, false),
        ("unverified-no-bounds-then-other", 0, None, OTHER, false),
        ("unverified-zero-then-null", 0, None, 0, false),
        ("unverified-zero-then-game", 0, None, GAME, false),
        (
            "verified-game-still-in-front",
            GAME,
            Some(bounds),
            GAME,
            true,
        ),
    ] {
        thread_local! {
            static LIVE_FG: Cell<isize> = const { Cell::new(0) };
        }
        LIVE_FG.set(live_fg);
        let (mut overlay, layout) = hidden_overlay(bounds, false);
        overlay.set_unified_overlay(true);
        overlay.set_video(true, true);
        overlay.set_full_screen_open_check(Some((checked, true)));
        overlay.set_full_screen_game(Some(game_bounds));
        overlay.set_full_screen_app(Some(Some(bounds)));
        overlay.state.borrow_mut().foreground = || LIVE_FG.get();
        let frozen = grey_frozen(&mut overlay, &layout);
        overlay
            .show_with(
                frozen,
                Vec::new(),
                Mode::FullScreen,
                false,
                Activation::Unfocused,
            )
            .unwrap();
        let result = overlay.take_result();
        if expect_record {
            assert!(
                matches!(result, Some((OverlayResult::Record(..), _))),
                "{label}: expected Record when verified GAME positively owns foreground"
            );
        } else {
            assert!(
                matches!(result, Some((OverlayResult::Cancelled, _))),
                "{label}: expected Cancelled when foreground did not positively confirm GAME (got {:?})",
                result.map(|(r, _)| r)
            );
        }
    }
}

/// The refusal action runs ONLY on a final `Promote` worker reply whose
/// observation log proves the bound game owned foreground throughout (non-empty, zero foreign,
/// zero null, zero overlay), immediately revalidated on the UI thread with one fresh read.
#[test]
fn p7_refusal_requires_clean_final_worker_reply_with_live_ui_revalidation() {
    const OTHER: isize = 0x7783;
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(GAME) };
    }
    let bounds = rect(0, 0, 640, 360);
    let new_overlay = overlay_cases(bounds);
    let last = FOREGROUND_HELPER_MAX_ATTEMPTS;
    let clean = || Some(vec![GAME]);
    let null = Some(vec![GAME, 0, GAME]);
    let foreign = Some(vec![GAME, OTHER, GAME]);
    for (label, attempts, reply_set, reply_obs, ui_fg, expect_some) in [
        ("missing-reply", last, false, None, GAME, false),
        ("empty-observed", last, false, Some(vec![]), GAME, false),
        ("worker-reported-set", last, true, clean(), GAME, false),
        ("non-final-attempt", last - 1, false, clean(), GAME, false),
        ("worker-saw-null", last, false, null, GAME, false),
        ("worker-saw-foreign", last, false, foreign, GAME, false),
        ("ui-read-null", last, false, clean(), 0, false),
        ("ui-read-foreign", last, false, clean(), OTHER, false),
        ("clean-final-game", last, false, clean(), GAME, true),
    ] {
        let (mut overlay, layout) = new_overlay(false);
        {
            let mut st = overlay.state.borrow_mut();
            st.foreground = || FG.get();
            st.full_screen_check = || (FG.get() == GAME).then_some(GAME);
            st.pointer_now = || Some(at(200, 200));
            st.take_foreground_on_helper = |_| true;
        }
        FG.set(GAME);
        overlay.set_full_screen_open_check(Some((GAME, true)));
        overlay.set_full_screen_game(Some(Some(bounds)));
        show_grey_rectangle(&mut overlay, &layout, false, Activation::Unfocused);
        FG.set(ui_fg);
        let mut st = overlay.state.borrow_mut();
        let target = st.windows[0].hwnd;
        let sid = st.session.as_ref().unwrap().session_id;
        let pending = ForegroundPending {
            generation: 1,
            session_id: sid,
            target,
            shown_over: GAME,
            since: Instant::now(),
            attempts,
            purpose: ForegroundPurpose::Promote,
            over_game: true,
            reply: snip_win::ForegroundReplySlot::new(),
        };
        let reply = reply_obs.map(|observed| snip_win::ForegroundReply {
            set: reply_set,
            observed: observed.into(),
        });
        let token = st.validate_final_worker_refusal(&pending, reply.as_ref());
        assert_eq!(
            token.is_some(),
            expect_some,
            "case `{label}` expected token.is_some()=={expect_some}"
        );
    }
}

/// The helper reply is consumed on dispatch (not left cloned in the slot),
/// desktop helper requests allocate no `RestoreRevoke`, and consecutive shows reuse both
/// the reply slot and `session_restore_revoke` storage once prior workers drop their clones.
#[test]
fn p8_helper_reply_consumed_on_dispatch_and_storage_reused() {
    const DESKTOP: isize = 0x7790;
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(DESKTOP) };
        static REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, true);
    let overlay_hwnd = overlay.state.borrow().windows[0].hwnd.0 as isize;
    {
        let mut st = overlay.state.borrow_mut();
        st.foreground = || FG.get();
        st.owns_window = |_| false;
        st.take_foreground_on_helper = |req| {
            REQS.with(|q| q.borrow_mut().push(req));
            true
        };
    }
    REQS.with(|q| q.borrow_mut().clear());
    FG.set(DESKTOP);
    overlay.set_full_screen_open_check(Some((DESKTOP, false)));
    show_grey_rectangle(&mut overlay, &layout, true, Activation::Focused);
    let req1 = REQS
        .with(|q| q.borrow_mut().pop())
        .expect("desktop show req1");
    assert!(
        req1.restore_revoke.is_none(),
        "ordinary desktop helper request must not allocate a RestoreRevoke handle"
    );
    let revoke1_addr = overlay.state.borrow().session_restore_revoke.ptr_addr();
    let slot1_addr = req1.reply.ptr_addr();
    let gen1 = req1.wparam;
    // Simulate the worker publishing its reply and dropping its request clone before dispatch.
    req1.reply.store(snip_win::ForegroundReply {
        set: true,
        observed: [DESKTOP, overlay_hwnd].into(),
    });
    drop(req1);
    FG.set(overlay_hwnd);
    overlay.state.borrow_mut().on_foreground_done(gen1, true);
    {
        let st = overlay.state.borrow();
        let cached = st
            .reusable_take_reply
            .as_ref()
            .expect("on_foreground_done must recycle take reply slot");
        assert_eq!(cached.ptr_addr(), slot1_addr);
        assert!(
            cached.load().is_none() && !cached.is_ready(),
            "on_foreground_done must consume the published reply on dispatch instead of cloning it"
        );
    }
    overlay.state.borrow_mut().close();
    overlay.end_exit();

    // Second desktop show must reuse the exact same reply slot AND session_restore_revoke Arc!
    FG.set(DESKTOP);
    overlay.set_full_screen_open_check(Some((DESKTOP, false)));
    let frozen2 = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with(
            frozen2,
            Vec::new(),
            Mode::Rectangle,
            true,
            Activation::Focused,
        )
        .unwrap();
    assert_eq!(
        overlay.state.borrow().session_restore_revoke.ptr_addr(),
        revoke1_addr,
        "consecutive shows with no lingering workers must reuse session_restore_revoke storage"
    );
    let req2 = REQS
        .with(|q| q.borrow_mut().pop())
        .expect("desktop show req2");
    assert!(req2.restore_revoke.is_none());
    assert_eq!(
        req2.reply.ptr_addr(),
        slot1_addr,
        "consecutive shows must reuse the recycled ForegroundReplySlot storage"
    );
    req2.reply.store(snip_win::ForegroundReply {
        set: true,
        observed: [DESKTOP, overlay_hwnd].into(),
    });
    let gen2 = req2.wparam;
    drop(req2);
    FG.set(overlay_hwnd);
    overlay.state.borrow_mut().on_foreground_done(gen2, true);
    assert!(
        overlay
            .state
            .borrow()
            .reusable_take_reply
            .as_ref()
            .is_some_and(|c| c.ptr_addr() == slot1_addr && c.load().is_none() && !c.is_ready()),
        "second dispatch must also consume and recycle the exact reply slot"
    );
    overlay.state.borrow_mut().close();
    overlay.end_exit();
}

/// When a game session downgrades while a helper job is
/// still in flight, commits MUST stay blocked until the cancelled game worker publishes its
/// observations (or [`CANCELLED_FOREGROUND_GRACE`] expires, closing with no result). Once the
/// worker publishes a clean reply, normal game selection + Enter commits `Copy`; if the worker
/// observed a foreign app, the session cancels immediately; Esc always closes immediately.
#[test]
fn p8_cancelled_game_worker_blocks_commits_until_published_or_grace_expires() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};

    const THIRD: isize = 0x7793;

    struct GameWorkerOps {
        fg: isize,
        allow_set: bool,
    }
    impl snip_win::TestForegroundOps for GameWorkerOps {
        fn get_foreground(&mut self) -> isize {
            self.fg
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
        fn set_foreground(&mut self, hwnd: isize) -> bool {
            if self.allow_set {
                self.fg = hwnd;
                true
            } else {
                false
            }
        }
        fn sleep(&mut self, _d: Duration) {}
    }

    thread_local! {
        static FG: Cell<isize> = const { Cell::new(GAME) };
        static REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }

    let bounds = rect(0, 0, 1280, 720);
    let make_cancelled_game = || {
        let (mut overlay, layout) = hidden_overlay(bounds, false);
        overlay.set_full_screen_open_check(Some((GAME, true)));
        overlay.set_full_screen_game(Some(Some(bounds)));
        FG.set(GAME);
        REQS.with(|q| q.borrow_mut().clear());
        {
            let mut st = overlay.state.borrow_mut();
            st.foreground = || FG.get();
            st.owns_window = |_| false;
            st.full_screen_check = || (FG.get() == GAME).then_some(GAME);
            st.take_foreground_on_helper = |req| {
                REQS.with(|q| q.borrow_mut().push(req));
                true
            };
        }
        show_grey_rectangle(&mut overlay, &layout, true, Activation::Focused);
        let req = REQS.with(|q| q.borrow_mut().pop()).expect("game req");
        {
            let mut st = overlay.state.borrow_mut();
            assert!(st.foreground_pending.as_ref().unwrap().over_game);
            st.fallback_to_unfocused();
        }
        settle_frames(&mut overlay);
        (overlay, req)
    };

    // 1. After downgrade, cancelled game worker has NOT published yet -> commits blocked,
    //    then once worker publishes clean reply, game selection + Enter commits Copy cleanly.
    {
        let (mut overlay, req) = make_cancelled_game();
        assert!(overlay.is_open());
        assert!(
            overlay.state.borrow().has_unresolved_foreground_job(),
            "unpublished cancelled game worker must count as an unresolved foreground job"
        );
        assert!(
            overlay.state.borrow_mut().guard_commit_result().is_none(),
            "commits must stay blocked until cancelled game worker publishes its observations"
        );
        {
            let mut st = overlay.state.borrow_mut();
            st.on_down(Point { x: 200, y: 250 });
            st.on_move(Point { x: 520, y: 500 }, true);
            st.on_up(Point { x: 520, y: 500 });
        }
        overlay.on_hook_key(hooked_key(VK_RETURN.0, NO_MODS));
        assert!(
            overlay.take_result().is_none(),
            "Enter while cancelled game worker is still unpublished must NOT commit Copy"
        );
        assert!(overlay.is_open());

        // Real worker finishes cleanly (aborts on cancelled token and publishes clean reply).
        let mut ops = GameWorkerOps {
            fg: GAME,
            allow_set: false,
        };
        let _ = snip_win::run_foreground_helper_for_test(&req, &mut ops);
        assert!(req.reply.is_ready());
        assert!(
            !overlay.state.borrow().has_unresolved_foreground_job(),
            "published clean reply resolves the cancelled game job"
        );
        assert!(overlay.state.borrow_mut().guard_commit_result().is_some());
        {
            let mut st = overlay.state.borrow_mut();
            st.on_down(Point { x: 200, y: 250 });
            st.on_move(Point { x: 520, y: 500 }, true);
            st.on_up(Point { x: 520, y: 500 });
        }
        overlay.on_hook_key(hooked_key(VK_RETURN.0, NO_MODS));
        assert!(
            matches!(overlay.take_result(), Some((OverlayResult::Copy(..), _))),
            "after cancelled game worker publishes cleanly, drag + Enter must commit Copy"
        );
    }

    // 2. Esc still closes immediately while cancelled game worker is unpublished.
    {
        let (mut overlay, _req) = make_cancelled_game();
        overlay.on_hook_key(hooked_key(VK_ESCAPE.0, NO_MODS));
        assert!(!overlay.is_open());
        assert!(matches!(
            overlay.take_result(),
            Some((OverlayResult::Cancelled, _))
        ));
    }

    // 3. If cancelled game worker observed a foreign window before finishing, publishing its
    //    reply must cancel the session immediately instead of allowing Copy.
    {
        let (mut overlay, req) = make_cancelled_game();
        req.reply.store(snip_win::ForegroundReply {
            set: false,
            observed: [GAME, THIRD].into(),
        });
        assert!(overlay.state.borrow_mut().guard_commit_result().is_none());
        assert!(!overlay.is_open());
        assert!(matches!(
            overlay.take_result(),
            Some((OverlayResult::Cancelled, _))
        ));
    }
}

/// A desktop helper must never block commits, lose a press or leave the session
/// stuck after timeout. Desktop input needs no extra foreground or guard checks.
#[test]
fn p9_desktop_20f6f5e_never_blocks_commits_never_sticks_on_timeout_never_loses_press() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;

    const DESKTOP: isize = 0x77A0;
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(DESKTOP) };
        static FG_CALLS: Cell<usize> = const { Cell::new(0) };
        static OWNS_CALLS: Cell<usize> = const { Cell::new(0) };
        static SYNC_TAKE: Cell<usize> = const { Cell::new(0) };
    }
    let bounds = rect(0, 0, 1280, 720);
    let make_desktop = || {
        let (mut overlay, layout) = hidden_overlay(bounds, false);
        overlay.set_full_screen_open_check(Some((DESKTOP, false)));
        FG.set(DESKTOP);
        FG_CALLS.set(0);
        OWNS_CALLS.set(0);
        SYNC_TAKE.set(0);
        {
            let mut st = overlay.state.borrow_mut();
            st.foreground = || {
                FG_CALLS.set(FG_CALLS.get() + 1);
                FG.get()
            };
            st.owns_window = |_| {
                OWNS_CALLS.set(OWNS_CALLS.get() + 1);
                false
            };
            st.take_foreground_on_helper = |_| true;
            st.take_foreground = |h| {
                SYNC_TAKE.set(SYNC_TAKE.get() + 1);
                FG.set(h);
                true
            };
        }
        show_grey_rectangle(&mut overlay, &layout, true, Activation::Focused);
        settle_frames(&mut overlay);
        overlay
    };

    // 1. Helper job STILL in flight (never returned): desktop press + drag + Enter must
    //    succeed immediately with zero lost presses and zero foreground reads during input.
    {
        let mut overlay = make_desktop();
        assert!(overlay.state.borrow().foreground_pending.is_some());
        assert!(
            !overlay.state.borrow().has_unresolved_foreground_job(),
            "desktop helper must never block commits as an unresolved game job"
        );
        FG_CALLS.set(0);
        OWNS_CALLS.set(0);
        {
            let mut st = overlay.state.borrow_mut();
            st.on_down(Point { x: 200, y: 250 });
            st.on_move(Point { x: 520, y: 500 }, true);
            st.on_up(Point { x: 520, y: 500 });
            assert!(
                st.session.as_ref().unwrap().selection.region().is_some(),
                "desktop press before helper reply must never be lost"
            );
            assert_eq!(FG_CALLS.get(), 0, "desktop pointer input makes 0 FG reads");
            assert_eq!(
                OWNS_CALLS.get(),
                0,
                "desktop pointer input makes 0 owns lookups"
            );
            st.on_key(VK_RETURN.0, NO_MODS);
        }
        assert!(
            matches!(overlay.take_result(), Some((OverlayResult::Copy(..), _))),
            "desktop Copy must commit even while desktop helper is still pending"
        );
        assert_eq!(OWNS_CALLS.get(), 0);
    }

    // 2. Desktop helper times out (worker stalled forever): must NOT stick in blocked state;
    //    drag and hook Enter commit Copy immediately without waiting for the stalled worker.
    {
        let mut overlay = make_desktop();
        {
            let mut st = overlay.state.borrow_mut();
            let p = st.foreground_pending.as_mut().unwrap();
            assert!(!p.over_game);
            p.since = Instant::now() - Duration::from_secs(2);
            st.focus_moved(DESKTOP, true);
            assert!(
                st.cancelled_foreground.is_empty(),
                "desktop timeout must not trap the session on a cancelled_foreground slot"
            );
            assert!(
                !st.has_unresolved_foreground_job(),
                "desktop timeout must never leave an unresolved job blocking commits"
            );
            st.on_down(Point { x: 200, y: 250 });
            st.on_move(Point { x: 520, y: 500 }, true);
            st.on_up(Point { x: 520, y: 500 });
            assert!(
                st.session.as_ref().unwrap().selection.region().is_some(),
                "desktop drag after timeout must produce selection without worker reply"
            );
        }
        overlay.on_hook_key(hooked_key(VK_RETURN.0, NO_MODS));
        assert!(
            matches!(overlay.take_result(), Some((OverlayResult::Copy(..), _))),
            "desktop Enter after helper timeout must commit Copy immediately"
        );
    }

    // 3. If the desktop helper fails or the window is still behind, finish with
    // `take_foreground` on the UI thread.
    {
        let overlay = make_desktop();
        let generation = overlay
            .state
            .borrow()
            .foreground_pending
            .as_ref()
            .unwrap()
            .generation;
        SYNC_TAKE.set(0);
        overlay
            .state
            .borrow_mut()
            .on_foreground_done(generation, false);
        assert_eq!(
            SYNC_TAKE.get(),
            1,
            "desktop on_foreground_done falls back to inline take_foreground when helper did not take focus"
        );
        assert!(overlay.state.borrow().session.as_ref().unwrap().had_focus);
        overlay.state.borrow_mut().close();
    }
}

thread_local! {
    static DRAG_FG: Cell<isize> = const { Cell::new(GAME) };
}

/// A focused open over a game, with the helper's answer still to come.
fn pending_game_shows() -> impl Fn(bool) -> Overlay {
    let bounds = rect(0, 0, 1280, 720);
    let new_overlay = overlay_cases(bounds);
    move |quick_markup| {
        let (mut overlay, layout) = new_overlay(false);
        overlay.set_full_screen_open_check(Some((GAME, true)));
        overlay.set_full_screen_game(Some(Some(bounds)));
        DRAG_FG.set(GAME);
        {
            let mut st = overlay.state.borrow_mut();
            st.foreground = || DRAG_FG.get();
            st.owns_window = |_| false;
            st.full_screen_check = || (DRAG_FG.get() == GAME).then_some(GAME);
            st.take_foreground_on_helper = |_| true;
        }
        show_grey_rectangle(&mut overlay, &layout, quick_markup, Activation::Focused);
        settle_frames(&mut overlay);
        overlay
    }
}

/// Buffer the press and motion until the game reply is verified. Block commits
/// while waiting and discard the drag on cancellation or a foreign switch.
#[test]
fn p9_game_drag_retains_press_and_motion_until_reply_verified_and_discards_on_foreign_or_cancel() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

    const OTHER: isize = 0x77A2;
    let make_game = pending_game_shows();
    // 1. Press before publication, dispatch a clean reply, then move and release.
    {
        let overlay = make_game(true);
        let mut st = overlay.state.borrow_mut();
        let p = st.foreground_pending.clone().unwrap();
        let hwnd = p.target.0 as isize;
        DRAG_FG.set(hwnd);
        st.on_down(Point { x: 200, y: 250 });
        assert!(
            st.session.as_ref().unwrap().press.is_none(),
            "buffered press must not mutate live press or commit while job is unresolved"
        );
        p.reply.store(snip_win::ForegroundReply {
            set: true,
            observed: [GAME, hwnd].into(),
        });
        st.on_foreground_done(p.generation, true);
        st.on_move(Point { x: 520, y: 500 }, true);
        st.on_up(Point { x: 520, y: 500 });
        assert!(
            st.session.as_ref().unwrap().selection.region().is_some(),
            "press before reply publication must produce selection once verified clean"
        );
    }

    // 2. Press + intermediate motion BEFORE publication; clean publication before move/up
    //    (even if on_move arrives before on_foreground_done): selection appears cleanly.
    {
        let overlay = make_game(true);
        let mut st = overlay.state.borrow_mut();
        let p = st.foreground_pending.clone().unwrap();
        let hwnd = p.target.0 as isize;
        DRAG_FG.set(hwnd);
        st.on_down(Point { x: 180, y: 220 });
        st.on_move(Point { x: 340, y: 360 }, true);
        p.reply.store(snip_win::ForegroundReply {
            set: true,
            observed: [GAME, hwnd].into(),
        });
        st.on_move(Point { x: 520, y: 500 }, true);
        st.on_up(Point { x: 520, y: 500 });
        assert!(
            st.session.as_ref().unwrap().selection.region().is_some(),
            "buffered press + motion must produce selection once clean reply publishes"
        );
    }

    // 3. Commits stay blocked while job is unresolved (quick_markup=false, down+move+up before
    //    reply must NOT commit Copy while job is in flight).
    {
        let mut overlay = make_game(false);
        {
            let mut st = overlay.state.borrow_mut();
            let p = st.foreground_pending.clone().unwrap();
            DRAG_FG.set(p.target.0 as isize);
            st.on_down(Point { x: 200, y: 250 });
            st.on_move(Point { x: 520, y: 500 }, true);
            st.on_up(Point { x: 520, y: 500 });
        }
        assert!(
            overlay.take_result().is_none(),
            "commits must stay blocked while game foreground job is unresolved"
        );
        assert!(overlay.is_open());
    }

    // 4. Foreign reply discards buffered press + motion and cancels with no result.
    {
        let mut overlay = make_game(false);
        {
            let mut st = overlay.state.borrow_mut();
            let p = st.foreground_pending.clone().unwrap();
            let hwnd = p.target.0 as isize;
            DRAG_FG.set(hwnd);
            st.on_down(Point { x: 200, y: 250 });
            st.on_move(Point { x: 520, y: 500 }, true);
            st.on_up(Point { x: 520, y: 500 });
            p.reply.store(snip_win::ForegroundReply {
                set: false,
                observed: [GAME, OTHER].into(),
            });
            st.on_foreground_done(p.generation, false);
        }
        assert!(!overlay.is_open());
        assert!(matches!(
            overlay.take_result(),
            Some((OverlayResult::Cancelled, _))
        ));
    }

    // 5. Esc during buffered press closes immediately with no result.
    {
        let mut overlay = make_game(false);
        {
            let mut st = overlay.state.borrow_mut();
            let p = st.foreground_pending.clone().unwrap();
            DRAG_FG.set(p.target.0 as isize);
            st.on_down(Point { x: 200, y: 250 });
            st.on_move(Point { x: 400, y: 400 }, true);
        }
        overlay.on_hook_key(hooked_key(VK_ESCAPE.0, NO_MODS));
        assert!(!overlay.is_open());
        assert!(matches!(
            overlay.take_result(),
            Some((OverlayResult::Cancelled, _))
        ));
    }

    // 6. Expired buffered press is discarded when reply finally arrives.
    {
        let overlay = make_game(true);
        let mut st = overlay.state.borrow_mut();
        let p = st.foreground_pending.clone().unwrap();
        let hwnd = p.target.0 as isize;
        DRAG_FG.set(hwnd);
        st.on_down(Point { x: 200, y: 250 });
        st.pending_game_pointer.as_mut().unwrap().since = Instant::now() - Duration::from_secs(2);
        p.reply.store(snip_win::ForegroundReply {
            set: true,
            observed: [GAME, hwnd].into(),
        });
        st.on_foreground_done(p.generation, true);
        st.on_move(Point { x: 520, y: 500 }, true);
        st.on_up(Point { x: 520, y: 500 });
        assert!(
            st.session.as_ref().unwrap().selection.region().is_none(),
            "expired buffered press must be discarded instead of replayed"
        );
    }

    // 7. A drag completed before publication must replay on notification
    // without waiting for another move.
    {
        let overlay = make_game(true);
        let mut st = overlay.state.borrow_mut();
        let p = st.foreground_pending.clone().unwrap();
        let hwnd = p.target.0 as isize;
        DRAG_FG.set(hwnd);
        st.on_down(Point { x: 200, y: 250 });
        st.on_move(Point { x: 520, y: 500 }, true);
        st.on_up(Point { x: 520, y: 500 });
        assert!(
            st.pending_game_pointer.is_some(),
            "complete drag before reply publication must remain buffered until verified"
        );
        assert!(
            st.session.as_ref().unwrap().selection.region().is_none(),
            "complete drag before reply publication must not apply before notification"
        );
        p.reply.store(snip_win::ForegroundReply {
            set: true,
            observed: [GAME, hwnd].into(),
        });
        st.on_foreground_done(p.generation, true);
        assert!(
            st.pending_game_pointer.is_none(),
            "successful Show notification must drain pending_game_pointer"
        );
        assert!(
            st.session.as_ref().unwrap().selection.region().is_some(),
            "selection must appear immediately on notification without later motion"
        );
    }
    {
        let mut overlay = make_game(false);
        let p = {
            let mut st = overlay.state.borrow_mut();
            let p = st.foreground_pending.clone().unwrap();
            let hwnd = p.target.0 as isize;
            DRAG_FG.set(hwnd);
            st.on_down(Point { x: 200, y: 250 });
            st.on_move(Point { x: 520, y: 500 }, true);
            st.on_up(Point { x: 520, y: 500 });
            p
        };
        assert!(
            overlay.take_result().is_none(),
            "quick_markup=false complete drag must not commit before Show reply"
        );
        {
            let mut st = overlay.state.borrow_mut();
            let hwnd = p.target.0 as isize;
            p.reply.store(snip_win::ForegroundReply {
                set: true,
                observed: [GAME, hwnd].into(),
            });
            st.on_foreground_done(p.generation, true);
        }
        assert!(
            matches!(overlay.take_result(), Some((OverlayResult::Copy(..), _))),
            "quick_markup=false complete drag before reply must commit Copy immediately on clean Show notification"
        );
    }
}

/// If Show times out before focus, recheck once for a desktop window that went
/// full-screen. Bind the verified game before enabling hooks. Stable desktop
/// opens need no extra check.
#[test]
fn p10_desktop_never_focused_downgrade_rechecks_fullscreen_and_binds_game() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;

    const DESKTOP_A: isize = 0x77C1;
    const OTHER: isize = 0x77C2;
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(GAME) };
        static FS_RESULT: Cell<Option<isize>> = const { Cell::new(None) };
        static FS_CALLS: Cell<usize> = const { Cell::new(0) };
        static OWNS_CALLS: Cell<usize> = const { Cell::new(0) };
    }
    let bounds = rect(0, 0, 1280, 720);

    // 1. Window classified as desktop goes full-screen while Show is pending; helper times out
    //    before Facet ever owns focus -> recheck once, bind GAME, enable fail-closed hook input.
    {
        let (mut overlay, layout) = hidden_overlay(bounds, false);
        overlay.set_full_screen_open_check(Some((GAME, false)));
        FG.set(GAME);
        FS_RESULT.set(None);
        FS_CALLS.set(0);
        OWNS_CALLS.set(0);
        {
            let mut st = overlay.state.borrow_mut();
            st.foreground = || FG.get();
            st.owns_window = |_| {
                OWNS_CALLS.set(OWNS_CALLS.get() + 1);
                false
            };
            st.full_screen_check = || {
                FS_CALLS.set(FS_CALLS.get() + 1);
                FS_RESULT.get()
            };
            st.take_foreground_on_helper = |_| true;
        }
        show_grey_rectangle(&mut overlay, &layout, true, Activation::Focused);
        settle_frames(&mut overlay);
        assert_eq!(FS_CALLS.get(), 0, "stable desktop open makes 0 fs checks");
        assert!(
            !overlay.state.borrow().needs_bound_guard(),
            "initially classified as desktop"
        );

        // Window transitions to full-screen while Show helper is pending and times out.
        FS_RESULT.set(Some(GAME));
        {
            let mut st = overlay.state.borrow_mut();
            let p = st.foreground_pending.as_mut().unwrap();
            assert!(!p.over_game);
            p.since = Instant::now() - Duration::from_secs(2);
            st.watch();
        }
        assert!(overlay.is_open());
        assert_eq!(overlay.activation(), Some(Activation::Unfocused));
        assert_eq!(
            FS_CALLS.get(),
            1,
            "never-focused downgrade must recheck full-screen exactly once"
        );
        {
            let st = overlay.state.borrow();
            let s = st.session.as_ref().unwrap();
            assert!(
                s.is_game_session(),
                "downgrade over newly full-screen window must switch into game session rules"
            );
            assert_eq!(s.shown_over, GAME);
            assert!(s.restore_over_game);
            assert!(s.full_screen_game.is_some());
            assert!(st.needs_bound_guard());
        }

        // Subsequent watch ticks over the adopted unfocused game revalidate game full-screen status
        // while keeping the game session active as long as GAME stays full-screen.
        overlay.state.borrow_mut().watch();
        assert!(
            overlay.is_open()
                && overlay
                    .state
                    .borrow()
                    .session
                    .as_ref()
                    .is_some_and(|s| s.full_screen_game.is_some()),
            "steady unfocused game watch keeps full_screen_game while GAME remains full-screen"
        );

        // Select while GAME is in front, then Alt+Tab to OTHER before pressing Enter ->
        // fail-closed game rules must cancel immediately with no Copy!
        {
            let mut st = overlay.state.borrow_mut();
            st.on_down(Point { x: 120, y: 120 });
            st.on_move(Point { x: 360, y: 300 }, true);
            st.on_up(Point { x: 360, y: 300 });
            assert!(st.session.as_ref().unwrap().selection.region().is_some());
        }
        FG.set(OTHER);
        overlay.on_hook_key(hooked_key(VK_RETURN.0, NO_MODS));
        assert!(
            !overlay.is_open(),
            "adopted game session must cancel immediately on Enter after Alt+Tab"
        );
        assert!(overlay.state.borrow().restore_revoked);
        assert!(matches!(
            overlay.take_result(),
            Some((OverlayResult::Cancelled, _))
        ));
    }

    // 2. Verdict HWND mismatch on never-focused downgrade must NOT bind a mismatched window.
    {
        let (mut overlay, layout) = hidden_overlay(bounds, false);
        overlay.set_full_screen_open_check(Some((DESKTOP_A, false)));
        FG.set(DESKTOP_A);
        FS_RESULT.set(Some(GAME));
        FS_CALLS.set(0);
        {
            let mut st = overlay.state.borrow_mut();
            st.foreground = || FG.get();
            st.owns_window = |_| false;
            st.full_screen_check = || {
                FS_CALLS.set(FS_CALLS.get() + 1);
                FS_RESULT.get()
            };
            st.take_foreground_on_helper = |_| true;
        }
        show_grey_rectangle(&mut overlay, &layout, true, Activation::Focused);
        {
            let mut st = overlay.state.borrow_mut();
            st.foreground_pending.as_mut().unwrap().since = Instant::now() - Duration::from_secs(2);
            st.watch();
        }
        assert_eq!(FS_CALLS.get(), 1);
        overlay.state.borrow_mut().watch();
        assert_eq!(
            FS_CALLS.get(),
            1,
            "steady unfocused desktop watch after non-game downgrade must not re-run full_screen_check"
        );
        let st = overlay.state.borrow();
        let s = st.session.as_ref().unwrap();
        assert!(
            !s.is_game_session(),
            "mismatched full-screen verdict HWND must not adopt a desktop window"
        );
        assert_eq!(s.shown_over, DESKTOP_A);
    }

    // 3. Stable desktop fast path untouched: 0 full_screen_check and 0 owns_window calls across
    //    open, clean helper reply, and steady watch ticks.
    {
        let (mut overlay, layout) = hidden_overlay(bounds, false);
        overlay.set_full_screen_open_check(Some((DESKTOP_A, false)));
        FG.set(DESKTOP_A);
        FS_RESULT.set(None);
        FS_CALLS.set(0);
        OWNS_CALLS.set(0);
        {
            let mut st = overlay.state.borrow_mut();
            st.foreground = || FG.get();
            st.owns_window = |_| {
                OWNS_CALLS.set(OWNS_CALLS.get() + 1);
                false
            };
            st.full_screen_check = || {
                FS_CALLS.set(FS_CALLS.get() + 1);
                FS_RESULT.get()
            };
            st.take_foreground_on_helper = |_| true;
        }
        show_grey_rectangle(&mut overlay, &layout, true, Activation::Focused);
        {
            let mut st = overlay.state.borrow_mut();
            let p = st.foreground_pending.clone().unwrap();
            FG.set(p.target.0 as isize);
            st.on_foreground_done(p.generation, true);
            st.watch();
            st.watch();
        }
        assert_eq!(
            FS_CALLS.get(),
            0,
            "stable desktop open + reply + watch must make 0 full_screen_check calls"
        );
        assert_eq!(
            OWNS_CALLS.get(),
            0,
            "stable desktop open + reply + watch must make 0 owns_window calls"
        );
    }
}
