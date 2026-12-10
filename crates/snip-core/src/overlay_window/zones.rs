//! Zones in Rectangle mode: before any press, the window, child window or part under the
//! pointer is lit in Window mode's highlight look ([`Selection::set_zone`]); a click takes
//! it, a drag past [`MIN_DRAG_PX`] draws a rectangle as without it, the wheel steps one
//! level larger or smaller. The zones come from a [`ZoneProvider`] whose workers gather them
//! off this thread; a hover only hit tests what it has.

use std::sync::Arc;

use snip_capture::{Wake, ZoneSource};
use snip_geometry::{MIN_DRAG_PX, Mode, Point, Rect, WindowInfo, Zone, ZoneLevel, ZoneTree};
use snip_settings::{MagnifierMode, RectangleZones};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use super::{Press, Session, State, over_controls};

/// Posted to the first window by a zone worker: something new came in
/// ([`State::take_zones`]).
pub(super) const WM_OVERLAY_ZONES: u32 = WM_APP + 0x47;

/// One notch of a wheel (Windows' `WHEEL_DELTA`).
const NOTCH: i32 = 120;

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
            let Some(s) = &mut self.session else {
                return false;
            };
            let far = s.zones.press_at.is_none_or(|at| {
                at.x.abs_diff(p.x) >= MIN_DRAG_PX.unsigned_abs()
                    || at.y.abs_diff(p.y) >= MIN_DRAG_PX.unsigned_abs()
            });
            if far && s.selection.zone().is_some() {
                s.zones.press_at = None;
                return s.selection.release_zone();
            }
            return false;
        }
        if s.press.is_some() {
            return false;
        }
        let zone = self.zone_at(p);
        let Some(s) = &mut self.session else {
            return false;
        };
        s.selection.set_zone(zone)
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
        // Front to back; the overlay's own windows cover every monitor and are never zones.
        let hit = list
            .iter()
            .find(|w| w.bounds.contains(p) && !own.iter().any(|o| o.hwnd.0 as usize as u64 == w.id))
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
        let zone = s.zones.level.wheel(&s.zones.chain, notches).map(|z| z.rect);
        if s.selection.set_zone(zone) {
            self.redraw();
        }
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
