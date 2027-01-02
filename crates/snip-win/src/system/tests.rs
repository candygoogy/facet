#[test]
fn a_monitor_without_an_area_does_not_cost_the_others() {
    let monitor = |id, right| Monitor {
        id: MonitorId(id),
        bounds: Rect {
            left: 0,
            top: 0,
            right,
            bottom: 1080,
        },
        scale_percent: 100,
        hdr: false,
    };
    let layout = layout_of(vec![monitor(1, 0), monitor(2, 1920)]).expect("the real monitor");
    assert_eq!(layout.monitors(), [monitor(2, 1920)]);
    assert!(layout_of(vec![monitor(1, 0)]).is_err());
}

/// A thread that has made no call into the window system cannot hold the right to the
/// foreground; one that has can.
#[test]
fn a_thread_uses_windows_from_its_first_call_into_the_window_system() {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{PM_NOREMOVE, PeekMessageW};
    assert!(!uses_windows(0), "never the thread in front");
    let (id_tx, id) = std::sync::mpsc::channel();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (called_tx, called) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        // SAFETY: plain call.
        id_tx.send(unsafe { GetCurrentThreadId() }).unwrap();
        wait.recv().unwrap();
        let mut msg = MSG::default();
        // SAFETY: `msg` is a live local; it gives this thread its message queue.
        let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) };
        called_tx.send(()).unwrap();
        // Kept until it has been looked at.
        let _ = wait.recv();
    });
    let id = id.recv().unwrap();
    assert!(!uses_windows(id), "before its first call");
    go.send(()).unwrap();
    called.recv().unwrap();
    assert!(uses_windows(id), "after it");
    drop(go);
    thread.join().unwrap();
}

/// The right is granted at once and again when the new process can hold it; one that
/// could from the start gets it once, and one that never can keeps the first grant.
#[test]
fn the_right_to_the_foreground_is_granted_again_once_the_process_can_hold_it() {
    use std::cell::Cell;
    use std::time::Duration;
    let run = |ready_at: u32, wait: Duration| {
        let (looks, grants) = (Cell::new(0u32), Cell::new(Vec::new()));
        grant_once_ready(
            || {
                let mut all = grants.take();
                all.push(looks.get());
                grants.set(all);
            },
            || {
                looks.set(looks.get() + 1);
                looks.get() >= ready_at
            },
            wait,
            Duration::ZERO,
        );
        grants.take()
    };
    // Each grant, by how many looks came before it.
    let long = Duration::from_secs(60);
    assert_eq!(run(1, long), [1]);
    assert_eq!(run(4, long), [1, 4]);
    assert_eq!(run(u32::MAX, Duration::ZERO), [1]);
}

use super::*;

#[test]
fn only_plain_addresses_reach_windows() {
    for ok in [
        crate::screenclip::DEFAULT_APPS_PAGE,
        "ms-settings:notifications",
        "https://example.com/a%22b?c=1#d",
        "tel:+390905550142",
        "mailto:anna@example.com",
    ] {
        assert!(address_is_plain(ok), "{ok:?}");
    }
    for bad in [
        "",
        "tel:555\" --a=1",
        "https://example.com/a b",
        "https://example.com/\u{202E}x",
        "https://example.com/é",
        "https://example.com/a|b",
        "https://example.com/a^b",
        "https://example.com/\0",
        "https://example.com/\n",
    ] {
        assert!(!address_is_plain(bad), "{bad:?}");
    }
}

#[test]
fn windows_takes_the_power_throttling_opt_out() {
    // A refusal would mean the structure or its size is wrong.
    opt_out_of_power_throttling().unwrap();
}

#[test]
fn release_timer_resolution_clears_a_process_request_and_is_idempotent() {
    let f = nt_set_timer_resolution().expect("ntdll exports NtSetTimerResolution");
    let mut current = 0u32;
    // Start clean in case a graphics driver already raised this test process's tick.
    let _ = release_timer_resolution();
    // SAFETY: `current` is a live local; `SetResolution = 1` sets this process's request.
    assert_eq!(unsafe { f(5000, 1, &mut current) }, 0);
    assert!(release_timer_resolution());
    assert!(!release_timer_resolution());
}

#[test]
fn recording_paths_use_videos_by_default_and_create_named_folders_only_on_save() {
    let videos = videos_folder().unwrap();
    assert_eq!(
        recordings_path_in(&videos, "").unwrap(),
        videos.join("Screen Recordings")
    );
    // A named folder is used as given, and created if missing.
    let parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/snip-win-recordings");
    let _ = std::fs::remove_dir_all(&parent);
    let named = parent.join("clips");
    let setting = named.to_str().unwrap();
    assert_eq!(recordings_path(setting).unwrap(), named);
    assert!(!parent.exists(), "showing the path must not create it");
    assert_eq!(recordings_folder(setting).unwrap(), named);
    assert!(named.is_dir());
    assert!(recordings_path("clips").is_err());
    assert!(recordings_folder("clips").is_err());
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

/// Exclusive full screen whatever the window, busy only covering its monitor, no other
/// state ever.
#[test]
fn full_screen_apps_by_notification_state() {
    use NotificationState::*;
    for (state, covering, not_covering) in [
        (RunningD3dFullScreen, true, true),
        (Busy, true, false),
        (NotPresent, false, false),
        (PresentationMode, false, false),
        (AcceptsNotifications, false, false),
        (QuietTime, false, false),
        (App, false, false),
        (Other(42), false, false),
        (Unreadable, false, false),
    ] {
        assert_eq!(
            full_screen_from_state(state, true, true),
            covering,
            "{state}"
        );
        assert_eq!(
            full_screen_from_state(state, false, true),
            not_covering,
            "{state}"
        );
        assert!(
            !full_screen_from_state(state, true, false),
            "unverifiable foreground must never report full screen ({state})"
        );
        assert!(
            !full_screen_from_state(state, false, false),
            "unverifiable foreground must never report full screen ({state})"
        );
    }
}

#[test]
fn full_screen_game_includes_game_lobbies_and_rts_but_excludes_browsers() {
    let m = rect(0, 0, 2560, 1440);
    // Valorant lobby or RTS/MOBA: QUNS_BUSY covering monitor, visible cursor, game exe.
    let lobby = FullScreenCheck {
        state: NotificationState::Busy,
        covers_monitor: true,
        pointer_hidden: false,
        pointer_clipped: false,
        non_game_app: false,
        foreground: Some(0x1234),
        monitor: Some(m),
    };
    assert!(lobby.is_full_screen_game());
    // F11 browser: QUNS_BUSY covering monitor, but non_game_app = true.
    let browser = FullScreenCheck {
        non_game_app: true,
        ..lobby
    };
    assert!(browser.is_full_screen_app());
    assert!(!browser.is_full_screen_game());
    // Exclusive D3D full-screen is always a game regardless of exe flag.
    let d3d = FullScreenCheck {
        state: NotificationState::RunningD3dFullScreen,
        covers_monitor: false,
        non_game_app: true,
        ..lobby
    };
    assert!(d3d.is_full_screen_game());
    // Non-covering window is never a full-screen game.
    let windowed = FullScreenCheck {
        covers_monitor: false,
        ..lobby
    };
    assert!(!windowed.is_full_screen_game());

    let is_non_game_exe =
        |path: &str| is_non_game_exe_utf16(&path.encode_utf16().collect::<Vec<_>>());
    assert!(is_non_game_exe(
        r"C:\Program Files\Google\Chrome\Application\CHROME.EXE"
    ));
    assert!(!is_non_game_exe(
        r"D:\SteamLibrary\steamapps\common\Deadlock\game\bin\win64\project8.exe"
    ));
}

#[test]
fn only_a_small_nonempty_clip_traps_the_pointer() {
    let monitor = rect(0, 0, 3840, 2160);
    assert!(clip_traps_pointer(rect(1920, 1080, 1921, 1081), monitor));
    assert!(clip_traps_pointer(rect(0, 0, 1919, 1079), monitor));
    assert!(!clip_traps_pointer(rect(0, 0, 1920, 1), monitor));
    assert!(!clip_traps_pointer(rect(0, 0, 1, 1080), monitor));
    assert!(clip_traps_pointer(
        rect(928, 508, 992, 572),
        rect(0, 0, 1920, 1080)
    ));
    let secondary = rect(2560, 0, 6400, 2160);
    assert!(!clip_traps_pointer(secondary, secondary));
    assert!(!clip_traps_pointer(rect(0, 0, 7680, 2160), monitor));
    assert!(!clip_traps_pointer(rect(0, 0, 0, 0), monitor));
    assert!(!clip_traps_pointer(rect(100, 100, 50, 50), monitor));
}

#[test]
fn covering_means_reaching_every_edge_of_the_monitor() {
    let m = rect(2560, 0, 4480, 1080);
    assert!(covers(m, m));
    // Invisible resize borders reach past the monitor.
    assert!(covers(rect(2552, -8, 4488, 1088), m));
    // Maximised: the taskbar's strip is left out.
    assert!(!covers(rect(2552, -8, 4488, 1040), m));
    assert!(!covers(rect(0, 0, 2560, 1440), m));
}

#[test]
fn wide_eq_ignore_ascii_case_matches_nul_terminated_desktop_names() {
    let w = |s: &str| {
        s.encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>()
    };
    assert!(wide_eq_ignore_ascii_case(&w("Default"), b"Default"));
    assert!(wide_eq_ignore_ascii_case(&w("default"), b"Default"));
    assert!(wide_eq_ignore_ascii_case(&w("DEFAULT"), b"Default"));
    assert!(!wide_eq_ignore_ascii_case(&w("Winlogon"), b"Default"));
    assert!(!wide_eq_ignore_ascii_case(&w("Default2"), b"Default"));
    assert!(!wide_eq_ignore_ascii_case(&w("Def"), b"Default"));
    assert!(!wide_eq_ignore_ascii_case(&[0x0144, 0], b"D"));
}

#[test]
fn invalidate_monitors_if_changed_handles_display_dpi_and_work_area() {
    let before = MONITORS_EPOCH.load(Ordering::Acquire);
    assert!(invalidate_monitors_if_changed(WM_DISPLAYCHANGE, 0));
    let after_display = MONITORS_EPOCH.load(Ordering::Acquire);
    assert!(after_display > before);

    assert!(invalidate_monitors_if_changed(WM_DPICHANGED, 0));
    let after_dpi = MONITORS_EPOCH.load(Ordering::Acquire);
    assert!(after_dpi > after_display);

    assert!(invalidate_monitors_if_changed(
        WM_SETTINGCHANGE,
        SPI_SETWORKAREA.0 as usize
    ));
    let after_work = MONITORS_EPOCH.load(Ordering::Acquire);
    assert!(after_work > after_dpi);

    assert!(!invalidate_monitors_if_changed(WM_SETTINGCHANGE, 0));
    assert!(!invalidate_monitors_if_changed(0, 0));
    assert_eq!(MONITORS_EPOCH.load(Ordering::Acquire), after_work);
}

const OVERLAY: isize = 0x1001;
const GAME: isize = 0x2002;
const OTHER: isize = 0x3003;

fn foreground_request(token: ForegroundToken, wparam: usize) -> ForegroundRequest {
    ForegroundRequest {
        hwnd: OVERLAY,
        msg: 0x8000,
        wparam,
        expected_foreground: GAME,
        token,
        reply: ForegroundReplySlot::new(),
        restore_revoke: None,
        over_game: true,
    }
}

#[derive(PartialEq, Eq)]
enum ForegroundStep {
    Attach,
    Backoff(usize),
}

struct MockForegroundOps<F> {
    foreground: isize,
    visible: bool,
    set_results: Vec<bool>,
    attach_calls: usize,
    detach_calls: usize,
    set_calls: usize,
    sleeps: usize,
    on_step: F,
}

impl<F: FnMut(&mut isize, &mut bool, ForegroundStep)> MockForegroundOps<F> {
    fn new(foreground: isize, set_results: Vec<bool>, on_step: F) -> Self {
        Self {
            foreground,
            visible: true,
            set_results,
            attach_calls: 0,
            detach_calls: 0,
            set_calls: 0,
            sleeps: 0,
            on_step,
        }
    }
}

impl<F: FnMut(&mut isize, &mut bool, ForegroundStep)> ForegroundOps for MockForegroundOps<F> {
    fn get_foreground(&mut self) -> isize {
        self.foreground
    }

    fn is_window_visible(&mut self, _hwnd: isize) -> bool {
        self.visible
    }

    fn window_thread(&mut self, hwnd: isize) -> u32 {
        if hwnd == 0 { 0 } else { 42 }
    }

    fn current_thread(&self) -> u32 {
        99
    }

    fn attach_thread_input(&mut self, _from: u32, _to: u32, attach: bool) -> bool {
        if attach {
            self.attach_calls += 1;
            (self.on_step)(
                &mut self.foreground,
                &mut self.visible,
                ForegroundStep::Attach,
            );
        } else {
            self.detach_calls += 1;
        }
        true
    }

    fn set_foreground(&mut self, hwnd: isize) -> bool {
        self.set_calls += 1;
        let ok = self
            .set_results
            .get(self.set_calls - 1)
            .copied()
            .unwrap_or(false);
        if ok {
            self.foreground = hwnd;
        }
        ok
    }

    fn sleep(&mut self, _d: std::time::Duration) {
        self.sleeps += 1;
        (self.on_step)(
            &mut self.foreground,
            &mut self.visible,
            ForegroundStep::Backoff(self.sleeps),
        );
    }
}

/// A foreign foreground observed at either step must survive in the reply and prevent restore.
#[track_caller]
fn switch_to_other(gate: &ForegroundGate, wparam: usize, when: ForegroundStep) {
    let revoke = RestoreRevoke::new();
    let req = ForegroundRequest {
        restore_revoke: Some(revoke.clone()),
        ..foreground_request(gate.next_token(), wparam)
    };
    let (results, attempts) = match when {
        ForegroundStep::Attach => (vec![true], 0),
        ForegroundStep::Backoff(_) => (vec![false, true], 1),
    };
    let mut ops = MockForegroundOps::new(GAME, results, |fg, _, step| {
        if step == when {
            *fg = OTHER;
        }
    });
    let outcome = run_foreground_helper_job(&req, &mut ops);
    assert_eq!(ops.attach_calls, 1);
    assert_eq!(ops.detach_calls, 1);
    assert_eq!(ops.set_calls, attempts, "must never switch back from OTHER");
    assert_eq!(ops.foreground, OTHER);
    assert!(!outcome.set);
    assert!(outcome.post);
    assert!(
        revoke.is_revoked(),
        "the switch must revoke session restore"
    );
    assert_eq!(
        req.reply.load(),
        Some(ForegroundReply {
            set: false,
            observed: [GAME, OTHER].into(),
        }),
        "the reply must include both observed windows"
    );
}

#[test]
fn foreground_helper_rechecks_after_attach_and_always_detaches() {
    // Token cancelled while AttachThreadInput is in flight: never switch, always detach.
    let gate = ForegroundGate::new();
    let req = foreground_request(gate.next_token(), 1);
    let mut ops = MockForegroundOps::new(GAME, vec![true], |_, _, step| {
        if step == ForegroundStep::Attach {
            gate.cancel();
        }
    });
    let outcome = run_foreground_helper_job(&req, &mut ops);
    assert_eq!(ops.attach_calls, 1);
    assert_eq!(ops.detach_calls, 1, "must always detach after abort");
    assert_eq!(
        ops.set_calls, 0,
        "cancelling inside AttachThreadInput must never call SetForegroundWindow"
    );
    assert_eq!(ops.foreground, GAME);
    assert!(!outcome.set);
    assert!(!outcome.post);

    switch_to_other(&ForegroundGate::new(), 2, ForegroundStep::Attach);

    // Target hides inside AttachThreadInput: never switch, always detach.
    let gate = ForegroundGate::new();
    let req = foreground_request(gate.next_token(), 3);
    let mut ops = MockForegroundOps::new(GAME, vec![true], |_, vis, step| {
        if step == ForegroundStep::Attach {
            *vis = false;
        }
    });
    let outcome = run_foreground_helper_job(&req, &mut ops);
    assert_eq!(ops.attach_calls, 1);
    assert_eq!(ops.detach_calls, 1);
    assert_eq!(
        ops.set_calls, 0,
        "hidden target during attach must abort before SetForegroundWindow"
    );
    assert!(!outcome.set);
}

#[test]
fn restore_foreground_helper_respects_cancellation_and_ownership() {
    use std::time::{Duration, Instant};

    struct MockRestoreOps {
        foreground: isize,
        set_calls: usize,
        now: Instant,
    }

    impl RestoreOps for MockRestoreOps {
        fn get_foreground(&mut self) -> isize {
            self.foreground
        }

        fn is_window_restorable(&mut self, _hwnd: isize) -> bool {
            true
        }

        fn set_foreground(&mut self, hwnd: isize) -> bool {
            self.set_calls += 1;
            self.foreground = hwnd;
            true
        }

        fn now(&self) -> Instant {
            self.now
        }
    }

    let t0 = Instant::now();
    let deadline = Some(t0 + Duration::from_millis(80));
    let restore_ops = |foreground| MockRestoreOps {
        foreground,
        set_calls: 0,
        now: t0,
    };
    let make_req = |allow_none_until, token, restore_revoke| RestoreForegroundRequest {
        target: GAME,
        expected_ours: vec![OVERLAY],
        allow_none_until,
        take_generation: 1,
        notify_hwnd: 0,
        msg: 0,
        wparam: 0,
        token,
        reply: RestoreReplySlot::new(),
        restore_revoke,
    };

    // 1. Live token while our overlay still holds foreground -> restores GAME.
    let gate = ForegroundGate::new();
    let req = make_req(None, gate.next_token(), RestoreRevoke::new());
    let mut ops = restore_ops(OVERLAY);
    assert!(run_restore_foreground_job(&req, &mut ops));
    assert_eq!(ops.set_calls, 1);
    assert_eq!(ops.foreground, GAME);
    assert_eq!(
        req.reply.load(),
        Some(RestoreReply {
            restored: true,
            observed: [OVERLAY].into(),
        })
    );

    // 2. Cancelled token (new acquisition or success) -> never steals focus back to GAME.
    let token = gate.next_token();
    gate.cancel();
    let req = make_req(deadline, token, RestoreRevoke::new());
    let mut ops = restore_ops(OVERLAY);
    assert!(!run_restore_foreground_job(&req, &mut ops));
    assert_eq!(ops.set_calls, 0);

    // 3. Another app already holds foreground -> never steals focus from OTHER, records
    //    OTHER in `reply.observed`, and permanently revokes `restore_revoke` so even a
    //    subsequent live null-allowance restore for the same session cannot fire.
    let session_revoke = RestoreRevoke::new();
    let req = make_req(deadline, gate.next_token(), session_revoke.clone());
    let mut ops = restore_ops(OTHER);
    assert!(!run_restore_foreground_job(&req, &mut ops));
    assert_eq!(ops.set_calls, 0);
    assert_eq!(ops.foreground, OTHER);
    assert_eq!(
        req.reply.load(),
        Some(RestoreReply {
            restored: false,
            observed: [OTHER].into(),
        })
    );
    assert!(session_revoke.is_revoked());
    let follow_up_null = make_req(deadline, gate.next_token(), session_revoke);
    ops.foreground = 0;
    ops.now = t0 + Duration::from_millis(20);
    assert!(
        !run_restore_foreground_job(&follow_up_null, &mut ops),
        "worker foreign observation must permanently revoke null-allowance restore"
    );
    assert_eq!(ops.set_calls, 0);

    // 4. Null foreground (0) is allowed ONLY within the bounded `allow_none_until` window:
    //    disallowed when None, disallowed once expired, allowed before expiry.
    let req_disallow = make_req(None, gate.next_token(), RestoreRevoke::new());
    let mut ops = restore_ops(0);
    assert!(!run_restore_foreground_job(&req_disallow, &mut ops));
    assert_eq!(ops.set_calls, 0);

    let req_expired = make_req(deadline, gate.next_token(), RestoreRevoke::new());
    ops.now = t0 + Duration::from_millis(81);
    assert!(
        !run_restore_foreground_job(&req_expired, &mut ops),
        "expired allow_none deadline must not steal an ambiguous later null foreground"
    );
    assert_eq!(ops.set_calls, 0);

    let req_within = make_req(deadline, gate.next_token(), RestoreRevoke::new());
    ops.now = t0 + Duration::from_millis(40);
    assert!(run_restore_foreground_job(&req_within, &mut ops));
    assert_eq!(ops.set_calls, 1);
    assert_eq!(ops.foreground, GAME);
}

#[test]
fn desktop_foreground_helper_is_single_shot_without_backoff_or_reply_lock() {
    const DESKTOP_A: isize = 0x2002;
    const DESKTOP_B: isize = 0x3003;

    // 1. Desktop request (`over_game: false`) performs a single-shot switch without
    //    expected_foreground abort, retries, sleeps, or reply-slot writes.
    let gate = ForegroundGate::new();
    let req = ForegroundRequest {
        expected_foreground: DESKTOP_A,
        over_game: false,
        ..foreground_request(gate.next_token(), 1)
    };
    let mut ops = MockForegroundOps::new(DESKTOP_B, vec![true], |_, _, _| {});
    let outcome = run_foreground_helper_job(&req, &mut ops);
    assert!(outcome.set);
    assert!(outcome.post);
    assert_eq!(ops.attach_calls, 1);
    assert_eq!(ops.detach_calls, 1);
    assert_eq!(ops.set_calls, 1);
    assert_eq!(ops.sleeps, 0, "desktop helper must never sleep or retry");
    assert!(
        !req.reply.is_ready(),
        "desktop helper must skip reply-slot locking"
    );

    // 2. Cancelled or hidden desktop request is still fenced cleanly.
    let cancelled = gate.next_token();
    gate.cancel();
    let req_cancelled = ForegroundRequest {
        expected_foreground: DESKTOP_A,
        over_game: false,
        ..foreground_request(cancelled, 2)
    };
    let mut ops = MockForegroundOps::new(DESKTOP_B, vec![true], |_, _, _| {});
    let outcome = run_foreground_helper_job(&req_cancelled, &mut ops);
    assert!(!outcome.set);
    assert!(!outcome.post);
    assert_eq!(ops.set_calls, 0);
}

#[test]
fn foreground_helper_pool_moves_new_jobs_off_stalled_worker_and_reclaims_on_unblock() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    struct StallableTakeOps {
        stall_gate: Arc<(Mutex<(bool, bool)>, Condvar)>,
        fg: Arc<std::sync::atomic::AtomicIsize>,
        entered_tx: Mutex<Option<mpsc::Sender<()>>>,
        stall_once: Arc<AtomicBool>,
    }

    impl TestForegroundOps for StallableTakeOps {
        fn get_foreground(&mut self) -> isize {
            self.fg.load(Ordering::SeqCst)
        }
        fn is_window_visible(&mut self, _hwnd: isize) -> bool {
            true
        }
        fn window_thread(&mut self, hwnd: isize) -> u32 {
            if hwnd == 0 { 0 } else { 42 }
        }
        fn current_thread(&self) -> u32 {
            99
        }
        fn attach_thread_input(&mut self, _from: u32, _to: u32, attach: bool) -> bool {
            if attach && self.stall_once.swap(false, Ordering::SeqCst) {
                if let Some(tx) = crate::lock(&self.entered_tx).take() {
                    let _ = tx.send(());
                }
                let (lock, cv) = &*self.stall_gate;
                let mut g = crate::lock(lock);
                g.0 = true;
                while !g.1 {
                    g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
                }
            }
            true
        }
        fn set_foreground(&mut self, hwnd: isize) -> bool {
            self.fg.store(hwnd, Ordering::SeqCst);
            true
        }
        fn sleep(&mut self, _d: Duration) {}
    }

    struct DummyRestoreOps;
    impl TestRestoreOps for DummyRestoreOps {
        fn get_foreground(&mut self) -> isize {
            OVERLAY
        }
        fn is_window_restorable(&mut self, _hwnd: isize) -> bool {
            true
        }
        fn set_foreground(&mut self, _hwnd: isize) -> bool {
            true
        }
        fn now(&self) -> Instant {
            Instant::now()
        }
    }

    let stall_gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
    let fg = Arc::new(std::sync::atomic::AtomicIsize::new(GAME));
    let stall_once = Arc::new(AtomicBool::new(true));
    let (entered_tx, entered_rx) = mpsc::channel();
    let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
    let (posted_tx, posted_rx) = mpsc::channel();
    let posted_tx = Arc::new(Mutex::new(posted_tx));

    let helper = TestForegroundHelper::new(
        Duration::from_millis(250),
        2,
        {
            let stall_gate = Arc::clone(&stall_gate);
            let fg = Arc::clone(&fg);
            let entered_tx = Arc::clone(&entered_tx);
            let stall_once = Arc::clone(&stall_once);
            move || StallableTakeOps {
                stall_gate: Arc::clone(&stall_gate),
                fg: Arc::clone(&fg),
                entered_tx: Mutex::new(crate::lock(&entered_tx).take()),
                stall_once: Arc::clone(&stall_once),
            }
        },
        || DummyRestoreOps,
        move |hwnd, msg, wparam, set| {
            let _ = crate::lock(&posted_tx).send((hwnd, msg, wparam, set));
        },
    );

    // 1. Job 1 (game) stalls inside AttachThreadInput on worker epoch 1.
    let gate1 = ForegroundGate::new();
    let req1 = ForegroundRequest {
        msg: 0x8001,
        ..foreground_request(gate1.next_token(), 1)
    };
    assert!(helper.enqueue_take(req1));
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker 1 entered stalled OS call");
    assert_eq!(helper.active_epoch(), 1);
    assert_eq!(helper.retired_workers(), 0);

    // 2. Cancel job 1; enqueue desktop job 2 -> must move to fresh worker epoch 2 and
    //    complete immediately while worker 1 is still blocked.
    gate1.cancel();
    let gate2 = ForegroundGate::new();
    let req2 = ForegroundRequest {
        msg: 0x8001,
        over_game: false,
        ..foreground_request(gate2.next_token(), 2)
    };
    assert!(helper.enqueue_take(req2));
    let post2 = posted_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("desktop job 2 must not queue behind stalled worker 1");
    assert_eq!(post2, (OVERLAY, 0x8001, 2, true));
    assert_eq!(helper.active_epoch(), 2);
    assert_eq!(helper.retired_workers(), 1);

    // 3. Next game job 3 reuses healthy worker epoch 2 immediately (no extra worker).
    fg.store(GAME, Ordering::SeqCst);
    let gate3 = ForegroundGate::new();
    let req3 = ForegroundRequest {
        msg: 0x8001,
        ..foreground_request(gate3.next_token(), 3)
    };
    assert!(helper.enqueue_take(req3));
    let post3 = posted_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("game job 3 must complete on fresh worker 2 while worker 1 stays blocked");
    assert_eq!(post3, (OVERLAY, 0x8001, 3, true));
    assert_eq!(helper.active_epoch(), 2);
    assert_eq!(helper.retired_workers(), 1);

    // 4. Live-token stall past stall_timeout also triggers fresh-worker replacement, and
    //    once `max_retired` (2) is reached, enqueue refuses cleanly rather than spawning
    //    unbounded threads.
    let stall_gate2 = Arc::new((Mutex::new((false, false)), Condvar::new()));
    let stall_once2 = Arc::new(AtomicBool::new(true));
    let (entered2_tx, entered2_rx) = mpsc::channel();
    let entered2_tx = Arc::new(Mutex::new(Some(entered2_tx)));
    let (posted2_tx, posted2_rx) = mpsc::channel();
    let posted2_tx = Arc::new(Mutex::new(posted2_tx));
    let helper2 = TestForegroundHelper::new(
        Duration::from_millis(25),
        1,
        {
            let stall_gate2 = Arc::clone(&stall_gate2);
            let fg = Arc::clone(&fg);
            let entered2_tx = Arc::clone(&entered2_tx);
            let stall_once2 = Arc::clone(&stall_once2);
            move || StallableTakeOps {
                stall_gate: Arc::clone(&stall_gate2),
                fg: Arc::clone(&fg),
                entered_tx: Mutex::new(crate::lock(&entered2_tx).take()),
                stall_once: Arc::clone(&stall_once2),
            }
        },
        || DummyRestoreOps,
        move |hwnd, msg, wparam, set| {
            let _ = crate::lock(&posted2_tx).send((hwnd, msg, wparam, set));
        },
    );
    fg.store(GAME, Ordering::SeqCst);
    let live_gate = ForegroundGate::new();
    assert!(helper2.enqueue_take(ForegroundRequest {
        msg: 0x8002,
        ..foreground_request(live_gate.next_token(), 10)
    }));
    entered2_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker entered live stall");
    std::thread::sleep(Duration::from_millis(35));
    // Live job 10 hung past 25 ms -> desktop job 11 moves to epoch 2!
    let next_gate = ForegroundGate::new();
    assert!(helper2.enqueue_take(ForegroundRequest {
        msg: 0x8002,
        over_game: false,
        ..foreground_request(next_gate.next_token(), 11)
    }));
    assert_eq!(
        posted2_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        (OVERLAY, 0x8002, 11, true)
    );
    assert_eq!(helper2.active_epoch(), 2);
    assert_eq!(helper2.retired_workers(), 1);
    // Unblock both retired workers and verify retired_workers drops back to 0.
    for g in [&stall_gate, &stall_gate2] {
        let (lock, cv) = &**g;
        let mut st = crate::lock(lock);
        st.1 = true;
        cv.notify_all();
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while (helper.retired_workers() != 0 || helper2.retired_workers() != 0)
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        helper.retired_workers(),
        0,
        "retired stalled worker must exit and release its slot once OS call returns"
    );
    assert_eq!(
        helper2.retired_workers(),
        0,
        "live-stalled retired worker must exit and release its slot once OS call returns"
    );
}
