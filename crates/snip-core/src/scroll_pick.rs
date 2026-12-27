//! A scrolling pick stays tied to its window and owner from hover through Start.
use snip_capture::scroll_areas::{MIN_WIDTH, ScrollArea};
use snip_geometry::{Handle, Monitor, Point, Rect};

#[derive(Debug, Clone, Copy)]
pub struct Frame {
    pub area: ScrollArea,
    pub(crate) window: WindowStamp,
    pub(crate) min_height: u32,
    pub bounds: Rect,
    pub zone: Rect,
    pub scale: u32,
}

pub(crate) fn middle(r: Rect) -> Point {
    Point {
        x: r.left + (r.width() / 2) as i32,
        y: r.top + (r.height() / 2) as i32,
    }
}

/// Browser content can be in a different process than its top-level window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct WindowStamp {
    pub pid: u32,
    pub bounds: Rect,
}

pub(crate) fn window_stamp(id: isize) -> Option<WindowStamp> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindowVisible};
    let hwnd = HWND(id as *mut _);
    let mut r = RECT::default();
    let mut pid = 0;
    // SAFETY: queries only. A window that has closed fails the checks.
    unsafe {
        if IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return None;
        }
        GetWindowRect(hwnd, &mut r).ok()?;
        if windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&mut pid))
            == 0
        {
            return None;
        }
    }
    Some(WindowStamp {
        pid,
        bounds: Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        },
    })
}

impl Frame {
    pub(crate) fn still_there(&self) -> bool {
        window_stamp(self.area.window) == Some(self.window)
    }

    pub(crate) fn new(
        area: ScrollArea,
        window: WindowStamp,
        min_height: u32,
        monitor: &Monitor,
        drawn: Option<Rect>,
    ) -> Option<Self> {
        let scale = monitor.scale_percent;
        // The finder has already removed the scroll bar.
        let bounds = area.rect.intersect(&monitor.bounds)?;
        let height = min_height as i32;
        if bounds.height() < min_height || bounds.width() < MIN_WIDTH {
            return None;
        }
        let mut zone = bounds.intersect(&drawn.unwrap_or(bounds))?;
        // Grow short selections symmetrically, keeping every selected pixel.
        let grow = |a: &mut i32, b: &mut i32, min: i32, lo: i32, hi: i32| {
            if *b - *a < min {
                *a = (*a - (min - (*b - *a)) / 2).clamp(lo, hi - min);
                *b = *a + min;
            }
        };
        grow(
            &mut zone.top,
            &mut zone.bottom,
            height,
            bounds.top,
            bounds.bottom,
        );
        grow(
            &mut zone.left,
            &mut zone.right,
            MIN_WIDTH as i32,
            bounds.left,
            bounds.right,
        );
        Some(Self {
            area,
            window,
            min_height,
            bounds,
            zone,
            scale,
        })
    }

    pub(crate) fn resize(&mut self, handle: Handle, start: Point, point: Point, original: Rect) {
        use Handle::*;
        let dx = point.x.saturating_sub(start.x);
        let dy = point.y.saturating_sub(start.y);
        let min = MIN_WIDTH as i32;
        let high = self.min_height as i32;
        let mut r = original;
        let b = self.bounds;
        if matches!(handle, W | NW | SW) {
            r.left = r.left.saturating_add(dx).clamp(b.left, r.right - min);
        }
        if matches!(handle, E | NE | SE) {
            r.right = r.right.saturating_add(dx).clamp(r.left + min, b.right);
        }
        if matches!(handle, N | NW | NE) {
            r.top = r.top.saturating_add(dy).clamp(b.top, r.bottom - high);
        }
        if matches!(handle, S | SW | SE) {
            r.bottom = r.bottom.saturating_add(dy).clamp(r.top + high, b.bottom);
        }
        self.zone = r;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use snip_geometry::{MonitorId, dip_to_px};
    // A fixed wheel setting makes these tests independent of the desktop.
    fn minimum(scale: u32) -> u32 {
        2 * scale
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }
    fn part(scale: u32, drawn: Option<Rect>) -> Frame {
        let bounds = rect(-1920, 0, 0, 1600);
        let monitor = Monitor {
            id: MonitorId(1),
            bounds,
            scale_percent: scale,
            hdr: false,
        };
        let area = ScrollArea {
            window: 77,
            pid: 3,
            owner: 5,
            rect: rect(-1200, 100, 100 - dip_to_px(17., scale), 1500),
            percent: 100.,
            view: 10.,
            depth: 1,
        };
        Frame::new(
            area,
            WindowStamp { pid: 1, bounds },
            minimum(scale),
            &monitor,
            drawn,
        )
        .unwrap()
    }

    #[test]
    fn scrolling_click_is_whole_on_the_picked_monitor_without_its_scrollbar() {
        for scale in [100, 200] {
            let frame = part(scale, None);
            assert_eq!(frame.zone, rect(-1200, 100, 0, 1500));
            let monitor = Monitor {
                id: MonitorId(2),
                bounds: rect(-1920, 0, 1920, 1600),
                scale_percent: scale,
                hdr: false,
            };
            let other =
                Frame::new(frame.area, frame.window, frame.min_height, &monitor, None).unwrap();
            assert_eq!(other.zone.right, 100 - dip_to_px(17., scale));
        }
    }

    #[test]
    fn scrolling_drawn_box_is_clipped_and_grows_up_at_the_bottom() {
        let f = part(200, Some(rect(-1300, 1450, -800, 1560)));
        assert_eq!(f.zone, rect(-1200, 1500 - minimum(200) as i32, -800, 1500));
        assert_eq!(f.area.owner, 5);
    }

    #[test]
    fn scrolling_resize_holds_the_opposite_edge_and_stops_at_the_area_and_minimum() {
        let mut f = part(150, Some(rect(-900, 200, -250, 1300)));
        let original = f.zone;
        f.resize(
            Handle::NE,
            Point { x: 0, y: 0 },
            Point { x: 2000, y: 2000 },
            original,
        );
        assert_eq!(f.zone, rect(-900, 1300 - minimum(150) as i32, 0, 1300));
        f.resize(
            Handle::SW,
            Point { x: 0, y: 0 },
            Point { x: -5000, y: 5000 },
            original,
        );
        assert_eq!(f.zone, rect(-1200, 200, -250, 1500));
    }
}
