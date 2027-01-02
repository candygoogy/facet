use super::*;

/// A zoom past a power of two makes no stroke again while it moves; once it settles,
/// frames follow that make a few each until all are made for the new zoom.
#[test]
fn strokes_are_made_for_a_new_zoom_a_few_a_frame_once_it_settles() {
    let e = animated_editor_with_text(false);
    let (mine, at) = {
        let mut s = e.state.borrow_mut();
        for k in 0..30 {
            let points = (0..100)
                .map(|i| PointF {
                    x: 500.0 + i as f32,
                    y: 300.0 + k as f32 * 5.0 + 6.0 * (i as f32 * 0.1).sin(),
                })
                .collect::<Vec<_>>();
            s.markup
                .doc
                .add(snip_draw::Object::Stroke(snip_draw::Stroke {
                    points: points.into(),
                    color: snip_draw::Color {
                        r: 255,
                        g: 0,
                        b: 0,
                        a: 255,
                    },
                    width: 4.0,
                    highlighter: false,
                }));
        }
        s.whole = true;
        s.paint_now().unwrap();
        s.show = true;
        let c = s.canvas();
        let mut at = POINT {
            x: (c.left + c.right) / 2,
            y: (c.top + c.bottom) / 2,
        };
        // SAFETY: our own window; `at` is a live local.
        let _ = unsafe { ClientToScreen(s.hwnd, &mut at) };
        (s.target.as_ref().and_then(Target::frame_waitable), at)
    };
    let made = |e: &Editor| {
        let s = e.state.borrow();
        s.target.as_ref().unwrap().ink_chunk_counts().0
    };
    let mut before = made(&e);
    assert_eq!(before, 30);
    // What was made since the last call.
    let mut more = |e: &Editor| {
        let now = made(e);
        now - std::mem::replace(&mut before, now)
    };
    let ctrl_notch = (120 << 16) | 0x8;
    for k in 0.. {
        assert!(k < 12, "no power of two passed");
        send(&e, WM_MOUSEWHEEL, ctrl_notch, Point { x: at.x, y: at.y });
        e.on_frame(mine);
        assert_eq!(more(&e), 0, "notch {k}");
        if e.state.borrow().ink_stands_in {
            break;
        }
    }
    let mut settle = |e: &Editor| {
        for k in 0.. {
            let n = more(e);
            assert!(n <= INK_ONCE_SETTLED, "settled frame {k} made {n}");
            if !e.state.borrow().ink_stands_in {
                break;
            }
            assert!(k < 30, "never done");
            e.on_frame(mine);
        }
    };
    let due = e.state.borrow().wheel_until;
    e.state.borrow_mut().frame_clock = Some(due);
    send(&e, WM_TIMER, WHEEL_TIMER, Point { x: 0, y: 0 });
    e.state.borrow_mut().frame_clock = None;
    settle(&e);
    assert_eq!(made(&e), 60, "each stroke once for each of the two scales");
    // The slider's step: no timer follows it.
    {
        let mut s = e.state.borrow_mut();
        let c = s.canvas();
        let middle = PointF {
            x: c.width() as f32 / 2.0,
            y: c.height() as f32 / 2.0,
        };
        s.zoom_by(8, middle);
        s.parts.push(c);
        s.paint_now().unwrap();
        assert!(s.ink_stands_in);
    }
    settle(&e);
    // All of it exact: a whole frame has nothing left to make.
    let all = made(&e);
    assert!(all > 60);
    let mut s = e.state.borrow_mut();
    s.whole = true;
    s.paint_now().unwrap();
    s.show = false;
    assert_eq!(s.target.as_ref().unwrap().ink_chunk_counts().0, all);
}

/// A tall picture opens fitted to the width with its first frame painted before the window
/// shows, as any picture does, not left to the messages of its showing.
#[test]
fn a_picture_opened_at_its_width_is_painted_before_the_window_shows() {
    let e = editor_with_text(Arc::new(Bitmap::new(Size { w: 128, h: 30_000 })));
    let s = e.state.borrow();
    assert!(!s.fitted, "opened at its width");
    assert_eq!(s.presented, None, "the whole window, not parts of it");
    assert_eq!(s.image.as_ref().unwrap().tiles_made(), 1);
}

#[test]
fn a_failed_target_can_recover_without_a_display_signal() {
    let e = animated_editor_with_text(true);
    let mut s = e.state.borrow_mut();
    let now = Instant::now();
    s.frame_clock = Some(now);
    // The shared renderer is back, but creating this window's target failed.
    s.renderer.simulate_device_lost();
    s.renderer.recover_if_lost().unwrap();
    let generation = s.renderer.generation();
    s.target = None;
    s.image = None;
    s.deferred = true;
    s.recovery_failed(true);
    let (after, failed) = s.recover_after.unwrap();
    assert_eq!(failed, generation);
    assert!(after > now && !s.deferred);
    drop(s);
    e.follow_device();
    let mut s = e.state.borrow_mut();
    assert!(s.target.is_none(), "Core just saw this editor's reset");
    s.schedule();
    assert!(s.target.is_none(), "no retry on every mouse move");
    s.frame_clock = Some(after);
    s.schedule();
    assert!(s.recover_after.is_none());
    assert!(s.target.is_some() && s.image.is_some());
    assert_eq!(s.built_on, generation);
    assert_eq!(s.renderer.generation(), generation);
    assert!(!s.whole, "paint the frame without a display signal");
}

#[test]
fn a_device_lost_again_while_recovering_gives_the_frame_up_after_one_retry() {
    // Recovery paints once, never recursing into itself.
    snip_win::set_dpi_awareness().unwrap();
    let picture = Arc::new(Bitmap::new(Size { w: 200, h: 100 }));
    let e = Editor::open_with(
        picture,
        None,
        EditorOptions {
            show: false,
            auto_copy: false,
            ..EditorOptions::default()
        },
    )
    .unwrap();
    let mut s = e.state.borrow_mut();
    s.lose_paints = (3, 0);
    s.whole = true;
    s.paint_logged(false);
    assert_eq!(s.lose_paints, (1, 2), "(losses left, paints tried)");
}

#[test]
fn editor_only_rechecks_a_null_foreground_for_a_newly_detected_game() {
    use EditorForegroundDecision::{HelperThread, Skip};
    let game = HelperThread { game_hwnd: 17 };
    for (before, live, expected) in [(None, 17, game), (None, 31, Skip), (Some(17), 17, Skip)] {
        let decision = decide_editor_foreground(42, before, 0, || Some(17), || live);
        assert_eq!(decision, expected);
    }
}

/// Over a full-screen game, the editor uses the foreground helper, checks ownership
/// before taking focus and cancels pending work on close.
#[test]
fn editor_over_full_screen_game_uses_helper_and_cancels_on_close() {
    const GAME: isize = 0x2001;
    const OTHER: isize = 0x2002;
    thread_local! {
        static IS_FS: Cell<bool> = const { Cell::new(false) };
        static FG: Cell<isize> = const { Cell::new(0) };
        static GAME_RETURNS_ON_SHOW: Cell<bool> = const { Cell::new(false) };
        static FG_LEAVES_IN_RAISE: Cell<bool> = const { Cell::new(false) };
        static BRING_SHOWN_CALLS: Cell<usize> = const { Cell::new(0) };
        static SYNC_SET_FG_CALLS: Cell<usize> = const { Cell::new(0) };
        static FOCUS_CALLS: Cell<usize> = const { Cell::new(0) };
        static CLIP_FREED: Cell<usize> = const { Cell::new(0) };
        static HELPER_REQS: RefCell<Vec<ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    let hooks = EditorForegroundHooks {
        full_screen_app: || IS_FS.get().then_some(GAME),
        foreground: || FG.get(),
        show_window: |_, _| {
            if GAME_RETURNS_ON_SHOW.get() {
                IS_FS.set(true);
                FG.set(GAME);
            }
        },
        is_iconic: |_| false,
        is_visible: |_| true,
        set_foreground: |_| {
            SYNC_SET_FG_CALLS.set(SYNC_SET_FG_CALLS.get() + 1);
            true
        },
        set_focus: |_| FOCUS_CALLS.set(FOCUS_CALLS.get() + 1),
        free_clip: || CLIP_FREED.set(CLIP_FREED.get() + 1),
        bring_shown: |_| {
            BRING_SHOWN_CALLS.set(BRING_SHOWN_CALLS.get() + 1);
            snip_win::front::Shown {
                before: "mock".into(),
                front: snip_win::ForegroundTry {
                    attach_tried: true,
                    attached: true,
                    set: true,
                    ours: true,
                },
                raise: None,
            }
        },
        raise_shown: |_| {
            if FG_LEAVES_IN_RAISE.get() {
                FG.set(OTHER);
            }
            snip_win::front::Raise {
                covered_before: Vec::new(),
                raised: true,
                covered_after: Vec::new(),
            }
        },
        take_foreground_on_helper: |req| {
            HELPER_REQS.with(|q| q.borrow_mut().push(req));
            true
        },
        describe_window: |_| "SDL_app deadlock.exe".into(),
    };
    let reset = || {
        IS_FS.set(false);
        FG.set(0);
        GAME_RETURNS_ON_SHOW.set(false);
        FG_LEAVES_IN_RAISE.set(false);
        BRING_SHOWN_CALLS.set(0);
        SYNC_SET_FG_CALLS.set(0);
        FOCUS_CALLS.set(0);
        CLIP_FREED.set(0);
        HELPER_REQS.with(|q| q.borrow_mut().clear());
    };
    snip_win::set_dpi_awareness().unwrap();
    let make_opts = || EditorOptions {
        show: true,
        auto_copy: false,
        ..EditorOptions::default()
    };

    // 1. Game already in front before ShowWindow -> helper queued, no bring_shown, close cancels token.
    reset();
    IS_FS.set(true);
    FG.set(GAME);
    let e1 = Editor::open_with_hooks(
        Arc::new(Bitmap::new(Size { w: 200, h: 100 })),
        None,
        make_opts(),
        hooks,
        &|| true,
    )
    .unwrap();
    assert_eq!(
        BRING_SHOWN_CALLS.get(),
        0,
        "must never call sync bring_shown over game"
    );
    let req1 = HELPER_REQS
        .with(|q| q.borrow_mut().pop())
        .expect("Editor::open_with over game must queue helper");
    assert_eq!(req1.expected_foreground, GAME);
    assert!(req1.token.is_live());
    e1.state.borrow_mut().close_now();
    assert!(
        !req1.token.is_live(),
        "closing the editor must cancel any in-flight foreground helper token"
    );

    // 2. Game returns AFTER pre-show check (during ShowWindow) -> re-validated after show, helper queued, no bring_shown.
    reset();
    IS_FS.set(false);
    FG.set(OTHER);
    GAME_RETURNS_ON_SHOW.set(true);
    let e2 = Editor::open_with_hooks(
        Arc::new(Bitmap::new(Size { w: 200, h: 100 })),
        None,
        make_opts(),
        hooks,
        &|| true,
    )
    .unwrap();
    assert_eq!(
        BRING_SHOWN_CALLS.get(),
        0,
        "game returning between pre-show check and bring_shown must not run sync bring_shown"
    );
    let req2 = HELPER_REQS
        .with(|q| q.borrow_mut().pop())
        .expect("post-show game detection must route to helper");
    assert_eq!(req2.expected_foreground, GAME);

    // 3. `on_foreground_done` rechecks foreground ownership AFTER `raise_shown`'s window walks.
    FG.set(req2.hwnd);
    FG_LEAVES_IN_RAISE.set(true);
    e2.state.borrow_mut().on_foreground_done(req2.wparam, true);
    assert_eq!(
        CLIP_FREED.get(),
        0,
        "clip must NOT be released if foreground left during raise_shown's window walks"
    );
    assert_eq!(FOCUS_CALLS.get(), 0);

    // When foreground stays ours after raise_shown, clip and focus proceed.
    FG_LEAVES_IN_RAISE.set(false);
    assert!(
        e2.state
            .borrow_mut()
            .queue_foreground_on_helper(GAME, "game".into())
    );
    let req3 = HELPER_REQS.with(|q| q.borrow_mut().pop()).unwrap();
    FG.set(req3.hwnd);
    e2.state.borrow_mut().on_foreground_done(req3.wparam, true);
    assert_eq!(CLIP_FREED.get(), 1);
    assert_eq!(FOCUS_CALLS.get(), 1);

    // 4. Unsaved editor `ask_close` over a full-screen game routes through helper, never sync SetForegroundWindow.
    e2.mark_modified_for_tests();
    assert!(e2.is_modified());
    IS_FS.set(true);
    FG.set(GAME);
    SYNC_SET_FG_CALLS.set(0);
    HELPER_REQS.with(|q| q.borrow_mut().clear());
    let closed = e2.ask_close();
    assert!(!closed, "unsaved editor stays open showing the prompt");
    assert!(e2.asking());
    assert_eq!(
        SYNC_SET_FG_CALLS.get(),
        0,
        "ask_close over a full-screen game must never call synchronous SetForegroundWindow"
    );
    let req4 = HELPER_REQS
        .with(|q| q.borrow_mut().pop())
        .expect("ask_close over game must queue foreground switch on helper");
    assert_eq!(req4.expected_foreground, GAME);
    e2.state.borrow_mut().close_now();
}

/// Switching apps during show prevents takeover. A stale helper reply must leave
/// a newer request intact.
#[test]
fn editor_skips_foreign_switch_during_show_and_ignores_stale_generation_reply() {
    let events = crate::logging::events(check_foreign_switch_and_stale_reply);
    for action in ["show", "ask_close"] {
        let message = format!("during {action}; skipping takeover");
        let fields = events
            .lines()
            .find_map(|line| line.split_once(&message))
            .expect("foreign switch logged")
            .1;
        assert!(
            !fields.contains("21845") && !fields.contains("26214"),
            "{fields}"
        );
    }
}

fn check_foreign_switch_and_stale_reply() {
    const GAME: isize = 0x5555;
    const FOREIGN: isize = 0x6666;
    thread_local! {
        static IS_FS: Cell<bool> = const { Cell::new(false) };
        static FG: Cell<isize> = const { Cell::new(0) };
        static SWITCH_TO_FOREIGN_ON_SHOW: Cell<bool> = const { Cell::new(false) };
        static BRING_SHOWN_CALLS: Cell<usize> = const { Cell::new(0) };
        static SYNC_SET_FG_CALLS: Cell<usize> = const { Cell::new(0) };
        static CLIP_FREED: Cell<usize> = const { Cell::new(0) };
        static FOCUS_CALLS: Cell<usize> = const { Cell::new(0) };
        static HELPER_REQS: RefCell<Vec<snip_win::ForegroundRequest>> = const { RefCell::new(Vec::new()) };
    }
    let reset = || {
        IS_FS.set(false);
        FG.set(0);
        SWITCH_TO_FOREIGN_ON_SHOW.set(false);
        BRING_SHOWN_CALLS.set(0);
        SYNC_SET_FG_CALLS.set(0);
        CLIP_FREED.set(0);
        FOCUS_CALLS.set(0);
        HELPER_REQS.with(|q| q.borrow_mut().clear());
    };
    let hooks = EditorForegroundHooks {
        full_screen_app: || IS_FS.get().then_some(GAME),
        foreground: || FG.get(),
        show_window: |_, _| {
            if SWITCH_TO_FOREIGN_ON_SHOW.get() {
                IS_FS.set(false);
                FG.set(FOREIGN);
            }
        },
        is_iconic: |_| true,
        set_foreground: |_| {
            SYNC_SET_FG_CALLS.set(SYNC_SET_FG_CALLS.get() + 1);
            true
        },
        bring_shown: |hwnd| {
            BRING_SHOWN_CALLS.set(BRING_SHOWN_CALLS.get() + 1);
            FG.set(hwnd);
            snip_win::front::Shown {
                front: snip_win::ForegroundTry {
                    ours: true,
                    attach_tried: false,
                    attached: false,
                    set: true,
                },
                before: "foreign".into(),
                raise: None,
            }
        },
        raise_shown: |_| snip_win::front::Raise {
            raised: true,
            covered_before: Vec::new(),
            covered_after: Vec::new(),
        },
        is_visible: |_| true,
        set_focus: |_| FOCUS_CALLS.set(FOCUS_CALLS.get() + 1),
        free_clip: || CLIP_FREED.set(CLIP_FREED.get() + 1),
        describe_window: |h| format!("hwnd={h:#x}"),
        take_foreground_on_helper: |req| {
            HELPER_REQS.with(|q| q.borrow_mut().push(req));
            true
        },
    };
    let make_opts = || EditorOptions {
        show: true,
        ..EditorOptions::default()
    };

    // 1. Game was in front before ShowWindow; foreign app took over during ShowWindow.
    reset();
    IS_FS.set(true);
    FG.set(GAME);
    SWITCH_TO_FOREIGN_ON_SHOW.set(true);
    let e = Editor::open_with_hooks(
        Arc::new(Bitmap::new(Size { w: 200, h: 100 })),
        None,
        make_opts(),
        hooks,
        &|| true,
    )
    .unwrap();
    assert!(
        HELPER_REQS.with(|q| q.borrow().is_empty()),
        "must not queue helper takeover against a foreign app after Alt+Tab during ShowWindow"
    );
    assert_eq!(
        BRING_SHOWN_CALLS.get(),
        0,
        "must not call sync bring_shown against a foreign app after Alt+Tab during ShowWindow"
    );

    // 2. Same foreign switch during ask_close's SW_RESTORE must skip takeover too.
    e.mark_modified_for_tests();
    IS_FS.set(true);
    FG.set(GAME);
    SWITCH_TO_FOREIGN_ON_SHOW.set(true);
    let closed = e.ask_close();
    assert!(!closed);
    assert!(
        HELPER_REQS.with(|q| q.borrow().is_empty()),
        "ask_close must not queue helper takeover against a foreign app"
    );
    assert_eq!(
        SYNC_SET_FG_CALLS.get(),
        0,
        "ask_close must not call sync SetForegroundWindow against a foreign app"
    );

    // 3. Stale helper reply (older generation) must not discard a newer pending acquisition.
    SWITCH_TO_FOREIGN_ON_SHOW.set(false);
    IS_FS.set(true);
    FG.set(GAME);
    assert!(
        e.state
            .borrow_mut()
            .queue_foreground_on_helper(GAME, "prior".into())
    );
    let prior = HELPER_REQS.with(|q| q.borrow_mut().pop()).unwrap();
    let _ = e.ask_close();
    let current = HELPER_REQS
        .with(|q| q.borrow_mut().pop())
        .expect("ask_close over game queues a newer helper generation");
    assert_ne!(prior.wparam, current.wparam);

    // Deliver the stale reply first: must be ignored without dropping `current`.
    e.state.borrow_mut().on_foreground_done(prior.wparam, true);
    assert!(
        HELPER_REQS.with(|q| q.borrow().is_empty()),
        "stale reply retried"
    );
    assert_eq!(CLIP_FREED.get(), 0);
    assert_eq!(FOCUS_CALLS.get(), 0);

    // Now deliver the current reply with our editor in front: must focus and free clip.
    FG.set(current.hwnd);
    e.state
        .borrow_mut()
        .on_foreground_done(current.wparam, true);
    assert_eq!(
        CLIP_FREED.get(),
        1,
        "stale reply must not discard the current editor acquisition's clip release"
    );
    assert_eq!(
        FOCUS_CALLS.get(),
        1,
        "stale reply must not discard the current editor acquisition's focus"
    );

    // 4. The helper aborts on FOREIGN during backoff. Even if GAME
    // returns before `on_foreground_done`, the editor reads `req.reply` and aborts without
    // retrying, focusing, or freeing clip.
    struct BackoffForeignOps {
        reads: std::collections::VecDeque<isize>,
    }
    impl snip_win::TestForegroundOps for BackoffForeignOps {
        fn get_foreground(&mut self) -> isize {
            self.reads.pop_front().unwrap_or(FOREIGN)
        }
        fn is_window_visible(&mut self, _hwnd: isize) -> bool {
            true
        }
        fn window_thread(&mut self, _hwnd: isize) -> u32 {
            200
        }
        fn current_thread(&self) -> u32 {
            100
        }
        fn attach_thread_input(&mut self, _from: u32, _to: u32, _attach: bool) -> bool {
            true
        }
        fn set_foreground(&mut self, _hwnd: isize) -> bool {
            false
        }
        fn sleep(&mut self, _d: std::time::Duration) {}
    }
    HELPER_REQS.with(|q| q.borrow_mut().clear());
    CLIP_FREED.set(0);
    FOCUS_CALLS.set(0);
    FG.set(GAME);
    assert!(
        e.state
            .borrow_mut()
            .queue_foreground_on_helper(GAME, "backoff-foreign".into())
    );
    let req = HELPER_REQS
        .with(|q| q.borrow_mut().pop())
        .expect("editor queued helper request");
    // Pre-check sees GAME, attach fails/returns false, backoff sees FOREIGN -> worker aborts
    // and records FOREIGN in `req.reply`.
    let mut ops = BackoffForeignOps {
        reads: std::collections::VecDeque::from([GAME, GAME, GAME, FOREIGN]),
    };
    let (set, post) = snip_win::run_foreground_helper_for_test(&req, &mut ops);
    assert!(!set);
    assert!(post, "worker must still post reply on foreign abort");
    assert_eq!(req.reply.load().unwrap().observed, [GAME, FOREIGN]);
    // Game returns before the UI processes `on_foreground_done`: editor must NOT retry.
    FG.set(GAME);
    e.state.borrow_mut().on_foreground_done(req.wparam, set);
    assert!(
        HELPER_REQS.with(|q| q.borrow().is_empty()),
        "editor must not retry after worker observed foreign switch during backoff"
    );
    assert_eq!(CLIP_FREED.get(), 0);
    assert_eq!(FOCUS_CALLS.get(), 0);

    e.state.borrow_mut().close_now();
}

fn trace_dir(tag: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn flushed_trace(e: &Editor, file: &Path) -> String {
    if let Some(trace) = e.state.borrow_mut().trace.as_mut() {
        trace.flush();
    }
    std::fs::read_to_string(file).unwrap()
}

fn trace_rows(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.starts_with("window,"))
        .map(|l| l.split(',').collect())
}

// Advance the pacer's clock by hand so the timing is independent of test speed.
fn pacer_now(e: &Editor) -> Instant {
    e.state.borrow().pacer_clock.unwrap()
}

/// Starts the pacer's clock, moved by hand from then on, at a frame just presented. Else
/// the last present would be the window's first paint, on the real clock: on a slow run
/// the pacer takes the time since for an idle gap and asks the real compositor whether
/// VRR still runs.
fn start_pacer(s: &mut State) -> Instant {
    let now = Instant::now();
    s.pacer_clock = Some(now);
    s.pacer.note_present(now);
    now
}

fn advance_pacer(e: &Editor, ms: u64) {
    let mut s = e.state.borrow_mut();
    s.pacer_clock = s.pacer_clock.map(|t| t + Duration::from_millis(ms));
}

fn paced_frame(e: &Editor, signal: HANDLE) {
    e.on_frame_timed(Some(signal), pacer_now(e), None);
}

fn paint_if_waiting(e: &Editor) {
    if let Some(h) = e.frame_waits() {
        paced_frame(e, h);
    }
}

/// When the editor runs over a stretched VRR display, input-driven changed frames after a
/// gap past `1.25 * nominal_period` present immediately (`sync_interval = 0`), while fast
/// moves inside that window defer cleanly to `frame_waitable` (`sync_interval = 1`),
/// fixed-rate desktops stay untouched, `WM_DISPLAYCHANGE` clears VRR, and idle leaves zero
/// pending waits.
#[test]
fn editor_vrr_pacing_uses_rate_limited_immediate_presents_without_idle_wakeups() {
    let dir = trace_dir("snip-core-editor-vrr");
    let file = dir.join("editor-vrr.csv");

    let e = animated_editor_with_text(false);
    let freq = vblank_guard::qpc_freq();
    let p240 = Duration::from_nanos(4_166_667);
    let p60_ticks = (freq as f64 / 60.0).round() as i64;
    let waitable = {
        let mut s = e.state.borrow_mut();
        s.pacer.set_nominal_for_test(Some(p240));
        start_pacer(&mut s);
        s.trace = Some(EditorTrace::for_path_for_test(file.clone(), freq, 11));
        s.paint_now().unwrap();
        s.show = true;
        // Two 60 Hz VRR swap-chain samples for the two stretched waits below.
        s.stretch_samples.push_back((
            Some(snip_render::SwapSample {
                present_count: 1,
                present_refresh_count: 100,
                sync_refresh_count: 100,
                sync_qpc: 1_000_000,
            }),
            None,
        ));
        s.stretch_samples.push_back((
            Some(snip_render::SwapSample {
                present_count: 2,
                present_refresh_count: 101,
                sync_refresh_count: 101,
                sync_qpc: 1_000_000 + p60_ticks,
            }),
            None,
        ));
        s.target.as_ref().and_then(Target::frame_waitable).unwrap()
    };
    click(&e, ControlId::Pen);
    if e.frame_waits().is_some() {
        paced_frame(&e, waitable);
    }
    assert!(
        !e.state.borrow().pacer.is_vrr_active(),
        "ordinary clicks stay fixed-rate"
    );

    let a = over(&e, 40.0, 40.0);
    let b = over(&e, 80.0, 50.0);
    let c = over(&e, 120.0, 60.0);
    let d = over(&e, 160.0, 70.0);
    let f_pt = over(&e, 190.0, 75.0);
    send(&e, WM_LBUTTONDOWN, MK_LBUTTON, a);
    if e.frame_waits().is_some() {
        paced_frame(&e, waitable);
    }
    // Two consecutive stretched waits (> 1.35 * 4.167 ms) confirm VRR via the 60 Hz samples.
    send(&e, WM_MOUSEMOVE, MK_LBUTTON, b);
    advance_pacer(&e, 8);
    paced_frame(&e, waitable);
    send(&e, WM_MOUSEMOVE, MK_LBUTTON, c);
    advance_pacer(&e, 8);
    paced_frame(&e, waitable);
    assert!(e.state.borrow().pacer.is_vrr_active(), "VRR confirmed");

    // Move immediately inside the 7.3 ms VRR drag interval coalesces onto the lazy
    // drag cooldown timer (sync_interval = 0) instead of interleaving frame_waitable
    // (sync_interval = 1).
    send(&e, WM_MOUSEMOVE, MK_LBUTTON, d);
    let cd_h = e
        .frame_waits()
        .expect("coalesced fast VRR move arms cooldown timer");
    assert_ne!(
        cd_h, waitable,
        "fast move inside VRR drag interval must not interleave frame_waitable"
    );
    let cd_due = e.state.borrow().pacer.cooldown_deadline().unwrap();
    e.state.borrow_mut().pacer_clock = Some(cd_due);
    e.on_frame_timed(Some(cd_h), cd_due, None);
    assert!(e.frame_waits().is_none(), "cooldown cleared after paint");

    // Move past the 7.3 ms gap presents immediately with sync_interval = 0.
    advance_pacer(&e, 9);
    send(&e, WM_MOUSEMOVE, MK_LBUTTON, f_pt);
    assert!(
        e.frame_waits().is_none(),
        "move past VRR drag interval presented immediately"
    );
    send(&e, WM_LBUTTONUP, 0, f_pt);
    paint_if_waiting(&e);
    assert!(e.frame_waits().is_none(), "no idle waits once stroke ends");

    // WM_DISPLAYCHANGE clears VRR mode cleanly.
    send(&e, WM_DISPLAYCHANGE, 0, Point { x: 0, y: 0 });
    assert!(
        !e.state.borrow().pacer.is_vrr_active(),
        "display change resets VRR state"
    );

    let text = std::fs::read_to_string(&file).unwrap();
    let rows: Vec<_> = trace_rows(&text).collect();
    let input_sync0 = rows
        .iter()
        .any(|r| r.get(3).copied() == Some("input") && r.get(11).copied() == Some("0"));
    let signal_sync0 = rows
        .iter()
        .any(|r| r.get(3).copied() == Some("signal") && r.get(11).copied() == Some("0"));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        input_sync0,
        "expected input-triggered immediate present (sync_interval=0) past 1.25x gap"
    );
    assert!(
        !signal_sync0,
        "signal wakes must stay sync_interval=1 under VRR"
    );
}

#[track_caller]
fn seed_vrr(s: &mut State, now: Instant, freq: i64, hz: f64) {
    let stretched = (freq as f64 / hz).round() as u64;
    assert!(s.pacer.observe_stretch(
        now,
        None,
        Some(compositor_stats::DetailedCounts {
            frame: 10,
            presents: 10,
            refreshes: 10,
            vblank_duration: stretched,
            presented_time: 1_000_000,
        }),
        freq,
    ));
}

/// Under confirmed VRR, continuous animations (such as zoom glide) must pace on the swap
/// chain's `frame_waitable` with `sync_interval = 1` rather than spinning a cooldown timer
/// at 240 Hz with `sync_interval = 0` (which drops >55% of frames when DWM is capped by an
/// unoccluded VRR game), while holding `anim_boost` until settled.
#[test]
fn editor_vrr_animations_stay_waitable_and_never_spin_sync0() {
    let dir = trace_dir("snip-ed-vrr-anim");
    let file = dir.join("trace.csv");
    let e = animated_editor_with_text(true);
    let freq = vblank_guard::qpc_freq();
    let waitable = {
        let mut s = e.state.borrow_mut();
        s.pacer
            .set_nominal_for_test(Some(Duration::from_nanos(4_166_667)));
        let now = start_pacer(&mut s);
        s.frame_clock = Some(now);
        s.trace = Some(EditorTrace::for_path_for_test(file.clone(), freq, 12));
        s.paint_now().unwrap();
        s.show = true;
        seed_vrr(&mut s, now, freq, 60.0);
        s.target.as_ref().and_then(Target::frame_waitable).unwrap()
    };
    // Trigger zoom glide (Ctrl+=): the next frame is a continuous animation tick.
    press_with(
        &e,
        windows::Win32::UI::Input::KeyboardAndMouse::VK_OEM_PLUS,
        &[VK_CONTROL],
        false,
        false,
    );
    let h = e.frame_waits().expect("zoom glide waits for next frame");
    assert_eq!(
        h, waitable,
        "VRR animations must pace on frame_waitable, not a 240 Hz cooldown timer"
    );
    // Step one animation frame and settle.
    {
        let mut s = e.state.borrow_mut();
        let now = s.frame_clock.unwrap();
        if let Some(g) = &mut s.zoom_glide {
            g.since = now - Duration::from_secs(1);
        }
        s.zoom_chip_motion = Appearing::new(snip_render::TIP, false, |_, _| true);
    }
    e.on_frame(Some(h));
    assert!(
        e.frame_waits().is_none(),
        "zero idle wakeups once animation settles"
    );
    assert!(
        e.state.borrow().anim_boost.is_none(),
        "anim_boost must drop once the VRR animation settles"
    );
    let text = flushed_trace(&e, &file);
    let _ = std::fs::remove_dir_all(&dir);
    let anim_syncs: Vec<&str> = trace_rows(&text)
        .filter(|r| r.get(3).copied() != Some("input") && r.get(3).copied() != Some("direct"))
        .filter_map(|r| r.get(11).copied())
        .collect();
    assert!(
        !anim_syncs.is_empty() && anim_syncs.iter().all(|&s| s == "1"),
        "non-input animation wakes must use sync_interval=1; got {anim_syncs:?}"
    );
}
