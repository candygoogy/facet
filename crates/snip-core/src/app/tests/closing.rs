use super::*;

/// [`windows_close_reason`] of a message that says nothing about the display's state.
fn overlay_close_reason(msg: u32, wparam: usize) -> Option<CloseReason> {
    windows_close_reason(msg, wparam, None)
}

/// While the session is locked no notice of a capture or a recording goes to Windows,
/// which would show it on the lock screen; at the unlock the newest comes, once.
#[test]
fn a_locked_session_gets_its_notices_at_the_unlock() {
    use snip_ipc::{RecState, StopReason};
    struct Spy(Arc<Mutex<Vec<u64>>>);
    impl Notifier for Spy {
        fn available(&self) -> bool {
            true
        }
        fn show(&mut self, notice: Notice) {
            self.0.lock().unwrap().push(notice.capture);
        }
        fn withdraw(&mut self, _capture: u64) {}
    }
    // Locked by a notice, or already when Core starts.
    for at_start in [false, true] {
        let dir = app_test_path("lock-notices");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(
            &path,
            "[general]\nfirst_run_done = true\n[screenshots]\nnotification = \"windows\"\n",
        )
        .unwrap();
        let shown = Arc::new(Mutex::new(Vec::new()));
        let spy = Spy(Arc::clone(&shown));
        let mut options = Options::headless(Box::new(Values::default()));
        options.notifier = Box::new(move |_, _, _, _| Some(Box::new(spy)));
        if at_start {
            options.session_locked = || Some(true);
        }
        let mut app = App::start_with(path, dir.join("data"), options).unwrap();
        if !at_start {
            app.handle_event(Event::CloseOverlay(CloseReason::SessionLocked));
        }
        // A capture's notice, and those of two clips.
        let picture = Arc::new(Bitmap::new(snip_geometry::Size { w: 2, h: 2 }));
        app.last = Some(LastCapture::new(7, picture, false, true, true));
        app.show_preview();
        for clip in ["a.mp4", "b.mp4"] {
            app.on_recording_state(RecState::Finished {
                job_id: None,
                path: dir.join(clip),
                duration_ms: 30_000,
                stopped: StopReason::User,
                without_sound: false,
                thumbnail: None,
                opened: false,
            });
        }
        app.show_toast(
            Rect::default(),
            ToastSays::Say(snip_render::ToastKind::Note, "x"),
        );
        app.show_waiting();
        assert_eq!(*shown.lock().unwrap(), [0u64; 0], "at start: {at_start}");
        assert!(app.toasts_said.is_empty());
        let newest = app.clips.back().unwrap().0;

        app.handle_event(Event::Unlocked);
        app.show_waiting();
        app.handle_event(Event::Unlocked);
        app.show_waiting();
        assert_eq!(*shown.lock().unwrap(), [newest, 7]);
        assert_eq!(app.toasts_said, ["x"]);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// What the menu keeps for its next opening ends with Core, not with the process: by
/// then the graphics device can no longer be released safely.
#[test]
fn shutdown_lets_go_of_the_menu_icons() {
    let dir = app_test_path("menu-icons");
    let _ = std::fs::remove_dir_all(&dir);
    let options = Options::headless(Box::new(Values::default()));
    let mut app = App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
    let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
    let kept = crate::tray_menu::keep_test_icons(&renderer);
    assert!(kept());
    app.shutdown();
    assert!(!kept());
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Notices that came back from the notifier: the newest of each kind shows, at the
/// unlock when the session is locked, and on Facet's own card when Windows does not say.
#[test]
fn notices_that_came_back_show_the_newest_of_each_kind() {
    thread_local!(static LOCK: Cell<Option<bool>> = const { Cell::new(Some(false)) });
    struct Spy(Arc<Mutex<Vec<u64>>>);
    impl Notifier for Spy {
        fn available(&self) -> bool {
            true
        }
        fn show(&mut self, notice: Notice) {
            self.0.lock().unwrap().push(notice.capture);
        }
        fn withdraw(&mut self, _: u64) {}
    }
    let dir = app_test_path("came-back");
    let _ = std::fs::remove_dir_all(&dir);
    let shown = Arc::new(Mutex::new(Vec::new()));
    let took = || std::mem::take(&mut *shown.lock().unwrap());
    let spy = Spy(Arc::clone(&shown));
    let mut options = Options::headless(Box::new(Values::default()));
    options.notifier = Box::new(move |_, _, _, _| Some(Box::new(spy)));
    options.session_locked = || LOCK.get();
    let mut app = App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
    app.settings.screenshots.preview = true;
    app.settings.screenshots.notification = Notification::Windows;
    let picture = Arc::new(Bitmap::new(snip_geometry::Size { w: 2, h: 2 }));
    app.next_capture = 9;
    for id in [7, 8] {
        app.last = Some(LastCapture::new(
            id,
            Arc::clone(&picture),
            false,
            true,
            true,
        ));
        assert!(app.show_card());
    }
    app.last = None;
    for name in ["a.mp4", "b.mp4"] {
        app.show_endings(vec![Ending::Saved {
            path: dir.join(name),
            thumbnail: None,
            warning: None,
            quiet_game: false,
        }]);
    }
    let ids = took();
    // The newest first, so that the order of coming back decides nothing.
    let all = |app: &mut App| {
        for &capture in ids.iter().rev() {
            let clip = (capture >= CLIP_IDS).then_some(ClipNotice::Message {
                title: "t",
                line: "l",
            });
            app.on_notification_returned(Notice {
                receipt: None,
                capture,
                note: PreviewNote::None,
                auto_save: true,
                picture: Arc::clone(&picture),
                copied_at: None,
                clip,
            });
        }
        app.show_waiting();
    };
    LOCK.set(Some(true));
    all(&mut app);
    assert_eq!(took(), [0u64; 0]);
    app.handle_event(Event::Unlocked);
    let mut newest = took();
    newest.sort_unstable();
    assert_eq!(newest, [ids[1], ids[3]]);
    LOCK.set(None);
    app.run_pending();
    app.set_locked(false);
    all(&mut app);
    assert_eq!(took(), [0u64; 0]);
    assert_eq!(app.clip_card().map(|c| c.0), Some(ids[3]));
    app.shutdown();
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Windows refuses the lock notices twice, as it may right after a sign-in: Core asks
/// again until they come. A lock it learns of meanwhile does at once what its notice
/// would do. Once they come, a lock that Windows no longer confirms is not known any
/// more, as its unlock may have been missed: what waited shows on Facet's own card.
#[test]
fn a_lock_counts_at_once_also_before_its_notices_come() {
    thread_local! {
        static ASKED: Cell<u32> = const { Cell::new(0) };
        static LOCK: Cell<Option<bool>> = const { Cell::new(None) };
    }
    let dir = app_test_path("session-notices");
    let _ = std::fs::remove_dir_all(&dir);
    let mut options = Options::headless(Box::new(Values::default()));
    options.session_locked = || LOCK.get();
    options.session_notices = |_| {
        ASKED.set(ASKED.get() + 1);
        if ASKED.get() < 3 {
            return Err(WinError::new("no session service yet", 1722));
        }
        Ok(())
    };
    let mut app = App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
    app.run_pending();
    let timer = MSG {
        hwnd: app.hwnd,
        message: WM_TIMER,
        wParam: WPARAM(SESSION_TIMER),
        ..MSG::default()
    };
    assert_eq!(app.locked, None);
    let message = || ClipNotice::Message {
        title: "t",
        line: "l",
    };
    LOCK.set(Some(true));
    app.dispatch_message(&timer);
    assert_eq!((ASKED.get(), app.locked), (2, Some(true)));
    let events: Vec<Event> = app.events.try_iter().collect();
    let locked = CloseReason::SessionLocked;
    assert!(matches!(
        events.as_slice(),
        [Event::CloseOverlay(r), Event::StopRecording(why)]
            if *r == locked && *why == locked.describe()
    ));
    app.show_clip_notice(CLIP_IDS, message(), true);
    assert!(app.clip_card().is_none());
    LOCK.set(None);
    app.dispatch_message(&timer);
    assert_eq!((ASKED.get(), app.locked), (3, None));
    assert!(app.clip_card().is_some());
    LOCK.set(Some(false));
    app.show_clip_notice(CLIP_IDS + 1, message(), true);
    assert_eq!(
        app.locked,
        Some(false),
        "asked again when there is something to show"
    );
    // SAFETY: our own window, on this thread; it fails when no such timer is set.
    let timer_left = unsafe { KillTimer(Some(app.hwnd), SESSION_TIMER) };
    assert!(timer_left.is_err(), "nothing asks again once they come");
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Windows' message of a lock reaches the notifier while Core still has other work
/// before it handles the lock.
#[test]
fn a_lock_shuts_the_notifier_as_its_message_arrives() {
    struct Gated(Arc<crate::notify::Gate>);
    impl Notifier for Gated {
        fn available(&self) -> bool {
            true
        }
        fn show(&mut self, _: Notice) {}
        fn withdraw(&mut self, _: u64) {}
        fn gate(&self) -> Option<Arc<crate::notify::Gate>> {
            Some(Arc::clone(&self.0))
        }
    }
    let dir = app_test_path("lock-gate");
    let _ = std::fs::remove_dir_all(&dir);
    let gate = Arc::new(crate::notify::Gate::default());
    let gated = Gated(Arc::clone(&gate));
    let mut options = Options::headless(Box::new(Values::default()));
    options.notifier = Box::new(move |_, _, _, _| Some(Box::new(gated)));
    let mut app = App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
    assert!(!gate.is_shut());
    let hwnd = app.hwnd;
    let session = |what: u32| {
        // SAFETY: called as Windows calls it for the window, on its thread.
        unsafe { core_proc(hwnd, WM_WTSSESSION_CHANGE, WPARAM(what as usize), LPARAM(0)) };
    };
    session(WTS_SESSION_LOCK);
    assert!(gate.is_shut());
    assert_eq!(app.locked, Some(false), "ahead of Core");
    app.run_pending();
    assert_eq!(app.locked, Some(true));
    session(WTS_SESSION_UNLOCK);
    app.run_pending();
    assert!(!gate.is_shut());
    assert_eq!(app.locked, Some(false));
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Windows signs out while a picture is being saved: WM_ENDSESSION is answered once the
/// file is there.
#[test]
fn the_session_end_waits_for_a_save_under_way() {
    let dir = app_test_path("session-end-save");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut app = headless_app(&dir);
    let picture = Arc::new(Bitmap::new(snip_geometry::Size { w: 900, h: 600 }));
    let last = dir.join("2.png");
    for n in 0..3 {
        let sent = app.send_save(SaveJob {
            capture: 100 + n,
            picture: SavePicture::Encode(Arc::clone(&picture), ImageFormat::Png),
            target: SaveTarget::Exact(Replacement::new(dir.join(format!("{n}.png")))),
            pin: None,
        });
        assert!(sent);
    }
    // SAFETY: called as Windows calls it for the window, on its thread.
    unsafe { core_proc(app.hwnd, WM_ENDSESSION, WPARAM(1), LPARAM(0)) };
    let saved = last.exists();
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(saved);
}

#[test]
fn only_a_session_that_can_take_a_screenshot_freezes_the_pointer() {
    let off = Screenshots::default();
    let mut on = Screenshots {
        pointer: true,
        ..Screenshots::default()
    };
    for start in [
        Start::Instant(InstantRequest::new(None, 1)),
        Start::Instant(InstantRequest::new(Some(1), 1)),
        Start::Overlay(None),
        Start::Overlay(Some(ModeName::Rectangle)),
        Start::Overlay(Some(ModeName::Window)),
        Start::Overlay(Some(ModeName::FullScreen)),
        Start::Overlay(Some(ModeName::Freeform)),
        Start::Record(None),
    ] {
        assert!(!screenshot_pointer(start, &off));
        assert!(screenshot_pointer(start, &on));
    }
    assert!(!screenshot_pointer(Start::TextExtractor, &on));
    assert!(!screenshot_pointer(Start::ColorPicker, &on));
    on.unified_overlay = true;
    assert!(!screenshot_pointer(Start::Record(None), &on));
    assert!(screenshot_pointer(Start::Overlay(None), &on));
}

#[test]
fn an_editor_with_no_save_pending_can_wait_for_a_folder() {
    let dir = scratch_dir("editor-wait");
    let mut app = headless_app(&dir);
    app.editors.push(hidden_editor(true));
    assert_eq!(SAVES.with(|s| s.wait(Duration::ZERO)), 0);
    app.mailbox.watch.start_for_test();
    app.dispatch_message(&MSG {
        hwnd: HWND(app.editors[0].hwnd() as *mut _),
        ..MSG::default()
    });
    let watch = &app.mailbox.watch;
    assert!(!watch.would_restart_after(60));
    assert!(watch.would_restart_after(120));
    app.watch_work(Work::IDLE);
    assert!(!watch.would_restart_after(300));
    watch.requested();
    assert!(!watch.would_restart_after(60));
    assert!(watch.would_restart_after(120));
    for work in [Work::DRAIN, Work::FRAME, Work::REQUEST] {
        app.watch_work(work);
        assert!(!watch.would_restart_after(60));
        assert!(watch.would_restart_after(120));
    }
    drop(app);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_stuck_capture_clears_quickly_unless_it_would_cost_a_picture() {
    let dir = scratch_dir("capture-wait");
    let mut app = app_with_hidden_overlay(&dir);
    let watch = app.mailbox.watch.clone();
    watch.start_for_test();
    let overlay = app.overlay.as_mut().unwrap();
    let (bounds, layout) = single_monitor_layout();
    let frozen = Frozen::from_pictures(
        &overlay.device().unwrap(),
        &layout,
        &[Bitmap::new(bounds.size())],
    )
    .unwrap();
    overlay
        .show_with(
            frozen,
            Vec::new(),
            Mode::Rectangle,
            false,
            Activation::Unfocused,
        )
        .unwrap();
    app.watch_work(Work::IDLE);
    assert!(watch.would_restart_after(15));

    app.editors.push(hidden_editor(false));
    app.watch_work(Work::IDLE);
    assert!(!watch.would_restart_after(60), "untitled");
    app.editors[0].file_saved(dir.join("saved.png"));
    app.watch_work(Work::IDLE);
    assert!(watch.would_restart_after(15), "saved");
    app.editors[0].mark_modified_for_tests();
    app.watch_work(Work::IDLE);
    assert!(!watch.would_restart_after(60), "edited");
    assert!(watch.would_restart_after(120));

    app.editors.clear();
    app.pins = PinManager::new(PinOptions {
        show: false,
        animate: Some(false),
    });
    app.pins
        .pin_bitmap(
            &app.overlay.as_ref().unwrap().renderer(),
            &filled(100, 100, [0; 4]),
            Point { x: 0, y: 0 },
        )
        .unwrap();
    app.watch_work(Work::IDLE);
    assert!(!watch.would_restart_after(60), "pin");
    assert!(watch.would_restart_after(120));
    app.overlay.as_mut().unwrap().close_for_tests();
    app.watch_work(Work::IDLE);
    assert!(
        !watch.would_restart_after(300),
        "a pin alone needs no timer"
    );
    app.watch_work(Work::MESSAGE);
    assert!(!watch.would_restart_after(60));
    assert!(watch.would_restart_after(120));
    drop(app);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn update_waits_through_capture_readback_and_saves() {
    let dir = update_test_dir("picture");
    let mut app = headless_app(&dir);
    assert!(!app.has_unsaved_picture());
    app.delay_pending.store(true, Ordering::Release);
    assert!(app.has_unsaved_picture());
    app.delay_pending.store(false, Ordering::Release);
    for stage in [Stage::Reading(1), Stage::Copying(1)] {
        app.stage = stage;
        assert!(app.has_unsaved_picture());
    }
    app.stage = Stage::Answered(1, true);
    let save = CountedWork::save();
    assert!(app.has_unsaved_picture());
    drop(save);
    assert!(!app.has_unsaved_picture());
}

fn update_test_dir(tag: &str) -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))
        .join("tmp")
        .join(format!("update-{tag}-{}", std::process::id()))
}

/// A dialog such as Save As holds the window's thread for longer than the updater waits
/// for an answer.
#[test]
fn update_keeps_waiting_while_a_dialog_is_open() {
    let dir = update_test_dir("dialog");
    let app = headless_app(&dir);
    let ask = snip_ipc::Request::PrepareUpdate {
        quit: false,
        sent: snip_ipc::update::counter(),
    };
    assert_eq!(
        crate::ipc_server::answer(&app.handle(), ask),
        snip_ipc::Reply::Refused {
            reason: snip_ipc::update::UNSAVED.to_owned()
        }
    );
}

#[test]
fn update_released_after_the_client_gave_up_cannot_quit() {
    let dir = update_test_dir("timeout");
    let mut app = headless_app(&dir);
    let handle = app.handle();
    let pipe = snip_ipc::session_pipe_name(Some(&dir)).unwrap();
    let _server =
        snip_ipc::Server::listen_with_client::<snip_ipc::CoreProtocol>(&pipe, move |r, peer| {
            crate::ipc_server::answer_client(&handle, r, peer)
        })
        .unwrap();
    let client = std::thread::spawn(move || {
        snip_ipc::send(
            &pipe,
            &snip_ipc::Request::PrepareUpdate {
                quit: true,
                sent: snip_ipc::update::counter(),
            },
            2000,
        )
    });
    let job = loop {
        if let Event::Call(f) = app.events.recv_timeout(Duration::from_secs(3)).unwrap() {
            break f;
        }
    };
    assert!(matches!(
        client.join().unwrap(),
        Err(snip_ipc::IpcError::Timeout) | Ok(snip_ipc::Reply::Refused { .. })
    ));
    job(&mut app);
    assert!(!app.quit_requested());
}

#[test]
fn only_lock_disconnect_suspend_and_display_changes_close_the_overlay() {
    use CloseReason::{DisplayChanged, SessionDisconnected, SessionLocked, Suspending};
    use windows::Win32::UI::WindowsAndMessaging::{
        PBT_APMPOWERSTATUSCHANGE, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
        PBT_POWERSETTINGCHANGE, WM_TIMER, WTS_CONSOLE_CONNECT, WTS_REMOTE_CONNECT,
        WTS_SESSION_LOGON, WTS_SESSION_UNLOCK,
    };
    for (message, event, want) in [
        (WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, Some(SessionLocked)),
        (
            WM_WTSSESSION_CHANGE,
            WTS_CONSOLE_DISCONNECT,
            Some(SessionDisconnected),
        ),
        (
            WM_WTSSESSION_CHANGE,
            WTS_REMOTE_DISCONNECT,
            Some(SessionDisconnected),
        ),
        (WM_POWERBROADCAST, PBT_APMSUSPEND, Some(Suspending)),
        (WM_DISPLAYCHANGE, 32, Some(DisplayChanged)),
        (WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK, None),
        (WM_WTSSESSION_CHANGE, WTS_CONSOLE_CONNECT, None),
        (WM_WTSSESSION_CHANGE, WTS_REMOTE_CONNECT, None),
        (WM_WTSSESSION_CHANGE, WTS_SESSION_LOGON, None),
        (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC, None),
        (WM_POWERBROADCAST, PBT_APMRESUMESUSPEND, None),
        (WM_POWERBROADCAST, PBT_APMPOWERSTATUSCHANGE, None),
        (WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE, None),
        (WM_TIMER, PBT_APMSUSPEND, None),
        (WM_SNIP_WAKE, 0, None),
    ] {
        assert_eq!(
            overlay_close_reason(message, event as usize),
            want,
            "message={message} event={event}"
        );
    }
    assert_eq!(
        overlay_close_reason(WM_WTSSESSION_CHANGE, usize::MAX - 8),
        None
    );
    let display = |state| {
        windows_close_reason(
            WM_POWERBROADCAST,
            PBT_POWERSETTINGCHANGE as usize,
            Some(state),
        )
    };
    assert_eq!(display(0), Some(CloseReason::DisplayOff));
    assert_eq!(display(1), None);
    assert_eq!(display(2), None);
}

#[test]
fn switch_back_once_after_display_on_when_the_software_device_is_idle() {
    let mut retry = DeviceRetry::default();
    // Windows sends the initial state when the window registers.
    assert!(!retry.display_on(true));
    retry = DeviceRetry::DisplayOff;
    assert!(!retry.display_on(false));
    assert!(!retry.take_if_idle(false));

    retry = DeviceRetry::DisplayOff;
    assert!(retry.display_on(true));
    assert!(!retry.display_on(true));
    // A capture, a pin or an editor is still using the device.
    assert!(!retry.take_if_idle(true));
    assert!(retry.take_if_idle(false));
    assert!(!retry.take_if_idle(false));

    // A second off notice cancels the queued retry until the next on.
    retry = DeviceRetry::DisplayOff;
    assert!(retry.display_on(true));
    retry = DeviceRetry::DisplayOff;
    assert!(!retry.take_if_idle(false));
    assert!(retry.display_on(true));
    assert!(retry.take_if_idle(false));
}

/// The session's end (WM_ENDSESSION's handler) writes a choice still on its way to the
/// settings file before it returns, as Core's own end does.
#[test]
fn the_session_end_writes_pending_settings() {
    let dir = app_test_path("session-end");
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("settings.toml");
    let mut app = headless_app(&dir);
    app.remember_zones_hint(3);
    assert!(flush_settings_for_session_end());
    let written = snip_settings::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(written.screenshots.zones_hint_shown, 3);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The session's end lets go of the picture a clipboard PNG waits for while the capture
/// is still read back: the PNG worker stops waiting at once, so rendering the clipboard
/// (which this thread joins) cannot wait for this thread.
#[test]
fn the_session_end_lets_go_of_a_picture_still_due() {
    let (picture, later) = snip_output::picture_channel();
    let due = Rc::new(RefCell::new(Some(picture)));
    DUE_PICTURE.set(Rc::downgrade(&due));
    drop_due_picture();
    assert!(later.is_closed());
    // The reading still holds its feed; on_read then sends nothing.
    assert!(due.borrow().is_none());
}

#[test]
fn only_a_paste_without_a_file_asks_when_facet_ends() {
    use snip_output::clipboard::Pasted;
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_CLOSE};

    let dir = scratch_dir("paste-quit");
    let mut app = headless_app(&dir);
    app.settings.screenshots.auto_copy_edits = false;
    let image = filled(64, 48, [255; 4]);
    let path = dir.join("on-disk.png");
    std::fs::write(&path, snip_output::encode_png(&image)).unwrap();
    let open = |app: &mut App, pasted| {
        let picture = crate::open_picture::read_clipboard_picture_unlocked(|| Ok(pasted)).unwrap();
        app.open_picture_while(picture, &|| true).unwrap();
        app.serve_editors();
    };
    open(&mut app, Pasted::File(path));
    assert_eq!(UNSAVED_EDITORS.get(), 0);
    open(&mut app, Pasted::Image(image.clone(), "PNG"));
    assert_eq!(UNSAVED_EDITORS.get(), 1);
    assert!(matches!(
        EndBlock::default().query(UNSAVED_EDITORS.get(), 0),
        EndAnswer::Block { .. }
    ));
    for quit in [false, true] {
        app.ask_unsaved_editors(quit);
        assert!(!app.quit && !app.editors[0].asking() && app.editors[1].asking());
        app.editors[1].answer_question_for_tests(snip_win::CloseChoice::Cancel);
        app.serve_editors();
        assert!(!app.quit && app.unsaved_round.is_none());
    }
    // Closing just the paste still discards it without a question.
    let hwnd = HWND(app.editors[1].hwnd() as *mut _);
    // SAFETY: this test's hidden editor on this thread.
    unsafe { SendMessageW(hwnd, WM_CLOSE, None, None) };
    app.serve_editors();
    assert_eq!(app.editors.len(), 1);
    open(&mut app, Pasted::Image(image, "PNG"));
    let (release, gate) = mpsc::channel();
    app.editors[1].save_slowly_for_tests(&dir.join("saved.png"), gate);
    release.send(()).unwrap();
    assert!(app.editors[1].settle_saves());
    app.on_command(Command::Quit);
    assert!(app.quit && UNSAVED_EDITORS.get() == 0);
    let before = app.editors.len();
    let late = (
        Arc::new(filled(64, 48, [255; 4])),
        EditorSource::Paste,
        None,
    );
    assert!(app.open_picture_while(late, &|| true).is_err());
    assert_eq!(app.editors.len(), before);
    assert_eq!(app.unsaved_editors(), 0);
    drop(app);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Quit first waits for a save still running, in a window left open or closed already.
/// One that fails brings the window back and Core stays, also when the picture had no
/// edits: that file would have been its only copy.
#[test]
fn quit_waits_for_a_running_save_and_stays_when_it_fails() {
    let dir = app_test_path("quit-saving");
    for (lands, closed, edited) in [
        (true, false, true),
        (true, true, true),
        (true, true, false),
        (false, false, true),
        (false, true, true),
        (false, false, false),
        (false, true, false),
    ] {
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = headless_app(&dir);
        let path = dir.join("saved.png");
        if !lands {
            // A folder in the file's place.
            std::fs::create_dir(&path).unwrap();
        }
        let editor = hidden_editor(edited);
        let (release, gate) = mpsc::channel();
        editor.save_slowly_for_tests(&path, gate);
        if closed {
            assert!(!editor.ask_close() && editor.is_closing());
        }
        app.editors.push(editor);
        release.send(()).unwrap();
        app.on_command(Command::Quit);
        assert_eq!(app.quit, lands, "{closed} {edited}");
        assert_eq!(path.is_file(), lands);
        assert!(app.unsaved_round.is_none());
        assert!(lands || !app.editors[0].is_closing(), "back");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same with a second question open: closed by hand while the first asks, or open
/// already when Quit came.
#[test]
fn cancel_ends_the_quit_while_another_window_asks() {
    use snip_win::CloseChoice;
    let dir = app_test_path("quit-cancel-two");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut app = headless_app(&dir);
    app.editors.push(hidden_editor(true));
    app.editors.push(hidden_editor(true));
    app.on_command(Command::Quit);
    assert!(!app.editors[1].ask_close() && app.editors[1].asking());
    app.editors[0].answer_question_for_tests(CloseChoice::Cancel);
    app.serve_editors();
    assert!(app.unsaved_round.is_none());
    let (release, gate) = mpsc::channel();
    app.editors[0].save_slowly_for_tests(&dir.join("a.png"), gate);
    release.send(()).unwrap();
    app.editors[0].settle_saves();
    app.editors[1].answer_question_for_tests(CloseChoice::Discard);
    app.serve_editors();
    assert!(!app.quit && app.editors.len() == 1);
    // Asked before Quit: its Cancel is the answer to both.
    app.editors[0].mark_modified_for_tests();
    assert!(!app.editors[0].ask_close() && app.editors[0].asking());
    app.on_command(Command::Quit);
    assert!(app.unsaved_round.is_some());
    app.editors[0].answer_question_for_tests(CloseChoice::Cancel);
    app.serve_editors();
    assert!(!app.editors[0].asking() && app.unsaved_round.is_none());
    // Quit asked for again starts anew.
    app.on_command(Command::Quit);
    app.editors[0].answer_question_for_tests(CloseChoice::Discard);
    app.serve_editors();
    assert!(app.quit);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A save that fails while another window asks ends the quit too, also of a picture
/// without edits.
#[test]
fn a_save_that_fails_while_another_window_asks_ends_the_quit() {
    let dir = app_test_path("quit-failure-two");
    let _ = std::fs::remove_dir_all(&dir);
    // A folder in the file's place.
    let path = dir.join("saved.png");
    std::fs::create_dir_all(&path).unwrap();
    let mut app = headless_app(&dir);
    app.editors.push(hidden_editor(true));
    app.editors.push(hidden_editor(false));
    app.on_command(Command::Quit);
    assert!(app.editors[0].asking());
    let (release, gate) = mpsc::channel();
    app.editors[1].save_slowly_for_tests(&path, gate);
    assert!(!app.editors[1].ask_close() && app.editors[1].is_closing());
    release.send(()).unwrap();
    app.editors[1].settle_saves();
    app.serve_editors();
    app.editors[0].answer_question_for_tests(snip_win::CloseChoice::Discard);
    app.serve_editors();
    assert!(!app.quit && app.editors.len() == 1);
    assert!(!app.editors[0].is_closing(), "back");
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
