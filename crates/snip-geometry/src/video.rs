//! Rules for what a screen recording may cover. Pure.

use crate::{Rect, Size};

/// The smallest recordable side, in pixels, after rounding down to even.
const MIN_SIDE: u32 = 16;

/// `s` with each side rounded down to an even number (video needs even sides).
pub fn even_size(s: Size) -> Size {
    Size {
        w: s.w & !1,
        h: s.h & !1,
    }
}

/// True when both sides are at least 16 pixels after [`even_size`].
pub fn zone_is_recordable(s: Size) -> bool {
    let e = even_size(s);
    e.w >= MIN_SIDE && e.h >= MIN_SIDE
}

/// The monitor that holds most of `zone` (the first one on a tie), and the zone clipped to
/// it. `None` when the zone touches no monitor.
pub fn recording_zone(zone: Rect, monitors: &[Rect]) -> Option<(usize, Rect)> {
    let mut best: Option<(usize, Rect, u64)> = None;
    for (i, m) in monitors.iter().enumerate() {
        let Some(part) = zone.intersect(m) else {
            continue;
        };
        let area = u64::from(part.width()) * u64::from(part.height());
        if best.is_none_or(|(_, _, a)| area > a) {
            best = Some((i, part, area));
        }
    }
    best.map(|(i, r, _)| (i, r))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn odd_sides_round_down() {
        assert_eq!(even_size(Size { w: 801, h: 601 }), Size { w: 800, h: 600 });
    }

    #[test]
    fn tiny_zone_is_refused() {
        assert!(!zone_is_recordable(Size { w: 15, h: 400 }));
        assert!(zone_is_recordable(Size { w: 16, h: 16 }));
        assert!(!zone_is_recordable(Size { w: 17, h: 15 }));
    }

    #[test]
    fn zone_across_monitors_goes_to_the_larger_part() {
        let monitors = [r(0, 0, 1920, 1080), r(1920, 0, 3840, 1080)];
        assert_eq!(
            recording_zone(r(1800, 100, 2400, 500), &monitors),
            Some((1, r(1920, 100, 2400, 500)))
        );
        assert_eq!(
            recording_zone(r(100, 100, 500, 500), &monitors),
            Some((0, r(100, 100, 500, 500)))
        );
    }

    #[test]
    fn zone_off_every_monitor_is_none() {
        let monitors = [r(0, 0, 1920, 1080)];
        assert_eq!(recording_zone(r(5000, 0, 5100, 100), &monitors), None);
        assert_eq!(recording_zone(r(0, 0, 100, 100), &[]), None);
    }
}
