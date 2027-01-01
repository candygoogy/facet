use super::*;

fn expected_children() -> Vec<Rect> {
    let mut want = vec![
        at(10, 10, 100, 30),
        at(10, 50, 200, 24),
        at(380, 280, 20, 20),
        at(220, 100, 150, 100),
        at(230, 110, 60, 40),
        at(340, 180, 30, 20),
    ];
    want.sort_by_key(|r| (r.left, r.top));
    want
}

/// Answers this thread's window messages until `f` has a value.
fn pump_until<T>(mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let mut msg = MSG::default();
        // SAFETY: this thread's own message queue.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "no answer");
        // SAFETY: waits for this thread's next message, at most 5 ms (a sleep would hold
        // every message a UI Automation proxy sends for a timer tick).
        unsafe { MsgWaitForMultipleObjects(None, false, 5, QS_ALLINPUT) };
    }
}

#[test]
fn zones_child_windows_and_ui_automation_parts_of_a_test_window() {
    snip_win::set_dpi_awareness().unwrap();
    let window = TestWindow::new();
    let bounds = at(0, 0, 400, 300);

    let children = child_zones_in(window.hwnd, bounds);
    let mut got: Vec<Rect> = children.iter().map(|z| z.rect).collect();
    got.sort_by_key(|r| (r.left, r.top));
    assert_eq!(got, expected_children());
    assert!(children.iter().all(|z| z.kind == ZoneKind::Child));

    // One UI Automation snapshot from a thread of its own, while this thread answers the
    // controls' messages. The first one loads Windows' proxies and may miss the deadline.
    let id = window.hwnd.0 as usize;
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        snip_win::with_mta(|| {
            let client = crate::uia::Client::new().unwrap();
            let hwnd = HWND(id as *mut core::ffi::c_void);
            let mut runs = Vec::new();
            for _ in 0..3 {
                let parts = client.snapshot(
                    hwnd,
                    bounds,
                    &[],
                    100,
                    View::Controls,
                    Instant::now() + crate::uia::DEADLINE,
                );
                runs.push(parts.ok().map(|s| s.parts));
            }
            let _ = tx.send(runs);
        });
    });
    let runs = pump_until(|| rx.try_recv().ok());
    let parts = runs
        .into_iter()
        .flatten()
        .next_back()
        .expect("a snapshot within the deadline");
    let rects: Vec<Rect> = parts.iter().map(|z| z.rect).collect();
    for want in [
        at(10, 10, 100, 30),
        at(10, 50, 200, 24),
        at(230, 110, 60, 40),
        at(340, 180, 30, 20),
    ] {
        assert!(rects.contains(&want), "{want:?} not in {rects:?}");
    }
    assert!(
        !rects.contains(&at(340, 180, 60, 40)),
        "button overflowing its parent panel must be clipped to the panel"
    );
    assert!(rects.iter().all(|r| r.intersect(&bounds) == Some(*r)));
}

#[test]
fn blocked_popup_cannot_delay_either_list_or_wake() {
    for cancel in [false, true] {
        let (mut source, _jobs, done, requests) = source_without_workers();
        let start = Instant::now();
        let session = source.session.clone();
        let busy = source.popup_busy.clone();
        let (send, popups) = channel();
        let (entered, started) = channel();
        let (release, blocked) = channel();
        let (notifier, wakes) = channel();
        let outer = rect(50, 50, 450, 350);
        let inner = rect(70, 70, 430, 330);
        let p = Point { x: 55, y: 55 };
        let wait = Duration::from_secs(3);
        let list_thread = std::thread::spawn({
            let session = session.clone();
            let done = done.clone();
            move || {
                let mut first = true;
                list_worker(requests, &done, &session, &send, || {
                    let hug = std::mem::take(&mut first).then(|| crate::Hug {
                        asked: vec![(7, outer)],
                        cards: vec![],
                    });
                    let list = if hug.is_some() {
                        vec![WindowInfo {
                            id: 7,
                            bounds: outer,
                            title: "PRIVATE_SENTINEL".into(),
                        }]
                    } else {
                        Vec::new()
                    };
                    (list, hug, true, WindowFrames::new())
                });
            }
        });
        let reader = std::thread::spawn(move || {
            popup_worker(popups, &done, &session, &busy, |_, _| {
                entered.send(()).unwrap();
                let _ = blocked.recv();
                crate::Hugged(vec![(7, inner)])
            });
        });
        source.windows_ahead();
        started.recv_timeout(wait).unwrap();
        source.begin_session(Arc::new(move || {
            let _ = notifier.send(());
        }));
        assert_eq!(listed_ids(&source), Some(vec![7]));
        assert!(source.card_pending_at(p));
        assert!(!source.card_pending_at(Point { x: 5, y: 5 }));
        let report = source.report(start, Instant::now());
        assert_eq!(report.phase, "accepted");
        assert!(report.popup_start.is_some() && report.popup_end.is_none());
        assert!(!report.to_string().contains("PRIVATE_SENTINEL"));
        if cancel {
            let wake = source.wake.clone().unwrap();
            source.end_session();
            source.begin_session(wake);
            source.request_windows();
            wakes
                .recv_timeout(wait)
                .expect("next wake before releasing old read");
            assert!(source.poll());
            let report = source.report(start, Instant::now());
            assert!(report.old_active);
            assert_eq!(report.windows, Some(0));
            assert_eq!(report.phase, "accepted");
            release.send(()).unwrap();
        } else {
            release.send(()).unwrap();
            wakes.recv_timeout(wait).unwrap();
            assert!(source.poll());
            assert!(!source.card_pending_at(p));
            assert_eq!(source.windows().unwrap()[0].bounds, inner);
            assert_eq!(source.report(start, Instant::now()).narrowed, Some(1));
        }
        drop(source);
        list_thread.join().unwrap();
        reader.join().unwrap();
    }
}

/// The window list a worker made for `job`: one window, `id`.
fn listed(job: &ListRequest, id: u64) -> Done {
    Done {
        session: job.session,
        id: 0,
        window: Rect::default(),
        stage: Stage::Windows,
        outcome: Outcome::Windows(
            vec![WindowInfo {
                id,
                bounds: rect(0, 0, 400, 300),
                title: String::new(),
            }],
            Vec::new(),
            Vec::new(),
        ),
        panel_native: None,
    }
}

fn listed_ids(source: &ZoneSource) -> Option<Vec<u64>> {
    source
        .windows()
        .map(|list| list.iter().map(|w| w.id).collect())
}

#[test]
fn windows_listed_at_the_key_press_are_the_session_s_from_its_start() {
    for poll in [false, true] {
        let (mut source, children, done, jobs) = source_without_workers();
        // An earlier session's list is not this one's.
        source.begin_session(Arc::new(|| {}));
        source.request_windows();
        done.send(listed(&jobs.try_recv().unwrap(), 1)).unwrap();
        assert!(source.poll());
        source.end_session();

        source.windows_ahead();
        assert_eq!(listed_ids(&source), None, "the last session's list is gone");
        let job = jobs.try_recv().expect("asked at the key press");
        assert!(job.progress.requested.get().is_some());
        // The worker lists (window 7, a menu) while the screen is frozen, before the
        // overlay shows.
        done.send(listed(&job, 7)).unwrap();
        if poll {
            assert!(source.poll());
        }
        source.begin_session(Arc::new(|| {}));
        assert_eq!(
            listed_ids(&source),
            Some(vec![7]),
            "polled before session: {poll}"
        );
        // Not listed again once the overlay is up, when the menu has closed.
        source.request_windows();
        assert!(jobs.try_recv().is_err());
        // A request works in that session: its job is the session's.
        source.request(7, rect(0, 0, 400, 300));
        assert_eq!(children.try_recv().unwrap().session, job.session);
    }
}

#[test]
fn a_late_window_list_needs_only_a_wake_after_the_worker_sends_it() {
    let (mut source, _children, done, jobs) = source_without_workers();
    source.windows_ahead();
    let early = jobs.try_recv().unwrap();
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&wakes);
    source.begin_session(Arc::new(move || {
        count.fetch_add(1, Ordering::Relaxed);
    }));
    assert_eq!(listed_ids(&source), None);
    source.request_windows();
    source.request_windows();
    assert!(jobs.try_recv().is_err());
    assert!(early.publish(&done, listed(&early, 7).outcome));
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    done.send(listed(&early, 8)).unwrap();
    assert!(source.poll());
    assert_eq!(listed_ids(&source), Some(vec![7]));
}

/// A key press whose capture never opens an overlay (an instant game recording, a
/// failed freeze) leaves its list to no later session, even one that asks for none.
#[test]
fn a_window_list_asked_ahead_and_dropped_reaches_no_later_session() {
    let (mut source, _children, done, jobs) = source_without_workers();
    source.windows_ahead();
    let stale = jobs.try_recv().unwrap();
    source.drop_ahead();
    done.send(listed(&stale, 1)).unwrap();
    source.begin_session(Arc::new(|| {}));
    assert_eq!(
        listed_ids(&source),
        None,
        "the dropped list is not this session's"
    );
    source.request_windows();
    let job = jobs
        .try_recv()
        .expect("the session lists the windows itself");
    assert!(job.progress.requested.get().is_some());
    assert_ne!(job.session, stale.session);
}

/// A key press that opens no overlay leaves nothing behind, and one during an open
/// session changes nothing.
#[test]
fn a_window_list_asked_ahead_never_reaches_another_session() {
    let (mut source, children, done, jobs) = source_without_workers();
    // Asked, then no overlay; asked again for the capture that does open.
    source.windows_ahead();
    let stale = jobs.try_recv().unwrap();
    source.windows_ahead();
    let fresh = jobs.try_recv().unwrap();
    assert_ne!(stale.session, fresh.session);
    done.send(listed(&stale, 1)).unwrap();
    done.send(listed(&fresh, 2)).unwrap();
    source.begin_session(Arc::new(|| {}));
    assert_eq!(listed_ids(&source), Some(vec![2]));
    // During the session: nothing is asked, and its jobs stay valid.
    source.windows_ahead();
    assert!(jobs.try_recv().is_err());
    source.request(2, rect(0, 0, 400, 300));
    assert_eq!(children.try_recv().unwrap().session, fresh.session);
    // The next session without a key press's list starts empty and asks as before.
    source.end_session();
    source.begin_session(Arc::new(|| {}));
    assert_eq!(listed_ids(&source), None);
    source.request_windows();
    let job = jobs.try_recv().unwrap();
    assert_ne!(job.session, fresh.session);
    done.send(listed(&job, 3)).unwrap();
    assert!(source.poll());
    assert_eq!(listed_ids(&source), Some(vec![3]));
}

/// The idle trim frees the last session's trees, and leaves an open session's alone.
#[test]
fn zone_trees_go_on_the_idle_trim_but_not_during_a_session() {
    let (mut source, _children_jobs, _done_tx, _parts_jobs) = source_with_parts();
    source.begin_session(Arc::new(|| {}));
    let a = rect(0, 0, 400, 300);
    source.request(1, a);
    source.trim_idle();
    assert!(source.get(1).is_some(), "kept while the session is open");
    source.end_session();
    source.trim_idle();
    assert!(source.get(1).is_none(), "freed by the idle trim");
    assert_eq!(source.cache.capacity(), 0, "its memory given back");
}

#[test]
fn zone_source_gives_the_window_at_once_then_its_child_windows_and_no_parts_of_its_own() {
    snip_win::set_dpi_awareness().unwrap();
    let window = TestWindow::new();
    let bounds = at(0, 0, 400, 300);
    let id = window.hwnd.0 as usize as u64;
    let mut source = ZoneSource::start().unwrap();
    let wakes = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&wakes);
    source.begin_session(Arc::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
    }));
    assert!(source.get(id).is_none());
    source.request(id, bounds);
    assert_eq!(
        source.get(id).map(ZoneTree::len),
        Some(1),
        "the window at once"
    );
    pump_until(|| {
        source.poll();
        (!source.pending(id)).then_some(())
    });
    let tree = source.get(id).unwrap();
    let chain = tree.chain(Point {
        x: X + 240,
        y: Y + 115,
    });
    let rects: Vec<Rect> = chain.iter().map(|z| z.rect).collect();
    assert_eq!(
        rects,
        vec![bounds, at(220, 100, 150, 100), at(230, 110, 60, 40)]
    );
    // Facet's own windows get no UI Automation parts.
    assert!(chain.iter().all(|z| z.kind != ZoneKind::Part));
    assert!(wakes.load(Ordering::Relaxed) >= 1);

    // The top-level windows, listed on the worker, once a session.
    source.request_windows();
    pump_until(|| {
        source.poll();
        source.windows().map(<[WindowInfo]>::len)
    });

    // Gone by the next session.
    source.end_session();
    source.begin_session(Arc::new(|| {}));
    assert!(source.get(id).is_none());
    assert!(source.windows().is_none());
}
