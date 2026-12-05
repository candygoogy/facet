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
        state.full_screen_check = || false;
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

/// Opened under Start with Win still held: the foreground is tried a few times, an Esc
/// waits until Win, Ctrl and Alt are up and goes only to the surface in front, once per
/// gap; once Start has gone the overlay takes the foreground, and it gives up in time.
#[test]
fn an_overlay_opened_under_start_dismisses_it_then_takes_the_foreground() {
    use super::shell::{DismissMethod, DismissStep, DismissView, dismiss_step};
    let ms = Duration::from_millis;
    let under_start = DismissView {
        method: DismissMethod::parse(None),
        elapsed: ms(15),
        since_escape: None,
        escapes: 0,
        focus_tries: 0,
        ours: false,
        shell: true,
        none: false,
        modifiers: true,
    };
    assert_eq!(under_start.method, DismissMethod::Esc);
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
        ..sent
    };
    assert_eq!(dismiss_step(switching), DismissStep::Wait);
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
    // The other methods: only the foreground, or nothing.
    let focus = DismissView {
        method: DismissMethod::parse(Some("Focus")),
        ..released
    };
    assert_eq!(dismiss_step(focus), DismissStep::TakeForeground);
    let off = DismissView {
        method: DismissMethod::parse(Some("off")),
        ..released
    };
    assert_eq!(dismiss_step(off), DismissStep::GiveUp);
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
