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
        Err(e) => unreachable!("fixed layout is valid: {e}"),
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
