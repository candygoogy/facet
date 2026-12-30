//! Rectangle mode's zone levels: the floor, the near-duplicate rule and the default level hold
//! for any chain and tree at any display scale.

use proptest::prelude::*;
use snip_geometry::{
    BAR_LEVEL_SIDE_DIP, DEFAULT_LEVEL_AREA_DIP2, DEFAULT_LEVEL_SIDE_DIP, ITEM_GROUP, LAYOUT_GROUP,
    MIN_LEVEL_SIDE_DIP, NEAR_LEVEL_DIP, NEAR_RECT_PX, Point, Rect, Zone, ZoneKind, ZoneLevel,
    ZoneScale, ZoneTree,
};

const SCALES: [u32; 8] = [100, 125, 150, 175, 200, 225, 250, 300];

/// A zone of any kind below the window: 0 a part, 1 a child window, 2 a covered part.
fn zone_of(rect: Rect, kind: u8, control: u16) -> Zone {
    let kind = match kind {
        1 => ZoneKind::Child,
        2 => ZoneKind::Covered,
        _ => ZoneKind::Part,
    };
    Zone {
        rect,
        kind,
        depth: 0,
        raw_depth: 0,
        control: if kind == ZoneKind::Child { 0 } else { control },
    }
}

fn zone(rect: Rect, child: bool, control: u16) -> Zone {
    Zone {
        rect,
        kind: if child {
            ZoneKind::Child
        } else {
            ZoneKind::Part
        },
        depth: 0,
        raw_depth: 0,
        control: if child { 0 } else { control },
    }
}

/// Any UI Automation control type, or one of the web Groups the page reader makes.
fn control() -> impl Strategy<Value = u16> {
    prop_oneof![8 => 49_990u16..50_045, 1 => Just(LAYOUT_GROUP), 1 => Just(ITEM_GROUP)]
}

/// A window and up to ten levels, each inset from the one above by 0..40 px per edge.
fn chain() -> impl Strategy<Value = Vec<Zone>> {
    (
        200i32..3000,
        200i32..2000,
        prop::collection::vec(
            (
                0i32..40,
                0i32..40,
                0i32..40,
                0i32..40,
                any::<bool>(),
                control(),
            ),
            0..10,
        ),
    )
        .prop_map(|(w, h, insets)| {
            let mut r = Rect {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            let mut out = vec![Zone {
                rect: r,
                kind: ZoneKind::Window,
                depth: 0,
                raw_depth: 0,
                control: 0,
            }];
            for (l, t, rr, b, child, control) in insets {
                let next = Rect {
                    left: r.left + l,
                    top: r.top + t,
                    right: r.right - rr,
                    bottom: r.bottom - b,
                };
                if next.is_empty() {
                    break;
                }
                r = next;
                out.push(zone(r, child, control));
            }
            out
        })
}

/// The level rules restated in DIP, as the spec gives them.
fn at_least_dip(px: u32, dip: u32, scale: u32) -> bool {
    u64::from(px) * 100 >= u64::from(dip) * u64::from(scale)
}

/// The level rules for one chain at one scale, restated.
fn check_levels(input: &[Zone], scale: u32) -> Result<(), TestCaseError> {
    let rules = ZoneScale::new(scale);
    let mut levels = input.to_vec();
    let mut level = ZoneLevel::default();
    let picked = level.build(&mut levels, rules);

    prop_assert_eq!(levels[0].rect, input[0].rect);
    prop_assert_eq!(levels[0].kind, ZoneKind::Window);
    for z in &levels[1..] {
        prop_assert!(at_least_dip(z.rect.width(), MIN_LEVEL_SIDE_DIP, scale));
        prop_assert!(at_least_dip(z.rect.height(), MIN_LEVEL_SIDE_DIP, scale));
        prop_assert!(
            input.iter().any(|i| i.rect == z.rect),
            "a level keeps an input rect"
        );
    }
    for pair in levels.windows(2) {
        prop_assert!(!rules.near(&pair[0].rect, &pair[1].rect));
    }
    // The smallest level worth it; for a layout wrapper inside a button, link or item, the
    // smallest other level there worth it, else that holder.
    let mut expect = levels
        .iter()
        .rposition(|z| rules.worth_default(z))
        .unwrap_or(0);
    if levels[expect].control == LAYOUT_GROUP
        && let Some(holder) = levels[..expect].iter().rposition(|z| {
            z.kind != ZoneKind::Covered && matches!(z.control, 50000 | 50005 | ITEM_GROUP)
        })
    {
        expect = (holder + 1..expect)
            .rev()
            .find(|&i| levels[i].control != LAYOUT_GROUP && rules.worth_default(&levels[i]))
            .unwrap_or(holder);
    }
    let Some(default) = levels.iter().position(|z| Some(*z) == picked) else {
        return Err(TestCaseError::fail("the pick is not a level"));
    };
    // A wide, padded image or a leading/trailing thumbnail first
    // promotes its link. The ordinary row checks still apply to that link.
    if expect > 0 && levels[expect].control == 50_006 {
        let image = levels[expect].rect;
        let action = levels[expect - 1];
        let r = action.rect;
        let wide = image.width() >= image.height() && image.width() * 4 >= r.width() * 3;
        let inset = r
            .left
            .abs_diff(image.left)
            .min(r.right.abs_diff(image.right));
        let thumbnail = expect > 1
            && matches!(levels[expect - 2].control, 50_007 | 50_008)
            && levels[expect - 2].kind != ZoneKind::Covered
            && image.width() * 4 <= r.width()
            && inset <= (DEFAULT_LEVEL_SIDE_DIP * scale).div_ceil(100);
        if action.control == 50_005
            && action.kind != ZoneKind::Covered
            && r.intersect(&image) == Some(image)
            && image.height() * 2 >= r.height()
            && ((wide && inset <= NEAR_RECT_PX) || thumbnail)
        {
            prop_assert!(default < expect);
            expect -= 1;
        }
    }
    // When a row wins over a cell's contents, check both steps. First
    // verify exactly what can yield to the cell, then apply the ordinary
    // cell-to-row checks below.
    if default + 1 < expect
        && levels[default].control == 50_029
        && levels[default + 1].control == 50_029
        && levels[default + 1].kind != ZoneKind::Covered
    {
        let cell = levels[default + 1].rect;
        let inside = levels[expect];
        let r = inside.rect;
        prop_assert!(
            levels[default + 2..expect]
                .iter()
                .all(|z| z.kind == ZoneKind::Covered)
        );
        prop_assert!(
            cell.left <= r.left
                && cell.top <= r.top
                && cell.right >= r.right
                && cell.bottom >= r.bottom
        );
        if inside.control == LAYOUT_GROUP {
            prop_assert!(r.width() * 4 >= cell.width() * 3);
            prop_assert!(r.height() * 2 >= cell.height());
        } else {
            prop_assert_eq!(inside.control, 50_008);
            prop_assert!(!at_least_dip(r.height(), 48, scale));
            let tail: Vec<_> = levels[expect + 1..].iter().map(|z| z.control).collect();
            prop_assert!(matches!(tail.as_slice(), [50_006] | [50_007, 50_006]));
        }
        expect = default + 1;
    }
    // Inset actions, card illustrations, app bar rows and table cells can yield to their
    // parent, the nearest level around them that is not underneath.
    if default != expect {
        prop_assert!(default < expect && levels[default].kind != ZoneKind::Covered);
        prop_assert!(
            levels[default + 1..expect]
                .iter()
                .all(|z| z.kind == ZoneKind::Covered)
        );
        let (outer, inner) = (levels[default], levels[expect]);
        let (row, action) = (outer.rect, inner.rect);
        let page = levels[..default].iter().any(|z| z.control == 50030);
        let held = row.left <= action.left
            && row.top <= action.top
            && row.right >= action.right
            && row.bottom >= action.bottom;
        let tol = (NEAR_LEVEL_DIP * scale / 100).max(NEAR_RECT_PX);
        let cell = action.top.abs_diff(row.top) <= tol && action.bottom.abs_diff(row.bottom) <= tol;
        if outer.control == 50040 {
            prop_assert!(matches!(inner.control, 50010 | 50018 | 50021 | 50037));
            prop_assert_eq!((action.left, action.right), (row.left, row.right));
        } else if outer.control == LAYOUT_GROUP && inner.control == LAYOUT_GROUP {
            prop_assert!(held && row.top == action.top && row.bottom == action.bottom);
            prop_assert!(row.left == action.left || row.right == action.right);
            prop_assert!(action.width() * 4 >= row.width() * 3);
            prop_assert!(!at_least_dip(row.width() - action.width(), 48, scale));
            let pane = levels[..default].iter().any(|z| {
                z.control == 50_030
                    && z.rect.top < row.top
                    && z.rect.bottom > row.bottom
                    && row.width() * 4 >= z.rect.width() * 3
                    && row.height() * 4 >= z.rect.height() * 3
            });
            prop_assert!(pane);
        } else if inner.control == 50006 {
            prop_assert!(matches!(outer.control, 50026 | LAYOUT_GROUP | ITEM_GROUP));
            prop_assert!(action.width() * action.height() * 2 <= row.width() * row.height());
            prop_assert!(page);
        } else if outer.control == 50029 && inner.control == 50029 {
            prop_assert!(held && cell);
        } else {
            prop_assert!(matches!(
                outer.control,
                50007 | 50011 | 50019 | 50024 | 50029
            ));
            prop_assert!(action.width() * 4 >= row.width() * 3);
            prop_assert!(action.height() * 2 >= row.height());
        }
    }
    if default > 0 {
        let r = levels[default].rect;
        // A bar (menu, menu bar, status bar, tab, tool bar, title bar, app bar) lights
        // from its own, lower side.
        let bar = matches!(
            levels[default].control,
            50009 | 50010 | 50017 | 50018 | 50021 | 50037 | 50040
        );
        let side = if bar {
            BAR_LEVEL_SIDE_DIP
        } else {
            DEFAULT_LEVEL_SIDE_DIP
        };
        prop_assert!(at_least_dip(r.width().min(r.height()), side, scale));
        prop_assert!(
            u64::from(r.width()) * u64::from(r.height()) * 10_000
                >= DEFAULT_LEVEL_AREA_DIP2 * u64::from(scale) * u64::from(scale)
        );
    }
    // Wheel down from the default reaches every smaller level, wheel up comes back.
    let last = levels.len() - 1;
    prop_assert_eq!(level.wheel(&levels, -32), Some(levels[last]));
    prop_assert_eq!(
        level.wheel(
            &levels,
            i32::try_from(last - default).map_err(|e| TestCaseError::fail(e.to_string()))?
        ),
        Some(levels[default])
    );
    prop_assert_eq!(level.pick(&levels), Some(levels[default]));
    Ok(())
}

/// A table's row (DataItem) whose cell (DataItem, as tall as the row) is under three
/// quarters of its width: the row lights by the table rule, not as a padded action.
#[test]
fn a_table_row_whose_cell_is_narrower_than_three_quarters_still_passes_the_oracle() {
    let r = |l, t, rr, b| Rect {
        left: l,
        top: t,
        right: rr,
        bottom: b,
    };
    let input = [
        Zone {
            rect: r(0, 0, 1000, 800),
            kind: ZoneKind::Window,
            depth: 0,
            raw_depth: 0,
            control: 0,
        },
        zone(r(10, 10, 990, 790), false, 50_030),
        zone(r(100, 100, 300, 300), false, 50_029),
        zone(r(135, 100, 265, 300), false, 50_029),
    ];
    check_levels(&input, 100).unwrap();
    let mut padded = input.to_vec();
    padded.push(zone(r(142, 110, 258, 290), false, LAYOUT_GROUP));
    check_levels(&padded, 100).unwrap();
}

#[test]
fn an_editor_gutter_passes_the_level_oracle() {
    let r = |left, top, right, bottom| Rect {
        left,
        top,
        right,
        bottom,
    };
    let input = [
        Zone {
            rect: r(0, 0, 1600, 1000),
            kind: ZoneKind::Window,
            depth: 0,
            raw_depth: 0,
            control: 0,
        },
        zone(r(0, 80, 1600, 1000), false, 50_030),
        zone(r(22, 158, 1578, 978), false, LAYOUT_GROUP),
        zone(r(65, 158, 1578, 978), false, LAYOUT_GROUP),
    ];
    check_levels(&input, 100).unwrap();
}

proptest! {
    #[test]
    fn built_levels_keep_the_window_pass_the_floor_are_never_near_and_pick_the_default(
        input in chain(),
        scale in prop::sample::select(&SCALES[..]),
    ) {
        check_levels(&input, scale)?;
    }

    #[test]
    fn first_light_in_a_list_preserves_the_chain_and_warm_pick(
        scale in prop::sample::select(&SCALES[..]),
        offset in -6000i32..6000,
        x in 164i32..836,
        distance in -10i32..42,
        above in any::<bool>(),
    ) {
        let shifted = |left, top, right, bottom| Rect { left, top, right, bottom }.translate(offset, -offset);
        let list = shifted(80, 80, 920, 720);
        let row = shifted(200, 220, 800, 416);
        let rules = ZoneScale::new(scale);
        let tree = ZoneTree::at_scale(
            shifted(0, 0, 1000, 800),
            [zone(list, false, 50_008), zone(row, false, 50_007)],
            rules,
        );
        let y = if above { row.top - distance } else { row.bottom - 1 + distance };
        let p = Point { x: x + offset, y };
        let mut ordinary = tree.chain(p);
        let normal = ZoneLevel::default().build(&mut ordinary, rules).unwrap();
        let mut chain = tree.chain(p);
        let mut level = ZoneLevel::default();
        prop_assert_eq!(level.build_for_hover(&mut chain, rules, p, false), Some(normal));
        let cold = level.build_for_hover(&mut chain, rules, p, true).unwrap();
        prop_assert_eq!(&chain, &ordinary);
        let gap = (row.left..row.right).contains(&p.x)
            && distance > (scale * 2).div_ceil(100) as i32;
        prop_assert_eq!(cold.rect, if gap { list } else { normal.rect });
        prop_assert_eq!(level.wheel(&chain, i32::MAX), Some(chain[0]));
        for z in &chain[1..] {
            prop_assert_eq!(level.wheel(&chain, -1), Some(*z));
        }
    }

    #[test]
    fn tree_chains_pass_the_floor_and_hold_no_near_levels(
        zones in prop::collection::vec(
            (0i32..900, 0i32..700, 1i32..400, 1i32..400, 0u8..3, 50_000u16..50_041),
            0..60,
        ),
        scale in prop::sample::select(&SCALES[..]),
        points in prop::collection::vec((0i32..1000, 0i32..800), 1..8),
    ) {
        let window = Rect { left: 0, top: 0, right: 1000, bottom: 800 };
        let rules = ZoneScale::new(scale);
        let inner = zones.into_iter().map(|(x, y, w, h, kind, control)| {
            zone_of(Rect { left: x, top: y, right: x + w, bottom: y + h }, kind, control)
        });
        let tree = ZoneTree::at_scale(window, inner, rules);
        for (x, y) in points {
            let chain = tree.chain(Point { x, y });
            for z in chain.iter().skip(1) {
                prop_assert!(rules.large_enough(&z.rect));
            }
            for pair in chain.windows(2) {
                prop_assert!(!rules.near(&pair[0].rect, &pair[1].rect));
            }
        }
    }
    /// An empty layer is an ordinary part at every point, but where it would light: there
    /// the zones may be the ones without any layer, if the wheel loses no level but the box.
    #[test]
    fn an_empty_layer_changes_a_chain_only_where_it_would_light(
        zones in prop::collection::vec(
            (0i32..900, 0i32..700, 1i32..500, 1i32..500, 0u8..3, control()),
            0..40,
        ),
        layers in prop::collection::vec(
            (0usize..40, 0i32..200, 0i32..200, 300i32..1000, 300i32..800),
            1..4,
        ),
        scale in prop::sample::select(&SCALES[..]),
        points in prop::collection::vec((0i32..1000, 0i32..800), 1..40),
    ) {
        let window = Rect { left: 0, top: 0, right: 1000, bottom: 800 };
        let scale = ZoneScale::new(scale);
        let bare: Vec<Zone> = zones
            .into_iter()
            .map(|(x, y, w, h, kind, control)| {
                zone_of(Rect { left: x, top: y, right: x + w, bottom: y + h }, kind, control)
            })
            .collect();
        let with = |kind| {
            let mut all = bare.clone();
            for &(at, x, y, w, h) in &layers {
                let r = Rect { left: x, top: y, right: x + w, bottom: y + h };
                all.insert(at.min(all.len()), Zone { kind, ..zone(r, false, 50_026) });
            }
            ZoneTree::at_scale(window, all, scale)
        };
        let (layered, plain) = (with(ZoneKind::Layer), with(ZoneKind::Part));
        let bare = ZoneTree::at_scale(window, bare.iter().copied(), scale);
        let places =
            |c: &[Zone]| c.iter().map(|z| (z.rect, z.control, z.depth)).collect::<Vec<_>>();
        let levels = |mut c: Vec<Zone>| {
            let lit = ZoneLevel::default().build(&mut c, scale).map(|z| z.rect);
            (lit, c.iter().map(|z| z.rect).collect::<Vec<_>>())
        };
        for (x, y) in points {
            let p = Point { x, y };
            let (new, old) = (layered.chain(p), plain.chain(p));
            if places(&new) != places(&old) {
                prop_assert_eq!(places(&new), places(&bare.chain(p)), "{:?}", p);
                let ((lit, new), (box_lit, old)) = (levels(new), levels(old));
                prop_assert!(layers.iter().any(|&(_, x, y, w, h)| {
                    let r = Rect { left: x, top: y, right: x + w, bottom: y + h };
                    r.intersect(&window) == box_lit
                }), "{:?}: {:?}", p, box_lit);
                prop_assert_ne!(lit, box_lit, "{:?}", p);
                let kept = |r: &Rect| Some(*r) == box_lit || new.contains(r);
                prop_assert!(old.iter().all(kept), "{:?}: {:?} {:?}", p, old, new);
            }
        }
    }

    #[test]
    fn tree_chains_step_one_level_at_a_time_into_held_zones_of_the_tree(
        zones in prop::collection::vec(
            (0i32..900, 0i32..700, 1i32..400, 1i32..400, 0u8..3, 50_000u16..50_041),
            0..80,
        ),
        scale in prop::sample::select(&SCALES[..]),
        points in prop::collection::vec((-20i32..1020, -20i32..820), 1..16),
    ) {
        let window = Rect { left: 0, top: 0, right: 1000, bottom: 800 };
        let inner = zones.into_iter().map(|(x, y, w, h, kind, control)| {
            zone_of(Rect { left: x, top: y, right: x + w, bottom: y + h }, kind, control)
        });
        let tree = ZoneTree::at_scale(window, inner, ZoneScale::new(scale));
        let all: Vec<Zone> = tree.zones().collect();
        prop_assert_eq!(all.len(), tree.len());
        prop_assert_eq!(all[0], tree.window());
        for (x, y) in points {
            let p = Point { x, y };
            let mut chain = Vec::new();
            let end = tree.chain_into(p, &mut chain);
            if !window.contains(p) {
                prop_assert!(chain.is_empty());
                prop_assert_eq!(ZoneLevel::default().build(&mut chain, ZoneScale::new(scale)), None);
                continue;
            }
            prop_assert_eq!(chain[0], tree.window());
            for pair in chain.windows(2) {
                prop_assert_eq!(pair[1].depth, pair[0].depth + 1);
                let (o, i) = (pair[0].rect, pair[1].rect);
                prop_assert!(o.left <= i.left && o.top <= i.top && o.right >= i.right && o.bottom >= i.bottom);
            }
            // A covered level the walk passed over is a piece of a covered zone, and can sit
            // between two others, which moves the depth of those after it.
            for z in &chain {
                let piece = |t: &Zone| {
                    t.kind == ZoneKind::Covered
                        && t.control == z.control
                        && t.rect.intersect(&z.rect) == Some(z.rect)
                };
                let whole = |t: &Zone| Zone { depth: z.depth, ..*t } == *z;
                prop_assert!(all.iter().any(whole) || (z.kind == ZoneKind::Covered && all.iter().any(piece)));
            }
            let last = chain[chain.len() - 1].rect;
            prop_assert!(last.contains(p) || last.contains(end));
        }
    }
}

#[test]
fn seeded_zones_and_occlusion_are_translation_invariant_across_negative_and_mixed_monitors() {
    use snip_geometry::{
        Monitor, MonitorId, OccludeScratch, RawPart, clip_parts_to_ancestors, occlude_rect_at,
        occlude_rects,
    };

    let seed: u64 = 0x20AE_5090_2026_1229;
    let mut state = seed;
    let mut next_u64 = || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };

    let base_win = Rect {
        left: 0,
        top: 0,
        right: 1000,
        bottom: 800,
    };
    let shifts = [(-3840i32, -2160i32), (-1920, 0), (0, -1080), (1920, -500)];

    for case in 0..40usize {
        let scale = ZoneScale::new(SCALES[case % SCALES.len()]);
        let mut raw = Vec::new();
        for i in 0..24usize {
            let x = (next_u64() as i32).rem_euclid(700);
            let y = (next_u64() as i32).rem_euclid(500);
            let w = (next_u64() as i32).rem_euclid(400) + 20;
            let h = (next_u64() as i32).rem_euclid(350) + 20;
            raw.push(RawPart {
                rect: Rect {
                    left: x,
                    top: y,
                    right: x + w,
                    bottom: y + h,
                },
                parent: (i > 0 && next_u64() % 3 != 0).then(|| (next_u64() as usize) % i),
                control: 50_000 + (next_u64() as u16 % 41),
                skip: next_u64() % 11 == 0,
            });
        }
        let (dx, dy) = shifts[case % shifts.len()];
        let shifted_win = base_win.translate(dx, dy);
        let shifted_raw: Vec<RawPart> = raw
            .iter()
            .map(|p| RawPart {
                rect: p.rect.translate(dx, dy),
                ..*p
            })
            .collect();

        let z0 = clip_parts_to_ancestors(base_win, &raw, scale);
        let z1 = clip_parts_to_ancestors(shifted_win, &shifted_raw, scale);
        assert_eq!(
            z0.len(),
            z1.len(),
            "seed={seed:#x} case={case}: clip_parts count changed under shift ({dx},{dy})"
        );
        for (a, b) in z0.iter().zip(&z1) {
            assert_eq!(
                a.rect.translate(dx, dy),
                b.rect,
                "seed={seed:#x} case={case}: clipped rect shifted mismatch"
            );
            assert_eq!((a.kind, a.control, a.depth), (b.kind, b.control, b.depth));
        }

        let t0 = ZoneTree::at_scale(base_win, z0.iter().copied(), scale);
        let t1 = ZoneTree::at_scale(shifted_win, z1.iter().copied(), scale);
        for _ in 0..8 {
            let p = Point {
                x: (next_u64() as i32).rem_euclid(1000),
                y: (next_u64() as i32).rem_euclid(800),
            };
            let c0 = t0.chain(p);
            let c1 = t1.chain(Point {
                x: p.x + dx,
                y: p.y + dy,
            });
            assert_eq!(c0.len(), c1.len(), "seed={seed:#x} case={case} p={p:?}");
            for (a, b) in c0.iter().zip(&c1) {
                assert_eq!(a.rect.translate(dx, dy), b.rect);
            }
        }

        // Mixed-DPI window spanning a 100% negative monitor and a 300% primary monitor.
        let monitors = [
            Monitor {
                id: MonitorId(1),
                bounds: Rect {
                    left: -1000,
                    top: 0,
                    right: 0,
                    bottom: 800,
                },
                scale_percent: 100,
                hdr: false,
            },
            Monitor {
                id: MonitorId(2),
                bounds: Rect {
                    left: 0,
                    top: 0,
                    right: 1000,
                    bottom: 800,
                },
                scale_percent: 300,
                hdr: false,
            },
        ];
        let span_win = Rect {
            left: -500,
            top: 0,
            right: 500,
            bottom: 800,
        };
        let span_zones: Vec<Zone> = z0
            .iter()
            .map(|z| Zone {
                rect: z.rect.translate(-500, 0),
                ..*z
            })
            .collect();
        let multi = ZoneTree::across_monitors(span_win, span_zones, &monitors, ZoneScale::new(100));
        for p in [Point { x: -250, y: 400 }, Point { x: 250, y: 400 }] {
            let chain = multi.chain(p);
            assert_eq!(
                chain[0].rect, span_win,
                "seed={seed:#x} case={case} p={p:?}"
            );
            for pair in chain.windows(2) {
                assert_eq!(pair[0].rect.intersect(&pair[1].rect), Some(pair[1].rect));
            }
        }

        // Occlusion: every piece returned by occlude_rects is disjoint from all occluders,
        // and agrees with occlude_rect_at at any uncovered point.
        let occluders: Vec<Rect> = (0..3)
            .map(|_| {
                let x = dx + (next_u64() as i32).rem_euclid(1000);
                let y = dy + (next_u64() as i32).rem_euclid(800);
                Rect {
                    left: x,
                    top: y,
                    right: x + (next_u64() as i32).rem_euclid(400),
                    bottom: y + (next_u64() as i32).rem_euclid(400),
                }
            })
            .collect();
        let mut scratch = OccludeScratch::default();
        let mut pieces = Vec::new();
        if occlude_rects(shifted_win, &occluders, true, &mut scratch, &mut pieces) {
            for r in &pieces {
                assert_eq!(r.intersect(&shifted_win), Some(*r));
                for occ in &occluders {
                    assert_eq!(
                        r.intersect(occ),
                        None,
                        "seed={seed:#x} case={case}: piece {r:?} overlaps occluder {occ:?}"
                    );
                }
            }
            let probe = Point {
                x: shifted_win.left + (next_u64() as i32).rem_euclid(1000),
                y: shifted_win.top + (next_u64() as i32).rem_euclid(800),
            };
            let covered = occluders.iter().any(|o| o.contains(probe));
            let at = occlude_rect_at(shifted_win, probe, &occluders, true, &mut scratch);
            assert_eq!(
                at.is_none(),
                covered,
                "seed={seed:#x} case={case} probe={probe:?}"
            );
        }
    }
}
