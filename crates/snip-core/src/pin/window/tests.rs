use super::*;
use snip_geometry::{Bitmap, Monitor, MonitorId, pin_size};
use windows::Win32::UI::WindowsAndMessaging::{WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE};

/// One monitor of 800 x 600 at the desktop's origin, in place of the real ones.
const SCREEN: Rect = Rect {
    left: 0,
    top: 0,
    right: 800,
    bottom: 600,
};

fn rect(left: i32, top: i32, w: i32, h: i32) -> Rect {
    Rect {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

#[test]
fn a_click_through_badge_stays_reachable_on_the_visible_part_of_the_pin() {
    for screen in [SCREEN, SCREEN.translate(-1600, -600)] {
        for scale in [100, 150, 225, 300] {
            for (dx, dy, w, h, zoom) in [
                (180, 130, 320, 240, 1.0),
                (-130, 30, 320, 240, 1.0),
                (60, -55, 320, 240, 1.0),
                (-580, -225, 1600, 1200, 2.0),
                (-2000, -1900, 4000, 3100, 6.0),
                (0, 0, 30, 20, 1.0),
            ] {
                let view = rect(screen.left + dx, screen.top + dy, w, h);
                let placed = place_view(view, screen, snip_render::pin_chrome_margin(scale), zoom);
                let corner = pin_badge(scale, w == 30).translate(view.left, view.top);
                let target = badge_target(&placed, None, corner);
                let visible = placed.chrome.intersect(&screen).unwrap();
                assert_eq!(target.size(), corner.size());
                assert_eq!(target.intersect(&visible), Some(target), "{placed:?}");
                assert_eq!(target, corner.clamp_to(&visible));
            }
        }
    }
    let monitor = |id, bounds| Monitor {
        id: MonitorId(id),
        bounds,
        scale_percent: 100,
        hdr: false,
    };
    let left = SCREEN.translate(-800, 0);
    let layout = Layout::new(vec![monitor(1, left), monitor(2, SCREEN)]).unwrap();
    let gap = Layout::new(vec![monitor(1, left.translate(-80, 0)), monitor(2, SCREEN)]).unwrap();
    for x in [-50, 0] {
        let view = rect(x, 100, 400, 200);
        let placed = place_view(view, SCREEN, snip_render::pin_chrome_margin(100), 1.0);
        let corner = pin_badge(100, false).translate(x, 100);
        assert_eq!(badge_target(&placed, Some(&layout), corner), corner);
        assert_eq!(
            badge_target(&placed, Some(&gap), corner),
            corner.clamp_to(&SCREEN),
            "gap at {x}"
        );
    }
}

/// A hidden pin of a `w` x `h` picture at `at`, its monitor [`SCREEN`], its chrome shown
/// once (as a hover shows it), so its zoom label can be painted in a zoom's commit.
fn pin(w: u32, h: u32, at: Point) -> (super::super::PinManager, HWND, Rc<PinState>) {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Rc::new(Renderer::new(snip_render::Backend::Software).unwrap());
    let mut pins = super::super::PinManager::new(super::super::PinOptions {
        show: false,
        animate: Some(false),
    });
    let mut picture = Bitmap::new(Size { w, h });
    picture.bgra.fill(0xff);
    let id = pins.pin_bitmap(&renderer, &picture, at).unwrap();
    let s = Rc::clone(&pins.find(id).unwrap().window.state);
    let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    fake_screen(&s);
    pins.show_chrome(&renderer, id);
    pins.take_events();
    (pins, hwnd, s)
}

/// The pin's monitors are [`SCREEN`] alone.
fn fake_screen(s: &PinState) {
    let screen = Monitor {
        id: MonitorId(1),
        bounds: SCREEN,
        scale_percent: 100,
        hdr: false,
    };
    s.screens.replace(Some(Layout::new(vec![screen]).unwrap()));
    let mut placed = s.placed.get();
    if placed.screen != Rect::default() {
        placed.screen = SCREEN;
        s.placed.set(placed);
    }
}

fn send(hwnd: HWND, msg: u32, wp: usize, p: Point) {
    let lp = LPARAM(((p.y as u16 as isize) << 16) | p.x as u16 as isize);
    // SAFETY: our hidden window, on this thread: a direct call.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp)), Some(lp)) };
}

/// One Ctrl+wheel notch (`notches` < 0: out) at `at` on the desktop.
fn ctrl_wheel(hwnd: HWND, notches: i16, at: Point) {
    let delta = (notches * 120) as u16 as usize;
    send(hwnd, WM_MOUSEWHEEL, (delta << 16) | MK_CONTROL, at);
}

fn chrome_rect(s: &PinState) -> Rect {
    window_rect(s.chrome.borrow().as_ref().unwrap().hwnd)
}

#[test]
fn nudging_a_pin_stops_at_a_gap_but_crosses_a_shared_edge() {
    let (_pins, hwnd, s) = pin(100, 100, Point { x: 760, y: 100 });
    let monitor = |id, bounds, scale_percent| Monitor {
        id: MonitorId(id),
        bounds,
        scale_percent,
        hdr: false,
    };
    let right = rect(800, 300, 800, 600);
    s.screens.replace(Some(
        Layout::new(vec![monitor(1, SCREEN, 100), monitor(2, right, 100)]).unwrap(),
    ));
    for _ in 0..5 {
        nudge(hwnd, &s, 10, 0);
    }
    let at_edge = window_rect(hwnd);
    assert_eq!(at_edge.left, 800 - PIN_GRAB_DIP);
    assert_eq!(at_edge.top, 100);
    move_view(hwnd, &s, rect(760, 400, 100, 100), SCREEN);
    for _ in 0..5 {
        nudge(hwnd, &s, 10, 0);
    }
    assert_eq!(window_rect(hwnd), rect(810, 400, 100, 100));
    move_view(hwnd, &s, rect(700, 120, 120, 80), SCREEN);
    let layout = Layout::new(vec![monitor(1, SCREEN, 100), monitor(2, right, 200)]).unwrap();
    let drag = Drag {
        at: Point { x: 1, y: 1 },
        desktop: layout.virtual_bounds(),
        keep: PIN_GRAB_DIP,
        slop: 3,
        lifted: true,
        out: false,
    };
    s.screens.replace(Some(layout));
    drag_to(hwnd, &s, drag, Point { x: 99, y: 1 });
    assert_eq!(window_rect(hwnd).left, 800 - PIN_GRAB_DIP);
    move_view(hwnd, &s, rect(1500, 400, 120, 80), right);
    drag_to(hwnd, &s, drag, Point { x: 99, y: 1 });
    assert_eq!(window_rect(hwnd).left, 1600 - 2 * PIN_GRAB_DIP);
}

#[test]
fn a_keyboard_zoom_keeps_a_parked_pin_in_reach() {
    let (pins, hwnd, s) = pin(400, 200, Point { x: -376, y: 100 });
    let id = s.id.get();
    pins.zoom_by(id, -3);
    assert!(window_rect(hwnd).intersect(&SCREEN).is_some());
    assert!(s.zoom.get() < 1.0);
    pins.set_zoom(id, 1.0);
    assert!((window_rect(hwnd).right - 24).abs() <= 1);
}

#[test]
fn a_pins_zoom_stops_where_it_fills_its_monitor() {
    let (_pins, hwnd, s) = pin(200, 150, Point { x: 300, y: 225 });
    let anchor = Point { x: 400, y: 300 };
    for _ in 0..40 {
        ctrl_wheel(hwnd, 1, anchor);
    }
    assert_eq!(s.zoom.get(), 4.0);
    let placed = s.placed.get();
    assert_eq!(placed.view.size(), SCREEN.size());
    assert_eq!(window_rect(hwnd), placed.view, "not cut");
    assert_eq!(placed.offset, Point::default());
    ctrl_wheel(hwnd, 1, anchor);
    assert_eq!(s.zoom.get(), 4.0);
    assert_eq!(window_rect(hwnd), placed.view);
    ctrl_wheel(hwnd, -1, anchor);
    assert!((s.zoom.get() - 4.0 / 1.1).abs() < 1e-5);
}

#[test]
fn a_pin_zoomed_in_past_its_monitor_moves_no_window() {
    let picture = Size { w: 200, h: 150 };
    let (_pins, hwnd, s) = pin(200, 150, Point { x: 300, y: 225 });
    let anchor = Point { x: 400, y: 300 };
    let margin = margin_of(&s);
    assert!(margin > 0, "the chrome follows the pin");
    set_zoom(hwnd, &s, snip_geometry::PIN_MAX_ZOOM, anchor);
    let placed = s.placed.get();
    assert_eq!(window_rect(hwnd), SCREEN, "cut to its monitor");
    assert_eq!(chrome_rect(&s), SCREEN);
    assert_eq!(
        placed.offset,
        Point {
            x: placed.view.left,
            y: placed.view.top
        }
    );
    let offset = s.placed.get().offset;
    send(hwnd, WM_LBUTTONDOWN, 0, anchor);
    // The press reads the real monitors: the made-up one again.
    fake_screen(&s);
    send(hwnd, WM_MOUSEMOVE, 0x0001, Point { x: 450, y: 320 });
    send(hwnd, WM_LBUTTONUP, 0, Point { x: 450, y: 320 });
    assert_eq!(window_rect(hwnd), SCREEN);
    assert_eq!(
        s.placed.get().offset,
        Point {
            x: offset.x + 50,
            y: offset.y + 20
        }
    );
    let anchor = Point { x: 450, y: 320 };
    for _ in 0..64 {
        if s.zoom.get() <= 1. {
            break;
        }
        ctrl_wheel(hwnd, -1, anchor);
    }
    let placed = s.placed.get();
    let zoom = s.zoom.get();
    assert!(zoom <= 1.);
    assert_eq!(window_rect(hwnd), placed.view, "{zoom}: as before");
    assert_eq!(
        chrome_rect(&s),
        rect(
            placed.view.left - margin,
            placed.view.top - margin,
            placed.view.width() as i32 + 2 * margin,
            placed.view.height() as i32 + 2 * margin
        )
    );
    assert_eq!(placed.offset, Point::default());
    assert_eq!(window_rect(hwnd).size(), pin_size(picture, 1.0));
}

/// On a pin cut to its monitor the close button is where the view's top-right corner is,
/// in the window's pixels: hovering it there lights it, and a click there closes the pin.
#[test]
fn a_cut_pins_close_button_is_hit_where_it_shows() {
    let (_pins, hwnd, s) = pin(100, 200, Point { x: 20, y: 50 });
    // 400 % around the picture's top-right corner: 400 x 800, taller than the monitor,
    // its left part off it.
    set_zoom(hwnd, &s, 4.0, Point { x: 120, y: 50 });
    let placed = s.placed.get();
    assert_eq!(placed.view, rect(-280, 50, 400, 800));
    assert_eq!(window_rect(hwnd), rect(0, 50, 120, 550));
    assert_eq!(placed.offset, Point { x: -280, y: 0 });
    let button = close_button(hwnd, &s).expect("room for the button");
    let small = s.chrome.borrow().as_ref().unwrap().layer.small();
    let in_view = pin_close_button(
        placed.view.size(),
        snip_render::window::frame_scale(hwnd.0 as isize),
        small,
    )
    .unwrap();
    assert_eq!(button, in_view.translate(-280, 0));
    assert!(
        button.right <= 120 && button.left >= 0,
        "{button:?} in the window"
    );
    let middle = button.centre();
    send(hwnd, WM_MOUSEMOVE, 0, middle);
    assert!(s.button_hot.get(), "lit");
    send(hwnd, WM_LBUTTONDOWN, 0x0001, middle);
    send(hwnd, WM_LBUTTONUP, 0, middle);
    assert!(s.closing.get(), "closed by its button");
}

/// Hiding, making click-through, closing, parking, or resetting a pin mid-drag must drop
/// its DRR clock boost and clear `grab` (so neither the boost nor mouse capture leaks).
#[test]
fn hide_click_through_and_close_drop_drag_boost_and_grab() {
    let drag = Drag {
        at: Point { x: 10, y: 10 },
        desktop: SCREEN,
        keep: 40,
        slop: 4,
        lifted: true,
        out: false,
    };
    let arm = |s: &PinState| -> bool {
        s.grab.set(Some(drag));
        let boost = snip_render::ClockBoost::start();
        let had_boost = boost.is_some();
        s.drag_boost.set(boost);
        had_boost
    };

    // 1. hide() mid-drag
    let (_pins, hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
    let had_boost = arm(&s);
    hide(hwnd, &s, false);
    assert!(s.grab.get().is_none(), "hide clears grab");
    if had_boost {
        assert!(
            s.drag_boost.take().is_none(),
            "hide must drop drag_boost instead of leaking a DRR boost"
        );
    }

    // 2. click_through(true) mid-drag
    let (_pins, hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
    let had_boost = arm(&s);
    click_through(hwnd, &s, true);
    assert!(s.grab.get().is_none(), "click_through clears grab");
    if had_boost {
        assert!(
            s.drag_boost.take().is_none(),
            "click_through(true) must drop drag_boost"
        );
    }

    // 3. start_close() mid-drag
    let (_pins, hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
    let had_boost = arm(&s);
    start_close(hwnd, &s);
    assert!(s.grab.get().is_none(), "start_close clears grab");
    if had_boost {
        assert!(
            s.drag_boost.take().is_none(),
            "start_close must drop drag_boost"
        );
    }

    // 4. park() and reset() mid-drag
    let (pins, _hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
    let w = &pins.pins[0].window;
    let had_boost = arm(&s);
    w.park();
    assert!(s.grab.get().is_none(), "park clears grab");
    if had_boost {
        assert!(s.drag_boost.take().is_none(), "park must drop drag_boost");
    }
    let had_boost = arm(&s);
    w.reset(PinId(99), Size { w: 120, h: 80 }, false);
    assert!(s.grab.get().is_none(), "reset clears grab");
    if had_boost {
        assert!(s.drag_boost.take().is_none(), "reset must drop drag_boost");
    }
}

fn pin_comp(refreshes: u32, vblank: u64, presented_time: u64) -> compositor_stats::DetailedCounts {
    compositor_stats::DetailedCounts {
        frame: u64::from(refreshes),
        presents: refreshes,
        refreshes,
        vblank_duration: vblank,
        presented_time,
    }
}

fn seed_pin_gate(s: &PinState, vrr: bool) {
    let freq = vblank_guard::qpc_freq();
    let p240 = std::time::Duration::from_nanos(4_166_667);
    let p240_ticks = (freq as f64 / 240.0).round() as u64;
    let p60_ticks = (freq as f64 / 60.0).round() as u64;
    let mut gate = PinBoostGate::default();
    gate.set_nominal_for_test(Some(p240));
    gate.seed_baseline(Some(pin_comp(100, p240_ticks, 10_000_000)));
    s.boost_gate.set(gate);
    let mut q = s.boost_samples.borrow_mut();
    q.clear();
    let step_ticks = if vrr { p60_ticks } else { p240_ticks };
    let mut r = 100u32;
    let mut pt = 10_000_000u64;
    for _ in 0..24 {
        r += 20;
        pt += 20 * step_ticks;
        q.push_back(Some(pin_comp(r, p240_ticks, pt)));
    }
}

#[test]
fn pin_zoom_hover_and_close_hold_timed_motion_boost_without_leaking() {
    let Some(probe) = snip_render::ClockBoost::start() else {
        return;
    };
    drop(probe);

    // 0. Fixed-rate 240 Hz desktop: no boost across zoom, hover, close.
    let (_fixed_pins, fixed_hwnd, fixed_s) = pin(120, 80, Point { x: 100, y: 100 });
    seed_pin_gate(&fixed_s, false);
    for _ in 0..10 {
        ctrl_wheel(fixed_hwnd, 1, Point { x: 160, y: 140 });
    }
    assert!(!has_boost(&fixed_s.motion_boost), "fixed display zoom");
    fixed_s.animate.set(true);
    send(fixed_hwnd, WM_MOUSEMOVE, 0, Point { x: 40, y: 40 });
    assert!(!has_boost(&fixed_s.motion_boost), "fixed display hover");
    send(fixed_hwnd, WM_MOUSELEAVE, 0, Point::default());
    assert!(!has_boost(&fixed_s.motion_boost));
    start_close(fixed_hwnd, &fixed_s);
    assert!(!has_boost(&fixed_s.motion_boost), "fixed display close");
    let (_pins, hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
    seed_pin_gate(&s, true);
    assert!(
        !has_boost(&s.motion_boost),
        "idle pin holds no motion clock boost"
    );

    // 1. Ctrl+wheel zoom holds motion_boost under VRR and drops it when TIMER_BOOST fires.
    ctrl_wheel(hwnd, 1, Point { x: 160, y: 140 });
    assert!(has_boost(&s.motion_boost), "zoom");
    send(hwnd, WM_TIMER, TIMER_BOOST, Point::default());
    assert!(
        !has_boost(&s.motion_boost),
        "TIMER_BOOST expiry must drop motion_boost"
    );

    // 2. Hover enter/leave with animations off does not acquire a boost; with animations on
    //    it acquires motion_boost under VRR and drops it cleanly on TIMER_BOOST.
    send(hwnd, WM_MOUSEMOVE, 0, Point { x: 40, y: 40 });
    assert!(
        !has_boost(&s.motion_boost),
        "non-animated hover must not acquire motion_boost"
    );
    send(hwnd, WM_MOUSELEAVE, 0, Point::default());
    s.animate.set(true);
    send(hwnd, WM_MOUSEMOVE, 0, Point { x: 40, y: 40 });
    assert!(has_boost(&s.motion_boost), "hover enter");
    send(hwnd, WM_TIMER, TIMER_BOOST, Point::default());
    assert!(!has_boost(&s.motion_boost));
    send(hwnd, WM_MOUSELEAVE, 0, Point::default());
    assert!(has_boost(&s.motion_boost), "hover leave");
    send(hwnd, WM_TIMER, TIMER_BOOST, Point::default());
    assert!(!has_boost(&s.motion_boost));

    // 3. Animated close holds motion_boost during the fade and drops it on TIMER_CLOSED.
    start_close(hwnd, &s);
    assert!(has_boost(&s.motion_boost), "animated close");
    send(hwnd, WM_TIMER, TIMER_CLOSED, Point::default());
    assert!(
        !has_boost(&s.motion_boost),
        "completed close must drop motion_boost"
    );

    // 4. Non-animated hide, park, and reset mid-zoom never leak motion_boost.
    let (pins, hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
    seed_pin_gate(&s, true);
    ctrl_wheel(hwnd, 1, Point { x: 160, y: 140 });
    assert!(has_boost(&s.motion_boost));
    hide(hwnd, &s, false);
    assert!(!has_boost(&s.motion_boost), "hide must drop motion_boost");

    let w = &pins.pins[0].window;
    w.reset(PinId(77), Size { w: 120, h: 80 }, false);
    fake_screen(&s);
    seed_pin_gate(&s, true);
    ctrl_wheel(hwnd, 1, Point { x: 160, y: 140 });
    assert!(has_boost(&s.motion_boost));
    w.park();
    assert!(!has_boost(&s.motion_boost), "park must drop motion_boost");

    w.reset(PinId(78), Size { w: 120, h: 80 }, false);
    fake_screen(&s);
    seed_pin_gate(&s, true);
    ctrl_wheel(hwnd, 1, Point { x: 160, y: 140 });
    assert!(has_boost(&s.motion_boost));
    w.reset(PinId(79), Size { w: 120, h: 80 }, false);
    assert!(!has_boost(&s.motion_boost), "reset must drop motion_boost");
}

/// Moving a pin at identical DPI from a 60 Hz monitor to a 240 Hz
/// monitor (no `WM_DPICHANGED` or `WM_DISPLAYCHANGE`) must invalidate `PinBoostGate`'s
/// cached nominal period and fixed-zoom skip counter so VRR stretching (e.g. 90 Hz /
/// 11.1 ms, which is faster than 60 Hz's 16.67 ms) is detected on the 240 Hz monitor.
#[test]
fn pin_same_dpi_move_from_60hz_to_240hz_invalidates_cached_nominal_period() {
    let Some(probe) = snip_render::ClockBoost::start() else {
        return;
    };
    drop(probe);

    let screen_60 = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    let screen_240 = Rect {
        left: 1920,
        top: 0,
        right: 3840,
        bottom: 1080,
    };
    let (_pins, hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
    let layout = Layout::new(vec![
        Monitor {
            id: MonitorId(1),
            bounds: screen_60,
            scale_percent: 100,
            hdr: false,
        },
        Monitor {
            id: MonitorId(2),
            bounds: screen_240,
            scale_percent: 100,
            hdr: false,
        },
    ])
    .unwrap();
    s.screens.replace(Some(layout));
    s.test_screen_hz
        .replace(vec![(screen_60, 60.0), (screen_240, 240.0)]);
    move_view(
        hwnd,
        &s,
        Rect {
            left: 100,
            top: 100,
            right: 220,
            bottom: 180,
        },
        screen_60,
    );

    let freq = vblank_guard::qpc_freq();
    let p60_ticks = (freq as f64 / 60.0).round() as u64;
    let p90_ticks = (freq as f64 / 90.0).round() as u64;
    let p240_ticks = (freq as f64 / 240.0).round() as u64;

    // Seed fresh gate on the 60 Hz monitor (no test_period_locked!) and confirm fixed 60 Hz
    // during zoom (which caches nominal_period = 16.67 ms and sets fixed_zoom_skips = 64).
    let mut gate = PinBoostGate::default();
    gate.seed_baseline(Some(pin_comp(100, p60_ticks, 10_000_000)));
    s.boost_gate.set(gate);
    {
        let mut q = s.boost_samples.borrow_mut();
        q.clear();
        q.push_back(Some(pin_comp(120, p60_ticks, 10_000_000 + 20 * p60_ticks)));
    }
    ctrl_wheel(hwnd, 1, Point { x: 160, y: 140 });
    assert!(
        !has_boost(&s.motion_boost),
        "fixed 60 Hz screen must not acquire motion_boost"
    );
    let p60 = s
        .boost_gate
        .get()
        .nominal_period
        .expect("60 Hz nominal period cached");
    assert!(
        (p60.as_secs_f64() - 1.0 / 60.0).abs() < 1e-4,
        "expected ~60 Hz cached period, got {p60:?}"
    );

    // Move the pin at identical 100% DPI onto the 240 Hz screen (no WM_DPICHANGED /
    // WM_DISPLAYCHANGE).
    move_view(
        hwnd,
        &s,
        Rect {
            left: 2020,
            top: 100,
            right: 2140,
            bottom: 180,
        },
        screen_240,
    );
    assert!(
        s.boost_gate.get().nominal_period.is_none(),
        "moving pin to another screen at the same DPI must invalidate cached nominal_period"
    );

    // Now zoom on the 240 Hz screen while VRR is stretched to 90 Hz (11.1 ms/refresh:
    // stretched relative to 240 Hz's 4.17 ms, but faster than the old 60 Hz's 16.67 ms!).
    {
        let mut q = s.boost_samples.borrow_mut();
        q.clear();
        q.push_back(Some(pin_comp(200, p240_ticks, 20_000_000)));
        q.push_back(Some(pin_comp(220, p240_ticks, 20_000_000 + 20 * p90_ticks)));
    }
    ctrl_wheel(hwnd, 1, Point { x: 2080, y: 140 });
    ctrl_wheel(hwnd, 1, Point { x: 2080, y: 140 });
    let p240 = s
        .boost_gate
        .get()
        .nominal_period
        .expect("240 Hz nominal period refreshed on new screen");
    assert!(
        (p240.as_secs_f64() - 1.0 / 240.0).abs() < 1e-4,
        "expected ~240 Hz refreshed period after move, got {p240:?}"
    );
    assert!(
        has_boost(&s.motion_boost),
        "90 Hz VRR on 240 Hz screen must acquire motion_boost after same-DPI move from 60 Hz"
    );
    send(hwnd, WM_TIMER, TIMER_BOOST, Point::default());
    assert!(!has_boost(&s.motion_boost));
}

#[test]
fn zooming_a_hovered_pin_updates_its_close_button_size_and_visibility() {
    let drain = |pins: &mut super::super::PinManager, r: &Rc<Renderer>| {
        for e in pins.take_events() {
            if let PinEvent::Zoomed { id, zoom, .. } = e {
                pins.show_label(r, id, &format!("{}%", (zoom * 100.0).round() as u32));
            }
        }
    };
    let btn = |s: &PinState| {
        s.chrome
            .borrow()
            .as_ref()
            .unwrap()
            .layer
            .button_state_for_tests()
    };

    // The chrome follows the real monitor's scale, so the pictures do too.
    let at = Point { x: 100, y: 100 };
    let (_probe, hwnd, _) = pin(30, 30, at);
    let scale = snip_render::window::frame_scale(hwnd.0 as isize);
    let px = |dip: u32| dip * scale / 100;

    let (mut pins, hwnd, s) = pin(px(200), px(200), at);
    let r = Rc::clone(s.painter.borrow().as_ref().unwrap());
    s.hovered.set(true);
    sync_chrome(&s);
    let counts = || {
        let chrome = s.chrome.borrow();
        let layer = &chrome.as_ref().unwrap().layer;
        (layer.arts_painted(), layer.work_for_tests())
    };
    for (zoom, want_small, paints) in [
        (0.9, false, 1),
        (0.4, true, 4),
        (0.35, true, 1),
        (1.0, false, 4),
    ] {
        let (before, work) = counts();
        set_zoom(hwnd, &s, zoom, Point { x: 200, y: 200 });
        drain(&mut pins, &r);
        let (after, now) = counts();
        assert_eq!(
            after - before,
            paints,
            "zoom {zoom} repainted the old label"
        );
        assert_eq!(now, work);
        let (small, target, _) = btn(&s);
        assert!(pin_close_button(s.placed.get().view.size(), scale, want_small).is_some());
        assert_eq!((small, target), (want_small, 1.0), "zoom {zoom}");
    }
    // A new pin in the same window starts without the old one's button.
    {
        let chrome = s.chrome.borrow();
        let layer = &chrome.as_ref().unwrap().layer;
        let size = s.placed.get().view.size();
        layer
            .layout_frame(&r, size, None, scale, read_look())
            .unwrap();
        layer.pinned(false).unwrap();
    }
    assert_eq!(btn(&s).1, 0.0);

    let (mut pins, hwnd, s) = pin(px(30), px(30), at);
    let r = Rc::clone(s.painter.borrow().as_ref().unwrap());
    let anchor = Point { x: 115, y: 115 };
    set_zoom(hwnd, &s, 1.5, anchor);
    drain(&mut pins, &r);
    s.hovered.set(true);
    sync_chrome(&s);
    let (_, target, before_at) = btn(&s);
    assert_eq!(target, 1.0);
    set_zoom(hwnd, &s, 1.0, anchor);
    drain(&mut pins, &r);
    let (_, target, after_at) = btn(&s);
    assert!(pin_close_button(s.placed.get().view.size(), scale, true).is_none());
    assert_eq!((target, after_at), (0.0, before_at));
}

#[test]
fn theme_and_contrast_broadcasts_refresh_all_live_pins_including_click_through() {
    use windows::Win32::UI::WindowsAndMessaging::{
        WM_DWMCOLORIZATIONCOLORCHANGED, WM_SYSCOLORCHANGE,
    };
    let _contrast = crate::fixtures::contrast_guard();
    struct ResetLook;
    impl Drop for ResetLook {
        fn drop(&mut self) {
            LOOK.set(None);
            CONTRAST_SEEN.set(snip_render::contrast::generation());
        }
    }
    let _reset = ResetLook;
    CONTRAST_SEEN.set(snip_render::contrast::generation());
    let key = |l: ChromeLook| (l.accent, l.on_accent, l.high_contrast);
    let real = read_look();
    let fake = ChromeLook {
        dark: !real.dark,
        accent: [real.accent[0] ^ 0x55, 0x20, 0x30, 0xff],
        on_accent: [0xff, 0xff, 0xff, 0xff],
        high_contrast: !real.high_contrast,
        animate: false,
    };
    LOOK.set(Some(fake));
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Rc::new(Renderer::new(snip_render::Backend::Software).unwrap());
    let mut pins = super::super::PinManager::new(super::super::PinOptions {
        show: false,
        animate: Some(false),
    });
    let mut picture = Bitmap::new(Size { w: 120, h: 90 });
    picture.bgra.fill(0xff);
    let ids = [40, 200, 360].map(|x| {
        pins.pin_bitmap(&renderer, &picture, Point { x, y: 40 })
            .unwrap()
    });
    pins.set_click_through(ids[1], true);
    let states = ids.map(|id| Rc::clone(&pins.find(id).unwrap().window.state));
    let hwnds = ids.map(|id| HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void));
    hide(hwnds[2], &states[2], false);
    pins.take_events();
    let ring = |s: &PinState| s.chrome.borrow().as_ref().unwrap().layer.ring_painted_key();

    for (msg, bump_contrast) in [
        (WM_DWMCOLORIZATIONCOLORCHANGED, false),
        (WM_SYSCOLORCHANGE, true),
    ] {
        LOOK.set(Some(fake));
        pins.refresh_look(&renderer);
        assert_eq!(
            (ring(&states[0]), ring(&states[1])),
            (Some(key(fake)), Some(key(fake)))
        );
        if bump_contrast {
            snip_render::contrast::set(Some(snip_render::contrast::NIGHT_SKY));
        }
        send(hwnds[0], msg, 0, Point::default());
        send(hwnds[1], msg, 0, Point::default());
        assert!(crate::fixtures::take_look_wake(hwnds[0]));
        assert!(!crate::fixtures::take_look_wake(hwnds[1]));
        assert_eq!(pins.take_events(), [PinEvent::LookChanged], "msg={msg}");
        pins.refresh_look(&renderer);
        for s in &states {
            let chrome = s.chrome.borrow();
            assert_eq!(
                chrome.as_ref().unwrap().layer.work_for_tests().0,
                0,
                "intermediate presentations"
            );
        }
        assert_eq!(
            (ring(&states[0]), ring(&states[1])),
            (Some(key(real)), Some(key(real)))
        );
        assert!(pins.is_click_through(ids[1]) && pins.is_hidden(ids[2]));
        for s in &states {
            let ch = s.chrome.borrow().as_ref().unwrap().hwnd;
            // SAFETY: plain query of our hidden chrome window.
            assert!(!unsafe { IsWindowVisible(ch) }.as_bool());
        }
    }
}
