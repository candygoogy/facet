//! Rectangle mode's zone levels: the floor, the near-duplicate rule and the default level hold
//! for any chain and tree at any display scale.

use proptest::prelude::*;
use snip_geometry::{
    BAR_LEVEL_SIDE_DIP, DEFAULT_LEVEL_AREA_DIP2, DEFAULT_LEVEL_SIDE_DIP, ITEM_GROUP, LAYOUT_GROUP,
    MIN_LEVEL_SIDE_DIP, NEAR_LEVEL_DIP, NEAR_RECT_PX, Point, RawPart, Rect, Zone, ZoneKind,
    ZoneLevel, ZoneScale, ZoneTree, clip_parts_to_ancestors, clip_parts_without_bands,
};

const SCALES: [u32; 8] = [100, 125, 150, 175, 200, 225, 250, 300];

/// A zone of any kind below the window: 0 a part, 1 a child window, 2 a covered part, 3 a
/// part taking the pointer only in its lower half.
fn zone_of(rect: Rect, kind: u8, control: u16) -> Zone {
    let from = if kind == 3 {
        rect.top + (rect.bottom - rect.top) / 2
    } else {
        i32::MIN
    };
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
        from,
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
        from: i32::MIN,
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
                from: i32::MIN,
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
            from: i32::MIN,
            control: 0,
        },
        zone(r(10, 10, 990, 790), false, 50_030),
        zone(r(100, 100, 300, 300), false, 50_029),
        zone(r(135, 100, 265, 300), false, 50_029),
    ];
    check_levels(&input, 100).unwrap();
}

/// A box in DIP: left, top, width, height.
type Dip = (i32, i32, i32, i32);

/// A page with a sticky header, in DIP.
#[derive(Debug, Clone)]
struct Sticky {
    /// Left and right of the column holding it all; the whole page for `None`.
    column: Option<(i32, i32)>,
    /// A 3 DIP strip (a progress bar) at the very top, before the header.
    strip: bool,
    header: i32,
    /// A second strip right under the header.
    second: Option<i32>,
    /// Top and height of what scrolls behind the header, as wide as it.
    body: (i32, i32),
    /// Boxes in the body, each with controls in it.
    posts: Vec<(i32, i32, Vec<(u16, Dip)>)>,
    /// A dialog in the body: 0 none, 1 without bounds, 2 far down, 3 near the header.
    dialog: u8,
    /// Narrower layers beside the body, before (`true`) or after it.
    layers: Vec<(bool, u16, Dip, Vec<Dip>)>,
}

fn sticky() -> impl Strategy<Value = Sticky> {
    // Near the header, so many of them reach over its bottom edge.
    let small = || (0i32..560, 60i32..260, 12i32..200, 12i32..60);
    let control = prop::sample::select(&[50_000u16, 50_005, 50_007, 50_029][..]);
    let posts = prop::collection::vec(
        (
            -300i32..300,
            40i32..600,
            prop::collection::vec((control, small()), 0..4),
        ),
        0..4,
    );
    let layer = (
        any::<bool>(),
        prop::sample::select(&[50_026u16, LAYOUT_GROUP, 50_009, 50_032][..]),
        (0i32..400, 60i32..200, 60i32..500, 40i32..500),
        prop::collection::vec(small(), 0..3),
    );
    (
        prop::option::of(Just((400, 1000))),
        any::<bool>(),
        40i32..150,
        prop::option::of(20i32..60),
        (-2000i32..240, 60i32..6000),
        posts,
        0u8..4,
        prop::collection::vec(layer, 0..3),
    )
        .prop_map(
            |(column, strip, header, second, body, posts, dialog, layers)| Sticky {
                column,
                strip,
                header,
                second,
                body,
                posts,
                dialog,
                layers,
            },
        )
}

/// Who a control of a [`Sticky`] page belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Of {
    Header,
    Body,
    /// A layer, or a dialog in the body.
    Front,
}

/// The parts of a [`Sticky`] page in pixels.
struct StickyParts {
    raw: Vec<RawPart>,
    controls: Vec<(usize, Of)>,
    /// The layers and dialogs.
    fronts: Vec<usize>,
    /// The header's bottom.
    line: i32,
}

fn sticky_parts(page: &Sticky, scale: u32) -> StickyParts {
    let s = |v: i32| v * scale as i32 / 100;
    let r = |l, t, w, h| Rect {
        left: s(l),
        top: s(t),
        right: s(l + w),
        bottom: s(t + h),
    };
    let mut raw: Vec<RawPart> = Vec::new();
    let mut controls = Vec::new();
    let mut fronts = Vec::new();
    let mut add = |rect, parent, control| {
        raw.push(RawPart {
            rect,
            parent,
            control,
            skip: false,
        });
        raw.len() - 1
    };
    let doc = add(r(0, 80, 1600, 920), None, 50_030);
    let (left, right) = page.column.unwrap_or((0, 1600));
    let wide = right - left;
    let top = match page.column {
        Some(_) => add(r(left, 80, wide, 920), Some(doc), LAYOUT_GROUP),
        None => doc,
    };
    if page.strip {
        add(r(left, 80, wide, 3), Some(top), LAYOUT_GROUP);
    }
    let header = add(r(left, 80, wide, page.header), Some(top), LAYOUT_GROUP);
    for k in 0..3 {
        let tab = r(left + 10 + k * 190, 84, 170, page.header - 8);
        let tab = add(tab, Some(header), 50_019);
        controls.push((tab, Of::Header));
        // Its label, around its middle.
        let label = r(left + 60 + k * 190, 80 + page.header / 2 - 10, 70, 20);
        add(label, Some(tab), 50_020);
    }
    let mut line = 80 + page.header;
    if let Some(h) = page.second {
        let bar = add(r(left, line, wide, h), Some(top), LAYOUT_GROUP);
        let tab = r(left + 10, line + 2, 170, h - 4);
        controls.push((add(tab, Some(bar), 50_019), Of::Header));
        line += h;
    }
    for before in [true, false] {
        for (_, control, (x, y, w, h), buttons) in page.layers.iter().filter(|l| l.0 == before) {
            // Never as wide as the header.
            let layer = add(
                r(left + x, *y, (*w).min(wide - x - 40), *h),
                Some(top),
                *control,
            );
            fronts.push(layer);
            for &(bx, by, bw, bh) in buttons {
                let button = r(left + x + bx % w, y + by - 60, bw, bh);
                controls.push((add(button, Some(layer), 50_000), Of::Front));
            }
        }
        if !before {
            continue;
        }
        let body = add(
            r(left, page.body.0, wide, page.body.1),
            Some(top),
            LAYOUT_GROUP,
        );
        for (y, h, links) in &page.posts {
            // Inset, so none is a header of the body.
            let post = add(r(left + 5, *y, wide - 10, *h), Some(body), 50_026);
            for &(control, (lx, ly, lw, lh)) in links {
                controls.push((add(r(left + lx, ly, lw, lh), Some(post), control), Of::Body));
            }
        }
        let dialog = match page.dialog {
            1 => Some(r(0, 0, 0, 0)),
            2 => Some(r(left + 60, 600, 400, 300)),
            3 => Some(r(left + 60, 100, 400, 300)),
            _ => None,
        };
        if let Some(rect) = dialog {
            let dialog = add(rect, Some(body), 50_032);
            fronts.push(dialog);
            let close = r(left + 400, rect.top * 100 / scale as i32 + 10, 40, 32);
            controls.push((add(close, Some(dialog), 50_000), Of::Front));
        }
    }
    StickyParts {
        raw,
        controls,
        fronts,
        line: s(line),
    }
}

/// A sticky header takes no control off the chain: every control the tree without the band
/// rule reaches whole at the centre of what shows of it is still reached there, whole. Only
/// those wholly behind the header are left out, and one partly behind it shows from the
/// header down. What the header holds is reached wherever nothing lies in front.
fn check_sticky(page: &Sticky, scale: u32) -> Result<(), TestCaseError> {
    let rules = ZoneScale::new(scale);
    let StickyParts {
        raw,
        controls,
        fronts,
        line,
    } = sticky_parts(page, scale);
    let doc = raw[0].rect;
    let with = ZoneTree::at_scale(doc, clip_parts_to_ancestors(doc, &raw, rules), rules);
    let without = ZoneTree::at_scale(doc, clip_parts_without_bands(doc, &raw, rules), rules);
    let reached = |tree: &ZoneTree, v: Rect, p: Point| {
        let mut chain = tree.chain(p);
        let _ = ZoneLevel::default().build(&mut chain, rules);
        chain
            .iter()
            .any(|z| z.rect == v || rules.near(&z.rect, &v) && z.rect.contains(p))
    };
    for (i, of) in controls {
        // What its ancestors leave of it.
        let mut shown = Some(raw[i].rect);
        let mut up = raw[i].parent;
        while let Some(a) = up {
            if !raw[a].rect.is_empty() {
                shown = shown.and_then(|r| r.intersect(&raw[a].rect));
            }
            up = raw[a].parent;
        }
        let Some(v) = shown.filter(|v| rules.large_enough(v)) else {
            continue;
        };
        let top = if of == Of::Body {
            v.top.max(line)
        } else {
            v.top
        };
        if v.bottom <= top + rules.step_px() as i32 {
            continue;
        }
        let p = Point {
            x: v.left + (v.right - v.left) / 2,
            y: top + (v.bottom - top) / 2,
        };
        // Something in front of a header's own control can sit in the bare tree under a post
        // that happens to hold the control too: no reach to keep.
        let behind = of == Of::Header && fronts.iter().any(|&k| raw[k].rect.contains(p));
        if !behind && reached(&without, v, p) {
            prop_assert!(
                reached(&with, v, p),
                "{of:?} control {v:?} lost at {p:?}, {scale} %: {:?}",
                with.chain(p)
            );
        }
        if of == Of::Header && !behind {
            prop_assert!(
                reached(&with, v, p),
                "header control {v:?} lost at {p:?}, {scale} %: {:?}",
                with.chain(p)
            );
        }
    }
    Ok(())
}

proptest! {
    #[test]
    fn a_sticky_header_takes_no_control_off_the_chain(
        page in sticky(),
        scale in prop::sample::select(&[100u32, 150, 200][..]),
    ) {
        check_sticky(&page, scale)?;
    }

    #[test]
    fn built_levels_keep_the_window_pass_the_floor_are_never_near_and_pick_the_default(
        input in chain(),
        scale in prop::sample::select(&SCALES[..]),
    ) {
        check_levels(&input, scale)?;
    }

    #[test]
    fn tree_chains_pass_the_floor_and_hold_no_near_levels(
        zones in prop::collection::vec(
            (0i32..900, 0i32..700, 1i32..400, 1i32..400, 0u8..4, 50_000u16..50_041),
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
    #[test]
    fn tree_chains_step_one_level_at_a_time_into_held_zones_of_the_tree(
        zones in prop::collection::vec(
            (0i32..900, 0i32..700, 1i32..400, 1i32..400, 0u8..4, 50_000u16..50_041),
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
                // Below a sticky header, what shows of it.
                let shown = |t: &Zone| {
                    t.from > t.rect.top && Rect { top: t.from, ..t.rect } == z.rect
                };
                prop_assert!(
                    all.iter().any(whole)
                        || all.iter().any(shown)
                        || (z.kind == ZoneKind::Covered && all.iter().any(piece))
                );
            }
            let last = chain[chain.len() - 1].rect;
            prop_assert!(last.contains(p) || last.contains(end));
        }
    }
}
