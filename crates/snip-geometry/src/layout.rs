//! The monitors and where they sit on the virtual desktop.

use std::fmt;

use crate::{Point, Rect};

/// Identifies one monitor within a layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MonitorId(pub u32);

/// One monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    /// Its identity.
    pub id: MonitorId,
    /// Where it sits on the virtual desktop, in physical pixels.
    pub bounds: Rect,
    /// Windows' display scale in percent: 100 is 96 DPI.
    pub scale_percent: u32,
    /// True when HDR is on for this monitor.
    pub hdr: bool,
}

/// Why a list of monitors is not a valid layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutError {
    /// There are no monitors.
    Empty,
    /// Two monitors share pixels.
    Overlap(MonitorId, MonitorId),
    /// A monitor's scale is outside 100..=500 percent.
    BadScale(MonitorId),
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LayoutError::Empty => write!(f, "no monitors"),
            LayoutError::Overlap(a, b) => write!(f, "monitors {} and {} overlap", a.0, b.0),
            LayoutError::BadScale(m) => {
                write!(f, "monitor {} has a scale outside 100 to 500 percent", m.0)
            }
        }
    }
}

impl std::error::Error for LayoutError {}

/// Lowest and highest display scale Windows offers, in percent.
const SCALES: std::ops::RangeInclusive<u32> = 100..=500;

/// A checked set of monitors: at least one, none overlapping, every scale valid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    monitors: Vec<Monitor>,
    virtual_bounds: Rect,
}

impl Layout {
    /// Checks the monitors and builds the layout. Their order is kept.
    pub fn new(monitors: Vec<Monitor>) -> Result<Layout, LayoutError> {
        if monitors.is_empty() {
            return Err(LayoutError::Empty);
        }
        if let Some(m) = monitors.iter().find(|m| !SCALES.contains(&m.scale_percent)) {
            return Err(LayoutError::BadScale(m.id));
        }
        for (i, a) in monitors.iter().enumerate() {
            if let Some(b) = monitors[i + 1..]
                .iter()
                .find(|b| a.bounds.intersect(&b.bounds).is_some())
            {
                return Err(LayoutError::Overlap(a.id, b.id));
            }
        }
        let virtual_bounds = monitors
            .iter()
            .fold(Rect::default(), |acc, m| acc.union(&m.bounds));
        debug_assert!(!monitors.is_empty());
        debug_assert!(monitors.iter().all(|m| m.scale_percent > 0));
        debug_assert!(
            virtual_bounds.left <= virtual_bounds.right
                && virtual_bounds.top <= virtual_bounds.bottom
        );
        Ok(Layout {
            monitors,
            virtual_bounds,
        })
    }

    /// The monitors, in the order given to [`Layout::new`].
    pub fn monitors(&self) -> &[Monitor] {
        &self.monitors
    }

    /// The smallest rectangle holding every monitor. It can include gaps.
    pub fn virtual_bounds(&self) -> Rect {
        self.virtual_bounds
    }

    /// The monitor showing pixel `p`, or `None` if `p` is in a gap or outside.
    pub fn monitor_at(&self, p: Point) -> Option<&Monitor> {
        self.monitors.iter().find(|m| m.bounds.contains(p))
    }

    /// The monitor showing `p`; for a point in a gap or outside, the monitor with the
    /// nearest pixel to `p` (Euclidean distance), as Windows' `MonitorFromPoint` with
    /// `MONITOR_DEFAULTTONEAREST` does. Ties go to the monitor listed first.
    pub fn nearest(&self, p: Point) -> &Monitor {
        if let Some(m) = self.monitor_at(p) {
            return m;
        }
        // `new` rejects an empty list, so index 0 exists.
        debug_assert!(!self.monitors.is_empty());
        let mut best = &self.monitors[0];
        let mut best_distance = edge_distance(&best.bounds, p);
        for m in &self.monitors[1..] {
            let d = edge_distance(&m.bounds, p);
            if d < best_distance {
                best = m;
                best_distance = d;
            }
        }
        best
    }

    /// `r` cut into one piece per monitor it touches, in monitor order. Parts in gaps are
    /// dropped.
    pub fn split(&self, r: Rect) -> Vec<(MonitorId, Rect)> {
        self.monitors
            .iter()
            .filter_map(|m| m.bounds.intersect(&r).map(|part| (m.id, part)))
            .collect()
    }
}

/// Squared distance from `p` to the nearest pixel of `r`; 0 inside.
fn edge_distance(r: &Rect, p: Point) -> i64 {
    let axis = |v: i32, start: i32, end: i32| {
        let (v, first, last) = (i64::from(v), i64::from(start), i64::from(end) - 1);
        (first - v).max(v - last).max(0)
    };
    let dx = axis(p.x, r.left, r.right);
    let dy = axis(p.y, r.top, r.bottom);
    dx * dx + dy * dy
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 4K at 150% left, 1080p at 100% right, tops aligned.
    fn two() -> Layout {
        Layout::new(vec![
            Monitor {
                id: MonitorId(1),
                bounds: Rect {
                    left: 0,
                    top: 0,
                    right: 3840,
                    bottom: 2160,
                },
                scale_percent: 150,
                hdr: false,
            },
            Monitor {
                id: MonitorId(2),
                bounds: Rect {
                    left: 3840,
                    top: 0,
                    right: 5760,
                    bottom: 1080,
                },
                scale_percent: 100,
                hdr: false,
            },
        ])
        .unwrap()
    }

    fn one(id: u32, bounds: Rect, scale_percent: u32) -> Monitor {
        Monitor {
            id: MonitorId(id),
            bounds,
            scale_percent,
            hdr: false,
        }
    }

    #[test]
    fn virtual_bounds_cover_all() {
        assert_eq!(
            two().virtual_bounds(),
            Rect {
                left: 0,
                top: 0,
                right: 5760,
                bottom: 2160
            }
        );
    }

    #[test]
    fn split_across_monitors() {
        let parts = two().split(Rect {
            left: 3800,
            top: 100,
            right: 3900,
            bottom: 200,
        });
        assert_eq!(
            parts,
            vec![
                (
                    MonitorId(1),
                    Rect {
                        left: 3800,
                        top: 100,
                        right: 3840,
                        bottom: 200
                    }
                ),
                (
                    MonitorId(2),
                    Rect {
                        left: 3840,
                        top: 100,
                        right: 3900,
                        bottom: 200
                    }
                ),
            ]
        );
    }

    #[test]
    fn a_point_off_every_monitor_goes_to_the_nearest_edge() {
        let cases = [
            // In the gap: 160 px right of monitor 1, 920 px below monitor 2.
            (Point { x: 4000, y: 2000 }, MonitorId(1)),
            // In the gap: 420 px below monitor 2, 1160 px right of monitor 1.
            (Point { x: 5000, y: 1500 }, MonitorId(2)),
            // Left of the desktop.
            (Point { x: -10, y: 500 }, MonitorId(1)),
        ];
        for (p, nearest) in cases {
            assert!(two().monitor_at(p).is_none(), "{p:?}");
            assert_eq!(two().nearest(p).id, nearest, "{p:?}");
        }
    }

    #[test]
    fn nearest_tie_goes_to_the_first_monitor() {
        // (2004, 500) is 5 px from monitor 2's last column (1999) and from monitor 1's first
        // (2009). Monitor 2 is listed first.
        let layout = Layout::new(vec![
            one(
                2,
                Rect {
                    left: 0,
                    top: 0,
                    right: 2000,
                    bottom: 1080,
                },
                100,
            ),
            one(
                1,
                Rect {
                    left: 2009,
                    top: 0,
                    right: 4000,
                    bottom: 1080,
                },
                100,
            ),
        ])
        .unwrap();
        assert_eq!(layout.nearest(Point { x: 2004, y: 500 }).id, MonitorId(2));
    }

    #[test]
    fn point_on_a_monitor_finds_it() {
        let p = Point { x: 3840, y: 0 };
        assert_eq!(two().monitor_at(p).map(|m| m.id), Some(MonitorId(2)));
        assert_eq!(two().nearest(p).id, MonitorId(2));
    }

    #[test]
    fn empty_and_overlap_rejected() {
        assert_eq!(Layout::new(vec![]).err(), Some(LayoutError::Empty));
        let b = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(
            Layout::new(vec![one(1, b, 100), one(2, b, 100)]).err(),
            Some(LayoutError::Overlap(MonitorId(1), MonitorId(2)))
        );
    }

    #[test]
    fn scale_outside_100_to_500_rejected() {
        let b = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(
            Layout::new(vec![one(7, b, 99)]).err(),
            Some(LayoutError::BadScale(MonitorId(7)))
        );
        assert_eq!(
            Layout::new(vec![one(7, b, 501)]).err(),
            Some(LayoutError::BadScale(MonitorId(7)))
        );
        assert!(Layout::new(vec![one(7, b, 500)]).is_ok());
    }
}
