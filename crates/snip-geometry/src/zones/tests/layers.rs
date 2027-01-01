use super::*;

/// The rectangles of the zones not under a dialog.
fn on_top(parts: &[Zone]) -> Vec<Rect> {
    rects(
        &parts
            .iter()
            .copied()
            .filter(|z| z.kind != ZoneKind::Covered)
            .collect::<Vec<_>>(),
    )
}

/// The rectangles of the zones under a dialog.
fn covered(parts: &[Zone]) -> Vec<Rect> {
    rects(
        &parts
            .iter()
            .copied()
            .filter(|z| z.kind == ZoneKind::Covered)
            .collect::<Vec<_>>(),
    )
}

#[test]
fn web_menu_rows_stay_with_the_menu_over_a_deeper_sidebar() {
    let page = rect(279, 227, 2625, 1397);
    let menu = rect(291, 873, 699, 1334);
    let row = rect(300, 1282, 690, 1325);
    let check = rect(300, 1236, 690, 1279);
    // Edge at 150%. The sidebar list holds the row but ends 4 px above the menu.
    let parts = clip_parts_to_ancestors(
        page,
        &[
            raw_part(page, None, 50_030),
            raw_part(rect(279, 227, 711, 1397), Some(0), 50_026),
            raw_part(rect(279, 294, 710, 1330), Some(1), 50_026),
            raw_part(rect(291, 606, 695, 1330), Some(2), 50_026),
            raw_part(rect(291, 1122, 695, 1330), Some(3), 50_008),
            raw_part(menu, Some(0), 50_026),
            raw_part(menu, Some(5), 50_009),
            raw_part(menu, Some(6), 50_026),
            raw_part(row, Some(7), 50_011),
            // A checkbox item is not a MenuItem, yet it belongs to the menu too.
            raw_part(check, Some(7), 50_002),
        ],
        ZoneScale::new(100),
    );
    let scale = ZoneScale::new(150);
    let tree = ZoneTree::at_scale(page, parts, scale);
    let mut chain = tree.chain(point(495, 1303));
    let mut level = ZoneLevel::default();
    assert_eq!(level.build(&mut chain, scale).unwrap().rect, row);
    let up = level.wheel(&chain, 1).unwrap();
    assert_eq!((up.rect, up.control), (menu, 50_009));
    let chain = tree.chain(point(495, 1257));
    assert_eq!(chain.last().map(|z| z.rect), Some(check));
    assert!(chain.iter().any(|z| z.rect == menu && z.control == 50_009));
}

#[test]
fn padded_rows_and_links_keep_their_contents_on_the_wheel() {
    for scale in SCALES {
        let rules = ZoneScale::new(scale);
        let p = |rect, id| part(sc(rect, scale), id);
        let check = |chain: &mut Vec<Zone>, targets: &[Rect]| {
            let mut level = ZoneLevel::default();
            let mut pick = level.build(chain, rules);
            for target in targets {
                assert_eq!(
                    pick.map(|z| z.rect),
                    Some(sc(*target, scale)),
                    "{targets:?} at {scale}"
                );
                pick = level.wheel(chain, -1);
            }
        };
        let doc = rect(0, 0, 1600, 920);
        let row = rect(344, 541, 1262, 579);
        let cell = rect(1000, 541, 1136, 579);
        let list = rect(1004, 544, 1082, 577);
        let avatar = rect(1029, 548, 1057, 573);

        check(
            &mut vec![
                zone(ZoneKind::Window, sc(doc, scale)),
                p(rect(344, 0, 1262, 920), 50_036),
                p(row, 50_029),
                p(cell, 50_029),
                p(list, 50_008),
                p(avatar, 50_006),
            ],
            &[row, cell, list, avatar],
        );
        let row = rect(385, 730, 1185, 795);
        let cell = rect(889, 730, 1185, 795);
        let content = rect(898, 735, 1177, 790);
        let link = rect(908, 740, 1008, 766);

        let mut chain = vec![p(row, 50_029), p(cell, 50_029), p(content, LAYOUT_GROUP)];
        check(&mut chain, &[row, cell, content]);
        chain.push(p(link, 50_005));
        check(&mut chain, &[link]);
        for (link, image) in [
            (rect(192, 16, 292, 63), rect(192, 24, 292, 53)),
            (rect(658, 96, 865, 212), rect(683, 117, 864, 211)),
        ] {
            check(
                &mut vec![p(doc, 50_030), p(link, 50_005), p(image, 50_006)],
                &[link, image],
            );
        }
        let list = rect(474, 71, 1370, 920);
        let row = rect(474, 679, 916, 819);
        let link = rect(474, 679, 916, 781);
        let image = rect(487, 692, 567, 772);

        let mut chain = vec![
            p(list, 50_008),
            p(row, 50_007),
            p(link, 50_005),
            p(image, 50_006),
        ];
        check(&mut chain, &[row, link, image]);
        chain.remove(1);
        let mut level = ZoneLevel::default();
        for expected in [link, image] {
            assert_eq!(
                level.build(&mut chain, rules).map(|z| z.rect),
                Some(sc(expected, scale)),
                "{expected:?} at {scale}"
            );
            chain.remove(1);
        }
    }
}

#[test]
fn article_pictures_and_editor_gutters_keep_the_right_level() {
    let doc = rect(0, 0, 1600, 920);
    let pane = rect(22, 78, 1578, 898);
    let column = rect(385, 100, 1186, 920);
    let image = rect(516, 371, 1055, 691);
    let wide = rect(322, 78, 1578, 898);
    let inset = rect(65, 99, 1578, 898);
    for scale in SCALES {
        let rules = ZoneScale::new(scale);
        for (outer, inner, control, expected, direction, wheel) in [
            (column, image, 50_006, image, 1, column),
            (
                pane,
                rect(65, 78, 1578, 898),
                LAYOUT_GROUP,
                pane,
                -1,
                rect(65, 78, 1578, 898),
            ),
            (
                pane,
                rect(22, 78, 1535, 898),
                LAYOUT_GROUP,
                pane,
                -1,
                rect(22, 78, 1535, 898),
            ),
            (pane, wide, LAYOUT_GROUP, wide, -1, wide),
            (pane, inset, LAYOUT_GROUP, inset, -1, inset),
        ] {
            let mut chain = vec![
                part(sc(doc, scale), 50_030),
                part(sc(outer, scale), LAYOUT_GROUP),
                part(sc(inner, scale), control),
            ];
            let mut level = ZoneLevel::default();
            assert_eq!(
                level.build(&mut chain, rules).map(|z| z.rect),
                Some(sc(expected, scale)),
                "{inner:?} {scale}"
            );
            assert_eq!(
                level.wheel(&chain, direction).map(|z| z.rect),
                Some(sc(wheel, scale)),
                "{inner:?} {scale}"
            );
        }
        let mut article = vec![
            part(sc(rect(0, 0, 1600, 920), scale), 50_030),
            part(sc(rect(245, 0, 1205, 920), scale), LAYOUT_GROUP),
            part(sc(rect(269, 0, 1205, 920), scale), LAYOUT_GROUP),
        ];
        let pick = ZoneLevel::default().build(&mut article, ZoneScale::new(scale));
        assert_eq!(pick, article.last().copied(), "article {scale}");
    }
}

#[test]
fn a_list_thumbnail_has_its_own_wheel_level_beyond_the_inline_link() {
    for percent in [100, 125, 150, 175, 200, 300] {
        let at = |r| sc(r, percent);
        let scale = ZoneScale::new(percent);
        let frame = at(WINDOW);
        let tile = at(web_rect(50, 180, 154, 270));
        let link = at(web_rect(50, 216, 142, 233));
        let photo = at(web_rect(50, 180, 142, 272));
        let visible = photo.intersect(&tile).unwrap();
        let raw = [
            raw_part(frame, None, 50_030),
            raw_part(at(web_rect(50, 40, 800, 700)), Some(0), 50_008),
            raw_part(at(web_rect(50, 180, 800, 270)), Some(1), 50_007),
            raw_part(tile, Some(2), LAYOUT_GROUP),
            raw_part(link, Some(3), 50_005),
            raw_part(photo, Some(4), 50_006),
        ];
        let build = |input: &[RawPart]| {
            ZoneTree::at_scale(frame, clip_parts_to_ancestors(frame, input, scale), scale)
        };
        let tree = build(&raw);
        let old = build(&raw[..5]);
        assert!(tree.snap_targets().eq(old.snap_targets()));
        for y in [tile.top, link.top - 1, link.top, tile.bottom - 1] {
            let p = Point { x: link.left, y };
            let mut chain = tree.chain(p);
            let mut level = ZoneLevel::default();
            assert_eq!(level.build(&mut chain, scale).unwrap().rect, tile);
            let picture = level.wheel(&chain, -1).unwrap();
            assert_eq!(picture.rect, visible);
            assert!(picture.wheel_only() && picture.shows_content());
            assert_eq!(picture.name(), part(photo, 50_006).name());
            assert_eq!(level.wheel(&chain, 1).unwrap().rect, tile);
            chain.retain(|z| z.rect != visible);
            assert_eq!(rects(&chain), rects(&old.chain(p)));
        }
        // A monitor edge or a foreground window can leave only the
        // line itself and a pixel of the picture at either end.
        let slit = Rect {
            top: link.top - 1,
            bottom: link.bottom + 1,
            ..frame
        };
        let through = |tree: &ZoneTree| {
            let mut chain = tree.chain(Point {
                x: link.left,
                y: link.top,
            });
            for z in &mut chain {
                z.rect = z.rect.intersect(&slit).unwrap();
            }
            let pick = ZoneLevel::default().build(&mut chain, scale).unwrap();
            (pick.rect, rects(&chain))
        };
        assert_eq!(through(&tree), through(&old));
        // A shallower, wide action placed across the tile used to
        // bridge this corner. The extra wheel level must not win it.
        let action = part(at(web_rect(50, 180, 151, 254)), 50_000);
        let mut input = clip_parts_to_ancestors(frame, &raw, scale);
        input.push(action);
        let tree = ZoneTree::at_scale(frame, input, scale);
        let p = Point {
            x: action.rect.left,
            y: action.rect.bottom + 2,
        };
        let mut chain = tree.chain(p);
        let pick = ZoneLevel::default().build(&mut chain, scale).unwrap();
        assert_eq!(pick.rect, action.rect);
        // A different control, a second child or a hidden link is
        // insufficient evidence for looking past a parent's clip.
        let has_level = |input: &[RawPart]| build(input).chain(p).iter().any(|z| z.rect == visible);
        assert!(has_level(&raw));
        for (id, control) in [(0, 50_033), (1, 50_026), (2, 50_029), (4, 50_000)] {
            let mut other = raw;
            other[id].control = control;
            assert!(!has_level(&other));
        }
        let mut other = raw.to_vec();
        other.push(raw_part(link, Some(4), 50_020));
        assert!(!has_level(&other));
        let mut hidden = raw;
        hidden[4].skip = true;
        assert!(!has_level(&hidden));
    }
}

#[test]
fn zone_occlusion_trims_sides_picks_largest_rect_at_pointer_and_drops_mostly_covered() {
    let mut scratch = OccludeScratch::default();
    let mut out = Vec::new();
    let row = rect(100, 200, 800, 260);
    // Full-height covering window on the right: trimmed to uncovered left side.
    let right_cover = [rect(500, 0, 1200, 800)];
    assert!(occlude_rects(
        row,
        &right_cover,
        false,
        &mut scratch,
        &mut out
    ));
    assert_eq!(out, vec![rect(100, 200, 500, 260)]);

    // Corner cover leaving an L-shape: left strip (600x800) vs top strip (1000x400).
    let corner = [rect(600, 400, 1200, 1000)];
    assert!(occlude_rects(
        WINDOW,
        &corner,
        false,
        &mut scratch,
        &mut out
    ));
    assert_eq!(out, vec![rect(0, 0, 600, 800), rect(0, 0, 1000, 400)]);
    assert_eq!(
        occlude_rect_at(WINDOW, point(200, 200), &corner, false, &mut scratch),
        Some(rect(0, 0, 600, 800)),
        "in both strips: larger wins"
    );
    assert_eq!(
        occlude_rect_at(WINDOW, point(800, 200), &corner, false, &mut scratch),
        Some(rect(0, 0, 1000, 400)),
        "in top leg only: top strip wins"
    );

    // Mostly covered (only 150/700 = 21% left uncovered < 1/3): dropped.
    let heavy_cover = [rect(250, 0, 1200, 800)];
    assert!(occlude_rects(
        row,
        &heavy_cover,
        false,
        &mut scratch,
        &mut out
    ));
    assert!(out.is_empty(), "less than a third visible is dropped");
    assert_eq!(
        occlude_rect_at(row, point(150, 230), &heavy_cover, false, &mut scratch),
        None
    );
}

#[test]
fn a_hidden_toolbar_leaves_no_slivers_of_its_buttons_over_the_address_field() {
    // Edge at 150 % off the new-tab page (recorded 2026-12-12): the favourites bar is
    // a toolbar with no bounds whose contents keep stale bounds across the bottom of
    // the address field. Cut to the band, they lay over the field's lower rows.
    // A plain wrapper with no bounds still passes its clip down.
    let edit = rect(327, 192, 1814, 228);
    let parts = [
        raw_part(rect(131, 120, 2030, 240), None, 50_033),
        raw_part(rect(131, 180, 2030, 240), Some(0), 50_021),
        raw_part(rect(245, 186, 1862, 234), Some(1), 50_026),
        raw_part(edit, Some(2), 50_004),
        raw_part(Rect::default(), Some(0), 50_021),
        raw_part(rect(140, 219, 188, 261), Some(4), 50_021),
        raw_part(rect(437, 219, 1040, 261), Some(4), 50_020),
        raw_part(rect(1046, 219, 1240, 261), Some(4), 50_005),
        raw_part(Rect::default(), Some(1), 50_033),
        raw_part(rect(1868, 186, 1916, 234), Some(8), 50_000),
    ];
    let window = rect(129, 120, 2031, 1641);
    let zones = clip_parts_to_ancestors(window, &parts, ZoneScale::new(100));
    assert_eq!(
        rects(&zones),
        [
            rect(131, 120, 2030, 240),
            rect(131, 180, 2030, 240),
            rect(245, 186, 1862, 234),
            edit,
            rect(1868, 186, 1916, 234),
        ]
    );
    let scale = ZoneScale::new(150);
    let tree = ZoneTree::at_scale(window, zones, scale);
    for y in edit.top..edit.bottom {
        for x in [500, 1100] {
            let mut chain = tree.chain(point(x, y));
            let picked = ZoneLevel::default().build(&mut chain, scale);
            assert_eq!(picked.map(|z| z.rect), Some(edit), "at ({x}, {y})");
        }
    }
}

#[test]
fn a_dialog_keeps_its_button_when_a_deeper_column_holds_only_the_button() {
    let frame = web_rect(100, 100, 900, 700);
    let body = web_rect(120, 160, 880, 640);
    let button = web_rect(240, 240, 350, 280);
    let page = [
        raw_part(WINDOW, None, 50_030),
        raw_part(web_rect(0, 0, 600, 800), Some(0), 50_026),
        raw_part(web_rect(0, 0, 560, 800), Some(1), 50_026),
        raw_part(web_rect(0, 0, 520, 800), Some(2), 50_026),
        raw_part(frame, Some(0), LAYOUT_GROUP),
        raw_part(frame, Some(4), 50_032),
        raw_part(body, Some(5), LAYOUT_GROUP),
        raw_part(button, Some(6), 50_000),
    ];
    let scale = ZoneScale::new(100);
    let placed = |raw: &[RawPart]| {
        ZoneTree::at_scale(WINDOW, clip_parts_to_ancestors(WINDOW, raw, scale), scale)
    };
    let tree = placed(&page);
    let p = Point { x: 255, y: 250 };
    let mut chain = tree.chain(p);
    let mut level = ZoneLevel::default();
    assert_eq!(level.build(&mut chain, scale).unwrap().rect, button);
    assert_eq!(rects(&chain), [WINDOW, frame, body, button]);
    assert!(chain.iter().all(|z| z.raw_depth == 0));
    assert_eq!(level.wheel(&chain, 1).unwrap().rect, body);
    assert_eq!(level.wheel(&chain, -1).unwrap().rect, button);
    // No reaching across a gap, into a sibling of the body, or for a label.
    let beside = tree.chain(Point { x: 239, y: 250 });
    assert_eq!(rects(&beside), [WINDOW, frame, body]);
    for other in [
        raw_part(button, Some(5), 50_000),
        raw_part(button, Some(6), 50_020),
    ] {
        let mut raw = page;
        raw[7] = other;
        assert_eq!(rects(&placed(&raw).chain(p)), rects(&beside));
    }
}

#[test]
fn a_dialog_over_the_whole_page_covers_the_page_behind_it() {
    // A consent wall: the dialog (Chromium's Window for role=dialog) covers the visible
    // page, inside a portal wrapper at the end of the body. What is behind it goes
    // under it, at any scale; a dialog that leaves part of the page free covers
    // nothing.
    for scale in [100u32, 150, 200] {
        let s = |v: i32| v * scale as i32 / 100;
        let r = |l, t, rr, b| rect(s(l), s(t), s(rr), s(b));
        let doc = r(0, 0, 1600, 920);
        let story = r(176, 200, 900, 600);
        for (wall, hidden) in [(r(0, 0, 1600, 920), true), (r(0, 0, 1600, 700), false)] {
            let raw = vec![
                raw_part(doc, None, 50_030),
                raw_part(r(0, -400, 1600, 3000), Some(0), LAYOUT_GROUP),
                raw_part(story, Some(1), 50_026),
                raw_part(r(200, 220, 400, 260), Some(2), 50_005),
                raw_part(r(0, 0, 1600, 920), Some(0), LAYOUT_GROUP),
                raw_part(wall, Some(4), 50_032),
                raw_part(r(500, 300, 1100, 700), Some(5), 50_026),
                raw_part(r(900, 620, 1060, 660), Some(6), 50_000),
            ];
            let parts = clip_parts_to_ancestors(doc, &raw, ZoneScale::new(scale));
            let (lit, under) = (on_top(&parts), covered(&parts));
            let link = r(200, 220, 400, 260);
            assert_eq!(lit.contains(&story), !hidden, "{scale} {wall:?}");
            assert_eq!(lit.contains(&link), !hidden, "{scale} {wall:?}");
            assert_eq!(under.contains(&story), hidden, "{scale} {wall:?}");
            assert_eq!(under.contains(&link), hidden, "{scale} {wall:?}");
            assert!(lit.contains(&r(900, 620, 1060, 660)), "{scale} {wall:?}");
            assert_eq!(lit[..2], [doc, r(0, 0, 1600, 920)]);
        }
    }
}

#[test]
fn top_dialog_covers_earlier_stories_but_leaves_the_scrollbar_strip() {
    let doc = web_rect(0, 80, 1600, 1000);
    let (tab, story) = (web_rect(1576, 300, 1600, 380), web_rect(640, 320, 780, 366));
    let wall = web_rect(0, 80, 1576, 1000);
    let raw = [
        raw_part(doc, None, 50_030),
        raw_part(tab, Some(0), 50_000),
        raw_part(story, Some(0), 50_000),
        raw_part(wall, Some(0), 50_032),
        raw_part(web_rect(1010, 680, 1190, 728), Some(3), 50_000),
    ];
    let frame = web_rect(200, 280, 800, 550);
    let button = web_rect(1010, 680, 1190, 728);
    // With and without an older dialog over everything holding the inner page.
    let older = [
        raw_part(doc, None, 50_030),
        raw_part(doc, Some(0), 50_032),
        raw_part(frame, Some(1), 50_030),
        raw_part(frame, Some(2), 50_026),
        raw_part(frame, Some(3), 50_032),
        raw_part(doc, Some(0), 50_032),
        raw_part(button, Some(5), 50_000),
    ];
    let plain = [
        raw_part(doc, None, 50_030),
        raw_part(frame, Some(0), 50_030),
        raw_part(frame, Some(1), 50_026),
        raw_part(frame, Some(2), 50_032),
        raw_part(doc, Some(0), 50_032),
        raw_part(button, Some(4), 50_000),
    ];

    for scale in SCALES {
        for (page, x, y, want) in [
            (&raw[..], 1588, 340, tab),
            (&older, 300, 320, doc),
            (&plain, 300, 320, doc),
            (&older, 1100, 700, button),
            (&plain, 1100, 700, button),
        ] {
            assert_eq!(
                lit_at(doc, page, point(x, y), scale).map(|z| z.0),
                Some(sc(want, scale)),
                "{} parts {x},{y} at {scale}",
                page.len()
            );
        }
        assert_ne!(
            lit_at(doc, &raw, point(700, 340), scale).map(|z| z.0),
            Some(sc(story, scale)),
            "story {scale}"
        );
    }
}

#[test]
fn a_layer_over_a_page_toolbar_lights_its_controls() {
    let doc = web_rect(0, 80, 1600, 1000);
    let column = web_rect(400, 80, 1000, 1000);
    let toolbar = web_rect(400, 80, 1000, 133);
    // Narrower than the page, flush with its left edge or, mirrored, its right edge: it
    // does not scroll under the toolbar, a dialog or not, wherever it starts.
    for (left, right) in [(400, 800), (600, 1000)] {
        for (top, control) in [(60, 50_032), (80, 50_032), (60, 50_026), (80, 50_026)] {
            let close = web_rect(right - 40, 90, right - 8, 122);
            let list = web_rect(left + 20, 220, right - 20, 300);
            let raw = vec![
                raw_part(doc, None, 50_030),
                raw_part(column, Some(0), LAYOUT_GROUP),
                raw_part(toolbar, Some(1), LAYOUT_GROUP),
                raw_part(web_rect(left, top, right, 480), Some(1), control),
                raw_part(close, Some(3), 50_000),
                raw_part(web_rect(left, 200, right, 400), Some(3), 50_026),
                raw_part(list, Some(5), LAYOUT_GROUP),
            ];
            let at = Point {
                x: right - 24,
                y: 106,
            };
            for scale in SCALES {
                let (lit, _) = chain_at(doc, &raw, at, scale);
                assert_eq!(
                    lit.map(|(r, _)| r),
                    Some(sc(close, scale)),
                    "{left} {top} {control} at {scale}"
                );
            }
        }
    }
}

#[test]
fn an_empty_layer_over_a_page_hides_nothing() {
    // x.com: a feed in two columns that reach below the view, then the empty box for
    // pop-up messages over nearly all of the page, and a card beside that box.
    let doc = web_rect(0, 0, 1280, 720);
    let layer = web_rect(20, 20, 1260, 680);
    let post = web_rect(200, 300, 800, 460);
    let avatar = web_rect(215, 312, 255, 352);
    // It crosses the edge of the feed, over the layer.
    let card = web_rect(90, 500, 490, 620);
    let page = [
        raw_part(doc, None, 50_030),
        raw_part(web_rect(200, 0, 1000, 1900), Some(0), 50_026),
        raw_part(web_rect(200, 100, 800, 1900), Some(1), 50_026),
        raw_part(post, Some(2), 50_026),
        raw_part(avatar, Some(3), 50_005),
        raw_part(web_rect(200, 460, 800, 700), Some(2), 50_026),
        raw_part(layer, Some(0), 50_026),
        raw_part(card, Some(0), 50_026),
    ];
    let with = |more: &[RawPart]| [&page[..], more].concat();
    let hidden = RawPart {
        skip: true,
        ..raw_part(web_rect(400, 400, 800, 500), Some(6), 50_020)
    };
    let mut layout = page;
    layout[6].control = LAYOUT_GROUP;
    for scale in SCALES {
        let lit = |raw: &[RawPart], x: i32, y: i32| {
            chain_at(doc, raw, Point { x, y }, scale).0.map(|(r, _)| r)
        };
        for raw in [
            page.to_vec(),
            layout.to_vec(),
            with(&[hidden]),
            with(&[raw_part(web_rect(20, 20, 1260, 600), Some(6), 50_026)]),
        ] {
            assert_eq!(lit(&raw, 600, 440), Some(sc(post, scale)));
            assert_eq!(lit(&raw, 235, 332), Some(sc(avatar, scale)));
            assert_eq!(lit(&raw, 120, 600), Some(sc(card, scale)));
            assert_eq!(lit(&raw, 300, 600), Some(sc(card, scale)));
        }
        // Where nothing else is, the layer still lights.
        assert_eq!(lit(&page, 100, 200), Some(sc(layer, scale)));
        // A pop-up beside the layer stays on top of what it lies over: a message within a
        // post, and a card with a button over a pinned header.
        let text = web_rect(310, 390, 490, 430);
        let button = web_rect(560, 105, 685, 136);
        let message = with(&[
            raw_part(web_rect(300, 380, 500, 440), Some(0), LAYOUT_GROUP),
            raw_part(text, Some(8), 50_020),
        ]);
        let header = [
            raw_part(doc, None, 50_030),
            raw_part(web_rect(200, 60, 800, 700), Some(0), 50_026),
            raw_part(web_rect(0, 60, 1280, 140), Some(0), 50_026),
            raw_part(layer, Some(0), 50_026),
            raw_part(web_rect(300, 100, 700, 220), Some(0), 50_026),
            raw_part(button, Some(4), 50_000),
        ];
        assert_eq!(lit(&message, 400, 410), Some(sc(message[8].rect, scale)));
        assert_eq!(lit(&header, 600, 120), Some(sc(button, scale)));
        // Beside them the header lights, not the layer.
        assert_eq!(lit(&header, 900, 120), Some(sc(header[2].rect, scale)));
        // A message in it, a panel narrower than the page or an embedded page not read
        // yet covers the feed as before.
        let message = raw_part(web_rect(850, 150, 1250, 670), Some(6), 50_026);
        let (mut panel, mut embedded) = (page, page);
        panel[6].rect = web_rect(120, 50, 1130, 670);
        embedded[6].control = 50_033;
        for raw in [with(&[message]), panel.to_vec(), embedded.to_vec()] {
            assert_eq!(lit(&raw, 600, 440), Some(sc(raw[6].rect, scale)));
        }
    }
}

#[test]
fn empty_layers_keep_header_panel_and_dialog_controls_reachable() {
    let check = |doc, page: &[RawPart], points: &[(i32, i32, Rect)]| {
        for scale in SCALES {
            for &(x, y, want) in points {
                assert_eq!(
                    lit_at(doc, page, point(x, y), scale).map(|z| z.0),
                    Some(sc(want, scale)),
                    "{x},{y} at {scale}"
                );
            }
        }
    };
    let doc = web_rect(0, 0, 1600, 920);
    let button = web_rect(1503, 0, 1543, 40);
    let page = [
        raw_part(doc, None, 50_030),
        raw_part(web_rect(0, 40, 1600, 920), Some(0), 50_026),
        raw_part(web_rect(0, 0, 1600, 40), Some(0), 50_026),
        raw_part(web_rect(1263, 0, 1583, 40), Some(2), 50_026),
        raw_part(button, Some(3), 50_000),
        raw_part(web_rect(17, 0, 1583, 920), Some(0), 50_026),
        raw_part(web_rect(1263, 0, 1583, 50), Some(5), 50_026),
    ];

    check(doc, &page, &[(1520, 20, button)]);
    let panel = web_rect(0, 105, 350, 485);
    let link = web_rect(16, 295, 294, 335);
    let button = web_rect(1560, 65, 1600, 105);
    let page = [
        raw_part(doc, None, 50_030),
        raw_part(web_rect(0, 55, 1600, 920), Some(0), 50_026),
        raw_part(panel, Some(1), 50_026),
        raw_part(link, Some(2), 50_005),
        raw_part(web_rect(0, 55, 1600, 920), Some(1), 50_026),
        raw_part(web_rect(0, 65, 1600, 930), Some(1), 50_026),
        raw_part(button, Some(5), 50_005),
    ];

    check(
        doc,
        &page,
        &[(200, 200, panel), (150, 315, link), (1580, 85, button)],
    );
    let doc = web_rect(0, 0, 1280, 720);
    // A dialog nearly as large as the layer, over a post's button.
    let dialog = web_rect(40, 40, 1240, 660);
    let own = web_rect(1024, 580, 1176, 626);
    let large = [
        raw_part(doc, None, 50_030),
        raw_part(web_rect(32, 40, 800, 660), Some(0), 50_026),
        raw_part(web_rect(32, 300, 800, 550), Some(1), 50_026),
        raw_part(web_rect(230, 450, 330, 490), Some(2), 50_000),
        raw_part(web_rect(20, 20, 1260, 680), Some(0), 50_026),
        raw_part(dialog, Some(0), 50_032),
        raw_part(own, Some(5), 50_000),
    ];
    // A floating button after the layer, then a panel over it.
    let panel = web_rect(725, 398, 1220, 690);
    let send = web_rect(748, 644, 884, 674);
    let chat = [
        raw_part(doc, None, 50_030),
        raw_part(web_rect(756, 0, 1240, 1480), Some(0), 50_026),
        raw_part(web_rect(756, 480, 1240, 798), Some(1), 50_026),
        raw_part(web_rect(20, 30, 1260, 630), Some(0), 50_026),
        raw_part(web_rect(1130, 600, 1200, 644), Some(0), 50_000),
        raw_part(panel, Some(0), 50_026),
        raw_part(send, Some(5), 50_000),
    ];

    check(doc, &large, &[(260, 470, dialog), (1100, 600, own)]);
    check(doc, &chat, &[(1160, 620, panel), (820, 660, send)]);
}

#[test]
fn the_wheel_keeps_a_small_button_over_an_empty_layer_s_page() {
    // A side panel's button, too small to light by itself, half under the content beside
    // it: the wheel reaches it on both halves and keeps it across the edge. On the half
    // the content would take it from, the layer lights as any part does.
    let doc = web_rect(0, 0, 1600, 920);
    let button = web_rect(188, 78, 212, 102);
    let layer = web_rect(20, 20, 1580, 900);
    let page = [
        raw_part(doc, None, 50_030),
        raw_part(web_rect(0, 0, 212, 920), Some(0), 50_026),
        raw_part(button, Some(1), 50_000),
        raw_part(web_rect(200, 0, 800, 920), Some(0), 50_026),
        raw_part(layer, Some(0), 50_026),
    ];
    for scale in SCALES {
        let parts = clip_parts_to_ancestors(
            sc(doc, scale),
            &page.map(|r| RawPart {
                rect: sc(r.rect, scale),
                ..r
            }),
            ZoneScale::new(scale),
        );
        let tree = ZoneTree::at_scale(sc(doc, scale), parts, ZoneScale::new(scale));
        let chain = |level: &mut ZoneLevel, x| {
            let at = sc(web_rect(x, 90, x, 90), scale);
            let mut chain = tree.chain(Point {
                x: at.left,
                y: at.top,
            });
            let lit = level.build(&mut chain, ZoneScale::new(scale));
            (chain, lit.map(|z| z.rect))
        };
        for (from, side) in [(198, page[1].rect), (202, layer), (230, page[3].rect)] {
            let mut level = ZoneLevel::default();
            let (levels, lit) = chain(&mut level, from);
            assert_eq!(lit, Some(sc(side, scale)));
            if from == 230 {
                continue;
            }
            let small = level.wheel(&levels, -1).map(|z| z.rect);
            assert_eq!(small, Some(sc(button, scale)));
            for x in [202, 198, 210, 190] {
                assert_eq!(chain(&mut level, x).1, small);
            }
        }
    }
}

#[test]
fn an_empty_box_in_a_link_is_part_of_the_link() {
    let doc = web_rect(0, 80, 1600, 1000);
    let link = web_rect(0, 100, 1600, 800);
    for control in [LAYOUT_GROUP, 50_026] {
        let page = [
            raw_part(doc, None, 50_030),
            raw_part(link, Some(0), 50_005),
            raw_part(web_rect(100, 200, 500, 500), Some(1), 50_006),
            raw_part(web_rect(600, 200, 900, 240), Some(1), 50_020),
            raw_part(web_rect(20, 110, 1580, 780), Some(1), control),
        ];
        let parts = clip_parts_to_ancestors(doc, &page, ZoneScale::new(100));
        assert!(parts.iter().all(|z| z.kind != ZoneKind::Layer));
        let lit = lit_at(doc, &page, Point { x: 700, y: 220 }, 100);
        let whole = if control == LAYOUT_GROUP {
            link
        } else {
            page[4].rect
        };
        assert_eq!(lit.map(|z| z.0), Some(whole), "{control}");
    }
}

#[test]
fn a_hero_at_the_top_of_an_ordinary_article_cuts_nothing() {
    let doc = web_rect(0, 80, 1600, 1000);
    let article = |shift: i32| {
        let at = |r: Rect| web_rect(r.left, r.top - shift, r.right, r.bottom - shift);
        vec![
            raw_part(doc, None, 50_030),
            raw_part(at(web_rect(400, 80, 1000, 3000)), Some(0), LAYOUT_GROUP),
            raw_part(at(web_rect(400, 80, 1000, 300)), Some(1), 50_006),
            raw_part(at(web_rect(400, 300, 1000, 360)), Some(1), LAYOUT_GROUP),
            raw_part(at(web_rect(440, 380, 960, 700)), Some(1), LAYOUT_GROUP),
            raw_part(at(web_rect(440, 380, 960, 400)), Some(4), 50_020),
        ]
    };
    // At the top, and scrolled until the hero is half gone: every part keeps its
    // visible rectangle.
    for shift in [0, 110] {
        let raw = article(shift);
        let want: Vec<Rect> = raw.iter().filter_map(|p| p.rect.intersect(&doc)).collect();
        assert_eq!(
            rects(&clip_parts_to_ancestors(doc, &raw, ZoneScale::new(100))),
            want,
            "shift {shift}"
        );
    }
}

#[test]
fn article_callouts_stay_lit_beside_related_or_skipped_stories() {
    let doc = web_rect(0, 80, 1600, 1000);
    let check = |raw: &[RawPart], at: Point, callout: Rect, scale| {
        assert_eq!(
            lit_at(doc, raw, at, scale),
            Some((sc(callout, scale), LAYOUT_GROUP)),
            "{at:?} {scale}: {raw:?}"
        );
    };
    for bottom in [80 + 691, 80 + 690] {
        let callout = web_rect(400, bottom - 150, 1200, bottom - 50);
        let raw = [
            raw_part(doc, None, 50_030),
            raw_part(web_rect(400, bottom - 3000, 1200, bottom), Some(0), 50_026),
            raw_part(callout, Some(1), LAYOUT_GROUP),
            raw_part(
                web_rect(420, bottom - 130, 1180, bottom - 70),
                Some(2),
                50_020,
            ),
            raw_part(web_rect(400, bottom, 1200, 1400), Some(0), LAYOUT_GROUP),
        ];

        check(&raw, point(800, bottom - 100), callout, 100);
    }
    let callout = web_rect(400, 600, 1200, 700);
    let at = Point { x: 800, y: 650 };
    for wrapped in [false, true] {
        // The article hangs from the page, or from a <main> of its own size.
        let mut raw = vec![raw_part(doc, None, 50_030)];
        if wrapped {
            raw.push(raw_part(
                web_rect(400, -2100, 1200, 800),
                Some(0),
                LAYOUT_GROUP,
            ));
        }
        let article = raw.len();
        raw.extend([
            raw_part(web_rect(400, -2100, 1200, 800), Some(article - 1), 50_026),
            raw_part(callout, Some(article), LAYOUT_GROUP),
            raw_part(web_rect(420, 620, 1180, 680), Some(article + 1), 50_020),
        ]);

        for scale in SCALES {
            check(&raw, at, callout, scale);
        }
        let related = raw.len();
        for (top, wrapper) in [(860, true), (800, wrapped)] {
            raw.truncate(related);
            if wrapper {
                raw.push(raw_part(
                    web_rect(400, 800, 1200, 1300),
                    Some(0),
                    LAYOUT_GROUP,
                ));
            }
            let parent = if wrapper { related } else { 0 };
            raw.push(raw_part(
                web_rect(400, top, 1200, 1300),
                Some(parent),
                50_026,
            ));

            for scale in SCALES {
                check(&raw, at, callout, scale);
            }
        }
    }
    let callout = web_rect(400, 300, 1000, 400);
    // A skipped post, or a skipped wrapper holding an unskipped one, beside a story.
    for nested in [false, true] {
        let mut raw = vec![
            raw_part(doc, None, 50_030),
            raw_part(web_rect(400, 100, 1000, 700), Some(0), 50_026),
            raw_part(callout, Some(1), LAYOUT_GROUP),
            raw_part(web_rect(420, 320, 980, 380), Some(2), 50_020),
        ];
        let mut skipped = raw_part(web_rect(400, 700, 1000, 1300), Some(0), 50_026);
        skipped.skip = true;
        raw.push(skipped);
        if nested {
            let up = raw.len() - 1;
            raw[up].control = LAYOUT_GROUP;
            raw.push(raw_part(web_rect(400, 700, 1000, 1300), Some(up), 50_026));
        }

        for scale in SCALES {
            check(&raw, point(700, 350), callout, scale);
        }
    }
}

#[test]
fn repeated_posts_light_whole_while_an_isolated_post_lights_its_text() {
    let doc = web_rect(0, 80, 1600, 1000);
    let tall = web_rect(400, 100, 1000, 800);
    let posts = [
        raw_part(doc, None, 50_030),
        raw_part(web_rect(400, -500, 1000, 3000), Some(0), LAYOUT_GROUP),
        raw_part(web_rect(400, -500, 1000, 100), Some(1), 50_026),
        raw_part(web_rect(470, -480, 990, 80), Some(2), LAYOUT_GROUP),
        raw_part(tall, Some(1), 50_026),
        raw_part(web_rect(470, 112, 990, 788), Some(4), LAYOUT_GROUP),
        raw_part(web_rect(470, 140, 990, 220), Some(5), LAYOUT_GROUP),
        raw_part(web_rect(400, 800, 1000, 1100), Some(1), 50_026),
        raw_part(web_rect(470, 820, 990, 1080), Some(7), LAYOUT_GROUP),
    ];
    let ad = [
        raw_part(doc, None, 50_030),
        raw_part(web_rect(400, -500, 1100, 3000), Some(0), LAYOUT_GROUP),
        raw_part(tall, Some(1), 50_026),
        raw_part(web_rect(470, 140, 990, 220), Some(2), LAYOUT_GROUP),
        raw_part(web_rect(400, 800, 1090, 1000), Some(1), 50_026),
        raw_part(web_rect(420, 820, 1070, 980), Some(4), LAYOUT_GROUP),
        raw_part(web_rect(401, 1000, 1000, 1300), Some(1), 50_026),
        raw_part(web_rect(470, 1020, 990, 1280), Some(6), LAYOUT_GROUP),
    ];
    let tab = web_rect(400, 80, 700, 133);
    let text = web_rect(470, 150, 990, 1100);
    let raw = [
        raw_part(doc, None, 50_030),
        raw_part(web_rect(400, 80, 1000, 1000), Some(0), LAYOUT_GROUP),
        raw_part(web_rect(400, 80, 1000, 133), Some(1), LAYOUT_GROUP),
        raw_part(tab, Some(2), 50_019),
        raw_part(web_rect(400, 110, 1000, 9000), Some(1), LAYOUT_GROUP),
        raw_part(web_rect(400, 110, 1000, 1150), Some(4), 50_026),
        raw_part(web_rect(470, 122, 570, 142), Some(5), 50_005),
        raw_part(text, Some(5), LAYOUT_GROUP),
    ];

    for scale in SCALES {
        for (case, page) in [("posts", &posts[..]), ("ad and jitter", &ad)] {
            assert_eq!(
                lit_at(doc, page, point(700, 180), scale),
                Some((sc(tall, scale), ITEM_GROUP)),
                "{case} {scale}"
            );
        }
        let body = web_rect(470, 150, 990, 1000);
        assert_eq!(
            lit_at(doc, &raw, point(700, 600), scale).map(|z| z.0),
            Some(sc(body, scale)),
            "isolated {scale}"
        );
    }
}

#[test]
fn a_detail_sheet_over_the_feed_keeps_its_close_button() {
    let doc = web_rect(0, 80, 1600, 1000);
    let tab = web_rect(400, 80, 700, 133);
    // The close button at the sheet's right, or at its left over the tab behind it;
    // the sheet a plain layer or a dialog. A dialog's close button lights. Nothing
    // tells a plain layer from a post scrolled under the toolbar, so either lights,
    // and the close button is on the wheel.
    for close in [web_rect(940, 90, 980, 122), web_rect(420, 90, 460, 122)] {
        for control in [LAYOUT_GROUP, 50_032] {
            let raw = [
                raw_part(doc, None, 50_030),
                raw_part(web_rect(400, 80, 1000, 1000), Some(0), LAYOUT_GROUP),
                raw_part(web_rect(400, 80, 1000, 133), Some(1), LAYOUT_GROUP),
                raw_part(tab, Some(2), 50_019),
                raw_part(web_rect(400, 80, 1000, 600), Some(1), control),
                raw_part(close, Some(4), 50_000),
                raw_part(web_rect(414, 180, 986, 550), Some(4), 50_026),
            ];
            let at = Point {
                x: close.left + 10,
                y: 105,
            };
            for scale in SCALES {
                let (lit, chain) = chain_at(doc, &raw, at, scale);
                let close = sc(close, scale);
                assert!(chain.contains(&close), "{close:?} {control} at {scale}");
                if control == 50_032 {
                    assert_eq!(lit, Some((close, 50_000)), "{close:?} at {scale}");
                }
            }
        }
    }
}

#[test]
fn a_tall_post_lights_whole_whatever_wraps_or_separates_the_cells() {
    let doc = web_rect(0, 80, 1600, 1000);
    let tall = web_rect(400, 100, 1000, 800);
    // The other cell with an extra empty or same-size wrapper; a separator of 3 DIP
    // under the tall post, with the post's bottom one DIP lower.
    for (wrappers, sep, nudge) in [(1, 2, 0), (2, 2, 0), (0, 3, 0), (0, 3, 1)] {
        let tall = web_rect(tall.left, tall.top, tall.right, tall.bottom + nudge);
        let cell = web_rect(400, 100, 1000, tall.bottom + sep);
        let next = tall.bottom + sep;
        let mut raw = vec![
            raw_part(doc, None, 50_030),
            raw_part(web_rect(400, 100, 1000, 3000), Some(0), LAYOUT_GROUP),
            raw_part(cell, Some(1), LAYOUT_GROUP),
            raw_part(Rect::default(), Some(2), LAYOUT_GROUP),
            raw_part(tall, Some(3), 50_026),
            raw_part(web_rect(470, 140, 990, 220), Some(4), LAYOUT_GROUP),
            raw_part(web_rect(400, next, 1000, next + 302), Some(1), LAYOUT_GROUP),
        ];
        let mut up = raw.len() - 1;
        if wrappers > 0 {
            raw.push(raw_part(Rect::default(), Some(up), LAYOUT_GROUP));
            up += 1;
        }
        if wrappers == 2 {
            raw.push(raw_part(
                web_rect(400, next, 1000, next + 302),
                Some(up),
                LAYOUT_GROUP,
            ));
            up += 1;
        }
        raw.push(raw_part(
            web_rect(400, next, 1000, next + 300),
            Some(up),
            50_026,
        ));
        let post = raw.len() - 1;
        raw.push(raw_part(
            web_rect(470, next + 40, 990, next + 120),
            Some(post),
            LAYOUT_GROUP,
        ));
        for scale in SCALES {
            let lit = lit_at(doc, &raw, Point { x: 700, y: 180 }, scale);
            assert_eq!(
                lit.map(|(_, control)| control),
                Some(ITEM_GROUP),
                "wrappers {wrappers} separator {sep} nudge {nudge} at {scale}"
            );
        }
    }
}

#[test]
fn a_point_outside_the_tree_after_a_wheel_hold_lights_nothing_and_releases_the_hold() {
    let doc = web_rect(20, 0, 800, 600);
    let post = web_rect(100, 100, 700, 400);
    let tree = ZoneTree::new(
        doc,
        [
            part(post, ITEM_GROUP),
            part(web_rect(120, 120, 680, 380), LAYOUT_GROUP),
        ],
    );
    let scale = ZoneScale::new(100);
    let mut level = ZoneLevel::default();
    let mut chain = tree.chain(Point { x: 300, y: 200 });
    level.build(&mut chain, scale);
    let held = level.wheel(&chain, 1).map(|z| z.rect);
    assert!(held.is_some_and(|r| level.holds(r)));
    // The overlay's frame can be wider than the provider's tree: its chain is empty.
    let mut chain = tree.chain(Point { x: 10, y: 200 });
    assert!(chain.is_empty());
    assert_eq!(level.build(&mut chain, scale), None);
    assert!(!held.is_some_and(|r| level.holds(r)));
}

#[test]
fn inside_a_post_or_a_link_card_a_layout_wrapper_lights_the_post_or_card() {
    let doc = web_rect(0, 0, 1600, 1000);
    let post = web_rect(400, 100, 1000, 500);
    let column = web_rect(470, 112, 990, 488);
    let text = web_rect(470, 140, 990, 220);
    let card = web_rect(470, 240, 990, 380);
    let card_text = web_rect(483, 280, 977, 340);
    let button = web_rect(470, 450, 530, 482);
    let zones = [
        Zone {
            control: 50_030,
            ..zone(ZoneKind::Part, doc)
        },
        part(web_rect(400, 100, 1000, 501), LAYOUT_GROUP),
        part(post, ITEM_GROUP),
        part(post, LAYOUT_GROUP),
        part(column, LAYOUT_GROUP),
        part(text, LAYOUT_GROUP),
        part(card, 50_005),
        part(web_rect(471, 241, 989, 379), LAYOUT_GROUP),
        part(card_text, LAYOUT_GROUP),
        part(button, 50_000),
    ];
    let tree = ZoneTree::new(doc, zones);
    let pick = |x, y| {
        let mut chain = tree.chain(Point { x, y });
        ZoneLevel::default()
            .build(&mut chain, ZoneScale::new(100))
            .map(|z| (z.rect, z.control))
    };
    let whole = web_rect(400, 100, 1000, 501);
    // The post keeps its kind through the wrappers that fill it.
    assert_eq!(pick(700, 180), Some((whole, ITEM_GROUP)));
    assert_eq!(pick(450, 300), Some((whole, ITEM_GROUP)));
    assert_eq!(pick(700, 300), Some((card, 50_005)));
    assert_eq!(pick(500, 466), Some((button, 50_000)));
    // The wheel still reaches the text block.
    let mut chain = tree.chain(Point { x: 700, y: 180 });
    let mut level = ZoneLevel::default();
    level.build(&mut chain, ZoneScale::new(100));
    assert_eq!(level.wheel(&chain, -2).map(|z| z.rect), Some(text));
    // An article as tall as its page is the page's text, not a post: no change there.
    let raw = [
        raw_part(doc, None, 50_030),
        raw_part(web_rect(400, 0, 1000, 1000), Some(0), 50_026),
        raw_part(text, Some(1), LAYOUT_GROUP),
    ];
    let page = ZoneTree::new(doc, clip_parts_to_ancestors(doc, &raw, ZoneScale::new(100)));
    let mut chain = page.chain(Point { x: 700, y: 180 });
    let lit = ZoneLevel::default().build(&mut chain, ZoneScale::new(100));
    assert_eq!(lit.map(|z| z.rect), Some(text));
}
