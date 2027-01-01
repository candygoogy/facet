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
pub(crate) const HARDWARE_MIN_WIDTH: u32 = 146;

/// The smallest height, in pixels after rounding down to even, that every hardware H.264
/// encoder Facet can pick is known to take: NVIDIA NVENC on Turing+ requires at least
/// 49 px tall (50 even); AMD `AMDh264Encoder` and Intel Quick Sync require 32 px.
pub(crate) const HARDWARE_MIN_HEIGHT: u32 = 50;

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
    use crate::fixtures::rect as r;

    #[test]
    fn odd_sides_round_down() {
        assert_eq!(even_size(Size { w: 801, h: 601 }), Size { w: 800, h: 600 });
    }

    #[test]
    fn recording_and_hardware_limits_apply_after_even_rounding() {
        for (w, h, record, hardware) in [
            (47, 48, false, false),
            (48, 47, false, false),
            (46, 400, false, false),
            (400, 46, false, false),
            (48, 48, true, false),
            (49, 49, true, false),
            (145, 50, true, false),
            (146, 49, true, false),
            (144, 400, true, false),
            (400, 48, true, false),
            (146, 50, true, true),
            (147, 51, true, true),
            (1920, 1080, true, true),
        ] {
            let size = Size { w, h };
            assert_eq!(
                (zone_is_recordable(size), uses_hardware_encoder(size)),
                (record, hardware),
                "{w}x{h}"
            );
        }
    }

    #[test]
    fn recording_clips_to_the_monitor_with_most_overlap() {
        let monitors = [r(0, 0, 1920, 1080), r(1920, 0, 3840, 1080)];
        let inside = r(100, 100, 500, 500);
        for (zone, n, want) in [
            (
                r(1800, 100, 2400, 500),
                2,
                Some((1, r(1920, 100, 2400, 500))),
            ),
            (inside, 2, Some((0, inside))),
            (r(5000, 0, 5100, 100), 1, None),
            (r(0, 0, 100, 100), 0, None),
        ] {
            assert_eq!(
                recording_zone(zone, &monitors[..n]),
                want,
                "{zone:?}, {n} monitors"
            );
        }
    }
}
