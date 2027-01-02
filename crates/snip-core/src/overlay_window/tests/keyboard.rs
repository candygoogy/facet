//! Keyboard selection, split with the pointer's nudge.

use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};

use super::*;

thread_local! {
    static POINTER: Cell<Option<Point>> = const { Cell::new(Some(Point { x: 600, y: 400 })) };
}

fn press(overlay: &mut Overlay, vk: u16, mods: Mods) -> bool {
    CURSOR_MOVED.set(None);
    overlay.state.borrow_mut().on_key(vk, mods)
}

fn keyboard_rect(overlay: &Overlay) -> Option<Rect> {
    let state = overlay.state.borrow();
    state.session.as_ref()?.selection.keyboard_rect()
}

#[test]
fn enter_starts_keyboard_selection_and_the_arrows_then_move_it_not_the_pointer() {
    // A hidden overlay over a 1280 x 720 screen, Rectangle mode, Quick markup off, the
    // magnifier on.
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_selection_magnifier(snip_settings::MagnifierMode::Ctrl);
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().pointer_now = || POINTER.get();
    // Before Enter an arrow nudges the pointer.
    assert!(press(&mut overlay, VK_RIGHT.0, NO_MODS));
    assert_eq!(CURSOR_MOVED.get(), Some(at(601, 400)));
    assert!(!overlay.keyboard_selecting());
    // Enter: half the screen, centred. The lens waits for an arrow.
    let lens_at =
        |o: &Overlay, after: Duration| o.state.borrow().lens_at_time(Instant::now() + after);
    assert!(press(&mut overlay, VK_RETURN.0, NO_MODS));
    assert!(overlay.keyboard_selecting());
    assert_eq!(keyboard_rect(&overlay), Some(rect(320, 180, 960, 540)));
    // The nudge before Enter has lingered out.
    assert_eq!(lens_at(&overlay, Duration::from_secs(1)), None);
    // The arrows move it, Ctrl by ten: the lens on its top-left pixel, the corner they
    // place, for a moment after each key. Shift moves the bottom-right corner, and the lens
    // goes there. The pointer stays where it is.
    assert!(press(&mut overlay, VK_LEFT.0, NO_MODS));
    assert_eq!(lens_at(&overlay, Duration::ZERO), Some(at(319, 180)));
    assert!(press(&mut overlay, VK_RIGHT.0, CTRL));
    assert_eq!(lens_at(&overlay, Duration::ZERO), Some(at(329, 180)));
    assert!(press(&mut overlay, VK_DOWN.0, SHIFT));
    assert_eq!(CURSOR_MOVED.get(), None);
    assert_eq!(keyboard_rect(&overlay), Some(rect(329, 180, 969, 541)));
    assert_eq!(lens_at(&overlay, Duration::ZERO), Some(at(968, 540)));
    assert_eq!(lens_at(&overlay, Duration::from_millis(900)), None);
    // Esc leaves keyboard selection; the overlay stays, and the arrows nudge again.
    assert!(press(&mut overlay, VK_ESCAPE.0, NO_MODS));
    assert!(overlay.is_open() && overlay.take_result().is_none());
    assert!(!overlay.keyboard_selecting());
    assert!(press(&mut overlay, VK_LEFT.0, NO_MODS));
    assert_eq!(CURSOR_MOVED.get(), Some(at(599, 400)));
    // Enter, then Enter again: the rectangle is captured, as a release would.
    assert!(press(&mut overlay, VK_RETURN.0, NO_MODS));
    assert!(press(&mut overlay, VK_RETURN.0, NO_MODS));
    match overlay.take_result() {
        Some((OverlayResult::Copy(Region::Rect(r), None), _)) => {
            assert_eq!(r, rect(320, 180, 960, 540));
        }
        Some(_) => panic!("another result than the rectangle copied"),
        None => panic!("no result: the overlay is still open"),
    }
}

#[test]
fn annotation_quick_markup_copies_the_active_draft_without_a_caret() {
    let (mut overlay, _) = overlay_with_the_pen();
    let button = toolbar_button(&overlay, ControlId::AddText);
    let undo = toolbar_button(&overlay, ControlId::Undo);
    let redo = toolbar_button(&overlay, ControlId::Redo);
    {
        let mut state = overlay.state.borrow_mut();
        let hwnd = state.windows[0].hwnd;
        let doc = &mut state.session.as_mut().unwrap().markup.doc;
        doc.add(Object::Redaction(snip_draw::Redaction {
            rect: snip_geometry::RectF {
                left: 620.,
                top: 420.,
                right: 650.,
                bottom: 450.,
            },
        }));
        doc.undo();
        for p in [button, at(740, 550), redo, undo] {
            state.on_down(p);
            state.on_up(p);
            if p == redo || p == undo {
                let markup = &state.session.as_ref().unwrap().markup;
                assert!(markup.editing_label() && markup.doc.can_redo());
                assert_eq!(markup.doc.objects().count(), 0);
            }
        }
        // A held draft redo must not become a document redo on Escape.
        state.handle_message(hwnd, WM_CHAR, WPARAM(65), LPARAM(1));
        state.on_down(undo);
        state.on_up(undo);
        state.on_down(redo);
        assert!(state.on_key(VK_ESCAPE.0, NO_MODS));
        state.on_up(redo);
        let markup = &state.session.as_ref().unwrap().markup;
        assert!(!markup.editing_label() && markup.doc.can_redo());
        assert_eq!(markup.doc.objects().count(), 0);
        state.on_down(at(740, 550));
        state.on_up(at(740, 550));
        // Regular letter keys cannot start capture commands while typing.
        for unit in "Quick markup".encode_utf16() {
            assert!(state.on_key(unit, NO_MODS));
            assert_eq!(
                state.handle_message(hwnd, WM_CHAR, WPARAM(usize::from(unit)), LPARAM(1)),
                Some(LRESULT(0))
            );
        }
        // Alt+Space neither finishes the draft nor activates its menu's Undo.
        assert!(state.on_key(VK_SPACE.0, ALT));
        assert!(state.session.as_ref().unwrap().markup.editing_label());
        assert!(state.on_key(0x5D, NO_MODS));
        assert!(state.on_key(VK_SPACE.0, ALT));
        assert!(state.session.as_ref().unwrap().markup.caption_menu_open());
        assert!(state.on_key(VK_ESCAPE.0, NO_MODS));
        // Alt+0169 composes a single character when Alt is released.
        for digit in [0, 1, 6, 9] {
            state.on_key(0x60 + digit, ALT);
        }
        assert_eq!(
            state.handle_message(hwnd, WM_CHAR, WPARAM(0xa9), LPARAM(1)),
            Some(LRESULT(0))
        );
        assert!(state.on_key(0xbb, CTRL));
        assert!(state.on_key(u16::from(b'C'), CTRL));
    }
    let Some((OverlayResult::Copy(_, Some(doc)), _)) = overlay.take_result() else {
        panic!("missing drawing")
    };
    let Object::Text(label) = doc.objects().next().unwrap().1 else {
        panic!("no text")
    };
    assert_eq!(label.text, "Quick markup©");
    assert_eq!(label.caret, None);
    assert!(label.style.size > 28);
    assert!(label.rect.right <= 801.0 && label.rect.bottom <= 601.0);
}

fn shape_state(overlay: &Overlay) -> ((f32, f32), f32) {
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    match s.markup.doc.objects().last() {
        Some((_, Object::Shape(shape))) => ((shape.a.x, shape.a.y), shape.angle),
        _ => panic!("no shape drawn"),
    }
}

fn selected_shape() -> Overlay {
    let (mut overlay, _) = overlay_with_the_pen();
    overlay.state.borrow_mut().pointer_now = || POINTER.get();
    let shapes = toolbar_button(&overlay, ControlId::Shapes);
    overlay.state.borrow_mut().on_down(shapes);
    overlay.state.borrow_mut().on_up(shapes);
    pointer_drag(&overlay, at(300, 300), at(500, 400));
    settle_frames(&mut overlay);
    assert_eq!(objects(&overlay), 1);
    overlay
}

#[test]
fn with_a_shape_selected_the_arrows_edit_it_before_anything_else() {
    let mut overlay = selected_shape();
    let ((x, y), _) = shape_state(&overlay);
    // An arrow moves the shape a pixel, Ctrl ten; the pointer stays where it is.
    assert!(press(&mut overlay, VK_RIGHT.0, NO_MODS));
    assert!(press(&mut overlay, VK_DOWN.0, CTRL));
    assert_eq!(CURSOR_MOVED.get(), None);
    assert_eq!(shape_state(&overlay).0, (x + 1.0, y + 10.0));
    // Alt+Down stays the mode drop-down's: the shape does not turn.
    press(&mut overlay, VK_DOWN.0, ALT);
    assert_eq!(shape_state(&overlay).1, 0.0);
    settle_frames(&mut overlay);
}

#[test]
fn ctrl_alt_arrows_via_wm_keydown_rotate_shape_without_moving_it() {
    let mut overlay = selected_shape();
    let send_keydown = |o: &Overlay, held: &[u16], vk: u16| {
        crate::win_input::hold_keys_for_tests(held);
        let mut state = o.state.borrow_mut();
        let hwnd = state.windows[0].hwnd;
        state.handle_message(hwnd, WM_KEYDOWN, WPARAM(vk.into()), LPARAM(0));
        crate::win_input::hold_keys_for_tests(&[]);
    };

    let (start, _) = shape_state(&overlay);
    let ctrl_alt = &[VK_CONTROL.0, VK_MENU.0];
    send_keydown(&overlay, ctrl_alt, VK_RIGHT.0);
    assert_eq!(shape_state(&overlay), (start, 15.0_f32.to_radians()));
    send_keydown(&overlay, ctrl_alt, VK_LEFT.0);
    assert_eq!(shape_state(&overlay), (start, 0.0));
    send_keydown(&overlay, &[VK_CONTROL.0], VK_RIGHT.0);
    let moved = (start.0 + 10.0, start.1);
    assert_eq!(shape_state(&overlay), (moved, 0.0));
    send_keydown(&overlay, ctrl_alt, VK_DOWN.0);
    assert_eq!(shape_state(&overlay), (moved, 0.0));
    settle_frames(&mut overlay);
}

/// A hidden overlay over a 1280 x 720 screen in `mode`, Quick markup on, the lens while
/// Ctrl is held, the pointer at [`POINTER`], with a selection drawn from 300,300 to
/// 700,500 (both pixels in it) and released: it stands.
fn standing_overlay(mode: Mode) -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_selection_magnifier(snip_settings::MagnifierMode::Ctrl);
    show_grey(&mut overlay, &layout, mode, true);
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().pointer_now = || POINTER.get();
    overlay.state.borrow_mut().on_down(at(300, 300));
    for p in [at(450, 400), at(600, 450), at(700, 500)] {
        overlay.state.borrow_mut().on_move(p, true);
    }
    overlay.state.borrow_mut().on_up(at(700, 500));
    settle_frames(&mut overlay);
    overlay
}

fn region(overlay: &Overlay) -> Option<Region> {
    let state = overlay.state.borrow();
    state.session.as_ref()?.selection.region().cloned()
}

#[test]
fn on_a_standing_selection_the_arrows_move_and_resize_it_not_the_pointer() {
    let mut overlay = standing_overlay(Mode::Rectangle);
    let lens_at =
        |o: &Overlay, after: Duration| o.state.borrow().lens_at_time(Instant::now() + after);
    assert_eq!(
        region(&overlay),
        Some(Region::Rect(rect(300, 300, 701, 501)))
    );
    // An arrow moves it a pixel, Ctrl ten, Shift its bottom-right corner; the pointer stays
    // where it is. The lens shows the corner they move, for a moment.
    assert!(press(&mut overlay, VK_RIGHT.0, NO_MODS));
    assert_eq!(CURSOR_MOVED.get(), None);
    assert_eq!(lens_at(&overlay, Duration::ZERO), Some(at(301, 300)));
    assert!(press(&mut overlay, VK_DOWN.0, CTRL));
    assert!(press(&mut overlay, VK_RIGHT.0, SHIFT));
    assert_eq!(CURSOR_MOVED.get(), None);
    assert_eq!(
        region(&overlay),
        Some(Region::Rect(rect(301, 310, 703, 511)))
    );
    assert_eq!(lens_at(&overlay, Duration::ZERO), Some(at(702, 510)));
    assert_eq!(lens_at(&overlay, Duration::from_millis(900)), None);
    // Still selected, not keyboard selection.
    assert!(overlay.is_open() && overlay.take_result().is_none());
    // Esc closes at once, as on any standing selection (Snipping Tool's Esc): the two-step
    // Esc is keyboard selection's alone.
    assert!(press(&mut overlay, VK_ESCAPE.0, NO_MODS));
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Cancelled, _))
    ));
    // Enter captures the moved rectangle.
    let mut overlay = standing_overlay(Mode::Rectangle);
    assert!(press(&mut overlay, VK_LEFT.0, CTRL));
    assert!(press(&mut overlay, VK_RETURN.0, NO_MODS));
    match overlay.take_result() {
        Some((OverlayResult::Copy(Region::Rect(r), _), _)) => {
            assert_eq!(r, rect(290, 300, 691, 501));
        }
        Some(_) => panic!("another result than the rectangle copied"),
        None => panic!("no result: the overlay is still open"),
    }
}
