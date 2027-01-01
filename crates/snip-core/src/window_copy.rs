//! Active-window capture on Alt+PrtScn, and the toast after Windows' own Alt+PrtScn.
//!
//! When `[shortcuts] take_window_key` is on, Facet takes Alt+PrtScn and captures the active
//! window directly using its visible frame (`DWMWA_EXTENDED_FRAME_BOUNDS`, without invisible
//! resize borders) cut to the monitors. Matches Windows' own Alt+PrtScn for menus and
//! dialogs: targets the foreground top-level window (`GetForegroundWindow`), so a modal or
//! owned dialog in front is captured on its own while a non-activating popup menu leaves its
//! owner in front (with whatever draws on top of it visible in the shot).
//!
//! When `take_window_key` is off, or when Facet leaves the key to Windows (over an
//! administrator window if registration fails or when no usable window is in front), Windows copies the active
//! window and `WindowCopyWatch` shows "Window copied to clipboard" once the bitmap reaches
//! the clipboard.

use std::time::{Duration, Instant};

use snip_geometry::{Layout, Rect};
use snip_win::{extended_frame, is_cloaked, is_shell_desktop, window_rect};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowDisplayAffinity, IsIconic, IsWindow, IsWindowVisible,
};

/// How long after the key a clipboard update still counts as Windows' copy.
pub(crate) const WINDOW_COPY_WAIT: Duration = Duration::from_secs(1);

/// What the top-centre toast says when Alt+PrtScn was taken by Facet but the window vanished,
/// became unusable or could not be captured.
pub(crate) const WINDOW_CAPTURE_FAILED: &str = "Couldn\u{2019}t capture the active window";

/// Picks the window's visible frame from `DWMWA_EXTENDED_FRAME_BOUNDS` (`extended`) when
/// available and non-empty, falling back to `GetWindowRect` (`raw`). Returns `None` if `raw`
/// or the resulting frame is empty (zero width or height).
pub(crate) fn window_frame_from(raw: Rect, extended: Option<Rect>) -> Option<Rect> {
    if raw.is_empty() {
        return None;
    }
    Some(extended.filter(|r| !r.is_empty()).unwrap_or(raw))
}

/// Cuts `frame` to the monitors of `layout`: the bounding rectangle of every part of `frame`
/// that actually lies on a monitor. Returns `None` if `frame` is empty or does not intersect
/// any monitor (including a dead corner of a mixed-size virtual screen).
pub(crate) fn clip_window_to_screens(frame: Rect, layout: &Layout) -> Option<Rect> {
    let mut clipped: Option<Rect> = None;
    for monitor in layout.monitors() {
        if let Some(part) = frame.intersect(&monitor.bounds) {
            clipped = Some(match clipped {
                Some(acc) => acc.union(&part),
                None => part,
            });
        }
    }
    clipped
}

/// Reads the visible frame (`DWMWA_EXTENDED_FRAME_BOUNDS`, falling back to `GetWindowRect`)
/// of the foreground window captured at key-down (`hwnd_hint`), or the current foreground
/// window when `hwnd_hint == 0`. Returns `None` when the window is gone, invisible,
/// minimised, cloaked, the shell desktop (`Progman` / `WorkerW`), or zero size.
pub(crate) fn active_window_frame(hwnd_hint: isize) -> Option<Rect> {
    // A replacement foreground window may now fill the old one's entire rectangle.
    // SAFETY: plain read-only query.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() || (hwnd_hint != 0 && hwnd.0 as isize != hwnd_hint) {
        return None;
    }
    // SAFETY: plain read-only queries on a window handle (a gone handle returns false).
    if unsafe {
        !IsWindow(Some(hwnd)).as_bool()
            || !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
    } {
        return None;
    }
    // The target may have started hiding itself since the key-down. Don't
    // auto-save the background that Windows substitutes in that case.
    let mut affinity = 0;
    // SAFETY: the affinity is written to a live local.
    let _ = unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) };
    if affinity != 0 || is_shell_desktop(hwnd) || is_cloaked(hwnd) {
        return None;
    }
    let raw_rect = window_rect(hwnd)?;
    let extended = extended_frame(hwnd);
    window_frame_from(raw_rect, extended)
}

/// The armed window, if any.
#[derive(Debug, Default)]
pub(crate) struct WindowCopyWatch {
    /// When the hook saw the key, and the active window's bounds then (where the toast
    /// goes).
    armed: Option<(Instant, Rect)>,
    /// Multiple queued notifications may all refer to the same current bitmap.
    last_elevated: Option<u32>,
}

impl WindowCopyWatch {
    /// At most one notice per observed copy, even if several updates have queued.
    pub(crate) fn first_notice(&mut self, sequence: u32) -> bool {
        self.last_elevated.replace(sequence) != Some(sequence)
    }

    /// The key went by at `seen` with the active window at `area`: armed for
    /// [`WINDOW_COPY_WAIT`] from `seen`, restarted if already armed.
    pub(crate) fn arm(&mut self, seen: Instant, area: Rect) {
        self.armed = Some((seen, area));
    }

    /// Whether a clipboard update is awaited, so it is worth asking what the clipboard holds.
    pub(crate) fn is_armed(&self) -> bool {
        self.armed.is_some()
    }

    /// A clipboard update at `now`; `bitmap` says it holds a bitmap another program placed.
    /// The key's moment and the toast's area when it is the copy awaited: the toast shows
    /// and the watch disarms. An update past the wait disarms it with no toast; one without
    /// a bitmap in time leaves it armed: [`WindowCopyWatch::is_armed`] after it tells
    /// whether this update still belongs to the key.
    pub(crate) fn on_update(&mut self, now: Instant, bitmap: bool) -> Option<(Instant, Rect)> {
        let (seen, area) = self.armed?;
        if now.saturating_duration_since(seen) > WINDOW_COPY_WAIT {
            self.armed = None;
            return None;
        }
        if !bitmap {
            return None;
        }
        self.armed = None;
        Some((seen, area))
    }

    /// The toast is off or Core paused: disarmed.
    pub(crate) fn disarm(&mut self) {
        self.armed = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        left: 10,
        top: 20,
        right: 300,
        bottom: 400,
    };

    #[test]
    fn notice_once_per_bitmap_including_quick_copies_and_wraparound() {
        let mut watch = WindowCopyWatch::default();
        assert!(watch.first_notice(u32::MAX));
        assert!(!watch.first_notice(u32::MAX));
        assert!(watch.first_notice(3));
        assert!(watch.first_notice(7));
        assert!(!watch.first_notice(7));
    }

    #[test]
    fn the_first_bitmap_update_in_the_wait_shows_the_toast_once() {
        let t0 = Instant::now();
        let mut w = WindowCopyWatch::default();
        w.arm(t0, AREA);
        // Another change with no bitmap (text, say) keeps it armed.
        assert_eq!(w.on_update(t0 + Duration::from_millis(30), false), None);
        assert!(w.is_armed());
        assert_eq!(
            w.on_update(t0 + Duration::from_millis(60), true),
            Some((t0, AREA))
        );
        // Disarmed after the toast: a later copy shows nothing.
        assert!(!w.is_armed());
        assert_eq!(w.on_update(t0 + Duration::from_millis(90), true), None);
    }

    #[test]
    fn past_the_wait_nothing_shows_and_pressing_again_restarts_it() {
        let t0 = Instant::now();
        let mut w = WindowCopyWatch::default();
        w.arm(t0, AREA);
        assert_eq!(w.on_update(t0 + WINDOW_COPY_WAIT * 2, true), None);
        assert!(!w.is_armed());
        let t1 = t0 + WINDOW_COPY_WAIT * 3;
        w.arm(t1, AREA);
        w.arm(t1 + Duration::from_millis(500), AREA);
        assert_eq!(
            w.on_update(t1 + Duration::from_millis(1400), true),
            Some((t1 + Duration::from_millis(500), AREA)),
            "the second press restarted the wait"
        );
        w.arm(t1, AREA);
        w.disarm();
        assert!(!w.is_armed());
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn monitor(id: u32, bounds: Rect) -> snip_geometry::Monitor {
        snip_geometry::Monitor {
            id: snip_geometry::MonitorId(id),
            bounds,
            scale_percent: 100,
            hdr: false,
        }
    }

    #[test]
    fn visible_frame_drops_invisible_borders_and_rejects_zero_size() {
        let raw = rect(93, 100, 907, 707);
        let extended = rect(100, 100, 900, 700);
        assert_eq!(window_frame_from(raw, Some(extended)), Some(extended));
        // Maximized window on Monitor 1 (0..1920 x 0..1080) whose GetWindowRect overhangs
        // 8 px onto Monitor 2: extended frame keeps only the visible frame without bleed.
        let max_raw = rect(-8, -8, 1928, 1088);
        let max_ext = rect(0, 0, 1920, 1040);
        assert_eq!(window_frame_from(max_raw, Some(max_ext)), Some(max_ext));
        // DWM unavailable: falls back to GetWindowRect.
        assert_eq!(window_frame_from(raw, None), Some(raw));
        // Empty extended falls back to raw; empty raw is rejected.
        assert_eq!(
            window_frame_from(raw, Some(rect(100, 100, 100, 700))),
            Some(raw)
        );
        assert_eq!(
            window_frame_from(rect(10, 10, 10, 100), Some(extended)),
            None
        );
        assert_eq!(window_frame_from(rect(10, 10, 100, 10), None), None);
    }

    #[test]
    fn clip_window_handles_partly_off_screen_two_screens_and_negative_origin() {
        // Left monitor with negative origin (-1920..0 x 0..1080) beside a taller primary
        // monitor (0..2560 x 0..1440): an L-shaped virtual desktop.
        let layout = Layout::new(vec![
            monitor(1, rect(-1920, 0, 0, 1080)),
            monitor(2, rect(0, 0, 2560, 1440)),
        ])
        .unwrap();

        // Partly off the left and top edges of the negative-origin monitor.
        assert_eq!(
            clip_window_to_screens(rect(-2100, -80, -1200, 500), &layout),
            Some(rect(-1920, 0, -1200, 500))
        );

        // Partly off the bottom edge of the shorter left monitor: dead space below it
        // (1080..1440) is cut off, even though it lies inside virtual_bounds().
        assert_eq!(
            clip_window_to_screens(rect(-1500, 700, -500, 1300), &layout),
            Some(rect(-1500, 700, -500, 1080))
        );

        // Wholly inside the dead corner below the shorter monitor: rejected.
        assert_eq!(
            clip_window_to_screens(rect(-1500, 1100, -500, 1400), &layout),
            None
        );

        // Spanning across the seam between both screens (negative to positive x).
        assert_eq!(
            clip_window_to_screens(rect(-400, 200, 600, 900), &layout),
            Some(rect(-400, 200, 600, 900))
        );

        // Partly off the right and bottom edges of the primary monitor.
        assert_eq!(
            clip_window_to_screens(rect(2000, 1000, 2900, 1600), &layout),
            Some(rect(2000, 1000, 2560, 1440))
        );

        // Wholly off screen and zero-size frames are rejected.
        assert_eq!(
            clip_window_to_screens(rect(3000, 100, 3600, 600), &layout),
            None
        );
        assert_eq!(
            clip_window_to_screens(rect(100, 100, 100, 500), &layout),
            None
        );
    }
}
