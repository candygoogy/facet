//! Rules for what a screen recording may cover. Pure.

use crate::{Rect, Size};

/// The smallest recordable width, in pixels, after rounding down to even.
///
/// Microsoft's H.264 video decoder MFT documents 48 by 48 pixels as its minimum (while
/// Microsoft's software H.264 encoder MFT takes 34 by 34), so 48 is the floor for a clip
/// that still plays in Facet's clip window, trim thumbnails and Windows' players.
const MIN_WIDTH: u32 = 48;

/// The smallest recordable height, in pixels, after rounding down to even.
///
/// See [`MIN_WIDTH`].
const MIN_HEIGHT: u32 = 48;

/// The smallest width, in pixels after rounding down to even, that every hardware H.264
/// encoder Facet can pick is known to take: NVIDIA NVENC on Turing+ requires at least
/// 145 px wide (146 even); AMD `AMDh264Encoder` requires 96 px; Intel Quick Sync requires
/// 32 px.
pub const HARDWARE_MIN_WIDTH: u32 = 146;

/// The smallest height, in pixels after rounding down to even, that every hardware H.264
/// encoder Facet can pick is known to take: NVIDIA NVENC on Turing+ requires at least
/// 49 px tall (50 even); AMD `AMDh264Encoder` and Intel Quick Sync require 32 px.
pub const HARDWARE_MIN_HEIGHT: u32 = 50;

/// `s` with each side rounded down to an even number (video needs even sides).
pub fn even_size(s: Size) -> Size {
    Size {
        w: s.w & !1,
        h: s.h & !1,
    }
}

/// True when `s`, after [`even_size`], is at least 48 by 48 pixels so it can be encoded
/// and decoded by Media Foundation's H.264 pipeline.
pub fn zone_is_recordable(s: Size) -> bool {
    let e = even_size(s);
    e.w >= MIN_WIDTH && e.h >= MIN_HEIGHT
}

/// True when `s`, after [`even_size`], is at least [`HARDWARE_MIN_WIDTH`] by
/// [`HARDWARE_MIN_HEIGHT`] pixels so every hardware H.264 encoder Facet can pick accepts it.
///
/// Smaller recordable sizes go straight to Windows' software H.264 encoder, skipping the
/// hardware attempt: tiny frames cost almost nothing in software, and skipping avoids a
/// failing hardware init on cards (such as NVIDIA NVENC) with a higher floor.
pub fn uses_hardware_encoder(s: Size) -> bool {
    let e = even_size(s);
    e.w >= HARDWARE_MIN_WIDTH && e.h >= HARDWARE_MIN_HEIGHT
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
        assert!(!zone_is_recordable(Size { w: 24, h: 44 }));
        assert!(!zone_is_recordable(Size { w: 30, h: 30 }));
        assert!(!zone_is_recordable(Size { w: 47, h: 48 }));
        assert!(!zone_is_recordable(Size { w: 48, h: 47 }));
        assert!(!zone_is_recordable(Size { w: 46, h: 400 }));
        assert!(!zone_is_recordable(Size { w: 400, h: 46 }));
        assert!(zone_is_recordable(Size { w: 48, h: 48 }));
        assert!(zone_is_recordable(Size { w: 49, h: 49 }));
        assert!(zone_is_recordable(Size { w: 50, h: 48 }));
        assert!(zone_is_recordable(Size { w: 48, h: 50 }));
        assert!(zone_is_recordable(Size { w: 96, h: 48 }));
        assert!(zone_is_recordable(Size { w: 146, h: 50 }));
        assert!(zone_is_recordable(Size { w: 198, h: 56 }));
    }

    #[test]
    fn small_recordable_zones_skip_hardware_encoder() {
        assert!(!uses_hardware_encoder(Size { w: 48, h: 48 }));
        assert!(!uses_hardware_encoder(Size { w: 50, h: 48 }));
        assert!(!uses_hardware_encoder(Size { w: 48, h: 50 }));
        assert!(!uses_hardware_encoder(Size { w: 96, h: 48 }));
        assert!(!uses_hardware_encoder(Size { w: 145, h: 50 }));
        assert!(!uses_hardware_encoder(Size { w: 146, h: 49 }));
        assert!(!uses_hardware_encoder(Size { w: 144, h: 400 }));
        assert!(!uses_hardware_encoder(Size { w: 400, h: 48 }));
        assert!(uses_hardware_encoder(Size { w: 146, h: 50 }));
        assert!(uses_hardware_encoder(Size { w: 147, h: 51 }));
        assert!(uses_hardware_encoder(Size { w: 198, h: 56 }));
        assert!(uses_hardware_encoder(Size { w: 1920, h: 1080 }));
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
