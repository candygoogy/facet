//! The Quick markup toolbar by keyboard and its access keys.

use snip_draw::{ShapeKind, Tool};
use snip_render::FlyoutKind;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_END, VK_ESCAPE, VK_RETURN, VK_RIGHT, VK_TAB, VK_UP,
};

use super::*;

/// A hidden overlay over a 1280 x 720 screen, Rectangle mode, Quick markup on, a selection
/// from 200,200 to 800,600 with its toolbar; no tool chosen.
fn toolbar_overlay() -> Overlay {
    toolbar_overlay_pins(true)
}

/// [`toolbar_overlay`] with Pin to screen on or off (`[screenshots] pins`).
fn toolbar_overlay_pins(pins: bool) -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_pins(pins);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    settle_frames(&mut overlay);
    pointer_drag(&overlay, at(200, 200), at(800, 600));
    settle_frames(&mut overlay);
    overlay
}

fn focus(overlay: &Overlay) -> Option<ControlId> {
    overlay.state.borrow().session.as_ref().unwrap().focus
}

fn flyout_focus(overlay: &Overlay) -> Option<ControlId> {
    overlay
        .state
        .borrow()
        .session
        .as_ref()
        .unwrap()
        .flyout_focus
}

fn flyout_kind(overlay: &Overlay) -> Option<FlyoutKind> {
    let state = overlay.state.borrow();
    state
        .session
        .as_ref()
        .unwrap()
        .markup
        .flyout
        .as_ref()
        .map(|f| f.kind)
}

/// Tab until `id` has the focus (at most 30 presses).
fn tab_to(overlay: &Overlay, id: ControlId) {
    for _ in 0..30 {
        if focus(overlay) == Some(id) {
            return;
        }
        assert!(key(overlay, VK_TAB.0, NO_MODS));
    }
    panic!("Tab never reached {id:?}");
}

#[test]
fn a_mouse_selection_takes_the_keys_back_from_the_capture_bar() {
    let mut overlay = toolbar_overlay();
    tab_to(&overlay, ControlId::Close);
    pointer_drag(&overlay, at(900, 200), at(1100, 400));
    assert!(key(&overlay, VK_RETURN.0, NO_MODS));
    assert_eq!(
        copied(&mut overlay),
        Some(Region::Rect(rect(900, 200, 1101, 401)))
    );
}

#[test]
fn choosing_rectangle_by_tab_and_enter_returns_the_keys_to_selection() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    show_grey(&mut overlay, &layout, Mode::Window, false);
    tab_to(&overlay, ControlId::ModeMenu);
    assert!(key(&overlay, VK_RETURN.0, NO_MODS));
    assert!(key(&overlay, VK_UP.0, NO_MODS));
    assert!(key(&overlay, VK_RETURN.0, NO_MODS));
    assert!(key(&overlay, VK_RETURN.0, NO_MODS));
    assert!(overlay.keyboard_selecting());
    assert!(key(&overlay, VK_RIGHT.0, CTRL));
    assert!(key(&overlay, VK_RETURN.0, NO_MODS));
    assert_eq!(
        copied(&mut overlay),
        Some(Region::Rect(rect(330, 180, 970, 540)))
    );
}

/// From the capture bar's last control Tab goes on to the toolbar's first, in its order,
/// and Shift+Tab back; Right and Left move along the toolbar.
#[test]
fn tab_reaches_the_toolbar_and_shift_tab_goes_back() {
    let overlay = toolbar_overlay();
    let (last, first) = {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        let last = s.bar.next_focus(None, true);
        (last, s.markup.shown_toolbar().unwrap().controls[0].id)
    };
    assert_eq!((last, first), (ControlId::Close, ControlId::Select));
    tab_to(&overlay, last);
    assert!(key(&overlay, VK_TAB.0, NO_MODS));
    assert_eq!(focus(&overlay), Some(ControlId::Select));
    assert!(key(&overlay, VK_RIGHT.0, NO_MODS));
    assert_eq!(focus(&overlay), Some(ControlId::Pen));
    assert!(key(&overlay, VK_TAB.0, SHIFT));
    assert_eq!(focus(&overlay), Some(ControlId::Select));
    assert!(key(&overlay, VK_TAB.0, SHIFT));
    assert_eq!(focus(&overlay), Some(ControlId::Close));
}

/// Enter on a focused tool chooses it, as a click does.
#[test]
fn enter_presses_a_tool() {
    let overlay = toolbar_overlay();
    tab_to(&overlay, ControlId::Highlighter);
    assert!(key(&overlay, VK_RETURN.0, NO_MODS));
    assert_eq!(tool_of(&overlay), Tool::Highlighter);
    assert!(overlay.is_open());
}

/// Alt+Down on Shapes chooses it and opens its flyout, its first item focused; Down moves
/// to the oval, Enter picks it; Esc closes the flyout with the focus back on Shapes.
#[test]
fn alt_down_opens_a_flyout_and_an_arrow_plus_enter_picks_in_it() {
    let overlay = toolbar_overlay();
    tab_to(&overlay, ControlId::Shapes);
    assert!(key(&overlay, VK_DOWN.0, ALT));
    assert!(matches!(flyout_kind(&overlay), Some(FlyoutKind::Shapes(_))));
    assert_eq!(tool_of(&overlay), Tool::Shape(ShapeKind::Rectangle));
    assert_eq!(flyout_focus(&overlay), Some(ControlId::ShapeRectangle));
    assert!(key(&overlay, VK_DOWN.0, NO_MODS));
    assert_eq!(flyout_focus(&overlay), Some(ControlId::ShapeOval));
    assert!(key(&overlay, VK_RETURN.0, NO_MODS));
    assert_eq!(tool_of(&overlay), Tool::Shape(ShapeKind::Oval));
    assert!(key(&overlay, VK_ESCAPE.0, NO_MODS));
    assert_eq!(flyout_kind(&overlay), None);
    assert_eq!(focus(&overlay), Some(ControlId::Shapes));
    assert!(overlay.is_open());
}

/// The pen flyout's thickness slider is one of its focus stops (the last:
/// Up from the first swatch wraps to it); Right steps the pen's width live, End sends it
/// to the end.
#[test]
fn the_pen_flyout_s_thickness_slider_takes_the_keys() {
    let overlay = toolbar_overlay();
    let width = |overlay: &Overlay| {
        let state = overlay.state.borrow();
        state.session.as_ref().unwrap().markup.tools.style().pen.1
    };
    tab_to(&overlay, ControlId::Pen);
    assert!(key(&overlay, VK_DOWN.0, ALT));
    assert_eq!(flyout_kind(&overlay), Some(FlyoutKind::Pen));
    assert!(key(&overlay, VK_UP.0, NO_MODS));
    assert_eq!(flyout_focus(&overlay), Some(ControlId::Thickness));
    let w = width(&overlay);
    assert!(key(&overlay, VK_RIGHT.0, NO_MODS));
    assert_eq!(width(&overlay), w + 1.0);
    assert_eq!(flyout_focus(&overlay), Some(ControlId::Thickness));
    assert!(key(&overlay, VK_END.0, NO_MODS));
    assert_eq!(width(&overlay), 12.0);
    assert_eq!(flyout_kind(&overlay), Some(FlyoutKind::Pen));
}

/// Enter on the focused Undo that empties the history moves the focus to
/// Redo, which the undo enabled, not left on the disabled Undo.
#[test]
fn undo_disabled_by_its_own_press_hands_the_focus_to_redo() {
    let mut overlay = toolbar_overlay();
    tab_to(&overlay, ControlId::Pen);
    assert!(key(&overlay, VK_RETURN.0, NO_MODS));
    draw_a_line(&mut overlay);
    tab_to(&overlay, ControlId::Undo);
    assert!(key(&overlay, VK_RETURN.0, NO_MODS));
    assert_eq!(objects(&overlay), 0);
    assert_eq!(focus(&overlay), Some(ControlId::Redo));
}

/// Esc on a focused toolbar button gives the focus back to the selection, the overlay
/// open; the next Esc closes it, as before.
#[test]
fn esc_returns_the_focus_to_the_selection() {
    let mut overlay = toolbar_overlay();
    tab_to(&overlay, ControlId::Pen);
    assert!(key(&overlay, VK_ESCAPE.0, NO_MODS));
    assert_eq!(focus(&overlay), None);
    assert!(overlay.is_open() && overlay.take_result().is_none());
    key(&overlay, VK_ESCAPE.0, NO_MODS);
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Cancelled, _))
    ));
}

/// An Alt tap shows the toolbar's key tips after the capture bar's (no video here, so no
/// S; Undo and Redo, disabled, have none; I is Pin); H chooses the highlighter; E leaves only ER's
/// tip, and R then chooses the eraser.
#[test]
fn an_alt_tap_shows_the_toolbar_s_key_tips_and_a_letter_picks_its_tool() {
    let overlay = toolbar_overlay();
    alt_tap(&overlay);
    assert_eq!(
        tips(&overlay),
        Some(vec![
            "A", "Q", "M", "X", "B", "H", "ER", "P", "TA", "I", "C"
        ])
    );
    assert!(key(&overlay, u16::from(b'H'), NO_MODS));
    assert_eq!(tool_of(&overlay), Tool::Highlighter);
    assert_eq!(tips(&overlay), None);
    alt_tap(&overlay);
    assert!(key(&overlay, u16::from(b'E'), NO_MODS));
    assert_eq!(tips(&overlay), Some(vec!["ER"]));
    assert!(key(&overlay, u16::from(b'R'), NO_MODS));
    assert_eq!(tool_of(&overlay), Tool::Eraser);
    assert_eq!(tips(&overlay), None);
    alt_tap(&overlay);
    assert!(key(&overlay, u16::from(b'T'), NO_MODS));
    assert!(key(&overlay, u16::from(b'A'), NO_MODS));
    assert_eq!(tool_of(&overlay), Tool::Text);
    assert_eq!(tips(&overlay), None);
}

/// With Pin to screen off the toolbar has no Pin button, so no I among its key tips, and
/// Ctrl+T does nothing; Copy and the rest keep their keys.
#[test]
fn with_pins_off_there_is_no_pin_button_nor_ctrl_t() {
    let mut overlay = toolbar_overlay_pins(false);
    {
        let state = overlay.state.borrow();
        let bar = &state
            .session
            .as_ref()
            .unwrap()
            .markup
            .toolbar
            .as_ref()
            .unwrap()
            .bar;
        assert!(bar.controls.iter().all(|c| c.id != ControlId::Pin));
        assert!(bar.controls.iter().any(|c| c.id == ControlId::Copy));
    }
    alt_tap(&overlay);
    assert_eq!(
        tips(&overlay),
        Some(vec!["A", "Q", "M", "X", "B", "H", "ER", "P", "TA", "C"])
    );
    key(&overlay, VK_ESCAPE.0, NO_MODS);
    key(&overlay, u16::from(b'T'), CTRL);
    assert!(overlay.is_open() && overlay.take_result().is_none());
    let button = toolbar_button(&overlay, ControlId::AddText);
    let mut state = overlay.state.borrow_mut();
    for p in [button, at(500, 400)] {
        state.on_down(p);
        state.on_up(p);
    }
    let hwnd = state.windows[0].hwnd;
    state.handle_message(hwnd, WM_CHAR, WPARAM(65), LPARAM(1));
    state.on_key(u16::from(b'T'), CTRL);
    assert!(state.session.as_ref().unwrap().markup.editing_label());
    state.handle_message(hwnd, WM_CHAR, WPARAM(66), LPARAM(1));
    assert!(state.on_key(VK_ESCAPE.0, NO_MODS));
    let markup = &state.session.as_ref().unwrap().markup;
    assert!(!markup.editing_label() && !markup.doc.can_undo());
}
