//! Temporary `diag:` log lines for three bugs seen only on the user's screen: a pin's edge
//! and badge after a capture over it, the editor's crop motion, a zone outline left behind.
//! Each line is INFO, written at events only (never per frame), and starts with `diag:` so
//! all of them can be found and removed in one pass. This module holds the shared field
//! formats: rects as `[left,top,right,bottom]`, windows as hex handles, points as `x,y`.

use std::fmt;
use std::time::{Duration, Instant};

use snip_geometry::{Point, Rect, RectF};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

/// A rect as `[left,top,right,bottom]`.
pub(crate) struct R(pub Rect);

impl fmt::Display for R {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let r = self.0;
        write!(f, "[{},{},{},{}]", r.left, r.top, r.right, r.bottom)
    }
}

/// A fractional rect as `[left,top,right,bottom]`, one decimal.
pub(crate) struct RF(pub RectF);

impl fmt::Display for RF {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let r = self.0;
        write!(
            f,
            "[{:.1},{:.1},{:.1},{:.1}]",
            r.left, r.top, r.right, r.bottom
        )
    }
}

/// A window handle in hex (`0x0` for none).
pub(crate) struct H(pub HWND);

impl fmt::Display for H {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#x}", self.0.0 as usize)
    }
}

/// A point as `x,y`, or `?` when unknown.
pub(crate) struct P(pub Option<Point>);

impl fmt::Display for P {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(p) => write!(f, "{},{}", p.x, p.y),
            None => f.write_str("?"),
        }
    }
}

/// The pointer on the virtual desktop now, for a `cursor=` field.
pub(crate) fn cursor() -> P {
    let mut at = POINT::default();
    // SAFETY: `at` is a live local; a failed read leaves the pointer unknown.
    let ok = unsafe { GetCursorPos(&mut at) }.is_ok();
    P(ok.then_some(Point { x: at.x, y: at.y }))
}

/// How a frame came to be painted, for [`Frames`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Via {
    /// After the swap chain's frame wait signalled.
    Wait,
    /// The frame wait timed out (or failed).
    Timeout,
    /// The swap chain could take a frame anyway, or it painted straight from a message.
    Direct,
    /// Anything else (a resize, a recovery).
    Other,
}

/// The frames of one motion, from its start: how many were asked for and painted, how
/// each painted one came ([`Via`]), the first and last paint's time and the longest gap
/// between two. A few adds a frame; [`Frames::summary`] once at the end.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Frames {
    pub(crate) kind: &'static str,
    since: Instant,
    asked: u32,
    painted: u32,
    waited: u32,
    timed_out: u32,
    direct: u32,
    other: u32,
    first: Option<Duration>,
    last: Option<Duration>,
    max_gap: Duration,
}

impl Frames {
    /// A motion `kind` starting at `since`.
    pub(crate) fn new(kind: &'static str, since: Instant) -> Frames {
        Frames {
            kind,
            since,
            asked: 0,
            painted: 0,
            waited: 0,
            timed_out: 0,
            direct: 0,
            other: 0,
            first: None,
            last: None,
            max_gap: Duration::ZERO,
        }
    }

    /// A frame was asked for (the display's next one).
    pub(crate) fn asked(&mut self) {
        self.asked += 1;
    }

    /// A frame was painted at `at`, come `via`.
    pub(crate) fn painted(&mut self, at: Instant, via: Via) {
        let t = at.saturating_duration_since(self.since);
        if let Some(last) = self.last {
            self.max_gap = self.max_gap.max(t.saturating_sub(last));
        }
        self.first.get_or_insert(t);
        self.last = Some(t);
        self.painted += 1;
        match via {
            Via::Wait => self.waited += 1,
            Via::Timeout => self.timed_out += 1,
            Via::Direct => self.direct += 1,
            Via::Other => self.other += 1,
        }
    }

    /// The counts as `key=value` fields, times in milliseconds from the start.
    pub(crate) fn summary(&self) -> String {
        let ms = |d: Option<Duration>| d.map_or("-".to_owned(), |d| format!("{:.1}", ms_of(d)));
        format!(
            "kind={} asked={} painted={} via_wait={} via_timeout={} via_direct={} via_other={} \
             first_ms={} last_ms={} max_gap_ms={:.1} elapsed_ms={:.1}",
            self.kind,
            self.asked,
            self.painted,
            self.waited,
            self.timed_out,
            self.direct,
            self.other,
            ms(self.first),
            ms(self.last),
            ms_of(self.max_gap),
            ms_of(self.since.elapsed())
        )
    }
}

fn ms_of(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fields_read_the_same_everywhere() {
        let r = Rect {
            left: -10,
            top: 20,
            right: 30,
            bottom: 40,
        };
        assert_eq!(R(r).to_string(), "[-10,20,30,40]");
        assert_eq!(
            H(HWND(0x1a2b as *mut core::ffi::c_void)).to_string(),
            "0x1a2b"
        );
        assert_eq!(P(None).to_string(), "?");
        assert_eq!(P(Some(Point { x: 3, y: -4 })).to_string(), "3,-4");
    }

    #[test]
    fn a_motion_s_frames_count_their_way_and_longest_gap() {
        let t0 = Instant::now();
        let mut f = Frames::new("enter", t0);
        f.asked();
        f.painted(t0 + Duration::from_millis(4), Via::Direct);
        f.asked();
        f.painted(t0 + Duration::from_millis(8), Via::Wait);
        f.painted(t0 + Duration::from_millis(30), Via::Timeout);
        let s = f.summary();
        assert!(
            s.starts_with(
                "kind=enter asked=2 painted=3 via_wait=1 via_timeout=1 via_direct=1 \
                 via_other=0 first_ms=4.0 last_ms=30.0 max_gap_ms=22.0"
            ),
            "{s}"
        );
    }
}
