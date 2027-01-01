//! Property tests for `Layout`.

use proptest::prelude::*;
use snip_geometry::{Layout, Monitor, MonitorId, Point, Rect};

/// One to four monitors in a row, each with its own size, vertical offset and gap before it,
/// so they never overlap. Small coordinates keep the brute-force pixel count cheap.
fn layout() -> impl Strategy<Value = Layout> {
    prop::collection::vec((1i32..20, 1i32..20, -10i32..10, 0i32..5), 1..=4).prop_filter_map(
        "monitors in a row never overlap",
        |specs| {
            let mut x = -15;
            let monitors = specs
                .into_iter()
                .enumerate()
                .map(|(i, (w, h, top, gap))| {
                    x += gap;
                    let bounds = Rect {
                        left: x,
                        top,
                        right: x + w,
                        bottom: top + h,
                    };
                    x += w;
                    Monitor {
                        id: MonitorId(i as u32),
                        bounds,
                        scale_percent: 100,
                        hdr: false,
                    }
                })
                .collect();
            Layout::new(monitors).ok()
        },
    )
}

fn rect() -> impl Strategy<Value = Rect> {
    (-30i32..60, -20i32..20, -5i32..60, -5i32..30).prop_map(|(l, t, w, h)| Rect {
        left: l,
        top: t,
        right: l + w,
        bottom: t + h,
    })
}

fn area(r: &Rect) -> u64 {
    u64::from(r.width()) * u64::from(r.height())
}

proptest! {
    #[test]
    fn split_areas_sum_to_the_covered_area(layout in layout(), r in rect()) {
        let split_area: u64 = layout.split(r).iter().map(|(_, part)| area(part)).sum();
        let mut covered = 0u64;
        for y in r.top..r.bottom {
            for x in r.left..r.right {
                if layout.monitor_at(Point { x, y }).is_some() {
                    covered += 1;
                }
            }
        }
        prop_assert_eq!(split_area, covered);
    }

    #[test]
    fn every_split_part_lies_on_its_monitor(layout in layout(), r in rect()) {
        for (id, part) in layout.split(r) {
            let m = layout.monitors().iter().find(|m| m.id == id).unwrap();
            prop_assert_eq!(m.bounds.intersect(&part), Some(part));
        }
    }
}

#[test]
fn layout_rejects_empty_and_reversed_monitors() {
    for bad in [
        Rect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        Rect {
            left: 1920,
            top: 0,
            right: 0,
            bottom: 1080,
        },
        Rect {
            left: 0,
            top: 1080,
            right: 1920,
            bottom: 1080,
        },
    ] {
        let m = Monitor {
            id: MonitorId(1),
            bounds: bad,
            scale_percent: 100,
            hdr: false,
        };
        assert_eq!(
            Layout::new(vec![m]).err(),
            Some(snip_geometry::LayoutError::EmptyMonitor(MonitorId(1))),
            "empty or reversed monitor {bad:?} must be rejected"
        );
    }
}

#[test]
fn nearest_does_not_overflow_near_i32_limits() {
    let layout = Layout::new(vec![
        Monitor {
            id: MonitorId(1),
            bounds: Rect {
                left: i32::MIN,
                top: 0,
                right: i32::MIN + 1920,
                bottom: 1080,
            },
            scale_percent: 100,
            hdr: false,
        },
        Monitor {
            id: MonitorId(2),
            bounds: Rect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            scale_percent: 100,
            hdr: false,
        },
    ])
    .unwrap();
    assert_eq!(
        layout
            .nearest(Point {
                x: i32::MAX,
                y: 500
            })
            .id,
        MonitorId(2)
    );
    assert_eq!(
        layout
            .nearest(Point {
                x: i32::MIN,
                y: i32::MAX
            })
            .id,
        MonitorId(1)
    );
}

#[test]
fn seeded_mixed_scale_negative_rotated_and_tiny_layouts() {
    use snip_geometry::Size;
    use snip_geometry::video::{
        even_size, recording_zone, uses_hardware_encoder, zone_is_recordable,
    };

    let seed: u64 = 0x1A70_0900_2026_1229;
    let mut state = seed;
    let mut next_u64 = || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    let scales = [100u32, 125, 150, 175, 200, 225, 250, 300];
    // Shapes: rotated/tall, ultrawide, standard, very small.
    let shapes = [
        (1080i32, 1920i32),
        (1440, 2560),
        (3840, 2160),
        (800, 600),
        (320, 240),
        (60, 1200),
        (48, 48),
        (16, 16),
    ];

    let exact_dist_sq = |r: Rect, p: Point| -> u128 {
        let axis = |v: i32, lo: i32, hi: i32| -> u128 {
            let (v, first, last) = (i64::from(v), i64::from(lo), i64::from(hi) - 1);
            (first - v).max(v - last).max(0) as u128
        };
        let dx = axis(p.x, r.left, r.right);
        let dy = axis(p.y, r.top, r.bottom);
        dx * dx + dy * dy
    };

    for case in 0..200usize {
        let count = (next_u64() as usize % 4) + 1;
        let mut monitors = Vec::with_capacity(count);
        // Place monitors left of, above, right of, and below origin without overlap.
        let mut x = -4000i32 + (next_u64() as i32).rem_euclid(1000);
        for i in 0..count {
            let (w, h) = shapes[next_u64() as usize % shapes.len()];
            let top = -2500i32 + (next_u64() as i32).rem_euclid(3500);
            let gap = (next_u64() as i32).rem_euclid(200);
            x += gap;
            monitors.push(Monitor {
                id: MonitorId(i as u32 + 1),
                bounds: Rect {
                    left: x,
                    top,
                    right: x + w,
                    bottom: top + h,
                },
                scale_percent: scales[next_u64() as usize % scales.len()],
                hdr: next_u64() & 1 == 1,
            });
            x += w;
        }
        let layout = Layout::new(monitors.clone())
            .unwrap_or_else(|e| panic!("seed={seed:#x} case={case}: {e}"));
        let vb = layout.virtual_bounds();
        assert!(!vb.is_empty(), "seed={seed:#x} case={case}: empty vb");
        for m in layout.monitors() {
            assert_eq!(vb.intersect(&m.bounds), Some(m.bounds));
        }

        // Check nearest against exact u128 oracle at 12 points including extremes.
        let mut pts = vec![
            Point {
                x: i32::MIN,
                y: i32::MIN,
            },
            Point {
                x: i32::MAX,
                y: i32::MAX,
            },
            Point {
                x: vb.left,
                y: vb.top,
            },
            Point {
                x: vb.right - 1,
                y: vb.bottom - 1,
            },
        ];
        for _ in 0..8 {
            pts.push(Point {
                x: -6000 + (next_u64() as i32).rem_euclid(14000),
                y: -4000 + (next_u64() as i32).rem_euclid(10000),
            });
        }
        for p in pts {
            let got = layout.nearest(p);
            if let Some(at) = layout.monitor_at(p) {
                assert_eq!(got.id, at.id, "seed={seed:#x} case={case} p={p:?}");
            }
            let expected = layout
                .monitors()
                .iter()
                .min_by_key(|m| exact_dist_sq(m.bounds, p))
                .unwrap();
            assert_eq!(got.id, expected.id, "seed={seed:#x} case={case} p={p:?}");
        }

        // Check recording_zone picks the monitor with maximum overlap area (first on tie).
        let mon_rects: Vec<Rect> = layout.monitors().iter().map(|m| m.bounds).collect();
        let zone = Rect {
            left: -5000 + (next_u64() as i32).rem_euclid(10000),
            top: -3000 + (next_u64() as i32).rem_euclid(6000),
            right: -5000 + (next_u64() as i32).rem_euclid(10000) + 1200,
            bottom: -3000 + (next_u64() as i32).rem_euclid(6000) + 900,
        };
        let got = recording_zone(zone, &mon_rects);
        let parts = layout.split(zone);
        if parts.is_empty() {
            assert_eq!(got, None, "seed={seed:#x} case={case}");
        } else {
            let (idx, part) = got
                .unwrap_or_else(|| panic!("seed={seed:#x} case={case}: expected recording_zone"));
            assert_eq!(mon_rects[idx].intersect(&zone), Some(part));
            let best_area = area(&part);
            for (_, p) in &parts {
                assert!(best_area >= area(p), "seed={seed:#x} case={case}");
            }
        }

        // Check video size rules.
        let s = Size {
            w: (next_u64() as u32) % 4096,
            h: (next_u64() as u32) % 4096,
        };
        let e = even_size(s);
        assert_eq!(e.w % 2, 0);
        assert_eq!(e.h % 2, 0);
        assert!(e.w <= s.w && s.w - e.w <= 1);
        assert!(e.h <= s.h && s.h - e.h <= 1);
        assert_eq!(even_size(e), e);
        if uses_hardware_encoder(s) {
            assert!(zone_is_recordable(s), "seed={seed:#x} case={case} s={s:?}");
        }
    }
}
