//! Rectangle mode's zone levels: the floor, the near-duplicate rule and the default level hold
//! for any chain and tree at any display scale.

use proptest::prelude::*;
use snip_geometry::{
    ITEM_GROUP, LAYOUT_GROUP, Point, Rect, Zone, ZoneKind, ZoneLevel, ZoneScale, ZoneTree,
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

proptest! {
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
