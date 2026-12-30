use super::*;

#[test]
fn a_rebound_primary_shortcut_stays_ahead_of_the_same_extra_hotkey() {
    let key = "Ctrl+Alt+V".parse().unwrap();
    let mut s = snip_settings::Shortcuts {
        color_picker: key,
        extra_screenshot: Some(key),
        ..snip_settings::Shortcuts::default()
    };
    let (hooked, registered) = key_bindings(&s, true, true, true);
    assert!(hooked.contains(&(key, Trigger::ColorPicker)));
    assert!(registered.is_empty());
    s.take_picker_key = false;
    assert_eq!(
        key_bindings(&s, true, true, true).1,
        [(key, Trigger::Screenshot)]
    );
}

#[test]
fn a_windows_key_link_uses_the_winning_rebound_action_and_other_links_keep_their_kind() {
    let dir = scratch_dir("link-rebound");
    let mut app = headless_app(&dir);
    app.settings.text.enabled = false;
    app.settings.shortcuts.screenshot = "Win+Shift+T".parse().unwrap();
    app.keys.hooked = key_bindings(&app.settings.shortcuts, false, true, true).0;
    let link =
        |query| screenclip::parse_screenclip_uri(&format!("ms-screenclip:///?{query}")).unwrap();
    app.on_link(link("type=textExtractor"), Instant::now());
    assert_eq!(app.captures_started(), 0);
    app.on_link(link("source=TextExtractorHotKey"), Instant::now());
    assert_eq!(app.captures_started(), 1);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn another_shortcut_is_not_the_echo_of_an_instant_capture() {
    let dir = scratch_dir("link-after-instant");
    let mut app = headless_app(&dir);
    let pressed = Instant::now();
    app.on_instant_capture(InstantRequest::new(None, 42), pressed);
    assert_eq!(app.captures_started(), 1);
    for (i, source) in ["ScreenRecorderHotKey", "TextExtractorHotKey", "HotKey"]
        .into_iter()
        .enumerate()
    {
        let link = screenclip::parse_screenclip_uri(&format!("ms-screenclip:///?source={source}"))
            .unwrap();
        app.on_link(link, pressed + Duration::from_millis(150));
        assert_eq!(app.captures_started(), i as u64 + 2, "{source}");
    }
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn windows_shortcuts_can_receive_their_echoes_out_of_order() {
    let dir = scratch_dir("link-order");
    let mut app = headless_app(&dir);
    let pressed = Instant::now();
    let links = [
        ("HotKey", Trigger::Screenshot),
        ("ScreenRecorderHotKey", Trigger::Record),
        ("TextExtractorHotKey", Trigger::TextExtractor),
    ]
    .map(|(source, trigger)| {
        let link = screenclip::parse_screenclip_uri(&format!("ms-screenclip:///?source={source}"))
            .unwrap();
        app.handle_event(hook_event(
            HookEvent::ScreenClip(link.shortcut.unwrap(), trigger, pressed),
            || panic!(),
        ));
        link
    });
    assert_eq!(app.captures_started(), 3);
    for link in links.into_iter().rev() {
        app.on_link(link, pressed + Duration::from_millis(150));
        assert_eq!(app.captures_started(), 3, "{:?}", link.kind);
    }
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn quit_releases_the_keys_before_any_finish_wait_and_cancel_keeps_them() {
    let dir = scratch_dir("quit-keys");
    let mut app = headless_app(&dir);
    // Stand in for a live hook, without registering anything on the desktop.
    let hooked = key_bindings(&app.settings.shortcuts, true, true, true).0;
    assert!(!hooked.is_empty());
    app.keys.hooked = hooked.clone();
    app.unsaved_round = Some(UnsavedRound {
        quit: true,
        asked: Vec::new(),
        save_deadline: None,
    });
    crate::editor_window::KEPT.set(crate::editor_window::Kept {
        cancelled: true,
        save_failed: false,
    });
    app.advance_unsaved();
    assert!(!app.quit_requested());
    assert_eq!(app.keys.hooked, hooked);
    app.on_command(Command::Quit);
    assert!(app.quit_requested());
    assert!(app.keys.hooked.is_empty(), "still held until shutdown");
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
