use super::*;

#[test]
fn alt_prtscn_over_a_window_hiding_itself_warns_instead_of_copied() {
    assert_eq!(window_copy_says(None), ToastSays::WindowCopied);
    let game = snip_win::HiddenWindow {
        name: "Battlefield\u{2122} 6".to_owned(),
        titled: true,
        pid: 7,
        hides: snip_win::Hides::Excluded,
    };
    let says = window_copy_says(Some(&game));
    assert_eq!(says.kind(), snip_render::ToastKind::Problem);
    assert!(says.text().contains(&game.name));
}

fn two_monitors() -> Layout {
    Layout::new(vec![
        monitor(1, 0, 2560, 1440),
        monitor(2, 2560, 4480, 1080),
    ])
    .unwrap()
}

#[test]
fn print_screen_takes_all_monitors_or_only_the_visible_window_frame() {
    let layout = two_monitors();
    let frame = Rect {
        left: 1600,
        top: -40,
        right: 2400,
        bottom: 900,
    };
    let off = Rect {
        left: 5000,
        top: 0,
        right: 5400,
        bottom: 300,
    };
    let all = Rect {
        left: 0,
        top: 0,
        right: 4480,
        bottom: 1440,
    };
    for (window, bounds, want) in [
        (None, None, Some(all)),
        (Some(1), Some(frame), Some(Rect { top: 0, ..frame })),
        (Some(1), Some(off), None),
        (Some(1), None, None),
    ] {
        let start = Start::Instant(InstantRequest::new(window, 1));
        assert_eq!(
            instant_region(start, &layout, bounds),
            want,
            "window={window:?} frame={bounds:?}"
        );
    }
}

#[test]
fn a_prefix_check_has_to_be_fresh_and_about_the_same_window() {
    let start = Instant::now();
    let checked = |foreground| PrefixCheck {
        started: start,
        foreground: 31,
        screen: FullScreenCheck {
            foreground,
            ..no_full_screen()
        },
    };
    let latest = start + Duration::from_millis(100);
    assert_eq!(
        checked(Some(31)).reuse(latest, || 31),
        Some(checked(Some(31)).screen)
    );
    assert!(checked(Some(31)).reuse(latest, || 32).is_none());
    for other in [None, Some(0), Some(32)] {
        assert!(checked(other).reuse(start, || 31).is_none());
    }
    let warmed = start + Duration::from_millis(125);
    assert!(checked(Some(31)).reuse(warmed, || 31).is_none());
}

#[test]
fn zones_stay_off_only_the_game_window_an_unfocused_overlay_opens_over() {
    use snip_win::NotificationState::{AcceptsNotifications, Busy};
    let game = check(Busy, true, false, false);
    assert_eq!(
        zone_game_window(Some(&game), overlay_activation(&game)),
        Some(0x1234)
    );
    // Focused (a locked pointer), a browser in F11, the desktop: no window kept off.
    assert_eq!(zone_game_window(Some(&game), Activation::Focused), None);
    let f11 = FullScreenCheck {
        non_game_app: true,
        ..game
    };
    assert_eq!(zone_game_window(Some(&f11), Activation::Unfocused), None);
    let desktop = check(AcceptsNotifications, false, false, false);
    assert_eq!(
        zone_game_window(Some(&desktop), Activation::Unfocused),
        None
    );
    assert_eq!(zone_game_window(None, Activation::Unfocused), None);
}

#[test]
fn overlay_game_detection_is_independent_of_recording_game_mode() {
    const GAME_HWND: isize = 0x5101;
    thread_local! {
        static CAPTURE_GAME_HWND: Cell<isize> = const { Cell::new(GAME_HWND) };
        static OVERLAY_FG: Cell<isize> = const { Cell::new(0) };
        static VIDEO_LAUNCH_CALLS: Cell<usize> = const { Cell::new(0) };
    }
    let (bounds, layout) = single_monitor_layout();
    let dir = scratch_dir("game-mode-off");
    let path = dir.join("settings.toml");
    std::fs::write(
        &path,
        "[general]\nstart_at_sign_in = false\nfirst_run_done = true\n[screenshots]\nmode = \"rectangle\"\nrectangle_zones = \"off\"\n[recording]\ngame_mode = false\n",
    )
    .unwrap();
    let fake_layout = layout.clone();
    let options = Options {
        freeze: Box::new(move |device, _live_layout, _warm, _defer_clean| {
            let mut grey = Bitmap::new(bounds.size());
            grey.bgra.fill(0x80);
            Frozen::from_pictures(device, &fake_layout, &[grey])
        }),
        video: Box::new(|_| {
            VIDEO_LAUNCH_CALLS.set(VIDEO_LAUNCH_CALLS.get() + 1);
            Err(WinError::new("facet-video: none in this test", 1))
        }),
        full_screen_check: || FullScreenCheck {
            state: snip_win::NotificationState::Busy,
            covers_monitor: true,
            pointer_hidden: false,
            pointer_clipped: false,
            non_game_app: false,
            foreground: Some(CAPTURE_GAME_HWND.get() as u64),
            monitor: Some(Rect {
                left: 0,
                top: 0,
                right: 640,
                bottom: 360,
            }),
        },
        ..overlay_options()
    };
    let mut app = App::start_with(path, dir.join("data"), options).unwrap();
    app.ignore_system_closes = true;
    {
        let overlay = app.overlay.as_mut().unwrap();
        overlay.hide_for_tests();
        overlay.set_foreground_hooks_for_tests(|| OVERLAY_FG.get(), |_| true);
        overlay.set_full_screen_check_for_tests(|| None);
    }
    OVERLAY_FG.set(GAME_HWND);
    app.capture(Start::Overlay(Some(ModeName::Rectangle)));
    {
        let overlay = app.overlay.as_mut().unwrap();
        assert!(overlay.is_open(), "App::capture must open the overlay");
        assert_eq!(
            overlay.full_screen_game_for_tests(),
            Some(Some(bounds)),
            "App::capture must wire full_screen_game even when recording.game_mode=false"
        );
        assert_eq!(
            overlay.full_screen_app_for_tests(),
            None,
            "App::capture must suppress quiet-game recording when recording.game_mode=false"
        );
        overlay.close_for_tests();
    }
    app.settings.recording.enabled = true;
    app.settings.recording.game_mode = true;
    VIDEO_LAUNCH_CALLS.set(0);
    let own_hwnd = app.overlay.as_ref().unwrap().windows_for(&layout)[0].0;
    CAPTURE_GAME_HWND.set(own_hwnd);
    OVERLAY_FG.set(own_hwnd);
    app.capture(Start::Record(None));
    assert_eq!(
        VIDEO_LAUNCH_CALLS.get(),
        0,
        "Win+Shift+R quiet game recording must never launch when checked HWND belongs to Facet"
    );
    // Positive control: when live foreground matches the verified non-Facet game HWND,
    // quiet game recording attempts to launch video immediately.
    CAPTURE_GAME_HWND.set(GAME_HWND);
    OVERLAY_FG.set(GAME_HWND);
    app.capture(Start::Record(None));
    assert_eq!(
        VIDEO_LAUNCH_CALLS.get(),
        1,
        "Win+Shift+R quiet game recording must reach recorder launch when live foreground still matches verified game"
    );

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn instant_game_record_monitor_requires_game_mode() {
    use snip_win::NotificationState::{Busy, RunningD3dFullScreen};
    let locked = check(RunningD3dFullScreen, true, true, true);
    let record = |c: &FullScreenCheck| {
        instant_game_record_target(Start::Record(None), Some(c), false, true, true)
    };
    // A D3D lobby (Valorant) and a covering RTS / MOBA both qualify with a free pointer.
    let busy_rts = check(Busy, true, false, false);
    for game in [
        locked,
        check(RunningD3dFullScreen, true, false, false),
        busy_rts,
    ] {
        let expected = game.verified_foreground().zip(game.monitor);
        assert!(expected.is_some(), "missing game target for {game:?}");
        assert_eq!(record(&game), expected, "{game:?}");
    }
    let null_fg = FullScreenCheck {
        foreground: None,
        ..locked
    };
    let f11_browser = FullScreenCheck {
        non_game_app: true,
        ..busy_rts
    };
    for other in [null_fg, f11_browser, check(Busy, false, false, false)] {
        assert_eq!(record(&other), None, "{other:?}");
    }
    for (start, active, offered, game_mode) in [
        (Start::Record(None), false, true, false),
        (Start::Overlay(None), false, true, true),
        (Start::Record(None), true, true, true),
        (Start::Record(None), false, false, true),
    ] {
        assert_eq!(
            instant_game_record_target(start, Some(&locked), active, offered, game_mode),
            None,
            "{start:?} active={active} offered={offered} game_mode={game_mode}"
        );
    }
}

#[test]
fn print_screen_and_alt_print_screen_follow_independent_switches() {
    use Trigger::{FullScreenNow, Screenshot, WindowNow};
    use snip_settings::{Key, Shortcuts};
    let defaults = Shortcuts::default();
    let plain = "PrtScn".parse().unwrap();
    let alt = "Alt+PrtScn".parse().unwrap();
    let off = Shortcuts {
        take_print_screen: false,
        ..defaults
    };
    for (s, want, window) in [
        (&defaults, Some(Screenshot), true),
        (
            &Shortcuts {
                print_screen_full_screen: true,
                ..defaults
            },
            Some(FullScreenNow),
            true,
        ),
        (&off, None, true),
        (
            &Shortcuts {
                take_window_key: false,
                ..off
            },
            None,
            false,
        ),
        (
            &Shortcuts {
                take_window_key: false,
                ..defaults
            },
            Some(Screenshot),
            false,
        ),
    ] {
        let (hooked, registered) = key_bindings(s, true, false, true);
        let case = format!("plain={want:?} window={window}");
        assert!(
            hooked.contains(&("Win+Shift+S".parse().unwrap(), Screenshot)),
            "{case}"
        );
        assert!(
            registered.iter().all(|(k, _)| k.key != Key::PrintScreen),
            "{case}"
        );
        let mut expected: Vec<_> = want.map(|t| (plain, t)).into_iter().collect();
        if window {
            expected.push((alt, WindowNow));
        }
        let actual: Vec<_> = hooked
            .into_iter()
            .filter(|(k, t)| k.key == Key::PrintScreen || matches!(t, FullScreenNow | WindowNow))
            .collect();
        assert_eq!(actual.len(), expected.len(), "{case}");
        for binding in expected {
            assert!(actual.contains(&binding), "{case}");
        }
    }
}

fn alt_print_screen(extra: &str, recording: bool) -> snip_win::Decision {
    use snip_win::{KeyEvent, KeyMachine};

    // As written by 0.8.0, before there was a take_window_key setting.
    let file = format!("[shortcuts]\n{extra} = \"Alt+PrtScn\"\n");
    let settings = snip_settings::parse(&file).unwrap();
    let (hooked, _) = key_bindings(&settings.shortcuts, true, recording, true);
    let mut keys = KeyMachine::new(hooked);
    let press = |vk| KeyEvent {
        vk,
        down: true,
        injected_by_us: false,
    };
    keys.on_event(press(0xA4)); // Left Alt
    keys.on_event(press(0x2C)) // PrtScn
}

#[test]
fn existing_extra_shortcuts_keep_alt_print_screen_after_upgrade() {
    use snip_win::Decision::SwallowAndTrigger;

    assert_eq!(
        [
            alt_print_screen("extra_screenshot", true),
            alt_print_screen("extra_record", true),
            alt_print_screen("extra_record", false),
        ],
        [
            SwallowAndTrigger(Trigger::Screenshot),
            SwallowAndTrigger(Trigger::Record),
            SwallowAndTrigger(Trigger::WindowNow),
        ]
    );
}

#[test]
fn text_picker_and_pin_keys_are_hooked_only_when_enabled_and_configured() {
    use Trigger::{ColorPicker, PinClipboard, TextExtractor};
    use snip_settings::Shortcuts;
    let defaults = Shortcuts::default();
    let key = "Ctrl+Alt+V".parse().unwrap();
    let pin = Shortcuts {
        pin_clipboard: Some(key),
        take_pin_clipboard_key: true,
        ..defaults
    };
    let no_text = Shortcuts {
        take_text_key: false,
        ..defaults
    };
    let no_picker = Shortcuts {
        take_picker_key: false,
        ..defaults
    };
    let no_pin = Shortcuts {
        take_pin_clipboard_key: false,
        ..pin
    };
    let unset = Shortcuts {
        pin_clipboard: None,
        ..pin
    };
    for (s, text, pins, trigger, want) in [
        (
            &defaults,
            true,
            true,
            TextExtractor,
            Some("Win+Shift+T".parse().unwrap()),
        ),
        (&defaults, false, true, TextExtractor, None),
        (&no_text, true, true, TextExtractor, None),
        (
            &defaults,
            false,
            true,
            ColorPicker,
            Some("Win+Shift+C".parse().unwrap()),
        ),
        (&no_picker, false, true, ColorPicker, None),
        (&defaults, true, true, PinClipboard, None),
        (&pin, true, true, PinClipboard, Some(key)),
        (&pin, true, false, PinClipboard, None),
        (&no_pin, true, true, PinClipboard, None),
        (&unset, true, true, PinClipboard, None),
    ] {
        let (hooked, registered) = key_bindings(s, text, false, pins);
        let case = format!("{trigger:?} text={text} pins={pins} {s:?}");
        assert!(registered.iter().all(|(_, t)| *t != trigger), "{case}");
        let keys: Vec<_> = hooked
            .into_iter()
            .filter(|(_, t)| *t == trigger)
            .map(|(k, _)| k)
            .collect();
        assert_eq!(keys, want.as_slice(), "{case}");
    }
}

#[test]
fn extra_shortcuts_use_the_hook_for_print_screen_and_obey_the_record_switch() {
    use Trigger::{Record, Screenshot};
    use snip_settings::Shortcuts;
    let extra = "Ctrl+Alt+F10".parse().unwrap();
    let on = Shortcuts {
        extra_record: Some(extra),
        ..Shortcuts::default()
    };
    assert!(on.take_record_key);
    let off = Shortcuts {
        take_record_key: false,
        ..Shortcuts::default()
    };
    let hook = "Ctrl+PrtScn".parse().unwrap();
    let regular = "Ctrl+Alt+F9".parse().unwrap();
    let record = "Win+Shift+R".parse().unwrap();
    for (s, enabled, trigger, hooked, registered) in [
        (
            &Shortcuts {
                extra_screenshot: Some(hook),
                ..on
            },
            false,
            Screenshot,
            Some(hook),
            None,
        ),
        (
            &Shortcuts {
                extra_screenshot: Some(regular),
                ..Shortcuts::default()
            },
            false,
            Screenshot,
            None,
            Some(regular),
        ),
        (&on, true, Record, Some(record), Some(extra)),
        (&on, false, Record, None, None),
        (&off, true, Record, None, None),
    ] {
        let (h, r) = key_bindings(s, true, enabled, true);
        let case = format!("{trigger:?} enabled={enabled} {s:?}");
        if trigger == Record {
            assert_eq!(
                h.iter().filter(|(_, t)| *t == Record).count(),
                usize::from(hooked.is_some()),
                "{case}"
            );
        }
        if let Some(key) = hooked {
            assert!(h.contains(&(key, trigger)), "{case}");
        }
        assert_eq!(r, registered.map(|k| (k, trigger)).as_slice(), "{case}");
    }
}

/// The hook's callback, on a thread of its own, hands a trigger
/// straight to the UI thread: the event, with the moment the hook saw the key, and the
/// wake message to Core's hidden window.
#[test]
fn a_hook_trigger_reaches_the_ui_thread_with_its_hook_time() {
    let hwnd = create_core_window().unwrap();
    let (tx, events) = mpsc::channel();
    let sink = hook_sink(Mailbox {
        tx,
        hwnd: hwnd.0 as isize,
        watch: Watch::default(),
    });
    let seen = Instant::now();
    std::thread::spawn(move || sink(HookEvent::Trigger(Trigger::Screenshot, seen)))
        .join()
        .unwrap();
    let mut msg = MSG::default();
    // SAFETY: `msg` is a live local; `hwnd` is this thread's window, never shown.
    let woken =
        unsafe { PeekMessageW(&mut msg, Some(hwnd), WM_SNIP_WAKE, WM_SNIP_WAKE, PM_REMOVE) }
            .as_bool();
    // SAFETY: made on this thread above and not used afterwards.
    let _ = unsafe { DestroyWindow(hwnd) };
    assert!(woken, "the wake message came from the hook's thread");
    assert!(matches!(
        events.try_recv(),
        Ok(Event::Trigger(Trigger::Screenshot, Some(at))) if at == seen
    ));
}

/// Links always wait for a selection, even if Full screen is remembered.
#[test]
fn a_link_with_a_mode_or_a_delay_never_takes_the_whole_screen_by_itself() {
    use ModeName::{Freeform, FullScreen, Rectangle, Window};
    assert_eq!(link_mode(Some(FullScreen), None, Rectangle), Rectangle);
    assert_eq!(link_mode(None, Some(FullScreen), Window), Rectangle);
    assert_eq!(link_mode(None, None, FullScreen), Rectangle);
    assert_eq!(
        link_mode(Some(Window), Some(FullScreen), FullScreen),
        Window
    );
    assert_eq!(link_mode(None, Some(Freeform), FullScreen), Freeform);
    assert_eq!(link_mode(None, None, Window), Window);
    assert_eq!(link_mode(None, None, Rectangle), Rectangle);
}

/// Settings changed while the overlay is open wait for
/// the capture's end, and nothing is torn down under it. Core has its keys (one extra
/// key, on a combination nobody uses; no keyboard hook) and its windows; the overlay is
/// kept hidden ([`Overlay::hide_for_tests`]) and shown over a grey picture: nothing
/// shows and nothing is captured.
#[test]
fn change_during_capture_is_deferred() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey, VK_ESCAPE,
    };
    // Keys of this test's own: a registered key is the whole session's, and nextest runs
    // `settings_apply`'s tests (Ctrl+Alt+Shift with F13 to F19) beside it.
    const BEFORE: &str = "Ctrl+Alt+Shift+F20";
    const AFTER: &str = "Ctrl+Alt+Shift+F21";
    // Whether some program (Core, here) holds the Ctrl+Alt+Shift key `text`.
    let held = |text: &str| {
        let key: Shortcut = text.parse().unwrap();
        let vk = u32::from(key.key.vk().unwrap());
        let mods = MOD_NOREPEAT | MOD_CONTROL | MOD_ALT | MOD_SHIFT;
        // SAFETY: no window: the hotkey belongs to this thread, which lets it go at once.
        let free = unsafe { RegisterHotKey(None, 0x5A03, mods, vk) }.is_ok();
        if free {
            // SAFETY: registered just above, on this thread.
            let _ = unsafe { UnregisterHotKey(None, 0x5A03) };
        }
        !free
    };
    let file = |key: &str, preview: u8| {
        format!(
            "[general]
start_at_sign_in = false
first_run_done = true
[shortcuts]
take_screenshot_key = false
take_record_key = false
take_print_screen = false
take_window_key = false
take_text_key = false
take_picker_key = false
extra_screenshot = \"{key}\"
[screenshots]
preview_seconds = {preview}
"
        )
    };
    let dir = app_test_path("deferred");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    std::fs::write(&path, file(BEFORE, 4)).unwrap();
    let options = Options {
        keys: true,
        ..overlay_options()
    };
    let mut app = App::start_with(path.clone(), dir.join("data"), options).unwrap();
    // A locked PC or a sleeping display sends notices that close an open overlay, at
    // any time during the test: they are not what it is about.
    app.ignore_system_closes = true;
    app.run_pending();
    let registered = app.key_registrations();
    assert!(held(BEFORE) && !held(AFTER));

    // The overlay opens, as the settings say (so it closes with no choice to write).
    let mode = mode_from_name(app.settings.screenshots.mode);
    let quick_markup = app.settings.screenshots.quick_markup;
    let overlay = app.overlay.as_mut().unwrap();
    overlay.hide_for_tests();
    let (bounds, layout) = single_monitor_layout();
    let mut grey = Bitmap::new(bounds.size());
    grey.bgra.fill(0x80);
    let device = overlay.device().unwrap();
    let frozen = Frozen::from_pictures(&device, &layout, &[grey]).unwrap();
    overlay
        .show(frozen, Vec::new(), mode, quick_markup)
        .unwrap();
    assert!(overlay.is_open());

    // The settings window saves a new key and preview time meanwhile.
    std::fs::write(&path, file(AFTER, 9)).unwrap();
    let new = snip_settings::parse(&file(AFTER, 9)).unwrap();
    let applied = app.apply(new.clone());
    assert!(applied.deferred);
    assert_eq!(app.last_applied(), &applied);
    assert!(app.overlay().unwrap().is_open(), "the capture goes on");
    assert_eq!(app.settings().screenshots.preview_seconds, 4);
    assert_eq!(app.key_registrations(), registered, "no key was touched");
    assert!(held(BEFORE) && !held(AFTER));
    app.run_pending();
    assert_eq!(app.settings().screenshots.preview_seconds, 4);

    // Esc ends the capture: the settings apply.
    let overlay = app.overlay.as_mut().unwrap();
    assert!(overlay.press_for_tests(VK_ESCAPE.0));
    app.run_pending();
    assert!(!app.overlay().unwrap().is_open());
    assert_eq!(app.settings(), &new);
    assert!(!app.last_applied().deferred);
    assert_eq!(app.key_registrations(), registered + 1);
    assert!(held(AFTER) && !held(BEFORE));
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn overlay_activation_change_syncs_app_key_routing() {
    let dir = app_test_path("activation-sync");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    std::fs::write(
        &path,
        "[general]\nstart_at_sign_in = false\nfirst_run_done = true\n",
    )
    .unwrap();
    let options = overlay_options();
    let mut app = App::start_with(path, dir.join("data"), options).unwrap();
    app.ignore_system_closes = true;
    let overlay = app.overlay.as_mut().unwrap();
    overlay.hide_for_tests();
    let (bounds, layout) = single_monitor_layout();
    let mut grey = Bitmap::new(bounds.size());
    grey.bgra.fill(0x80);
    let device = overlay.device().unwrap();
    let frozen = Frozen::from_pictures(&device, &layout, &[grey]).unwrap();
    overlay
        .show_with(
            frozen,
            Vec::new(),
            Mode::Rectangle,
            false,
            Activation::Unfocused,
        )
        .unwrap();
    app.sync_key_routing();
    assert!(
        app.routing.keys,
        "unfocused overlay must enable hook key routing"
    );

    // Cursor-trap promotion notifies App via Event::OverlayActivationChanged -> turns
    // hook key routing off.
    app.overlay.as_mut().unwrap().promote_to_focused_for_tests();
    app.run_pending();
    assert_eq!(
        app.overlay.as_ref().unwrap().activation(),
        Some(Activation::Focused)
    );
    assert!(
        !app.routing.keys,
        "promoting to Focused must turn hook key routing off"
    );

    // Close cleanly.
    app.overlay
        .as_mut()
        .unwrap()
        .cancel(CloseReason::DisplayOff);
    app.run_pending();
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pending_game_acquisition_routes_escape_only_until_ownership_or_cancel() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

    const GAME: isize = 0x100;
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    fn queue(req: snip_win::ForegroundRequest) -> bool {
        REQS.with(|q| q.borrow_mut().push(req));
        true
    }

    let dir = app_test_path("pending-esc");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    std::fs::write(
        &path,
        "[general]\nstart_at_sign_in = false\nfirst_run_done = true\n",
    )
    .unwrap();
    let options = overlay_options();
    let mut app = App::start_with(path, dir.join("data"), options).unwrap();
    app.ignore_system_closes = true;
    let probe = std::rc::Rc::new(FakeRouting::default());
    app.routing_probe = Some(std::rc::Rc::clone(&probe));
    let (bounds, layout) = single_monitor_layout();
    let make_frozen = |overlay: &mut Overlay| {
        let mut grey = Bitmap::new(bounds.size());
        grey.bgra.fill(0x80);
        let device = overlay.device().unwrap();
        Frozen::from_pictures(&device, &layout, &[grey]).unwrap()
    };

    // 1. Open Focused over a game with helper acquisition pending -> App routes Esc-only.
    FG.set(GAME);
    REQS.with(|q| q.borrow_mut().clear());
    {
        let overlay = app.overlay.as_mut().unwrap();
        overlay.hide_for_tests();
        overlay.set_foreground_hooks_for_tests(|| FG.get(), queue);
        overlay.set_full_screen_game(Some(Some(bounds)));
        let frozen = make_frozen(overlay);
        overlay
            .show_with(
                frozen,
                Vec::new(),
                Mode::Rectangle,
                false,
                Activation::Focused,
            )
            .unwrap();
    }
    app.sync_key_routing();
    assert!(
        probe.escape.get(),
        "App::sync_key_routing must route Esc-only while game foreground acquisition is pending"
    );
    assert!(!probe.keys.get());

    // Esc arriving through App's event loop closes the overlay and clears Esc routing.
    app.handle_event(Event::OverlayKey(snip_win::OverlayKey {
        vk: VK_ESCAPE.0,
        ctrl: false,
        ctrl_used: false,
        shift: false,
        alt: false,
    }));
    app.run_pending();
    assert!(
        !app.overlay.as_ref().unwrap().is_open(),
        "Esc delivered through App while acquisition is pending must close the overlay"
    );
    assert!(
        !probe.escape.get(),
        "closing must clear Esc-only hook routing"
    );

    // 2. Ownership arrives via helper reply -> Event::OverlayActivationChanged clears Esc-only routing,
    //    and an Esc already queued right across that reply transition still closes the overlay.
    FG.set(GAME);
    REQS.with(|q| q.borrow_mut().clear());
    {
        let overlay = app.overlay.as_mut().unwrap();
        overlay.set_full_screen_game(Some(Some(bounds)));
        let frozen = make_frozen(overlay);
        overlay
            .show_with(
                frozen,
                Vec::new(),
                Mode::Rectangle,
                false,
                Activation::Focused,
            )
            .unwrap();
    }
    let req = REQS.with(|q| q.borrow_mut().pop()).expect("queued");
    app.sync_key_routing();
    assert!(probe.escape.get());
    FG.set(req.hwnd);
    app.overlay
        .as_mut()
        .unwrap()
        .finish_foreground_for_tests(req.wparam, true);
    app.run_pending();
    assert!(
        !probe.escape.get(),
        "confirmed ownership must clear Esc-only hook routing via Event::OverlayActivationChanged"
    );
    app.handle_event(Event::OverlayKey(snip_win::OverlayKey {
        vk: VK_ESCAPE.0,
        ctrl: false,
        ctrl_used: false,
        shift: false,
        alt: false,
    }));
    app.run_pending();
    assert!(
        !app.overlay.as_ref().unwrap().is_open(),
        "Esc already queued across the reply transition must still close the overlay"
    );

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Alt+Tab from a full-screen game to another application during the
/// freeze must cancel cleanly before showing in both Focused (clipped) and Unfocused
/// (unclipped) modes, never storing the foreign window as `shown_over`, never requesting
/// foreground against it, and never routing hook keys over it.
#[test]
fn alt_tab_during_freeze_cancels_before_show_in_both_modes() {
    use snip_win::NotificationState::Busy;

    const GAME_HWND: isize = 0x7100;
    const FOREIGN_HWND: isize = 0x7200;
    thread_local! {
        static FG: Cell<isize> = const { Cell::new(0) };
        static POINTER_CLIPPED: Cell<bool> = const { Cell::new(false) };
        static HELPER_REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    fn queue_fg(req: snip_win::ForegroundRequest) -> bool {
        HELPER_REQS.with(|q| q.borrow_mut().push(req));
        true
    }

    let (bounds, layout) = single_monitor_layout();
    let dir = scratch_dir("alt-tab-freeze");
    let path = dir.join("settings.toml");
    std::fs::write(
        &path,
        "[general]\nstart_at_sign_in = false\nfirst_run_done = true\n[screenshots]\nmode = \"rectangle\"\nrectangle_zones = \"off\"\n[recording]\ngame_mode = false\n",
    )
    .unwrap();

    let fake_layout = layout.clone();
    let options = Options {
        freeze: Box::new(move |device, _live_layout, _warm, _defer_clean| {
            // Simulate Alt+Tab to a foreign app during the screen freeze.
            FG.set(FOREIGN_HWND);
            let mut grey = Bitmap::new(bounds.size());
            grey.bgra.fill(0x80);
            Frozen::from_pictures(device, &fake_layout, &[grey])
        }),
        full_screen_check: || FullScreenCheck {
            state: Busy,
            covers_monitor: true,
            pointer_hidden: false,
            pointer_clipped: POINTER_CLIPPED.get(),
            non_game_app: false,
            foreground: Some(GAME_HWND as u64),
            monitor: Some(Rect {
                left: 0,
                top: 0,
                right: 640,
                bottom: 360,
            }),
        },
        ..overlay_options()
    };
    let mut app = App::start_with(path, dir.join("data"), options).unwrap();
    app.ignore_system_closes = true;
    let probe = std::rc::Rc::new(FakeRouting::default());
    app.routing_probe = Some(std::rc::Rc::clone(&probe));
    {
        let overlay = app.overlay.as_mut().unwrap();
        overlay.hide_for_tests();
        overlay.set_foreground_hooks_for_tests(|| FG.get(), queue_fg);
    }

    // Case 1: Focused opening mode (clipped pointer over game), Alt+Tab during freeze.
    FG.set(GAME_HWND);
    POINTER_CLIPPED.set(true);
    HELPER_REQS.with(|q| q.borrow_mut().clear());
    app.capture(Start::Overlay(Some(ModeName::Rectangle)));
    assert!(
        !app.overlay.as_ref().unwrap().is_open(),
        "Alt+Tab during freeze must cancel before showing a Focused game overlay"
    );
    assert!(
        HELPER_REQS.with(|q| q.borrow().is_empty()),
        "must never queue foreground acquisition against the foreign window"
    );
    assert!(
        !probe.keys.get() && !probe.escape.get(),
        "must not route keys over the foreign window"
    );

    // Case 2: Unfocused opening mode (unclipped pointer over game), Alt+Tab during freeze.
    FG.set(GAME_HWND);
    POINTER_CLIPPED.set(false);
    HELPER_REQS.with(|q| q.borrow_mut().clear());
    app.capture(Start::Overlay(Some(ModeName::Rectangle)));
    assert!(
        !app.overlay.as_ref().unwrap().is_open(),
        "Alt+Tab during freeze must cancel before showing an Unfocused game overlay"
    );
    assert!(
        HELPER_REQS.with(|q| q.borrow().is_empty()),
        "must never queue foreground acquisition against the foreign window"
    );
    assert!(
        !probe.keys.get() && !probe.escape.get(),
        "must not route hook keys over the foreign window"
    );

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
