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
