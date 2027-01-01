use super::*;

/// The PC locks, or Facet quits, before the helper has said whether an earlier Core's
/// recording runs: the Stop or Finish goes out all the same. Locked already when Core
/// starts: it stops what it finds.
#[test]
fn what_ends_a_recording_is_not_lost_while_core_still_asks() {
    use snip_ipc::{MicState, RecState, VideoReply, VideoRequest};
    for (n, end) in ["lock", "quit", "locked", "lock after report"]
        .into_iter()
        .enumerate()
    {
        let dir = app_test_path("asking");
        let _ = std::fs::remove_dir_all(&dir);
        let core_pipe = format!(r"\\.\pipe\snip-core-unit-{}-asking{n}", std::process::id());
        let (tx, asked) = mpsc::channel();
        let tx = Mutex::new(tx);
        let _helper = snip_ipc::Server::listen_as::<snip_ipc::VideoProtocol>(
            &snip_ipc::video_pipe_name(&core_pipe),
            move |r| {
                let _ = tx.lock().unwrap().send(r);
                VideoReply::State {
                    state: RecState::Recording {
                        elapsed_ms: 60_000,
                        mic: MicState::On,
                    },
                }
            },
        )
        .unwrap();
        let mut options = Options::headless(Box::new(Values::default()));
        options.core_pipe = core_pipe;
        if end == "locked" {
            options.session_locked = || Some(true);
        }
        let mut app =
            App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
        // The answer may lie in the mailbox already; Core has not seen it yet.
        match end {
            "lock" => app.handle_event(Event::StopRecording("the session locked")),
            "quit" => app.shutdown(),
            _ => {
                let until = Instant::now() + Duration::from_secs(5);
                while !app.recording() && Instant::now() < until {
                    assert!(app.pump());
                    std::thread::sleep(Duration::from_millis(5));
                }
                if end == "lock after report" {
                    assert!(
                        app.recording(),
                        "the new Core never learned of the recording"
                    );
                    app.handle_event(Event::StopRecording("the session locked"));
                }
            }
        }
        let wait = Duration::from_secs(5);
        let got = [asked.recv_timeout(wait), asked.recv_timeout(wait)];
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
        let last = match end {
            "quit" => VideoRequest::Finish,
            _ => VideoRequest::Stop,
        };
        let mut want = [Ok(VideoRequest::Report), Ok(last)];
        if end == "quit" && got[0] == want[1] {
            // Core asks the question on another thread, and the Finish may overtake it.
            want.reverse();
        }
        assert_eq!(got, want, "{end}");
    }
}

/// Core answers nothing while it is in a dialog. What Settings turned off meanwhile is
/// off after it, also for a recording asked for after the click; what it turned on, and
/// showed as not saved, stays off.
#[test]
fn a_dialog_in_core_does_not_lose_a_microphone_turned_off() {
    let dir = scratch_dir("dialog-audio");
    let path = dir.join("settings.toml");
    std::fs::write(
        &path,
        "[general]\nfirst_run_done = true\n[recording]\nmicrophone = true\nsystem_sound = false\n",
    )
    .unwrap();
    let mut app = headless_app(&dir);
    app.run_pending();
    let handle = app.handle();
    let clicks = AudioChanges {
        system_sound: Some(AudioChoice::now(true)),
        ..mic(false)
    };
    // This thread runs no event until the answer is given up.
    let answer = std::thread::spawn(move || {
        crate::ipc_server::answer(&handle, snip_ipc::Request::SettingsStatus(clicks))
    });
    std::thread::sleep(Duration::from_millis(300));
    let (seen, recording) = mpsc::channel();
    let asked = app
        .handle()
        .post(move |a| seen.send(a.recording_audio()).unwrap());
    let reply = answer.join().unwrap();
    assert!(asked && matches!(reply, snip_ipc::Reply::Refused { .. }));
    app.run_pending();
    let recording = recording.recv().unwrap().unwrap();
    assert!(!recording.microphone && !recording.system_sound);
    app.settings_writer.flush();
    let saved = snip_settings::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    for microphone in [
        saved.recording.microphone,
        app.recording_audio().unwrap().microphone,
    ] {
        assert!(!microphone);
    }
    assert!(!saved.recording.system_sound && !app.recording_audio().unwrap().system_sound);
    drop(app);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Core gets to a click only after Settings gave up on it (2 s) and showed the switch as
/// off again: it stays off, and Settings hears that.
#[test]
fn a_microphone_turned_on_too_long_ago_stays_off() {
    let dir = scratch_dir("late-audio");
    let path = dir.join("settings.toml");
    std::fs::write(&path, "[recording]\nmicrophone = false\n").unwrap();
    let mut app = headless_app(&dir);
    app.run_pending();
    // Age the click and Core's starting timestamp together. The stale click still
    // has to be newer than the last choice or it would be ignored for another reason.
    let age = crate::vblank_guard::qpc_freq() * 1600 / 1000;
    app.microphone_at -= age;
    let mut stale = mic(true);
    stale.microphone.as_mut().unwrap().at -= age;
    assert!(stale.microphone.unwrap().at > app.microphone_at);
    for on in [false, true] {
        let click = if on { mic(true) } else { stale };
        let handle = app.handle();
        let answer = std::thread::spawn(move || {
            crate::ipc_server::answer(&handle, snip_ipc::Request::SettingsStatus(click))
        });
        while !answer.is_finished() {
            app.run_pending();
            std::thread::yield_now();
        }
        let refused = matches!(answer.join().unwrap(), snip_ipc::Reply::Refused { .. });
        assert_eq!(
            (refused, app.recording_audio().unwrap().microphone),
            (!on, on)
        );
    }
    drop(app);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn settings_status_cannot_reverse_a_newer_overlay_audio_choice() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = scratch_dir("late-audio-choice");
    let path = dir.join("settings.toml");
    std::fs::write(
        &path,
        "[general]\nfirst_run_done = true\n[recording]\nmicrophone = true\nsystem_sound = true\n",
    )
    .unwrap();
    let mut app = headless_app(&dir);
    // Its read would keep the file from being opened alone.
    drop(app.watcher.take());
    let earlier = mic(true);
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    app.remember_record_sound(AudioChanges {
        system_sound: Some(AudioChoice::now(false)),
        ..mic(false)
    });
    app.settings_writer.flush();
    drop(held);
    let off = app.recording_audio().unwrap();
    assert!(!off.microphone && !off.system_sound);
    for at in [earlier.microphone.unwrap().at, 0, i64::MAX] {
        app.on_settings_file_changed();
        app.remember_record_sound(AudioChanges {
            microphone: Some(AudioChoice { value: true, at }),
            system_sound: None,
        });
        assert_eq!(app.recording_audio(), Some(off));
    }
    // A fresh system audio click and a stale microphone click in one batch.
    app.remember_record_sound(AudioChanges {
        system_sound: Some(AudioChoice::now(true)),
        ..earlier
    });
    let audio = app.recording_audio().unwrap();
    assert!(!audio.microphone && audio.system_sound);
    let late = mic(false);
    drop(app);
    let mut restarted = headless_app(&dir);
    restarted.remember_record_sound(late);
    assert!(restarted.recording_audio().unwrap().microphone);
    drop(restarted);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn settings_status_confirms_the_next_recordings_audio_even_after_recovery() {
    use snip_ipc::Reply;
    let dir = scratch_dir("audio-status");
    let path = dir.join("settings.toml");
    let file = |value| {
        format!(
            "[general]\nfirst_run_done = true\n[recording]\nmicrophone = {value}\nsystem_sound = false\n"
        )
    };
    std::fs::write(&path, file("true")).unwrap();
    let mut app = headless_app(&dir);
    assert!(matches!(
        crate::ipc_server::status(&app),
        Reply::Status { audio: None, .. }
    ));
    let refresh = |app: &mut App, choice: Option<bool>| {
        let look = app.settings_reloader().load(None).unwrap();
        app.apply_reloaded_settings(look);
        if let Some(value) = choice {
            app.remember_record_sound(mic(value));
        }
        let Reply::Status { audio, .. } = crate::ipc_server::settings_status(app) else {
            panic!("no status");
        };
        let next = crate::record_flow::tests::next_job_audio(app.settings(), &dir.join("jobs"));
        assert_eq!(audio.map(|a| (a.microphone, a.system_sound)), Some(next));
        audio.unwrap().microphone
    };
    std::fs::write(&path, file("false")).unwrap();
    assert!(!refresh(&mut app, None));
    let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::write(&path, file("true ")).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    assert!(refresh(&mut app, None));
    std::fs::write(&path, file("'off'")).unwrap();
    assert!(refresh(&mut app, None));
    std::fs::write(&path, file("true")).unwrap();
    assert!(refresh(&mut app, None));
    std::fs::write(&path, "[").unwrap();
    app.remember_record_sound(mic(false));
    app.settings_writer.flush();
    std::fs::write(&path, file("true")).unwrap();
    assert!(!refresh(&mut app, None));
    assert!(
        refresh(&mut app, Some(true)),
        "explicit switch back to the saved value"
    );
    app.settings_writer.flush();
    std::fs::write(&path, file("'off'")).unwrap();
    assert!(!refresh(&mut app, Some(false)));
    app.settings_writer.flush();
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("microphone = false")
    );
    drop(app);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_late_clip_check_respects_deletion_and_a_changed_folder() {
    let dir = scratch_dir("clip-check");
    let mut app = headless_app(&dir);
    let clip = dir.join("clip.mp4");
    app.clips.push_back((1, clip.clone()));
    app.settings.recording.folder = dir.to_string_lossy().into_owned();
    app.reveal = Box::new(|_| panic!("revealed a missing clip"));
    app.copy_file = Box::new(|_, _| panic!("copied a missing clip"));
    let answer = |app: &mut App| loop {
        if let Event::Call(f) = app.events.recv_timeout(Duration::from_secs(3)).unwrap() {
            f(app);
            break;
        }
    };
    std::fs::write(&clip, b"clip").unwrap();
    std::fs::remove_file(&clip).unwrap();
    for action in [PreviewAction::Folder, PreviewAction::Copy] {
        app.on_clip_card(1, action);
        assert!(
            app.toasts_said.is_empty(),
            "the check is off the window thread"
        );
        answer(&mut app);
        assert_eq!(app.toasts_said.pop(), Some(crate::record_flow::CLIP_GONE));
    }
    std::fs::write(&clip, b"clip").unwrap();
    app.on_clip_card(1, PreviewAction::Folder);
    app.settings.recording.folder = dir.join("other").to_string_lossy().into_owned();
    answer(&mut app);
    assert_eq!(
        app.toasts_said.pop(),
        Some(crate::record_flow::CLIP_ELSEWHERE)
    );
    drop(app);
    let _ = std::fs::remove_dir_all(dir);
}

/// A temporary clip that ended before this Core heard of its recording is told of, and
/// not copied: something newer may be on the clipboard. One this Core saw recording is.
#[test]
fn a_clip_of_an_earlier_run_is_told_of_and_not_copied() {
    use snip_ipc::{MicState, RecState, StopReason};
    for live in [false, true] {
        let dir = app_test_path("earlier-clip");
        let _ = std::fs::remove_dir_all(&dir);
        // A clip's path has no `..`, as in the real data folder.
        let dir = std::path::absolute(&dir).unwrap();
        let copies = Rc::new(Cell::new(0));
        let copied = Rc::clone(&copies);
        let mut options = Options::headless(Box::new(Values::default()));
        options.copy_file = Box::new(move |_, done| {
            copied.set(copied.get() + 1);
            done(Ok(()));
        });
        let mut app =
            App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
        if live {
            app.on_recording_state(RecState::Recording {
                elapsed_ms: 1000,
                mic: MicState::On,
            });
        }
        let folder = snip_ipc::temporary_recordings_folder(&dir.join("data"));
        app.on_recording_state(RecState::Finished {
            job_id: None,
            path: folder.join("Screen Recording 2026-12-01 101112.mp4"),
            duration_ms: 4000,
            stopped: StopReason::User,
            without_sound: false,
            thumbnail: None,
            opened: false,
        });
        app.run_pending();
        assert_eq!(copies.get(), i32::from(live));
        let (_, note) = app.clip_card().expect("its notice");
        let PreviewNote::ClipSaved { warning, temporary } = note else {
            panic!("another notice");
        };
        assert!(temporary, "nothing says it was saved");
        assert_eq!(warning.is_none(), live);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The clipboard is held by another program as a clip ends: Core goes on (it hears of a
/// lock), and says what became of the clip once the clipboard has answered.
#[test]
fn a_clip_s_slow_copy_never_holds_core_up() {
    for (copied, says) in [
        (true, crate::record_flow::COPIED),
        (false, crate::record_flow::COPY_FAILED_TITLE),
    ] {
        let dir = app_test_path("slow-clip-copy");
        let _ = std::fs::remove_dir_all(&dir);
        let waiting: Rc<RefCell<Option<CopyDone>>> = Rc::default();
        let slow = Rc::clone(&waiting);
        let mut options = Options::headless(Box::new(Values::default()));
        options.copy_file = Box::new(move |_, done| {
            slow.replace(Some(done));
        });
        let mut app =
            App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
        app.show_endings(vec![Ending::Copy {
            path: dir.join("a.mp4"),
            temporary: true,
        }]);
        app.handle_event(Event::CloseOverlay(CloseReason::SessionLocked));
        app.run_pending();
        assert!(app.locked == Some(true) && app.toasts_said.is_empty());
        app.handle_event(Event::Unlocked);

        let done = waiting.take().expect("the copy was asked for");
        std::thread::spawn(move || {
            done(if copied {
                Ok(())
            } else {
                Err(snip_output::ClipError::Busy)
            });
        })
        .join()
        .unwrap();
        assert!(app.toasts_said.is_empty());
        app.run_pending();
        assert_eq!(app.toasts_said, [says]);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A lock, a disconnect, sleep or the display turning off, sent
/// to Core's hidden window, stops a recording under way (kept; a countdown discarded);
/// a display change, unlock, resume, a dimmed display or another power setting do not.
#[test]
fn lock_disconnect_sleep_and_display_off_stop_a_recording() {
    use windows::Win32::System::SystemServices::{
        GUID_ACDC_POWER_SOURCE, GUID_SESSION_DISPLAY_STATUS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{PBT_APMRESUMESUSPEND, SendMessageW};
    /// A POWERBROADCAST_SETTING with its one DWORD of data.
    #[repr(C)]
    struct Setting {
        guid: windows::core::GUID,
        length: u32,
        data: u32,
    }
    let hwnd = create_core_window().unwrap();
    let (tx, events) = mpsc::channel();
    MAILBOX.set(Some(Mailbox {
        tx,
        hwnd: hwnd.0 as isize,
        watch: Watch::default(),
    }));
    let stops = |msg: u32, wp: u32, lp: isize| {
        // SAFETY: this thread's window, never shown; `lp` is 0 or points to a live local.
        unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp as usize)), Some(LPARAM(lp))) };
        let whys: Vec<&str> = events
            .try_iter()
            .filter_map(|e| match e {
                Event::StopRecording(why) => Some(why),
                _ => None,
            })
            .collect();
        assert!(whys.len() < 2, "{whys:?}");
        whys.first().copied()
    };
    let display = |guid, data: u32| {
        let setting = Setting {
            guid,
            length: 4,
            data,
        };
        stops(
            WM_POWERBROADCAST,
            PBT_POWERSETTINGCHANGE,
            (&raw const setting) as isize,
        )
    };
    let session = |event: u32| stops(WM_WTSSESSION_CHANGE, event, 0);
    assert_eq!(session(WTS_SESSION_LOCK), Some("the session locked"));
    for event in [WTS_CONSOLE_DISCONNECT, WTS_REMOTE_DISCONNECT] {
        assert_eq!(session(event), Some("the session was disconnected"));
    }
    assert_eq!(
        stops(WM_POWERBROADCAST, PBT_APMSUSPEND, 0),
        Some("the PC is going to sleep")
    );
    assert_eq!(
        display(GUID_SESSION_DISPLAY_STATUS, 0),
        Some("the display turned off")
    );
    // On, dimmed; another setting; a notice without its setting.
    assert_eq!(display(GUID_SESSION_DISPLAY_STATUS, 1), None);
    assert_eq!(display(GUID_SESSION_DISPLAY_STATUS, 2), None);
    assert_eq!(display(GUID_ACDC_POWER_SOURCE, 0), None);
    assert_eq!(stops(WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE, 0), None);
    // The recording goes on; the helper stops it ("display lost") if its target is gone.
    assert_eq!(stops(WM_DISPLAYCHANGE, 32, 0), None);
    assert_eq!(session(WTS_SESSION_UNLOCK), None);
    assert_eq!(stops(WM_POWERBROADCAST, PBT_APMRESUMESUSPEND, 0), None);
    MAILBOX.set(None);
    // SAFETY: made on this thread above and not used afterwards.
    let _ = unsafe { DestroyWindow(hwnd) };
}

fn app_with_recording_peer(
    dir: &Path,
    tag: &str,
) -> (
    App,
    snip_ipc::Server,
    mpsc::Receiver<snip_ipc::VideoRequest>,
) {
    use snip_ipc::{RecState, VideoReply, VideoRequest};
    let mut options = Options::headless(Box::new(Values::default()));
    options.core_pipe = format!(r"\\.\pipe\snip-core-unit-{}-{tag}", std::process::id());
    let (sent, asked) = mpsc::channel();
    let helper = snip_ipc::Server::listen_as::<snip_ipc::VideoProtocol>(
        &snip_ipc::video_pipe_name(&options.core_pipe),
        move |r| {
            let _ = sent.send(r);
            VideoReply::State {
                state: RecState::Idle,
            }
        },
    )
    .unwrap();
    let app = App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap();
    let wait = Duration::from_secs(5);
    assert_eq!(asked.recv_timeout(wait), Ok(VideoRequest::Report));
    (app, helper, asked)
}

#[test]
fn a_paused_record_link_neither_stops_a_recording_nor_shows_a_toast() {
    use snip_ipc::{MicState, RecState, VideoRequest};
    let dir = app_test_path("link-paused");
    let (mut app, _helper, asked) = app_with_recording_peer(&dir, "paused");
    let wait = Duration::from_secs(5);
    let link = Command::Link(ClipRequest {
        kind: ClipKind::Recording,
        shortcut: Some(snip_settings::Shortcuts::default().record),
        mode: None,
        delay_seconds: 0,
    });
    app.on_command(Command::Pause);
    app.settings.recording.enabled = false;
    app.on_command(link.clone());
    app.settings.recording.enabled = true;
    app.on_recording_state(RecState::Recording {
        elapsed_ms: 1000,
        mic: MicState::On,
    });
    app.on_command(link.clone());
    app.on_trigger(Trigger::Record); // Already queued when Pause released the keys.
    // The helper sees requests in order. Only the link after Resume can stop it.
    app.recorder.send(VideoRequest::Report);
    app.on_command(Command::Resume);
    app.on_command(link);
    let got = [asked.recv_timeout(wait), asked.recv_timeout(wait)];
    app.on_recording_state(RecState::Idle);
    assert_eq!(got, [Ok(VideoRequest::Report), Ok(VideoRequest::Stop)]);
    assert!(app.toasts_said.is_empty());
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Win+Shift+R over an administrator window, through Windows'
/// `ms-screenclip:` link, with recording off says why nothing happens, as a Record
/// request does. Headless: the toast is only asked for.
#[test]
fn a_record_link_with_recording_off_says_recording_is_off() {
    let dir = app_test_path("link-record-off");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("settings.toml"),
        "[recording]
enabled = false
",
    )
    .unwrap();
    let mut app = headless_app(&dir);
    let link = ClipRequest {
        kind: ClipKind::Recording,
        shortcut: Some(snip_settings::Shortcuts::default().record),
        mode: None,
        delay_seconds: 0,
    };
    app.on_link(link, Instant::now());
    assert_eq!(app.toasts_said, [RECORDING_OFF]);
    assert_eq!(app.captures_started(), 0);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn win_shift_r_over_locked_fullscreen_game_starts_quiet_instant_recording() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    let dir = root
        .join("target")
        .join("tmp")
        .join(format!("snip-core-game-rec-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    let videos = dir.join("videos");
    let videos_toml = videos.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
        &path,
        format!("[recording]\nenabled = true\ncountdown = true\nfolder = \"{videos_toml}\"\n"),
    )
    .unwrap();

    let core_pipe = format!(r"\\.\pipe\snip-core-game-rec-{}", std::process::id());
    let (req_tx, requests) = mpsc::channel();
    let req_tx = std::sync::Mutex::new(req_tx);
    let _server = snip_ipc::Server::listen_as::<snip_ipc::VideoProtocol>(
        &snip_ipc::video_pipe_name(&core_pipe),
        move |r| {
            // Core's question as it starts, not a job.
            if r == snip_ipc::VideoRequest::Report {
                return snip_ipc::VideoReply::State {
                    state: snip_ipc::RecState::Idle,
                };
            }
            let _ = req_tx.lock().unwrap().send(r);
            snip_ipc::VideoReply::Ok
        },
    )
    .unwrap();

    let freeze_called = Arc::new(AtomicBool::new(false));
    let freeze_flag = Arc::clone(&freeze_called);
    let exits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let exits_ref = Arc::clone(&exits);
    let options = Options {
        freeze: Box::new(move |_, _, _, _| {
            freeze_flag.store(true, Ordering::SeqCst);
            Err(CaptureError::Unsupported)
        }),
        video: Box::new(move |_| {
            let (tx, rx) = mpsc::channel();
            exits_ref.lock().unwrap().push(tx);
            Ok(crate::video_helper::VideoChild::simulated(rx))
        }),
        core_pipe,
        ..overlay_options()
    };
    let mut app = App::start_with(path, dir.join("data"), options).unwrap();
    app.overlay.as_mut().unwrap().hide_for_tests();
    let game_monitor = Rect {
        left: 0,
        top: 0,
        right: 2560,
        bottom: 1440,
    };
    app.full_screen_check = || FullScreenCheck {
        state: snip_win::NotificationState::RunningD3dFullScreen,
        covers_monitor: true,
        pointer_hidden: true,
        pointer_clipped: true,
        non_game_app: false,
        foreground: Some(0x1234),
        monitor: Some(Rect {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        }),
    };

    // If live foreground moved to null (0) or another app before commit,
    // quiet instant recording MUST fail closed and never start.
    thread_local! {
        static LIVE_FG: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    }
    app.overlay
        .as_mut()
        .unwrap()
        .set_foreground_hooks_for_tests(|| LIVE_FG.get(), |_| true);
    for bad_fg in [0isize, 0x5678] {
        LIVE_FG.set(bad_fg);
        app.on_trigger(Trigger::Record);
        assert!(
            !app.recording(),
            "quiet game recording must fail closed when live foreground is {bad_fg:#x}"
        );
        assert!(
            requests.try_recv().is_err(),
            "no Start request may reach the recorder when live foreground is {bad_fg:#x}"
        );
        assert!(
            !app.overlay.as_ref().unwrap().is_open(),
            "failed quiet game recording must not open the overlay"
        );
    }

    // First Win+Shift+R with confirmed game foreground: skips freeze + overlay, starts
    // quiet instant recording immediately.
    LIVE_FG.set(0x1234);
    app.on_trigger(Trigger::Record);
    assert!(
        !freeze_called.load(Ordering::SeqCst),
        "instant game recording must not freeze the screen"
    );
    assert!(
        !app.overlay.as_ref().unwrap().is_open(),
        "instant game recording must not open the overlay"
    );
    assert!(app.recording());
    let first = requests
        .recv_timeout(Duration::from_secs(5))
        .expect("Start request must reach the helper");
    match first {
        snip_ipc::VideoRequest::Start { job } => {
            assert!(job.quiet_game, "game recording must set quiet_game = true");
            assert!(
                !job.countdown,
                "instant game recording must override countdown to false"
            );
            assert!(!job.from_start_bar);
            assert_eq!(job.bar_reveal_delay_ms, 0);
            assert_eq!(
                job.target,
                snip_ipc::Target::Zone {
                    monitor: game_monitor.into(),
                    rect: game_monitor.into(),
                }
            );
        }
        other => panic!("expected Start job, got {other:?}"),
    }

    // Second Win+Shift+R: toggles Stop cleanly.
    app.on_trigger(Trigger::Record);
    let second = requests
        .recv_timeout(Duration::from_secs(5))
        .expect("Stop request must reach the helper");
    assert_eq!(second, snip_ipc::VideoRequest::Stop);

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn quiet_game_stop_copies_clip_suppresses_notification_and_keeps_copy_failure_warning() {
    struct SpyNotifier {
        shown: Arc<Mutex<Vec<ClipNotice>>>,
    }
    impl Notifier for SpyNotifier {
        fn available(&self) -> bool {
            true
        }
        fn show(&mut self, notice: Notice) {
            if let Some(clip) = notice.clip {
                self.shown.lock().unwrap().push(clip);
            }
        }
        fn withdraw(&mut self, _capture: u64) {}
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    let dir = root
        .join("target")
        .join("tmp")
        .join(format!("snip-core-quiet-stop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    std::fs::write(
        &path,
        "[screenshots]\nnotification = \"windows\"\n[recording]\nenabled = true\nauto_save = false\ngame_mode = true\ngame_hud = \"indicator\"\n",
    )
    .unwrap();

    let copied_paths: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let copy_fail = Arc::new(AtomicBool::new(false));
    let shown: Arc<Mutex<Vec<ClipNotice>>> = Arc::new(Mutex::new(Vec::new()));

    let copied_ref = Arc::clone(&copied_paths);
    let fail_ref = Arc::clone(&copy_fail);
    let shown_ref = Arc::clone(&shown);
    let mut options = Options::headless(Box::new(Values::default()));
    options.system_changes = false;
    options.first_run_page = false;
    options.notifier = Box::new(move |_, _, _, _| {
        Some(Box::new(SpyNotifier {
            shown: Arc::clone(&shown_ref),
        }))
    });
    options.copy_file = Box::new(move |p, done| {
        copied_ref.lock().unwrap().push(p.to_path_buf());
        done(if fail_ref.load(Ordering::SeqCst) {
            Err(snip_output::ClipError::Win(WinError::new("copy failed", 1)))
        } else {
            Ok(())
        });
    });

    let mut app = App::start_with(path, dir.join("data"), options).unwrap();

    let clip = dir.join("data").join("temporary").join("clip-1.mp4");

    // 1. Quiet game stop with auto-save off and successful copy:
    //    clip goes on the clipboard, interactive notification & duplicate toast are suppressed.
    app.show_endings(vec![
        Ending::Copy {
            path: clip.clone(),
            temporary: true,
        },
        Ending::Saved {
            path: clip.clone(),
            thumbnail: None,
            warning: None,
            quiet_game: true,
        },
    ]);
    app.run_pending();
    assert_eq!(*copied_paths.lock().unwrap(), vec![clip.clone()]);
    assert!(
        shown.lock().unwrap().is_empty(),
        "quiet_game success must suppress Windows notification"
    );
    assert!(
        app.clip_card().is_none(),
        "quiet_game success must suppress Corner Preview Card"
    );
    assert!(
        app.toasts_said.is_empty(),
        "quiet_game with GameHud enabled must not emit a duplicate Copied toast"
    );

    // 2. Quiet game stop when clipboard copy FAILS: warning must still be shown.
    copy_fail.store(true, Ordering::SeqCst);
    app.show_endings(vec![
        Ending::Copy {
            path: clip.clone(),
            temporary: true,
        },
        Ending::Saved {
            path: clip.clone(),
            thumbnail: None,
            warning: None,
            quiet_game: true,
        },
    ]);
    app.run_pending();
    let notices = shown.lock().unwrap().clone();
    assert_eq!(notices.len(), 1, "copy failure warning must not be hidden");
    match &notices[0] {
        ClipNotice::Saved { warning, .. } => {
            assert_eq!(
                *warning,
                Some(snip_render::ClipWarning::new(
                    crate::record_flow::COPY_FAILED_TITLE,
                    crate::record_flow::COPY_FAILED,
                ))
            );
        }
        other => panic!("expected ClipNotice::Saved with COPY_FAILED, got {other:?}"),
    }

    // 3. TooShort during quiet game: suppressed when GameHud is on, shown when GameHud is off.
    app.toasts_said.clear();
    app.show_endings(vec![Ending::Toast {
        problem: false,
        text: crate::record_flow::TOO_SHORT,
        quiet_game: true,
    }]);
    assert!(
        app.toasts_said.is_empty(),
        "GameHud already shows TooShort when enabled"
    );
    app.settings.recording.game_hud = snip_settings::GameHudMode::Off;
    app.show_endings(vec![Ending::Toast {
        problem: false,
        text: crate::record_flow::TOO_SHORT,
        quiet_game: true,
    }]);
    assert_eq!(app.toasts_said, [crate::record_flow::TOO_SHORT]);

    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
