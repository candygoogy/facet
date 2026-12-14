//! Hidden overlays: the warm-up, the show's steps and the desktop's foreground.

use super::*;
use snip_render::MarksSet;

/// Review A: the warm-up only makes a show's queries: no window is shown, placed or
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
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    assert!(overlay.is_open());
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

/// The picture layer is one DirectComposition surface, which a show paints the
/// frozen picture into.
#[test]
fn the_picture_layer_is_a_surface() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert!(w.picture.is_surface());
        assert!(w.picture_shown && w.marks.presented.is_some());
        // Each layer is painted once: the picture's surface while hidden (it keeps the
        // picture once the window shows); the marks once shown, with no hidden 4K frame of theirs before it.
        assert_eq!(w.picture_paints, 1);
        assert_eq!(state.paints, 2, "the picture and the marks, once each");
    }
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

/// Review C: a show records where its time went, the parts within the whole.
#[test]
fn a_show_records_its_steps() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    assert!(overlay.show_steps().is_none());
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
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

/// A focused open with no shell surface in front paints its first visible frame before it
/// takes the foreground.
#[test]
fn the_first_frame_goes_before_the_foreground_switch() {
    {
        let early = true;
        let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
        {
            let mut state = overlay.state.borrow_mut();
            state.frame_drawn = drawn_noted;
            state.take_foreground = switch_noted;
        }
        let frozen = grey_frozen(&mut overlay, &layout);
        DRAWN.with(|d| d.set(false));
        DRAWN_AT_SWITCH.with(|s| s.set(None));
        overlay
            .show(frozen, Vec::new(), Mode::Rectangle, true)
            .unwrap();
        assert_eq!(DRAWN_AT_SWITCH.with(std::cell::Cell::get), Some(early));
        let s = overlay.show_steps().unwrap();
        assert_eq!(s.first_frame_early, early);
        assert!(
            s.present_ms > 0.0 && s.first_frame_ms <= s.total_ms + 1e-6,
            "{s:?}"
        );
        let parts = s.setup_ms
            + s.show_windows_ms
            + s.take_foreground_ms
            + s.paint_ms
            + s.present_ms
            + s.bars_ms;
        assert!(parts <= s.total_ms + 1e-6, "{s:?}");
        overlay.state.borrow_mut().close();
        settle_frames(&mut overlay);
    }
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
        let frozen = grey_frozen(&mut overlay, &layout);
        overlay
            .show(frozen, Vec::new(), Mode::Rectangle, true)
            .unwrap();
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
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    let stale = HANDED.take().expect("handed to the helper");
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().take_foreground_on_helper = |_| false;
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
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
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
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
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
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

/// A test overlay's watch timer runs, but sees nothing of the desktop: whatever the user
/// or another program brings in front, it stays open.
#[test]
fn a_hidden_overlay_stays_open_whatever_comes_in_front_on_the_desktop() {
    let layout = Layout::new(vec![Monitor {
        id: MonitorId(1),
        bounds: rect(0, 0, 640, 360),
        scale_percent: 100,
        hdr: false,
    }])
    .unwrap();
    let mut overlay = Overlay::prepare(&layout).unwrap();
    {
        let mut state = overlay.state.borrow_mut();
        // What `prepare` reads, made to change on every look.
        state.foreground = foreground_switching;
        hide_from_the_desktop(&mut state, false);
    }
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    overlay.state.borrow_mut().watch();
    overlay.state.borrow_mut().watch();
    assert!(overlay.is_open());
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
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
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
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
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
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

    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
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
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(s.dark);
        assert_eq!(
            snip_render::dim_for_theme(s.dark),
            snip_render::DIM_DARK_CENTER
        );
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
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(!s.dark);
        assert_eq!(
            snip_render::dim_for_theme(s.dark),
            snip_render::DIM_LIGHT_CENTER
        );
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

/// The priorities taken at the prefix go to the show that follows; with no show they go
/// back, the device's GPU priority as it was. None are taken while the overlay is open.
#[test]
fn priorities_taken_at_the_prefix_go_to_the_show_or_back() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    let before = overlay.state.borrow().renderer.gpu_priority();
    assert!(overlay.boost_ahead());
    assert!(!overlay.boost_ahead(), "taken already");
    assert!(overlay.drop_boost_ahead());
    assert_eq!(overlay.state.borrow().renderer.gpu_priority(), before);
    assert!(!overlay.drop_boost_ahead(), "nothing left to give back");
    assert!(overlay.boost_ahead());
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    assert!(
        overlay.state.borrow().boost_ahead.is_none(),
        "the show took them"
    );
    assert!(!overlay.boost_ahead(), "the overlay is open");
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
    assert_eq!(overlay.state.borrow().renderer.gpu_priority(), before);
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
    tx.send(snip_capture::Hugged(vec![(7, rect(200, 200, 500, 500))]))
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
    w.picture
        .resize(snip_geometry::Size { w: 800, h: 450 })
        .unwrap();
    assert!(
        w.picture.is_opaque_surface(),
        "picture resize must keep DXGI_ALPHA_MODE_IGNORE"
    );
    // Drawing into the resized surface binds D2D1_ALPHA_MODE_IGNORE; Direct2D rejects a
    // mismatched underlying surface alpha mode here.
    let p = w
        .picture
        .begin()
        .expect("resized opaque surface accepts D2D1_ALPHA_MODE_IGNORE");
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
        state.full_screen_check = || true;
    }

    // 1. Exit cancels the in-flight helper token immediately.
    FG.set(GAME);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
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
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    let req2 = LAST_REQ.with(|r| r.borrow_mut().take()).expect("queued");
    assert!(req2.token.is_live());
    overlay.state.borrow_mut().fallback_to_unfocused(GAME);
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
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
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
        state.full_screen_check = || true;
        state.free_clip = || CLIP_FREED.set(CLIP_FREED.get() + 1);
    }
    FG.set(GAME);
    TAKEN.set(0);
    CLIP_FREED.set(0);

    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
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
    overlay.on_hook_key(snip_win::OverlayKey {
        vk: VK_ESCAPE.0,
        ctrl: false,
        ctrl_used: false,
        shift: false,
        alt: false,
    });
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
        state.full_screen_check = || true;
        state.free_clip = || CLIP_FREED.set(CLIP_FREED.get() + 1);
    }
    FG.set(GAME);
    REQS.with(|q| q.borrow_mut().clear());
    TAKEN.set(0);
    CLIP_FREED.set(0);

    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();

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

    // Exhaust promotion retries -> must still never call take_foreground or free_clip, and
    // must preserve the screenshot refusal action (instant monitor capture).
    while let Some(req) = REQS.with(|q| q.borrow_mut().pop()) {
        overlay
            .state
            .borrow_mut()
            .on_foreground_done(req.wparam, false);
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
