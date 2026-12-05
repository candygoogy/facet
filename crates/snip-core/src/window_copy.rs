//! The toast after Windows' own Alt+PrtScn: Windows copies the active window,
//! snip only says so. The keyboard hook reports the key going by, which arms a window of
//! [`WINDOW_COPY_WAIT`]; the first clipboard update in it that holds a bitmap shows
//! "Window copied to clipboard" and disarms it. Pure decisions; Core makes the calls (the
//! clipboard listener, its timer, the toast).

use std::time::{Duration, Instant};

use snip_geometry::Rect;

/// How long after the key a clipboard update still counts as Windows' copy.
pub(crate) const WINDOW_COPY_WAIT: Duration = Duration::from_secs(1);

/// The armed window, if any.
#[derive(Debug, Default)]
pub(crate) struct WindowCopyWatch {
    /// When the hook saw the key, and the active window's bounds then (where the toast
    /// goes).
    armed: Option<(Instant, Rect)>,
}

impl WindowCopyWatch {
    /// The key went by at `seen` with the active window at `area`: armed for
    /// [`WINDOW_COPY_WAIT`] from `seen`, restarted if already armed. True when it was not
    /// armed: the clipboard listener must be added.
    pub(crate) fn arm(&mut self, seen: Instant, area: Rect) -> bool {
        self.armed.replace((seen, area)).is_none()
    }

    /// Whether a clipboard update is awaited, so it is worth asking what the clipboard holds.
    pub(crate) fn is_armed(&self) -> bool {
        self.armed.is_some()
    }

    /// A clipboard update at `now`; `bitmap` says it holds a bitmap another program placed.
    /// The key's moment and the toast's area when it is the copy awaited: the toast shows
    /// and the watch disarms. An update past the wait disarms it with no toast; one without
    /// a bitmap in time leaves it armed. Call [`WindowCopyWatch::is_armed`] after it to know
    /// whether the listener can go.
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

    /// The wait is over (its timer fired) or the toast is off: disarmed. True when it was
    /// armed: the listener must go.
    pub(crate) fn disarm(&mut self) -> bool {
        self.armed.take().is_some()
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
    fn the_first_bitmap_update_in_the_wait_shows_the_toast_once() {
        let t0 = Instant::now();
        let mut w = WindowCopyWatch::default();
        assert!(w.arm(t0, AREA), "the listener is added");
        // Another change with no bitmap (text, say) keeps it armed.
        assert_eq!(w.on_update(t0 + Duration::from_millis(30), false), None);
        assert!(w.is_armed());
        assert_eq!(
            w.on_update(t0 + Duration::from_millis(60), true),
            Some((t0, AREA))
        );
        // Disarmed after the toast: a later copy shows nothing, the listener can go.
        assert!(!w.is_armed());
        assert_eq!(w.on_update(t0 + Duration::from_millis(90), true), None);
        assert!(!w.disarm());
    }

    #[test]
    fn past_the_wait_nothing_shows_and_pressing_again_restarts_it() {
        let t0 = Instant::now();
        let mut w = WindowCopyWatch::default();
        w.arm(t0, AREA);
        assert_eq!(w.on_update(t0 + WINDOW_COPY_WAIT * 2, true), None);
        assert!(!w.is_armed());
        // The timer's disarm: armed once, then nothing left to remove.
        let t1 = t0 + WINDOW_COPY_WAIT * 3;
        assert!(w.arm(t1, AREA));
        assert!(
            !w.arm(t1 + Duration::from_millis(500), AREA),
            "already listening"
        );
        assert_eq!(
            w.on_update(t1 + Duration::from_millis(1400), true),
            Some((t1 + Duration::from_millis(500), AREA)),
            "the second press restarted the wait"
        );
        w.arm(t1, AREA);
        assert!(w.disarm());
        assert!(!w.disarm());
    }
}
