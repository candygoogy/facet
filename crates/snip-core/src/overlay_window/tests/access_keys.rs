//! Access keys on the capture bar: Alt shows the key tips, a letter
//! acts.

use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE};

use super::*;

/// An overlay over a 1280 x 720 screen in Rectangle mode, Quick markup off, on the Record
/// side with `video`; its entrance over.
fn bar_overlay(video: bool) -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay.set_video(true, video);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    end_fades(&mut overlay);
    settle_frames(&mut overlay);
    overlay
}

fn menu_open(overlay: &Overlay) -> bool {
    overlay
        .state
        .borrow()
        .session
        .as_ref()
        .unwrap()
        .bar
        .menu_open()
}

fn quick_markup(overlay: &Overlay) -> bool {
    overlay
        .state
        .borrow()
        .session
        .as_ref()
        .unwrap()
        .quick_markup()
}

/// An Alt tap shows the bar's key tips; A then opens the mode drop-down and the tips go.
/// Esc hides them and leaves the overlay open; so does a second Alt or a click. Alt held
/// with Q turns Quick markup on, with no tips left after.
#[test]
fn an_alt_tap_shows_the_key_tips_and_a_letter_acts() {
    let mut overlay = bar_overlay(false);
    assert_eq!(tips(&overlay), None);
    alt_tap(&overlay);
    assert_eq!(tips(&overlay), Some(vec!["A", "S", "Q", "M", "X"]));
    // The frame paints them (they fade in as a tooltip).
    settle_frames(&mut overlay);
    assert!(key(&overlay, u16::from(b'A'), NO_MODS));
    assert!(menu_open(&overlay));
    assert_eq!(tips(&overlay), None);
    assert!(key(&overlay, VK_ESCAPE.0, NO_MODS));
    assert!(!menu_open(&overlay));
    // Esc hides the tips; the overlay stays.
    alt_tap(&overlay);
    assert!(tips(&overlay).is_some());
    assert!(key(&overlay, VK_ESCAPE.0, NO_MODS));
    assert_eq!(tips(&overlay), None);
    assert!(overlay.is_open() && overlay.take_result().is_none());
    // A second Alt hides them, and so does a click.
    alt_tap(&overlay);
    alt_tap(&overlay);
    assert_eq!(tips(&overlay), None);
    alt_tap(&overlay);
    overlay.state.borrow_mut().on_down(at(600, 600));
    assert_eq!(tips(&overlay), None);
    overlay.state.borrow_mut().on_up(at(600, 600));
    // Alt held with Q: Quick markup turns on; Alt's release shows no tips.
    assert!(!quick_markup(&overlay));
    assert!(key(&overlay, u16::from(b'Q'), ALT));
    assert!(quick_markup(&overlay));
    assert_eq!(tips(&overlay), None);
    // X closes.
    alt_tap(&overlay);
    assert!(key(&overlay, u16::from(b'X'), NO_MODS));
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Cancelled, _))
    ));
}

/// The Record side has no Quick markup and no More tools: no tips for them, and their
/// letters do nothing, with the tips shown or Alt held. S switches back to Snip.
#[test]
fn quick_markup_and_more_tools_keys_do_nothing_on_the_record_side() {
    let overlay = bar_overlay(true);
    alt_tap(&overlay);
    assert_eq!(tips(&overlay), Some(vec!["A", "S", "X"]));
    key(&overlay, u16::from(b'Q'), NO_MODS);
    key(&overlay, u16::from(b'M'), ALT);
    assert!(!quick_markup(&overlay) && !menu_open(&overlay));
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .is_recording()
    );
    assert!(key(&overlay, u16::from(b'S'), ALT));
    assert!(
        !overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .is_recording()
    );
}

/// Alt+Down on the focused mode button still opens the drop-down, with the tips shown too;
/// they go.
#[test]
fn alt_down_still_opens_the_mode_drop_down() {
    let overlay = bar_overlay(false);
    // Press Alt again while Space is still repeating.
    for repeat in [0, 1 << 30] {
        let mut state = overlay.state.borrow_mut();
        let hwnd = state.windows[0].hwnd;
        state.session.as_mut().unwrap().focus = Some(ControlId::Close);
        for (vk, flags) in [(VK_MENU, 0), (VK_SPACE, (1 << 29) | repeat)] {
            state.handle_message(hwnd, WM_SYSKEYDOWN, WPARAM(vk.0.into()), LPARAM(flags));
        }
        state.handle_message(hwnd, WM_SYSKEYUP, WPARAM(VK_MENU.0.into()), LPARAM(0));
        drop(state);
        assert!(overlay.is_open() && tips(&overlay).is_none());
    }
    overlay.state.borrow_mut().session.as_mut().unwrap().focus = Some(ControlId::ModeMenu);
    alt_tap(&overlay);
    assert!(key(&overlay, VK_SPACE.0, ALT));
    assert!(!menu_open(&overlay) && tips(&overlay).is_none());
    alt_tap(&overlay);
    assert!(tips(&overlay).is_some());
    key(&overlay, VK_DOWN.0, ALT);
    assert!(menu_open(&overlay));
    assert_eq!(tips(&overlay), None);
}

/// With text recognition enabled, Alt shows TE for Text extractor (prefix-free with Scan
/// text's TC/TQ/TY) and Alt, T, E opens sub-mode Text extractor (with Back) from the capture
/// bar; TC remains reachable when Scan text is on.
#[test]
fn alt_te_access_key_opens_text_extractor_without_shadowing_scan_text_keys() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
    overlay.set_text(true, TextSink::new(|_| {}));
    overlay.set_video(true, false);
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    end_fades(&mut overlay);
    settle_frames(&mut overlay);

    alt_tap(&overlay);
    assert_eq!(tips(&overlay), Some(vec!["A", "S", "Q", "TE", "M", "X"]));
    assert!(key(&overlay, u16::from(b'T'), NO_MODS));
    assert_eq!(tips(&overlay), Some(vec!["TE"]));
    assert!(key(&overlay, u16::from(b'E'), NO_MODS));
    assert_eq!(tips(&overlay), None);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(s.is_extractor());
        assert!(s.can_return_to_snip());
        assert!(s.bar.controls.iter().any(|c| c.id == ControlId::Back));
    }
    // Esc returns to Snip mode; Alt+T then E directly also opens Text extractor.
    assert!(key(&overlay, VK_ESCAPE.0, NO_MODS));
    assert!(
        !overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .is_extractor()
    );
    assert!(key(&overlay, u16::from(b'T'), ALT));
    assert_eq!(tips(&overlay), Some(vec!["TE"]));
    assert!(key(&overlay, u16::from(b'E'), NO_MODS));
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .is_extractor()
    );
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}
