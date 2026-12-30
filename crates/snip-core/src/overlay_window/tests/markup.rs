//! Quick markup on the overlay.

use super::*;

use crate::uia::{Act, Group, Key};
use windows::Win32::UI::Accessibility::UiaRootObjectId;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_RETURN, VK_TAB, VK_UP};

mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::WM_IME_STARTCOMPOSITION;

    #[test]
    fn ime_access_letter_reaches_the_capture_bar() {
        let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
        show_grey(&mut overlay, &layout, Mode::Rectangle, false);
        settle_frames(&mut overlay);
        alt_tap(&overlay);
        // An open IME gets the letter first and delivers VK_PROCESSKEY instead.
        let hwnd = overlay.state.borrow().windows[0].hwnd;
        let associated = crate::ime::simulate_focus(hwnd, false);
        key(
            &overlay,
            if associated { 0xe5 } else { b'A'.into() },
            NO_MODS,
        );
        assert!(
            overlay
                .state
                .borrow()
                .session
                .as_ref()
                .unwrap()
                .bar
                .menu_open()
        );
    }

    #[test]
    fn ime_start_prevents_escape_or_enter_from_finishing_a_label() {
        for vk in [VK_ESCAPE.0, VK_RETURN.0] {
            let (mut overlay, _) = overlay_with_the_pen();
            let button = toolbar_button(&overlay, ControlId::AddText);
            click_at(&mut overlay, button);
            click_at(&mut overlay, at(740, 550));
            let mut s = overlay.state.borrow_mut();
            let hwnd = s.windows[0].hwnd;
            assert!(s.session.as_ref().unwrap().markup.editing_label());
            assert!(crate::ime::simulate_focus(hwnd, true));
            s.handle_message(hwnd, WM_IME_STARTCOMPOSITION, WPARAM(0), LPARAM(0));
            crate::ime::leave(hwnd);
            s.on_key(vk, NO_MODS);
            assert!(s.session.as_ref().unwrap().markup.editing_label());
        }
    }
}

fn redact_mail(o: &mut Overlay) {
    let job = scan(o);
    answer(o, &job, mail_words());
    click_button(o, ControlId::QuickRedact);
    settle_frames(o);
    assert_eq!(redactions_of(o).len(), 1);
}

fn uia_on(o: &Overlay, act: Act, button: ControlId) -> bool {
    let mut state = o.state.borrow_mut();
    let hwnd = state.windows[0].hwnd;
    state.uia.keep(Instant::now(), true);
    assert!(state.uia.asked(hwnd, LPARAM(UiaRootObjectId as isize)));
    state.sync_uia(false);
    let uid = Key::Control(Group::Toolbar, button).uid();
    let present = state.uia.key_of(uid).is_some();
    state.uia_act(act, uid);
    present
}

#[test]
fn full_screen_records_the_monitor_at_the_menu_click() {
    let monitor = |id, bounds, scale_percent| Monitor {
        id: MonitorId(id),
        bounds,
        scale_percent,
        hdr: false,
    };
    let main = rect(0, 0, 1280, 720);
    let layout = Layout::new(vec![
        monitor(1, main, 150),
        monitor(2, rect(-1024, 0, 0, 768), 100),
    ])
    .unwrap();
    let (mut o, layout) = hidden_overlay_on(layout, false);
    o.set_unified_overlay(true);
    o.set_video(true, true);
    o.state.borrow_mut().pointer_now = || Some(at(400, 400));
    show_grey(&mut o, &layout, Mode::Rectangle, false);
    o.state.borrow_mut().pointer_now = || None;
    o.state.borrow_mut().on_move(at(-100, 400), false);
    for id in [ControlId::ModeMenu, ControlId::ModeFullScreen] {
        let p = bar_point(&o, id);
        assert!(main.contains(p));
        click_at(&mut o, p);
    }
    let Some((OverlayResult::Record(crate::record_flow::RecordSelection::Zone { zone, .. }), _)) =
        o.take_result()
    else {
        panic!("no recording request");
    };
    assert_eq!(zone, main);
}

#[test]
fn one_held_enter_only_selects_full_screen() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut o, layout) = hidden_overlay(bounds, false);
    show_grey(&mut o, &layout, Mode::Rectangle, true);
    o.state.borrow_mut().on_move(at(400, 400), false);
    for _ in 0..10 {
        if o.state.borrow().session.as_ref().unwrap().focus == Some(ControlId::ModeMenu) {
            break;
        }
        assert!(key(&o, VK_TAB.0, NO_MODS));
    }
    for k in [VK_RETURN, VK_DOWN, VK_DOWN, VK_RETURN] {
        assert!(key(&o, k.0, NO_MODS));
    }
    assert_eq!(selection_and_strip(&o).0, Some(Region::Rect(bounds)));
    let hwnd = o.state.borrow().windows[0].hwnd;
    o.state.borrow_mut().handle_message(
        hwnd,
        WM_KEYDOWN,
        WPARAM(VK_RETURN.0.into()),
        LPARAM(1 | (1 << 30)),
    );
    assert_eq!(copied(&mut o), None, "Enter has not been released");
    assert!(o.is_open());
}

#[test]
fn picker_enter_cannot_record_the_old_selection() {
    let (mut o, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    o.set_video(true, false);
    o.set_unified_overlay(true);
    show_grey(&mut o, &layout, Mode::Rectangle, false);
    settle_frames(&mut o);
    pointer_drag(&o, at(200, 200), at(800, 600));
    settle_frames(&mut o);
    for id in [ControlId::MoreTools, ControlId::ToolColorPicker] {
        let p = bar_point(&o, id);
        click_at(&mut o, p);
    }
    settle_frames(&mut o);
    assert!(o.state.borrow().session.as_ref().unwrap().is_picker());
    o.state.borrow_mut().pointer_now = || Some(at(460, 340));
    let exposed = uia_on(&o, Act::Focus, ControlId::RecordSelection);
    key(&o, VK_RETURN.0, NO_MODS);
    let result = o.take_result().map(|(r, _)| r);
    assert!(
        !matches!(result, Some(OverlayResult::Record(_))),
        "exposed={exposed}, result={result:?}"
    );
    assert!(!exposed, "invisible Record offered");
}

#[test]
fn focusing_copy_leaves_the_redaction_menu() {
    let mut o = overlay_with_a_rectangle();
    redact_mail(&mut o);
    assert!(uia_on(&o, Act::Expand, ControlId::RedactOptions));
    assert!(key(&o, VK_UP.0, NO_MODS));
    assert_eq!(
        o.state.borrow().session.as_ref().unwrap().flyout_focus,
        Some(ControlId::RemoveAllRedactions)
    );
    assert!(uia_on(&o, Act::Focus, ControlId::CopyAllText));
    assert_eq!(
        o.state.borrow().session.as_ref().unwrap().focus,
        Some(ControlId::CopyAllText)
    );
    copied_on_click();
    assert!(key(&o, VK_RETURN.0, NO_MODS));
    let first = copied_on_click();
    let remaining = redactions_of(&o);
    assert!(key(&o, VK_RETURN.0, NO_MODS));
    let second = copied_on_click();
    assert_eq!(
        second,
        ["Mail [REDACTED]"],
        "first={first:?}, masks after Enter={remaining:?}"
    );
    assert_eq!(first, ["Mail [REDACTED]"]);
}

#[test]
fn retry_keeps_the_mask_after_foreground_recheck() {
    thread_local! {
        static READS: Cell<u32> = const { Cell::new(0) };
    }
    let bounds = rect(0, 0, 1280, 720);
    let (mut o, layout) = hidden_overlay(bounds, false);
    {
        let mut state = o.state.borrow_mut();
        state.text = TextActions::with_submit(true, keep_job);
        state.text_sink = Some(TextSink::new(|_| {}));
        state.foreground = || GAME;
        state.full_screen_check = || Some(GAME);
        state.pointer_now = || Some(at(400, 400));
    }
    o.set_full_screen_open_check(Some((GAME, true)));
    o.set_full_screen_game(Some(Some(bounds)));
    o.set_full_screen_app(Some(Some(bounds)));
    show_grey_rectangle(&mut o, &layout, true, Activation::Unfocused);
    settle_frames(&mut o);
    pointer_drag(&o, at(200, 200), at(800, 600));
    settle_frames(&mut o);
    take_jobs();
    redact_mail(&mut o);
    let before = redactions_of(&o);
    READS.set(0);
    o.state.borrow_mut().foreground = || {
        if READS.replace(READS.get() + 1) == 0 {
            GAME
        } else {
            0
        }
    };
    o.on_hook_key(hooked_key(b'C'.into(), CTRL));
    assert!(o.is_open() && o.take_result().is_none());
    let remaining = redactions_of(&o);
    o.state.borrow_mut().foreground = || GAME;
    copied_on_click();
    click_button(&mut o, ControlId::CopyAllText);
    let text = copied_on_click();
    o.on_hook_key(hooked_key(b'C'.into(), CTRL));
    let result = o.take_result().map(|(r, _)| r);
    let Some(OverlayResult::Copy(_, Some(doc))) = result else {
        panic!(
            "reads={}, masks after refusal={remaining:?}, text={text:?}, retry={result:?}",
            READS.get()
        );
    };
    assert_eq!(text, ["Mail [REDACTED]"]);
    assert_eq!(redacted_rects(&doc, at(0, 0)), before);
}

#[test]
fn right_click_still_warns_with_visible_ink() {
    let mut o = overlay_with_a_rectangle();
    redact_mail(&mut o);
    assert!(key(&o, b'E'.into(), CTRL));
    settle_frames(&mut o);
    assert!(o.state.borrow().windows[0].stack.underlay_clip().is_some());
    o.state.borrow_mut().on_right_down(at(900, 500));
    assert_eq!(
        redactions_of(&o).len(),
        1,
        "first right-click dropped the mask"
    );
}

fn click_bar(o: &mut Overlay, id: ControlId) {
    let p = bar_point(o, id);
    click_at(o, p);
}

fn uia_message(o: &Overlay, act: Act, group: Group, id: ControlId) {
    let mut state = o.state.borrow_mut();
    let hwnd = state.windows[0].hwnd;
    state.uia.keep(Instant::now(), true);
    assert!(state.uia.asked(hwnd, LPARAM(UiaRootObjectId as isize)));
    state.sync_uia(false);
    let uid = Key::Control(group, id).uid();
    assert!(state.uia.key_of(uid).is_some(), "{group:?} {id:?}");
    let wp = (0..4).find(|&n| Act::of(n) == Some(act)).unwrap();
    state.handle(
        hwnd,
        crate::uia::WM_UIA_ACT,
        WPARAM(wp),
        LPARAM(uid as isize),
    );
}

#[test]
fn a_fast_drag_past_a_drawing_copies_nothing() {
    let mut o = overlay_with_a_rectangle();
    redact_mail(&mut o);
    assert!(key(&o, b'E'.into(), CTRL));
    settle_frames(&mut o);
    let old = selection_and_strip(&o).0;
    let masks = redactions_of(&o);
    o.state.borrow_mut().on_down(at(256, 180));
    still_showing_its_last_frame(&o);
    let painted = paints(&o);
    o.state.borrow_mut().on_move(at(310, 226), true);
    assert_eq!(paints(&o), painted);
    assert!(o.state.borrow().windows[0].stack.underlay_clip().is_some());
    o.state.borrow_mut().on_up(at(332, 240));
    let r = o.take_result().map(|(r, _)| r);
    assert!(
        r.is_none(),
        "last frame still had {masks:?}, received {r:?}"
    );
    assert_eq!(selection_and_strip(&o).0, old);
    assert_eq!(redactions_of(&o), masks);
}

#[test]
fn reselecting_the_same_full_screen_keeps_the_mask() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut o, layout) = hidden_overlay(bounds, false);
    {
        let mut state = o.state.borrow_mut();
        state.text = TextActions::with_submit(true, keep_job);
        state.text_sink = Some(TextSink::new(|_| {}));
    }
    show_grey(&mut o, &layout, Mode::Rectangle, true);
    settle_frames(&mut o);
    o.state.borrow_mut().on_move(at(460, 340), false);
    click_bar(&mut o, ControlId::ModeMenu);
    click_bar(&mut o, ControlId::ModeFullScreen);
    settle_frames(&mut o);
    assert_eq!(selection_and_strip(&o).0, Some(Region::Rect(bounds)));
    redact_mail(&mut o);
    assert!(key(&o, b'E'.into(), CTRL));
    settle_frames(&mut o);
    click_bar(&mut o, ControlId::ModeMenu);
    settle_frames(&mut o);
    let hidden = redactions_of(&o);
    assert_eq!(hidden.len(), 1);
    assert!(o.state.borrow().windows[0].stack.underlay_clip().is_some());
    click_bar(&mut o, ControlId::ModeFullScreen);
    let r = o.take_result().map(|(r, _)| r);
    assert!(
        !matches!(r, Some(OverlayResult::Copy(_, None))),
        "same screen, masks={hidden:?}, result={r:?}"
    );
}

#[test]
fn hidden_record_access_key_ends_when_uia_opens_picker() {
    let (mut o, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    o.set_video(true, false);
    o.set_unified_overlay(true);
    show_grey(&mut o, &layout, Mode::Rectangle, false);
    settle_frames(&mut o);
    pointer_drag(&o, at(200, 200), at(800, 600));
    settle_frames(&mut o);
    alt_tap(&o);
    assert!(tips(&o).unwrap().contains(&"V"));
    uia_message(&o, Act::Expand, Group::Bar, ControlId::MoreTools);
    uia_message(&o, Act::Press, Group::Menu, ControlId::ToolColorPicker);
    settle_frames(&mut o);
    assert!(o.state.borrow().session.as_ref().unwrap().is_picker());
    assert!(!uia_on(&o, Act::Focus, ControlId::RecordSelection));
    let lingering = tips(&o);
    key(&o, b'V'.into(), NO_MODS);
    let r = o.take_result().map(|(r, _)| r);
    assert!(
        !matches!(r, Some(OverlayResult::Record(_))),
        "picker tips={lingering:?}, result={r:?}"
    );
}

#[test]
fn record_does_not_inherit_the_capture_access_keys() {
    let (mut o, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    o.set_video(true, false);
    show_grey(&mut o, &layout, Mode::Rectangle, true);
    settle_frames(&mut o);
    pointer_drag(&o, at(200, 200), at(800, 600));
    settle_frames(&mut o);
    alt_tap(&o);
    assert!(tips(&o).unwrap().contains(&"C"));
    uia_message(&o, Act::Press, Group::Bar, ControlId::Video);
    settle_frames(&mut o);
    assert!(o.on_record_side());
    let lingering = tips(&o);
    key(&o, b'C'.into(), NO_MODS);
    let r = o.take_result().map(|(r, _)| r);
    assert!(r.is_none(), "record tips={lingering:?}, result={r:?}");
}

#[test]
fn save_pin_and_enter_keep_redactions_on_refusal_and_retry() {
    thread_local! {
        static READS: Cell<u32> = const { Cell::new(0) };
    }
    for (vk, control, via_uia) in [
        (b'S' as u16, ControlId::Save, false),
        (b'T' as u16, ControlId::Pin, false),
        (VK_RETURN.0, ControlId::Copy, false),
        (b'S' as u16, ControlId::Save, true),
        (b'T' as u16, ControlId::Pin, true),
    ] {
        let bounds = rect(0, 0, 1280, 720);
        let (mut o, layout) = hidden_overlay(bounds, false);
        {
            let mut state = o.state.borrow_mut();
            state.text = TextActions::with_submit(true, keep_job);
            state.text_sink = Some(TextSink::new(|_| {}));
            state.foreground = || GAME;
            state.full_screen_check = || Some(GAME);
            state.pointer_now = || Some(at(400, 400));
        }
        o.set_pins(true);
        o.set_full_screen_open_check(Some((GAME, true)));
        o.set_full_screen_game(Some(Some(bounds)));
        o.set_full_screen_app(Some(Some(bounds)));
        show_grey_rectangle(&mut o, &layout, true, Activation::Unfocused);
        settle_frames(&mut o);
        pointer_drag(&o, at(200, 200), at(800, 600));
        settle_frames(&mut o);
        take_jobs();
        redact_mail(&mut o);
        let masks = redactions_of(&o);
        let send = |o: &mut Overlay| {
            if via_uia {
                assert!(uia_on(o, Act::Press, control), "{control:?}");
            } else {
                let mods = if vk == VK_RETURN.0 { NO_MODS } else { CTRL };
                o.on_hook_key(hooked_key(vk, mods));
            }
        };
        READS.set(u32::from(via_uia));
        o.state.borrow_mut().foreground = || if READS.replace(1) == 0 { GAME } else { 0 };
        send(&mut o);
        assert!(o.is_open() && o.take_result().is_none());
        assert_eq!(redactions_of(&o), masks);
        o.state.borrow_mut().foreground = || GAME;
        send(&mut o);
        let doc = match (control, o.take_result().map(|(r, _)| r)) {
            (ControlId::Save, Some(OverlayResult::SaveAs(_, Some(doc))))
            | (ControlId::Pin, Some(OverlayResult::Pin(_, Some(doc))))
            | (ControlId::Copy, Some(OverlayResult::Copy(_, Some(doc)))) => doc,
            other => panic!("via_uia={via_uia}, wrong retry: {other:?}"),
        };
        assert_eq!(redacted_rects(&doc, at(0, 0)), masks);
    }
}

#[test]
fn uia_full_screen_preserves_an_active_caption() {
    let mut o = overlay_with_a_rectangle();
    assert!(key(&o, b'E'.into(), CTRL));
    click_button(&mut o, ControlId::AddText);
    click_at(&mut o, at(370, 320));
    {
        let mut st = o.state.borrow_mut();
        let hwnd = st.windows[0].hwnd;
        for c in "Caption".encode_utf16() {
            st.handle_message(hwnd, WM_CHAR, WPARAM(c as usize), LPARAM(1));
        }
    }
    settle_frames(&mut o);
    assert!(
        o.state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .markup
            .editing_label()
    );
    uia_message(&o, Act::Expand, Group::Bar, ControlId::ModeMenu);
    settle_frames(&mut o);
    assert!(o.state.borrow().windows[0].stack.underlay_clip().is_some());
    assert!(
        matches!(o.state.borrow().session.as_ref().unwrap().markup.tools.in_progress(),Some(Object::Text(t)) if t.text=="Caption")
    );
    uia_message(&o, Act::Press, Group::Menu, ControlId::ModeFullScreen);
    let r = o.take_result().map(|(r, _)| r);
    assert!(
        !matches!(r, Some(OverlayResult::Copy(_, None))),
        "visible caption omitted, got {r:?}"
    );
}

#[test]
fn game_refusal_after_a_drawing_must_not_copy_the_bare_monitor() {
    thread_local! {
        static REQUESTS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    let bounds = rect(0, 0, 1280, 720);
    let (mut o, layout) = hidden_overlay(bounds, false);
    {
        let mut state = o.state.borrow_mut();
        state.text = TextActions::with_submit(true, keep_job);
        state.text_sink = Some(TextSink::new(|_| {}));
        state.foreground = || GAME;
        state.full_screen_check = || Some(GAME);
        state.pointer_now = || Some(at(640, 360));
        state.take_foreground_on_helper = |req| {
            REQUESTS.with(|q| q.borrow_mut().push(req));
            true
        };
    }
    o.set_full_screen_open_check(Some((GAME, true)));
    o.set_full_screen_game(Some(Some(bounds)));
    o.set_full_screen_app(Some(Some(bounds)));
    show_grey_rectangle(&mut o, &layout, true, Activation::Unfocused);
    settle_frames(&mut o);
    pointer_drag(&o, at(200, 200), at(800, 600));
    settle_frames(&mut o);
    take_jobs();
    redact_mail(&mut o);
    o.on_hook_key(hooked_key(b'E'.into(), CTRL));
    settle_frames(&mut o);
    let masks = redactions_of(&o);
    assert_eq!(masks.len(), 1);
    assert!(!o.state.borrow().session.as_ref().unwrap().quick_markup());
    assert!(o.state.borrow().windows[0].stack.underlay_clip().is_some());
    assert_eq!(o.activation(), Some(Activation::Unfocused));
    assert!(REQUESTS.with(|q| q.borrow().is_empty()));
    // A game regains its mouse lock while its window still owns foreground.
    let now = Instant::now();
    for i in 0..5 {
        o.state.borrow_mut().on_cursor_trap_raw_delta(
            12,
            0,
            at(640, 360),
            now + Duration::from_millis(i * 20),
        );
    }
    let mut replies = 0;
    while let Some(req) = REQUESTS.with(|q| q.borrow_mut().pop()) {
        replies += 1;
        assert!(replies <= 20);
        let mut ops = RefusingForeground::game();
        let (set, post, _) = snip_win::run_foreground_helper_for_test(&req, &mut ops);
        assert!(!set && post);
        o.state.borrow_mut().on_foreground_done(req.wparam, set);
    }
    assert!(replies > 0);
    let r = o.take_result().map(|(r, _)| r);
    assert!(
        !matches!(r, Some(OverlayResult::Copy(_, None))),
        "old visible mask={masks:?}, refused {replies} attempts, result={r:?}"
    );
}

#[test]
fn keyboard_selection_cannot_move_a_hidden_redaction() {
    let mut o = overlay_with_text(Mode::Rectangle, &[at(100, 200), at(850, 600)]);
    redact_mail(&mut o);
    assert!(key(&o, b'E'.into(), CTRL));
    assert!(key(&o, b'W'.into(), CTRL));
    click_at(&mut o, at(190, 220));
    settle_frames(&mut o);
    let masks = redactions_of(&o);
    assert!(matches!(
        o.state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .markup
            .selected_object(),
        Some(Object::Redaction(_))
    ));
    click_bar(&mut o, ControlId::ModeMenu);
    click_bar(&mut o, ControlId::ModeRectangle);
    assert!(key(&o, VK_RETURN.0, NO_MODS));
    settle_frames(&mut o);
    let keyboard = || {
        o.state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .selection
            .keyboard_rect()
    };
    let before = keyboard().unwrap();
    assert!(masks[0].right < before.left as f32);
    assert!(key(&o, VK_DOWN.0, CTRL));
    let after = keyboard();
    let now = redactions_of(&o);
    assert!(
        after == Some(before.translate(0, 10)) && masks == now,
        "keyboard {before:?} -> {after:?}, redaction {masks:?} -> {now:?}"
    );
}

#[test]
fn keyboard_selection_after_blur_moves_the_rectangle() {
    let mut o = overlay_with_a_rectangle();
    click_button(&mut o, ControlId::Blur);
    pointer_drag(&o, at(230, 260), at(300, 300));
    settle_frames(&mut o);
    assert!(key(&o, b'E'.into(), CTRL));
    click_bar(&mut o, ControlId::ModeMenu);
    click_bar(&mut o, ControlId::ModeRectangle);
    assert!(key(&o, VK_RETURN.0, NO_MODS));
    settle_frames(&mut o);
    let view = || {
        let st = o.state.borrow();
        let s = st.session.as_ref().unwrap();
        let Some((_, Object::Blur(b))) = s.markup.doc.objects().next() else {
            panic!("blur missing")
        };
        (s.selection.keyboard_rect().unwrap(), b.rect)
    };
    let (area, blur) = view();
    assert!(blur.right < area.left as f32);
    assert!(key(&o, VK_DOWN.0, CTRL));
    assert_eq!(view(), (area.translate(0, 10), blur));
}

#[test]
fn changing_mode_while_drawing_a_first_black_box() {
    let mut o = overlay_with_a_rectangle();
    click_button(&mut o, ControlId::Blur);
    click_button(&mut o, ControlId::Blur);
    let black = {
        let state = o.state.borrow();
        let f = state
            .session
            .as_ref()
            .unwrap()
            .markup
            .flyout
            .as_ref()
            .unwrap();
        centre_of(
            f.controls
                .iter()
                .find(|c| c.id == ControlId::BlurLookBlackBox)
                .unwrap()
                .rect,
        )
    };
    click_at(&mut o, black);
    if o.state
        .borrow()
        .session
        .as_ref()
        .unwrap()
        .markup
        .flyout
        .is_some()
    {
        assert!(key(&o, VK_ESCAPE.0, NO_MODS));
    }
    assert!(key(&o, b'E'.into(), CTRL));
    o.state.borrow_mut().on_down(at(270, 250));
    o.state.borrow_mut().on_move(at(420, 300), true);
    turn(&mut o);
    assert!(matches!(
        o.state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .markup
            .tools
            .in_progress(),
        Some(Object::Redaction(_))
    ));
    for _ in 0..10 {
        if o.state.borrow().session.as_ref().unwrap().focus == Some(ControlId::ModeMenu) {
            break;
        }
        assert!(key(&o, VK_TAB.0, NO_MODS));
    }
    for k in [VK_RETURN, VK_DOWN, VK_DOWN] {
        assert!(key(&o, k.0, NO_MODS));
    }
    turn(&mut o);
    assert_eq!(
        o.state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .bar
            .menu
            .highlight,
        Some(ControlId::ModeFullScreen)
    );
    assert!(o.state.borrow().windows[0].stack.underlay_clip().is_some());
    assert!(key(&o, VK_RETURN.0, NO_MODS));
    let r = o.take_result().map(|(r, _)| r);
    assert!(
        !matches!(r, Some(OverlayResult::Copy(_, None))),
        "box still visible and held, got {r:?}"
    );
}

#[test]
fn blur_slider_uses_release_position() {
    let mut o = overlay_with_a_rectangle();
    click_button(&mut o, ControlId::Blur);
    pointer_drag(&o, at(310, 330), at(590, 480));
    click_button(&mut o, ControlId::Blur);
    let r = o
        .state
        .borrow()
        .session
        .as_ref()
        .unwrap()
        .markup
        .flyout
        .as_ref()
        .unwrap()
        .slider
        .unwrap()
        .track;
    let y = (r.top + r.bottom) / 2;
    o.state.borrow_mut().on_down(at(r.left, y));
    o.state.borrow_mut().on_up(at(r.right + 30, y));
    let state = o.state.borrow();
    let Some(Object::Blur(b)) = state.session.as_ref().unwrap().markup.selected_object() else {
        panic!("no selected blur");
    };
    assert_eq!(b.strength, 10);
}

#[test]
fn record_discarded_drag_clears_the_preview() {
    let (mut o, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    o.set_video(true, true);
    show_grey(&mut o, &layout, Mode::Rectangle, false);
    settle_frames(&mut o);
    let shown = |overlay: &Overlay| {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        (w.stack.bands(), w.marks.presented.clone())
    };
    let idle = shown(&o);
    o.state.borrow_mut().on_down(at(200, 200));
    o.state.borrow_mut().on_move(at(600, 400), true);
    turn(&mut o);
    assert!(shown(&o) != idle);
    o.state.borrow_mut().on_up(at(200, 200));
    settle_frames(&mut o);
    assert!(selection_and_strip(&o).0.is_none());
    assert!(shown(&o) == idle, "stale recording area");
}

#[test]
fn copying_a_mouse_selection_takes_visible_redactions_even_after_quick_markup_goes_off() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, mail_words());
    click_button(&mut overlay, ControlId::QuickRedact);
    let hidden = redactions_of(&overlay);
    assert_eq!(hidden.len(), 1);
    assert!(key(&overlay, u16::from(b'E'), CTRL));
    settle_frames(&mut overlay);
    assert_eq!(redactions_of(&overlay), hidden);
    assert!(
        overlay.state.borrow().windows[0]
            .stack
            .underlay_clip()
            .is_some()
    );
    assert!(key(&overlay, u16::from(b'C'), CTRL));
    let Some((OverlayResult::Copy(_, Some(doc)), _)) = overlay.take_result() else {
        panic!("the copy dropped the visible redaction");
    };
    assert_eq!(redacted_rects(&doc, at(0, 0)), hidden);
}

/// Quick markup turned off over a drawing counts once the drawing is gone: a drag past it
/// does nothing, and after starting over the next selection goes out at once, bare.
#[test]
fn quick_markup_off_counts_once_the_drawing_is_cleared() {
    let (mut overlay, _) = overlay_with_the_pen();
    draw_a_line(&mut overlay);
    assert!(key(&overlay, u16::from(b'E'), CTRL));
    settle_frames(&mut overlay);
    pointer_drag(&overlay, at(900, 100), at(1100, 300));
    assert!(overlay.take_result().is_none());
    assert_eq!(objects(&overlay), 1);
    for _ in 0..2 {
        overlay.state.borrow_mut().on_right_down(at(900, 100));
    }
    assert_eq!(objects(&overlay), 0);
    pointer_drag(&overlay, at(100, 100), at(900, 500));
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Copy(_, None), _))
    ));
    settle_frames(&mut overlay);
}

#[test]
fn the_toolbar_eases_in_and_takes_clicks_from_its_first_frame() {
    // It fades and slides in when the selection is made, and
    // a click on it works while it does.
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    settle_frames(&mut overlay);
    pointer_drag(&overlay, at(200, 200), at(800, 600));
    let entering = {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        s.motion.motion(Instant::now()).toolbar_entrance
    };
    assert!(entering.is_some(), "the toolbar is easing in");
    let pen = toolbar_button(&overlay, ControlId::Pen);
    overlay.state.borrow_mut().on_down(pen);
    overlay.state.borrow_mut().on_up(pen);
    let tool = {
        let state = overlay.state.borrow();
        state.session.as_ref().unwrap().markup.tools.tool()
    };
    assert_eq!(tool, snip_draw::Tool::Pen);
    settle_frames(&mut overlay);
}

#[test]
fn ctrl_u_blurs_and_the_blur_goes_out_with_the_capture() {
    let (mut overlay, _layout) = overlay_with_the_pen();
    pointer_drag(&overlay, at(300, 300), at(500, 300));
    settle_frames(&mut overlay);
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'U'), CTRL));
    let tool = overlay
        .state
        .borrow()
        .session
        .as_ref()
        .unwrap()
        .markup
        .tools
        .tool();
    assert_eq!(tool, snip_draw::Tool::Blur);
    overlay.state.borrow_mut().on_down(at(280, 250));
    for x in (300..=420).step_by(20) {
        overlay.state.borrow_mut().on_move(at(x, 350), true);
        turn(&mut overlay);
    }
    overlay.state.borrow_mut().on_up(at(420, 350));
    settle_frames(&mut overlay);
    assert_eq!(objects(&overlay), 2);
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'C'), CTRL));
    let (result, source) = overlay.take_delivery().unwrap();
    assert!(
        source.read.is_none(),
        "the blur must be flattened before readback"
    );
    assert!(
        matches!(
            &result,
            OverlayResult::Copy(_, Some(d))
                if matches!(d.objects().last(), Some((_, snip_draw::Object::Blur(_))))
        ),
        "{result:?}"
    );
    settle_frames(&mut overlay);
}

#[test]
fn ctrl_w_selects_and_a_turned_rectangle_goes_out_turned() {
    let (mut overlay, _layout) = overlay_with_the_pen();
    // A rectangle from 300,300 to 500,400 (centre 400,350).
    let shapes = toolbar_button(&overlay, ControlId::Shapes);
    overlay.state.borrow_mut().on_down(shapes);
    overlay.state.borrow_mut().on_up(shapes);
    pointer_drag(&overlay, at(300, 300), at(500, 400));
    settle_frames(&mut overlay);
    assert_eq!(objects(&overlay), 1);
    // Ctrl+W: the Select tool, its button checked.
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'W'), CTRL));
    assert_eq!(tool_of(&overlay), snip_draw::Tool::Select);
    // Its rotation handle, 20 DIPs above the 4-px outline at 100 %: turned 45 deg.
    overlay.state.borrow_mut().on_down(at(400, 278));
    for step in 1..=9 {
        let a = (step as f32 * 5.0).to_radians();
        let p = at(
            (400.0 + 100.0 * a.sin()).round() as i32,
            (350.0 - 100.0 * a.cos()).round() as i32,
        );
        overlay.state.borrow_mut().on_move(p, true);
        turn(&mut overlay);
    }
    overlay.state.borrow_mut().on_up(at(471, 279));
    settle_frames(&mut overlay);
    assert_eq!(objects(&overlay), 1);
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'C'), CTRL));
    let result = overlay.take_result().map(|(r, _)| r);
    let angle = match &result {
        Some(OverlayResult::Copy(_, Some(d))) => match d.objects().last() {
            Some((_, snip_draw::Object::Shape(s))) => s.angle,
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    assert!(
        (angle.to_degrees() - 45.0).abs() < 1.0,
        "{}",
        angle.to_degrees()
    );
    settle_frames(&mut overlay);
}

#[test]
fn a_pen_line_repaints_only_around_it_and_goes_out_with_the_capture() {
    let (mut overlay, _layout) = overlay_with_the_pen();
    overlay.state.borrow_mut().on_down(at(300, 300));
    turn(&mut overlay);
    let mut presented = 0;
    for x in (305..=500).step_by(5) {
        overlay.state.borrow_mut().marks_px = 0;
        overlay.state.borrow_mut().on_move(at(x, 300 + x % 7), true);
        turn(&mut overlay);
        let px = overlay.state.borrow().marks_px;
        if px > 0 {
            presented += 1;
        }
        // Each frame repaints the stroke's new end, not the selection or the screen.
        assert!(px < 40 * 40, "{px} pixels at x {x}");
    }
    assert!(presented > 0, "the stroke never presented a frame");
    overlay.state.borrow_mut().on_up(at(500, 300));
    settle_frames(&mut overlay);
    assert_eq!(objects(&overlay), 1);
    // Ctrl+Z and Ctrl+Y, as the keyboard hook forwards them too.
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'Z'), CTRL));
    assert_eq!(objects(&overlay), 0);
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'Y'), CTRL));
    assert_eq!(objects(&overlay), 1);
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'C'), CTRL));
    let result = overlay.take_result().map(|(r, _)| r);
    assert!(
        matches!(
            &result,
            Some(OverlayResult::Copy(Region::Rect(r), Some(d)))
                if *r == rect(200, 200, 801, 601) && d.objects().count() == 1
        ),
        "{result:?}"
    );
    settle_frames(&mut overlay);
}

#[test]
fn during_a_stroke_moves_never_take_the_frame_signal() {
    // A markup drag is frame driven as a selection drag is.
    let (mut overlay, _layout) = overlay_with_the_pen();
    overlay.state.borrow_mut().on_down(at(300, 300));
    settle_frames(&mut overlay);
    assert!(overlay.state.borrow().frame_driven());
    still_showing_its_last_frame(&overlay);
    let pressed = paints(&overlay);
    // The display has shown the last frame: the moves still present nothing and leave
    // the signal for the loop's wait.
    overlay.state.borrow_mut().on_move(at(340, 300), true);
    overlay.state.borrow_mut().on_move(at(380, 305), true);
    assert_eq!(paints(&overlay), pressed);
    assert!(!overlay.state.borrow().windows[0].signal_taken);
    assert_eq!(overlay.frame_waits(), Some(vec![pacer_signal(&overlay)]));
    turn(&mut overlay);
    assert_eq!(paints(&overlay), pressed + 1);
    overlay.state.borrow_mut().on_up(at(380, 305));
    settle_frames(&mut overlay);
    assert!(!overlay.state.borrow().frame_driven());
    assert_eq!(objects(&overlay), 1);
}

thread_local! {
    /// The pointer's true path for [`fake_history`], oldest first.
    static PATH: std::cell::RefCell<Vec<MovePoint>> = const { std::cell::RefCell::new(Vec::new()) };
    static NOW: std::cell::Cell<Option<Point>> = const { std::cell::Cell::new(None) };
}

/// The system's move history as `GetMouseMovePointsEx` gives it: up to 64 positions
/// ending at `m` (time 0: its latest), newest first, into `out`.
fn fake_history(m: MovePoint, out: &mut Vec<MovePoint>) {
    out.clear();
    PATH.with_borrow(|path| {
        let Some(end) = path
            .iter()
            .rposition(|q| q.at == m.at && (m.time == 0 || q.time == m.time))
        else {
            return;
        };
        let start = end.saturating_sub(snip_win::MOVE_HISTORY - 1);
        out.extend(path[start..=end].iter().rev().copied());
    });
}

fn stroke_points(overlay: &Overlay) -> Vec<snip_geometry::PointF> {
    let state = overlay.state.borrow();
    let m = &state.session.as_ref().unwrap().markup;
    let o = m
        .tools
        .in_progress()
        .or_else(|| m.doc.objects().last().map(|(_, o)| o));
    match o {
        Some(snip_draw::Object::Stroke(s)) => s.points.to_vec(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_fast_stroke_gets_every_position_the_pointer_went_through_in_order() {
    // Positions Windows folded into one move message come
    // from its history; a frame reads ahead of the queue, and the older moves still
    // queued then add nothing.
    let (mut overlay, _layout) = overlay_with_the_pen();
    let path: Vec<MovePoint> = (0..=30)
        .map(|i| MovePoint {
            at: at(300 + 6 * i, 300 + if i % 2 == 0 { 0 } else { 9 }),
            time: 1000 + i as u32,
        })
        .collect();
    PATH.with_borrow_mut(|p| *p = path.clone());
    {
        let mut state = overlay.state.borrow_mut();
        state.move_history = fake_history;
        state.pointer_now = || NOW.get();
        state.message_time = || 1000;
    }
    overlay.state.borrow_mut().on_down(path[0].at);
    settle_frames(&mut overlay);
    // One message for the first 12 positions.
    overlay.state.borrow_mut().message_time = || 1012;
    overlay.state.borrow_mut().on_move(path[12].at, true);
    // The frame reads where the pointer is now, ahead of the queue.
    NOW.set(Some(path[25].at));
    assert!(overlay.catches_up());
    turn(&mut overlay);
    assert_eq!(stroke_points(&overlay).len(), 26);
    // A move still queued from before: already in the stroke.
    overlay.state.borrow_mut().message_time = || 1018;
    overlay.state.borrow_mut().on_move(path[18].at, true);
    overlay.state.borrow_mut().message_time = || 1030;
    overlay.state.borrow_mut().on_up(path[30].at);
    settle_frames(&mut overlay);
    let centre = |p: Point| snip_geometry::PointF {
        x: p.x as f32 + 0.5,
        y: p.y as f32 + 0.5,
    };
    let want: Vec<_> = path.iter().map(|m| centre(m.at)).collect();
    assert_eq!(stroke_points(&overlay), want);
    NOW.set(None);
}

#[test]
fn without_a_drawing_the_capture_carries_none() {
    let (mut overlay, _layout) = overlay_with_the_pen();
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'C'), CTRL));
    let result = overlay.take_result().map(|(r, _)| r);
    assert!(
        matches!(&result, Some(OverlayResult::Copy(_, None))),
        "{result:?}"
    );
    settle_frames(&mut overlay);
}

#[test]
fn esc_during_a_stroke_drops_it_and_the_overlay_stays() {
    let (mut overlay, _layout) = overlay_with_the_pen();
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_move(at(350, 320), true);
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert!(overlay.is_open());
    overlay.state.borrow_mut().on_move(at(400, 340), true);
    overlay.state.borrow_mut().on_up(at(400, 340));
    assert_eq!(objects(&overlay), 0);
    // Undo during a stroke cancels it too.
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_move(at(350, 320), true);
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'Z'), CTRL));
    overlay.state.borrow_mut().on_up(at(400, 340));
    assert_eq!(objects(&overlay), 0);
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert!(!overlay.is_open());
    settle_frames(&mut overlay);
}

/// Closed by something other than the user, a capture with something drawn on it goes out as
/// Copy sends it, a caption being typed too; with nothing drawn, or when the user closed it
/// or brought another window in front, it is cancelled as before.
#[test]
fn a_drawing_is_copied_when_something_else_closes_the_overlay() {
    let copied = |overlay: &mut Overlay| {
        assert!(!overlay.is_open(), "the screen goes at once");
        let result = overlay.take_result().map(|(r, _)| r);
        let closed = overlay.take_closed_copy();
        match result {
            Some(OverlayResult::Copy(Region::Rect(r), Some(d))) => {
                assert!(closed && r == rect(200, 200, 801, 601));
                d.objects().count()
            }
            Some(OverlayResult::Cancelled) => {
                assert!(!closed);
                0
            }
            other => panic!("{other:?}"),
        }
    };
    for (reason, objects) in [
        (CloseReason::DisplayChanged, 1),
        (CloseReason::SessionLocked, 1),
        (CloseReason::SessionDisconnected, 1),
        (CloseReason::Suspending, 1),
        (CloseReason::DisplayOff, 1),
        (CloseReason::DesktopSwitched, 1),
        (CloseReason::ForegroundChanged, 0),
    ] {
        let (mut overlay, _) = overlay_with_the_pen();
        pointer_drag(&overlay, at(300, 300), at(500, 300));
        settle_frames(&mut overlay);
        overlay.cancel(reason);
        assert_eq!(copied(&mut overlay), objects, "{reason:?}");
        settle_frames(&mut overlay);
    }
    // Nothing drawn.
    let (mut overlay, layout) = overlay_with_the_pen();
    overlay.cancel(CloseReason::DisplayChanged);
    assert_eq!(copied(&mut overlay), 0);
    settle_frames(&mut overlay);
    // The user's own Close.
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    settle_frames(&mut overlay);
    pointer_drag(&overlay, at(200, 200), at(800, 600));
    settle_frames(&mut overlay);
    pointer_drag(&overlay, at(300, 300), at(500, 300));
    overlay.state.borrow_mut().cancel_by(Cancel::CloseButton);
    assert_eq!(copied(&mut overlay), 0);
    settle_frames(&mut overlay);
}

#[test]
fn the_style_last_used_is_kept_for_the_next_capture() {
    let (mut overlay, layout) = overlay_with_the_pen();
    let mut style = default_style();
    style.pen = (snip_draw::PALETTE[2].color, 9.0);
    overlay
        .state
        .borrow_mut()
        .session
        .as_mut()
        .unwrap()
        .markup
        .tools
        .set_style(style);
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    {
        let state = overlay.state.borrow();
        let markup = &state.session.as_ref().unwrap().markup;
        assert_eq!(*markup.tools.style(), style);
        // The drawing is the new capture's own (its tool, the one last chosen).
        assert_eq!(markup.doc.objects().count(), 0);
    }
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

#[test]
fn the_tool_last_chosen_starts_the_next_capture_and_the_next_editor() {
    // One memory, which Core shares with every editor.
    let (mut overlay, layout) = overlay_with_the_pen();
    let memory = overlay.state.borrow().tools.clone();
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    assert_eq!(tool_of(&overlay), snip_draw::Tool::Pen);
    // With nothing drawn yet, a press makes the selection and a drag inside it draws, as
    // after choosing the pen by hand (no selection lock, no right-click arming yet).
    pointer_drag(&overlay, at(200, 200), at(800, 600));
    settle_frames(&mut overlay);
    {
        let state = overlay.state.borrow();
        let bar = state.session.as_ref().unwrap().markup.shown_toolbar();
        let pen = bar.and_then(|b| b.controls.iter().find(|c| c.id == ControlId::Pen));
        assert_eq!(pen.map(|c| c.state), Some(ControlState::Checked));
    }
    pointer_drag(&overlay, at(300, 300), at(400, 350));
    settle_frames(&mut overlay);
    assert_eq!(objects(&overlay), 1);
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
    snip_win::set_dpi_awareness().unwrap();
    let editor = crate::Editor::open_with(
        std::sync::Arc::new(snip_geometry::Bitmap::new(Size { w: 200, h: 100 })),
        None,
        crate::EditorOptions {
            show: false,
            auto_copy: false,
            tools: Some(memory),
            ..crate::EditorOptions::default()
        },
    )
    .unwrap();
    assert_eq!(editor.tool(), snip_draw::Tool::Pen);
}

#[test]
fn unified_overlay_keeps_selection_open_even_with_quick_markup_off() {
    // Rectangle mode: releasing with Quick mark-up off stays open with handles and toolbar
    // (including Start recording), and drawing carries through when Copy is clicked.
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_video(true, false);
    overlay.set_unified_overlay(true);
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    settle_frames(&mut overlay);
    pointer_drag(&overlay, at(200, 200), at(800, 600));
    settle_frames(&mut overlay);
    assert!(overlay.is_open());
    assert!(overlay.take_result().is_none());
    let (region, strip, _) = selection_and_strip(&overlay);
    assert_eq!(region, Some(Region::Rect(rect(200, 200, 801, 601))));
    assert_eq!(strip, Some(rect(200, 200, 801, 601)));
    let _ = toolbar_button(&overlay, ControlId::RecordSelection);
    // Drawing works and goes out on Copy even though quick_markup is false.
    click_button(&mut overlay, ControlId::Pen);
    pointer_drag(&overlay, at(300, 300), at(500, 300));
    settle_frames(&mut overlay);
    click_button(&mut overlay, ControlId::Copy);
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Copy(Region::Rect(r), Some(d)), _))
            if r == rect(200, 200, 801, 601) && d.objects().count() == 1
    ));

    // Window mode: clicking a window stays open with toolbar and Start recording.
    let window = WindowInfo {
        id: 0x42,
        bounds: rect(100, 80, 700, 500),
        title: "pattern".to_owned(),
    };
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, vec![window.clone()], Mode::Window, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_move(at(300, 300), false);
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_up(at(300, 300));
    settle_frames(&mut overlay);
    assert!(overlay.is_open());
    assert!(overlay.take_result().is_none());
    let _ = toolbar_button(&overlay, ControlId::RecordSelection);
    overlay.cancel(CloseReason::DisplayChanged);
    let _ = overlay.take_result();
    settle_frames(&mut overlay);

    // Full-screen mode: clicking a monitor stays open with toolbar and Start recording.
    show_grey(&mut overlay, &layout, Mode::FullScreen, false);
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_up(at(300, 300));
    settle_frames(&mut overlay);
    assert!(overlay.is_open());
    assert!(overlay.take_result().is_none());
    let (region, strip, _) = selection_and_strip(&overlay);
    assert_eq!(region, Some(Region::Rect(rect(0, 0, 1280, 720))));
    assert_eq!(strip, Some(rect(0, 0, 1280, 720)));
    let _ = toolbar_button(&overlay, ControlId::RecordSelection);
    overlay.cancel(CloseReason::DisplayChanged);
    let _ = overlay.take_result();
    settle_frames(&mut overlay);

    // With unified_overlay off (default), Quick mark-up off still copies immediately on release.
    overlay.set_unified_overlay(false);
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    settle_frames(&mut overlay);
    pointer_drag(&overlay, at(200, 200), at(800, 600));
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Copy(Region::Rect(r), None), _)) if r == rect(200, 200, 801, 601)
    ));
}

#[test]
fn unified_overlay_allows_scan_text_then_copy_or_record_without_switching_modes() {
    let make = || {
        let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
        {
            let mut state = overlay.state.borrow_mut();
            state.text = TextActions::with_submit(true, keep_job);
            state.text_sink = Some(TextSink::new(|_| {}));
        }
        overlay.set_video(true, false);
        overlay.set_unified_overlay(true);
        show_grey(&mut overlay, &layout, Mode::Rectangle, false);
        settle_frames(&mut overlay);
        pointer_drag(&overlay, at(200, 200), at(800, 600));
        settle_frames(&mut overlay);
        take_jobs();
        let job = scan(&mut overlay);
        answer(&mut overlay, &job, hello_world());
        settle_frames(&mut overlay);
        // Select and copy "Hello" while staying on the standing selection.
        overlay.state.borrow_mut().on_down(at(215, 220));
        overlay.state.borrow_mut().on_up(at(220, 220));
        assert!(overlay.state.borrow_mut().on_key(u16::from(b'C'), CTRL));
        assert!(overlay.is_open());
        assert_eq!(copied_on_click(), vec!["Hello".to_owned()]);
        overlay
    };

    // After scanning and copying words, clicking Copy copies the screenshot directly.
    let mut for_copy = make();
    click_button(&mut for_copy, ControlId::Copy);
    assert!(matches!(
        for_copy.take_result(),
        Some((OverlayResult::Copy(Region::Rect(r), None), _)) if r == rect(200, 200, 801, 601)
    ));

    // After scanning and copying words, clicking RecordSelection records that exact zone
    // without switching to the Record side first.
    let mut for_record = make();
    assert!(!for_record.on_record_side());
    click_button(&mut for_record, ControlId::RecordSelection);
    assert!(matches!(
        for_record.take_result(),
        Some((
            OverlayResult::Record(crate::record_flow::RecordSelection::Zone { zone, .. }),
            _,
        )) if zone == rect(200, 200, 801, 601)
    ));
}

/// Pin to screen: the Pin button and Ctrl+T pin the standing selection with its drawing,
/// never as a copy.
#[test]
fn pin_button_and_ctrl_t_pin_the_selection() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_unified_overlay(true);
    for by_key in [false, true] {
        show_grey(&mut overlay, &layout, Mode::Rectangle, false);
        settle_frames(&mut overlay);
        pointer_drag(&overlay, at(200, 200), at(600, 400));
        settle_frames(&mut overlay);
        assert!(overlay.take_result().is_none());
        if by_key {
            click_button(&mut overlay, ControlId::AddText);
            let mut state = overlay.state.borrow_mut();
            let hwnd = state.windows[0].hwnd;
            state.on_down(at(350, 300));
            state.on_up(at(350, 300));
            state.handle_message(hwnd, WM_CHAR, WPARAM(65), LPARAM(1));
            assert!(state.session.as_ref().unwrap().markup.editing_label());
            assert!(state.on_key(u16::from(b'T'), CTRL));
        } else {
            click_button(&mut overlay, ControlId::Pin);
        }
        let Some((OverlayResult::Pin(Region::Rect(r), drawing), _)) = overlay.take_result() else {
            panic!("missing pin, by key: {by_key}")
        };
        assert_eq!(r, rect(200, 200, 601, 401));
        if by_key {
            let drawing = drawing.unwrap();
            assert!(
                matches!(drawing.objects().next(), Some((_, snip_draw::Object::Text(t))) if t.text == "A" && t.caret.is_none())
            );
        }
    }
}

#[test]
fn underlay_is_lazy_clips_atomically_on_shrink_and_repaints_on_grow() {
    let (mut overlay, _layout) = overlay_with_the_pen();
    // Before anything is drawn, no underlay virtual surface is allocated (zero memory cost).
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert!(
            !w.underlay.has_surface(),
            "underlay surface must stay unallocated until markup or scan text shows"
        );
        assert_eq!(w.stack.underlay_clip(), None);
        assert_eq!(w.stack.underlay_set(), snip_render::MarksSet::Held(0.0));
    }

    // Draw a horizontal stroke from x=220 to x=780 across the 200..801 selection.
    overlay.state.borrow_mut().on_down(at(220, 350));
    turn(&mut overlay);
    overlay.state.borrow_mut().on_move(at(500, 350), true);
    turn(&mut overlay);
    overlay.state.borrow_mut().on_move(at(780, 350), true);
    turn(&mut overlay);
    overlay.state.borrow_mut().on_up(at(780, 350));
    settle_frames(&mut overlay);

    let paints_after_draw = {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert!(w.underlay.has_surface());
        assert_eq!(w.stack.underlay_clip(), Some(rect(200, 200, 801, 601)));
        assert_eq!(w.stack.underlay_set(), snip_render::MarksSet::Held(1.0));
        w.underlay.paints()
    };
    assert!(paints_after_draw > 0);

    // Shrink the selection's right edge across the stroke (800 -> 500): the hardware visual
    // clip shrinks atomically with dim_bands and SelectionLine with ZERO underlay repaints.
    overlay.state.borrow_mut().on_down(at(800, 400));
    turn(&mut overlay);
    overlay.state.borrow_mut().on_move(at(500, 400), true);
    turn(&mut overlay);
    overlay.state.borrow_mut().on_up(at(500, 400));
    settle_frames(&mut overlay);
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert_eq!(w.stack.underlay_clip(), Some(rect(200, 200, 501, 601)));
        assert_eq!(w.selection_line.placed(), Some(rect(200, 200, 501, 601)));
        assert_eq!(
            w.underlay.paints(),
            paints_after_draw,
            "shrinking selection across a drawing must clip in hardware without repainting"
        );
    }

    // Grow the selection back (500 -> 760): the newly exposed strip repaints cleanly.
    overlay.state.borrow_mut().on_down(at(500, 400));
    turn(&mut overlay);
    overlay.state.borrow_mut().on_move(at(760, 400), true);
    turn(&mut overlay);
    overlay.state.borrow_mut().on_up(at(760, 400));
    settle_frames(&mut overlay);
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert_eq!(w.stack.underlay_clip(), Some(rect(200, 200, 761, 601)));
        assert_eq!(w.selection_line.placed(), Some(rect(200, 200, 761, 601)));
        assert!(
            w.underlay.paints() > paints_after_draw,
            "growing selection back must repaint newly exposed underlay pixels"
        );
    }

    // Undo the stroke: underlay hides cleanly.
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'Z'), CTRL));
    settle_frames(&mut overlay);
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert_eq!(w.stack.underlay_clip(), None);
        assert_eq!(w.stack.underlay_set(), snip_render::MarksSet::Held(0.0));
    }
}

/// Round 3 Finding 2: pen moves on an unfocused full-screen game output must count fresh
/// underlay submissions when evaluating `game_input_due` so high-rate ink coalesces until the
/// next refresh, while genuinely overdue ink still uses the game shortcut.
#[test]
fn pen_moves_coalesce_on_unfocused_game_output_and_fire_when_overdue() {
    for hz in [60.0_f64, 240.0_f64] {
        let (mut overlay, _layout) = overlay_with_the_pen();
        overlay.state.borrow_mut().on_down(at(220, 350));
        turn(&mut overlay);
        overlay.state.borrow_mut().on_move(at(250, 350), true);
        turn(&mut overlay);

        let paints_before = {
            let mut state = overlay.state.borrow_mut();
            let bounds = state.windows[0].monitor.bounds;
            if let Some(s) = state.session.as_mut() {
                s.activation = Activation::Unfocused;
                s.full_screen_game = Some(Some(bounds));
            }
            let w = &mut state.windows[0];
            w.vblank.set_rate(Some(hz), 10_000_000);
            w.signal_taken = true;
            w.presented_at = Some(Instant::now() - Duration::from_millis(30));
            w.stack.clear_commits();
            w.underlay.paints()
        };

        for x in (260..=330).step_by(10) {
            overlay.state.borrow_mut().on_move(at(x, 350), true);
        }
        {
            let state = overlay.state.borrow();
            let w = &state.windows[0];
            assert_eq!(
                w.underlay.paints() - paints_before,
                0,
                "{hz} Hz unfocused game: fresh underlay must coalesce the 8-move burst"
            );
            assert_eq!(
                w.stack.commits().len(),
                0,
                "{hz} Hz unfocused game: coalesced moves must not commit"
            );
            assert!(
                !w.drawing_dirty.is_empty(),
                "{hz} Hz unfocused game: coalesced burst must preserve dirty rects"
            );
        }

        // Genuinely overdue ink (> 1.25 * nominal_period since last underlay submit) still
        // takes the unfocused game shortcut immediately, then re-paces the next move.
        {
            let mut state = overlay.state.borrow_mut();
            let w = &mut state.windows[0];
            w.underlay_paced_at = Some(Instant::now() - Duration::from_millis(30));
            w.stack.clear_commits();
        }
        overlay.state.borrow_mut().on_move(at(340, 350), true);
        {
            let state = overlay.state.borrow();
            let w = &state.windows[0];
            assert_eq!(
                w.underlay.paints() - paints_before,
                1,
                "{hz} Hz unfocused game: genuinely overdue move must paint immediately"
            );
            assert_eq!(w.stack.commits().len(), 1);
            assert!(w.drawing_dirty.is_empty());
        }
        overlay.state.borrow_mut().on_move(at(350, 350), true);
        {
            let state = overlay.state.borrow();
            let w = &state.windows[0];
            assert_eq!(
                w.underlay.paints() - paints_before,
                1,
                "{hz} Hz unfocused game: move right after overdue paint must coalesce again"
            );
            assert_eq!(w.stack.commits().len(), 1);
        }

        overlay.state.borrow_mut().on_up(at(350, 350));
        settle_frames(&mut overlay);
        overlay.state.borrow_mut().finish_cancelled();
        end_fades(&mut overlay);
    }
}

/// Round 3 Finding 3: an idle second monitor with a taken signal and no recent ink must not
/// defeat pen coalescing on the drawing monitor; pacing applies per output and preserves dirty
/// regions until that output is due.
#[test]
fn idle_second_monitor_does_not_defeat_pen_coalescing() {
    let layout = Layout::new(vec![
        Monitor {
            id: snip_geometry::MonitorId(1),
            bounds: rect(0, 0, 1280, 720),
            scale_percent: 100,
            hdr: false,
        },
        Monitor {
            id: snip_geometry::MonitorId(2),
            bounds: rect(1280, 0, 2560, 720),
            scale_percent: 100,
            hdr: false,
        },
    ])
    .unwrap();
    let (mut overlay, layout) = hidden_overlay_on(layout, false);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    settle_frames(&mut overlay);
    for w in &mut overlay.state.borrow_mut().windows {
        w.vblank.set_rate(Some(60.0), 10_000_000);
    }

    // Select on monitor 0 and choose Pen.
    pointer_drag(&overlay, at(200, 200), at(800, 600));
    settle_frames(&mut overlay);
    let pen = toolbar_button(&overlay, ControlId::Pen);
    overlay.state.borrow_mut().on_down(pen);
    overlay.state.borrow_mut().on_up(pen);
    settle_frames(&mut overlay);

    overlay.state.borrow_mut().on_down(at(220, 350));
    turn(&mut overlay);
    overlay.state.borrow_mut().on_move(at(250, 350), true);
    turn(&mut overlay);

    let paints_before = {
        let mut state = overlay.state.borrow_mut();
        // Ensure monitor 1 is the idle output (taken signal, no ink timestamp).
        state.windows[1].signal_taken = true;
        state.windows[1].underlay_paced_at = None;
        state.windows[0].stack.clear_commits();
        state.windows[1].stack.clear_commits();
        state.windows[0].underlay.paints()
    };

    for x in (260..=330).step_by(10) {
        overlay.state.borrow_mut().on_move(at(x, 350), true);
    }
    {
        let state = overlay.state.borrow();
        let w0 = &state.windows[0];
        assert_eq!(
            w0.underlay.paints() - paints_before,
            0,
            "idle second monitor must not defeat pen coalescing on monitor 0"
        );
        assert_eq!(
            w0.stack.commits().len(),
            0,
            "coalesced moves on monitor 0 must not commit before the next frame turn"
        );
        assert!(
            !w0.drawing_dirty.is_empty(),
            "dirty regions on monitor 0 must be preserved until monitor 0 is due"
        );
    }

    // Next frame turn flushes all 8 coalesced moves in one underlay paint and one commit.
    turn(&mut overlay);
    {
        let state = overlay.state.borrow();
        let w0 = &state.windows[0];
        assert_eq!(
            w0.underlay.paints() - paints_before,
            1,
            "frame turn must flush all 8 coalesced moves in one underlay paint"
        );
        assert_eq!(w0.stack.commits().len(), 1);
        assert!(w0.drawing_dirty.is_empty());
    }

    overlay.state.borrow_mut().on_up(at(330, 350));
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().finish_cancelled();
    end_fades(&mut overlay);
}

/// Round 4 Finding 1: once a window is in `SelectionLine` fallback during a pen stroke, polling
/// `on_frame(None)` must never lose the swap chain's frame signal without presenting; the next
/// pen move must still wake and paint on the real frame handle (or compositor clock).
#[test]
fn pen_move_after_fallback_on_frame_poll_still_paints() {
    let (mut overlay, _layout) = overlay_with_the_pen();
    overlay.state.borrow_mut().on_down(at(220, 350));
    turn(&mut overlay);
    overlay.state.borrow_mut().on_move(at(250, 350), true);
    turn(&mut overlay);

    // Establish fallback on marks via a SelectionLine failure on a Go::Always paint.
    {
        let mut state = overlay.state.borrow_mut();
        state.windows[0].forget_marks();
        state.windows[0].selection_line.fail_next_show = true;
        state.paint().unwrap();
        let w = &state.windows[0];
        assert!(w.selection_line.fallback_marks);
        assert!(
            w.marks
                .presented
                .as_ref()
                .is_some_and(|f| f.painted_dim() && f.selection_on_marks())
        );
    }

    // Let the hidden swap chain retire its frame without taking its handle.
    std::thread::sleep(Duration::from_millis(30));

    let paints_before_280 = {
        let mut state = overlay.state.borrow_mut();
        let w = &mut state.windows[0];
        w.vblank.set_rate(Some(60.0), 10_000_000);
        w.selection_line.fail_next_show = true;
        w.underlay.paints()
    };
    overlay.state.borrow_mut().on_move(at(280, 350), true);
    overlay.on_frame(None);

    let paints_after_280 = {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert!(
            w.underlay.paints() > paints_before_280,
            "first move (280, 350) should paint onto underlay"
        );
        assert!(w.drawing_dirty.is_empty());
        w.underlay.paints()
    };

    // Next pen move at (340, 350): waiting on the overlay's real frame handle (up to 3x 17 ms)
    // must wake and paint the move rather than stalling on a consumed signal.
    overlay.state.borrow_mut().on_move(at(340, 350), true);
    let h = pacer_signal(&overlay);
    for _ in 0..3 {
        let wait_h = overlay
            .frame_waits()
            .and_then(|waits| waits.first().copied())
            .unwrap_or(h);
        // SAFETY: live waitable handle returned by `frame_waits()` or the window's pacer.
        let signalled =
            (unsafe { WaitForSingleObject(wait_h, 17) } == WAIT_OBJECT_0).then_some(wait_h);
        overlay.on_frame(signalled);
        if overlay.state.borrow().windows[0].underlay.paints() > paints_after_280 {
            break;
        }
    }
    {
        let state = overlay.state.borrow();
        let w = &state.windows[0];
        assert!(
            w.underlay.paints() > paints_after_280,
            "move to (340, 350) must paint instead of stalling on a lost frame signal (signal_taken={}, dirty={}, stale={})",
            w.signal_taken,
            w.drawing_dirty.len(),
            w.stale
        );
        assert!(
            w.drawing_dirty.is_empty(),
            "dirty ink regions must flush on the frame turn"
        );
        assert!(!w.stale, "window must not remain stuck stale");
        assert!(
            w.selection_line.fallback_marks,
            "window must stay in fallback until the overlay closes"
        );
    }

    overlay.state.borrow_mut().on_up(at(340, 350));
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().finish_cancelled();
    end_fades(&mut overlay);
}
