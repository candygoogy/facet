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
