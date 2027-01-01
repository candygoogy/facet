//! Property tests for `Selection`.

use proptest::prelude::*;
use snip_geometry::{
    Layout, Mode, Monitor, MonitorId, Point, Pointer, Rect, Region, Selection, WindowInfo,
};

fn layout() -> Layout {
    let monitor = |id, left, top, right, bottom| Monitor {
        id: MonitorId(id),
        bounds: Rect {
            left,
            top,
            right,
            bottom,
        },
        scale_percent: 100,
        hdr: false,
    };
    // A gap below the right monitor, and one monitor at negative coordinates.
    let monitors = vec![
        monitor(1, 0, 0, 3840, 2160),
        monitor(2, 3840, 0, 5760, 1080),
        monitor(3, -1920, 500, 0, 1580),
    ];
    match Layout::new(monitors) {
        Ok(layout) => layout,
        Err(e) => unreachable!("fixed layout is valid: {e:?}"),
    }
}

fn windows() -> Vec<WindowInfo> {
    let window = |id, left, top, right, bottom| WindowInfo {
        id,
        bounds: Rect {
            left,
            top,
            right,
            bottom,
        },
        title: String::new(),
    };
    vec![
        window(1, 100, 100, 600, 500),
        window(2, -3000, -200, 200, 900), // partly off the desktop
        window(3, 0, 0, 3840, 2160),
    ]
}

fn mode() -> impl Strategy<Value = Mode> {
    prop_oneof![
        Just(Mode::Rectangle),
        Just(Mode::Window),
        Just(Mode::FullScreen),
        Just(Mode::Freeform),
    ]
}

fn pointer() -> impl Strategy<Value = Pointer> {
    let point = (-4000i32..8000, -1000i32..3500).prop_map(|(x, y)| Point { x, y });
    prop_oneof![
        3 => point.clone().prop_map(Pointer::Move),
        1 => point.clone().prop_map(Pointer::Down),
        1 => point.prop_map(Pointer::Up),
    ]
}

fn bounds_of(region: &Region) -> Rect {
    match region {
        Region::Rect(r) => *r,
        Region::Path(path) => path.bounds(),
    }
}

proptest! {
    #[test]
    fn region_stays_inside_the_desktop_and_non_empty(
        start in mode(),
        events in prop::collection::vec(pointer(), 0..60),
    ) {
        let layout = layout();
        let desktop = layout.virtual_bounds();
        let mut s = Selection::new(start, layout, windows(), 8);
        for ev in events {
            s.on_pointer(ev);
            if let Some(region) = s.region() {
                let b = bounds_of(region);
                prop_assert!(!b.is_empty(), "empty region {:?}", b);
                prop_assert_eq!(b.intersect(&desktop), Some(b), "region outside the desktop");
            }
        }
    }
}

#[test]
fn keyboard_resize_on_narrow_edge_zone_stays_inside_virtual_bounds() {
    let layout = Layout::new(vec![Monitor {
        id: MonitorId(1),
        bounds: Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        },
        scale_percent: 100,
        hdr: false,
    }])
    .unwrap();
    let desktop = layout.virtual_bounds();
    let mut s = Selection::new(Mode::Rectangle, layout, vec![], 8);
    let edge_zone = Rect {
        left: 1918,
        top: 1078,
        right: 1920,
        bottom: 1080,
    };
    assert!(s.set_zone(Some(edge_zone)));
    s.on_pointer(Pointer::Down(Point { x: 1919, y: 1079 }));
    s.on_pointer(Pointer::Up(Point { x: 1919, y: 1079 }));
    assert_eq!(s.region(), Some(&Region::Rect(edge_zone)));

    s.keyboard_step(-1, -1, true);
    let Some(Region::Rect(after)) = s.region() else {
        panic!("expected rect region");
    };
    assert!(!after.is_empty(), "selection became empty: {after:?}");
    assert_eq!(
        after.intersect(&desktop),
        Some(*after),
        "keyboard resize escaped desktop: {after:?} vs {desktop:?}"
    );
}

#[test]
fn large_moves_never_collapse_selection_size_or_make_it_empty() {
    let layout = Layout::new(vec![Monitor {
        id: MonitorId(1),
        bounds: Rect {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        },
        scale_percent: 100,
        hdr: false,
    }])
    .unwrap();
    let desktop = layout.virtual_bounds();
    let mut s = Selection::new(Mode::Rectangle, layout, vec![], 8);
    s.on_pointer(Pointer::Down(Point { x: 100, y: 100 }));
    s.on_pointer(Pointer::Up(Point { x: 400, y: 300 }));
    let orig = Rect {
        left: 100,
        top: 100,
        right: 401,
        bottom: 301,
    };
    assert_eq!(s.region(), Some(&Region::Rect(orig)));

    // Extreme keyboard move must preserve exact width and height.
    s.keyboard_step(i32::MAX, i32::MAX, false);
    let Some(Region::Rect(moved)) = s.region() else {
        panic!("expected rect region");
    };
    assert_eq!(moved.size(), orig.size(), "size shrank to {moved:?}");
    assert_eq!(moved.intersect(&desktop), Some(*moved));

    // Extreme negative move must also preserve exact width and height.
    s.keyboard_step(i32::MIN, i32::MIN, false);
    let Some(Region::Rect(moved_neg)) = s.region() else {
        panic!("expected rect region");
    };
    assert_eq!(
        moved_neg.size(),
        orig.size(),
        "size shrank to {moved_neg:?}"
    );
    assert_eq!(moved_neg.intersect(&desktop), Some(*moved_neg));

    // Extreme Handle::Body drag must also preserve exact width and height.
    s.on_pointer(Pointer::Down(Point { x: 150, y: 100 }));
    s.on_pointer(Pointer::Up(Point {
        x: i32::MAX,
        y: i32::MAX,
    }));
    let Some(Region::Rect(dragged)) = s.region() else {
        panic!("expected rect region");
    };
    assert_eq!(
        dragged.size(),
        orig.size(),
        "body drag shrank to {dragged:?}"
    );
    assert_eq!(dragged.intersect(&desktop), Some(*dragged));
}

#[test]
fn start_keyboard_centers_accurately_on_wide_negative_to_positive_monitor() {
    let layout = Layout::new(vec![Monitor {
        id: MonitorId(1),
        bounds: Rect {
            left: -1_500_000_000,
            top: 0,
            right: 1_500_000_000,
            bottom: 1000,
        },
        scale_percent: 100,
        hdr: false,
    }])
    .unwrap();
    let mut s = Selection::new(Mode::Rectangle, layout, vec![], 8);
    s.start_keyboard();
    assert_eq!(
        s.keyboard_rect(),
        Some(Rect {
            left: -750_000_000,
            top: 250,
            right: 750_000_000,
            bottom: 750,
        })
    );
}

#[test]
fn seeded_selection_invariants_across_negative_mixed_rotated_and_tiny_screens() {
    use snip_geometry::SelKey;

    let seed: u64 = 0x5E1E_C700_2026_1229;
    let mut state = seed;
    let mut next_u64 = || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    let layouts = [
        // Left-of and above primary, mixed scales, rotated portrait screen.
        Layout::new(vec![
            Monitor {
                id: MonitorId(1),
                bounds: Rect {
                    left: -1080,
                    top: -400,
                    right: 0,
                    bottom: 1520,
                },
                scale_percent: 125,
                hdr: false,
            },
            Monitor {
                id: MonitorId(2),
                bounds: Rect {
                    left: 0,
                    top: -1080,
                    right: 1920,
                    bottom: 0,
                },
                scale_percent: 200,
                hdr: false,
            },
            Monitor {
                id: MonitorId(3),
                bounds: Rect {
                    left: 0,
                    top: 0,
                    right: 3840,
                    bottom: 2160,
                },
                scale_percent: 300,
                hdr: true,
            },
        ])
        .unwrap(),
        // Very small monitor (2x2 px).
        Layout::new(vec![Monitor {
            id: MonitorId(1),
            bounds: Rect {
                left: -2,
                top: -2,
                right: 0,
                bottom: 0,
            },
            scale_percent: 100,
            hdr: false,
        }])
        .unwrap(),
    ];
    let modes = [
        Mode::Rectangle,
        Mode::Window,
        Mode::FullScreen,
        Mode::Freeform,
    ];

    for case in 0..100usize {
        let layout = layouts[case % layouts.len()].clone();
        let desktop = layout.virtual_bounds();
        let mut s = Selection::new(
            modes[case % modes.len()],
            layout,
            windows(),
            (next_u64() as i32).rem_euclid(16),
        );
        for step in 0..50usize {
            let pt = Point {
                x: desktop.left.saturating_sub(200)
                    + (next_u64() as i32).rem_euclid((desktop.width().min(10_000) as i32) + 400),
                y: desktop.top.saturating_sub(200)
                    + (next_u64() as i32).rem_euclid((desktop.height().min(10_000) as i32) + 400),
            };
            match next_u64() % 12 {
                0..=2 => {
                    s.on_pointer(Pointer::Move(pt));
                }
                3..=4 => {
                    s.on_pointer(Pointer::Down(pt));
                }
                5..=6 => {
                    s.on_pointer(Pointer::Up(pt));
                }
                7 => {
                    s.start_keyboard();
                }
                8 => {
                    let deltas = [-10, -1, 0, 1, 10, i32::MIN, i32::MAX];
                    let dx = deltas[next_u64() as usize % deltas.len()];
                    let dy = deltas[next_u64() as usize % deltas.len()];
                    s.keyboard_step(dx, dy, next_u64() & 1 == 1);
                }
                9 => {
                    let _ = s.set_zone(Some(Rect {
                        left: desktop.right - 2,
                        top: desktop.bottom - 2,
                        right: desktop.right + 10,
                        bottom: desktop.bottom + 10,
                    }));
                }
                10 => {
                    s.on_key(if next_u64() & 1 == 0 {
                        SelKey::Confirm
                    } else {
                        SelKey::Escape
                    });
                }
                _ => {
                    s.set_mode(modes[next_u64() as usize % modes.len()]);
                }
            }
            if let Some(region) = s.region() {
                let b = bounds_of(region);
                assert!(
                    !b.is_empty(),
                    "seed={seed:#x} case={case} step={step}: empty region {b:?}"
                );
                assert_eq!(
                    b.intersect(&desktop),
                    Some(b),
                    "seed={seed:#x} case={case} step={step}: region {b:?} outside {desktop:?}"
                );
            }
            if let Some(kr) = s.keyboard_rect() {
                assert!(
                    !kr.is_empty(),
                    "seed={seed:#x} case={case} step={step}: empty keyboard_rect {kr:?}"
                );
                assert_eq!(
                    kr.intersect(&desktop),
                    Some(kr),
                    "seed={seed:#x} case={case} step={step}: keyboard_rect {kr:?} outside {desktop:?}"
                );
            }
        }
    }
}
