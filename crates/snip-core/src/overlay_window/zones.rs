//! Zones in Rectangle mode: before any press, the window, child window or part under the
//! pointer is lit in Window mode's highlight look ([`Selection::set_zone`]); a click takes
//! it (the press may slip [`CLICK_SLOP_DIP`]), a drag past that draws a rectangle as
//! without it, the wheel steps one level larger or smaller. The zones come from a
//! [`ZoneProvider`] whose workers gather them off this thread; a hover only hit tests what
//! it has.
//!
//! Each wheel step shows the chain under the pointer as a breadcrumb beside it ("Window ›
//! Pane › List", the picked level semibold) for [`CRUMB_SHOWS`]; the first
//! [`ZONES_HINT_TIMES`] times a zone with levels rests [`ZONES_HINT_REST`], "Scroll to pick
//! a larger or smaller part" shows instead, never again once the wheel has stepped. Both are
//! the overlay's hint ([`State::show_hint`]): WinUI's ToolTip look and fade, one at a time,
//! gone on a press or a key, and they fade out where no zone is lit (over the bars, with
//! Ctrl, on bare desktop).
//!
//! With `[screenshots] zones_light = "settled"` (the default) a zone lights only once the
//! pointer settles, by the lens's own measure ([`Pace`]): under
//! [`super::loupe::SLOW_DIP_S`] for [`super::loupe::DWELL`], or
//! [`super::loupe::REST_DWELL`] with no move. Travelling lights nothing; a zone lit stays
//! while the pointer is in it, and goes once it leaves, until the pointer settles again.
//! A press before anything is lit takes the zone under it on a click when the selection
//! then stands (Quick markup), unseen; a drag never shows one. `"always"` lights the zone
//! under every move.
//!
//! Space mutes zones for the rest of the capture (the lit one leaves with its usual fade),
//! and Space again brings them back, lit where the pointer has settled; not remembered.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use snip_capture::{Wake, ZoneSource};
use snip_geometry::{
    MIN_DRAG_PX, Mode, OccludeScratch, Point, Rect, WindowInfo, Zone, ZoneKind, ZoneLevel,
    ZoneScale, ZoneTree, occlude_rect_at, occlude_rects, zone_large_enough,
};
use snip_settings::{MagnifierMode, RectangleZones, ZonesLight};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use super::loupe::Pace;
use super::{HINT_SHOWS, Press, Session, State, over_controls};

/// Posted to the first window by a zone worker: something new came in
/// ([`State::take_zones`]).
pub(super) const WM_OVERLAY_ZONES: u32 = WM_APP + 0x47;

/// One notch of a wheel (Windows' `WHEEL_DELTA`).
const NOTCH: i32 = 120;

/// How far a press on a zone may slip on either axis and still click it, in DIPs: a lit
/// zone that ignored a click that slipped 2 DIP read as broken. A plain drag still starts
/// at [`MIN_DRAG_PX`].
pub(super) const CLICK_SLOP_DIP: u32 = 4;

/// [`CLICK_SLOP_DIP`] in pixels on a monitor at `scale_percent`, rounded, never under
/// [`MIN_DRAG_PX`].
pub(super) fn click_slop_px(scale_percent: u32) -> u32 {
    ((CLICK_SLOP_DIP * scale_percent + 50) / 100).max(MIN_DRAG_PX.unsigned_abs())
}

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
    /// Core is idle: what the last session gathered may go.
    fn trim_idle(&mut self) {}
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
    fn trim_idle(&mut self) {
        ZoneSource::trim_idle(self);
    }
}

/// Cached occlusion result for one `(window_id, monitor_clipped_zone_rect, is_window)`.
#[derive(Debug, Clone, Copy)]
enum OccludeEntry {
    /// Exact maximal uncovered rectangles (sorted largest first) stored in
    /// `ZoneHover::occlude_rects[start..start + len]`.
    Rects { start: u32, len: u16 },
    /// Too many overlapping fragments to cache; recomputed at the pointer.
    Complex,
}

/// A session's zone hover.
#[derive(Debug, Default)]
pub(super) struct ZoneHover {
    /// The provider's session began (after the first frame): hovers may ask it.
    began: bool,
    /// The occluded, collapsed chain under the pointer at the last hit test, largest first;
    /// kept so a hover frame allocates nothing.
    chain: Vec<Zone>,
    /// Unoccluded chain scratch buffer from the tree, reused per hit test.
    raw_chain: Vec<Zone>,
    /// Bounds of the windows above `occluders_for` in Z order that overlap it, reused.
    occluders: Vec<Rect>,
    /// Which `(window_index, window_id, window_bounds)` `occluders` was collected for.
    occluders_for: Option<(usize, u64, Rect)>,
    /// Scratch buffers for rectangle subtraction, reused across hover frames.
    occlude_scratch: OccludeScratch,
    /// Scratch output for one `occlude_rects` call, reused across hover frames.
    occlude_tmp: Vec<Rect>,
    /// Cached occlusion results per `(window_id, clipped_zone_rect, is_window)`: they depend only on
    /// the windows above, so they hold until the window list changes (cleared also when a
    /// worker delivers, which bounds their number).
    occlude_cache: HashMap<(u64, Rect, bool), OccludeEntry>,
    /// Flat arena of cached maximal uncovered rectangles referenced by `occlude_cache`.
    occlude_rects: Vec<Rect>,
    /// `(ptr, len)` of the window list the occlusion cache was built against.
    cache_list_key: Option<(usize, usize)>,
    /// The level the wheel stepped to.
    level: ZoneLevel,
    /// Where the press that holds a lit zone went down (the pointer itself, never snapped).
    press_at: Option<Point>,
    /// How far that press may slip and still click, in pixels ([`click_slop_px`]).
    slop: u32,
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
    /// The pointer's pace with no button held, for [`ZonesLight::Settled`]: a zone lights
    /// only while it reads settled.
    pace: Pace,
    /// A press with nothing lit, where a click leaves a standing selection: the zone under
    /// it, never shown; a release before the press is a drag takes it.
    unseen: Option<Rect>,
    /// Space muted zones for this capture ([`State::toggle_zones_mute`]).
    muted: bool,
    /// Where the pointer was as the overlay opened, until it first leaves it: with
    /// [`ZonesLight::Settled`] nothing lights before that. `None` once it has moved (or
    /// when not known).
    opened_at: Option<Point>,
}

/// Room made at the session's start in [`ZoneHover`]'s buffers: levels of a chain, windows
/// above the hit one, cached occlusion results and their rectangles. Past it they grow, once.
const CHAIN_ROOM: usize = 32;
const OCCLUDERS_ROOM: usize = 64;
const OCCLUDE_CACHE_ROOM: usize = 128;

impl ZoneHover {
    /// A session's hover, the pointer at `at` as the overlay opens.
    pub(super) fn opened(at: Option<Point>) -> ZoneHover {
        ZoneHover {
            opened_at: at,
            ..ZoneHover::default()
        }
    }

    /// Makes room in the hover's buffers once, as the session begins (after the first
    /// frame), so the first hover frames allocate nothing either.
    fn reserve(&mut self) {
        self.chain.reserve(CHAIN_ROOM);
        self.raw_chain.reserve(CHAIN_ROOM);
        self.occluders.reserve(OCCLUDERS_ROOM);
        self.occlude_tmp.reserve(CHAIN_ROOM);
        self.occlude_cache.reserve(OCCLUDE_CACHE_ROOM);
        self.occlude_rects.reserve(OCCLUDE_CACHE_ROOM);
        self.occlude_scratch.reserve();
        self.pace.reserve();
    }

    /// Clears cached occlusion results while keeping allocated capacity for the session.
    fn invalidate_occlude_cache(&mut self) {
        self.occluders_for = None;
        self.occlude_cache.clear();
        self.occlude_rects.clear();
        self.cache_list_key = None;
    }

    /// Trims `zone_rect` against `self.occluders` (windows above `window_id` in Z order),
    /// reusing the cache keyed by `(window_id, zone_rect, is_window)` and picking the
    /// largest uncovered rectangle that contains `p`. The top-level window's level
    /// (`is_window`) is never dropped for being mostly covered, only where `p` is covered;
    /// child windows and parts go when less than a third of them stays visible.
    fn occlude_zone(
        &mut self,
        window_id: u64,
        zone_rect: Rect,
        is_window: bool,
        p: Point,
    ) -> Option<Rect> {
        if self.occluders.is_empty() {
            return zone_rect.contains(p).then_some(zone_rect);
        }
        let key = (window_id, zone_rect, is_window);
        let entry = if let Some(&entry) = self.occlude_cache.get(&key) {
            entry
        } else {
            let exact = occlude_rects(
                zone_rect,
                &self.occluders,
                is_window,
                &mut self.occlude_scratch,
                &mut self.occlude_tmp,
            );
            let entry = if exact {
                match (
                    u32::try_from(self.occlude_rects.len()).ok(),
                    u16::try_from(self.occlude_tmp.len()).ok(),
                ) {
                    (Some(start), Some(len)) => {
                        self.occlude_rects.extend_from_slice(&self.occlude_tmp);
                        OccludeEntry::Rects { start, len }
                    }
                    _ => OccludeEntry::Complex,
                }
            } else {
                OccludeEntry::Complex
            };
            self.occlude_cache.insert(key, entry);
            entry
        };
        match entry {
            OccludeEntry::Rects { start, len } => {
                let s = start as usize;
                let e = s + usize::from(len);
                self.occlude_rects[s..e]
                    .iter()
                    .copied()
                    .find(|r| r.contains(p))
            }
            OccludeEntry::Complex => occlude_rect_at(
                zone_rect,
                p,
                &self.occluders,
                is_window,
                &mut self.occlude_scratch,
            ),
        }
    }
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
    /// is there, Rectangle mode on the Snip or Record side with nothing selected, and Space
    /// has not muted them.
    pub(super) fn zones_on(&self, s: &Session) -> bool {
        !s.zones.muted && self.zones_allowed(s)
    }

    /// [`State::zones_on`], muted or not.
    fn zones_allowed(&self, s: &Session) -> bool {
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
        s.zones.reserve();
        s.zones.invalidate_occlude_cache();
        if s.selection.windows().is_empty() {
            src.request_windows();
        }
        self.zones_came();
    }

    /// Space with no control focused and no menu open: where zones may show, mutes them for
    /// the rest of this capture (the lit zone leaves with its usual fade, the breadcrumb
    /// and the hint with it), or brings them back (lit at once where the pointer has
    /// settled). True when it did either.
    pub(super) fn toggle_zones_mute(&mut self) -> bool {
        let Some(s) = &self.session else { return false };
        if s.press.is_some() || !self.zones_allowed(s) {
            return false;
        }
        let Some(s) = &mut self.session else {
            return false;
        };
        s.zones.muted = !s.zones.muted;
        self.refresh_zone();
        true
    }

    /// The session ends: the provider drops what it gathered.
    pub(super) fn end_zones(&mut self, s: &mut Session) {
        if s.zones.began
            && let Some(src) = &mut self.zone_source
        {
            src.end_session();
        }
        s.zones.began = false;
        s.zones.invalidate_occlude_cache();
    }

    /// A worker finished something ([`WM_OVERLAY_ZONES`]): the hover is tested again
    /// ([`State::zones_came`]).
    pub(super) fn take_zones(&mut self) {
        let changed = self.zone_source.as_mut().is_some_and(|src| src.poll());
        if changed {
            if let Some(s) = &mut self.session {
                s.zones.invalidate_occlude_cache();
            }
            self.zones_came();
        }
    }

    /// Zones came in, the provider's or the window list: with [`ZonesLight::Settled`],
    /// nothing changes under a lit zone (its chain stays too; the next move picks with what
    /// came in), and only a pointer that has settled gets its first light by them. With
    /// [`ZonesLight::Always`], the hover is tested again.
    fn zones_came(&mut self) {
        let lit = self
            .session
            .as_ref()
            .is_some_and(|s| s.selection.zone().is_some());
        if self.zones_light == ZonesLight::Settled && lit {
            return;
        }
        self.refresh_zone();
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
        self.hover_zone_at(p, Instant::now())
    }

    /// [`State::hover_zone`] with no button held, the move at `now`.
    pub(super) fn hover_zone_at(&mut self, p: Point, now: Instant) -> bool {
        if self.zones_light == ZonesLight::Always {
            let zone = self.zone_at(p);
            return self.light_zone(zone, p, now);
        }
        // Settled: where zones may not show at all (another mode, a selection standing,
        // muted, or before the provider's session, which makes room for the pace) the move
        // costs nothing more than in `Always`. Otherwise the pace takes it, and a zone
        // lights only while it reads settled.
        if !self.session.as_ref().is_some_and(|s| self.zones_on(s)) {
            return self.light_zone(None, p, now);
        }
        let scale = self.layout.nearest(p).scale_percent;
        let Some(s) = &mut self.session else {
            return false;
        };
        // Nothing lights before the pointer's first move in the capture (a move message at
        // the place it opened at is none).
        if let Some(at) = s.zones.opened_at {
            if at == p {
                return false;
            }
            s.zones.opened_at = None;
        }
        s.zones.pace.sample(p, scale, now);
        let settled = s.zones.pace.shown();
        let zone = self.settled_zone(p, settled);
        let changed = self.light_zone(zone, p, now);
        if !settled {
            self.arm_lens_timer(now);
        }
        changed
    }

    /// The zone the pointer at `p` lights with [`ZonesLight::Settled`]: when `settled`, the
    /// one under it as [`State::zone_at`] finds it; otherwise nothing new, only the zone
    /// already lit while the pointer is still in it (the window under the pointer is still
    /// hit, so its zones are asked for before it settles there).
    fn settled_zone(&mut self, p: Point, settled: bool) -> Option<Rect> {
        if settled {
            return self.zone_at(p);
        }
        self.zone_hit(p)?;
        let s = self.session.as_ref()?;
        s.selection.zone().filter(|z| z.contains(p))
    }

    /// Lights `zone` (or none) for the pointer at `p` at `now`; true when that changed what
    /// shows. The wheel's hint follows the rest; the breadcrumb goes where nothing is lit.
    fn light_zone(&mut self, zone: Option<Rect>, p: Point, now: Instant) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if s.zones.rest.is_none_or(|(at, _)| at != p) {
            s.zones.rest = Some((p, now));
        }
        let changed = s.selection.set_zone(zone);
        if zone.is_none() && zones_hint_shows(s) {
            self.end_hint(true);
        }
        if self.zones_hint_due().is_some() {
            self.arm_lens_timer(now);
        }
        changed
    }

    /// A press that holds a lit zone, with the pointer at `p`: once `p` is the press's slop
    /// ([`CLICK_SLOP_DIP`]) from where it went down on either axis, it is a drag. The zone
    /// goes, and the drag starts where a press with no zone lit would have: with magnetic
    /// edges, from the snapped start corner. True when the zone went. Every way the pointer
    /// reaches the selection during a press (a move, a frame's catch-up, the release, a
    /// lost release) passes here first. An unseen zone ([`State::press_zone`]) is let go
    /// the same way, quietly.
    pub(super) fn let_go_zone(&mut self, p: Point) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if s.press != Some(Press::Selection) {
            return false;
        }
        let at = s.zones.press_at;
        let slop = s.zones.slop.max(MIN_DRAG_PX.unsigned_abs());
        let far = at.is_none_or(|at| at.x.abs_diff(p.x) >= slop || at.y.abs_diff(p.y) >= slop);
        // An unseen zone is let go as quietly as it was taken: nothing showed.
        if s.zones.unseen.is_some() {
            if far {
                s.zones.unseen = None;
                s.zones.press_at = None;
            }
            return false;
        }
        if s.selection.zone().is_none() || !far {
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

    /// When a zone lights under a pointer that has come to rest, if it rests till then
    /// ([`ZonesLight::Settled`]): the pace's dwell, while zones may show, no button is held
    /// and the pace does not read settled yet.
    pub(super) fn zones_light_due(&self) -> Option<Instant> {
        if self.zones_light != ZonesLight::Settled {
            return None;
        }
        let s = self.session.as_ref()?;
        if s.press.is_some() || !self.zones_on(s) {
            return None;
        }
        s.zones.pace.due()
    }

    /// The lens's timer at `now` found the zones' dwell due: once the pace reads settled,
    /// the zone under the resting pointer lights.
    pub(super) fn settle_zone(&mut self, now: Instant) {
        let Some(s) = &mut self.session else { return };
        let Some((p, _)) = s.zones.rest else { return };
        if !s.zones.pace.tick(now) {
            return;
        }
        let zone = self.zone_at(p);
        self.light_zone(zone, p, now);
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

    /// The window under the pointer at `p` that may light a zone, as `(index in the list,
    /// id, bounds)`, or none: nothing over the bars, with the menu open or with Ctrl held
    /// (then the wheel's level starts over), on bare desktop or over the overlay's own
    /// windows. When the hit window changes, the windows above it that cover it are taken
    /// again ([`ZoneHover::occluders`]) and its zones are asked for; a move within the
    /// same window does neither.
    fn zone_hit(&mut self, p: Point) -> Option<(usize, u64, Rect)> {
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
        let list_key = (list.as_ptr() as usize, list.len());
        if s.zones.cache_list_key != Some(list_key) {
            s.zones.invalidate_occlude_cache();
            s.zones.cache_list_key = Some(list_key);
        }
        // Front to back; the overlay's own windows and the shell's desktop cover every
        // monitor and are never zones (bare desktop lights nothing).
        let hit = list
            .iter()
            .enumerate()
            .find(|(_, w)| {
                w.bounds.contains(p)
                    && !own.iter().any(|o| o.hwnd.0 as usize as u64 == w.id)
                    && !src.is_desktop(w.id)
            })
            .map(|(idx, w)| (idx, w.id, w.bounds));
        s.zones.window = hit.map(|(_, id, _)| id);
        let Some((win_idx, id, bounds)) = hit else {
            s.zones.chain.clear();
            return None;
        };
        // The windows above the hit one that overlap it trim its zones; taken again only
        // when the hit window (or the list) changed, and its zones are asked for then (a
        // request again for the same window and frame changes nothing).
        if s.zones.occluders_for != Some((win_idx, id, bounds)) {
            s.zones.occluders.clear();
            s.zones.occluders.extend(
                list[..win_idx]
                    .iter()
                    .filter(|w| {
                        w.bounds.intersect(&bounds).is_some()
                            && !own.iter().any(|o| o.hwnd.0 as usize as u64 == w.id)
                            && !src.is_desktop(w.id)
                    })
                    .map(|w| w.bounds),
            );
            s.zones.occluders_for = Some((win_idx, id, bounds));
            // "Windows only" asks for no tree: the top-level window is the one level.
            if parts {
                src.request(id, bounds, true);
            }
        }
        Some((win_idx, id, bounds))
    }

    /// The zone the pointer at `p` lights, or none: the default level of the chain under it
    /// ([`ZoneLevel::build`]), or the wheel's level, in the window [`State::zone_hit`]
    /// finds. "Windows only" lights the top-level window alone.
    fn zone_at(&mut self, p: Point) -> Option<Rect> {
        let (_, id, bounds) = self.zone_hit(p)?;
        let monitor = self
            .layout
            .monitor_at(p)
            .map(|m| (m.bounds, m.scale_percent));
        let parts = self.rectangle_zones == RectangleZones::Parts;
        let s = self.session.as_mut()?;
        let src = self.zone_source.as_ref()?;
        match src.get(id).filter(|_| parts) {
            Some(tree) => tree.chain_into(p, &mut s.zones.raw_chain),
            None => {
                s.zones.raw_chain.clear();
                s.zones.raw_chain.push(Zone {
                    rect: bounds,
                    kind: ZoneKind::Window,
                    depth: 0,
                    control: 0,
                });
            }
        }
        // Child windows and parts are clipped to the monitor under the pointer (the window
        // keeps its frame, as in Window mode), then every level is trimmed by the windows
        // above; a child or part that is too small, mostly covered or covered at the pointer
        // goes, while the window's level stays wherever the pointer is on a visible part.
        s.zones.chain.clear();
        for i in 0..s.zones.raw_chain.len() {
            let zone = s.zones.raw_chain[i];
            let rect = if zone.kind == ZoneKind::Window {
                zone.rect
            } else {
                let Some(r) = monitor.map_or(Some(zone.rect), |(m, _)| zone.rect.intersect(&m))
                else {
                    continue;
                };
                if !zone_large_enough(&r) {
                    continue;
                }
                r
            };
            let is_window = zone.kind == ZoneKind::Window;
            if let Some(rect) = s.zones.occlude_zone(id, rect, is_window, p) {
                s.zones.chain.push(Zone { rect, ..zone });
            }
        }
        let scale = ZoneScale::new(monitor.map_or(100, |(_, scale)| scale));
        s.zones
            .level
            .build(&mut s.zones.chain, scale)
            .map(|z| z.rect)
    }

    /// Tests the hover again where the pointer last was, with no move (zones came in,
    /// Ctrl went down or up), and paints when that changed what shows. With
    /// [`ZonesLight::Settled`] the pace takes no sample: a zone lights only where the
    /// pointer has settled since it moved, and one that may not show goes.
    pub(super) fn refresh_zone(&mut self) {
        let Some(s) = &self.session else { return };
        let Some(p) = s.last_pointer else { return };
        let changed = if self.zones_light == ZonesLight::Always || s.press.is_some() {
            self.hover_zone(p)
        } else {
            let settled = s.zones.opened_at.is_none() && s.zones.pace.shown();
            let zone = self.settled_zone(p, settled);
            self.light_zone(zone, p, Instant::now())
        };
        if changed {
            self.redraw();
        }
    }

    /// A press went down at `p` on the selection: a lit zone is held for a click. With
    /// [`ZonesLight::Settled`] and nothing lit yet, where a click leaves a standing
    /// selection (Quick markup), the zone under the press is remembered unseen for the
    /// click instead ([`State::take_unseen_zone`]); otherwise the press is a plain one.
    pub(super) fn press_zone(&mut self, p: Point) {
        let slop = click_slop_px(self.layout.nearest(p).scale_percent);
        let Some(s) = &mut self.session else { return };
        s.zones.unseen = None;
        s.zones.slop = slop;
        s.selection.set_zone_slop(slop);
        let lit = s.selection.zone().is_some();
        let unseen = !lit && self.zones_light == ZonesLight::Settled && s.keeps_selection();
        let zone = if unseen { self.zone_at(p) } else { None };
        let Some(s) = &mut self.session else { return };
        s.zones.unseen = zone;
        s.zones.press_at = (lit || zone.is_some()).then_some(p);
    }

    /// The release of a press that remembered an unseen zone, not let go since: the
    /// selection takes it as a click on a lit zone ([`Selection::hold_zone`]).
    pub(super) fn take_unseen_zone(&mut self) {
        let Some(s) = &mut self.session else { return };
        let Some(zone) = s.zones.unseen.take() else {
            return;
        };
        s.zones.press_at = None;
        if s.press == Some(Press::Selection) {
            s.selection.hold_zone(zone);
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
