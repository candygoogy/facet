use super::*;

#[test]
fn self_hidden_launcher_keeps_visible_styled_children_and_renderer_while_skipping_hidden_ones() {
    // A self-hiding launcher (Raycast) clears WS_VISIBLE on its top-level HWND while
    // leaving WS_VISIBLE set on its WebView2 chain. IsWindowVisible reports false for
    // every descendant, yet the session worker must still find the active renderer and
    // still drop genuinely hidden subtrees (such as a hidden tab or container).
    let h = |id: usize| HWND(id as *mut core::ffi::c_void);
    let (top, static_host, w0, w1, renderer, hidden_box, under_hidden) =
        (h(1), h(2), h(3), h(4), h(5), h(6), h(7));
    let window = rect(1358, 391, 2483, 1104);
    let renderer_raw = rect(1358, 391, 2483, 1105);
    let vis = WS_VISIBLE.0;

    let (zones, renderers) = {
        let mut state = ChildState {
            top,
            window,
            top_visible: false,
            clips: IdMap::default(),
            zones: Vec::new(),
            collect_renderers: true,
            renderers: Vec::new(),
        };
        for (child, parent, style, r, is_rend) in [
            (static_host, top, vis, window, false),
            (w0, static_host, vis, window, false),
            (w1, w0, vis, window, false),
            (renderer, w1, vis, renderer_raw, true),
            (hidden_box, top, 0, rect(1400, 420, 1800, 600), false),
            (
                under_hidden,
                hidden_box,
                vis,
                rect(1410, 430, 1790, 590),
                true,
            ),
        ] {
            state.visit(child, || parent, || false, || style, || Some(r), || is_rend);
        }
        (state.zones, state.renderers)
    };
    assert_eq!(zones.len(), 4);
    assert_eq!(renderers, [(renderer, window)]);
}

// These synthetic providers return complete parts or fail immediately. Neither
// the host nor the embedded renderers consume any of the shared time budget.
fn embedded_parts(
    window: Rect,
    clip: Rect,
    scale: u32,
    mut zones: Vec<Zone>,
    renderers: &[(HWND, Rect)],
    mut read: impl FnMut(Option<HWND>, Rect, View) -> Option<Vec<Zone>>,
) -> WindowSnapshot {
    let start = Instant::now();
    snapshot_window_parts(
        WindowKind::Other,
        window,
        clip,
        scale,
        &mut zones,
        renderers,
        start,
        start + crate::uia::DEADLINE,
        || false,
        |target, area, _, view, _| {
            let parts = read(target, area, view)
                .map(complete)
                .ok_or(ReadError::Unavailable);
            (parts, start)
        },
    )
}

#[test]
fn embedded_webview_host_snapshots_renderer_when_host_uia_stops_at_wrapper() {
    // Raycast at 150 %: WPF HwndHost -> Static stops top-level UIA before the nested
    // WebView2 Chrome_RenderWidgetHostHWND; its list items are 57 px (38 DIP) ControlView
    // Groups and its action bar is 64 px (43 DIP).
    let window = rect(1358, 391, 2483, 1104);
    let renderer = HWND(0x3BC0AEEusize as *mut core::ffi::c_void);
    let host_only = vec![part(50_033, window, 1), part(50_020, window, 2)];
    let nav = rect(1358, 392, 2483, 491);
    let search = rect(1433, 417, 2441, 466);
    let list = rect(1358, 491, 2483, 1042);
    let item1 = rect(1370, 539, 2471, 596);
    let item2 = rect(1370, 596, 2471, 653);
    let action_bar = rect(1358, 1041, 2483, 1104);
    let action_btn = rect(2089, 1053, 2287, 1093);
    let webview_parts = vec![
        part(50_030, rect(1358, 392, 2483, 1104), 1),
        part(50_026, nav, 2),
        part(50_004, search, 3),
        part(50_026, list, 2),
        part(50_026, item1, 3),
        part(50_026, item2, 3),
        part(50_026, action_bar, 2),
        part(50_000, action_btn, 3),
    ];

    // 1. Host UIA stopped at Static: embedded renderer must be snapshotted with Controls
    // view so 57 px list rows and 64 px action bar survive and light up as defaults.
    let mut renderer_views = Vec::new();
    let WindowSnapshot::Done {
        tree,
        embedded_incomplete,
        useful_renderers,
        ..
    } = embedded_parts(
        window,
        window,
        150,
        vec![child_zone(window)],
        &[(renderer, window)],
        |target, _, view| {
            if target == Some(renderer) {
                renderer_views.push(matches!(view, View::Controls));
                Some(webview_parts.clone())
            } else {
                Some(host_only.clone())
            }
        },
    )
    else {
        panic!("tree from embedded renderer");
    };
    assert!(!embedded_incomplete);
    assert_eq!(useful_renderers, 1);
    assert_eq!(renderer_views, [true]);
    assert!(!sparse(&tree), "real UIA parts must bypass pixel panels");
    let scale = ZoneScale::new(150);
    for (p, want) in [
        (Point { x: 1600, y: 440 }, search),
        (Point { x: 1600, y: 565 }, item1),
        (Point { x: 1600, y: 620 }, item2),
        (Point { x: 1700, y: 1070 }, action_bar),
        (Point { x: 2150, y: 1070 }, action_btn),
    ] {
        let mut chain = tree.chain(p);
        let pick = snip_geometry::ZoneLevel::default().build(&mut chain, scale);
        assert_eq!(pick.map(|z| z.rect), Some(want), "at {p:?}");
    }

    // 2. Host UIA already bridged into the Document: skip redundant renderer snapshot.
    let mut renderer_calls = 0usize;
    assert!(matches!(
        embedded_parts(
            window,
            window,
            150,
            Vec::new(),
            &[(renderer, window)],
            |target, _, _| {
                if target.is_some() {
                    renderer_calls += 1;
                }
                Some(webview_parts.clone())
            },
        ),
        WindowSnapshot::Done { .. }
    ));
    assert_eq!(renderer_calls, 0);

    // 3. Host top-level UIA fails fast while embedded renderer still answers: succeed.
    let WindowSnapshot::Done { tree: fallback, .. } = embedded_parts(
        window,
        window,
        150,
        Vec::new(),
        &[(renderer, window)],
        |target, _, _| (target == Some(renderer)).then(|| webview_parts.clone()),
    ) else {
        panic!("embedded renderer rescues failed host snapshot");
    };
    assert!(!sparse(&fallback));
}

#[test]
fn embedded_renderer_cap_counts_only_eligible_attempts() {
    let h = |id: usize| HWND(id as *mut core::ffi::c_void);
    let window = rect(0, 0, 1200, 800);
    let clip = rect(0, 0, 1000, 800);
    let host_doc1 = rect(0, 0, 300, 400);
    let host_doc2 = rect(0, 400, 300, 800);
    let fifth_area = rect(400, 100, 900, 700);
    let fifth_btn = rect(450, 150, 650, 220);

    let host_parts = vec![part(50_030, host_doc1, 1), part(50_030, host_doc2, 1)];
    // Four ineligible candidates (two off-screen, two already covered by host Documents)
    // followed by a fifth eligible renderer: the fifth must still be snapshotted.
    let renderers = [
        (h(1), rect(1050, 0, 1200, 400)),
        (h(2), rect(1050, 400, 1200, 800)),
        (h(3), host_doc1),
        (h(4), host_doc2),
        (h(5), fifth_area),
    ];
    let mut attempted = Vec::new();
    let WindowSnapshot::Done { tree, .. } =
        embedded_parts(window, clip, 100, Vec::new(), &renderers, |target, _, _| {
            if let Some(t) = target {
                attempted.push(t);
                Some(vec![
                    part(50_030, fifth_area, 1),
                    part(50_000, fifth_btn, 2),
                ])
            } else {
                Some(host_parts.clone())
            }
        })
    else {
        panic!("window snapshot");
    };
    assert_eq!(attempted, [h(5)]);
    assert_eq!(
        tree.chain(Point { x: 500, y: 180 }).last().map(|z| z.rect),
        Some(fifth_btn)
    );
}

#[test]
fn foreground_embedded_renderer_beats_overlapping_background_renderer() {
    let h = |id: usize| HWND(id as *mut core::ffi::c_void);
    let window = rect(0, 0, 1000, 800);
    let top_host = h(1);
    let top_area = rect(400, 0, 1000, 800);
    let bot_area = window;
    let top_rend = h(2);
    let bot_rend = h(3);

    let children = |ordered: [(HWND, Rect); 2]| {
        let mut state = ChildState {
            top: top_host,
            window,
            top_visible: true,
            clips: IdMap::default(),
            zones: Vec::new(),
            collect_renderers: true,
            renderers: Vec::new(),
        };
        for (child, r) in ordered {
            state.visit(
                child,
                || top_host,
                || true,
                || WS_VISIBLE.0,
                || Some(r),
                || true,
            );
        }
        state.finish()
    };

    // 1. Partial overlap: EnumChildWindows visits topmost (foreground) first.
    let (zones, renderers) = children([(top_rend, top_area), (bot_rend, bot_area)]);

    let top_btn = rect(500, 100, 700, 180);
    let bot_visible_btn = rect(50, 100, 250, 180);
    let bot_obscured_btn = rect(750, 350, 900, 450);
    let bot_straddling_card = rect(300, 500, 600, 620);

    let mut attempted = Vec::new();
    let WindowSnapshot::Done { tree, .. } = embedded_parts(
        window,
        window,
        100,
        zones,
        &renderers,
        |target, _, _| match target {
            None => Some(vec![part(50_033, window, 1)]),
            Some(t) if t == top_rend => {
                attempted.push(t);
                Some(vec![part(50_030, top_area, 1), part(50_000, top_btn, 2)])
            }
            Some(t) if t == bot_rend => {
                attempted.push(t);
                Some(vec![
                    part(50_030, bot_area, 1),
                    part(50_000, bot_visible_btn, 2),
                    part(50_000, bot_obscured_btn, 2),
                    part(50_026, bot_straddling_card, 2),
                ])
            }
            _ => None,
        },
    ) else {
        panic!("window snapshot");
    };

    assert_eq!(attempted, [top_rend, bot_rend]);
    assert_eq!(
        tree.chain(Point { x: 550, y: 140 }).last().map(|z| z.rect),
        Some(top_btn)
    );
    assert_eq!(
        tree.chain(Point { x: 800, y: 400 }).last().map(|z| z.rect),
        Some(top_area),
        "obscured background control must not leak through empty space of foreground renderer"
    );
    assert_eq!(
        tree.chain(Point { x: 150, y: 140 }).last().map(|z| z.rect),
        Some(bot_visible_btn)
    );
    let rects: Vec<Rect> = tree.zones().map(|z| z.rect).collect();
    assert!(!rects.contains(&bot_obscured_btn));
    assert!(!rects.contains(&bot_straddling_card));

    // 2. Full overlap: foreground renderer completely covers background renderer.
    let top_full = h(4);
    let bot_full = h(5);
    let (zones, renderers) = children([(top_full, window), (bot_full, window)]);
    let top_only_btn = rect(100, 100, 300, 180);
    let bot_hidden_btn = rect(500, 300, 700, 380);
    let mut attempted = Vec::new();
    let WindowSnapshot::Done { tree, .. } = embedded_parts(
        window,
        window,
        100,
        zones,
        &renderers,
        |target, _, _| match target {
            None => Some(Vec::new()),
            Some(t) if t == top_full => {
                attempted.push(t);
                Some(vec![part(50_030, window, 1), part(50_000, top_only_btn, 2)])
            }
            Some(t) if t == bot_full => {
                attempted.push(t);
                Some(vec![
                    part(50_030, window, 1),
                    part(50_000, bot_hidden_btn, 2),
                ])
            }
            _ => None,
        },
    ) else {
        panic!("window snapshot");
    };
    assert_eq!(attempted, [top_full]);
    assert_eq!(
        tree.chain(Point { x: 200, y: 140 }).last().map(|z| z.rect),
        Some(top_only_btn)
    );
    assert!(!tree.zones().any(|z| z.rect == bot_hidden_btn));
}

#[test]
fn embedded_success_keeps_the_host_retry_before_and_after_promotion() {
    let window = rect(0, 0, 1000, 800);
    let part = |rect| Zone {
        rect,
        kind: ZoneKind::Part,
        control: 50_000,
        depth: 1,
        raw_depth: 0,
    };
    let sidebar = part(rect(20, 150, 220, 220));
    let web = part(rect(300, 180, 680, 260));
    for (failure, split) in [
        (ReadError::Unavailable, false),
        (ReadError::TimedOut, false),
        (ReadError::Unavailable, true),
    ] {
        let mut renderers = vec![(
            hwnd_of(2),
            rect(250, 0, 1000, if split { 400 } else { 800 }),
        )];
        if split {
            renderers.push((hwnd_of(4), rect(250, 400, 1000, 800)));
        }
        for demand_during in [0, 1, renderers.len() + 1] {
            let (tx, rx) = channel();
            let (done, results) = channel();
            let mut initial = test_parts_job(1, window, demand_during != 0);
            if demand_during == 0 {
                initial.pointer = Some(Point { x: 100, y: 180 });
            }
            tx.send(initial).unwrap();
            tx.send(test_parts_job(3, window, true)).unwrap();
            let mut sender = Some(tx);
            let mut calls = Vec::new();
            let mut env = FakePartsEnv {
                failure,
                renderers: HashMap::from([(1, renderers.clone())]),
                ..FakePartsEnv::new(|_: &mut Instant, hwnd: HWND, _, _| {
                    let id = hwnd.0 as usize as u64;
                    calls.push(id);
                    if calls.len() == demand_during {
                        let mut hover = test_parts_job(1, window, false);
                        hover.pointer = Some(Point { x: 100, y: 180 });
                        sender.as_ref().unwrap().send(hover).unwrap();
                    }
                    match id {
                        1 if calls.len() == 1 => None,
                        1 => Some(vec![sidebar]),
                        2 if calls.len() == 2 => Some(vec![web]),
                        2 => None,
                        4 => Some(Vec::new()),
                        3 => {
                            sender.take();
                            None
                        }
                        _ => unreachable!(),
                    }
                })
            };
            parts_worker_with(&mut env, &rx, &done, &AtomicU64::new(0));
            assert_eq!(
                calls,
                if split {
                    vec![1, 2, 4, 1, 4, 3]
                } else {
                    vec![1, 2, 1, 3]
                },
                "{failure:?} hover during read {demand_during}"
            );
            let trees: Vec<_> = results
                .try_iter()
                .filter_map(|d| match d.outcome {
                    Outcome::Tree(tree) | Outcome::Partial(tree) | Outcome::Retrying(tree) => {
                        Some(tree)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(trees.len(), 2);
            assert_eq!(
                trees[1]
                    .chain(Point { x: 400, y: 220 })
                    .last()
                    .unwrap()
                    .rect,
                web.rect
            );
            assert!(
                trees
                    .iter()
                    .all(|tree| tree.zones().any(|z| z.rect == web.rect))
            );
            assert_eq!(
                trees[1]
                    .chain(Point { x: 100, y: 180 })
                    .last()
                    .unwrap()
                    .rect,
                sidebar.rect
            );
        }
    }
}

#[test]
fn capped_host_does_not_cancel_a_separate_renderer_timeout_retry() {
    let window = rect(0, 0, 1000, 800);
    let area = rect(250, 0, 1000, 800);
    let part = |rect| Zone {
        rect,
        kind: ZoneKind::Part,
        control: 50_000,
        depth: 1,
        raw_depth: 0,
    };
    let button = part(rect(300, 180, 680, 260));
    for (capped, with_renderer, recovers) in [
        (1, false, false),
        (2, true, false),
        (1, true, true),
        (1, true, false),
    ] {
        let (tx, rx) = channel();
        let (done, results) = channel();
        tx.send(test_parts_job(1, window, true)).unwrap();
        tx.send(test_parts_job(3, window, true)).unwrap();
        let mut sender = Some(tx);
        let mut calls = Vec::new();
        let mut env = FakePartsEnv {
            capped: Some(capped),
            renderers: if with_renderer {
                HashMap::from([(1, vec![(hwnd_of(2), area)])])
            } else {
                HashMap::new()
            },
            ..FakePartsEnv::new(|clock: &mut Instant, hwnd: HWND, _, deadline| {
                let id = hwnd.0 as usize as u64;
                calls.push(id);
                match id {
                    1 => Some(vec![part(rect(20, 150, 220, 220))]),
                    2 if capped == 2 => Some(Vec::new()),
                    2 if calls.len() == 2 => {
                        sender
                            .as_ref()
                            .unwrap()
                            .send(test_parts_job(1, window, false))
                            .unwrap();
                        *clock = deadline;
                        None
                    }
                    2 if recovers => Some(vec![button]),
                    2 => {
                        *clock = deadline;
                        None
                    }
                    3 => {
                        sender.take();
                        None
                    }
                    _ => unreachable!(),
                }
            })
        };
        parts_worker_with(&mut env, &rx, &done, &AtomicU64::new(0));
        let first = results.try_recv().unwrap().outcome;
        if with_renderer && capped == 1 {
            assert_eq!(calls, [1, 2, 1, 2, 3]);
            assert!(matches!(first, Outcome::Later));
            let Outcome::Tree(tree) = results.try_recv().unwrap().outcome else {
                panic!("no retry tree")
            };
            assert_eq!(tree.zones().any(|z| z.rect == button.rect), recovers);
        } else {
            assert_eq!(
                calls,
                if with_renderer {
                    vec![1, 2, 3]
                } else {
                    vec![1, 3]
                }
            );
            assert!(matches!(first, Outcome::Tree(_)));
        }
    }
}

#[test]
fn shared_deadline_bounds_host_and_embedded_renderers_and_keeps_host_snapshot() {
    let window = rect(0, 0, 1000, 800);
    let host_id = 10u64;
    let r1_id = 11u64;
    let r2_id = 12u64;
    let r1_area = rect(250, 0, 620, 800);
    let r2_area = rect(630, 0, 1000, 800);
    let host_btn = rect(20, 150, 220, 220);
    let late_r1_btn = rect(300, 150, 500, 220);

    let (tx, rx) = channel();
    let (done_tx, done_rx) = channel();
    let session = AtomicU64::new(0);
    tx.send(test_parts_job(host_id, window, false)).unwrap();

    let t0 = Instant::now();
    let (done, budgets, r2_called) = std::thread::scope(|scope| {
        let session_ref = &session;
        let worker = scope.spawn(move || {
            let mut budgets = Vec::new();
            let mut r2_called = false;
            let mut env = FakePartsEnv {
                now: t0,
                retry_gap: Duration::from_secs(10),
                renderers: HashMap::from([(
                    host_id,
                    vec![(hwnd_of(r1_id), r1_area), (hwnd_of(r2_id), r2_area)],
                )]),
                ..FakePartsEnv::new(
                    |clock: &mut Instant, hwnd: HWND, _area: Rect, deadline: Instant| {
                        let id = hwnd.0 as usize as u64;
                        let remaining = deadline.saturating_duration_since(*clock);
                        budgets.push((id, remaining));
                        if id == host_id {
                            // Host takes 140 ms (within 150 ms DEADLINE) and succeeds.
                            *clock += Duration::from_millis(140);
                            Some(vec![part(50_000, host_btn, 1)])
                        } else if id == r1_id {
                            // Renderer takes 20 ms (160 ms total > 150 ms DEADLINE), returning late.
                            *clock += Duration::from_millis(20);
                            Some(vec![part(50_030, r1_area, 1), part(50_000, late_r1_btn, 2)])
                        } else {
                            r2_called = true;
                            Some(vec![part(50_030, r2_area, 1)])
                        }
                    },
                )
            };
            parts_worker_with(&mut env, &rx, &done_tx, session_ref);
            (budgets, r2_called)
        });
        let first = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(tx);
        let (budgets, r2_called) = worker.join().unwrap();
        (first, budgets, r2_called)
    });

    // Host snapshot gets full DEADLINE; renderer 1 gets only the remaining 10 ms.
    assert_eq!(
        budgets,
        [
            (host_id, crate::uia::DEADLINE),
            (r1_id, Duration::from_millis(10)),
        ]
    );
    assert!(
        !r2_called,
        "second renderer must not run once deadline passed"
    );
    // Successful host snapshot is kept, while the late renderer result is rejected.
    let Outcome::Tree(tree) = done.outcome else {
        panic!("expected host tree to be kept");
    };
    assert_eq!(
        tree.chain(Point { x: 100, y: 180 }).last().map(|z| z.rect),
        Some(host_btn)
    );
    assert!(
        !tree.zones().any(|z| z.rect == late_r1_btn),
        "late renderer result past the shared deadline must be rejected"
    );
}

#[test]
fn waiting_hover_preempts_prefetch_embedded_renderer_work() {
    let window = rect(0, 0, 1000, 800);
    let webview_id = 20u64;
    let renderer_id = 21u64;
    let explorer_id = 30u64;
    let explorer_btn = rect(40, 150, 240, 220);
    let webview_btn = rect(300, 150, 500, 220);

    let (tx, rx) = channel();
    let (done_tx, done_rx) = channel();
    let session = AtomicU64::new(0);
    // Start with a background prefetch of a WebView2 host.
    tx.send(test_parts_job(webview_id, window, true)).unwrap();

    let mut tx_from_host = Some(tx.clone());
    let outcomes = std::thread::scope(|scope| {
        let session_ref = &session;
        let worker = scope.spawn(move || {
            let mut call_order = Vec::new();
            let mut env = FakePartsEnv {
                renderers: HashMap::from([(webview_id, vec![(hwnd_of(renderer_id), window)])]),
                ..FakePartsEnv::new(
                    |clock: &mut Instant, hwnd: HWND, _area: Rect, _deadline: Instant| {
                        let id = hwnd.0 as usize as u64;
                        *clock += Duration::from_millis(5);
                        call_order.push(id);
                        if id == webview_id {
                            // While the prefetch's host snapshot runs, the user hovers Explorer.
                            if let Some(sender) = tx_from_host.take() {
                                sender
                                    .send(test_parts_job(explorer_id, window, false))
                                    .unwrap();
                            }
                            Some(vec![part(50_033, window, 1)])
                        } else if id == explorer_id {
                            Some(vec![part(50_000, explorer_btn, 1)])
                        } else if id == renderer_id {
                            Some(vec![part(50_030, window, 1), part(50_000, webview_btn, 2)])
                        } else {
                            None
                        }
                    },
                )
            };
            parts_worker_with(&mut env, &rx, &done_tx, session_ref);
            call_order
        });
        let first = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let second = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        // Now the user hovers the WebView2 window later; it must run and read the renderer.
        tx.send(test_parts_job(webview_id, window, false)).unwrap();
        let third = done_rx.recv_timeout(Duration::from_secs(1)).ok();
        drop(tx);
        let calls = worker.join().unwrap();
        (first, second, third, calls)
    });

    // Explorer's hover must run BEFORE the prefetch's embedded renderer.
    assert_eq!(
        outcomes.3,
        [webview_id, explorer_id, webview_id, renderer_id]
    );
    assert_eq!(outcomes.0.id, webview_id);
    assert!(matches!(outcomes.0.outcome, Outcome::Later));
    assert_eq!(outcomes.1.id, explorer_id);
    assert!(matches!(outcomes.1.outcome, Outcome::Tree(_)));
    let third = outcomes
        .2
        .expect("hovered WebView2 must run after deferral");
    assert_eq!(third.id, webview_id);
    let Outcome::Tree(tree) = third.outcome else {
        panic!("expected hovered WebView2 tree");
    };
    assert_eq!(
        tree.chain(Point { x: 400, y: 180 }).last().map(|z| z.rect),
        Some(webview_btn)
    );
}

#[test]
fn cold_embedded_renderer_retries_even_when_native_sidebar_makes_tree_non_sparse() {
    let window = rect(0, 0, 1200, 800);
    let sidebar_btn1 = rect(20, 140, 220, 210);
    let sidebar_btn2 = rect(20, 230, 220, 300);
    let host_parts = vec![part(50_000, sidebar_btn1, 1), part(50_000, sidebar_btn2, 1)];
    let inset_area = rect(260, 60, 1200, 800);
    let webview_card = rect(320, 140, 900, 340);

    let app_id = 40u64;
    let rend_id = 41u64;
    // Sanity check: the native sidebar alone makes the combined tree non-sparse.
    let combined = ZoneTree::new(
        window,
        host_parts
            .iter()
            .copied()
            .chain([part(50_030, inset_area, 1)]),
    );
    assert!(
        !sparse(&combined),
        "native sidebar makes whole-window sparse() return false"
    );

    let (tx, rx) = channel();
    let (done_tx, done_rx) = channel();
    let session = AtomicU64::new(0);

    // 1. Prefetch while the inset renderer is cold: must defer (Outcome::Later), not
    // finalize the host-only tree.
    tx.send(test_parts_job(app_id, window, true)).unwrap();
    let (prefetch_out, hover_initial, hover_retry, rend_calls) = std::thread::scope(|scope| {
        let session_ref = &session;
        let worker = scope.spawn(move || {
            let mut rend_calls = 0usize;
            let mut env = FakePartsEnv {
                renderers: HashMap::from([(app_id, vec![(hwnd_of(rend_id), inset_area)])]),
                ..FakePartsEnv::new(
                    |clock: &mut Instant, hwnd: HWND, _area: Rect, _deadline: Instant| {
                        *clock += Duration::from_millis(5);
                        let id = hwnd.0 as usize as u64;
                        if id == app_id {
                            Some(host_parts.clone())
                        } else if id == rend_id {
                            rend_calls += 1;
                            // Attempts 1 (prefetch) and 2 (initial hover): cold bare Document.
                            // Attempt 3 (idle-gap retry): warm with real interior controls.
                            if rend_calls < 3 {
                                Some(vec![part(50_030, inset_area, 1)])
                            } else {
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
            parts_worker_with(&mut env, &rx, &done_tx, session_ref);
            rend_calls
        });
        let prefetch_out = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();

        // 2. Hover the same window: initial tree publishes immediately, then one idle-gap
        // retry delivers the warmed-up inset WebView2 card.
        tx.send(test_parts_job(app_id, window, false)).unwrap();
        let hover_initial = done_rx.recv_timeout(Duration::from_secs(1)).ok();
        let hover_retry = done_rx.recv_timeout(Duration::from_secs(1)).ok();
        drop(tx);
        (
            prefetch_out,
            hover_initial,
            hover_retry,
            worker.join().unwrap(),
        )
    });

    assert_eq!(prefetch_out.id, app_id);
    assert!(
        matches!(prefetch_out.outcome, Outcome::Later),
        "cold embedded renderer prefetch must be deferred even when host sidebar is non-sparse"
    );

    let hover_initial = hover_initial.expect("initial hover tree");
    assert_eq!(hover_initial.id, app_id);
    let Outcome::Tree(initial_tree) = hover_initial.outcome else {
        panic!("expected initial hover tree");
    };
    assert_eq!(
        initial_tree
            .chain(Point { x: 100, y: 170 })
            .last()
            .map(|z| z.rect),
        Some(sidebar_btn1)
    );
    assert!(!initial_tree.zones().any(|z| z.rect == webview_card));

    let hover_retry = hover_retry.expect("idle-gap retry tree with warmed-up renderer");
    assert_eq!(hover_retry.id, app_id);
    let Outcome::Tree(retry_tree) = hover_retry.outcome else {
        panic!("expected retry tree");
    };
    assert_eq!(
        retry_tree
            .chain(Point { x: 500, y: 200 })
            .last()
            .map(|z| z.rect),
        Some(webview_card)
    );
    assert_eq!(
        rend_calls, 3,
        "prefetch + initial hover + single idle retry"
    );
}
