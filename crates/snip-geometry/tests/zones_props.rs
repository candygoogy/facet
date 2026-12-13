//! Rectangle mode's zone levels: the floor, the near-duplicate rule and the default level hold
//! for any chain and tree at any display scale.

use proptest::prelude::*;
use snip_geometry::{
    BAR_LEVEL_SIDE_DIP, DEFAULT_LEVEL_AREA_DIP2, DEFAULT_LEVEL_SIDE_DIP, MIN_LEVEL_SIDE_DIP, Point,
    Rect, Zone, ZoneKind, ZoneLevel, ZoneScale, ZoneTree,
};

const SCALES: [u32; 8] = [100, 125, 150, 175, 200, 225, 250, 300];

fn zone(rect: Rect, child: bool, control: u16) -> Zone {
    Zone {
        rect,
        kind: if child {
            ZoneKind::Child
        } else {
            ZoneKind::Part
        },
        depth: 0,
        control: if child { 0 } else { control },
    }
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
                49_990u16..50_045,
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

proptest! {
    #[test]
    fn built_levels_keep_the_window_pass_the_floor_are_never_near_and_pick_the_default(
        input in chain(),
        scale in prop::sample::select(&SCALES[..]),
    ) {
        let rules = ZoneScale::new(scale);
        let mut levels = input.clone();
        let mut level = ZoneLevel::default();
        let picked = level.build(&mut levels, rules);

        prop_assert_eq!(levels[0].rect, input[0].rect);
        prop_assert_eq!(levels[0].kind, ZoneKind::Window);
        for z in &levels[1..] {
            prop_assert!(at_least_dip(z.rect.width(), MIN_LEVEL_SIDE_DIP, scale));
            prop_assert!(at_least_dip(z.rect.height(), MIN_LEVEL_SIDE_DIP, scale));
            prop_assert!(input.iter().any(|i| i.rect == z.rect), "a level keeps an input rect");
        }
        for pair in levels.windows(2) {
            prop_assert!(!rules.near(&pair[0].rect, &pair[1].rect));
        }
        // Inset actions, card illustrations and app bar rows can yield to their parent.
        let last_worth = levels.iter().rposition(|z| rules.worth_default(z)).unwrap_or(0);
        let default = levels.iter().position(|z| Some(*z) == picked).unwrap();
        if default != last_worth {
            prop_assert_eq!(default + 1, last_worth);
            let row = levels[default].rect;
            let action = levels[last_worth].rect;
            if levels[default].control == 50040 {
                prop_assert!(matches!(levels[last_worth].control, 50010 | 50018 | 50021 | 50037));
                prop_assert_eq!((action.left, action.right), (row.left, row.right));
            } else if levels[default].control == 50026 {
                prop_assert_eq!(levels[last_worth].control, 50006);
                prop_assert!(action.width() * action.height() * 2 <= row.width() * row.height());
                prop_assert!(levels[..default].iter().any(|z| z.control == 50030));
            } else {
                prop_assert!(matches!(levels[default].control, 50007 | 50011 | 50019 | 50024 | 50029));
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
            let side = if bar { BAR_LEVEL_SIDE_DIP } else { DEFAULT_LEVEL_SIDE_DIP };
            prop_assert!(at_least_dip(r.width().min(r.height()), side, scale));
            prop_assert!(
                u64::from(r.width()) * u64::from(r.height()) * 10_000
                    >= DEFAULT_LEVEL_AREA_DIP2 * u64::from(scale) * u64::from(scale)
            );
        }
        // Wheel down from the default reaches every smaller level, wheel up comes back.
        let last = levels.len() - 1;
        prop_assert_eq!(level.wheel(&levels, -32), Some(levels[last]));
        prop_assert_eq!(level.wheel(&levels, i32::try_from(last - default).unwrap()), Some(levels[default]));
        prop_assert_eq!(level.pick(&levels), Some(levels[default]));
    }

    #[test]
    fn tree_chains_pass_the_floor_and_hold_no_near_levels(
        zones in prop::collection::vec(
            (0i32..900, 0i32..700, 1i32..400, 1i32..400, any::<bool>(), 50_000u16..50_041),
            0..60,
        ),
        scale in prop::sample::select(&SCALES[..]),
        points in prop::collection::vec((0i32..1000, 0i32..800), 1..8),
    ) {
        let window = Rect { left: 0, top: 0, right: 1000, bottom: 800 };
        let rules = ZoneScale::new(scale);
        let inner = zones.into_iter().map(|(x, y, w, h, child, control)| {
            zone(Rect { left: x, top: y, right: x + w, bottom: y + h }, child, control)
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
            (0i32..900, 0i32..700, 1i32..400, 1i32..400, any::<bool>(), 50_000u16..50_041),
            0..80,
        ),
        scale in prop::sample::select(&SCALES[..]),
        points in prop::collection::vec((-20i32..1020, -20i32..820), 1..16),
    ) {
        let window = Rect { left: 0, top: 0, right: 1000, bottom: 800 };
        let inner = zones.into_iter().map(|(x, y, w, h, child, control)| {
            zone(Rect { left: x, top: y, right: x + w, bottom: y + h }, child, control)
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
                continue;
            }
            prop_assert_eq!(chain[0], tree.window());
            for pair in chain.windows(2) {
                prop_assert_eq!(pair[1].depth, pair[0].depth + 1);
                let (o, i) = (pair[0].rect, pair[1].rect);
                prop_assert!(o.left <= i.left && o.top <= i.top && o.right >= i.right && o.bottom >= i.bottom);
            }
            for z in &chain {
                prop_assert!(all.contains(z));
            }
            let last = chain[chain.len() - 1].rect;
            prop_assert!(last.contains(p) || last.contains(end));
            let bridge_px = (u64::from(MIN_LEVEL_SIDE_DIP) * u64::from(scale)).div_ceil(100) as u32;
            prop_assert!(p.x.abs_diff(end.x).max(p.y.abs_diff(end.y)) <= bridge_px);
        }
    }
}
