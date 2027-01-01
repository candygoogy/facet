use super::*;

#[test]
fn crossing_choices_leave_the_default_and_every_previous_wheel_step_in_order() {
    let page = part(rect(0, 80, 980, 800), 50_030);
    let header = part(rect(0, 80, 965, 178), 50_026);
    let column = part(rect(210, 80, 950, 800), LAYOUT_GROUP);
    let post = part(rect(210, 80, 640, 210), ITEM_GROUP);
    let tab = part(rect(170, 90, 300, 150), 50_019);
    let p = point(240, 110);
    let tree = ZoneTree::new(WINDOW, [page, header, tab, column, post]);
    let mut chain = tree.chain(p);
    let mut level = ZoneLevel::default();
    let scale = ZoneScale::new(100);
    let lit = level.build(&mut chain, scale).unwrap();
    assert_eq!(lit.rect, post.rect);
    assert_eq!(rects(&chain), [WINDOW, page.rect, column.rect, post.rect]);
    for _ in 0..2 {
        level.expand_wheel(&tree, p, scale, &mut chain);
        assert_eq!(level.pick(&chain), Some(lit));
        assert_eq!(level.wheel(&chain, i32::MAX), Some(chain[0]));
        for z in &chain[1..] {
            assert_eq!(level.wheel(&chain, -1), Some(*z));
        }
        assert_eq!(level.wheel(&chain, 1), Some(lit));
    }
    assert_eq!(
        rects(&chain),
        [WINDOW, page.rect, column.rect, post.rect, tab.rect]
    );
    assert_eq!(tree.chain(p).len(), 4);
}

#[test]
fn a_wheel_choice_survives_an_equal_area_hit_after_a_one_pixel_move() {
    let page = part(rect(0, 80, 980, 800), 50_030);
    let header = part(rect(0, 80, 965, 178), 50_026);
    let column = part(rect(210, 80, 950, 800), LAYOUT_GROUP);
    let post = part(rect(210, 80, 640, 280), ITEM_GROUP);
    let tab = part(rect(170, 90, 330, 150), 50_019);
    let link = part(rect(246, 95, 406, 155), 50_005);
    let scale = ZoneScale::new(125);
    let tree = ZoneTree::at_scale(WINDOW, [page, header, tab, column, post, link], scale);
    let p = point(230, 90);
    let q = point(231, 90);
    for hover in [false, true] {
        let mut level = ZoneLevel::default();
        let mut chain = tree.chain(p);
        let first = if hover {
            level.build_for_hover(&mut chain, scale, p, true)
        } else {
            level.build(&mut chain, scale)
        };
        assert_eq!(first.unwrap().rect, post.rect);
        level.expand_wheel(&tree, p, scale, &mut chain);
        assert_eq!(
            level.wheel_from(&chain, post.rect, -1).unwrap().rect,
            tab.rect
        );
        for next in [q, p, q] {
            let previous = level.expanded_hold(next).unwrap();
            let mut chain = tree.chain(next);
            if hover {
                level.build_for_hover(&mut chain, scale, next, false);
            } else {
                level.build(&mut chain, scale);
            }
            let pick = level.restore_wheel(previous, &tree, next, scale, &mut chain);
            assert_eq!(pick.unwrap().rect, tab.rect);
            assert!(level.holds(tab.rect));
            assert!(
                chain
                    .windows(2)
                    .all(|pair| area(&pair[0].rect) > area(&pair[1].rect))
            );
        }
    }
}

#[test]
fn a_wheel_choice_stays_inside_the_visible_page_and_its_original_tree() {
    let page = part(rect(0, 80, 980, 800), 50_030);
    let column = part(rect(220, 80, 950, 800), 50_026);
    let header = part(rect(0, 80, 965, 178), 50_026);
    let tree = ZoneTree::new(WINDOW, [page, header, column]);
    let scale = ZoneScale::new(100);
    let p = point(350, 125);
    let mut chain = tree.chain(p);
    let mut level = ZoneLevel::default();
    let lit = level.build(&mut chain, scale).unwrap();
    level.expand_wheel(&tree, p, scale, &mut chain);
    assert_eq!(level.wheel(&chain, -1).unwrap().rect, header.rect);
    let prior = level.expanded_hold(p).unwrap();
    assert!(level.expanded_hold(point(350, 178)).is_none());
    for next in [tree.clone(), ZoneTree::new(WINDOW, [page, column])] {
        let mut chain = next.chain(p);
        if next.revision() == tree.revision() {
            for z in &mut chain {
                z.rect.left = z.rect.left.max(200);
            }
        }
        let mut level = ZoneLevel::default();
        assert_eq!(level.build(&mut chain, scale), Some(lit));
        assert!(
            level
                .restore_wheel(prior, &next, p, scale, &mut chain)
                .is_none()
        );
        level.expand_wheel(&next, p, scale, &mut chain);
        assert_eq!(level.wheel(&chain, -1), Some(lit));
    }
}

/// A window with a child pane, a button inside it and a part inside the button, given
/// smallest first to show input order does not decide nesting.
fn sample() -> ZoneTree {
    ZoneTree::new(
        WINDOW,
        [
            zone(ZoneKind::Part, rect(110, 110, 150, 130)),
            zone(ZoneKind::Child, rect(100, 100, 300, 200)),
            zone(ZoneKind::Child, rect(50, 50, 600, 500)),
        ],
    )
}

#[test]
fn parent_choice_is_independent_of_grid_size() {
    let window = rect(-993, -501, 6, 300);
    let lower = rect(-950, -410, -20, 280);
    let upper = rect(-970, -460, -35, 285);
    let child = rect(-93, 220, -36, 279);
    for copies in [1, 2, 15, 97, 1024] {
        let parts = [lower, upper]
            .into_iter()
            .chain(std::iter::repeat_n(child, copies));
        let tree = ZoneTree::new(window, parts.map(|r| zone(ZoneKind::Part, r)));
        assert_eq!(rects(&tree.chain(point(-40, 272))), [window, upper, child],);
    }
}

/// The chain of [`sample`] under the part, built into levels at 100 %: the window, the
/// outer pane, the inner pane (the default: the smallest worth a screenshot) and the
/// 40 × 20 part.
fn sample_levels(level: &mut ZoneLevel, p: Point) -> Vec<Zone> {
    let mut chain = sample().chain(p);
    level.build(&mut chain, ZoneScale::new(100));
    chain
}

#[test]
fn rows_light_as_a_whole_with_inner_controls_on_the_wheel() {
    let check = |tree: &ZoneTree, scale, at, expected, next| {
        let mut chain = tree.chain(at);
        let mut level = ZoneLevel::default();
        assert_eq!(
            level.build(&mut chain, scale).map(|z| z.rect),
            Some(expected),
            "{at:?} {expected:?}"
        );
        if let Some(inner) = next {
            assert_eq!(
                level.wheel(&chain, -1).map(|z| z.rect),
                Some(inner),
                "{at:?} {expected:?}"
            );
        }
        (level, chain)
    };
    let tree = ZoneTree::new(
        WINDOW,
        [
            part(rect(0, 0, 1000, 80), 50_040),
            part(rect(0, 0, 1000, 40), 50_018),
            part(rect(40, 0, 200, 40), 50_019),
            part(rect(0, 40, 1000, 80), 50_021),
        ],
    );

    for y in [20, 60] {
        let mut chain = tree.chain(point(500, y));
        let mut level = ZoneLevel::default();
        assert_eq!(
            level.build(&mut chain, ZoneScale::new(100)),
            Some(chain[1]),
            "bar {y}"
        );
        assert_eq!(level.wheel(&chain, -1), Some(chain[2]), "bar {y}");
    }
    let mut tab = tree.chain(point(100, 20));
    assert_eq!(
        ZoneLevel::default().build(&mut tab, ZoneScale::new(100)),
        Some(tab[3])
    );
    let scale = ZoneScale::new(150);
    for control in [50_007, 50_019, 50_024, 50_005, 50_000] {
        let row = rect(30, 30, 210, 63);
        let label = rect(36, 36, 164, 56);
        let tree = ZoneTree::at_scale(WINDOW, [part(row, control), part(label, 50_020)], scale);

        let (mut level, chain) = check(&tree, scale, point(90, 40), row, Some(label));
        assert_eq!(level.wheel(&chain, 2).unwrap().rect, WINDOW, "{control}");
    }
    let row = rect(0, 0, 440, 60);
    let link = rect(12, 3, 411, 57);
    let separate = rect(14, 10, 110, 50);
    let tree = ZoneTree::at_scale(
        WINDOW,
        [
            part(row, 50_007),
            part(link, 50_005),
            part(separate, 50_000),
        ],
        scale,
    );

    check(&tree, scale, point(200, 30), row, Some(link));
    check(&tree, scale, point(30, 30), separate, None);
    for scale in [100u32, 150, 200] {
        let s = |v: i32| v * scale as i32 / 100;
        let r = |l, t, rr, b| rect(s(l), s(t), s(rr), s(b));
        let z = ZoneScale::new(scale);
        let (table, row, cell) = (r(0, 0, 480, 300), r(0, 100, 480, 141), r(0, 100, 200, 141));
        let link = r(20, 110, 120, 130);
        let tree = ZoneTree::at_scale(
            WINDOW,
            [
                part(table, 50_036),
                part(row, 50_029),
                part(cell, 50_029),
                part(link, 50_005),
                part(r(220, 100, 440, 141), 50_029),
            ],
            z,
        );

        check(&tree, z, point(s(160), s(120)), row, Some(cell));
        check(&tree, z, point(s(60), s(120)), link, None);
    }
}

#[test]
fn zone_level_picks_the_default_steps_with_the_wheel_and_stops_at_the_ends() {
    let mut level = ZoneLevel::default();
    let chain = sample_levels(&mut level, point(120, 120));
    assert_eq!(chain.len(), 4);
    assert_eq!(level.pick(&chain), Some(chain[2]), "the smallest worth it");
    assert_eq!(level.wheel(&chain, -1), Some(chain[3]), "smaller by wheel");
    assert_eq!(level.wheel(&chain, 1), Some(chain[2]));
    assert_eq!(
        level.wheel(&chain, 3),
        Some(chain[0]),
        "stops at the window"
    );
    assert_eq!(level.pick(&chain), Some(chain[0]));
    assert_eq!(level.wheel(&chain, -1), Some(chain[1]));
    assert_eq!(
        level.wheel(&chain, -5),
        Some(chain[3]),
        "stops at the smallest"
    );
    assert_eq!(level.wheel(&[], 1), None);
    level.reset();
    assert_eq!(level.pick(&chain), Some(chain[2]));
}

#[test]
fn zone_level_holds_while_the_pointer_stays_inside_and_resets_when_it_leaves() {
    let mut level = ZoneLevel::default();
    let at_part = sample_levels(&mut level, point(120, 120));
    // Up to the pane at (50, 50, 600, 500).
    level.wheel(&at_part, 1);
    let mut elsewhere_in_pane = sample().chain(point(400, 400));
    assert_eq!(
        level
            .build(&mut elsewhere_in_pane, ZoneScale::new(100))
            .map(|z| z.rect),
        Some(rect(50, 50, 600, 500))
    );
    // Back over the part: still the pane, it was never left.
    let at_part = sample_levels(&mut level, point(120, 120));
    assert_eq!(
        level.pick(&at_part).map(|z| z.rect),
        Some(rect(50, 50, 600, 500))
    );
    // Out of the pane: the default again, and it stays so on the way back.
    let mut outside = sample().chain(point(700, 700));
    assert_eq!(
        level
            .build(&mut outside, ZoneScale::new(100))
            .map(|z| z.rect),
        Some(WINDOW)
    );
    let at_part = sample_levels(&mut level, point(120, 120));
    assert_eq!(level.pick(&at_part), Some(at_part[2]));
}

#[test]
fn crossing_a_chart_keeps_the_web_card_lit_and_the_chart_on_the_wheel() {
    let document = part(rect(0, 80, 1000, 800), 50_030);
    let card = part(rect(100, 150, 527, 339), 50_026);
    let chart = part(rect(397, 250, 503, 315), 50_006);
    let scale = ZoneScale::new(150);
    let tree = ZoneTree::at_scale(WINDOW, [document, card, chart], scale);
    let mut level = ZoneLevel::default();
    let mut chain = Vec::new();
    for x in 100..527 {
        tree.chain_into(point(x, 280), &mut chain);
        assert_eq!(level.build(&mut chain, scale).unwrap().rect, card.rect);
    }
    tree.chain_into(point(420, 280), &mut chain);
    level.build(&mut chain, scale);
    assert_eq!(level.wheel(&chain, -1).unwrap().rect, chart.rect);

    // An image on the main page and a button in a card still light.
    let page = part(rect(10, 90, 990, 790), 50_026);
    let button = part(chart.rect, 50_000);
    for (parent, child) in [(page, chart), (card, button)] {
        level.reset();
        let mut chain = vec![document, parent, child];
        assert_eq!(level.build(&mut chain, scale), Some(child));
    }
}

#[test]
fn zone_default_level_picks_controls_but_leaves_labels_and_small_icons_on_the_wheel() {
    // At 150 %: a window, a tool bar 90 px tall, a button in it.
    let window = rect(0, 0, 2400, 1500);
    let tree = ZoneTree::at_scale(
        window,
        [
            part(rect(0, 0, 2400, 90), 50_021),
            part(rect(10, 10, 80, 80), 50_000),
            part(rect(0, 200, 1800, 1400), 50_008),
            part(rect(0, 200, 1800, 350), 50_007),
            part(rect(20, 220, 1020, 320), 50_020),
            part(rect(1200, 220, 1260, 280), 50_006),
        ],
        ZoneScale::new(150),
    );
    let mut level = ZoneLevel::default();
    let pick = |level: &mut ZoneLevel, p: Point| {
        let mut chain = tree.chain(p);
        level.build(&mut chain, ZoneScale::new(150)).map(|z| z.rect)
    };
    assert_eq!(
        pick(&mut level, point(40, 40)),
        Some(rect(10, 10, 80, 80)),
        "a 46 DIP button is a useful target"
    );
    assert_eq!(
        pick(&mut level, point(500, 270)),
        Some(rect(0, 200, 1800, 350)),
        "the list item, not its text"
    );
    assert_eq!(
        pick(&mut level, point(1230, 250)),
        Some(rect(0, 200, 1800, 350)),
        "a 60 px image is too small"
    );
    assert_eq!(
        pick(&mut level, point(500, 1000)),
        Some(rect(0, 200, 1800, 1400)),
        "the list"
    );
    let mut chain = tree.chain(point(40, 40));
    level.build(&mut chain, ZoneScale::new(150));
    assert_eq!(
        level.wheel(&chain, 1).map(|z| z.rect),
        Some(rect(0, 0, 2400, 90)),
        "the toolbar by wheel up"
    );
}

#[test]
fn a_classic_menu_bar_lights_at_the_height_windows_gives_it() {
    // Windows' menu bar is `SM_CYMENU` less its bottom line: 19, 24, 29 and 38 px at
    // 100, 125, 150 and 200 %, one pixel under the default level's side each time.
    for (scale, bar_height) in [(100, 19), (125, 24), (150, 29), (200, 38)] {
        let rules = ZoneScale::new(scale);
        let px = |dip: i32| dip * scale as i32 / 100;
        let window = rect(0, 0, px(800), px(600));
        let bar = rect(0, px(31), px(800), px(31) + bar_height);
        let item = Rect {
            right: px(37),
            ..bar
        };
        let tree = ZoneTree::at_scale(window, [part(bar, 50_010), part(item, 50_011)], rules);
        let mut level = ZoneLevel::default();
        let mut chain = tree.chain(point(px(10), px(40)));
        assert_eq!(chain.len(), 3, "{scale}: the item stays on the wheel");
        assert_eq!(
            level.build(&mut chain, rules).map(|z| z.rect),
            Some(bar),
            "{scale}: the menu bar lights, not the window"
        );
        // A bar still has a floor, and other parts keep theirs.
        let thin = part(rect(0, 0, px(800), px(16) - 1), 50_010);
        assert!(!rules.worth_default(&thin), "{scale}");
        assert!(!rules.worth_default(&part(bar, 50_033)), "{scale}");
    }
}

#[test]
fn zone_near_identical_nested_rects_collapse_to_one_level_and_tiny_zones_drop() {
    let tree = ZoneTree::new(
        WINDOW,
        [
            // Within 6 px of Window: collapses into Window, keeping ZoneKind::Window.
            zone(ZoneKind::Part, rect(5, 6, 994, 798)),
            // Container + inner Button within 4 px (4 % of 100) on every side: one level,
            // the outer rectangle with the inner kind.
            Zone {
                rect: rect(100, 100, 300, 200),
                kind: ZoneKind::Child,
                depth: 1,
                raw_depth: 0,
                control: 0,
            },
            Zone {
                rect: rect(103, 104, 296, 197),
                kind: ZoneKind::Part,
                depth: 2,
                raw_depth: 0,
                control: 50_000,
            },
            // Differs by 5 px on one side: kept as a separate level.
            Zone {
                rect: rect(100, 100, 295, 200),
                kind: ZoneKind::Part,
                depth: 3,
                raw_depth: 0,
                control: 50_020,
            },
            // Container equal to its only child: skipped, inner kind wins.
            Zone {
                rect: rect(400, 100, 600, 200),
                kind: ZoneKind::Part,
                depth: 1,
                raw_depth: 0,
                control: 50_026,
            },
            Zone {
                rect: rect(400, 100, 600, 200),
                kind: ZoneKind::Part,
                depth: 2,
                raw_depth: 0,
                control: 50_000,
            },
            // Under 12 px on a side: dropped.
            zone(ZoneKind::Part, rect(50, 600, 150, 611)),
            zone(ZoneKind::Part, rect(50, 620, 61, 631)),
        ],
    );
    assert_eq!(tree.window().kind, ZoneKind::Window);
    let chain = tree.chain(point(150, 150));
    assert_eq!(
        chain.len(),
        3,
        "window, collapsed button, 5-px-smaller text"
    );
    assert_eq!(chain[1].rect, rect(100, 100, 300, 200), "outer rect stays");
    assert_eq!(chain[1].kind, ZoneKind::Part);
    assert_eq!(chain[1].control, 50_000, "inner kind wins collapse");
    assert_eq!(chain[2].control, 50_020);

    let equal_chain = tree.chain(point(450, 150));
    assert_eq!(
        equal_chain.len(),
        2,
        "container equal to only child skipped"
    );
    assert_eq!(equal_chain[1].control, 50_000);

    assert_eq!(
        tree.chain(point(80, 607)).len(),
        1,
        "thin 11-px zone dropped"
    );
    assert_eq!(tree.chain(point(55, 625)).len(), 1, "11x11 zone dropped");
}

#[test]
fn zone_levels_follow_the_monitor_scale() {
    // A 16 px part: a level at 100 %, under the 18 px floor at 150 %.
    let small = rect(100, 100, 116, 116);
    let tree = |scale| ZoneTree::at_scale(WINDOW, [zone(ZoneKind::Part, small)], scale);
    let p = point(110, 110);
    assert_eq!(tree(ZoneScale::new(100)).chain(p).len(), 2);
    assert_eq!(tree(ZoneScale::new(150)).chain(p).len(), 1);
    // A pane 8 px inside a 400 px panel: two levels at 100 % (6 px), one at 150 % (9 px).
    let panel = rect(100, 100, 500, 500);
    let pane = rect(108, 108, 492, 492);
    let tree = |scale| {
        ZoneTree::at_scale(
            WINDOW,
            [zone(ZoneKind::Child, panel), zone(ZoneKind::Child, pane)],
            scale,
        )
    };
    let p = point(300, 300);
    assert_eq!(tree(ZoneScale::new(100)).chain(p).len(), 3);
    assert_eq!(tree(ZoneScale::new(150)).chain(p).len(), 2);
    // The same rules on a chain built per hit test.
    let mut chain = vec![
        zone(ZoneKind::Window, WINDOW),
        zone(ZoneKind::Child, panel),
        zone(ZoneKind::Child, pane),
    ];
    let mut level = ZoneLevel::default();
    level.build(&mut chain, ZoneScale::new(150));
    assert_eq!(rects(&chain), vec![WINDOW, panel]);
}

#[test]
fn zone_part_overflowing_its_parent_is_clipped() {
    let raw = [
        // 0: List pane inside the window.
        raw_part(rect(100, 100, 500, 600), None, 50_008),
        // 1: Message row overflowing right and bottom out of the list.
        raw_part(rect(100, 550, 900, 650), Some(0), 50_007),
        // 2: Scrolled-out row completely below the list (still inside the window).
        raw_part(rect(100, 650, 500, 700), Some(0), 50_007),
        // 3: Sliver that clips to 400x3 (< 6 px tall) and must be dropped.
        raw_part(rect(100, 597, 500, 640), Some(0), 50_007),
        // 4: Offscreen container whose child must also be skipped.
        RawPart {
            rect: rect(600, 100, 900, 400),
            parent: None,
            control: 50_026,
            skip: true,
        },
        raw_part(rect(620, 120, 800, 200), Some(4), 50_000),
    ];
    let clipped = clip_parts_to_ancestors(WINDOW, &raw, ZoneScale::new(100));
    assert_eq!(clipped.len(), 2, "list and clipped row only");
    assert_eq!(clipped[0].rect, rect(100, 100, 500, 600));
    assert_eq!(clipped[1].rect, rect(100, 550, 500, 600));
}

#[test]
fn sweeping_gaps_keeps_nearest_rows_and_toolbar_icons_lit() {
    let scale = ZoneScale::new(150);
    let sweep = |tree: &ZoneTree, points: &mut dyn Iterator<Item = Point>| {
        let mut level = ZoneLevel::default();
        let mut lit: Vec<_> = points
            .map(|p| {
                let mut chain = tree.chain(p);
                level.build(&mut chain, scale).map(|z| z.rect)
            })
            .collect();
        lit.dedup();
        lit
    };
    let window = rect(1025, 0, 3840, 2114);
    let container = rect(1767, 489, 2151, 1695);
    let pane = rect(1767, 621, 2150, 1629);
    let rows = [
        rect(1782, 1395, 2135, 1443),
        rect(1779, 1447, 2138, 1565),
        rect(1782, 1569, 2135, 1617),
    ];
    let button = rect(1887, 1635, 1935, 1683);
    let tree = ZoneTree::at_scale(
        window,
        [
            part(container, 50_033),
            part(pane, 50_008),
            part(rows[0], 50_007),
            part(rows[1], 50_007),
            part(rows[2], 50_007),
            part(button, 50_000),
        ],
        scale,
    );

    let mut points = (1400..1680).chain([900]).map(|y| point(1910, y));
    assert_eq!(
        sweep(&tree, &mut points),
        [rows[0], rows[1], rows[2], button, pane].map(Some),
        "rows then pane"
    );
    let button = |r| part(r, 50_000);
    let window = rect(0, 0, 3021, 2088);
    let sidebar = rect(0, 0, 384, 2088);
    let panel = rect(0, 132, 383, 2022);
    let row = rect(15, 1962, 368, 2010);
    let bar = rect(12, 2028, 371, 2076);
    let icons = [12, 66, 120, 174].map(|x| rect(x, 2028, x + 48, 2076));
    let tree = ZoneTree::at_scale(
        window,
        [button(sidebar), button(panel), button(row), button(bar)]
            .into_iter()
            .chain(icons.iter().map(|&r| button(r))),
        scale,
    );

    let mut points = (20..215)
        .map(|x| point(x, 2052))
        .chain((1990..2086).map(|y| point(90, y)));
    let expected = icons
        .into_iter()
        .chain([row, icons[1]])
        .map(Some)
        .collect::<Vec<_>>();
    assert_eq!(
        sweep(&tree, &mut points),
        expected,
        "along toolbar then down to it"
    );
    let doc = rect(131, 240, 2030, 1640);
    let group = rect(423, 240, 1738, 1402);
    let button = rect(1583, 252, 1726, 299);
    let tree = ZoneTree::at_scale(
        rect(129, 120, 2031, 1641),
        [
            part(doc, 50_030),
            part(group, 50_026),
            part(rect(423, 240, 1738, 312), 50_020),
            part(button, 50_000),
        ],
        scale,
    );

    let mut level = ZoneLevel::default();
    for x in 1737..=1756 {
        let mut chain = tree.chain(point(x, 280));
        let expected = if x == 1756 { doc } else { button };
        assert_eq!(
            level.build(&mut chain, scale).map(|z| z.rect),
            Some(expected),
            "bridge at {x}"
        );
    }
}

#[test]
fn settling_on_a_compact_icon_button_keeps_its_picture_on_the_wheel() {
    for percent in [100, 125, 150, 175, 200, 300] {
        let scale = ZoneScale::new(percent);
        let card = sc(web_rect(100, 100, 800, 540), percent);
        let button = sc(web_rect(720, 140, 744, 164), percent);
        let icon = sc(web_rect(724, 144, 740, 160), percent);
        let centre = point(icon.left + 1, icon.top + 1);
        let edge = point(button.left, button.top);
        let outside = point(button.left - 1, button.top);
        for (holder, content, want) in [
            (50_026, 50_006, button),
            (ITEM_GROUP, 50_006, button),
            (50_019, 50_006, card),
            (50_026, 50_020, card),
        ] {
            let tree = ZoneTree::at_scale(
                sc(WINDOW, percent),
                [
                    part(card, holder),
                    part(button, 50_000),
                    part(icon, content),
                ],
                scale,
            );
            let mut level = ZoneLevel::default();
            let pick = |level: &mut ZoneLevel, p, first| {
                level
                    .build_for_hover(&mut tree.chain(p), scale, p, first)
                    .unwrap()
                    .rect
            };
            assert_eq!(pick(&mut level, centre, false), card);
            assert_eq!(pick(&mut level, edge, true), card);
            assert_eq!(pick(&mut level, centre, true), want);
            assert_eq!(pick(&mut level, edge, false), want);
            assert_eq!(pick(&mut level, outside, false), card);
            assert_eq!(pick(&mut level, centre, false), card);
            if want == button {
                let mut chain = tree.chain(centre);
                level.build_for_hover(&mut chain, scale, centre, true);
                assert_eq!(level.wheel(&chain, -1).unwrap().rect, icon);
                assert_eq!(pick(&mut level, centre, true), icon);
                assert_eq!(level.wheel(&chain, 1).unwrap().rect, button);
                assert_eq!(level.wheel(&chain, 1).unwrap().rect, card);
                assert_eq!(pick(&mut level, centre, true), card);
            }
        }
    }
}

#[test]
fn the_first_light_in_a_list_gap_keeps_the_row_on_the_wheel() {
    for percent in [100, 125, 150, 175, 200, 300] {
        let scale = ZoneScale::new(percent);
        let list = sc(web_rect(100, 100, 800, 700), percent);
        let row = sc(web_rect(120, 200, 780, 300), percent);
        let tree = ZoneTree::at_scale(
            sc(WINDOW, percent),
            [part(list, 50_008), part(row, 50_007)],
            scale,
        );
        let edge = (2 * percent).div_ceil(100) as i32;
        for (inside, dir) in [(row.top, -1), (row.bottom - 1, 1)] {
            let p = Point {
                x: row.left + 20,
                y: inside + dir * (edge + 1),
            };
            let mut level = ZoneLevel::default();
            let pick = |level: &mut ZoneLevel, p, first| {
                level
                    .build_for_hover(&mut tree.chain(p), scale, p, first)
                    .unwrap()
                    .rect
            };
            assert_eq!(pick(&mut level, p, false), row);
            assert_eq!(pick(&mut level, p, true), list);
            let mut chain = tree.chain(p);
            level.build_for_hover(&mut chain, scale, p, false);
            assert_eq!(level.wheel(&chain, -1).unwrap().rect, row);
            assert_eq!(level.wheel(&chain, 1).unwrap().rect, list);
            level.reset();

            // The first pick protects the edge. Slight drift inside a gap
            // keeps a chosen list until a real row hit resumes following.
            let rim = Point { y: p.y - dir, ..p };
            assert_eq!(pick(&mut level, rim, true), row);
            assert_eq!(pick(&mut level, p, true), list);
            assert_eq!(pick(&mut level, rim, false), list);
            assert_eq!(pick(&mut level, Point { y: inside, ..p }, false), row);
            assert_eq!(pick(&mut level, p, false), row);
            assert_eq!(
                pick(
                    &mut level,
                    Point {
                        x: row.left - 1,
                        ..p
                    },
                    true
                ),
                row
            );
        }
    }
}

#[test]
fn a_list_gap_cannot_replace_a_control_or_a_wheel_choice() {
    let scale = ZoneScale::new(100);
    let list = part(web_rect(100, 100, 800, 700), 50_008);
    let row = part(web_rect(120, 200, 780, 300), 50_007);
    let p = Point { x: 250, y: 194 };
    for control in [50_000, 50_004, 50_005] {
        let action = part(web_rect(220, 200, 340, 244), control);
        let tree = ZoneTree::new(WINDOW, [list, row, action]);
        let mut chain = tree.chain(p);
        let mut level = ZoneLevel::default();
        let pick = level.build_for_hover(&mut chain, scale, p, true).unwrap();
        assert_eq!(pick.rect, action.rect);
        assert_eq!(level.wheel(&chain, 1).unwrap().rect, row.rect);
        let held = level.build_for_hover(&mut chain, scale, p, true).unwrap();
        assert_eq!(held.rect, row.rect);
    }
}

#[test]
fn equal_and_near_rectangles_keep_the_right_control_for_hover_and_wheel() {
    let button = rect(100, 100, 140, 132);
    let outer = rect(99, 99, 141, 133);
    let bar = rect(100, 100, 300, 124);
    let scale = ZoneScale::new(100);
    for (case, raw, depths, at, bounds, winner, hover) in [
        (
            "button under an empty wrapper beats its sibling pane",
            vec![
                raw_part(Rect::default(), None, 50_033),
                raw_part(button, Some(0), 50_000),
                raw_part(button, None, 50_033),
            ],
            &[1_u16, 1][..],
            point(120, 116),
            button,
            50_000,
            true,
        ),
        (
            "button keeps its raw depth when merged into the near outer pane",
            vec![
                raw_part(outer, None, 50_033),
                raw_part(Rect::default(), Some(0), 50_033),
                raw_part(button, Some(1), 50_000),
                raw_part(button, Some(0), 50_033),
            ],
            &[1, 2, 2][..],
            point(120, 116),
            outer,
            50_000,
            true,
        ),
        (
            "progress bar inside a matching pane stays wheel-only",
            vec![raw_part(bar, None, 50_033), raw_part(bar, Some(0), 50_012)],
            &[1, 2][..],
            point(200, 112),
            bar,
            50_012,
            false,
        ),
        (
            "later sibling pane beats a progress bar at the same depth",
            vec![raw_part(bar, None, 50_012), raw_part(bar, None, 50_033)],
            &[1, 1][..],
            point(200, 112),
            bar,
            50_033,
            true,
        ),
    ] {
        let parts = clip_parts_to_ancestors(WINDOW, &raw, scale);
        assert_eq!(
            parts.iter().map(|p| p.depth).collect::<Vec<_>>(),
            depths,
            "{case}"
        );
        let tree = ZoneTree::at_scale(WINDOW, parts, scale);
        let mut chain = tree.chain(at);
        assert_eq!(chain.len(), 2, "{case}");
        assert_eq!(
            (chain[1].rect, chain[1].control),
            (bounds, winner),
            "{case}"
        );
        assert_eq!(scale.worth_default(&chain[1]), hover, "{case}");
        let picked = ZoneLevel::default().build(&mut chain, scale);
        if hover {
            assert_eq!(
                picked.map(|z| (z.rect, z.control)),
                Some((bounds, winner)),
                "{case}"
            );
        } else {
            assert_eq!(picked.map(|z| z.kind), Some(ZoneKind::Window), "{case}");
        }
    }
}

#[test]
fn identical_text_sibling_does_not_promote_earlier_button_over_overlapping_button() {
    let sibling = |rect, control| Zone {
        depth: 1,
        ..part(rect, control)
    };
    let btn_a = rect(100, 100, 200, 140);
    let btn_b = rect(150, 100, 250, 140);
    // Button A, overlapping Button B (later -> on top in overlap), then a Text sibling
    // identical to A. Merging Text into A must not give A Text's later input order and
    // steal B's hover in the overlap.
    let scale = ZoneScale::new(100);
    let tree = ZoneTree::at_scale(
        WINDOW,
        [
            sibling(btn_a, 50_000),
            sibling(btn_b, 50_000),
            sibling(btn_a, 50_020),
        ],
        scale,
    );
    let mut overlap = tree.chain(point(175, 120));
    let picked = ZoneLevel::default().build(&mut overlap, scale);
    assert_eq!(
        picked.map(|z| z.rect),
        Some(btn_b),
        "Button B must keep hover in the overlap with Button A"
    );
    let mut a_only = tree.chain(point(125, 120));
    let picked_a = ZoneLevel::default().build(&mut a_only, scale);
    assert_eq!(picked_a.map(|z| z.rect), Some(btn_a));
    assert_eq!(picked_a.map(|z| z.control), Some(50_000));
}

#[test]
fn extreme_provider_bounds_clip_without_overflow() {
    // Unclipped provider bounds can be anything: two nested Groups six hundred million
    // pixels each way, one inset by three, in an ordinary page.
    let big = rect(-600_000_000, -600_000_000, 600_000_000, 600_000_000);
    let doc = rect(0, 0, 1600, 920);
    let inset = rect(big.left + 3, big.top + 3, big.right - 3, big.bottom - 3);
    for extreme in [big, inset, rect(i32::MIN, i32::MIN, i32::MAX, i32::MAX)] {
        let raw = [
            raw_part(doc, None, 50_030),
            raw_part(extreme, Some(0), 50_026),
            raw_part(inset, Some(1), 50_026),
            raw_part(rect(i32::MIN, 0, i32::MAX, 40), Some(2), 50_026),
            raw_part(rect(0, 40, 800, 920), Some(1), 50_032),
        ];
        for scale in SCALES {
            let parts = clip_parts_to_ancestors(doc, &raw, ZoneScale::new(scale));
            assert!(parts.iter().all(|z| doc.intersect(&z.rect) == Some(z.rect)));
        }
    }
}
