use super::*;

/// A host that already covers the renderer with a Document needs no second COM read.
/// Return the retry flag and number of renderers with useful content.
#[track_caller]
fn document_coverage(
    window: Rect,
    renderer: (HWND, Rect),
    host: &[Zone],
    start: Instant,
) -> (bool, usize) {
    let WindowSnapshot::Done {
        embedded_incomplete,
        useful_renderers,
        ..
    } = snapshot_window_parts(
        WindowKind::Other,
        window,
        window,
        100,
        &mut Vec::new(),
        &[renderer],
        start,
        start + crate::uia::DEADLINE,
        || false,
        |target, _, _, _, _| {
            assert!(target.is_none(), "unexpected renderer snapshot");
            (Ok(complete(host.to_vec())), start)
        },
    )
    else {
        panic!("expected host snapshot");
    };
    (embedded_incomplete, useful_renderers)
}

#[test]
fn overlapping_native_sibling_does_not_mark_bare_host_document_warm() {
    let window = rect(0, 0, 1200, 800);
    let inset_area = rect(260, 60, 1200, 800);
    let sidebar_btn = rect(20, 140, 220, 210);
    // Native host siblings overlapping the bare WebView2 Document area (60x100 px and a
    // sibling container with a deeper child) must NOT count as renderer content.
    let overlap_before = rect(300, 120, 360, 220);
    let overlap_after_box = rect(400, 120, 480, 240);
    let overlap_after_child = rect(410, 130, 470, 230);
    let webview_card = rect(520, 180, 960, 380);

    let cold_host = vec![
        part(50_033, window, 1),
        part(50_000, sidebar_btn, 2),
        part(50_000, overlap_before, 2),
        part(50_030, inset_area, 2),
        part(50_033, overlap_after_box, 2),
        part(50_000, overlap_after_child, 3),
    ];
    let mut warm_host = cold_host.clone();
    warm_host.insert(4, part(50_026, webview_card, 3));
    let coverage = |parts: &[Zone]| {
        document_coverage(window, (hwnd_of(99), inset_area), parts, Instant::now())
    };
    assert_eq!(coverage(&cold_host), (true, 0));
    let raw = |rect, parent, control| snip_geometry::RawPart {
        rect,
        parent,
        control,
        skip: false,
    };
    // Clipping drops empty wrappers but must preserve which children belong to the document.
    for warm in [false, true] {
        let mut tree = vec![raw(window, None, 50_033), raw(inset_area, Some(0), 50_030)];
        if warm {
            tree.extend([
                raw(Rect::default(), Some(1), 50_026),
                raw(webview_card, Some(2), 50_026),
            ]);
        }
        let parent = tree.len();
        tree.push(raw(Rect::default(), Some(0), 50_033));
        tree.push(raw(rect(300, 120, 380, 220), Some(parent), 50_000));
        let clipped = snip_geometry::clip_parts_to_ancestors(window, &tree, ZoneScale::new(100));
        assert_eq!(
            coverage(&clipped),
            (!warm, usize::from(warm)),
            "clipped warm={warm}"
        );
    }
    // The worker retries and delivers the Document's own descendant once warm.
    let app_id = 86u64;
    let rend_id = 87u64;
    let (tx, rx) = channel();
    let (done_tx, done_rx) = channel();
    let session = AtomicU64::new(0);
    tx.send(test_parts_job(app_id, window, false)).unwrap();

    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let mut calls = Vec::new();
            let mut env = FakePartsEnv {
                renderers: HashMap::from([(app_id, vec![(hwnd_of(rend_id), inset_area)])]),
                ..FakePartsEnv::new(|clock: &mut Instant, hwnd: HWND, _, _| {
                    *clock += Duration::from_millis(5);
                    let id = hwnd.0 as usize as u64;
                    calls.push(id);
                    if id != app_id {
                        None
                    } else if calls.len() == 1 {
                        Some(cold_host.clone())
                    } else {
                        Some(warm_host.clone())
                    }
                })
            };
            parts_worker_with(&mut env, &rx, &done_tx, &session);
            calls
        });
        let initial = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let retry = done_rx.recv_timeout(Duration::from_secs(1)).ok();
        drop(tx);
        assert_eq!(worker.join().unwrap(), [app_id, app_id]);
        assert!(matches!(initial.outcome, Outcome::Tree(_)));
        let retry = retry.expect("bare host Document with overlapping sibling must retry");
        let Outcome::Tree(retry_tree) = retry.outcome else {
            panic!("expected retry tree");
        };
        assert_eq!(
            retry_tree
                .chain(Point { x: 600, y: 240 })
                .last()
                .map(|z| z.rect),
            Some(webview_card)
        );
    });
}

#[test]
fn only_aligned_stacks_or_selectable_rows_count_as_page_content() {
    let window = rect(0, 0, 800, 600);
    let row = rect(100, 200, 200, 224);
    let group = |depth| part(50_026, row, depth);
    let doc = part(50_030, window, 1);
    let two_rows = [
        doc,
        part(50_026, rect(12, 120, 788, 156), 2),
        part(50_026, rect(12, 156, 788, 192), 2),
    ];
    // Widths 100/96/104 are within 4 px of the first row, but span 8 px across the set.
    let wide_spread_rows = [
        doc,
        part(50_026, rect(100, 120, 200, 156), 2),
        part(50_026, rect(101, 156, 197, 192), 2),
        part(50_026, rect(102, 192, 206, 228), 2),
    ];
    // Widths 102/100/100 at lefts 100/101/102 span only 2 px across both left and width,
    // even though the leftmost row is wider than the others.
    let tight_spread_rows = [
        doc,
        part(50_026, rect(100, 120, 202, 156), 2),
        part(50_026, rect(101, 156, 201, 192), 2),
        part(50_026, rect(102, 192, 202, 228), 2),
    ];
    let three_group_rows = [
        doc,
        part(50_026, rect(12, 120, 788, 156), 2),
        part(50_026, rect(13, 156, 789, 192), 2),
        part(50_026, rect(12, 192, 788, 228), 2),
    ];
    for (case, parts, cold) in [
        ("single group", &[doc, group(2)][..], true),
        (
            "nested duplicates",
            &[doc, group(2), group(3), group(4)],
            true,
        ),
        ("only two rows", &two_rows, true),
        ("8 px spread", &wide_spread_rows, true),
        ("2 px spread", &tight_spread_rows, false),
        ("aligned", &three_group_rows, false),
    ] {
        assert_eq!(
            sparse(&ZoneTree::new(window, parts.iter().copied())),
            cold,
            "{case}"
        );
        let state = host_document_state(window, parts, &[]);
        assert!(
            matches!(
                (state, cold),
                (HostDocument::Sparse, true) | (HostDocument::Warm, false)
            ),
            "{case}"
        );
    }
    assert!(sparse(&ZoneTree::new(window, [group(1)])));
    for control in [50_007, 50_011, 50_024, 50_029] {
        let item = part(control, row, 2);
        assert!(
            !sparse(&ZoneTree::new(window, [item])),
            "control {control} row must stay non-sparse"
        );
        assert!(
            matches!(
                host_document_state(window, &[doc, item], &[]),
                HostDocument::Warm
            ),
            "control {control} row inside Document must mark it warm"
        );
    }
}

#[test]
fn page_bounds_match_the_full_tree_even_with_fractional_client_rounding() {
    let frame = rect(129, 120, 2031, 1641);
    let client = child_zone(rect(131, 120, 2029, 1639));
    let renderer = rect(137, 240, 2024, 1634);
    let pane = rect(131, 240, 2030, 1640);
    assert_eq!(page_bounds(renderer, frame, &[client], 150), pane);
    let sidebar = Rect {
        left: 320,
        ..renderer
    };
    assert_eq!(page_bounds(sidebar, frame, &[client], 150), sidebar);
}

#[test]
fn prefetched_browser_includes_the_favourites_row_up_to_the_delivered_page() {
    let window = rect(0, 0, 2000, 1300);
    let bounds = rect(0, 117, 2000, 1300);
    let page = BrowserPage {
        bounds,
        zones: vec![part(50_030, bounds, 1)],
        native_count: 0,
        placement: 100.into(),
    };
    let tree = page
        .with_controls(
            window,
            vec![
                part(50_018, rect(4, 0, 1862, 42), 1),
                part(50_021, rect(0, 42, 2000, 82), 1),
                part(50_000, rect(66, 85, 147, 114), 1),
            ],
        )
        .unwrap();
    let chain = tree.chain(Point { x: 90, y: 98 });
    assert_eq!(chain[1].rect, rect(0, 0, 2000, 117));
    assert_eq!(chain[2].rect, rect(0, 82, 2000, 117));
    assert_eq!(chain[3].control, 50_000);
    assert_eq!(tree.chain(Point { x: 90, y: 117 })[1].rect, bounds);
}

#[test]
fn browser_controls_leave_every_chain_inside_the_page_as_it_was() {
    // Edge at 150 %: the client child window, the page area around the renderer,
    // the document collapsing into it, a card with a button.
    let window = rect(129, 120, 2031, 1641);
    let page = BrowserPage {
        bounds: rect(131, 240, 2030, 1640),
        zones: vec![
            child_zone(rect(131, 120, 2029, 1639)),
            part(50_033, rect(131, 240, 2030, 1640), 1),
            part(50_030, rect(137, 240, 2024, 1634), 1),
            part(50_026, rect(423, 312, 850, 501), 1),
            part(50_000, rect(447, 409, 560, 450), 1),
        ],
        native_count: 1,
        placement: 150.into(),
    };
    let early = ZoneTree::at_scale(window, page.zones.iter().copied(), ZoneScale::new(150));
    let controls = vec![
        // The browser's root pane holds the page: left out.
        part(50_033, rect(131, 120, 2030, 1640), 1),
        part(50_033, rect(131, 120, 2030, 240), 1),
        part(50_021, rect(131, 180, 2030, 240), 1),
        part(50_000, rect(143, 186, 197, 234), 1),
        part(50_019, rect(179, 120, 563, 182), 1),
        // A second read of the page, scrolled: left out.
        part(50_026, rect(423, 300, 850, 489), 1),
    ];
    let late = page.with_controls(window, controls).unwrap();
    // A tab item and a toolbar are enough to recover the missing strip.
    assert_eq!(late.chain(Point { x: 900, y: 145 })[2].control, 50_018);
    assert_eq!(late.len(), early.len() + 5);
    for y in (240..1640).step_by(7) {
        for x in (131..2030).step_by(7) {
            let p = Point { x, y };
            assert_eq!(late.chain(p), early.chain(p), "at {p:?}");
        }
    }
    let back = late.chain(Point { x: 160, y: 205 });
    assert_eq!(back.last().unwrap().control, 50_000);
}

#[test]
fn a_prefetched_page_stays_available_while_browser_controls_load() {
    let (mut source, native, done_tx, requests) = source_with_parts();
    source.begin_session(Arc::new(|| {}));
    let window = rect(0, 0, 1200, 900);
    let interior = rect(64, 144, 1136, 836);
    let card = part(50_026, rect(160, 190, 450, 320), 1);
    source.prefetch(77, window);
    let ahead = requests.try_recv().unwrap();
    let body = Point { x: 200, y: 210 };
    source.request_at(77, window, body);
    assert_eq!(requests.try_recv().unwrap().stage, Stage::Parts);
    finish(
        &done_tx,
        &ahead,
        Outcome::Page(ZoneTree::new(window, [card]), interior),
    );
    assert!(source.poll());
    assert_eq!(source.request_at(77, window, body), Some(interior));
    assert!(requests.try_recv().is_err());
    for _ in 0..2 {
        assert_eq!(
            source.request_at(77, window, Point { x: 200, y: 130 }),
            None
        );
    }
    assert!(requests.try_recv().is_err(), "already loading the browser");
    finish(
        &done_tx,
        &native.try_recv().unwrap(),
        Outcome::Tree(ZoneTree::new(window, [])),
    );
    source.poll();
    assert_eq!(
        source.get(77).unwrap().chain(body).last().unwrap().rect,
        card.rect
    );
    let tab = Zone {
        rect: rect(0, 0, 150, 40),
        control: 50_019,
        ..card
    };
    // The 64 DIP approach is still a fallback if the first fetch fails.
    finish(
        &done_tx,
        &Job {
            stage: Stage::Browser,
            ..ahead
        },
        Outcome::Later,
    );
    source.poll();
    source.request_at(77, window, Point { x: 200, y: 130 });
    let browser = requests.try_recv().unwrap();
    assert_eq!(browser.stage, Stage::Browser);
    let page = BrowserPage {
        bounds: rect(0, 80, 1200, 900),
        zones: vec![card],
        native_count: 0,
        placement: 100.into(),
    };
    let moved = Zone {
        rect: rect(180, 195, 470, 325),
        ..card
    };
    let tree = page.with_controls(window, vec![tab, moved]).unwrap();
    assert_eq!(tree.chain(body).last().unwrap().rect, card.rect);
    finish(&done_tx, &browser, Outcome::Tree(tree));
    assert!(source.poll());
    assert_eq!(source.get(77).unwrap().len(), 3);
    assert_eq!(
        source
            .get(77)
            .unwrap()
            .chain(Point { x: 70, y: 20 })
            .last()
            .unwrap()
            .rect,
        tab.rect
    );
    assert_eq!(source.request_at(77, window, body), None);
    assert!(requests.try_recv().is_err());
}

#[test]
fn a_full_browser_toolbar_does_not_count_as_page_content() {
    let w = rect(0, 0, 1800, 1200);
    let mut parts: Vec<_> = (0..30)
        .map(|i| part(50_000, rect(i * 50, 40, i * 50 + 48, 88), 2))
        .collect();
    parts.push(child_zone(rect(0, 110, 1800, 1200)));
    assert!(sparse(&ZoneTree::new(w, parts.iter().copied())));
    parts.push(part(50_007, rect(40, 200, 800, 400), 3));
    assert!(!sparse(&ZoneTree::new(w, parts)));
}

#[test]
fn a_short_browser_with_only_chrome_and_a_document_still_needs_page_parts() {
    // A 120 px header in a 720 px window exceeds the top eighth.
    // Neither the header nor the empty page is evidence of page content.
    let w = rect(-1200, 0, 0, 720);
    let page = rect(-1200, 120, 0, 720);
    let mut native = vec![
        part(50_040, rect(-1200, 0, 0, 120), 1),
        part(50_021, rect(-1200, 60, 0, 120), 1),
        part(50_000, rect(-1190, 66, -1142, 114), 1),
        part(50_030, page, 1),
    ];
    assert!(sparse(&ZoneTree::new(w, native.iter().copied())));
    let job = PanelJob {
        grid: Arc::new(LumaGrid {
            size: w.size(),
            luma: (0..1200 * 720)
                .map(|p| if p % 1200 < 300 { 24 } else { 28 })
                .collect(),
        }),
        bounds: w,
        above: vec![],
        native: PanelNative {
            zones: Arc::from(native.as_slice()),
            original: None,
        },
        cards: Vec::new(),
    };
    let Outcome::Panels(tree, _, _) = job.detect(w, 100) else {
        panic!("no panels")
    };
    let inside = tree.chain(Point { x: -1100, y: 300 });
    assert_eq!(inside[1].rect, page);
    assert_eq!(inside[2].rect, rect(-1200, 120, -900, 720));
    native.push(part(50_026, rect(-1160, 150, -850, 330), 1));
    assert!(!sparse(&ZoneTree::new(w, native)));
}

#[test]
fn picture_pass_preserves_a_web_menu_over_a_deeper_sidebar() {
    let w = rect(279, 227, 2625, 1397);
    let menu = rect(291, 873, 699, 1334);
    let row = rect(300, 1282, 690, 1325);
    let check = rect(300, 1236, 690, 1279);
    let scale = ZoneScale::new(150);
    let native = ZoneTree::at_scale(
        w,
        [
            part(50_026, rect(279, 227, 711, 1397), 2),
            part(50_026, rect(279, 294, 710, 1330), 3),
            part(50_026, rect(291, 606, 695, 1330), 4),
            part(50_008, rect(291, 1122, 695, 1330), 5),
            part(50_026, menu, 2),
            part(50_009, menu, 3),
            part(50_026, menu, 4),
            part(50_011, row, 5),
            part(50_002, check, 5),
            part(50_000, rect(300, 400, 480, 480), 2),
        ],
        scale,
    );
    let card = rect(1100, 500, 1600, 850);
    let mut layout = picture_layout(&native, &[card]);
    layout.placement = 150.into();
    let Outcome::Panels(tree, _, _) = layout.place(w) else {
        unreachable!()
    };
    assert_eq!(default_hit(&tree, 1300, 700), card);
    for t in [&native, &tree] {
        let mut chain = t.chain(Point { x: 495, y: 1303 });
        let mut level = snip_geometry::ZoneLevel::default();
        assert_eq!(level.build(&mut chain, scale).unwrap().rect, row);
        assert_eq!(level.wheel(&chain, 1).unwrap().rect, menu);
        assert_eq!(
            t.chain(Point { x: 495, y: 1257 }).last().unwrap().rect,
            check
        );
    }
}

#[test]
fn a_label_only_browser_page_keeps_picture_fallback_when_controls_fail() {
    let w = rect(0, 0, 800, 600);
    let page = rect(0, 90, 800, 600);
    let label = part(50_020, rect(300, 180, 600, 240), 2);
    for outcome in [Outcome::Nothing, Outcome::Later, Outcome::Stale] {
        let (mut source, _, done, jobs) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        source.prefetch(42, w);
        let job = jobs.try_recv().unwrap();
        let tree = ZoneTree::new(w, [part(50_030, page, 1), label]);
        finish(&done, &job, Outcome::Page(tree, page));
        assert!(source.poll());
        assert!(!source.needs_panels(42));
        finish(
            &done,
            &Job {
                stage: Stage::Browser,
                ..job
            },
            outcome,
        );
        assert!(source.poll());
        assert!(source.needs_panels(42));
        assert_eq!(source.get(42).unwrap().zones().last(), Some(label));
    }
}

#[test]
fn before_first_light_a_page_is_ready_only_inside_its_current_interior() {
    let w = rect(0, 0, 1200, 900);
    let page = rect(64, 144, 1136, 836);
    let button = part(50_000, rect(180, 190, 450, 320), 2);
    let tree = ZoneTree::new(w, [part(50_030, rect(0, 80, 1200, 900), 1), button]);
    let body = Point { x: 200, y: 210 };
    for p in [
        body,
        Point { x: 64, y: 144 },
        Point { x: 1135, y: 835 },
        Point { x: 63, y: 210 },
        Point { x: 200, y: 143 },
        Point { x: 1136, y: 210 },
        Point { x: 200, y: 836 },
    ] {
        let (mut source, _children, done, jobs) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        source.request_at(77, w, body);
        let job = jobs.try_recv().unwrap();
        finish(&done, &job, Outcome::Page(tree.clone(), page));

        // A move after the request can put the pointer beside the toolbar.
        let inside = page.contains(p);
        assert_eq!(source.poll_before_window(77, p), inside);
        assert_eq!(source.poll(), !inside);
        assert_eq!(source.request_at(77, w, p), inside.then_some(page));
        assert!(
            jobs.try_recv().is_err(),
            "the browser read is already queued"
        );
        assert_eq!(
            source.get(77).unwrap().chain(body).last().unwrap().rect,
            button.rect
        );
    }
}

#[test]
fn latest_hover_precedes_browser_controls_then_prefetched_windows() {
    // A source with no workers: the test takes the parts worker's jobs.
    let (mut source, _children_jobs, done_tx, parts_jobs) = source_with_parts();
    source.begin_session(Arc::new(|| {}));
    let (a, b, c) = (
        rect(0, 0, 400, 300),
        rect(500, 0, 900, 300),
        rect(0, 400, 400, 700),
    );
    source.prefetch(1, a);
    source.prefetch(2, b);
    source.prefetch(2, b);
    // The pointer reaches window 2 while it waits ahead: asked again, as a request (once),
    // then crosses on to window 3.
    source.request(2, b);
    source.request(2, b);
    source.request(3, c);
    source.prefetch(3, c);
    let (mut queued, mut ahead) = (None, VecDeque::new());
    let hover = next_parts_job(&parts_jobs, &done_tx, &mut queued, &mut ahead).unwrap();
    assert_eq!((hover.id, hover.ahead), (3, false));
    assert!(matches!(
        source.done.try_recv(),
        Ok(Done {
            id: 2,
            outcome: Outcome::Later,
            ..
        })
    ));
    queue_browser(&mut ahead, &hover);
    for expected in [(3, Stage::Browser), (1, Stage::Parts), (2, Stage::Parts)] {
        let job = next_parts_job(&parts_jobs, &done_tx, &mut queued, &mut ahead).unwrap();
        assert_eq!(
            (job.id, job.stage, job.ahead),
            (expected.0, expected.1, true),
            "{expected:?}"
        );
    }
    assert!(parts_jobs.try_recv().is_err(), "nothing more was asked");
}
