//! Zones in Rectangle mode: before any press, the window, child window or part under the
//! pointer is lit in Window mode's highlight look ([`Selection::set_zone`]); a click takes
//! it, a drag past [`MIN_DRAG_PX`] draws a rectangle as without it, the wheel steps one
//! level larger or smaller. The zones come from a [`ZoneProvider`] whose workers gather them
//! off this thread; a hover only hit tests what it has.
//!
//! Each wheel step shows the chain under the pointer as a breadcrumb beside it ("Window ›
//! Pane › List", the picked level semibold) for [`CRUMB_SHOWS`]; the first
//! [`ZONES_HINT_TIMES`] times a zone with levels rests [`ZONES_HINT_REST`], "Scroll to pick
//! a larger or smaller part" shows instead, never again once the wheel has stepped. Both are
//! the overlay's hint ([`State::show_hint`]): WinUI's ToolTip look and fade, one at a time,
//! gone on a press or a key, and they fade out where no zone is lit (over the bars, with
//! Ctrl, on bare desktop).

use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, Instant};

use snip_capture::{Wake, ZoneSource};
use snip_geometry::{MIN_DRAG_PX, Mode, Point, Rect, WindowInfo, Zone, ZoneLevel, ZoneTree};
use snip_settings::{MagnifierMode, RectangleZones};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use super::{HINT_SHOWS, Press, Session, State, over_controls};

/// Posted to the first window by a zone worker: something new came in
/// ([`State::take_zones`]).
pub(super) const WM_OVERLAY_ZONES: u32 = WM_APP + 0x47;

/// One notch of a wheel (Windows' `WHEEL_DELTA`).
const NOTCH: i32 = 120;

/// How long the breadcrumb stays after the wheel's last step.
pub(super) const CRUMB_SHOWS: Duration = Duration::from_millis(1200);
/// The hint about the wheel, in the tooltip's look beside the pointer.
pub(super) const ZONES_HINT: &str = "Scroll to pick a larger or smaller part";
/// How long a zone with levels rests under the pointer before that hint shows.
pub(super) const ZONES_HINT_REST: Duration = Duration::from_millis(500);
/// How many times that hint shows in all (`[screenshots] zones_hint_shown`); never again
/// once the wheel has stepped a level.
pub(super) const ZONES_HINT_TIMES: u8 = 3;
/// The breadcrumb's separator, spaces included.
const CRUMB_SEP: &str = " \u{203a} ";
/// Where a breadcrumb leaves levels out.
const CRUMB_GAP: &str = "\u{2026}";

/// Where the overlay gets its zones: [`ZoneSource`], or a stand-in in tests. Every call is
/// made on the overlay's thread and never waits for another process.
pub(crate) trait ZoneProvider {
    /// An overlay session starts; `wake` tells the overlay something new came in.
    fn begin_session(&mut self, wake: Wake);
    /// The session ends: everything of it goes.
    fn end_session(&mut self);
    /// Asks once per session for the top-level windows.
    fn request_windows(&mut self);
    /// The top-level windows, front to back, once listed.
    fn windows(&self) -> Option<&[WindowInfo]>;
    /// True when top-level window `id` is the shell's desktop, never a zone.
    fn is_desktop(&self, id: u64) -> bool;
    /// Asks for the zones of window `id` whose visible frame is `window`.
    fn request(&mut self, id: u64, window: Rect, parts: bool);
    /// Takes in what came in; true when the overlay should hit test again.
    fn poll(&mut self) -> bool;
    /// The best tree of window `id` so far.
    fn get(&self, id: u64) -> Option<&ZoneTree>;
}

impl ZoneProvider for ZoneSource {
    fn begin_session(&mut self, wake: Wake) {
        ZoneSource::begin_session(self, wake);
    }
    fn end_session(&mut self) {
        ZoneSource::end_session(self);
    }
    fn request_windows(&mut self) {
        ZoneSource::request_windows(self);
    }
    fn windows(&self) -> Option<&[WindowInfo]> {
        ZoneSource::windows(self)
    }
    fn is_desktop(&self, id: u64) -> bool {
        ZoneSource::is_desktop(self, id)
    }
    fn request(&mut self, id: u64, window: Rect, parts: bool) {
        ZoneSource::request(self, id, window, parts);
    }
    fn poll(&mut self) -> bool {
        ZoneSource::poll(self)
    }
    fn get(&self, id: u64) -> Option<&ZoneTree> {
        ZoneSource::get(self, id)
    }
}

/// A session's zone hover.
#[derive(Debug, Default)]
pub(super) struct ZoneHover {
    /// The provider's session began (after the first frame): hovers may ask it.
    began: bool,
    /// The chain under the pointer at the last hit test, largest first; kept so a hover
    /// frame allocates nothing.
    chain: Vec<Zone>,
    /// The level the wheel stepped to.
    level: ZoneLevel,
    /// Where the press that holds a lit zone went down (the pointer itself, never snapped).
    press_at: Option<Point>,
    /// Parts of a wheel notch not yet a step.
    wheel_part: i32,
    /// The window under the pointer at the last hit test.
    window: Option<u64>,
    /// The window whose zones are magnetic edges' targets, and how many zones of its tree
    /// they were taken from (a tree only grows within a session).
    snap_from: Option<(u64, usize)>,
    /// Where the pointer rests with no button held, and since when.
    rest: Option<(Point, Instant)>,
    /// The hint about the wheel showed in this capture ([`ZONES_HINT`]).
    hint_shown: bool,
}

/// The breadcrumb of `chain` (largest first) with `picked` its picked level: each zone's
/// name ([`Zone::name`]) joined by "›", and the byte range of the picked one, for
/// [`snip_render::Tooltip::bold`]. A chain longer than five levels keeps the window, the
/// picked level and its neighbours and the smallest, and leaves out the others as "…".
pub(super) fn breadcrumb(chain: &[Zone], picked: usize) -> (String, (u16, u16)) {
    /// Up to this many levels all show.
    const ALL: usize = 5;
    let last = chain.len().saturating_sub(1);
    let shows = |i: usize| chain.len() <= ALL || i == 0 || i == last || i.abs_diff(picked) <= 1;
    let mut text = String::new();
    let mut bold = (0, 0);
    let mut gap = false;
    for (i, zone) in chain.iter().enumerate() {
        if !shows(i) {
            gap = true;
            continue;
        }
        if gap {
            text.push_str(CRUMB_SEP);
            text.push_str(CRUMB_GAP);
            gap = false;
        }
        if i > 0 {
            text.push_str(CRUMB_SEP);
        }
        let start = text.len();
        text.push_str(zone.name());
        if i == picked {
            let at = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
            bold = (at(start), at(text.len()));
        }
    }
    (text, bold)
}

/// Whether the hint shown is one of the zones' own: the breadcrumb or the hint about the
/// wheel.
fn zones_hint_shows(s: &Session) -> bool {
    s.hint
        .as_ref()
        .is_some_and(|(t, _)| t.bold.is_some() || t.text.as_ref() == ZONES_HINT)
}

impl State {
    /// Whether zones may show in this session as it is now: the setting is on, a provider
    /// is there, Rectangle mode on the Snip or Record side with nothing selected.
    pub(super) fn zones_on(&self, s: &Session) -> bool {
        self.rectangle_zones != RectangleZones::Off
            && self.zone_source.is_some()
            && s.zones.began
            && (s.is_snip() || s.is_recording())
            && s.selection.mode() == Mode::Rectangle
            && s.selection.region().is_none()
    }

    /// Ctrl places by hand ([`State::magnetic_snap_point`] reads it the same way): no zone.
    fn ctrl_by_hand(&self, s: &Session) -> bool {
        if self.selection_magnifier == MagnifierMode::Off {
            self.mouse_ctrl
        } else {
            s.ctrl.held()
        }
    }

    /// After the first frame: the provider's session begins, and the window list is asked
    /// for while the pointer is still on its way.
    pub(super) fn begin_zones(&mut self) {
        let hwnd = self.windows.first().map(|w| w.hwnd.0 as isize);
        let wants = self.rectangle_zones != RectangleZones::Off;
        let (Some(src), Some(s), Some(hwnd)) =
            (self.zone_source.as_mut(), self.session.as_mut(), hwnd)
        else {
            return;
        };
        if s.zones.began || !wants {
            return;
        }
        let test_mode = self.test_mode;
        let wake: Wake = Arc::new(move || {
            if test_mode {
                return;
            }
            // SAFETY: posting to a window of this process is allowed from any thread; to a
            // window destroyed since, the call fails harmlessly.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(hwnd as *mut core::ffi::c_void)),
                    WM_OVERLAY_ZONES,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        });
        src.begin_session(wake);
        s.zones.began = true;
        if s.selection.windows().is_empty() {
            src.request_windows();
        }
        self.refresh_zone();
    }

    /// The session ends: the provider drops what it gathered.
    pub(super) fn end_zones(&mut self, s: &mut Session) {
        if s.zones.began
            && let Some(src) = &mut self.zone_source
        {
            src.end_session();
        }
        s.zones.began = false;
    }

    /// A worker finished something ([`WM_OVERLAY_ZONES`]): the hover is tested again.
    pub(super) fn take_zones(&mut self) {
        let changed = self.zone_source.as_mut().is_some_and(|src| src.poll());
        if changed {
            self.refresh_zone();
        }
    }

    /// Lights the zone under `p` with no button held, or none; true when that changed what
    /// shows. A press that holds a lit zone lets it go once the pointer is
    /// [`MIN_DRAG_PX`] from where it went down on either axis.
    pub(super) fn hover_zone(&mut self, p: Point) -> bool {
        let Some(s) = &self.session else { return false };
        if s.press == Some(Press::Selection) {
            return self.let_go_zone(p);
        }
        if s.press.is_some() {
            return false;
        }
        let zone = self.zone_at(p);
        let Some(s) = &mut self.session else {
            return false;
        };
        if s.zones.rest.is_none_or(|(at, _)| at != p) {
            s.zones.rest = Some((p, Instant::now()));
        }
        let changed = s.selection.set_zone(zone);
        if zone.is_none() && zones_hint_shows(s) {
            self.end_hint(true);
        }
        if self.zones_hint_due().is_some() {
            self.arm_lens_timer(Instant::now());
        }
        changed
    }

    /// A press that holds a lit zone, with the pointer at `p`: once `p` is [`MIN_DRAG_PX`]
    /// from where it went down on either axis, it is a drag. The zone goes, and the drag
    /// starts where a press with no zone lit would have: with magnetic edges, from the
    /// snapped start corner. True when the zone went. Every way the pointer reaches the
    /// selection during a press (a move, a frame's catch-up, the release, a lost release)
    /// passes here first.
    pub(super) fn let_go_zone(&mut self, p: Point) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if s.press != Some(Press::Selection) || s.selection.zone().is_none() {
            return false;
        }
        let at = s.zones.press_at;
        let far = at.is_none_or(|at| {
            at.x.abs_diff(p.x) >= MIN_DRAG_PX.unsigned_abs()
                || at.y.abs_diff(p.y) >= MIN_DRAG_PX.unsigned_abs()
        });
        if !far {
            return false;
        }
        s.zones.press_at = None;
        let anchor = match at {
            Some(at) if self.magnetic_edges && s.selection.mode() == Mode::Rectangle => {
                Some(self.snap_start_corner(at))
            }
            _ => None,
        };
        let Some(s) = &mut self.session else {
            return false;
        };
        s.selection.release_zone(anchor)
    }

    /// When the hint about the wheel is due, if the pointer rests till then: while it has
    /// shown fewer than [`ZONES_HINT_TIMES`] times and not yet in this capture, a zone of a
    /// chain with more than one level is lit, no button is held and no other hint shows;
    /// [`ZONES_HINT_REST`] after the pointer came to rest.
    pub(super) fn zones_hint_due(&self) -> Option<Instant> {
        let s = self.session.as_ref()?;
        if self.zones_hint_shown >= ZONES_HINT_TIMES
            || s.zones.hint_shown
            || s.hint.is_some()
            || s.press.is_some()
            || s.zones.chain.len() < 2
            || s.selection.zone().is_none()
        {
            return None;
        }
        s.zones.rest.map(|(_, since)| since + ZONES_HINT_REST)
    }

    /// The hint about the wheel shows beside the resting pointer, once in this capture; its
    /// count goes up by one, for Core to write.
    pub(super) fn show_zones_hint(&mut self) {
        let Some(s) = &mut self.session else { return };
        let Some((p, _)) = s.zones.rest else { return };
        s.zones.hint_shown = true;
        self.zones_hint_shown = self.zones_hint_shown.saturating_add(1);
        self.zones_hint_changed = Some(self.zones_hint_shown);
        self.show_hint(ZONES_HINT.into(), p, HINT_SHOWS);
    }

    /// The wheel stepped a level: the hint about it is done with for good (its count
    /// becomes [`ZONES_HINT_TIMES`], for Core to write), and the breadcrumb of the chain
    /// under the pointer shows beside it, in the hint's place, for [`CRUMB_SHOWS`].
    fn show_crumbs(&mut self, picked: Option<Zone>) {
        if self.zones_hint_shown < ZONES_HINT_TIMES {
            self.zones_hint_shown = ZONES_HINT_TIMES;
            self.zones_hint_changed = Some(ZONES_HINT_TIMES);
        }
        let Some(s) = &mut self.session else { return };
        let (Some(picked), Some(p)) = (picked, s.last_pointer) else {
            return;
        };
        let Some(at) = s.zones.chain.iter().position(|z| *z == picked) else {
            return;
        };
        let (text, bold) = breadcrumb(&s.zones.chain, at);
        self.show_hint_runs(Cow::Owned(text), Some(bold), p, CRUMB_SHOWS);
    }

    /// The zone the pointer at `p` lights, or none: the smallest of the chain under it, or
    /// the wheel's level. Nothing over the bars, with the menu open or with Ctrl held, and
    /// then the wheel's level starts over.
    fn zone_at(&mut self, p: Point) -> Option<Rect> {
        let s = self.session.as_ref()?;
        let shows =
            self.zones_on(s) && !s.bar.menu_open() && !over_controls(s, p) && !self.ctrl_by_hand(s);
        let s = self.session.as_mut()?;
        if !shows {
            s.zones.level.reset();
            s.zones.chain.clear();
            return None;
        }
        let src = self.zone_source.as_mut()?;
        let own = &self.windows;
        let parts = self.rectangle_zones == RectangleZones::Parts;
        if s.selection.windows().is_empty() && src.windows().is_none() {
            src.request_windows();
        }
        let list = if s.selection.windows().is_empty() {
            src.windows().unwrap_or(&[])
        } else {
            s.selection.windows()
        };
        // Front to back; the overlay's own windows and the shell's desktop cover every
        // monitor and are never zones (bare desktop lights nothing).
        let hit = list
            .iter()
            .find(|w| {
                w.bounds.contains(p)
                    && !own.iter().any(|o| o.hwnd.0 as usize as u64 == w.id)
                    && !src.is_desktop(w.id)
            })
            .map(|w| (w.id, w.bounds));
        s.zones.window = hit.map(|(id, _)| id);
        let Some((id, bounds)) = hit else {
            s.zones.chain.clear();
            return None;
        };
        src.request(id, bounds, parts);
        match src.get(id) {
            Some(tree) => tree.chain_into(p, &mut s.zones.chain),
            None => {
                s.zones.chain.clear();
                s.zones.chain.push(Zone {
                    rect: bounds,
                    kind: snip_geometry::ZoneKind::Window,
                    depth: 0,
                    control: 0,
                });
            }
        }
        s.zones.level.pick(&s.zones.chain).map(|z| z.rect)
    }

    /// Tests the hover again where the pointer last was (a tree came in, Ctrl went down or
    /// up), and paints when that changed what shows.
    pub(super) fn refresh_zone(&mut self) {
        let Some(p) = self.session.as_ref().and_then(|s| s.last_pointer) else {
            return;
        };
        if self.hover_zone(p) {
            self.redraw();
        }
    }

    /// A press went down at `p` on the selection: a lit zone is held for a click.
    pub(super) fn press_zone(&mut self, p: Point) {
        if let Some(s) = &mut self.session {
            s.zones.press_at = s.selection.zone().is_some().then_some(p);
        }
    }

    /// The wheel (`delta` in Windows' wheel units, up positive) with no button held over a
    /// lit zone: one level larger per notch up, smaller down. False when no zone is lit
    /// (the wheel is not the overlay's then).
    pub(super) fn zone_wheel(&mut self, delta: i32) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if s.press.is_some() || s.selection.zone().is_none() || s.zones.chain.is_empty() {
            return false;
        }
        // A smooth wheel reports parts of a notch: they add up, and a turn back starts over.
        if (s.zones.wheel_part > 0) != (delta > 0) {
            s.zones.wheel_part = 0;
        }
        s.zones.wheel_part += delta;
        let notches = s.zones.wheel_part / NOTCH;
        if notches == 0 {
            return true;
        }
        s.zones.wheel_part -= notches * NOTCH;
        let picked = s.zones.level.wheel(&s.zones.chain, notches);
        if s.selection.set_zone(picked.map(|z| z.rect)) {
            self.redraw();
        }
        self.show_crumbs(picked);
        true
    }

    /// Magnetic edges: the zones of the window under the pointer join the snap targets
    /// (after the session's window rectangles), taken again only when that window or its
    /// tree changed, so a hover frame allocates nothing once the targets' room has grown.
    pub(super) fn zones_to_snap(&mut self) {
        if !self.magnetic_edges {
            return;
        }
        let Some(s) = &mut self.session else { return };
        let Some(src) = &self.zone_source else { return };
        let Some(id) = s.zones.window else { return };
        let Some(tree) = src.get(id) else { return };
        if s.zones.snap_from == Some((id, tree.len())) {
            return;
        }
        s.zones.snap_from = Some((id, tree.len()));
        s.magnetic
            .set_zone_rects(tree.zones().skip(1).map(|z| z.rect));
    }
}
