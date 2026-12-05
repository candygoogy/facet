//! Arrow keys nudge the pointer.

use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};

use super::super::nudge::nudge_target;
use super::*;

thread_local! {
    static POINTER: Cell<Option<Point>> = const { Cell::new(None) };
}

/// A hidden overlay over a 1280 x 720 screen in `mode`, the lens while Ctrl is held, the pointer at
/// [`POINTER`].
fn nudge_overlay(mode: Mode) -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_selection_magnifier(snip_settings::MagnifierMode::Ctrl);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay.show(frozen, Vec::new(), mode, true).unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().pointer_now = || POINTER.get();
    CURSOR_MOVED.set(None);
    overlay
}

/// A key press of `vk`: whether the overlay used it, and where the pointer went.
fn key(overlay: &mut Overlay, pointer: Point, vk: u16, mods: Mods) -> (bool, Option<Point>) {
    POINTER.set(Some(pointer));
    CURSOR_MOVED.set(None);
    let used = overlay.state.borrow_mut().on_key(vk, mods);
    (used, CURSOR_MOVED.get())
}

#[test]
fn an_arrow_moves_the_pointer_a_pixel_and_ten_with_shift() {
    let mut overlay = nudge_overlay(Mode::Rectangle);
    let p = at(600, 400);
    assert_eq!(
        key(&mut overlay, p, VK_LEFT.0, NO_MODS),
        (true, Some(at(599, 400)))
    );
    assert_eq!(
        key(&mut overlay, p, VK_DOWN.0, NO_MODS),
        (true, Some(at(600, 401)))
    );
    assert_eq!(
        key(&mut overlay, p, VK_RIGHT.0, SHIFT),
        (true, Some(at(610, 400)))
    );
    assert_eq!(
        key(&mut overlay, p, VK_UP.0, SHIFT),
        (true, Some(at(600, 390)))
    );
    // At the screen's edge it stays there; the key is still the overlay's.
    assert_eq!(
        key(&mut overlay, at(0, 5), VK_LEFT.0, NO_MODS),
        (true, None)
    );
    assert_eq!(
        key(&mut overlay, at(1275, 5), VK_RIGHT.0, SHIFT),
        (true, Some(at(1279, 5)))
    );
    // Freeform too, during a drag as before the press.
    let mut freeform = nudge_overlay(Mode::Freeform);
    freeform.state.borrow_mut().on_down(at(300, 300));
    assert_eq!(
        key(&mut freeform, at(300, 300), VK_RIGHT.0, NO_MODS),
        (true, Some(at(301, 300)))
    );
}

#[test]
fn no_nudge_with_a_bar_focused_nor_in_window_mode() {
    let mut overlay = nudge_overlay(Mode::Rectangle);
    // Tab puts the focus on the capture bar: the arrows are not the pointer's.
    assert!(overlay.state.borrow_mut().on_key(VK_TAB.0, NO_MODS));
    assert_eq!(
        key(&mut overlay, at(600, 400), VK_LEFT.0, NO_MODS),
        (false, None)
    );
    let mut window = nudge_overlay(Mode::Window);
    assert_eq!(
        key(&mut window, at(600, 400), VK_LEFT.0, NO_MODS),
        (false, None)
    );
}

/// Where the lens shows `after` from now.
fn lens_after(overlay: &Overlay, after: Duration) -> Option<Point> {
    overlay.state.borrow().lens_at_time(Instant::now() + after)
}

#[test]
fn a_nudge_during_a_drag_shows_the_lens_at_once_for_a_moment() {
    let mut overlay = nudge_overlay(Mode::Rectangle);
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_move(at(700, 500), true);
    // No Ctrl: hidden.
    assert_eq!(lens_after(&overlay, Duration::ZERO), None);
    assert_eq!(
        key(&mut overlay, at(700, 500), VK_RIGHT.0, NO_MODS),
        (true, Some(at(701, 500)))
    );
    assert_eq!(lens_after(&overlay, Duration::ZERO), Some(at(700, 500)));
    // The move Windows sends for it: the lens follows, still shown.
    overlay.state.borrow_mut().on_move(at(701, 500), true);
    assert_eq!(lens_after(&overlay, Duration::ZERO), Some(at(701, 500)));
    // It stays 800 ms after the last key, then goes.
    assert_eq!(
        lens_after(&overlay, Duration::from_millis(750)),
        Some(at(701, 500))
    );
    assert_eq!(lens_after(&overlay, Duration::from_millis(850)), None);
}

#[test]
fn a_nudge_before_the_press_shows_the_lens_at_the_pointer_with_ctrl_too() {
    let mut overlay = nudge_overlay(Mode::Rectangle);
    // Ctrl+arrow nudges as the arrow alone does.
    assert_eq!(
        key(&mut overlay, at(600, 400), VK_LEFT.0, CTRL),
        (true, Some(at(599, 400)))
    );
    assert_eq!(lens_after(&overlay, Duration::ZERO), Some(at(599, 400)));
    assert_eq!(lens_after(&overlay, Duration::from_millis(850)), None);
}

#[test]
fn a_nudge_stays_on_the_overlay_s_monitors() {
    // A monitor left of the main one, shorter: below it is no screen.
    let layout = Layout::new(vec![
        Monitor {
            id: MonitorId(1),
            bounds: rect(-1920, 0, 0, 1080),
            scale_percent: 100,
            hdr: false,
        },
        Monitor {
            id: MonitorId(2),
            bounds: rect(0, 0, 2560, 1440),
            scale_percent: 150,
            hdr: false,
        },
    ])
    .unwrap();
    // Across to the next monitor.
    assert_eq!(nudge_target(at(-1, 500), 1, 0, &layout), at(0, 500));
    // Below the left one: kept on it.
    assert_eq!(nudge_target(at(-5, 1075), 0, 10, &layout), at(-5, 1079));
    // Past the main one's right edge.
    assert_eq!(nudge_target(at(2555, 700), 10, 0, &layout), at(2559, 700));
}
