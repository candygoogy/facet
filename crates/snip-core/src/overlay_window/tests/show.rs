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

#[test]
fn alt_tab_during_pending_promotion_timeout_never_captures_or_records() {
    const OTHER: isize = 0x200;
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
        static CLIP_FREED: Cell<usize> = const { Cell::new(0) };
    }
    fn queue(req: snip_win::ForegroundRequest) -> bool {
        REQS.with(|q| q.borrow_mut().push(req));
        true
    }
    let bounds = rect(0, 0, 1280, 720);

    // 1. Screenshot mode: Alt+Tab during pending promotion timeout cancels instead of copying.
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.take_foreground_on_helper = queue;
        state.foreground = || FG.get();
        state.full_screen_check = || true;
        state.free_clip = || CLIP_FREED.set(CLIP_FREED.get() + 1);
    }
    FG.set(GAME);
    CLIP_FREED.set(0);
    REQS.with(|q| q.borrow_mut().clear());
    overlay.set_full_screen_game(Some(Some(bounds)));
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
    overlay.state.borrow_mut().promote_to_focused();
    assert!(overlay.state.borrow().foreground_pending.is_some());
    overlay
        .state
        .borrow_mut()
        .foreground_pending
        .as_mut()
        .unwrap()
        .since = Instant::now() - FOREGROUND_HELPER_WAIT - Duration::from_millis(50);
    FG.set(OTHER);
    overlay.state.borrow_mut().focus_moved(OTHER, true);
    assert!(
        !overlay.is_open(),
        "Alt+Tab during promotion timeout must close"
    );
    let (result, _) = overlay.take_result().expect("cancelled result");
    assert!(
        matches!(result, OverlayResult::Cancelled),
        "Alt+Tab during pending promotion must cancel, not capture: got {result:?}"
    );
    assert_eq!(CLIP_FREED.get(), 0);
    settle_frames(&mut overlay);

    // 2. Video mode: Alt+Tab during pending promotion timeout cancels instead of recording.
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.take_foreground_on_helper = queue;
        state.foreground = || FG.get();
        state.full_screen_check = || true;
    }
    overlay.set_video(true, true);
    FG.set(GAME);
    overlay.set_full_screen_game(Some(Some(bounds)));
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
    overlay.state.borrow_mut().promote_to_focused();
    overlay
        .state
        .borrow_mut()
        .foreground_pending
        .as_mut()
        .unwrap()
        .since = Instant::now() - FOREGROUND_HELPER_WAIT - Duration::from_millis(50);
    FG.set(OTHER);
    overlay.state.borrow_mut().focus_moved(OTHER, true);
    assert!(!overlay.is_open());
    let (result, _) = overlay.take_result().expect("cancelled result");
    assert!(
        matches!(result, OverlayResult::Cancelled),
        "Alt+Tab during video promotion must cancel, not start quiet recording: got {result:?}"
    );
    settle_frames(&mut overlay);

    // 3. Ownership already arrived by timeout: completes promotion to Focused.
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.take_foreground_on_helper = queue;
        state.foreground = || FG.get();
        state.full_screen_check = || true;
        state.free_clip = || CLIP_FREED.set(CLIP_FREED.get() + 1);
    }
    FG.set(GAME);
    CLIP_FREED.set(0);
    overlay.set_full_screen_game(Some(Some(bounds)));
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
    let target = overlay.state.borrow().windows[0].hwnd.0 as isize;
    overlay.state.borrow_mut().promote_to_focused();
    overlay
        .state
        .borrow_mut()
        .foreground_pending
        .as_mut()
        .unwrap()
        .since = Instant::now() - FOREGROUND_HELPER_WAIT - Duration::from_millis(50);
    FG.set(target);
    overlay.state.borrow_mut().focus_moved(target, true);
    assert!(overlay.is_open());
    assert_eq!(
        overlay.activation(),
        Some(Activation::Focused),
        "if Facet owns foreground at timeout, promotion must complete"
    );
    assert_eq!(CLIP_FREED.get(), 1);
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);

    // 4. Original game still owns foreground at timeout: runs screenshot refusal (Copy).
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.take_foreground_on_helper = queue;
        state.foreground = || FG.get();
        state.full_screen_check = || true;
        state.free_clip = || CLIP_FREED.set(CLIP_FREED.get() + 1);
    }
    FG.set(GAME);
    CLIP_FREED.set(0);
    overlay.set_full_screen_game(Some(Some(bounds)));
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
    overlay.state.borrow_mut().promote_to_focused();
    overlay
        .state
        .borrow_mut()
        .foreground_pending
        .as_mut()
        .unwrap()
        .since = Instant::now() - FOREGROUND_HELPER_WAIT - Duration::from_millis(50);
    overlay.state.borrow_mut().focus_moved(GAME, true);
    assert!(!overlay.is_open());
    let (result, _) = overlay.take_result().expect("refusal copy");
    assert!(matches!(
        result,
        OverlayResult::Copy(Region::Rect(r), None) if r == bounds
    ));
    assert_eq!(CLIP_FREED.get(), 0);
    settle_frames(&mut overlay);
}

#[test]
fn alt_tab_during_game_acquisition_and_trap_before_watch_never_follow_foreign_app() {
    const OTHER: isize = 0x200;
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    fn queue(req: snip_win::ForegroundRequest) -> bool {
        REQS.with(|q| q.borrow_mut().push(req));
        true
    }
    let bounds = rect(0, 0, 1280, 720);

    // 1. Alt+Tab during initial Show acquisition: reply must cancel, never adopt OTHER or route keys over it.
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.take_foreground_on_helper = queue;
        state.foreground = || FG.get();
        state.full_screen_check = || false;
    }
    FG.set(GAME);
    REQS.with(|q| q.borrow_mut().clear());
    overlay.set_full_screen_game(Some(Some(bounds)));
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    let req = REQS
        .with(|q| q.borrow_mut().pop())
        .expect("initial show queued on helper");
    assert_eq!(req.expected_foreground, GAME);

    // User Alt+Tabs to OTHER while acquisition is in flight.
    FG.set(OTHER);
    overlay
        .state
        .borrow_mut()
        .on_foreground_done(req.wparam, false);
    assert!(
        !overlay.is_open(),
        "Alt+Tab during game acquisition must cancel instead of following into OTHER"
    );
    assert_eq!(overlay.activation(), None);
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Cancelled, _))
    ));
    settle_frames(&mut overlay);

    // 2. Unfocused over GAME, Alt+Tab to OTHER, then raw cursor trap arrives BEFORE WATCH_TIMER:
    //    must cancel and never queue promotion against OTHER.
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.take_foreground_on_helper = queue;
        state.foreground = || FG.get();
        state.full_screen_check = || false;
    }
    FG.set(GAME);
    REQS.with(|q| q.borrow_mut().clear());
    overlay.set_full_screen_game(Some(Some(bounds)));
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
    FG.set(OTHER);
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
    assert!(
        REQS.with(|q| q.borrow().is_empty()),
        "trapped pointer after Alt+Tab must never queue promotion against OTHER"
    );
    assert!(
        !overlay.is_open(),
        "trapped pointer after Alt+Tab must cancel the overlay"
    );
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Cancelled, _))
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
        state.full_screen_check = || true;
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
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    let req1 = REQS.with(|q| q.borrow_mut().pop()).expect("queued");
    overlay.state.borrow_mut().fallback_to_unfocused(GAME);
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
        state.full_screen_check = || true;
    }

    // 1. Esc pressed while initial game acquisition is still pending.
    FG.set(GAME);
    REQS.with(|q| q.borrow_mut().clear());
    overlay.set_full_screen_game(Some(Some(bounds)));
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    let req1 = REQS.with(|q| q.borrow_mut().pop()).expect("queued");
    overlay.on_hook_key(snip_win::OverlayKey {
        vk: VK_ESCAPE.0,
        ctrl: false,
        ctrl_used: false,
        shift: false,
        alt: false,
    });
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
    overlay.on_hook_key(snip_win::OverlayKey {
        vk: VK_ESCAPE.0,
        ctrl: false,
        ctrl_used: false,
        shift: false,
        alt: false,
    });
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

#[test]
fn begin_shell_entrance_rechecks_foreground_ownership_before_releasing_clip() {
    const OTHER: isize = 0x200;
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static CLIP_FREED: Cell<usize> = const { Cell::new(0) };
    }
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || FG.get();
        state.free_clip = || CLIP_FREED.set(CLIP_FREED.get() + 1);
    }
    FG.set(OTHER);
    CLIP_FREED.set(0);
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
    {
        let mut state = overlay.state.borrow_mut();
        let s = state.session.as_mut().unwrap();
        s.had_focus = true;
        s.post_show_pending = true;
        s.stage = Stage::Before;
        // Foreground has moved away from our overlay before `begin_shell_entrance` finishes redrawing.
        CLIP_FREED.set(0);
        FG.set(OTHER);
        state.begin_shell_entrance(Instant::now());
    }
    assert_eq!(
        CLIP_FREED.get(),
        0,
        "begin_shell_entrance must recheck foreground ownership after redraw before freeing clip"
    );
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[test]
fn immediate_cooldown_persists_across_clean_signal_and_blocks_early_move() {
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    overlay.set_full_screen_game(Some(Some(bounds)));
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
        state.latch.timer = LatchTimer::new();
        state.on_down(Point { x: 100, y: 100 });
        // Clear any cooldown armed if `settle_frames` took > 625 ms under parallel test load,
        // and backdate last present well past 1.25 * 500 ms = 625 ms so Move 1 takes Present(0).
        state.windows[0].immediate_cooldown_until = None;
        state.windows[0].latch = None;
        state.windows[0].presented_at = Some(Instant::now() - Duration::from_millis(800));
    }

    let imm_before = overlay.state.borrow().windows[0]
        .marks
        .target
        .immediate_presents();
    let sync_before = overlay.state.borrow().windows[0]
        .marks
        .target
        .synced_presents();

    // Move 1 after idle gap -> must present immediately with SyncInterval = 0.
    overlay
        .state
        .borrow_mut()
        .on_move(Point { x: 160, y: 140 }, true);
    let imm_after_move1 = overlay.state.borrow().windows[0]
        .marks
        .target
        .immediate_presents();
    assert_eq!(
        imm_after_move1,
        imm_before + 1,
        "move after idle gap on unfocused game output must submit Present(0)"
    );

    // DXGI re-signals frame_waitable right away while the window is CLEAN (!stale).
    // Cooldown must NOT vanish, and NO latch timer may be armed while idle/clean.
    {
        let mut state = overlay.state.borrow_mut();
        assert!(
            !state.windows[0].stale,
            "window is clean right after move 1"
        );
        state.on_frame(Some(waitable));
        assert!(
            state.windows[0].signal_taken,
            "clean DXGI signal is banked for later"
        );
        assert!(
            state.windows[0].latch.is_none(),
            "clean window must not arm a latch timer when there is no pending work"
        );
        if let Some(timer) = &state.latch.timer {
            assert!(
                timer.armed().is_none(),
                "latch timer handle must stay disarmed when the window is clean"
            );
        }
    }

    // Move 2 arrives well inside the 50 ms cooldown window (simulating Astra's 1.41 ms case).
    // Must NOT paint early via Go::Taken, and MUST arm a cooldown latch now that work is pending.
    overlay
        .state
        .borrow_mut()
        .on_move(Point { x: 220, y: 180 }, true);
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert_eq!(
            w.marks.target.immediate_presents(),
            imm_after_move1,
            "move inside cooldown must not emit another immediate present"
        );
        assert_eq!(
            w.marks.target.synced_presents(),
            sync_before,
            "move inside cooldown must not bypass cooldown via banked Go::Taken"
        );
        assert!(
            w.stale,
            "deferred move must remain stale until cooldown expires"
        );
        assert!(
            w.latch.is_some(),
            "cooldown latch timer must be armed once pending work arrives"
        );
        if let Some(timer) = &state.latch.timer {
            assert!(
                timer.armed().is_some(),
                "latch timer handle must be armed once pending work is held on cooldown"
            );
        }
    }

    // An early frame turn (`on_frame(None)`) before the cooldown deadline must ALSO stay held
    // on the frame path (enforced on both input and frame paths).
    overlay.state.borrow_mut().on_frame(None);
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert_eq!(
            w.marks.target.synced_presents(),
            sync_before,
            "early frame turn before cooldown expires must not paint"
        );
        assert_eq!(w.marks.target.immediate_presents(), imm_after_move1);
    }

    // Once the cooldown expires, the timer turn paints once cleanly.
    {
        let mut state = overlay.state.borrow_mut();
        let past = Instant::now() - Duration::from_millis(10);
        state.windows[0].immediate_cooldown_until = Some(past);
        if let Some(l) = &mut state.windows[0].latch {
            l.at = past;
        }
    }
    let timer_handle = overlay
        .state
        .borrow()
        .latch
        .timer
        .as_ref()
        .map(LatchTimer::handle);
    overlay.state.borrow_mut().on_frame(timer_handle);
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert_eq!(
            w.marks.target.synced_presents(),
            sync_before + 1,
            "once cooldown expires, the banked signal must paint exactly one synced frame"
        );
        assert!(w.latch.is_none());
    }

    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[test]
fn unfocused_watch_revalidates_full_screen_when_game_goes_windowed_on_same_hwnd() {
    thread_local! {
        static IS_FS: Cell<bool> = const { Cell::new(true) };
    }
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    IS_FS.set(true);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || GAME;
        state.full_screen_check = || IS_FS.get();
    }
    overlay.set_full_screen_game(Some(Some(bounds)));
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
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .full_screen_game,
        Some(Some(bounds))
    );

    // Game goes windowed on the same HWND (`GAME`).
    IS_FS.set(false);
    overlay.state.borrow_mut().focus_moved(GAME, true);
    assert!(
        overlay.is_open(),
        "same HWND staying in front keeps the unfocused overlay open"
    );
    assert_eq!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .full_screen_game,
        None,
        "watch tick must clear full_screen_game once the same HWND is no longer full screen"
    );

    // Subsequent drag move after an idle gap must NOT use immediate Present(0).
    let freq = crate::vblank_guard::qpc_freq();
    let imm_before = {
        let mut state = overlay.state.borrow_mut();
        state.windows[0].vblank.set_rate(Some(240.0), freq);
        state.on_down(Point { x: 100, y: 100 });
        state.windows[0].signal_taken = true;
        state.windows[0].presented_at = Some(Instant::now() - Duration::from_millis(20));
        state.windows[0].marks.target.immediate_presents()
    };
    overlay
        .state
        .borrow_mut()
        .on_move(Point { x: 180, y: 160 }, true);
    assert_eq!(
        overlay.state.borrow().windows[0]
            .marks
            .target
            .immediate_presents(),
        imm_before,
        "once game goes windowed, drag input must no longer emit SyncInterval = 0 presents"
    );
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[test]
fn tooltip_and_lens_timer_redraws_never_trigger_immediate_present() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    overlay.set_full_screen_game(Some(Some(bounds)));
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

    let freq = crate::vblank_guard::qpc_freq();
    // 1. TOOLTIP_TIMER (`show_tip`) after a long idle gap on an unfocused game output.
    let imm_before_tip = {
        let mut state = overlay.state.borrow_mut();
        state.windows[0].vblank.set_rate(Some(240.0), freq);
        state.windows[0].signal_taken = true;
        state.windows[0].presented_at = Some(Instant::now() - Duration::from_millis(30));
        let first_id = state.session.as_ref().unwrap().bar.controls[0].id;
        let s = state.session.as_mut().unwrap();
        s.tip.blocked = false;
        s.tip.over = Some((TipBar::Capture, first_id));
        s.tip.shown = None;
        state.windows[0].marks.target.immediate_presents()
    };
    overlay.state.borrow_mut().show_tip();
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .tip
            .shown
            .is_some(),
        "show_tip must actually show a tooltip so redraw runs"
    );
    assert_eq!(
        overlay.state.borrow().windows[0]
            .marks
            .target
            .immediate_presents(),
        imm_before_tip,
        "TOOLTIP_TIMER redraw must never count as Input or trigger Present(0)"
    );

    // 2. LOUPE_TIMER (`on_loupe_timer`) after a long idle gap on an unfocused game output.
    let imm_before_lens = {
        let mut state = overlay.state.borrow_mut();
        state.windows[0].signal_taken = true;
        state.windows[0].presented_at = Some(Instant::now() - Duration::from_millis(30));
        let now = Instant::now();
        let s = state.session.as_mut().unwrap();
        s.nudged_until = Some(now - Duration::from_millis(1));
        s.lens_pointer = Some(Point { x: 400, y: 300 });
        state.windows[0].marks.target.immediate_presents()
    };
    overlay.state.borrow_mut().on_loupe_timer(Instant::now());
    assert_eq!(
        overlay.state.borrow().windows[0]
            .marks
            .target
            .immediate_presents(),
        imm_before_lens,
        "LOUPE_TIMER redraw must never count as Input or trigger Present(0)"
    );

    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

#[test]
fn shell_dismissal_finishes_immediately_when_start_closes_back_to_game() {
    const SHELL_HWND: isize = 0x500;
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
        state.full_screen_check = || true;
    }
    FG.set(SHELL_HWND);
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
        state.full_screen_check = || true;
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
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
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
            false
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
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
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

/// Real 2-monitor caller test for `paint::window_on_game_output`: during an unfocused drag
/// spanning a 240 Hz full-screen game monitor and a 60 Hz secondary monitor, an input move
/// after an idle gap uses an immediate present (`SyncInterval = 0`) ONLY on the game output
/// while the secondary monitor stays display-paced.
#[test]
fn mixed_output_drag_uses_immediate_present_only_on_game_output() {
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
    overlay.set_full_screen_game(Some(Some(mon_game)));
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

    let freq = crate::vblank_guard::qpc_freq();
    {
        let mut state = overlay.state.borrow_mut();
        state.windows[0].refresh_hz = Some(Some(240.0));
        state.windows[0].vblank.set_rate(Some(240.0), freq);
        state.windows[1].refresh_hz = Some(Some(60.0));
        state.windows[1].vblank.set_rate(Some(60.0), freq);
    }

    // Start a drag spanning BOTH monitors.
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
    overlay.set_full_screen_game(Some(Some(mon_game)));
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

/// Pass 5 Finding 1B:
/// 1. The 250 ms watch during a pending promotion must cancel immediately on a confirmed
///    foreign window instead of waiting out the 500 ms timeout (which would allow switching
///    back to the game before timeout to trigger a monitor copy or quiet recording).
/// 2. An unknown (`shown_over == 0`) or null (`foreground == 0`) owner must never count as
///    permission for the promotion refusal action (copy or recording).
#[test]
fn watch_cancels_on_foreign_app_during_pending_promotion_before_timeout_and_null_owner_never_refuses()
 {
    const FOREIGN: isize = 0x9200;
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    fn queue(req: snip_win::ForegroundRequest) -> bool {
        REQS.with(|q| q.borrow_mut().push(req));
        true
    }

    // 1. Watch sees foreign app at 250 ms (< 500 ms timeout) during pending promotion ->
    //    must cancel immediately; switching back to GAME later cannot trigger refusal copy.
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || FG.get();
        state.owns_window = |_| false;
        state.full_screen_check = || FG.get() == GAME;
        state.take_foreground_on_helper = queue;
    }
    FG.set(GAME);
    REQS.with(|q| q.borrow_mut().clear());
    overlay.set_full_screen_game(Some(Some(bounds)));
    overlay.set_full_screen_open_check(Some((GAME, true)));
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
    overlay.state.borrow_mut().promote_to_focused();
    assert_eq!(REQS.with(|q| q.borrow().len()), 1);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground_pending.as_mut().unwrap().since =
            Instant::now() - Duration::from_millis(250);
    }
    // User Alt+Tabs to FOREIGN at 250 ms; watch runs before the 500 ms timeout.
    FG.set(FOREIGN);
    overlay.state.borrow_mut().focus_moved(FOREIGN, true);
    assert!(
        !overlay.is_open(),
        "watch must cancel immediately on a confirmed foreign app during pending promotion"
    );
    assert!(
        matches!(overlay.take_result(), Some((OverlayResult::Cancelled, _))),
        "foreign switch during promotion must cancel, never produce a capture"
    );
    settle_frames(&mut overlay);

    // 2. Null foreground (0) when promote enqueue fails must NEVER trigger instant copy or
    //    instant quiet recording.
    for is_video in [false, true] {
        let (mut overlay, layout) = hidden_overlay(bounds, false);
        {
            let mut state = overlay.state.borrow_mut();
            state.foreground = || FG.get();
            state.owns_window = |_| false;
            state.full_screen_check = || true;
            state.take_foreground_on_helper = |_| false;
        }
        FG.set(GAME);
        overlay.set_full_screen_game(Some(Some(bounds)));
        overlay.set_full_screen_open_check(Some((GAME, true)));
        if is_video {
            overlay.set_video(true, true);
        }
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
        // Transient null foreground when cursor trap fires and helper enqueue fails.
        FG.set(0);
        overlay.state.borrow_mut().promote_to_focused();
        assert!(
            !matches!(
                overlay.take_result(),
                Some((OverlayResult::Copy(..) | OverlayResult::Record(..), _))
            ),
            "null foreground (0) must never authorize refusal copy or recording (video={is_video})"
        );
        overlay.state.borrow_mut().close();
        settle_frames(&mut overlay);
    }
}

/// Pass 5 Finding 2A:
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
        state.full_screen_check = || FG.get() == GAME;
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
    let show_req = REQS.with(|q| q.borrow_mut().pop()).expect("show queued");

    // Show gen 1 times out and downgrades to Unfocused over GAME.
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground_pending.as_mut().unwrap().since =
            Instant::now() - Duration::from_millis(600);
    }
    overlay.state.borrow_mut().focus_moved(GAME, true);
    assert_eq!(overlay.activation(), Some(Activation::Unfocused));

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

/// Pass 5 Finding 3:
/// 1. Starting unfocused, promoting to focused, and delivering a queued hook Esc right after
///    promotion succeeds must still close the overlay.
/// 2. An owned Show timeout (Facet already in front when 500 ms elapses) must complete like
///    a successful reply, releasing the cursor clip once.
/// 3. A transient null foreground (`0`) on Show timeout must keep Esc routed through the hook.
#[test]
fn esc_accepted_after_promotion_and_owned_show_timeout_releases_clip_and_null_fg_keeps_esc_routed()
{
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static CLIP_FREED: Cell<usize> = const { Cell::new(0) };
        static REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    fn queue(req: snip_win::ForegroundRequest) -> bool {
        REQS.with(|q| q.borrow_mut().push(req));
        true
    }
    let esc = snip_win::OverlayKey {
        vk: VK_ESCAPE.0,
        ctrl: false,
        ctrl_used: false,
        shift: false,
        alt: false,
    };

    let bounds = rect(0, 0, 640, 360);

    // 1. Unfocused -> promote -> succeed -> queued hook Esc arrives -> must close!
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || FG.get();
        state.owns_window = |_| false;
        state.full_screen_check = || FG.get() == GAME;
        state.take_foreground_on_helper = queue;
        state.free_clip = || CLIP_FREED.set(CLIP_FREED.get() + 1);
    }
    let hwnd = overlay.state.borrow().windows[0].hwnd.0 as isize;
    FG.set(GAME);
    CLIP_FREED.set(0);
    REQS.with(|q| q.borrow_mut().clear());
    overlay.set_full_screen_game(Some(Some(bounds)));
    overlay.set_full_screen_open_check(Some((GAME, true)));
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
    overlay.state.borrow_mut().promote_to_focused();
    let req = REQS.with(|q| q.borrow_mut().pop()).unwrap();
    FG.set(hwnd);
    overlay
        .state
        .borrow_mut()
        .on_foreground_done(req.wparam, true);
    assert_eq!(overlay.activation(), Some(Activation::Focused));
    overlay.on_hook_key(esc);
    assert!(
        !overlay.is_open(),
        "queued hook Esc arriving right after promotion succeeds must still close the overlay"
    );
    settle_frames(&mut overlay);

    // 2. Owned Show timeout: Facet is already in front when 500 ms elapses -> must release
    //    the cursor clip once and mark had_focus cleanly.
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || FG.get();
        state.owns_window = |_| false;
        state.full_screen_check = || FG.get() == GAME;
        state.take_foreground_on_helper = queue;
        state.free_clip = || CLIP_FREED.set(CLIP_FREED.get() + 1);
    }
    let hwnd = overlay.state.borrow().windows[0].hwnd.0 as isize;
    FG.set(GAME);
    CLIP_FREED.set(0);
    REQS.with(|q| q.borrow_mut().clear());
    overlay.set_full_screen_game(Some(Some(bounds)));
    overlay.set_full_screen_open_check(Some((GAME, true)));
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
    let req = REQS.with(|q| q.borrow_mut().pop()).unwrap();
    assert_eq!(CLIP_FREED.get(), 0);
    FG.set(hwnd);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground_pending.as_mut().unwrap().since =
            Instant::now() - Duration::from_millis(600);
    }
    overlay.state.borrow_mut().focus_moved(hwnd, true);
    assert_eq!(
        CLIP_FREED.get(),
        1,
        "owned Show timeout must complete like a successful reply and release cursor clip"
    );
    assert!(overlay.state.borrow().session.as_ref().unwrap().had_focus);
    assert!(!overlay.wants_hook_escape());
    // Late reply must not double-free or restore away.
    overlay
        .state
        .borrow_mut()
        .on_foreground_done(req.wparam, true);
    assert_eq!(CLIP_FREED.get(), 1);
    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);

    // 3. Transient null foreground (0) at Show timeout must keep Esc routed through hook.
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || FG.get();
        state.owns_window = |_| false;
        state.full_screen_check = || FG.get() == GAME;
        state.take_foreground_on_helper = queue;
        state.free_clip = || CLIP_FREED.set(CLIP_FREED.get() + 1);
    }
    FG.set(GAME);
    CLIP_FREED.set(0);
    REQS.with(|q| q.borrow_mut().clear());
    overlay.set_full_screen_game(Some(Some(bounds)));
    overlay.set_full_screen_open_check(Some((GAME, true)));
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
    assert!(overlay.wants_hook_escape());
    FG.set(0);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground_pending.as_mut().unwrap().since =
            Instant::now() - Duration::from_millis(600);
    }
    overlay.state.borrow_mut().focus_moved(0, true);
    assert!(
        overlay.wants_hook_escape(),
        "Esc must remain routed through a transient null foreground"
    );
    assert_eq!(
        CLIP_FREED.get(),
        0,
        "null foreground must never release clip"
    );
    overlay.on_hook_key(esc);
    assert!(!overlay.is_open());
    settle_frames(&mut overlay);
}

/// Pass 5 Finding 5: when Start/shell dismisses back to a full-screen game, adopting the game
/// must also record the game's off-UI-thread restore policy so subsequent promotions, repairs,
/// and exit restores never call synchronous `SetForegroundWindow` on the UI thread.
#[test]
fn shell_dismissal_back_to_game_adopts_game_restore_policy_for_promote_and_close() {
    const SHELL_HWND: isize = 0x500;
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
        state.full_screen_check = || FG.get() == GAME;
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

    // Start closes back to GAME.
    FG.set(GAME);
    overlay.state.borrow_mut().on_shell_timer(target);

    // Promote over GAME, succeed, then close: restore must go to helper, never sync UI thread.
    {
        let mut state = overlay.state.borrow_mut();
        state.promote_to_focused();
        let p = state.foreground_pending.expect("promotion queued");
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

/// Pass 5 Finding 6: releasing a drag into Quick markup while an immediate-present cooldown is
/// active leaves `frame_driven() == false` and `latch_active() == false`, yet `frame_waits()`
/// must still include the armed cooldown timer handle so the final Quick-markup frame wakes up.
#[test]
fn cooldown_timer_stays_in_frame_waits_and_paints_after_release_into_quick_markup() {
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    overlay.set_full_screen_game(Some(Some(bounds)));
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show_with(
            frozen,
            Vec::new(),
            Mode::Rectangle,
            true,
            Activation::Unfocused,
        )
        .unwrap();
    settle_frames(&mut overlay);

    let waitable = overlay.state.borrow().windows[0]
        .pacer()
        .frame_waitable()
        .expect("paced overlay marks target has waitable handle");
    let freq = crate::vblank_guard::qpc_freq();
    {
        let mut state = overlay.state.borrow_mut();
        state.windows[0].vblank.set_rate(Some(2.0), freq);
        state.windows[0].signal_taken = false;
        state.windows[0].latch = None;
        state.latch.timer = LatchTimer::new();
        state.on_down(Point { x: 100, y: 100 });
        state.windows[0].immediate_cooldown_until = None;
        state.windows[0].latch = None;
        state.windows[0].presented_at = Some(Instant::now() - Duration::from_millis(800));
    }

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
    let timer_handle = overlay
        .state
        .borrow()
        .latch
        .timer
        .as_ref()
        .unwrap()
        .handle();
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

/// Pass 5 Finding 7: lens timer callbacks (`lens_moment`) for unfocused Ctrl release polling,
/// Ctrl hold expiry (`ctrl_showed`), and hint creation (`show_ctrl_hint`, `show_zones_hint`)
/// must redraw with `Taker::Timer` and never trigger `Present(0)`.
#[test]
fn lens_timer_ctrl_poll_hold_expiry_and_hints_never_trigger_immediate_present() {
    thread_local! {
        static CTRL_DOWN: Cell<bool> = const { Cell::new(false) };
    }
    let bounds = rect(0, 0, 640, 360);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    overlay.set_selection_magnifier(MagnifierMode::Ctrl);
    overlay.set_magnifier_hint_shown(0);
    overlay.set_full_screen_game(Some(Some(bounds)));
    {
        let mut state = overlay.state.borrow_mut();
        state.ctrl_now = || CTRL_DOWN.get();
    }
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

    let freq = crate::vblank_guard::qpc_freq();
    let arm_idle_gap = |overlay: &Overlay| {
        let mut state = overlay.state.borrow_mut();
        state.windows[0].vblank.set_rate(Some(20.0), freq);
        state.windows[0].presented_at = Some(Instant::now() - Duration::from_millis(120));
        state.windows[0].signal_taken = true;
        state.windows[0].immediate_cooldown_until = None;
        state.windows[0].latch = None;
    };

    // Place pointer in selection area so `ctrl_target()` is Some.
    overlay
        .state
        .borrow_mut()
        .on_move(Point { x: 200, y: 180 }, false);

    // 1. Ctrl hold expiry (`ctrl.tick` -> `ctrl_showed`) via `on_loupe_timer`:
    let t0 = Instant::now();
    CTRL_DOWN.set(true);
    overlay.state.borrow_mut().set_ctrl(true, t0);
    arm_idle_gap(&overlay);
    let imm_before = overlay.state.borrow().windows[0]
        .marks
        .target
        .immediate_presents();
    overlay
        .state
        .borrow_mut()
        .on_loupe_timer(t0 + Duration::from_secs(2));
    assert_eq!(
        overlay.state.borrow().windows[0]
            .marks
            .target
            .immediate_presents(),
        imm_before,
        "Ctrl hold expiry inside lens_moment must never trigger Present(0)"
    );

    // 2. Unfocused Ctrl release polling (`sync_ctrl` -> `set_ctrl(false)`) via `on_loupe_timer`:
    CTRL_DOWN.set(false);
    arm_idle_gap(&overlay);
    overlay
        .state
        .borrow_mut()
        .on_loupe_timer(Instant::now() + Duration::from_secs(3));
    assert_eq!(
        overlay.state.borrow().windows[0]
            .marks
            .target
            .immediate_presents(),
        imm_before,
        "unfocused Ctrl release polling inside lens_moment must never trigger Present(0)"
    );

    // 3. Hint creation (`show_ctrl_hint`) via `on_loupe_timer`:
    {
        let mut state = overlay.state.borrow_mut();
        state.magnifier_hint_shown = 0;
        let s = state.session.as_mut().unwrap();
        s.ctrl_hint_shown = false;
        s.hint = None;
    }
    overlay.state.borrow_mut().on_down(Point { x: 100, y: 100 });
    overlay
        .state
        .borrow_mut()
        .on_move(Point { x: 240, y: 200 }, true);
    let hint_due = overlay
        .state
        .borrow()
        .lens_due(Instant::now())
        .expect("Ctrl hint must be scheduled during drag");
    arm_idle_gap(&overlay);
    let imm_before_hint = overlay.state.borrow().windows[0]
        .marks
        .target
        .immediate_presents();
    overlay
        .state
        .borrow_mut()
        .on_loupe_timer(hint_due + Duration::from_millis(10));
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .hint
            .is_some(),
        "Ctrl hint must actually show on timer"
    );
    assert_eq!(
        overlay.state.borrow().windows[0]
            .marks
            .target
            .immediate_presents(),
        imm_before_hint,
        "hint creation inside lens_moment must never trigger Present(0)"
    );

    overlay.state.borrow_mut().close();
    settle_frames(&mut overlay);
}

/// Pass 5 Finding 8: on an ordinary animated desktop open (with frame-trace profiling off),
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
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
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

/// Property-style state-machine test of the unified game foreground invariants under random
/// interleavings of foreground changes, helper take/restore replies (in-order, late, and
/// out-of-order), watch ticks, timeouts, cursor-trap promotions, and Esc presses:
/// 1. No capture or recording ever triggers after a confirmed foreign switch.
/// 2. No foreground take or restore ever targets a window the user did not choose (foreign or 0),
///    and no stale restore ever undoes a newer pending take or confirmed focus.
/// 3. Esc always closes an open session in every acquisition state.
/// 4. Cursor clip (`free_clip`) is released ONLY when live foreground ownership is confirmed.
#[test]
fn game_foreground_state_machine_invariants_hold_under_random_interleavings() {
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

    const FOREIGN: isize = 0x8888;

    #[derive(Debug, Clone, Copy)]
    enum FgTarget {
        Game,
        Foreign,
        Null,
        Overlay,
    }

    #[derive(Debug, Clone, Copy)]
    enum FgEvent {
        SwitchFg(FgTarget),
        WatchTick {
            timed_out: bool,
        },
        TriggerPromote,
        DeliverTakeReply {
            pick: u8,
            set_ok: bool,
            raced_to_overlay: bool,
        },
        RunQueuedRestore {
            pick: u8,
            expired: bool,
        },
        PressEsc {
            via_hook: bool,
        },
    }

    fn fg_target_strategy() -> impl Strategy<Value = FgTarget> {
        prop_oneof![
            Just(FgTarget::Game),
            Just(FgTarget::Foreign),
            Just(FgTarget::Null),
            Just(FgTarget::Overlay),
        ]
    }

    fn event_strategy() -> impl Strategy<Value = FgEvent> {
        prop_oneof![
            3 => fg_target_strategy().prop_map(FgEvent::SwitchFg),
            3 => any::<bool>().prop_map(|timed_out| FgEvent::WatchTick { timed_out }),
            2 => Just(FgEvent::TriggerPromote),
            3 => (any::<u8>(), any::<bool>(), any::<bool>()).prop_map(
                |(pick, set_ok, raced_to_overlay)| FgEvent::DeliverTakeReply {
                    pick,
                    set_ok,
                    raced_to_overlay,
                },
            ),
            2 => (any::<u8>(), any::<bool>()).prop_map(|(pick, expired)| {
                FgEvent::RunQueuedRestore { pick, expired }
            }),
            2 => any::<bool>().prop_map(|via_hook| FgEvent::PressEsc { via_hook }),
        ]
    }

    let case_strategy = (
        any::<bool>(),
        any::<bool>(),
        prop_oneof![
            Just(FgTarget::Game),
            Just(FgTarget::Foreign),
            Just(FgTarget::Null),
        ],
        proptest::collection::vec(event_strategy(), 1..=18),
    );

    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static OVERLAY_HWND: Cell<isize> = const { Cell::new(0) };
        static BAD_CLIP_RELEASE: Cell<bool> = const { Cell::new(false) };
        static SYNC_RESTORE_CALLED: Cell<bool> = const { Cell::new(false) };
        static TAKE_QUEUE: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
        static RESTORE_QUEUE: RefCell<Vec<snip_win::RestoreForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }

    let bounds = rect(0, 0, 640, 360);
    let (overlay, layout) = hidden_overlay(bounds, true);
    let overlay_hwnd = overlay.state.borrow().windows[0].hwnd.0 as isize;
    OVERLAY_HWND.set(overlay_hwnd);
    {
        let mut state = overlay.state.borrow_mut();
        state.foreground = || FG.get();
        state.owns_window = |_| false;
        state.full_screen_check = || FG.get() == GAME;
        state.free_clip = || {
            if FG.get() != OVERLAY_HWND.get() {
                BAD_CLIP_RELEASE.set(true);
            }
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

    let esc = snip_win::OverlayKey {
        vk: VK_ESCAPE.0,
        ctrl: false,
        ctrl_used: false,
        shift: false,
        alt: false,
    };

    let mut runner = TestRunner::new(Config {
        cases: 128,
        failure_persistence: None,
        ..Config::default()
    });
    runner
        .run(&case_strategy, |(start_focused, video_mode, pre_show_fg, events)| {
            // Reset per-case state cleanly.
            let mut overlay = overlay.borrow_mut();
            overlay.state.borrow_mut().close();
            overlay.end_exit();
            let _ = overlay.take_result();
            BAD_CLIP_RELEASE.set(false);
            SYNC_RESTORE_CALLED.set(false);
            TAKE_QUEUE.with(|q| q.borrow_mut().clear());
            RESTORE_QUEUE.with(|q| q.borrow_mut().clear());

            let resolve_fg = |t: FgTarget| match t {
                FgTarget::Game => GAME,
                FgTarget::Foreign => FOREIGN,
                FgTarget::Null => 0,
                FgTarget::Overlay => overlay_hwnd,
            };

            let initial_fg = resolve_fg(pre_show_fg);
            FG.set(initial_fg);
            let mut foreign_observed = matches!(pre_show_fg, FgTarget::Foreign);

            overlay.set_video(video_mode, video_mode);
            overlay.set_full_screen_game(Some(Some(bounds)));
            overlay.set_full_screen_open_check(Some((GAME, true)));
            let frozen = grey_frozen(&mut overlay, &layout);
            overlay
                .show_with(
                    frozen,
                    Vec::new(),
                    Mode::Rectangle,
                    false,
                    if start_focused {
                        Activation::Focused
                    } else {
                        Activation::Unfocused
                    },
                )
                .unwrap();

            if foreign_observed {
                prop_assert!(
                    !overlay.is_open(),
                    "foreign switch during freeze must cancel before showing"
                );
            }

            let check_invariants = |overlay: &mut Overlay, foreign_observed: bool| -> Result<(), TestCaseError> {
                prop_assert!(
                    !BAD_CLIP_RELEASE.get(),
                    "free_clip must ONLY run when foreground ownership is confirmed"
                );
                prop_assert!(
                    !SYNC_RESTORE_CALLED.get(),
                    "game session must never invoke synchronous UI-thread restore_foreground"
                );
                // Every queued take must target GAME (never FOREIGN or 0).
                let bad_take = TAKE_QUEUE.with(|q| {
                    q.borrow()
                        .iter()
                        .any(|r| r.expected_foreground == FOREIGN || r.expected_foreground == 0)
                });
                prop_assert!(
                    !bad_take,
                    "helper take request must never target FOREIGN or 0"
                );
                // Every queued restore must target GAME (never FOREIGN or 0).
                let bad_restore = RESTORE_QUEUE.with(|q| {
                    q.borrow()
                        .iter()
                        .any(|r| r.target == FOREIGN || r.target == 0)
                });
                prop_assert!(
                    !bad_restore,
                    "helper restore request must never target FOREIGN or 0"
                );
                // Bound `shown_over` must never adopt FOREIGN.
                if let Some(s) = overlay.state.borrow().session.as_ref() {
                    prop_assert_ne!(
                        s.shown_over,
                        FOREIGN,
                        "session must never adopt a foreign window as shown_over"
                    );
                    if !s.had_focus {
                        prop_assert!(
                            s.activation == Activation::Unfocused
                                || overlay.state.borrow().wants_hook_escape(),
                            "Esc must stay routed through hook whenever ownership is not yet confirmed"
                        );
                    }
                }
                if foreign_observed {
                    let result = overlay.take_result();
                    prop_assert!(
                        !matches!(
                            result,
                            Some((OverlayResult::Copy(..) | OverlayResult::Record(..), _))
                        ),
                        "confirmed foreign switch observed by state machine must never lead to an unintended Copy or Record"
                    );
                }
                Ok(())
            };

            check_invariants(&mut overlay, foreign_observed)?;

            for ev in events {
                match ev {
                    FgEvent::SwitchFg(target) => {
                        let next = resolve_fg(target);
                        FG.set(next);
                    }
                    FgEvent::WatchTick { timed_out } => {
                        if timed_out
                            && let Some(p) = overlay.state.borrow_mut().foreground_pending.as_mut()
                        {
                            p.since = Instant::now() - Duration::from_millis(600);
                        }
                        let cur = FG.get();
                        if overlay.is_open() && cur == FOREIGN {
                            foreign_observed = true;
                        }
                        overlay.state.borrow_mut().focus_moved(cur, true);
                    }
                    FgEvent::TriggerPromote => {
                        if overlay.is_open() && FG.get() == FOREIGN {
                            foreign_observed = true;
                        }
                        overlay.state.borrow_mut().promote_to_focused();
                    }
                    FgEvent::DeliverTakeReply {
                        pick,
                        set_ok,
                        raced_to_overlay,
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
                            let live_match =
                                req.token.is_live() && FG.get() == req.expected_foreground;
                            if set_ok && (live_match || raced_to_overlay) {
                                // Only allow simulating an in-flight SetForegroundWindow
                                // landing on overlay when the current fg wasn't FOREIGN
                                // (post-attach check in `run_foreground_helper_job` aborts
                                // when fg moved to FOREIGN before SetForegroundWindow).
                                if FG.get() != FOREIGN {
                                    FG.set(req.hwnd);
                                }
                            }
                            if overlay.is_open() && FG.get() == FOREIGN {
                                foreign_observed = true;
                            }
                            overlay
                                .state
                                .borrow_mut()
                                .on_foreground_done(req.wparam, set_ok);
                        }
                    }
                    FgEvent::RunQueuedRestore { pick, expired } => {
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
                            let cur = FG.get();
                            let had_pending_take =
                                overlay.state.borrow().foreground_pending.is_some();
                            let confirmed_focused = overlay
                                .state
                                .borrow()
                                .session
                                .as_ref()
                                .is_some_and(|s| s.activation == Activation::Focused && s.had_focus);
                            let live = req.token.is_live();
                            let ours = if cur == 0 {
                                req.allow_none_until.is_some() && !expired
                            } else {
                                req.expected_ours.contains(&cur)
                            };
                            if live && ours && cur != req.target {
                                // A live restore executing while our overlay holds focus must
                                // NEVER happen if a newer take is pending or active focus is
                                // confirmed!
                                prop_assert!(
                                    !(had_pending_take && cur == overlay_hwnd),
                                    "live restore must never undo a newer pending take"
                                );
                                prop_assert!(
                                    !(confirmed_focused && cur == overlay_hwnd),
                                    "live restore must never undo confirmed overlay focus"
                                );
                                prop_assert_ne!(
                                    cur,
                                    FOREIGN,
                                    "restore must never steal foreground from FOREIGN"
                                );
                                FG.set(req.target);
                                if req.msg != 0 {
                                    overlay
                                        .state
                                        .borrow_mut()
                                        .on_restore_done(req.wparam, true);
                                }
                            } else if req.msg != 0 {
                                overlay
                                    .state
                                    .borrow_mut()
                                    .on_restore_done(req.wparam, cur == req.target);
                            }
                        }
                    }
                    FgEvent::PressEsc { via_hook } => {
                        let was_open = overlay.is_open();
                        if was_open {
                            if via_hook {
                                overlay.on_hook_key(esc);
                            } else {
                                let hooked = overlay.activation() == Some(Activation::Unfocused)
                                    || overlay.wants_hook_escape();
                                if hooked {
                                    overlay.on_hook_key(esc);
                                } else {
                                    overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS);
                                }
                            }
                            prop_assert!(
                                !overlay.is_open(),
                                "Esc must ALWAYS close an open overlay in every acquisition state"
                            );
                        }
                    }
                }
                check_invariants(&mut overlay, foreign_observed)?;
            }

            overlay.state.borrow_mut().close();
            overlay.end_exit();
            Ok(())
        })
        .unwrap();
}
