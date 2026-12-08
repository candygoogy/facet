//! The slow pointer while Ctrl shows the lens: the pointer moves at a quarter of its normal speed, so an
//! edge lands on the pixel the lens shows. `[screenshots] magnifier_slow_pointer`, in
//! *Ctrl* mode only.
//!
//! How: the overlay reads the mouse's raw movement (`WM_INPUT`) and keeps a position of its
//! own, in fractions of a pixel, that moves a quarter as far as Windows would have moved the
//! pointer. The pointer is pinned to that position's pixel with a 1x1 `ClipCursor`, so
//! Windows sends the usual `WM_MOUSEMOVE`s there and drags (`SetCapture`) work unchanged.
//! Pinning never overshoots, where moving the pointer after Windows has (`SetCursorPos`)
//! did in f11.
//!
//! Raw counts carry none of Windows' pointer scaling (pointer speed, "Enhance pointer
//! precision", and on f11's PC 1.5 pixels a count at 150 %): the normal gain, pixels per
//! count, is measured while the pointer moves normally ([`GainEstimate`]) and the slow
//! position moves by `count × gain / 4`. Slow mode itself is linear, which suits aiming.
//!
//! A clip outlives the process that set it unless the foreground changes, so it is set only
//! from an overlay window in the foreground, and released ([`Clip`], also on drop) on every
//! way out: Ctrl up, the lens hiding, absolute input (pen, touch, remote desktop), a lost
//! activation or focus, a cancelled mode, a display or DPI change, and the capture's end.
//!
//! The pure part (the position, the gain, the clamp, when slow mode is on) has no Windows
//! calls; [`Clip`], [`RawInput`] and [`read_raw`] make them.

use std::time::Instant;

use snip_geometry::{Point, Rect};
use snip_settings::MagnifierMode;
use tracing::info;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT, RAWINPUTDEVICE,
    RAWINPUTDEVICE_FLAGS, RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEMOUSE,
    RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::ClipCursor;

use super::{Activation, State};

/// The pointer's speed while slow, as a part of its normal speed.
pub(super) const SLOW_FACTOR: f64 = 0.25;
/// The gain, pixels per raw count, until one has been measured: raw counts as pixels.
pub(super) const FALLBACK_GAIN: f64 = 1.0;
/// The bounds of a measured gain: outside them a measurement is taken for a mistake (the
/// pointer moved by a program, or held at an edge the check missed) and dropped.
pub(super) const GAIN_MIN: f64 = 0.25;
pub(super) const GAIN_MAX: f64 = 4.0;
/// Raw counts of movement one measurement of the gain spans: long enough that the pointer's
/// lag behind its raw input (a message, at most) is lost in it, short enough that a few
/// strokes of the hand give one.
pub(super) const GAIN_SPAN: f64 = 200.0;

/// One mouse report from raw input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RawMove {
    pub dx: i32,
    pub dy: i32,
    /// An absolute position (pen, touch, remote desktop), not a movement.
    pub absolute: bool,
}

/// The pointer's gain, physical pixels per raw count, measured while it moves normally:
/// over each [`GAIN_SPAN`] counts of raw movement, how far the pointer went over how far
/// the raw counts did (net, as vectors). A span where the pointer met the desktop's edge,
/// or that the overlay moved the pointer in, starts over. Each new measurement is averaged
/// with the last, so one odd stroke (fast with "Enhance pointer precision") moves it only
/// halfway.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct GainEstimate {
    /// Where the pointer was as the span began; `None` before it begins.
    from: Option<Point>,
    /// The raw movement since.
    raw: (f64, f64),
    measured: Option<f64>,
}

impl GainEstimate {
    /// A relative report of `dx`, `dy` counts, the pointer at `cursor` as it came; `stuck`
    /// when the pointer is against the desktop's edge in the report's direction.
    #[cfg(test)]
    pub(super) fn feed(&mut self, dx: i32, dy: i32, cursor: Point, stuck: bool) {
        let Some(from) = self.from.filter(|_| !stuck) else {
            self.restart(cursor);
            return;
        };
        self.raw.0 += f64::from(dx);
        self.raw.1 += f64::from(dy);
        let raw = self.raw.0.hypot(self.raw.1);
        if raw < GAIN_SPAN {
            return;
        }
        let moved = f64::from(cursor.x - from.x).hypot(f64::from(cursor.y - from.y));
        let gain = moved / raw;
        if (GAIN_MIN..=GAIN_MAX).contains(&gain) {
            self.measured = Some(self.measured.map_or(gain, |m| (m + gain) / 2.0));
        }
        self.restart(cursor);
    }

    /// Whether a gain has been measured for this session.
    pub(super) fn calibrated(&self) -> bool {
        self.measured.is_some()
    }

    /// Like [`GainEstimate::feed`], but queries `cursor` only when starting a span or at a
    /// [`GAIN_SPAN`] boundary, avoiding per-packet `GetCursorPos` calls on 1-8 kHz mice.
    pub(super) fn feed_lazy(
        &mut self,
        dx: i32,
        dy: i32,
        stuck: bool,
        cursor: impl FnOnce() -> Option<Point>,
    ) {
        if stuck {
            self.forget();
            return;
        }
        let Some(from) = self.from else {
            if let Some(c) = cursor() {
                self.restart(c);
            }
            return;
        };
        self.raw.0 += f64::from(dx);
        self.raw.1 += f64::from(dy);
        let raw = self.raw.0.hypot(self.raw.1);
        if raw < GAIN_SPAN {
            return;
        }
        let Some(c) = cursor() else {
            self.forget();
            return;
        };
        let moved = f64::from(c.x - from.x).hypot(f64::from(c.y - from.y));
        let gain = moved / raw;
        if (GAIN_MIN..=GAIN_MAX).contains(&gain) {
            self.measured = Some(self.measured.map_or(gain, |m| (m + gain) / 2.0));
        }
        self.restart(c);
    }

    /// The pointer moved by other means than the mouse (a nudge, slow mode): the span so
    /// far counts for nothing.
    pub(super) fn forget(&mut self) {
        self.from = None;
        self.raw = (0.0, 0.0);
    }

    /// The gain to use: the measured one, or [`FALLBACK_GAIN`] before any.
    pub(super) fn gain(&self) -> f64 {
        self.measured.unwrap_or(FALLBACK_GAIN)
    }

    fn restart(&mut self, cursor: Point) {
        self.from = Some(cursor);
        self.raw = (0.0, 0.0);
    }
}

/// What slow mode needs, as the overlay sees it now.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Conditions {
    /// The setting is on, the magnifier is in *Ctrl* mode and raw input is read.
    pub enabled: bool,
    /// The overlay has the focus and one of its windows is the foreground window.
    pub foreground: bool,
    /// This Ctrl hold shows the lens: held for its moment or moved with, not a shortcut's.
    pub ctrl_shown: bool,
    /// The lens has somewhere to show (not over the bars, not while the whole selection
    /// moves, no menu open...).
    pub lens: bool,
    /// Ctrl is held.
    pub ctrl_held: bool,
}

/// What a raw report does to slow mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum RawStep {
    /// Slow mode is off: the report measures the gain.
    Measure,
    /// Nothing to do.
    Ignore,
    /// Slow mode ended (it is off now): the pointer goes free where it is; `ctrl_up` when
    /// Ctrl was found up.
    Release { ctrl_up: bool },
    /// The slow position moves here (before the clamp to a monitor).
    Move(f64, f64),
}

/// Slow mode: on with its position, or off.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct SlowPointer {
    /// The slow position, physical pixels; `None` while off.
    at: Option<(f64, f64)>,
    /// Slow mode ended for this Ctrl hold (absolute input, a focus or display change): it
    /// does not start again until Ctrl is let go.
    suspended: bool,
    /// The last raw report was absolute: a pen, touch or remote desktop is in use.
    last_absolute: bool,
    pub(super) gain: GainEstimate,
}

impl SlowPointer {
    /// Whether slow mode is on.
    pub(super) fn on(&self) -> bool {
        self.at.is_some()
    }

    /// The pixel the pointer is pinned to while on.
    pub(super) fn target(&self) -> Option<Point> {
        self.at.map(|(x, y)| Point {
            x: x.round() as i32,
            y: y.round() as i32,
        })
    }

    /// Whether slow mode should be on under `c`; Ctrl let go also lifts a suspension.
    pub(super) fn wanted(&mut self, c: Conditions) -> bool {
        if !c.ctrl_held {
            self.suspended = false;
        }
        c.enabled
            && c.foreground
            && c.ctrl_held
            && c.ctrl_shown
            && c.lens
            && !self.suspended
            && !self.last_absolute
    }

    /// Slow mode starts with the pointer at `at`.
    pub(super) fn engage(&mut self, at: Point) {
        self.at = Some((f64::from(at.x), f64::from(at.y)));
        self.gain.forget();
    }

    /// Slow mode ends; true when it was on.
    pub(super) fn release(&mut self) -> bool {
        self.gain.forget();
        self.at.take().is_some()
    }

    /// Slow mode ends and stays off for this Ctrl hold.
    pub(super) fn suspend(&mut self) -> bool {
        self.suspended = true;
        self.release()
    }

    /// A raw report, Ctrl held or not (read again now: its release may have gone unseen).
    pub(super) fn raw(&mut self, m: RawMove, ctrl_held: bool) -> RawStep {
        self.last_absolute = m.absolute;
        let Some((x, y)) = self.at else {
            return if m.absolute {
                RawStep::Ignore
            } else {
                RawStep::Measure
            };
        };
        if m.absolute {
            self.suspend();
            return RawStep::Release { ctrl_up: false };
        }
        if !ctrl_held {
            self.release();
            return RawStep::Release { ctrl_up: true };
        }
        if m.dx == 0 && m.dy == 0 {
            return RawStep::Ignore;
        }
        let k = self.gain.gain() * SLOW_FACTOR;
        RawStep::Move(x + f64::from(m.dx) * k, y + f64::from(m.dy) * k)
    }

    /// The slow position is now `at` (clamped to a monitor), or the pointer was put at a
    /// pixel (an arrow's nudge).
    pub(super) fn settle(&mut self, at: (f64, f64)) {
        if self.at.is_some() {
            self.at = Some(at);
        }
    }
}

/// `v` kept on the monitor `m` (right and bottom exclusive): its last pixel at most.
pub(super) fn clamp_to(v: (f64, f64), m: Rect) -> (f64, f64) {
    let (right, bottom) = (f64::from(m.right - 1), f64::from(m.bottom - 1));
    (
        v.0.min(right).max(f64::from(m.left)),
        v.1.min(bottom).max(f64::from(m.top)),
    )
}

/// The clip Facet set on the pointer, if any: only a clip set here is ever released, and
/// dropping it releases it.
#[derive(Debug, Default)]
pub(super) struct Clip {
    /// The pixel the pointer is pinned to; `None` when Facet set no clip.
    at: Option<Point>,
}

impl Clip {
    /// Pins the pointer to the pixel `p`; false when Windows refused. Already pinned there,
    /// Windows is not asked again: at a quarter of the speed most raw reports leave the
    /// pixel as it was.
    pub(super) fn pin(&mut self, p: Point) -> bool {
        if self.at == Some(p) {
            return true;
        }
        let r = RECT {
            left: p.x,
            top: p.y,
            right: p.x + 1,
            bottom: p.y + 1,
        };
        // SAFETY: `r` is a live local; the call copies it.
        match unsafe { ClipCursor(Some(&r)) } {
            Ok(()) => {
                self.at = Some(p);
                true
            }
            Err(e) => {
                info!("overlay: the slow pointer could not pin the pointer: {e}");
                self.release();
                false
            }
        }
    }

    /// Frees the pointer, if Facet pinned it.
    pub(super) fn release(&mut self) {
        if self.at.take().is_none() {
            return;
        }
        // SAFETY: plain call; no rectangle frees the pointer.
        if let Err(e) = unsafe { ClipCursor(None) } {
            info!("overlay: the slow pointer could not free the pointer: {e}");
        }
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        self.release();
    }
}

/// How raw mouse input is registered for this process (Windows allows one registration per
/// `(USAGE_PAGE_GENERIC, USAGE_MOUSE)` pair).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum RawMode {
    #[default]
    Off,
    /// Foreground-only (`dwFlags = 0`, `hwndTarget = NULL`): for the slow pointer.
    Foreground,
    /// Background (`RIDEV_INPUTSINK`, `hwndTarget = overlay window`): for cursor-trap
    /// breakout while an overlay is open without focus.
    InputSink(isize),
}

/// The overlay's registration for the mouse's raw input, while a capture shows; removed on
/// drop.
#[derive(Debug, Default)]
pub(super) struct RawInput {
    mode: RawMode,
}

/// The generic desktop page and its mouse usage (HID usage tables).
const USAGE_PAGE_GENERIC: u16 = 0x01;
const USAGE_MOUSE: u16 = 0x02;

impl RawInput {
    /// Raw mouse input comes to the window with the keyboard focus (no target window): one
    /// of the overlay's while it is in the foreground, nothing otherwise (no
    /// `RIDEV_INPUTSINK`). True when it is read.
    pub(super) fn register(&mut self) -> bool {
        if self.mode == RawMode::Foreground {
            return true;
        }
        if matches!(self.mode, RawMode::InputSink(_)) {
            self.remove();
        }
        if set_raw_mouse(RAWINPUTDEVICE_FLAGS(0), HWND::default()) {
            self.mode = RawMode::Foreground;
            true
        } else {
            false
        }
    }

    /// Raw mouse input comes to `hwnd` even while another program holds the foreground
    /// (`RIDEV_INPUTSINK`), to detect a foreground game pinning the pointer.
    pub(super) fn register_input_sink(&mut self, hwnd: HWND) -> bool {
        let target = hwnd.0 as isize;
        if self.mode == RawMode::InputSink(target) {
            return true;
        }
        if self.mode != RawMode::Off {
            self.remove();
        }
        if set_raw_mouse(RIDEV_INPUTSINK, hwnd) {
            self.mode = RawMode::InputSink(target);
            true
        } else {
            false
        }
    }

    /// True while foreground raw mouse input is registered for the slow pointer.
    pub(super) fn registered(&self) -> bool {
        self.mode == RawMode::Foreground
    }

    /// True while background raw mouse input (`RIDEV_INPUTSINK`) is registered for cursor-trap
    /// detection.
    pub(super) fn input_sink(&self) -> bool {
        matches!(self.mode, RawMode::InputSink(_))
    }

    pub(super) fn remove(&mut self) {
        if std::mem::take(&mut self.mode) != RawMode::Off {
            set_raw_mouse(RIDEV_REMOVE, HWND::default());
        }
    }
}

impl Drop for RawInput {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Registers raw mouse input for this process, or removes it; true when Windows took it.
fn set_raw_mouse(flags: RAWINPUTDEVICE_FLAGS, target: HWND) -> bool {
    let device = RAWINPUTDEVICE {
        usUsagePage: USAGE_PAGE_GENERIC,
        usUsage: USAGE_MOUSE,
        dwFlags: flags,
        // No target for foreground-only or removal; target window for `RIDEV_INPUTSINK`.
        hwndTarget: target,
    };
    // SAFETY: one live, fully set structure, with its size.
    let done = unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) };
    if let Err(e) = &done {
        info!(
            flags = flags.0,
            "overlay: raw mouse input not registered: {e}"
        );
    }
    done.is_ok()
}

/// The mouse report in a `WM_INPUT`'s `lp`; `None` for another device or a failed read.
pub(super) fn read_raw(lp: LPARAM) -> Option<RawMove> {
    let mut raw = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: `lp` is the WM_INPUT's handle, valid while its message is handled; `raw` is a
    // live buffer of `size` bytes, large enough for a mouse report.
    let read = unsafe {
        GetRawInputData(
            HRAWINPUT(lp.0 as *mut _),
            RID_INPUT,
            Some((&raw mut raw).cast()),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if read == u32::MAX || read == 0 || raw.header.dwType != RIM_TYPEMOUSE.0 {
        return None;
    }
    // SAFETY: a mouse report (checked above) fills the union's `mouse`.
    let m = unsafe { raw.data.mouse };
    Some(RawMove {
        dx: m.lLastX,
        dy: m.lLastY,
        absolute: m.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0 != 0,
    })
}

impl State {
    /// A capture shows: raw input is read for the slow pointer when it may be used in it
    /// (*Ctrl* mode, the setting on; never in tests). It comes only while an overlay window
    /// has the foreground.
    pub(super) fn start_slow_pointer(&mut self) {
        self.slow.gain.forget();
        if self.slow_pointer_enabled() && !self.test_mode {
            self.raw_input.register();
        }
    }

    /// The capture ends: the pointer is freed and raw input no longer read.
    pub(super) fn end_slow_pointer(&mut self) {
        self.release_slow();
        self.raw_input.remove();
    }

    /// Slow mode ends now, the pointer free where it is.
    pub(super) fn release_slow(&mut self) {
        self.slow.release();
        self.clip.release();
    }

    /// Slow mode ends and stays off until Ctrl is let go: the overlay lost the activation
    /// or the focus, a mode was cancelled, or the display changed.
    pub(super) fn suspend_slow(&mut self) {
        self.slow.suspend();
        self.clip.release();
    }

    fn slow_pointer_enabled(&self) -> bool {
        self.magnifier_slow_pointer && self.selection_magnifier == MagnifierMode::Ctrl
    }

    /// After each message: slow mode starts or ends as the overlay now is (Ctrl, the lens,
    /// the foreground).
    pub(super) fn update_slow_pointer(&mut self) {
        if !self.raw_input.registered() {
            if self.slow.on() {
                self.release_slow();
            }
            return;
        }
        let Some(s) = &self.session else {
            self.release_slow();
            return;
        };
        let ctrl_held = s.ctrl.held();
        let ctrl_shown = s.ctrl.shown();
        let focused = s.activation == Activation::Focused;
        // The cheap checks first: most messages come with Ctrl up.
        let mut c = Conditions {
            enabled: self.slow_pointer_enabled(),
            ctrl_held,
            ctrl_shown,
            ..Conditions::default()
        };
        if c.enabled && ctrl_held && ctrl_shown {
            c.lens = self.ctrl_target().is_some();
            c.foreground = focused && self.overlay_in_front();
        }
        let wanted = self.slow.wanted(c);
        if wanted == self.slow.on() {
            return;
        }
        if !wanted {
            self.release_slow();
            return;
        }
        let Some(at) = (self.pointer_now)() else {
            return;
        };
        self.slow.engage(at);
        if !self.clip.pin(at) {
            self.slow.release();
        }
    }

    /// Whether one of the overlay's windows is the foreground window: a clip is set only
    /// then, so a crash or a switch to another program frees the pointer.
    fn overlay_in_front(&self) -> bool {
        let front = (self.foreground)();
        front != 0 && self.windows.iter().any(|w| w.hwnd.0 as isize == front)
    }

    /// `WM_INPUT` with `lp`: while slow, the slow position moves and the pointer is pinned
    /// to its pixel; otherwise the report measures the gain.
    pub(super) fn on_raw_input(&mut self, lp: LPARAM) {
        if !self.raw_input.registered() {
            return;
        }
        let Some(m) = read_raw(lp) else { return };
        let ctrl_held = self.slow.on() && (self.ctrl_now)();
        match self.slow.raw(m, ctrl_held) {
            RawStep::Ignore => {}
            RawStep::Measure => {
                if (m.dx == 0 && m.dy == 0) || self.slow.gain.calibrated() {
                    return;
                }
                let cached = self.session.as_ref().and_then(|s| s.last_pointer);
                let stuck = cached.is_some_and(|c| {
                    let ahead = Point {
                        x: c.x + m.dx.signum(),
                        y: c.y + m.dy.signum(),
                    };
                    self.layout.monitor_at(ahead).is_none()
                });
                self.slow
                    .gain
                    .feed_lazy(m.dx, m.dy, stuck, self.pointer_now);
            }
            RawStep::Release { ctrl_up } => {
                self.release_slow();
                if ctrl_up {
                    self.set_ctrl(false, Instant::now());
                }
            }
            RawStep::Move(x, y) => {
                if !self.overlay_in_front() {
                    self.suspend_slow();
                    return;
                }
                let near = Point {
                    x: x.round() as i32,
                    y: y.round() as i32,
                };
                // The overlay's layout is Windows' monitors as they are: a display change
                // ends slow mode, and the overlay with it.
                let monitor = self.layout.nearest(near).bounds;
                self.slow.settle(clamp_to((x, y), monitor));
                if let Some(p) = self.slow.target()
                    && !self.clip.pin(p)
                {
                    self.slow.release();
                }
            }
        }
    }

    /// The overlay moved the pointer to `to` itself (an arrow's nudge): while slow, the slow
    /// position goes there and the pin with it, so the move is not held back; the gain's
    /// span starts over either way.
    pub(super) fn slow_pointer_moved(&mut self, to: Point) {
        self.slow.gain.forget();
        if !self.slow.on() {
            return;
        }
        self.slow.settle((f64::from(to.x), f64::from(to.y)));
        if !self.clip.pin(to) {
            self.slow.release();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: Point = Point { x: 100, y: 100 };

    fn moved(dx: i32, dy: i32) -> RawMove {
        RawMove {
            dx,
            dy,
            absolute: false,
        }
    }

    fn all() -> Conditions {
        Conditions {
            enabled: true,
            foreground: true,
            ctrl_shown: true,
            lens: true,
            ctrl_held: true,
        }
    }

    /// Steps `slow` by `m` as the overlay does (no monitor edge near).
    fn step(slow: &mut SlowPointer, m: RawMove) -> Option<Point> {
        match slow.raw(m, true) {
            RawStep::Move(x, y) => slow.settle((x, y)),
            other => panic!("{other:?}"),
        }
        slow.target()
    }

    #[test]
    fn slow_moves_a_quarter_and_carries_the_fraction() {
        let mut slow = SlowPointer::default();
        slow.engage(AT);
        // Gain 1 until measured: a count is a quarter pixel; nothing of it is lost.
        let xs: Vec<i32> = (0..8)
            .map(|_| step(&mut slow, moved(1, 0)).unwrap().x)
            .collect();
        assert_eq!(xs, [100, 101, 101, 101, 101, 102, 102, 102]);
        assert_eq!(step(&mut slow, moved(0, -4)), Some(Point { x: 102, y: 99 }));
        // With a measured gain of 1.5, 8 counts are 3 pixels (8 × 1.5 / 4).
        slow.gain.measured = Some(1.5);
        assert_eq!(step(&mut slow, moved(8, 0)).unwrap().x, 105);
    }

    #[test]
    fn the_gain_is_measured_from_normal_moves_with_a_fallback() {
        let mut g = GainEstimate::default();
        assert_eq!(g.gain(), FALLBACK_GAIN);
        // 1.5 pixels a count; the first report only starts the span.
        let mut cursor = AT;
        g.feed(10, 0, cursor, false);
        for _ in 0..20 {
            cursor.x += 15;
            g.feed(10, 0, cursor, false);
        }
        assert!((g.gain() - 1.5).abs() < 1e-9, "{}", g.gain());
        // Held at the desktop's edge, the span starts over: no measurement of 0.
        for _ in 0..30 {
            g.feed(10, 0, cursor, true);
        }
        assert!((g.gain() - 1.5).abs() < 1e-9, "{}", g.gain());
        // An odd span (a program moved the pointer far) is dropped; a real one (0.5) is
        // averaged with the last.
        g.feed(
            200,
            0,
            Point {
                x: cursor.x + 5000,
                y: 0,
            },
            false,
        );
        assert!((g.gain() - 1.5).abs() < 1e-9, "{}", g.gain());
        g.forget();
        g.feed(0, 1, Point { x: 0, y: 0 }, false);
        g.feed(0, 200, Point { x: 0, y: 100 }, false);
        assert!((g.gain() - 1.0).abs() < 1e-9, "{}", g.gain());
        // Forgotten, a span starts afresh: the jump to here is no movement of the mouse.
        g.forget();
        g.feed(200, 0, Point { x: 9000, y: 0 }, false);
        assert!((g.gain() - 1.0).abs() < 1e-9, "{}", g.gain());
    }

    #[test]
    fn lazy_gain_only_queries_cursor_at_span_boundaries() {
        let mut g = GainEstimate::default();
        let mut calls = 0u32;
        let mut cursor = AT;
        assert!(!g.calibrated());
        // First packet starts the span (1 query).
        g.feed_lazy(10, 0, false, || {
            calls += 1;
            Some(cursor)
        });
        assert_eq!(calls, 1);
        // 19 intermediate packets stay below GAIN_SPAN (0 queries).
        for _ in 0..19 {
            cursor.x += 15;
            g.feed_lazy(10, 0, false, || {
                calls += 1;
                Some(cursor)
            });
        }
        assert_eq!(calls, 1);
        assert!(!g.calibrated());
        // 20th packet hits GAIN_SPAN = 200 (1 query -> calibrated at 1.5).
        cursor.x += 15;
        g.feed_lazy(10, 0, false, || {
            calls += 1;
            Some(cursor)
        });
        assert_eq!(calls, 2);
        assert!(g.calibrated());
        assert!((g.gain() - 1.5).abs() < 1e-9, "{}", g.gain());
    }

    #[test]
    fn the_slow_position_stays_on_the_monitor() {
        let m = Rect {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        assert_eq!(clamp_to((-2000.5, -3.0), m), (-1920.0, 0.0));
        assert_eq!(clamp_to((0.75, 1080.25), m), (-1.0, 1079.0));
        assert_eq!(clamp_to((-10.25, 500.5), m), (-10.25, 500.5));
    }

    #[test]
    fn slow_mode_is_on_only_when_everything_allows_it() {
        let mut slow = SlowPointer::default();
        assert!(slow.wanted(all()));
        for c in [
            Conditions {
                foreground: false,
                ..all()
            },
            // A shortcut's Ctrl, or Ctrl not yet held for its moment.
            Conditions {
                ctrl_shown: false,
                ..all()
            },
            Conditions {
                lens: false,
                ..all()
            },
            Conditions {
                enabled: false,
                ..all()
            },
            Conditions {
                ctrl_held: false,
                ..all()
            },
        ] {
            assert!(!slow.wanted(c), "{c:?}");
        }
        // Absolute input ends it, and keeps it off while that input goes on.
        slow.engage(AT);
        let pen = RawMove {
            dx: 30000,
            dy: 30000,
            absolute: true,
        };
        assert_eq!(slow.raw(pen, true), RawStep::Release { ctrl_up: false });
        assert!(!slow.release(), "released already");
        assert!(!slow.wanted(all()));
        // A relative report again, after Ctrl is let go: it may start again.
        assert_eq!(slow.raw(moved(1, 0), true), RawStep::Measure);
        assert!(!slow.wanted(all()), "suspended for this hold");
        assert!(!slow.wanted(Conditions {
            ctrl_held: false,
            ..all()
        }));
        assert!(slow.wanted(all()));
        // Ctrl found up as a report comes: released, with Ctrl's release to apply.
        slow.engage(AT);
        assert_eq!(
            slow.raw(moved(4, 0), false),
            RawStep::Release { ctrl_up: true }
        );
        // A focus or display change keeps it off for the hold.
        slow.engage(AT);
        assert!(slow.suspend());
        assert!(!slow.wanted(all()));
    }

    #[test]
    #[ignore = "desktop: pins the real pointer with ClipCursor; run with --ignored when the user is away"]
    fn the_pin_holds_the_pointer_and_its_release_frees_it() {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::UI::WindowsAndMessaging::{GetClipCursor, GetCursorPos};
        let mut p = POINT::default();
        // SAFETY: a live local.
        unsafe { GetCursorPos(&mut p) }.unwrap();
        let at = Point { x: p.x, y: p.y };
        let mut clip = Clip::default();
        assert!(clip.pin(at));
        // Pinned there again (Windows not asked): still pinned.
        assert!(clip.pin(at));
        let mut r = RECT::default();
        // SAFETY: a live local.
        unsafe { GetClipCursor(&mut r) }.unwrap();
        assert_eq!(
            (r.left, r.top, r.right, r.bottom),
            (at.x, at.y, at.x + 1, at.y + 1)
        );
        drop(clip);
        // SAFETY: a live local.
        unsafe { GetClipCursor(&mut r) }.unwrap();
        assert!(r.right - r.left > 1, "freed: {r:?}");
    }
}
