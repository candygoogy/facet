use super::*;

#[test]
fn a_missing_client_is_retried_only_on_the_first_job_each_session() {
    let window = rect(0, 0, 1000, 800);
    let session = AtomicU64::new(1);
    let (tx, rx) = channel();
    let (done, results) = channel();
    let session_ref = &session;
    std::thread::scope(move |scope| {
        let worker = scope.spawn(move || {
            let mut env = FakePartsEnv {
                client_failures: Some(1),
                ..FakePartsEnv::new(|_: &mut Instant, _, _, _| Some(Vec::new()))
            };
            parts_worker_with(&mut env, &rx, &done, session_ref);
        });
        for (id, current) in [(1, 1), (2, 1), (3, 2)] {
            session_ref.store(current, Ordering::Relaxed);
            let mut job = test_parts_job(id, window, false);
            job.session = current;
            tx.send(job).unwrap();
            let result = results.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(matches!(result.outcome, Outcome::Tree(_)), current == 2);
        }
        drop(tx);
        worker.join().unwrap();
    });
}

#[test]
fn chromium_page_timeout_keeps_the_host_fallback_for_the_toolbar() {
    let w = rect(0, 0, 1000, 800);
    let page = Point { x: 400, y: 220 };
    let toolbar = Point { x: 150, y: 50 };
    let button = |rect| Zone {
        rect,
        kind: ZoneKind::Part,
        control: 50_000,
        depth: 1,
        raw_depth: 0,
    };
    let top = button(rect(100, 30, 220, 80));
    let inner = button(rect(300, 180, 680, 260));
    for exhausted in [false, true] {
        for prefetch in [true, false] {
            let (mut source, children, done, rx) = source_with_parts();
            source.begin_session(Arc::new(|| {}));
            let session = source.session.clone();
            if prefetch {
                source.prefetch(1, w);
                source.prefetch(3, w);
            } else {
                source.request_at(1, w, page);
            }
            source.prefetch(4, w);
            let mut calls = Vec::new();
            let mut env = FakePartsEnv {
                chromium: Some(1),
                failure: ReadError::TimedOut,
                renderers: HashMap::from([(1, vec![(hwnd_of(2), rect(0, 100, 1000, 800))])]),
                ..FakePartsEnv::new(|clock: &mut Instant, hwnd: HWND, _, deadline| {
                    match hwnd.0 as usize {
                        2 => {
                            calls.push(2);
                            if exhausted {
                                *clock = deadline;
                            }
                            None
                        }
                        1 => {
                            assert!(*clock < deadline);
                            calls.push(1);
                            Some(vec![top, inner])
                        }
                        3 => {
                            source.poll();
                            source.request_at(1, w, page);
                            Some(Vec::new())
                        }
                        4 => {
                            source.parts = channel().0;
                            Some(Vec::new())
                        }
                        _ => unreachable!(),
                    }
                })
            };
            parts_worker_with(&mut env, &rx, &done, &session);
            assert_eq!(calls, [2, 1], "prefetch={prefetch}, exhausted={exhausted}");
            let child = children.try_recv().unwrap();
            finish(&done, &child, Outcome::Tree(ZoneTree::new(w, [])));
            source.poll();
            for (p, expected) in [(page, inner), (toolbar, top)] {
                source.request_at(1, w, p);
                assert_eq!(
                    source.get(1).unwrap().chain(p).last().unwrap().rect,
                    expected.rect
                );
                assert!(!source.pending(1));
            }
        }
    }
}

fn short_divider(w: Rect) -> Arc<LumaGrid> {
    // Only 22 of 32 renderer samples cross this divider. Inside the
    // document 23 cross it, just enough to infer both panes.
    Arc::new(LumaGrid {
        size: w.size(),
        luma: (0..1000 * 800)
            .map(|p| {
                if p < 310_000 {
                    26
                } else if p % 1000 < 250 {
                    24
                } else {
                    28
                }
            })
            .collect(),
    })
}

#[test]
fn empty_webview_retry_keeps_the_full_picture_after_children_change() {
    let w = rect(0, 0, 800, 600);
    let card = rect(300, 50, 700, 300);
    let point = Point { x: 500, y: 180 };
    let grid = Arc::new(LumaGrid {
        size: w.size(),
        luma: (0..800 * 600)
            .map(|i| {
                if card.contains(Point {
                    x: i % 800,
                    y: i / 800,
                }) {
                    80
                } else {
                    40
                }
            })
            .collect(),
    });
    let button = child_zone(rect(60, 80, 220, 140));
    let client = child_zone(rect(0, 75, 800, 600));
    for previous in [
        vec![button],
        vec![client],
        vec![client, button, child_zone(rect(420, 80, 580, 140))],
    ] {
        let (mut source, children, done, rx) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        let session = source.session.clone();
        source.request_at(1, w, point);
        let native = children.try_recv().unwrap();
        finish(&done, &native, Outcome::Tree(ZoneTree::new(w, previous)));
        let mut reads = 0;
        let mut env = FakePartsEnv {
            renderers: HashMap::from([(1, vec![(hwnd_of(2), w)])]),
            ..FakePartsEnv::new(|_: &mut Instant, hwnd: HWND, _, _| {
                if hwnd.0 as usize == 1 {
                    reads += 1;
                    if reads == 2 {
                        source.poll();
                        source.request_panels(1, w, &grid, &[]);
                        source.parts = channel().0;
                    }
                }
                Some(vec![])
            })
        };
        parts_worker_with(&mut env, &rx, &done, &session);
        assert_eq!(reads, 2);
        source.poll();
        source.request_panels(1, w, &grid, &[]);
        let job = children.try_recv().expect("full picture scan");
        finish(&done, &job, job.picture.as_ref().unwrap().detect(w, 100));
        source.poll();
        let tree = source.get(1).unwrap();
        assert_eq!(default_hit(tree, point.x, point.y), card);
        assert!(tree.snap_targets().any(|r| r == card));
        assert!(!source.pending(1));
        assert!(children.try_recv().is_err());
    }
}

#[test]
fn native_toolbar_waits_for_the_document_before_sampling_short_dividers() {
    let w = rect(0, 0, 800, 600);
    let p = Point { x: 750, y: 350 };
    let toolbar = [
        child_zone(rect(60, 80, 220, 140)),
        child_zone(rect(420, 80, 580, 140)),
    ];
    let doc = part(50_030, rect(0, 150, 800, 600), 1);
    let card = rect(300, 240, 700, 480);
    let pane = rect(250, 150, 800, 600);
    let grid = Arc::new(LumaGrid {
        size: w.size(),
        luma: (0..800 * 600)
            .map(|i| {
                let p = Point {
                    x: i % 800,
                    y: i / 800,
                };
                if card.contains(p) {
                    80
                } else if p.x < 250 && p.y >= 200 {
                    24
                } else {
                    40
                }
            })
            .collect(),
    });
    // Renderer, prefetch, hidden toolbar, native result first, success, interruption.
    for (embedded, prefetch, hidden, native_first, success, interrupt) in [
        (false, false, false, false, true, false),
        (false, false, false, true, false, false),
        (false, false, true, false, true, false),
        (false, false, false, true, false, true),
        (false, false, false, true, true, true),
        (true, false, false, false, true, false),
        (true, false, true, false, true, false),
        (true, false, false, true, false, false),
        (true, false, false, true, false, true),
        (true, true, false, true, true, false),
    ] {
        let returned = success && interrupt;
        let (mut source, children, done, rx) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        let session = source.session.clone();
        if prefetch {
            source.prefetch(1, w);
        } else {
            source.request_at(1, w, p);
        }
        let deliver = || {
            let native = children.try_recv().unwrap();
            let tree = if embedded && !prefetch && !hidden {
                ZoneTree::new(w, [child_zone(w)])
            } else {
                ZoneTree::new(w, toolbar)
            };
            finish(&done, &native, Outcome::Tree(tree))
        };
        if native_first && !prefetch {
            deliver();
        }
        source.prefetch(4, w);
        let mut reads = 0;
        let mut env = FakePartsEnv {
            renderers: if embedded {
                HashMap::from([(1, vec![(hwnd_of(2), w)])])
            } else {
                HashMap::new()
            },
            native_children: if hidden && !embedded {
                vec![toolbar[0]]
            } else if embedded && !prefetch {
                vec![]
            } else {
                toolbar
                    .into_iter()
                    .chain([child_zone(rect(400, 300, 402, 302))])
                    .collect()
            },
            failure: ReadError::TimedOut,
            ..FakePartsEnv::new(|_: &mut Instant, hwnd: HWND, _, _| match hwnd.0 as usize {
                1 if embedded => {
                    reads += 1;
                    if reads == 2 + usize::from(prefetch) {
                        source.poll();
                        if hidden && !native_first {
                            deliver();
                            source.poll();
                        }
                        assert_eq!(
                            default_hit(source.get(1).unwrap(), 100, 100),
                            toolbar[0].rect
                        );
                        assert!(!source.needs_panels(1), "waiting for the renderer");
                    }
                    if prefetch || hidden {
                        Some(vec![])
                    } else {
                        Some(toolbar.iter().map(|z| part(50_000, z.rect, 1)).collect())
                    }
                }
                1 | 2 => {
                    if !embedded {
                        reads += 1;
                    }
                    if prefetch && reads == 1 {
                        source.request_at(1, w, Point { x: 100, y: 100 });
                        if native_first {
                            deliver();
                        }
                        return Some(vec![]);
                    }
                    if reads == 1 + usize::from(prefetch) {
                        if interrupt {
                            source.request_at(3, w, p);
                            if returned {
                                assert_eq!(children.try_recv().unwrap().id, 3);
                                source.request_at(1, w, Point { x: 100, y: 100 });
                            }
                        }
                        return embedded.then(Vec::new);
                    }
                    source.poll();
                    if !embedded && hidden && !native_first {
                        deliver();
                        source.poll();
                    }
                    assert!(!source.needs_panels(1), "waiting for the retry");
                    if success {
                        Some(vec![doc])
                    } else {
                        embedded.then(Vec::new)
                    }
                }
                3 => {
                    if returned {
                        source.poll();
                        source.request_panels(1, w, &grid, &[]);
                        assert!(
                            children.try_recv().is_err(),
                            "deferred host still owes the client bounds"
                        );
                    }
                    Some(vec![])
                }
                4 => {
                    source.parts = channel().0;
                    Some(vec![])
                }
                _ => unreachable!(),
            })
        };
        parts_worker_with(&mut env, &rx, &done, &session);
        if !native_first && !hidden {
            deliver();
        }
        source.poll();
        assert_eq!(
            reads,
            usize::from(prefetch) + if interrupt && !returned { 1 } else { 2 }
        );
        if interrupt && !returned {
            assert!(source.needs_panels(1));
            continue;
        }
        source.request_panels(1, w, &grid, &[]);
        let job = children.try_recv().unwrap();
        finish(&done, &job, job.picture.as_ref().unwrap().detect(w, 100));
        source.poll();
        let tree = source.get(1).unwrap();
        if success {
            assert_eq!(default_hit(tree, p.x, p.y), pane);
            assert!(tree.snap_targets().any(|r| r == pane));
        }
        assert_eq!(default_hit(tree, 500, 350), card);
        assert!(!source.pending(1));
        assert!(children.try_recv().is_err());
    }
}

#[test]
fn page_timeout_waits_for_document_bounds_before_the_only_pixel_pass() {
    let w = rect(0, 0, 1000, 800);
    let p = Point { x: 400, y: 450 };
    let child = Zone {
        kind: ZoneKind::Child,
        ..part(0, rect(0, 100, 1000, 800), 1)
    };
    let doc = part(50_030, rect(16, 110, 984, 792), 1);
    let top = part(50_000, rect(100, 30, 220, 80), 1);
    let grid = short_divider(w);
    for (native_first, success, interrupt) in [
        (true, true, false),
        (false, true, false),
        (true, false, false),
        (true, false, true),
    ] {
        let (mut source, children, done, rx) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        let session = source.session.clone();
        source.request_at(1, w, p);
        let native = children.try_recv().unwrap();
        let deliver = || finish(&done, &native, Outcome::Tree(ZoneTree::new(w, [child])));
        if native_first {
            deliver();
        }
        source.prefetch(4, w);
        let mut calls = Vec::new();
        let mut env = FakePartsEnv {
            chromium: Some(1),
            failure: ReadError::TimedOut,
            renderers: HashMap::from([(1, vec![(hwnd_of(2), child.rect)])]),
            ..FakePartsEnv::new(|_: &mut Instant, hwnd: HWND, _, _| match hwnd.0 as usize {
                2 => {
                    calls.push(2);
                    if interrupt {
                        source.request_at(3, w, p);
                    }
                    None
                }
                1 => {
                    calls.push(1);
                    source.poll();
                    assert!(!source.needs_panels(1), "host still resolving the document");
                    success.then(|| vec![top, doc])
                }
                3 => Some(Vec::new()),
                4 => {
                    source.parts = channel().0;
                    Some(Vec::new())
                }
                _ => unreachable!(),
            })
        };
        parts_worker_with(&mut env, &rx, &done, &session);
        if !native_first {
            deliver();
        }
        source.poll();
        assert!(source.needs_panels(1), "host finished or yielded");
        if interrupt {
            assert_eq!(calls, [2]);
            continue;
        }
        assert_eq!(calls, [2, 1]);
        source.request_panels(1, w, &grid, &[]);
        let job = children.try_recv().unwrap();
        finish(&done, &job, job.picture.as_ref().unwrap().detect(w, 100));
        source.poll();
        let tree = source.get(1).unwrap();
        if success {
            assert_eq!(tree.chain(p).last().unwrap().rect, rect(250, 110, 984, 792));
            assert_eq!(
                tree.chain(Point { x: 150, y: 50 }).last().unwrap().rect,
                top.rect
            );
        } else {
            assert_eq!(tree.chain(p).last().unwrap().rect, child.rect);
        }
        assert!(!source.needs_panels(1));
        assert!(!source.pending(1));
        assert!(children.try_recv().is_err());
    }
}

#[test]
fn parts_timeouts_allow_one_demand_or_idle_retry() {
    let window = rect(0, 0, 1000, 800);
    for (ahead, recovers, timeout) in [
        (true, true, true),
        (true, false, true),
        (false, true, true),
        (false, false, true),
        (true, true, false),
        (true, false, false),
    ] {
        let (tx, rx) = channel();
        let (done, results) = channel();
        tx.send(test_parts_job(1, window, ahead)).unwrap();
        // End the worker after it drains demand work and reaches this prefetch.
        tx.send(test_parts_job(2, window, true)).unwrap();
        let mut calls = 0;
        let mut sender = Some(tx);
        let mut env = FakePartsEnv::new(|clock: &mut Instant, hwnd: HWND, _, deadline| {
            if hwnd == hwnd_of(2) {
                sender.take();
                return None;
            }
            calls += 1;
            if calls == 1 && ahead {
                // The hover arrives while the prefetch is still running.
                sender
                    .as_ref()
                    .unwrap()
                    .send(test_parts_job(1, window, false))
                    .unwrap();
            }
            if calls == 2 && recovers {
                return Some(Vec::new());
            }
            if timeout {
                *clock = deadline;
            }
            None
        });
        parts_worker_with(&mut env, &rx, &done, &AtomicU64::new(0));
        assert_eq!(env.retry_gaps, usize::from(!ahead));
        assert_eq!(calls, 2);
        let first = results.try_recv().unwrap();
        assert_eq!(matches!(first.outcome, Outcome::Later), ahead);
        if recovers {
            assert!(matches!(
                results.try_recv().unwrap().outcome,
                Outcome::Tree(_)
            ));
        }
    }
}

#[test]
fn interrupted_timeout_retries_on_return_after_the_competing_hover() {
    let window = rect(0, 0, 800, 600);
    let (mut source, children, done, rx) = source_with_parts();
    source.begin_session(Arc::new(|| {}));
    let session = source.session.clone();
    let p = Point { x: 25, y: 200 };
    // The first demand overtakes this prefetch. It must not consume
    // the released retry after the competing hover leaves.
    source.prefetch(1, window);
    source.request_at(1, window, p);
    let child = children.try_recv().unwrap();
    finish(&done, &child, Outcome::Tree(ZoneTree::new(window, [])));
    source.prefetch(4, window);
    // A final speculative job disconnects the fake after demand work drains.
    source.prefetch(3, window);
    let mut calls = Vec::new();
    let mut env = FakePartsEnv::new(|clock: &mut Instant, hwnd: HWND, _, deadline| {
        let id = hwnd.0 as usize as u64;
        calls.push(id);
        match id {
            1 if calls.len() == 1 => {
                source.request_at(2, window, p);
                *clock = deadline;
                None
            }
            2 => None,
            4 => {
                source.poll();
                assert!(source.needs_panels(1), "picture fallback while away");
                source.request_at(1, window, p);
                source.request_at(1, window, p);
                None
            }
            1 => Some(vec![Zone {
                rect: rect(10, 150, 280, 250),
                kind: ZoneKind::Part,
                control: 50_000,
                depth: 1,
                raw_depth: 0,
            }]),
            3 => {
                source.parts = channel().0;
                None
            }
            _ => unreachable!(),
        }
    });
    parts_worker_with(&mut env, &rx, &done, &session);
    assert_eq!(calls, [1, 2, 4, 1, 3]);
    source.poll();
    assert_eq!(
        source.get(1).unwrap().chain(p).last().unwrap().control,
        50_000
    );
    assert_eq!(
        source
            .report(Instant::now(), Instant::now())
            .hover
            .unwrap()
            .retries,
        1
    );
    assert!(!source.pending(1));
}

#[test]
fn still_sparse_retry_after_nothing_keeps_inferred_panels() {
    let window = rect(0, 0, 1000, 800);
    let inset_area = rect(0, 40, 1000, 800);
    let webview_card = rect(260, 140, 860, 340);
    let app_id = 82u64;
    let rend_id = 83u64;
    let app2_id = 84u64;
    let rend2_id = 85u64;

    let grid = Arc::new(LumaGrid {
        size: window.size(),
        luma: (0..1000 * 800)
            .map(|p| if p % 1000 < 250 { 24 } else { 28 })
            .collect(),
    });

    let (app1_before_retry, app1_after_retry, app2_after_retry, rend_calls, rend2_calls) =
        std::thread::scope(|scope| {
            let (mut source, children_rx, done_tx, parts_rx) = source_with_parts();
            let session = source.session.clone();
            source.begin_session(Arc::new(|| {}));

            let (app1_retry_entered_tx, app1_retry_entered_rx) = channel();
            let (app1_allow_retry_tx, app1_allow_retry_rx) = channel();
            let (app1_retry_done_tx, app1_retry_done_rx) = channel();
            let (app2_retry_entered_tx, app2_retry_entered_rx) = channel();
            let (app2_allow_retry_tx, app2_allow_retry_rx) = channel();
            let (app2_retry_done_tx, app2_retry_done_rx) = channel();

            let worker_done_tx = done_tx.clone();
            let worker_session = Arc::clone(&session);
            let worker = scope.spawn(move || {
                let mut host_calls = 0usize;
                let mut rend_calls = 0usize;
                let mut host2_calls = 0usize;
                let mut rend2_calls = 0usize;
                let mut env = FakePartsEnv {
                    renderers: HashMap::from([
                        (app_id, vec![(hwnd_of(rend_id), inset_area)]),
                        (app2_id, vec![(hwnd_of(rend2_id), inset_area)]),
                    ]),
                    ..FakePartsEnv::new(
                        |clock: &mut Instant, hwnd: HWND, _area: Rect, _deadline: Instant| {
                            *clock += Duration::from_millis(5);
                            let id = hwnd.0 as usize as u64;
                            if id == app_id {
                                host_calls += 1;
                                if host_calls == 1 {
                                    None
                                } else {
                                    let _ = app1_retry_entered_tx.send(());
                                    let _ = app1_allow_retry_rx.recv();
                                    Some(Vec::new())
                                }
                            } else if id == rend_id {
                                rend_calls += 1;
                                if rend_calls == 1 {
                                    None
                                } else {
                                    let _ = app1_retry_done_tx.send(());
                                    Some(vec![part(50_030, inset_area, 1)])
                                }
                            } else if id == app2_id {
                                host2_calls += 1;
                                if host2_calls == 1 {
                                    None
                                } else {
                                    let _ = app2_retry_entered_tx.send(());
                                    let _ = app2_allow_retry_rx.recv();
                                    Some(Vec::new())
                                }
                            } else if id == rend2_id {
                                rend2_calls += 1;
                                if rend2_calls == 1 {
                                    None
                                } else {
                                    let _ = app2_retry_done_tx.send(());
                                    Some(vec![
                                        part(50_030, inset_area, 1),
                                        part(50_026, webview_card, 2),
                                    ])
                                }
                            } else {
                                None
                            }
                        },
                    )
                };
                parts_worker_with(&mut env, &parts_rx, &worker_done_tx, &worker_session);
                (rend_calls, rend2_calls)
            });

            // 1. First hover fails completely (Nothing); panels are inferred during the retry
            //    gap; retry returns only an empty host + bare Document and must keep them.
            source.request(app_id, window);
            let child_job = children_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            app1_retry_entered_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("retry started after Nothing");
            finish(
                &done_tx,
                &child_job,
                Outcome::Tree(ZoneTree::new(window, [])),
            );
            assert!(source.poll());
            assert!(source.needs_panels(app_id));
            source.request_panels(app_id, window, &grid, &[]);
            let panel_job = children_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            let panel_outcome = panel_job.picture.as_ref().unwrap().detect(window, 100);
            finish(&done_tx, &panel_job, panel_outcome);
            assert!(source.poll());
            let app1_before_retry = source
                .get(app_id)
                .unwrap()
                .chain(Point { x: 100, y: 300 })
                .last()
                .map(|z| z.rect);

            app1_allow_retry_tx.send(()).unwrap();
            app1_retry_done_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("still-sparse retry completed");

            // 2. When the retry DOES deliver useful controls, it replaces the inferred panels.
            source.request(app2_id, window);
            let child_job2 = children_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            app2_retry_entered_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("app2 retry started after Nothing");
            finish(
                &done_tx,
                &child_job2,
                Outcome::Tree(ZoneTree::new(window, [])),
            );
            assert!(source.poll());
            assert!(source.needs_panels(app2_id));
            source.request_panels(app2_id, window, &grid, &[]);
            let panel_job2 = children_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            let panel_outcome2 = panel_job2.picture.as_ref().unwrap().detect(window, 100);
            finish(&done_tx, &panel_job2, panel_outcome2);
            assert!(source.poll());

            app2_allow_retry_tx.send(()).unwrap();
            app2_retry_done_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("warm retry completed");

            // Disconnect the parts worker and join it before checking final state.
            let (dummy_tx, _dummy_rx) = channel();
            let _ = std::mem::replace(&mut source.parts, dummy_tx);
            let (rend_calls, rend2_calls) = worker.join().unwrap();
            source.poll();
            let app1_after_retry = source
                .get(app_id)
                .unwrap()
                .chain(Point { x: 100, y: 300 })
                .last()
                .map(|z| z.rect);
            let app2_after_retry = source
                .get(app2_id)
                .unwrap()
                .chain(Point { x: 400, y: 200 })
                .last()
                .map(|z| z.rect);
            (
                app1_before_retry,
                app1_after_retry,
                app2_after_retry,
                rend_calls,
                rend2_calls,
            )
        });

    assert_eq!(rend_calls, 2);
    assert_eq!(rend2_calls, 2);
    assert_eq!(
        app1_before_retry,
        Some(rect(0, 0, 250, 800)),
        "inferred panel must be active before retry finishes"
    );
    assert_eq!(
        app1_after_retry,
        Some(rect(0, 0, 250, 800)),
        "still-sparse retry must keep inferred panels"
    );
    assert_eq!(
        app2_after_retry,
        Some(webview_card),
        "useful retry controls must replace inferred panels"
    );
}

fn sparse_retry(
    w: Rect,
    area: Rect,
    point: Point,
    first: &[Zone],
    retry: &[Zone],
    prefetch: bool,
    child: Option<Zone>,
) -> (ZoneSource, Receiver<Job>, Sender<Done>) {
    let (mut source, children, done, rx) = source_with_parts();
    source.begin_session(Arc::new(|| {}));
    let session = source.session.clone();
    if prefetch {
        source.prefetch(1, w);
    } else {
        source.request_at(1, w, point);
    }
    source.prefetch(3, w);
    let mut calls = Vec::new();
    let mut env = FakePartsEnv {
        renderers: HashMap::from([(1, vec![(hwnd_of(2), area)])]),
        ..FakePartsEnv::new(|_: &mut Instant, hwnd: HWND, _, _| {
            let id = hwnd.0 as usize;
            calls.push(id);
            match id {
                1 if calls.len() == 1 => None,
                1 => Some(Vec::new()),
                2 if calls.len() == 2 => {
                    if prefetch {
                        source.request_at(1, w, point);
                    }
                    Some(first.to_vec())
                }
                2 => Some(retry.to_vec()),
                3 => {
                    source.parts = channel().0;
                    Some(Vec::new())
                }
                _ => unreachable!(),
            }
        })
    };
    parts_worker_with(&mut env, &rx, &done, &session);
    assert_eq!(calls, [1, 2, 1, 2, 3]);
    finish(
        &done,
        &children.try_recv().unwrap(),
        Outcome::Tree(ZoneTree::new(w, child)),
    );
    source.poll();
    (source, children, done)
}

#[test]
fn webview_retry_keeps_old_and_new_controls_even_if_the_page_stays_sparse() {
    let w = rect(0, 0, 800, 600);
    let document = part(50_030, w, 1);
    let search = part(50_004, rect(12, 16, 788, 52), 2);
    let button = part(50_000, rect(12, 88, 148, 124), 2);
    let scrollbar = part(50_014, rect(792, 100, 800, 500), 2);
    let wrapper = part(50_033, rect(11, 87, 149, 125), 2);
    let wrapped = Zone { depth: 3, ..button };
    let horizontal = part(50_033, rect(11, 88, 149, 124), 2);
    let vertical = part(50_033, rect(12, 87, 148, 125), 2);
    let inset = rect(200, 0, 800, 600);
    let multiline = part(50_004, rect(216, 20, 784, 580), 2);
    for (area, first, retry, prefetch, target) in [
        (w, vec![], vec![document, search], false, search),
        (
            w,
            vec![document, horizontal, wrapped],
            vec![document, vertical, wrapped, search],
            true,
            search,
        ),
        (w, vec![document], vec![document, search], false, search),
        (
            w,
            vec![document, button],
            vec![document, wrapper, wrapped, search],
            true,
            search,
        ),
        (
            w,
            vec![document, wrapper, wrapped],
            vec![document, button, search],
            true,
            search,
        ),
        (
            w,
            vec![document, scrollbar],
            vec![document, search],
            false,
            search,
        ),
        (
            w,
            vec![document, button],
            vec![document, button, search],
            true,
            search,
        ),
        (
            w,
            vec![document, button, search],
            vec![document, button],
            true,
            search,
        ),
        (
            inset,
            vec![],
            vec![part(50_030, inset, 1), multiline],
            false,
            multiline,
        ),
    ] {
        let point = Point {
            x: 400,
            y: (target.rect.top + target.rect.bottom) / 2,
        };
        let (source, _, _) = sparse_retry(w, area, point, &first, &retry, prefetch, None);
        assert_eq!(source.needs_panels(1), area == w);
        let tree = source.get(1).unwrap();
        assert_eq!(
            tree.chain(point).last().unwrap().rect,
            target.rect,
            "{first:?}"
        );
        if prefetch {
            let p = Point { x: 60, y: 100 };
            let hit = *tree.chain(p).last().unwrap();
            assert_eq!(hit.control, button.control);
            assert_eq!(hit.rect.intersect(&button.rect), Some(button.rect));
        }
    }
}

#[test]
fn full_window_webview_retry_keeps_short_rows_and_fallback_parts() {
    let window = rect(0, 0, 800, 600);
    let row1 = rect(12, 120, 788, 156);
    let row2 = rect(12, 156, 788, 192);
    let row3 = rect(12, 192, 788, 228);
    let search_box = rect(12, 16, 788, 52);
    let rows_app = 94u64;
    let rows_rend = 95u64;
    let sparse_no_panels_app = 96u64;
    let sparse_no_panels_rend = 97u64;
    let (rows_hit, rows_sparse, fallback_hit) = std::thread::scope(|scope| {
        let (mut source, children_rx, done_tx, parts_rx) = source_with_parts();
        let session = source.session.clone();
        source.begin_session(Arc::new(|| {}));

        let (done1_tx, done1_rx) = channel();
        let (done2_tx, done2_rx) = channel();
        let worker_done_tx = done_tx.clone();
        let worker_session = Arc::clone(&session);
        let worker = scope.spawn(move || {
            let mut calls: HashMap<u64, usize> = HashMap::new();
            let mut env = FakePartsEnv {
                renderers: HashMap::from([
                    (rows_app, vec![(hwnd_of(rows_rend), window)]),
                    (
                        sparse_no_panels_app,
                        vec![(hwnd_of(sparse_no_panels_rend), window)],
                    ),
                ]),
                ..FakePartsEnv::new(
                    |clock: &mut Instant, hwnd: HWND, _area: Rect, _deadline: Instant| {
                        *clock += Duration::from_millis(5);
                        let id = hwnd.0 as usize as u64;
                        let n = calls.entry(id).or_default();
                        *n += 1;
                        if *n == 1 {
                            return None;
                        }
                        if id == rows_app || id == sparse_no_panels_app {
                            Some(Vec::new())
                        } else if id == rows_rend {
                            let _ = done1_tx.send(());
                            Some(vec![
                                part(50_030, window, 1),
                                part(50_026, row1, 2),
                                part(50_007, row2, 2),
                                part(50_026, row3, 2),
                            ])
                        } else if id == sparse_no_panels_rend {
                            let _ = done2_tx.send(());
                            Some(vec![part(50_030, window, 1), part(50_004, search_box, 2)])
                        } else {
                            None
                        }
                    },
                )
            };
            parts_worker_with(&mut env, &parts_rx, &worker_done_tx, &worker_session);
        });

        for (app, done) in [(rows_app, done1_rx), (sparse_no_panels_app, done2_rx)] {
            source.request(app, window);
            let child = children_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            finish(&done_tx, &child, Outcome::Tree(ZoneTree::new(window, [])));
            done.recv_timeout(Duration::from_secs(1))
                .unwrap_or_else(|_| panic!("retry app {app}"));
        }
        let (dummy_tx, _dummy_rx) = channel();
        let _ = std::mem::replace(&mut source.parts, dummy_tx);
        worker.join().unwrap();
        source.poll();

        let rows_tree = source.get(rows_app).unwrap();
        let rows_hit = rows_tree
            .chain(Point { x: 400, y: 138 })
            .last()
            .map(|z| z.rect);
        let rows_sparse = sparse(rows_tree);
        let fallback_hit = source
            .get(sparse_no_panels_app)
            .unwrap()
            .chain(Point { x: 400, y: 34 })
            .last()
            .map(|z| z.rect);
        (rows_hit, rows_sparse, fallback_hit)
    });
    assert_eq!(rows_hit, Some(row1));
    assert!(!rows_sparse);
    assert_eq!(fallback_hit, Some(search_box));
}

#[test]
fn duplicate_same_window_hover_during_retry_gap_does_not_cancel_cold_retry() {
    let window = rect(0, 0, 1200, 800);
    let resized = rect(0, 0, 1000, 700);
    let sidebar_btn = rect(20, 140, 220, 210);
    let inset_area = rect(260, 60, 1200, 800);
    let resized_inset = rect(260, 60, 1000, 700);
    let webview_card = rect(320, 140, 900, 340);

    let app_id = 90u64;
    let rend_id = 91u64;
    let app2_id = 92u64;
    let rend2_id = 93u64;

    let (tx, rx) = channel();
    let (done_tx, done_rx) = channel();
    let session = AtomicU64::new(0);

    // Cold prefetch for app_id starts.
    tx.send(test_parts_job(app_id, window, true)).unwrap();

    let mut tx_from_worker = Some(tx.clone());
    let (rend2_third_tx, rend2_third_rx) = channel();
    let (
        prefetch_out,
        hover_initial,
        hover_retry,
        resized_first,
        resized_second,
        resized_extra,
        rend_calls,
        rend2_calls,
    ) = std::thread::scope(|scope| {
        let session_ref = &session;
        let worker = scope.spawn(move || {
            let mut rend_calls = 0usize;
            let mut rend2_calls = 0usize;
            let mut env = FakePartsEnv {
                renderers: HashMap::from([
                    (app_id, vec![(hwnd_of(rend_id), inset_area)]),
                    (app2_id, vec![(hwnd_of(rend2_id), resized_inset)]),
                ]),
                ..FakePartsEnv::new(
                    |clock: &mut Instant, hwnd: HWND, _area: Rect, _deadline: Instant| {
                        *clock += Duration::from_millis(5);
                        let id = hwnd.0 as usize as u64;
                        if id == app_id || id == app2_id {
                            Some(vec![part(50_000, sidebar_btn, 1)])
                        } else if id == rend_id {
                            rend_calls += 1;
                            match rend_calls {
                                // Call 1 (cold prefetch's last renderer call): real hover arrives.
                                1 => {
                                    if let Some(sender) = tx_from_worker.as_ref() {
                                        sender.send(test_parts_job(app_id, window, false)).unwrap();
                                    }
                                    Some(vec![part(50_030, inset_area, 1)])
                                }
                                // Call 2 (first hover's renderer call): overlay reacted to prefetch's
                                // Later and queued a duplicate same-window hover that lands in the retry gap.
                                2 => {
                                    if let Some(sender) = tx_from_worker.as_ref() {
                                        sender.send(test_parts_job(app_id, window, false)).unwrap();
                                    }
                                    Some(vec![part(50_030, inset_area, 1)])
                                }
                                // Call 3 (retry after coalescing duplicate): renderer is now warm.
                                _ => Some(vec![
                                    part(50_030, inset_area, 1),
                                    part(50_026, webview_card, 2),
                                ]),
                            }
                        } else if id == rend2_id {
                            rend2_calls += 1;
                            // Same window id with a DIFFERENT rect must still interrupt the retry gap.
                            if rend2_calls == 1
                                && let Some(sender) = tx_from_worker.take()
                            {
                                sender
                                    .send(test_parts_job(app2_id, resized, false))
                                    .unwrap();
                            } else if rend2_calls == 3 {
                                let _ = rend2_third_tx.send(());
                            }
                            Some(vec![part(50_030, resized_inset, 1)])
                        } else {
                            None
                        }
                    },
                )
            };
            parts_worker_with(&mut env, &rx, &done_tx, session_ref);
            (rend_calls, rend2_calls)
        });

        let prefetch_out = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let hover_initial = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let hover_retry = done_rx.recv_timeout(Duration::from_secs(1)).ok();

        // Verify a different rect for the same window id still cancels the old retry.
        tx.send(test_parts_job(app2_id, window, false)).unwrap();
        let resized_first = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let resized_second = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        rend2_third_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("resized window must run its own retry before disconnect");

        drop(tx);
        let (rend_calls, rend2_calls) = worker.join().unwrap();
        let resized_extra = done_rx.try_recv().ok();
        (
            prefetch_out,
            hover_initial,
            hover_retry,
            resized_first,
            resized_second,
            resized_extra,
            rend_calls,
            rend2_calls,
        )
    });

    assert_eq!(prefetch_out.id, app_id);
    assert!(matches!(prefetch_out.outcome, Outcome::Later));
    assert_eq!(hover_initial.id, app_id);
    assert!(matches!(hover_initial.outcome, Outcome::Tree(_)));
    let hover_retry = hover_retry.expect("duplicate hover must not cancel its own cold retry");
    let Outcome::Tree(retry_tree) = hover_retry.outcome else {
        panic!("expected warm retry tree");
    };
    assert_eq!(
        retry_tree
            .chain(Point { x: 500, y: 200 })
            .last()
            .map(|z| z.rect),
        Some(webview_card)
    );
    assert_eq!(rend_calls, 3, "prefetch + first hover + coalesced retry");

    assert_eq!(resized_first.id, app2_id);
    assert_eq!(resized_first.window, window);
    assert_eq!(resized_second.id, app2_id);
    assert_eq!(resized_second.window, resized);
    assert!(
        resized_extra.is_none(),
        "still-bare resized retry must not emit an unimproved tree"
    );
    // 1 initial for `window` (retry cancelled by `resized`), then 1 initial + 1 retry for `resized`.
    assert_eq!(rend2_calls, 3);
}

#[test]
fn native_children_only_fill_a_bare_tree_during_a_host_retry() {
    let w = rect(0, 0, 1000, 800);
    let p = Point { x: 400, y: 220 };
    let child = Zone {
        rect: rect(250, 0, 1000, 800),
        kind: ZoneKind::Child,
        control: 0,
        depth: 1,
        raw_depth: 0,
    };
    let web = Zone {
        rect: rect(300, 180, 680, 260),
        kind: ZoneKind::Part,
        control: 50_000,
        ..child
    };
    let sidebar = Zone {
        rect: rect(20, 150, 220, 220),
        ..web
    };
    let hit = |source: &ZoneSource| source.get(1).unwrap().chain(p).last().unwrap().rect;
    for (populated, recovered) in [(true, false), (true, true), (false, false)] {
        for native_first in [true, false] {
            let (mut source, children, done, jobs) = source_with_parts();
            source.begin_session(Arc::new(|| {}));
            source.prefetch(1, w);
            let prefetch = jobs.try_recv().unwrap();
            let initial = if populated {
                ZoneTree::new(w, [child, web])
            } else {
                ZoneTree::new(w, [])
            };
            finish(&done, &prefetch, Outcome::Partial(initial));
            source.poll();
            assert_eq!(hit(&source), if populated { web.rect } else { w });
            source.request_at(1, w, p);
            let native = children.try_recv().unwrap();
            let retry = jobs.try_recv().unwrap();
            let send_native = || finish(&done, &native, Outcome::Tree(ZoneTree::new(w, [child])));
            let expected = if populated { web.rect } else { child.rect };
            if native_first {
                send_native();
                source.poll();
                assert_eq!(hit(&source), expected, "while retrying");
            }
            let outcome = if recovered {
                Outcome::Tree(ZoneTree::new(w, [child, web, sidebar]))
            } else {
                Outcome::Nothing
            };
            finish(&done, &retry, outcome);
            source.poll();
            if !native_first {
                send_native();
                source.poll();
            }
            source.request_at(1, w, p);
            assert_eq!(hit(&source), expected);
            assert_eq!(
                source
                    .get(1)
                    .unwrap()
                    .zones()
                    .any(|z| z.rect == sidebar.rect),
                recovered
            );
            assert!(!source.pending(1));
            assert!(jobs.try_recv().is_err());
        }
    }
}
