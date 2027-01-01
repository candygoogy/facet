use super::*;

#[test]
fn mixed_dpi_card_keeps_the_button_bounds_on_the_higher_scale_screen() {
    let w = rect(-940, 0, 260, 900);
    let p = Point { x: 130, y: 220 };
    let screen = rect(0, 0, 1200, 900);
    for (x, edge) in [(18, 10), (8, -40)] {
        let placement = mixed_dpi_placement(100);
        let button = part(50_000, rect(x, 108, 242, 332), 1);
        let controls = [button, part(50_000, rect(30, 500, 210, 600), 1)];
        let native = placement.tree(w, controls);
        assert_eq!(native.chain(p).last().unwrap().rect, button.rect);
        let mut layout = picture_layout(&native, &[rect(edge, 100, 250, 340)]);
        layout.placement = placement;
        let Outcome::Panels(tree, _, _) = layout.place(w) else {
            unreachable!()
        };
        let mut chain = tree.chain(p);
        for z in chain.iter_mut().skip(1) {
            z.rect = z.rect.intersect(&screen).unwrap();
        }
        let hit = snip_geometry::ZoneLevel::default()
            .build(&mut chain, ZoneScale::new(150))
            .unwrap();
        assert_eq!(hit.rect, button.rect);
    }
}

fn panel_retry(
    w: Rect,
    grid: &Arc<LumaGrid>,
    before: ZoneTree,
    after: ZoneTree,
    panels_first: bool,
    check: impl FnOnce(&mut ZoneSource),
) {
    let (mut source, children, done, jobs) = source_with_parts();
    source.begin_session(Arc::new(|| {}));
    source.request_at(1, w, Point { x: 400, y: 220 });
    let host = jobs.try_recv().unwrap();
    let native = children.try_recv().unwrap();
    finish(&done, &native, Outcome::Tree(before));
    finish(&done, &host, Outcome::Nothing);
    source.poll();
    source.request_panels(1, w, grid, &[]);
    let scan = children.try_recv().unwrap();
    let panels = || finish(&done, &scan, scan.picture.as_ref().unwrap().detect(w, 100));
    if panels_first {
        panels();
        source.poll();
    }
    finish(&done, &host, Outcome::Tree(after));
    source.poll();
    if !panels_first {
        panels();
        source.poll();
    }
    let mut job = children
        .try_recv()
        .expect("late controls must re-place the cuts");
    assert!(job.picture.is_none(), "must not scan the pixels twice");
    let combined = job.recompose.take().unwrap().place(w);
    finish(&done, &job, combined);
    source.poll();
    check(&mut source);
    assert!(!source.pending(1));
    assert!(jobs.try_recv().is_err());
    assert!(children.try_recv().is_err());
}

#[test]
fn sparse_toolbar_and_picture_panes_survive_either_reply_order() {
    let w = rect(0, 0, 1000, 800);
    let grid = Arc::new(LumaGrid {
        size: w.size(),
        luma: (0..1000 * 800)
            .map(|p| if p % 1000 < 250 { 24 } else { 28 })
            .collect(),
    });
    let child = Zone {
        rect: rect(0, 100, 1000, 800),
        kind: ZoneKind::Child,
        control: 0,
        depth: 1,
        raw_depth: 0,
    };
    let top = Zone {
        rect: rect(100, 30, 220, 80),
        kind: ZoneKind::Part,
        control: 50_000,
        ..child
    };
    for bounds in [
        None,
        Some(rect(0, 100, 984, 800)),
        Some(rect(16, 110, 984, 792)),
    ] {
        let client = bounds.unwrap_or(child.rect);
        let document = bounds.map(|rect| Zone {
            rect,
            control: 50_030,
            ..top
        });
        for panels_first in [true, false] {
            let before = ZoneTree::new(w, [child]);
            let after = ZoneTree::new(w, [child, top].into_iter().chain(document));
            panel_retry(w, &grid, before, after, panels_first, |source| {
                let toolbar = Point { x: 150, y: 50 };
                source.request_at(1, w, toolbar);
                let tree = source.get(1).unwrap();
                assert_eq!(
                    tree.chain(toolbar).last().unwrap().rect,
                    top.rect,
                    "panels first = {panels_first}"
                );
                assert_eq!(
                    tree.chain(Point { x: 100, y: 300 }).last().unwrap().rect,
                    rect(client.left, client.top, 250, client.bottom)
                );
                assert_eq!(
                    tree.chain(Point { x: 400, y: 220 }).last().unwrap().rect,
                    rect(250, client.top, client.right, client.bottom)
                );
                assert_eq!(source.cache[&1].inferred_panels, Some(2));
            });
        }
    }
}

#[test]
fn pending_popup_defers_only_covered_panel_passes_until_the_final_bounds() {
    let window = rect(0, 0, 800, 600);
    let outer = rect(180, 0, 400, 600);
    let popup = rect(300, 0, 400, 600);
    let front = rect(380, 0, 640, 200);
    let other = rect(810, 0, 1200, 600);
    let grid = Arc::new(LumaGrid {
        size: window.size(),
        luma: (0..800 * 600)
            .map(|p| if p % 800 < 200 { 24 } else { 28 })
            .collect(),
    });
    for popup_first in [false, true] {
        let (mut source, jobs, tx, requests) = source_without_workers();
        source.windows_ahead();
        let req = requests.try_recv().unwrap();
        let list = [(1, front), (2, outer), (3, window), (4, other)]
            .into_iter()
            .map(|(id, bounds)| WindowInfo {
                id,
                bounds,
                title: String::new(),
            })
            .collect();
        req.publish(&tx, Outcome::Windows(list, vec![], vec![(2, outer)]));
        source.begin_session(Arc::new(|| {}));
        let narrow = || req.publish(&tx, Outcome::Popups(crate::Hugged(vec![(2, popup)])));
        if popup_first {
            narrow();
            source.poll();
        }
        for (id, bounds) in [(1, front), (3, window), (4, other)] {
            let mut entry = Entry::new(bounds);
            entry.children = State::Done;
            entry.parts = State::Done;
            entry.panel_native = Some(PanelNative::default());
            source.cache.insert(id, entry);
        }
        assert!(source.needs_panels(1), "in front of popup");
        assert!(source.needs_panels(4), "outside popup");
        if !popup_first {
            assert!(!source.needs_panels(3));
            source.request_panels(3, window, &grid, &[front, outer]);
            assert!(jobs.try_recv().is_err());
            narrow();
            assert!(source.poll());
        }
        assert!(source.needs_panels(3));
        // A settled hover may still have the previous list until the next hit test.
        source.request_panels(3, window, &grid, &[front, outer]);
        source.request_panels(3, window, &grid, &[front, popup]);
        let job = jobs.try_recv().unwrap();
        assert!(jobs.try_recv().is_err());
        let picture = job.picture.as_ref().unwrap();
        assert_eq!(picture.above, [front, popup]);
        let mut old = test_parts_job(3, window, false);
        old.session = job.session.wrapping_sub(1);
        old.stage = Stage::Panels;
        finish(&tx, &old, Outcome::Nothing);
        source.poll();
        assert!(source.pending(3));
        finish(&tx, &job, picture.detect(window, 100));
        assert!(source.poll());
        assert_eq!(
            source.get(3).unwrap().chain(Point { x: 25, y: 200 })[1].rect,
            rect(0, 0, 200, 600)
        );
        assert!(!source.needs_panels(3));
    }
}

#[test]
fn sidebar_buttons_and_drawn_workspace_cards_are_selectable_together() {
    let w = rect(0, 0, 800, 600);
    let card = rect(300, 150, 700, 450);
    let button = part(50_000, rect(20, 100, 160, 180), 1);
    let next = child_zone(rect(20, 320, 160, 400));
    let tree = ZoneTree::new(w, [button, next]);
    assert!(!sparse(&tree), "no provider retry");
    let (tx, rx) = channel();
    finish(&tx, &test_parts_job(42, w, false), Outcome::Tree(tree));
    let (native, _) = rx.recv().unwrap().panel_native.expect("drawn workspace");
    let grid = Arc::new(LumaGrid {
        size: w.size(),
        luma: (0..800 * 600)
            .map(|p| {
                let at = Point {
                    x: p % 800,
                    y: p / 800,
                };
                if card.contains(at) || button.rect.contains(at) {
                    80
                } else if at.x < 190 {
                    24
                } else {
                    40
                }
            })
            .collect(),
    });
    let job = PanelJob {
        bounds: w,
        grid,
        native,
        above: vec![],
        cards: vec![],
    };
    let Outcome::Panels(tree, _, _) = job.detect(w, 100) else {
        panic!("no panes")
    };
    let mut chain = tree.chain(Point { x: 500, y: 200 });
    let mut level = snip_geometry::ZoneLevel::default();
    assert_eq!(
        level.build(&mut chain, ZoneScale::new(100)).unwrap().rect,
        card
    );
    assert_eq!(level.wheel(&chain, 1).unwrap().rect, rect(190, 0, 800, 600));
    assert_eq!(level.wheel(&chain, -1).unwrap().rect, card);
    let path = tree.chain(Point { x: 80, y: 140 });
    assert_eq!(path.last().unwrap().control, button.control);
    assert_eq!(path.last().unwrap().rect, button.rect);
}

fn picture_tree(tree: &ZoneTree, panes: &[Rect]) -> ZoneTree {
    let Outcome::Panels(result, _, _) = picture_layout(tree, panes).place(tree.window().rect)
    else {
        unreachable!()
    };
    result
}

#[test]
fn inferred_cards_respect_each_native_control_and_keep_the_gaps() {
    let w = rect(0, 0, 800, 600);
    let button = part(50_000, rect(20, 10, 160, 70), 1);
    let fill = rect(24, 14, 156, 66);
    let card = rect(20, 190, 160, 340);
    let rail = [
        part(50_000, rect(20, 100, 160, 160), 1),
        part(50_000, rect(20, 420, 160, 480), 1),
    ];
    let native = ZoneTree::new(w, [button, rail[0], rail[1]]);
    let layout = picture_layout(&native, &[fill, card]);
    let Outcome::Panels(tree, _, mut layout) = layout.place(w) else {
        unreachable!()
    };
    assert_eq!(default_hit(&tree, 80, 40), button.rect);
    assert_eq!(default_hit(&tree, 80, 250), card);
    layout.native = PanelNative::from_tree(&ZoneTree::new(w, rail)).unwrap();
    let Outcome::Panels(tree, _, _) = layout.place(w) else {
        unreachable!()
    };
    assert_eq!(
        default_hit(&tree, 80, 40),
        fill,
        "original cuts survive placement"
    );
}

#[test]
fn mixed_snap_starts_at_the_lit_button_and_keeps_drawn_card_edges() {
    let w = rect(0, 0, 800, 600);
    let button = rect(20, 100, 180, 260);
    let card = rect(300, 150, 700, 450);
    let native = ZoneTree::new(
        w,
        [
            part(50_000, button, 1),
            part(50_000, rect(20, 340, 180, 420), 1),
        ],
    );
    let tree = picture_tree(&native, &[rect(15, 95, 185, 265), card]);
    let targets: Vec<_> = tree.snap_targets().collect();
    assert_eq!(targets, [button, rect(20, 340, 180, 420), card]);
    for r in [button, card] {
        let press = Point { x: r.left, y: 180 };
        assert_eq!(default_hit(&tree, press.x, press.y), r);
        let start = snip_geometry::snap_start_point(press, 6, 28, &targets, |_, _| None);
        assert_eq!(start.x, Some(r.left));
    }
}

#[test]
fn divider_keeps_native_hits_even_when_a_label_crosses_the_cut() {
    let w = rect(0, 0, 800, 600);
    let button = part(50_000, rect(20, 100, 160, 180), 1);
    let tree = ZoneTree::new(
        w,
        [
            part(50_020, rect(100, 110, 230, 160), 1),
            button,
            part(50_000, rect(20, 320, 160, 400), 1),
        ],
    );
    assert_eq!(default_hit(&tree, 120, 130), button.rect);
    let placed = picture_tree(&tree, &[rect(0, 0, 190, 600), rect(190, 0, 800, 600)]);
    assert_eq!(default_hit(&placed, 120, 130), button.rect);
}

#[test]
fn dividers_and_card_edges_preserve_native_button_and_label_hits() {
    let w = rect(0, 0, 800, 600);
    let card = rect(300, 150, 700, 450);
    let left = rect(0, 0, 190, 600);
    let right = rect(190, 0, 800, 600);
    for height in [32, 60] {
        let controls = [
            part(50_000, rect(20, 100, 160, 100 + height), 1),
            part(50_000, rect(20, 420, 160, 420 + height), 1),
        ];
        let with_labels = |labels: &[Rect]| {
            ZoneTree::new(
                w,
                controls
                    .into_iter()
                    .chain(labels.iter().map(|&r| part(50_020, r, 1))),
            )
        };
        let left_edge = rect(0, 0, 159, 600);
        let right_edge = rect(159, 0, 800, 600);
        let tree = picture_tree(&with_labels(&[]), &[left_edge, right_edge]);
        assert_eq!(
            default_hit(&tree, 80, 110),
            controls[0].rect,
            "height {height}"
        );
        assert_eq!(default_hit(&tree, 80, 300), left_edge, "height {height}");
        assert_eq!(default_hit(&tree, 500, 300), right_edge, "height {height}");
        let native = with_labels(&[
            rect(100, 250, 300, 280),
            rect(220, 100, 340, 132),
            rect(220, 420, 340, 452),
        ]);
        let tree = picture_tree(&native, &[left, right]);
        assert_eq!(default_hit(&tree, 80, 350), left, "height {height}");
        assert_eq!(default_hit(&tree, 500, 350), right, "height {height}");
        for label in [card, rect(302, 152, 698, 448)] {
            let tree = picture_tree(&with_labels(&[label]), &[card]);
            assert_eq!(
                default_hit(&tree, 500, 300),
                card,
                "height {height} label {label:?}"
            );
        }
    }
}

#[test]
fn separate_native_targets_anywhere_open_an_extra_picture_pass_beside_a_free_third() {
    let w = rect(-800, -100, 0, 500);
    let a = child_zone(rect(-160, 0, -20, 60));
    let b = child_zone(rect(-160, 190, -20, 250));
    let rail = child_zone(rect(-180, -100, 0, 500));
    let middle = part(50_004, rect(-410, 140, -270, 200), 2);
    assert_eq!(
        native_targets(w, false, [rail, b, a].into_iter()),
        Some(rail.rect)
    );
    // Beside the stack and in the middle, or along both sides: a free third remains.
    assert_eq!(
        native_targets(w, false, [a, b, middle].into_iter()),
        Some(rect(-410, 0, -20, 250))
    );
    let left = child_zone(rect(-780, 190, -650, 250));
    assert_eq!(
        native_targets(w, false, [a, left].into_iter()),
        Some(rect(-780, 0, -20, 250))
    );
    // One target inside a wrapper is not two, and a grid of panels leaves no third.
    assert!(native_targets(w, false, [a, rail].into_iter()).is_none());
    let quarter = |l, t| child_zone(rect(l, t, l + 390, t + 290));
    let panels = [
        quarter(-800, -95),
        quarter(-400, -95),
        quarter(-800, 205),
        quarter(-400, 205),
    ];
    assert!(native_targets(w, false, panels.into_iter()).is_none());
}

#[test]
fn sparse_window_gets_one_panel_pass_after_both_native_sources_finish() {
    let (mut source, jobs, done_tx, requests) = source_with_parts();
    source.begin_session(Arc::new(|| {}));
    let bounds = rect(0, 0, 800, 600);
    source.request_at(77, bounds, Point { x: 25, y: 200 });
    let job = jobs.recv().unwrap();
    let parts_job = requests.recv().unwrap();
    let button = part(50_000, rect(700, 0, 800, 36), 1);
    finish(
        &done_tx,
        &parts_job,
        Outcome::Tree(ZoneTree::new(bounds, [button])),
    );
    source.poll();
    assert!(!source.needs_panels(77));
    finish(&done_tx, &job, Outcome::Tree(ZoneTree::new(bounds, [])));
    source.poll();
    assert!(source.needs_panels(77));
    let grid = Arc::new(LumaGrid {
        size: bounds.size(),
        luma: (0..800 * 600)
            .map(|p| if p % 800 < 200 { 24 } else { 28 })
            .collect(),
    });
    for _ in 0..2 {
        source.request_panels(77, bounds, &grid, &[]);
    }
    assert!(!source.needs_panels(77));
    let job = jobs.recv().unwrap();
    assert!(jobs.try_recv().is_err());
    let outcome = job.picture.as_ref().unwrap().detect(bounds, 100);
    finish(&done_tx, &job, outcome);
    assert!(source.poll());
    let tree = source.get(77).unwrap();
    assert_eq!(
        tree.chain(Point { x: 25, y: 200 })[1].rect,
        rect(0, 0, 200, 600)
    );
    assert_eq!(
        tree.chain(Point { x: 750, y: 20 }).last().unwrap().rect,
        button.rect
    );
    assert!(!source.needs_panels(77));
    assert!(!source.pending(77));
    assert!(!sparse(tree));
    let report = source.report(Instant::now(), Instant::now());
    assert_eq!((report.parts, report.panels), (1, 2));
}

#[test]
fn card_fit_waits_for_the_popup_look_in_either_order() {
    let outer = rect(0, 0, 500, 500);
    let popup = rect(10, 10, 200, 200);
    let wrong = rect(250, 250, 450, 450);
    for first in [false, true] {
        let (mut source, _, tx, requests) = source_without_workers();
        source.windows_ahead();
        let req = requests.recv().unwrap();
        let windows = vec![WindowInfo {
            id: 7,
            bounds: outer,
            title: String::new(),
        }];
        req.publish(
            &tx,
            Outcome::Windows(windows, vec![(7, outer)], vec![(7, outer)]),
        );
        let mut answers = [
            Outcome::Popups(crate::Hugged(vec![(7, popup)])),
            Outcome::Cards(vec![(7, vec![wrong])]),
        ];
        if first {
            answers.reverse();
        }
        for outcome in answers {
            req.publish(&tx, outcome);
        }
        source.begin_session(Arc::new(|| {}));
        assert_eq!(source.windows().unwrap()[0].bounds, popup);
        assert_eq!(
            source.report(Instant::now(), Instant::now()).rejected,
            Some(1)
        );
    }
}

/// Start's host spans the work area with no UI Automation parts: out of reach until
/// the cards it shows are found in the frozen picture. Start and its phone panel are
/// then one zone, each card a zone in it. With no card found it stays out of reach,
/// and the window behind is hit as without it. Until the cards are looked for, nothing
/// may light in its box; once they are, either way, the overlay hit tests again.
#[test]
fn a_spanning_band_window_is_its_cards_or_out_of_reach() {
    let screen = rect(0, 0, 1600, 1000);
    let card = rect(600, 400, 1000, 980);
    let phone = rect(1006, 400, 1200, 980);
    let hit = |source: &ZoneSource, x, y| {
        let list = source.windows().unwrap();
        list.iter()
            .find(|w| w.bounds.contains(Point { x, y }))
            .map(|w| w.id)
    };
    for (shown, want) in [(true, 5), (false, 7)] {
        let (mut source, children, done, jobs) = source_without_workers();
        source.windows_ahead();
        let job = jobs.try_recv().unwrap();
        let list = vec![
            WindowInfo {
                id: 5,
                bounds: rect(0, 0, 0, 0),
                title: "Start".into(),
            },
            WindowInfo {
                id: 7,
                bounds: screen,
                title: String::new(),
            },
        ];
        done.send(Done {
            session: job.session,
            id: 0,
            window: Rect::default(),
            stage: Stage::Windows,
            outcome: Outcome::Windows(list, vec![(5, screen)], Vec::new()),
            panel_native: None,
        })
        .unwrap();
        source.begin_session(Arc::new(|| {}));
        assert_eq!(
            hit(&source, 800, 700),
            Some(7),
            "out of reach before its card"
        );
        assert!(source.needs_cards());
        assert!(source.card_pending_at(Point { x: 800, y: 700 }));
        let luma = (0..1600 * 1000)
            .map(|i| {
                let p = Point {
                    x: i % 1600,
                    y: i / 1600,
                };
                // Rounded as the shell's cards are, so the gap between them is clear.
                let rounded = |c: Rect| {
                    let dx = p.x - p.x.clamp(c.left + 10, c.right - 11);
                    let dy = p.y - p.y.clamp(c.top + 10, c.bottom - 11);
                    c.contains(p) && dx * dx + dy * dy <= 100
                };
                if shown && (rounded(card) || rounded(phone)) {
                    45
                } else {
                    30
                }
            })
            .collect();
        let grid = Arc::new(LumaGrid {
            size: screen.size(),
            luma,
        });
        source.request_cards(screen, &grid);
        assert!(!source.needs_cards(), "asked once");
        let (tx, rx) = channel();
        tx.send(children.try_recv().unwrap()).unwrap();
        drop(tx);
        children_worker(&rx, &done, &source.session);
        assert!(source.card_pending_at(Point { x: 800, y: 700 }));
        assert!(source.poll());
        assert!(!source.card_pending_at(Point { x: 800, y: 700 }));
        assert_eq!(hit(&source, 800, 700), Some(want));
        assert_eq!(hit(&source, 100, 100), Some(7));
        assert!(!source.needs_panels(5));
        if shown {
            let pair = card.union(&phone);
            let start = source.windows().unwrap()[0].bounds;
            assert_eq!(start, pair);
            // Asked for, it is the pair with its two cards, and nothing is queued.
            source.request(5, pair);
            assert!(jobs.try_recv().is_err());
            let tree = source.get(5).unwrap();
            let zones: Vec<Rect> = tree.zones().map(|z| z.rect).collect();
            assert_eq!(zones, [pair, card, phone]);
        }
    }
}
