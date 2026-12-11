//! What the UI thread does between two frames of the overlay's entrance, for the breakdown
//! of its longest gap in the log (`overlay animation phase="entrance"`): the time it sat
//! blocked in the loop's wait, the time in the overlay's window procedure (by message,
//! `DefWindowProcW` and messages sent from other threads included), and the time in Core's
//! drain of its events. On only while an entrance is counted ([`start`] to [`stop`]);
//! otherwise each hook reads one thread-local flag. Nothing allocates.

use std::cell::Cell;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use windows::Win32::UI::WindowsAndMessaging::{
    WM_ACTIVATE, WM_ACTIVATEAPP, WM_APP, WM_CAPTURECHANGED, WM_GETOBJECT, WM_IME_NOTIFY,
    WM_IME_SETCONTEXT, WM_INPUT, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NCACTIVATE, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_SETFOCUS, WM_TIMER,
    WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING,
};

/// How many kinds of message a gap tells apart, the costliest kept.
pub(crate) const KINDS: usize = 6;

/// One kind of message handled in a gap: [`key`], how many, and their time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MsgKind {
    pub key: u32,
    pub count: u16,
    pub time: Duration,
}

impl MsgKind {
    const NONE: MsgKind = MsgKind {
        key: 0,
        count: 0,
        time: Duration::ZERO,
    };
}

/// What the UI thread did since the last frame counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Activity {
    /// Blocked in the loop's wait for a message or a frame signal.
    pub waited: Duration,
    /// In the overlay's window procedure (the outermost call; what it sent itself included).
    pub procs: Duration,
    /// The messages that took it.
    pub messages: u32,
    /// The costliest kinds of them; slots with a `count` of 0 are empty.
    pub kinds: [MsgKind; KINDS],
    /// In Core's drain of its events, and how many times.
    pub drain: Duration,
    pub drains: u32,
}

impl Activity {
    pub(crate) const ZERO: Activity = Activity {
        waited: Duration::ZERO,
        procs: Duration::ZERO,
        messages: 0,
        kinds: [MsgKind::NONE; KINDS],
        drain: Duration::ZERO,
        drains: 0,
    };

    /// Counts a message of `key` that took `time`: in its kind's slot, an empty one, or in
    /// place of the cheapest kind when it cost more.
    pub(crate) fn message(&mut self, key: u32, time: Duration) {
        self.procs = self.procs.saturating_add(time);
        self.messages = self.messages.saturating_add(1);
        self.kind(key, time);
    }

    /// Counts a message handled inside another (sent while it was handled, such as the
    /// focus's and the input method's inside an activation) among the kinds only: its
    /// time is in the outer one's already.
    pub(crate) fn nested(&mut self, key: u32, time: Duration) {
        self.kind(key, time);
    }

    fn kind(&mut self, key: u32, time: Duration) {
        let slot = match self.kinds.iter().position(|k| k.count > 0 && k.key == key) {
            Some(i) => i,
            None => match self.kinds.iter().position(|k| k.count == 0) {
                Some(i) => i,
                None => {
                    let (i, cheapest) = self
                        .kinds
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, k)| k.time)
                        .map(|(i, k)| (i, k.time))
                        .unwrap_or((0, Duration::ZERO));
                    if cheapest >= time {
                        return;
                    }
                    self.kinds[i] = MsgKind::NONE;
                    i
                }
            },
        };
        let k = &mut self.kinds[slot];
        k.key = key;
        k.count = k.count.saturating_add(1);
        k.time = k.time.saturating_add(time);
    }

    /// The kinds, costliest first, as `name*count:ms` joined by commas (no spaces, one field
    /// of the log line); for the log only.
    pub(crate) fn kinds_text(&self) -> String {
        let mut kinds: Vec<&MsgKind> = self.kinds.iter().filter(|k| k.count > 0).collect();
        kinds.sort_by_key(|k| std::cmp::Reverse(k.time));
        let mut text = String::new();
        for k in kinds {
            if !text.is_empty() {
                text.push(',');
            }
            let _ = write!(
                text,
                "{}*{}:{:.2}",
                name(k.key),
                k.count,
                k.time.as_secs_f64() * 1000.0
            );
        }
        text
    }
}

thread_local! {
    static ON: Cell<bool> = const { Cell::new(false) };
    /// How deep the overlay's window procedure is nested (a message sent while handling one).
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    static SINCE: Cell<Activity> = const { Cell::new(Activity::ZERO) };
}

/// An entrance starts being counted on this thread: from now on what the thread does is
/// added up.
pub(crate) fn start() {
    SINCE.set(Activity::ZERO);
    ON.set(true);
}

/// The entrance's count ended.
pub(crate) fn stop() {
    ON.set(false);
}

/// Whether the hooks count.
pub(crate) fn on() -> bool {
    ON.get()
}

/// What was done since the last [`reset`] (or [`start`]).
pub(crate) fn peek() -> Activity {
    SINCE.get()
}

/// A frame was counted: the next gap starts.
pub(crate) fn reset() {
    SINCE.set(Activity::ZERO);
}

fn add(f: impl FnOnce(&mut Activity)) {
    let mut a = SINCE.get();
    f(&mut a);
    SINCE.set(a);
}

/// Before the loop's wait: when it began, while counting.
pub(crate) fn wait_begins() -> Option<Instant> {
    on().then(Instant::now)
}

/// After the loop's wait that [`wait_begins`] began.
pub(crate) fn wait_ends(began: Option<Instant>) {
    if let Some(b) = began {
        add(|a| a.waited = a.waited.saturating_add(b.elapsed()));
    }
}

/// Before Core's drain: when it began, while counting.
pub(crate) fn drain_begins() -> Option<Instant> {
    on().then(Instant::now)
}

/// After the drain that [`drain_begins`] began.
pub(crate) fn drain_ends(began: Option<Instant>) {
    if let Some(b) = began {
        add(|a| {
            a.drain = a.drain.saturating_add(b.elapsed());
            a.drains = a.drains.saturating_add(1);
        });
    }
}

/// The overlay's window procedure is entered: when, while counting, and whether this is
/// the outermost call (not one sent while another is handled).
pub(crate) fn proc_enters() -> Option<(Instant, bool)> {
    let depth = DEPTH.get();
    DEPTH.set(depth.saturating_add(1));
    on().then(|| (Instant::now(), depth == 0))
}

/// The window procedure [`proc_enters`] entered returns, having handled `msg` with `wp`.
pub(crate) fn proc_leaves(entered: Option<(Instant, bool)>, msg: u32, wp: usize) {
    DEPTH.set(DEPTH.get().saturating_sub(1));
    if let Some((e, outermost)) = entered {
        let time = e.elapsed();
        if outermost {
            add(|a| a.message(key(msg, wp), time));
        } else {
            add(|a| a.nested(key(msg, wp), time));
        }
    }
}

/// A message's kind: the message, and for `WM_TIMER` its timer's id in the high word.
pub(crate) fn key(msg: u32, wp: usize) -> u32 {
    if msg == WM_TIMER {
        (msg & 0xffff) | ((wp as u32 & 0xffff) << 16)
    } else {
        msg
    }
}

/// A kind's name for the log: the usual messages by name, a timer with its id, the app's own
/// as `WM_APP+n`, the rest in hex.
pub(crate) fn name(key: u32) -> String {
    let msg = key & 0xffff;
    let named = match msg {
        WM_TIMER => return format!("WM_TIMER#{}", key >> 16),
        WM_ACTIVATE => "WM_ACTIVATE",
        WM_ACTIVATEAPP => "WM_ACTIVATEAPP",
        WM_NCACTIVATE => "WM_NCACTIVATE",
        WM_SETFOCUS => "WM_SETFOCUS",
        WM_KILLFOCUS => "WM_KILLFOCUS",
        WM_IME_SETCONTEXT => "WM_IME_SETCONTEXT",
        WM_IME_NOTIFY => "WM_IME_NOTIFY",
        WM_WINDOWPOSCHANGING => "WM_WINDOWPOSCHANGING",
        WM_WINDOWPOSCHANGED => "WM_WINDOWPOSCHANGED",
        WM_MOUSEMOVE => "WM_MOUSEMOVE",
        WM_LBUTTONDOWN => "WM_LBUTTONDOWN",
        WM_LBUTTONUP => "WM_LBUTTONUP",
        WM_SETCURSOR => "WM_SETCURSOR",
        WM_NCHITTEST => "WM_NCHITTEST",
        WM_INPUT => "WM_INPUT",
        WM_PAINT => "WM_PAINT",
        WM_KEYDOWN => "WM_KEYDOWN",
        WM_KEYUP => "WM_KEYUP",
        WM_GETOBJECT => "WM_GETOBJECT",
        WM_CAPTURECHANGED => "WM_CAPTURECHANGED",
        m if (WM_APP..0xC000).contains(&m) => return format!("WM_APP+{:#x}", m - WM_APP),
        m => return format!("{m:#06x}"),
    };
    named.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn kinds_keep_the_costliest_and_every_message_counts() {
        let mut a = Activity::ZERO;
        for k in 0..KINDS as u32 {
            a.message(WM_APP + k, ms(1));
        }
        a.message(WM_APP, ms(1));
        // A seventh kind dearer than the cheapest takes its slot; a cheaper one does not.
        a.message(WM_SETFOCUS, ms(3));
        a.message(WM_PAINT, Duration::from_micros(10));
        assert_eq!(a.messages, KINDS as u32 + 3);
        assert_eq!(a.procs, ms(KINDS as u64 + 4) + Duration::from_micros(10));
        let text = a.kinds_text();
        assert!(
            text.starts_with("WM_SETFOCUS*1:3.00,WM_APP+0x0*2:2.00,"),
            "{text}"
        );
        assert!(!text.contains("WM_PAINT") && !text.contains(' '), "{text}");
        assert_eq!(text.matches(',').count(), KINDS - 1, "{text}");
    }

    #[test]
    fn only_the_outermost_procedure_counts_and_only_while_on() {
        stop();
        let e = proc_enters();
        proc_leaves(e, WM_PAINT, 0);
        start();
        let outer = proc_enters();
        let inner = proc_enters();
        assert!(inner.is_some_and(|(_, outermost)| !outermost));
        proc_leaves(inner, WM_SETFOCUS, 0);
        proc_leaves(outer, WM_TIMER, 7);
        let a = peek();
        // The nested message is among the kinds, its time in the outer one's alone.
        assert_eq!(a.messages, 1);
        assert_eq!(
            a.procs,
            a.kinds
                .iter()
                .find(|k| k.key != WM_SETFOCUS && k.count > 0)
                .unwrap()
                .time
        );
        assert!(a.kinds_text().contains("WM_TIMER#7*1"));
        assert!(a.kinds_text().contains("WM_SETFOCUS*1"));
        reset();
        assert_eq!(peek(), Activity::ZERO);
        stop();
    }
}
