//! Zones in Rectangle mode: before any press, the window, child window or part under the
//! pointer is lit in Window mode's highlight look ([`Selection::set_zone`]); a click takes
//! it (the press may slip [`CLICK_SLOP_DIP`]), a drag past that draws a rectangle as
//! without it, the wheel steps one level larger or smaller. The zones come from a
//! [`ZoneProvider`] whose workers gather them off this thread; a hover only hit tests what
//! it has.
//!
//! Each wheel step shows the chain under the pointer as a breadcrumb pinned to the lit
//! zone's top-left corner ("Window › Panel › List | 420 × 300", the picked level bold, the
//! size in the accent, gliding with the zone line's spring) for [`CRUMB_SHOWS`]; the first
//! [`ZONES_HINT_TIMES`] times a zone with levels rests [`ZONES_HINT_REST`], "Scroll to pick
//! a larger or smaller part" shows instead, never again once the wheel has stepped. Both are
//! the overlay's hint ([`State::show_hint`]): WinUI's ToolTip look and fade, one at a time,
//! gone on a press or a key, and they fade out where no zone is lit (over the bars, with
//! Ctrl, on bare desktop).
//!
//! With `[screenshots] zones_light = "settled"` (the default) the first zone of a capture
//! lights only once the pointer settles ([`Pace`], by [`FIRST_TUNE`]); travelling there
//! lights nothing, and then warm snap takes over (below). A press before anything is lit
//! takes the zone under it on a click when the selection then stands (Quick markup),
//! unseen; a drag never shows one. `"always"` lights the zone under every move from the
//! first.
//!
//! Warm snap (with `"settled"`): that settle is for the first light, a quick
//! one ([`FIRST_TUNE`]). A zone lit makes the hover *warm*, for the rest of the capture:
//! from then on the zone under the pointer lights at every move, at any speed (follow,
//! ShareX's way), and a change from one zone to another is the zone line's flight: line and
//! light fly there in one piece on its spring, which each frame retargets from where it is
//! and how fast it goes (the paint takes what is lit once a frame), so a fast sweep reads as
//! one outline following, never a fade between. Cold again at a press, on Space and where
//! zones may not show.
//!
//! With parts, the windows the pointer may go to are asked for ahead once the window list
//! is in ([`State::prefetch_zones`]), so their parts are there when it arrives.
//!
//! Space mutes zones for the rest of the capture (the lit one leaves with its usual fade),
//! and Space again brings them back, lit where the pointer has settled; not remembered.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use snip_capture::{LumaGrid, Wake, ZoneSource};
use snip_geometry::{
    MIN_DRAG_PX, Mode, OccludeScratch, Point, Rect, WindowInfo, Zone, ZoneKind, ZoneLevel,
    ZoneScale, ZoneTree, occlude_rect_at, occlude_rects, zone_large_enough,
};
use snip_render::Crumb;
use snip_settings::{MagnifierMode, RectangleZones, ZonesLight};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SetTimer, WM_APP};

use super::loupe::{Pace, PaceTune};
use super::{Activation, HINT_SHOWS, MagneticPixels, Press, Session, State, over_controls};

/// Posted to the first window by a zone worker: something new came in
/// ([`State::take_zones`]).
pub(super) const WM_OVERLAY_ZONES: u32 = WM_APP + 0x47;

/// Only armed while waiting for the frozen picture of a sparse window.
pub(super) const PANEL_TIMER: usize = 0x534E_504E;

impl Session {
    /// Window mode can request cards before the provider starts. Both workers
    /// post to the same loop and only this session can consume their wakes.
    pub(super) fn zone_wake(&mut self, hwnd: isize, test_mode: bool) -> Wake {
        if let Some(wake) = &self.magnetic.pixel_wake {
            return wake.clone();
        }
        let session = self.session_id as usize;
        let failed = self.zone_log.wake_failed.clone();
        let wake: Wake = Arc::new(move || {
            if test_mode {
                return;
            }
            // SAFETY: posting to a window of this process is allowed from any thread; to a
            // window destroyed since, the call fails harmlessly.
            if unsafe {
                PostMessageW(
                    Some(HWND(hwnd as *mut core::ffi::c_void)),
                    WM_OVERLAY_ZONES,
                    WPARAM(session),
                    LPARAM(0),
                )
            }
            .is_err()
            {
                failed.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });
        if let MagneticPixels::Reading(read) = &mut self.magnetic.pixels {
            read.wake_with(wake.clone());
        }
        self.magnetic.pixel_wake = Some(wake.clone());
        wake
    }
}

pub(super) fn poll_later(hwnd: HWND) {
    // SAFETY: our own window, no callback. A failed timer leaves native zones intact.
    unsafe { SetTimer(Some(hwnd), PANEL_TIMER, 10, None) };
}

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

/// Warm: under this path speed the pointer has landed, in DIPs a second: 4.8 DIP a report
/// of a 125 Hz mouse. A hand coming onto a target is under it for the last stretch of its
/// move; one still on its way is well over.
pub(super) const WARM_SLOW_DIP_S: f32 = 600.0;
/// Warm: with no report for this long the pointer has landed (5 reports of a 125 Hz mouse).
pub(super) const WARM_REST: Duration = Duration::from_millis(40);
/// The pace's measure while warm (which then follows the pointer): no dwell.
const WARM_TUNE: PaceTune = PaceTune {
    slow_dip_s: WARM_SLOW_DIP_S,
    dwell: Duration::ZERO,
    rest: WARM_REST,
    fast_dip_s: super::loupe::FAST_DIP_S,
};
/// The first light's measure: settled under 400 DIP/s (3.2 DIP a report of a
/// 125 Hz mouse, where a hand decelerating onto a target spends its last 100 ms or more,
/// and a hand on its way between windows is far over) for 40 ms, or 50 ms with no report
/// (still over 2 of the pace's 24 ms pauses, so a hitch in a sweep is no stop); ended over
/// 1200 DIP/s, the lens's 3 to 1 between the two speeds. A move and stop lights about
/// 50 to 70 ms after the slowing, against 130 to 140 with the lens's measure; the opening
/// stays calm, as nothing lights before the pointer's first move nor while it sweeps.
pub(super) const FIRST_TUNE: PaceTune = PaceTune {
    slow_dip_s: 400.0,
    dwell: Duration::from_millis(40),
    rest: Duration::from_millis(50),
    fast_dip_s: 1200.0,
};
/// Warm: how long a step up from the lit zone to one that holds it (its parent, or a
/// level further out) is held back while the pointer travels. Between two parts lies their
/// parent's own space (a gap wider than the 12 DIP that still picks a part, a heading, a
/// row that is no zone): a sweep across it lit the whole parent for a frame or two, and
/// the line flew out to it and back. In the real-use log of 2026-12-12, of 131 steps up
/// that went back down into the parent's contents the parent stayed lit under 70 ms in
/// 80 and between 70 and 80 ms in none; the 51 longer ones spread evenly up to seconds
/// (the pointer rested there). 80 ms is that gap: 10 reports of a 125 Hz mouse.
///
/// Only that step is held, and only while the pace reads travelling: a slow move or a
/// rest lights the parent in the same move, and a step down or sideways (another part,
/// another window, nothing) always lights at once.
pub(super) const STEP_UP_HOLD: Duration = Duration::from_millis(80);
/// With [`ZonesLight::Settled`]: when the window level lit while its parts were still on
/// their way, parts that come within this time of that light may light the part under the
/// resting pointer, once ([`State::late_parts`]). Later, nothing changes under a resting
/// pointer: the outline has been read by then.
pub(super) const LATE_PARTS: Duration = Duration::from_millis(250);
/// A lone native pane can arrive just ahead of the actual control. While
/// the window is already lit, give that read three 125 Hz reports to finish.
const NATIVE_GRACE: Duration = Duration::from_millis(24);
/// At most this many windows are asked for ahead, front to back.
const PREFETCH_MOST: usize = 8;
/// A window smaller than this on either side is not asked for ahead, in pixels. Under the
/// taskbar's height at 100 % (48 px; 60 px at 125 %), whose parts should be there when
/// the pointer arrives.
const PREFETCH_MIN_PX: u32 = 40;

/// Where the overlay gets its zones: [`ZoneSource`], or a stand-in in tests. Every call is
/// made on the overlay's thread and never waits for another process.
pub(crate) trait ZoneProvider {
    fn report(&self, _trigger: Instant, _now: Instant) -> Option<snip_capture::ZoneReport> {
        None
    }
    fn popup_pending_at(&self, _p: Point) -> bool {
        false
    }
    /// An overlay session starts; `wake` tells the overlay something new came in.
    fn begin_session(&mut self, wake: Wake);
    /// The session ends: everything of it goes.
    fn end_session(&mut self);
    /// The key press of a capture, before any session: the top-level windows are listed
    /// now, for the session about to begin, so one that closes as the overlay shows (a
    /// menu, a flyout, a tooltip) is among them. Never waits.
    fn windows_ahead(&mut self) {}
    /// The key press's capture opens no overlay: its list goes to no later session.
    fn drop_ahead(&mut self) {}
    /// Asks once per session for the top-level windows.
    fn request_windows(&mut self);
    /// The top-level windows, front to back, once listed.
    fn windows(&self) -> Option<&[WindowInfo]>;
    /// True when top-level window `id` is the shell's desktop, never a zone.
    fn is_desktop(&self, id: u64) -> bool;
    /// Asks for the zones of window `id` whose visible frame is `window`.
    fn request_at(&mut self, id: u64, window: Rect, p: Point) -> Option<Rect>;
    /// Asks ahead, behind every [`ZoneProvider::request`], for the parts of window `id`.
    fn prefetch(&mut self, _id: u64, _window: Rect) {}
    /// Takes in what came in; true when the overlay should hit test again.
    fn poll(&mut self) -> bool;
    /// Check for a queued reply before lighting a window or native child.
    fn poll_ready_parts(&mut self, id: u64, current: ZoneKind, p: Point) -> bool;
    /// The best tree of window `id` so far.
    fn get(&self, id: u64) -> Option<&ZoneTree>;
    fn refining_child(&self, _id: u64) -> bool {
        false
    }
    fn needs_panels(&self, _id: u64) -> bool {
        false
    }
    fn request_panels(&mut self, _id: u64, _bounds: Rect, _grid: &Arc<LumaGrid>, _above: &[Rect]) {}
    /// True while the window list's shell band windows wait for the frozen picture.
    fn needs_cards(&self) -> bool {
        false
    }
    /// Hands the frozen picture over: the shell band windows are narrowed to their cards.
    fn request_cards(&mut self, _bounds: Rect, _grid: &Arc<LumaGrid>) {}
    /// True while `p` is in a shell band window whose card is still being looked for.
    fn card_pending_at(&self, _p: Point) -> bool {
        false
    }
    /// The frozen picture cannot be read back: the shell band windows keep what they were
    /// listed with.
    fn give_up_cards(&mut self) {}
    /// Core is idle: what the last session gathered may go.
    fn trim_idle(&mut self) {}
}

impl ZoneProvider for ZoneSource {
    fn report(&self, trigger: Instant, now: Instant) -> Option<snip_capture::ZoneReport> {
        Some(ZoneSource::report(self, trigger, now))
    }
    fn popup_pending_at(&self, p: Point) -> bool {
        ZoneSource::popup_pending_at(self, p)
    }
    fn begin_session(&mut self, wake: Wake) {
        ZoneSource::begin_session(self, wake);
    }
    fn end_session(&mut self) {
        ZoneSource::end_session(self);
    }
    fn windows_ahead(&mut self) {
        ZoneSource::windows_ahead(self);
    }
    fn drop_ahead(&mut self) {
        ZoneSource::drop_ahead(self);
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
    fn request_at(&mut self, id: u64, window: Rect, p: Point) -> Option<Rect> {
        ZoneSource::request_at(self, id, window, p)
    }
    fn prefetch(&mut self, id: u64, window: Rect) {
        ZoneSource::prefetch(self, id, window);
    }
    fn poll(&mut self) -> bool {
        ZoneSource::poll(self)
    }
    fn poll_ready_parts(&mut self, id: u64, current: ZoneKind, p: Point) -> bool {
        match current {
            ZoneKind::Window => self.poll_before_window(id, p),
            ZoneKind::Child => self.pending(id) && self.poll(),
            _ => false,
        }
    }
    fn get(&self, id: u64) -> Option<&ZoneTree> {
        ZoneSource::get(self, id)
    }
    fn refining_child(&self, id: u64) -> bool {
        ZoneSource::refining_child(self, id)
    }
    fn needs_panels(&self, id: u64) -> bool {
        ZoneSource::needs_panels(self, id)
    }
    fn request_panels(&mut self, id: u64, bounds: Rect, grid: &Arc<LumaGrid>, above: &[Rect]) {
        ZoneSource::request_panels(self, id, bounds, grid, above);
    }
    fn needs_cards(&self) -> bool {
        ZoneSource::needs_cards(self)
    }
    fn request_cards(&mut self, bounds: Rect, grid: &Arc<LumaGrid>) {
        ZoneSource::request_cards(self, bounds, grid);
    }
    fn card_pending_at(&self, p: Point) -> bool {
        ZoneSource::card_pending_at(self, p)
    }
    fn give_up_cards(&mut self) {
        ZoneSource::give_up_cards(self);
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

/// Key of [`ZoneHover::occlude_cache`]: hashes in three `write_u64` calls (packing each
/// pair of `i32` edges into a `u64`) instead of six sequential tuple field hashes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OccludeKey {
    window: u64,
    rect: Rect,
    is_window: bool,
}

impl std::hash::Hash for OccludeKey {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let p0 = ((self.rect.left as u32 as u64) << 32) | (self.rect.top as u32 as u64);
        let p1 = ((self.rect.right as u32 as u64) << 32) | (self.rect.bottom as u32 as u64);
        state.write_u64(self.window ^ u64::from(self.is_window));
        state.write_u64(p0);
        state.write_u64(p1);
    }
}

/// Only used for fixed-size window and rectangle keys in one frozen snapshot.
/// The map still compares the whole key, including the window-level flag.
#[derive(Default)]
struct ZoneHasher(u64);

impl std::hash::Hasher for ZoneHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(17) ^ value).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }
}

#[derive(Clone, Copy, Debug)]
struct LateParts {
    window: Rect,
    since: Instant,
    wait: LateWait,
}

#[derive(Clone, Copy, Debug)]
enum LateWait {
    Delivery,
    /// A delivery came while travelling. Revisit it once when the pointer rests.
    Rest,
    /// The window stays lit over a provisional native child until this instant.
    Native(Instant),
}

/// A session's zone hover.
#[derive(Debug, Default)]
pub(super) struct ZoneHover {
    /// The provider's session began (after the first frame): hovers may ask it.
    began: bool,
    /// The occluded, collapsed chain under the pointer at the last hit test, largest first;
    /// kept so a hover frame allocates nothing.
    chain: Vec<Zone>,
    /// The monitor-clipped chain before subtracting covers. Popup updates
    /// reclip the selected source even if the provider now prefers a sibling.
    uncovered: Vec<Zone>,
    /// End of the pointer walk when a gap was bridged.
    uncovered_at: Point,
    /// Bounds of the windows above `occluders_for` in Z order that overlap it, reused.
    occluders: Vec<Rect>,
    /// Which `(window_index, window_id, window_bounds)` `occluders` was collected for.
    occluders_for: Option<(usize, u64, Rect)>,
    /// What `occluders` was collected for before a worker delivered ([`ZoneHover::delivered`]):
    /// the hit test then collects them again, and the cached occlusion stays only for that
    /// window found again with the same windows above it.
    recheck: Option<(usize, u64, Rect)>,
    /// Ask for browser controls on leaving the loaded page's interior.
    page: Option<Rect>,
    /// Scratch buffers for rectangle subtraction, reused across hover frames.
    occlude_scratch: OccludeScratch,
    /// Scratch output for one `occlude_rects` call, reused across hover frames.
    occlude_tmp: Vec<Rect>,
    /// Cached occlusion results per `(window_id, clipped_zone_rect, is_window)`: they depend only on
    /// the windows above, so they hold until the window list changes. A worker's delivery
    /// keeps only the hovered window's, and only while the windows above it stay the same,
    /// which bounds their number.
    occlude_cache: HashMap<OccludeKey, OccludeEntry, std::hash::BuildHasherDefault<ZoneHasher>>,
    /// Flat arena of cached maximal uncovered rectangles referenced by `occlude_cache`.
    occlude_rects: Vec<Rect>,
    /// `(ptr, len)` of the window list the occlusion cache was built against.
    cache_list_key: Option<(usize, usize)>,
    /// The level the wheel stepped to.
    level: ZoneLevel,
    /// Ctrl froze the last painted zone here. A real move resumes manual placement.
    pub(super) ctrl_at: Option<Point>,
    /// Where the press that holds a lit zone went down (the pointer itself, never snapped).
    press_at: Option<Point>,
    /// How far that press may slip and still click, in pixels ([`click_slop_px`]).
    slop: u32,
    /// Parts of a wheel notch not yet a step.
    wheel_part: i32,
    /// A wheel choice (including a partial or clamped notch), or the native
    /// pane kept when a follow-up read supplied no matching control.
    chosen_at_rest: bool,
    /// The window under the pointer at the last hit test.
    window: Option<u64>,
    /// The window and tree revision that supplied the magnetic targets.
    snap_from: Option<(u64, u64)>,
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
    /// Warm: a zone has lit by the settle, and the hover has not cooled since
    /// ([`ZoneHover::cool`]). It then follows the pointer.
    warm: bool,
    /// The windows' parts were asked for ahead in this session ([`State::prefetch_zones`]).
    prefetched: bool,
    /// Cached level rules for the last monitor scale seen, avoiding six divisions per move.
    scale: Option<(u32, ZoneScale)>,
    /// Since when a step up from the lit zone is held back ([`STEP_UP_HOLD`]).
    step_up: Option<Instant>,
    /// The full-screen game's window the overlay opened over without the focus, for the
    /// whole session ([`ZoneHover::over_game`]): none of its parts are asked for, ahead or
    /// at the pointer, and its picture is never read for panes. 0 for none: a window id is
    /// a window handle, never 0, so a move tests it with one compare.
    game: u64,
    /// [`ZoneHover::game`] until Space lets it light, as its window alone; 0 after (or
    /// none). While set, nothing lights over it and a press there is a plain one.
    dark: u64,
    /// The window level lit with no parts known under the pointer, and when it first lit:
    /// parts coming within [`LATE_PARTS`] may light the part under the resting pointer once.
    /// Gone at any other light, a wheel step, a press or Space.
    late: Option<LateParts>,
}

/// Room made at the session's start in [`ZoneHover`]'s buffers: levels of a chain, windows
/// above the hit one, cached occlusion results and their rectangles. Past it they grow, once.
const CHAIN_ROOM: usize = 32;
const OCCLUDERS_ROOM: usize = 64;
const OCCLUDE_CACHE_ROOM: usize = 128;

impl ZoneHover {
    pub(super) fn new_targets<'a>(
        &mut self,
        id: u64,
        tree: &'a ZoneTree,
    ) -> Option<impl Iterator<Item = Rect> + 'a> {
        let key = (id, tree.revision());
        if self.snap_from == Some(key) {
            return None;
        }
        self.snap_from = Some(key);
        Some(tree.snap_targets())
    }

    /// A session's hover, the pointer at `at` as the overlay opens.
    pub(super) fn opened(at: Option<Point>) -> ZoneHover {
        ZoneHover {
            opened_at: at,
            ..ZoneHover::default()
        }
    }

    /// The overlay opened without the focus over the full-screen game whose window is
    /// `game` (its zones id), as Core's check read it at the key press: no zone lights over
    /// that window until Space, so the dim stays, nothing flashes over the whole monitor and
    /// a press there draws from its first pixel. Other windows keep their zones.
    pub(super) fn over_game(mut self, game: Option<u64>) -> ZoneHover {
        self.game = game.unwrap_or(0);
        self.dark = self.game;
        self
    }

    /// A foreground game's cursor trap was found: the moves so far were its snap-backs as
    /// much as the hand's, so the pace starts afresh at the next move.
    pub(super) fn forget_pace(&mut self) {
        self.pace.forget();
    }

    /// Makes room in the hover's buffers once, as the session begins (after the first
    /// frame), so the first hover frames allocate nothing either.
    fn reserve(&mut self) {
        self.chain.reserve(CHAIN_ROOM);
        self.occluders.reserve(OCCLUDERS_ROOM);
        self.occlude_tmp.reserve(CHAIN_ROOM);
        self.occlude_cache.reserve(OCCLUDE_CACHE_ROOM);
        self.occlude_rects.reserve(OCCLUDE_CACHE_ROOM);
        self.occlude_scratch.reserve();
        self.pace.reserve();
        if !self.warm {
            self.pace.set_tune(FIRST_TUNE);
        }
    }

    /// How many occlusion results are cached.
    #[cfg(test)]
    pub(super) fn cached(&self) -> usize {
        self.occlude_cache.len()
    }

    /// The pace of the pointer with no button held.
    #[cfg(test)]
    pub(super) fn pace(&self) -> &Pace {
        &self.pace
    }

    /// Whether the hover is warm.
    #[cfg(test)]
    pub(super) fn warm(&self) -> bool {
        self.warm
    }

    /// Warm, following the pointer at any speed.
    pub(super) fn following(&self) -> bool {
        self.warm
    }

    /// Cold again: the next light waits for the settle.
    fn cool(&mut self) {
        self.step_up = None;
        self.late = None;
        self.level.reset();
        self.wheel_part = 0;
        self.chosen_at_rest = false;
        if std::mem::take(&mut self.warm) {
            self.pace.set_tune(FIRST_TUNE);
        }
    }

    /// A zone is lit (`lit`) or none is, at `now`; `settled`: with
    /// [`ZonesLight::Settled`], where a zone lit makes the hover warm.
    fn lit_is(&mut self, lit: Option<Rect>, settled: bool) {
        if lit.is_some() && settled && !self.warm {
            self.warm = true;
            self.pace.set_tune(WARM_TUNE);
        }
    }

    /// Clears cached occlusion results while keeping allocated capacity for the session.
    fn invalidate_occlude_cache(&mut self) {
        self.occluders_for = None;
        self.recheck = None;
        self.clear_occlusion();
        self.cache_list_key = None;
    }

    /// Level rules for `percent`, cached across moves on the same monitor.
    #[inline]
    fn scale_for(&mut self, percent: u32) -> ZoneScale {
        match self.scale {
            Some((p, s)) if p == percent => s,
            _ => {
                let s = ZoneScale::new(percent);
                self.scale = Some((percent, s));
                s
            }
        }
    }

    /// Forgets every cached occlusion result.
    fn clear_occlusion(&mut self) {
        self.occlude_cache.clear();
        self.occlude_rects.clear();
    }

    /// A worker delivered: the next hit test runs in full (it asks the provider again and
    /// collects the windows above again), and [`State::zone_hit`] then keeps the cached
    /// occlusion of the window it finds only if those windows are the same as before. Two
    /// deliveries before a hit test keep the first one's window.
    fn delivered(&mut self) {
        if let Some(was) = self.occluders_for.take() {
            self.recheck = Some(was);
        }
    }

    /// A duplicate move message is no reason to replace a lit control or a wheel
    /// choice with a worker's new default. Native child windows can still gain parts.
    fn keep_at_rest(&self, p: Point, lit: Option<Rect>) -> bool {
        if !self.warm || self.step_up.is_some() || self.rest.is_none_or(|(at, _)| at != p) {
            return false;
        }
        let Some(rect) = lit else { return false };
        if self.chosen_at_rest
            || self
                .late
                .is_some_and(|late| matches!(late.wait, LateWait::Native(_)))
        {
            return true;
        }
        self.recheck.is_some()
            && (self.level.holds(rect)
                || self
                    .chain
                    .iter()
                    .any(|z| z.rect == rect && z.kind == ZoneKind::Part))
    }

    /// Collects the bounds of `above` into `occluders` for the hit window `hit`. After a
    /// delivery ([`ZoneHover::delivered`]), the cached occlusion stays for `hit` alone when
    /// it is the window collected for before with exactly the same windows above it (they
    /// alone decide its results). Anything else, a list changed in place included, clears
    /// it.
    fn collect_occluders(&mut self, hit: (usize, u64, Rect), above: impl Iterator<Item = Rect>) {
        let Some(was) = self.recheck.take() else {
            self.occluders.clear();
            self.occluders.extend(above);
            self.occluders_for = Some(hit);
            return;
        };
        // Overwrite in place, noting any difference from what was there.
        let mut same = was == hit;
        let mut n = 0;
        for r in above {
            match self.occluders.get_mut(n) {
                Some(old) => {
                    same &= *old == r;
                    *old = r;
                }
                None => {
                    same = false;
                    self.occluders.push(r);
                }
            }
            n += 1;
        }
        same &= n == self.occluders.len();
        self.occluders.truncate(n);
        self.occluders_for = Some(hit);
        if same && n > 0 {
            // Entries of other windows were computed against windows above them that may
            // have changed. Their rectangles stay in the arena until the next clear.
            let id = hit.1;
            self.occlude_cache.retain(|key, _| key.window == id);
        } else {
            self.clear_occlusion();
        }
    }

    /// Clip all levels together, both for a fresh hit and when a popup
    /// shrinks above the same frozen branch.
    fn clip_chain(&mut self, id: u64, p: Point, scale: ZoneScale, selected: Option<&mut u16>) {
        let mut kept = 0;
        for i in 0..self.chain.len() {
            let zone = self.chain[i];
            let at = if zone.rect.contains(p) {
                p
            } else {
                self.uncovered_at
            };
            if let Some(rect) = self.occlude_zone(id, zone.rect, zone.kind == ZoneKind::Window, at)
            {
                self.chain[kept] = Zone { rect, ..zone };
                kept += 1;
            }
        }
        self.chain.truncate(kept);
        self.nest_pieces(id, p, scale, selected);
    }

    /// Independent largest pieces can cross at a cover's corner. Keep the
    /// ordinary default, then fit wheel levels outwards and inwards from it.
    /// Skip a level with no fitting piece rather than cutting the next one.
    fn nest_pieces(&mut self, id: u64, p: Point, scale: ZoneScale, selected: Option<&mut u16>) {
        let holds = |outer: Rect, inner: Rect| outer.intersect(&inner) == Some(inner);
        if self
            .chain
            .windows(2)
            .all(|pair| holds(pair[0].rect, pair[1].rect))
        {
            return;
        }
        let Some(default) = ZoneLevel::default().build_tracking(&mut self.chain, scale, selected)
        else {
            return;
        };
        let Some(middle) = self.chain.iter().position(|z| z.depth == default.depth) else {
            return;
        };
        let mut adjacent = default.rect;
        for i in (0..middle).rev().chain(middle + 1..self.chain.len()) {
            if i == middle + 1 {
                adjacent = default.rect;
            }
            let level = self.chain[i];
            let fits = |r| {
                if i < middle {
                    holds(r, adjacent)
                } else {
                    holds(adjacent, r)
                }
            };
            if fits(level.rect) {
                adjacent = level.rect;
                continue;
            }
            let replacement = self
                .uncovered
                .iter()
                .find(|z| z.depth == level.depth)
                .and_then(|source| {
                    let key = OccludeKey {
                        window: id,
                        rect: source.rect,
                        is_window: source.kind == ZoneKind::Window,
                    };
                    let &OccludeEntry::Rects { start, len } = self.occlude_cache.get(&key)? else {
                        return None;
                    };
                    let at = if source.rect.contains(p) {
                        p
                    } else {
                        self.uncovered_at
                    };
                    let start = start as usize;
                    self.occlude_rects[start..start + usize::from(len)]
                        .iter()
                        .copied()
                        .find(|&r| {
                            r.contains(at) && fits(r) && (key.is_window || scale.large_enough(&r))
                        })
                });
            if let Some(rect) = replacement {
                self.chain[i].rect = rect;
                adjacent = rect;
            } else {
                self.chain[i].rect = Rect::default();
            }
        }
        self.chain.retain(|z| !z.rect.is_empty());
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
        let key = OccludeKey {
            window: window_id,
            rect: zone_rect,
            is_window,
        };
        let entry = *self.occlude_cache.entry(key).or_insert_with(|| {
            let exact = occlude_rects(
                zone_rect,
                &self.occluders,
                is_window,
                &mut self.occlude_scratch,
                &mut self.occlude_tmp,
            );
            if exact {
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
            }
        });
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

/// The breadcrumb of `chain` (largest first) with `picked` its picked level, in everyday
/// words: each zone's name ([`Zone::name`]; the window level by its app when its `title`
/// names one, [`app_name`]) joined by "›", then the `size` in pixels of what the click
/// takes, so each wheel step shows what changed. Returns the text and where its picked
/// name and its size are, for [`snip_render::Tooltip::crumb`]. A chain longer
/// than five levels keeps the window, the picked level and its neighbours and the
/// smallest, and leaves out the others as "…".
pub(super) fn breadcrumb(
    chain: &[Zone],
    picked: usize,
    title: &str,
    size: (i32, i32),
) -> (String, Crumb) {
    /// Up to this many levels all show.
    const ALL: usize = 5;
    let last = chain.len().saturating_sub(1);
    let shows = |i: usize| chain.len() <= ALL || i == 0 || i == last || i.abs_diff(picked) <= 1;
    let app = app_name(title);
    // A document is a page in a browser; elsewhere (an editor, a mail) its content.
    // Computed lazily so chains without a document skip the browser check.
    let mut page: Option<&'static str> = None;
    // At most five names, two gaps and the size: one allocation for a wheel step.
    let slot = "Column header".len() + CRUMB_SEP.len();
    let mut text = String::with_capacity((ALL + 2) * slot + APP_MOST * 3 + 24);
    let mut picked_at = (0, 0);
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
        match (zone.kind, zone.control) {
            (ZoneKind::Window, _) => match app {
                Some(name) => push_app_name(&mut text, name),
                None => text.push_str("Window"),
            },
            (ZoneKind::Part | ZoneKind::Covered, DOCUMENT) => {
                let label = *page.get_or_insert_with(|| {
                    if app.is_some_and(is_browser) {
                        "Page"
                    } else {
                        "Content"
                    }
                });
                text.push_str(label);
            }
            _ => text.push_str(zone.name()),
        }
        if i == picked {
            picked_at = (start, text.len());
        }
    }
    // The size of what the click takes, last, as its own field ([`Crumb`]).
    text.push(' ');
    let size_from = text.len();
    push_i32(&mut text, size.0);
    text.push_str(" \u{d7} ");
    push_i32(&mut text, size.1);
    let at = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    let crumb = Crumb {
        picked: (at(picked_at.0), at(picked_at.1)),
        size_from: at(size_from),
    };
    (text, crumb)
}

/// Appends decimal `n` to `text` without `core::fmt` overhead.
fn push_i32(text: &mut String, n: i32) {
    if n < 0 {
        text.push('-');
    }
    let mut v = n.unsigned_abs();
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    if let Ok(digits) = std::str::from_utf8(&buf[i..]) {
        text.push_str(digits);
    }
}

/// UI Automation's `UIA_DocumentControlTypeId`.
const DOCUMENT: u16 = 50_030;

/// At most this many characters of an app's name in the breadcrumb.
const APP_MOST: usize = 18;

/// The app a window title names: its last part after a separator ("notes.txt - Notepad"
/// gives "Notepad"; apps put their own name last), as it stands in the title (see
/// [`push_app_name`]). `None` for a title with no separator, which is a document's or a
/// folder's name ("Downloads", "Inbox (3)"), not the app's, or for an empty last part.
fn app_name(title: &str) -> Option<&str> {
    // One reverse byte scan finds the rightmost of " - ", " | ", " – " (E2 80 93) or
    // " — " (E2 80 94), stopping at the first match instead of scanning four times.
    let b = title.as_bytes();
    let mut from = None;
    let mut i = b.len();
    while i >= 3 {
        i -= 1;
        if b[i] != b' ' {
            continue;
        }
        let prev = b[i - 1];
        if (prev == b'-' || prev == b'|') && b[i - 2] == b' ' {
            from = Some(i + 1);
            break;
        }
        if i >= 4
            && (prev == 0x93 || prev == 0x94)
            && b[i - 2] == 0x80
            && b[i - 3] == 0xE2
            && b[i - 4] == b' '
        {
            from = Some(i + 1);
            break;
        }
    }
    let name = title[from?..].trim();
    if name.is_ascii() {
        return (!name.is_empty()).then_some(name);
    }
    name.chars()
        .any(|c| shown_char(c) && !c.is_whitespace())
        .then_some(name)
}

/// Not an invisible character (Edge writes "Microsoft\u{200b} Edge").
fn shown_char(c: char) -> bool {
    !matches!(c, '\u{200b}'..='\u{200f}' | '\u{feff}' | '\u{2060}')
}

/// Writes app name `name` ([`app_name`]) into `text` without its invisible characters, cut
/// at [`APP_MOST`] characters with "…"; no allocation of its own.
fn push_app_name(text: &mut String, name: &str) {
    if name.is_ascii() {
        if name.len() <= APP_MOST {
            text.push_str(name);
        } else {
            text.push_str(name[..APP_MOST].trim_end());
            text.push('\u{2026}');
        }
        return;
    }
    let mut chars = name.chars().filter(|&c| shown_char(c));
    let start = text.len();
    text.extend(chars.by_ref().take(APP_MOST));
    if chars.next().is_some() {
        let kept = text[start..].trim_end().len();
        text.truncate(start + kept);
        text.push('\u{2026}');
    }
}

/// Whether `app` (from [`app_name`]) is a web browser, whose documents are pages.
fn is_browser(app: &str) -> bool {
    let b = app.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        let rest = &b[i..];
        let matched = match c {
            b'E' => rest.starts_with(b"Edge"),
            b'C' => rest.starts_with(b"Chrome") || rest.starts_with(b"Chromium"),
            b'F' => rest.starts_with(b"Firefox"),
            b'B' => rest.starts_with(b"Brave"),
            b'O' => rest.starts_with(b"Opera"),
            b'V' => rest.starts_with(b"Vivaldi"),
            _ => false,
        };
        if matched {
            return true;
        }
    }
    false
}

/// With [`ZonesLight::Settled`], `zone` just lit (or none) at `now`: when it is the window
/// level alone in the chain, its parts may still be on their way, and parts coming within
/// [`LATE_PARTS`] may light the part under the resting pointer ([`State::late_parts`]).
/// Out of line: a change of zone is the rarer move, and the hover's own path stays small.
#[cold]
#[inline(never)]
fn arm_late_parts(s: &mut Session, zone: Option<Rect>, parts: bool, now: Instant) {
    let bare = match s.zones.chain.as_slice() {
        [only] => only.kind == ZoneKind::Window && Some(only.rect) == zone,
        _ => false,
    };
    // As the selection holds it, which [`State::late_parts`] compares with.
    let lit = s.selection.zone();
    s.zones.late = lit.filter(|_| bare && parts).map(|window| LateParts {
        window,
        since: now,
        wait: LateWait::Delivery,
    });
}

/// Whether the hint shown is one of the zones' own: the breadcrumb or the hint about the
/// wheel.
fn zones_hint_shows(s: &Session) -> bool {
    s.hint
        .as_ref()
        .is_some_and(|(t, _)| t.crumb.is_some() || t.text.as_ref() == ZONES_HINT)
}

impl State {
    /// Read only the state the overlay already has. In particular, never gather
    /// parts, hit test, or request a frame on behalf of the harness.
    #[cfg(feature = "test-hooks")]
    pub(super) fn probe(&self, question: usize, arg: isize) -> usize {
        use snip_win::overlay_probe as q;

        if question == q::HIDDEN {
            return usize::from(
                self.session.is_none()
                    && self.exit.is_none()
                    && self.windows.iter().all(|w| !w.hint.shown()),
            );
        }
        let Some(s) = &self.session else { return 0 };
        let dark = s.selection.zone().is_none() && s.highlight_shown == Some(None);
        match question {
            q::READY => usize::from(
                dark && s.stage == super::Stage::Settled
                    && self.zones_on(s)
                    && self
                        .zone_source
                        .as_ref()
                        .and_then(|src| src.get(arg as u64))
                        .is_some_and(|tree| tree.len() > 1),
            ),
            q::LIT => s.highlight_shown.flatten().map_or(0, q::rectangle),
            q::DARK => usize::from(dark),
            q::KEYBOARD => s.selection.keyboard_rect().map_or(0, q::rectangle),
            q::COPY_IGNORED => usize::from(s.copy_ignored),
            q::CRUMB => usize::from(
                s.hint.as_ref().is_some_and(|(t, _)| t.crumb.is_some())
                    && self.windows.iter().any(|w| w.hint.shown()),
            ),
            q::FADED => {
                let now = Instant::now();
                usize::from(s.hint.is_none() && self.windows.iter().all(|w| w.hint.faded(now)))
            }
            q::MARKS => {
                let pictures: u64 = self
                    .windows
                    .iter()
                    .map(|w| u64::from(w.picture_paints))
                    .sum();
                (self.paints - pictures) as usize
            }
            _ => 0,
        }
    }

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
            && s.selection.keyboard_rect().is_none()
    }

    /// Freeze the logical target of the last submitted frame, even if a newer hit
    /// is waiting to paint. Neither a spring position nor an unseen click qualifies.
    pub(super) fn hold_zone_shortcut(&mut self) {
        let Some(s) = &self.session else { return };
        if !self.zones_on(s)
            || !s.is_snip()
            || s.press.is_some()
            || s.focus.is_some()
            || s.bar.menu_open()
            || s.selection.zone().is_none()
        {
            return;
        }
        let (Some(p), Some(Some(shown))) = (s.last_pointer, s.highlight_shown) else {
            return;
        };
        let Some(s) = &mut self.session else { return };
        s.zones.ctrl_at = Some(p);
        s.zones.step_up = None;
        s.zones.late = None;
        s.selection.set_zone(Some(shown));
    }

    /// A different action used this Ctrl hold.
    pub(super) fn cancel_zone_shortcut(&mut self) {
        if let Some(s) = &mut self.session
            && s.zones.ctrl_at.take().is_some()
            && s.selection.set_zone(None)
        {
            self.redraw();
        }
    }

    /// A press or wheel can be the first indication of Ctrl without focus. The
    /// message supplies its state when available. The press paints its own
    /// frame, so let the caller decide whether a redraw is needed.
    pub(super) fn clear_zone_for_pointer(&mut self, ctrl: Option<bool>) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if s.zones.ctrl_at.take().is_none() {
            if s.activation != Activation::Unfocused
                || !s.is_snip()
                || s.selection.zone().is_none()
                || !ctrl.unwrap_or_else(self.ctrl_now)
            {
                return false;
            }
            // Block the unseen click fallback as well as the visible zone.
            self.mouse_ctrl = true;
            if self.selection_magnifier != MagnifierMode::Off {
                s.ctrl.set(true, Instant::now());
            }
        }
        s.selection.set_zone(None)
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
        // The dedicated shortcuts have no way back to Rectangle mode. A tool
        // opened from the capture bar before this posted message still does.
        if s.picker_by_key() || (s.is_extractor() && !s.can_return_to_snip()) {
            return;
        }
        src.begin_session(s.zone_wake(hwnd, self.test_mode));
        s.zones.began = true;
        s.zones.reserve();
        s.zones.invalidate_occlude_cache();
        if s.selection.windows().is_empty() {
            src.request_windows();
        }
        if self.sync_window_list() {
            self.redraw();
        }
        self.zones_came(Instant::now());
        self.prefetch_zones();
        self.poll_cards();
    }

    /// Space with no control focused and no menu open: where zones may show, mutes them for
    /// the rest of this capture (the lit zone leaves with its usual fade, the breadcrumb
    /// and the hint with it), or brings them back (lit at once where the pointer has
    /// settled). With zones on and nothing lit yet (no move since the open, or still
    /// settling) it lights the zone under the pointer instead, as the wheel's first notch
    /// does: Space then always does what the screen shows. True when it did any of these.
    pub(super) fn toggle_zones_mute(&mut self) -> bool {
        let Some(s) = &self.session else { return false };
        if s.press.is_some() || !self.zones_allowed(s) {
            return false;
        }
        let now = Instant::now();
        if !s.zones.muted && s.selection.zone().is_none() && self.space_lights(now) {
            return true;
        }
        let Some(s) = &mut self.session else {
            return false;
        };
        // Over a full-screen game the first Space lets the game's window light (it was the
        // one place zones were off); after that Space mutes and unmutes as anywhere.
        if s.zones.dark != 0 && !s.zones.muted {
            s.zones.dark = 0;
        } else {
            s.zones.muted = !s.zones.muted;
            if s.zones.muted {
                s.zone_log.blocked = Some("mute");
                s.zone_log.stop_dark(now);
            }
        }
        s.zones.cool();
        if !s.zones.muted
            && self.zones_light == ZonesLight::Settled
            && let Some(p) = s.last_pointer
        {
            if s.zones.opened_at.is_some_and(|at| at != p) {
                s.zones.opened_at = None;
            }
            if s.zones.opened_at.is_none() && !s.zones.pace.shown() {
                if s.zones.rest.is_some_and(|(_, since)| {
                    now.saturating_duration_since(since) >= FIRST_TUNE.rest
                }) || s.zones.pace.tick(now)
                {
                    s.zones.pace.nudge();
                } else {
                    if let Some((at, since)) = s.zones.rest {
                        let scale = self.layout.nearest(at).scale_percent;
                        if let Some(s) = &mut self.session {
                            s.zones.pace.sample(at, scale, since);
                        }
                    }
                    self.arm_lens_timer(now);
                }
            }
        }
        self.refresh_zone();
        // Brought back with nothing lit by the settle (the pointer has not moved since the
        // open, or only while muted): lit at once under the pointer all the same.
        if self
            .session
            .as_ref()
            .is_some_and(|s| !s.zones.muted && s.selection.zone().is_none())
        {
            self.space_lights(now);
        }
        true
    }

    /// [`State::toggle_zones_mute`] with zones on and nothing lit: lights the zone under the
    /// pointer's last position at `now` (over a full-screen game's window too, which it lets
    /// light from then on). False when no zone is there (bare desktop, the bars): Space then
    /// mutes as before.
    fn space_lights(&mut self, now: Instant) -> bool {
        let Some(p) = self.session.as_ref().and_then(|s| s.last_pointer) else {
            return false;
        };
        let dark = self.session.as_ref().map_or(0, |s| s.zones.dark);
        if let Some(s) = &mut self.session {
            s.zones.dark = 0;
        }
        let Some(zone) = self.zone_at(p) else {
            if let Some(s) = &mut self.session {
                s.zones.dark = dark;
            }
            return false;
        };
        if let Some(s) = &mut self.session {
            s.zones.opened_at = None;
        }
        if self.light_zone(Some(zone), p, now) {
            self.redraw();
        }
        true
    }

    /// The session ends: the provider drops what it gathered.
    pub(super) fn end_zones(&mut self, s: &mut Session) {
        if let Some(src) = &mut self.zone_source {
            if s.zones.began {
                src.end_session();
            } else {
                src.drop_ahead();
            }
        }
        s.zones.began = false;
        s.zones.invalidate_occlude_cache();
    }

    /// Window mode takes the same frozen windows as Rectangle, including
    /// menus dismissed by the overlay. A pending list will wake us. Once
    /// installed, only the bounds can change, so preserve the selection and
    /// any input in progress when popups or cards finish.
    pub(super) fn sync_window_list(&mut self) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if !s.windows_deferred
            || (s.selection.mode() != Mode::Window && s.selection.windows().is_empty())
        {
            return false;
        }
        let other = |info: &WindowInfo| {
            !self
                .windows
                .iter()
                .any(|w| w.hwnd.0 as usize as u64 == info.id)
        };
        let list = if let Some(src) = &self.zone_source
            && self.rectangle_zones != RectangleZones::Off
        {
            if !s.zones.began {
                return false;
            }
            let list = src.windows();
            if list.is_none() {
                let now = Instant::now();
                if !src
                    .report(now, now)
                    .is_some_and(|report| report.worker_lost)
                {
                    return false;
                }
            }
            list
        } else {
            None
        };
        let windows = if let Some(list) = list {
            let filtered = list.iter().filter(|w| other(w));
            if !s.selection.windows().is_empty() {
                let narrowed: Vec<_> = filtered
                    .zip(s.selection.windows())
                    .filter(|(new, old)| new.id == old.id && new.bounds != old.bounds)
                    .map(|(new, _)| (new.id, new.bounds))
                    .collect();
                if !narrowed.is_empty() && s.selection.narrow_windows(&narrowed) {
                    s.note_window_hover();
                    return true;
                }
                return false;
            }
            filtered.cloned().collect()
        } else {
            s.windows_deferred = false;
            (self.snapshot_windows)()
                .into_iter()
                .filter(other)
                .collect()
        };
        let reach = super::dip_to_px(super::HANDLE_REACH_DIP, s.bar.scale_percent);
        s.selection =
            snip_geometry::Selection::new(Mode::Window, self.layout.clone(), windows, reach);
        if let Some(p) = s.last_pointer.or_else(self.pointer_now) {
            let _ = s.selection.on_pointer(snip_geometry::Pointer::Move(p));
            s.note_window_hover();
        }
        s.selection.hover_window().is_some()
    }

    /// A worker finished something ([`WM_OVERLAY_ZONES`]): the hover is tested again
    /// ([`State::zones_came`]).
    pub(super) fn take_zones(&mut self) {
        self.take_zones_at(Instant::now());
    }

    /// A worker reply was taken, by a wake or just before the first light.
    fn note_zone_delivery(&mut self) {
        if let Some(s) = &mut self.session {
            s.zones.delivered();
        }
        if self.sync_window_list() {
            self.redraw();
        }
    }

    /// [`State::take_zones`], what came in taken at `now`.
    pub(super) fn take_zones_at(&mut self, now: Instant) {
        if self.zone_source.as_mut().is_some_and(|src| src.poll()) {
            self.note_zone_delivery();
            self.zones_came(now);
            self.prefetch_zones();
            self.zones_to_snap();
        }
        self.poll_panels();
    }

    /// The session's windows were narrowed in place ([`State::take_hug`]): the list keeps its
    /// address and length, which the hit test takes for the same list, so the window under
    /// the pointer, the windows above it and the cached occlusion are taken again, and the
    /// hover is tested again as when the window list comes in.
    pub(super) fn zones_windows_narrowed(&mut self) {
        let Some(s) = &mut self.session else { return };
        s.zones.delivered();
        // A Window-first Start host can initially be out of reach, with
        // a different app lit behind it when the two cards arrive.
        if s.selection.mode() == Mode::Rectangle
            && s.press.is_none()
            && s.last_pointer.is_some_and(|p| {
                s.card_trees
                    .iter()
                    .any(|(_, tree)| tree.window().rect.contains(p))
            })
        {
            self.refresh_zone();
        } else {
            self.zones_came(Instant::now());
        }
        self.zones_to_snap();
    }

    /// Once a session, as soon as the window list is in, with parts: the windows the pointer
    /// may go to next are asked for ahead ([`ZoneProvider::prefetch`]), pointer first,
    /// then front to back, at
    /// most [`PREFETCH_MOST`], none smaller than [`PREFETCH_MIN_PX`] or wholly under one
    /// window above it, so their parts are there when it arrives. The workers take them only
    /// while no hover waits, and drop them at the session's end. Nothing allocates.
    pub(super) fn prefetch_zones(&mut self) {
        if self.rectangle_zones != RectangleZones::Parts
            || !self
                .session
                .as_ref()
                .is_some_and(|s| !s.zones.prefetched && self.zones_on(s))
        {
            return;
        }
        let own = &self.windows;
        let (Some(s), Some(src)) = (self.session.as_mut(), self.zone_source.as_mut()) else {
            return;
        };
        let list = if s.selection.windows().is_empty() {
            match src.windows() {
                Some(list) => list,
                None => return,
            }
        } else {
            s.selection.windows()
        };
        let game = s.zones.game;
        let counts = |w: &WindowInfo| {
            game != w.id
                && !s.card_trees.iter().any(|(id, _)| *id == w.id)
                && !own.iter().any(|o| o.hwnd.0 as usize as u64 == w.id)
                && !src.is_desktop(w.id)
        };
        let mut ahead = [(0u64, Rect::default()); PREFETCH_MOST];
        let mut n = 0;
        for w in list {
            if n == PREFETCH_MOST {
                break;
            }
            let b = w.bounds;
            if b.width() < PREFETCH_MIN_PX || b.height() < PREFETCH_MIN_PX {
                continue;
            }
            // A window below the size cutoff cannot contain b. If a skipped window
            // contains b but is itself covered, the same front window covers b too.
            // Test the kept windows before looking up the candidate's class.
            let covered = ahead[..n]
                .iter()
                .any(|(_, bounds)| bounds.intersect(&b) == Some(b));
            if !covered && counts(w) {
                ahead[n] = (w.id, b);
                n += 1;
            }
        }
        // Preserve z-order for the coverage checks above. Even if no hover was
        // sent yet, reserve the first slot for the exposed window at the pointer.
        if let Some(p) = s.last_pointer
            && let Some(w) = list.iter().find(|w| w.bounds.contains(p) && counts(w))
            && w.bounds.width() >= PREFETCH_MIN_PX
            && w.bounds.height() >= PREFETCH_MIN_PX
        {
            let index = ahead[..n]
                .iter()
                .position(|&(id, _)| id == w.id)
                .unwrap_or(PREFETCH_MOST - 1);
            ahead.copy_within(..index, 1);
            ahead[0] = (w.id, w.bounds);
        }
        s.zones.prefetched = true;
        for &(id, bounds) in &ahead[..n] {
            src.prefetch(id, bounds);
        }
    }

    /// Only a native gather with no useful interior triggers readback. Share
    /// magnetic edges' grid even when snapping itself is off. GPU mapping
    /// belongs on this thread, the divider search on the zones worker.
    pub(super) fn poll_panels(&mut self) {
        self.poll_cards();
        if self.rectangle_zones != RectangleZones::Parts
            || !self
                .session
                .as_ref()
                .is_some_and(|s| self.zones_on(s) && s.press.is_none())
        {
            return;
        }
        let (Some(s), Some(src), Some(first)) = (
            &mut self.session,
            &mut self.zone_source,
            self.windows.first(),
        ) else {
            return;
        };
        let game = s.zones.game;
        let Some(id) = s.zones.window.filter(|&id| {
            game != id && !s.card_trees.iter().any(|(w, _)| *w == id) && src.needs_panels(id)
        }) else {
            return;
        };
        let Some(frozen) = &s.frozen else { return };
        let bounds = self.layout.virtual_bounds();
        s.magnetic.start_pixels(frozen, bounds);
        s.magnetic.poll_pixels(false);
        match &s.magnetic.pixels {
            MagneticPixels::Ready(grid) => src.request_panels(id, bounds, grid, &s.zones.occluders),
            MagneticPixels::Reading(_) => poll_later(first.hwnd),
            _ => {}
        }
    }

    /// Shell band windows (the Search panel, Start, a jump list) wait for the frozen picture
    /// to be narrowed to the cards they show: those of the provider's window list
    /// ([`ZoneProvider::needs_cards`]) while zones may show, and those of Window mode's look
    /// at what popups show ([`Overlay::hug_later`]). Only then is the picture read back,
    /// as for the panels (on this thread, polled every 10 ms while the read is under way);
    /// the cards are found off it. At idle no band window is listed, and this does nothing.
    ///
    /// [`Overlay::hug_later`]: super::Overlay::hug_later
    pub(super) fn poll_cards(&mut self) {
        let listed = self.session.as_ref().is_some_and(|s| {
            self.zones_allowed(s)
                || (s.windows_deferred && s.zones.began && s.selection.mode() == Mode::Window)
        }) && self
            .zone_source
            .as_ref()
            .is_some_and(|src| src.needs_cards());
        let (Some(s), Some(first)) = (&mut self.session, self.windows.first()) else {
            return;
        };
        if !listed && s.card_picture.is_none() {
            return;
        }
        let Some(frozen) = &s.frozen else { return };
        let bounds = self.layout.virtual_bounds();
        s.magnetic.start_pixels(frozen, bounds);
        s.magnetic.poll_pixels(false);
        match &s.magnetic.pixels {
            MagneticPixels::Ready(grid) => {
                if let Some(tx) = s.card_picture.take() {
                    let _ = tx.send(Arc::clone(grid));
                }
                if listed && let Some(src) = &mut self.zone_source {
                    src.request_cards(bounds, grid);
                }
            }
            MagneticPixels::Reading(_) => poll_later(first.hwnd),
            // The look goes on without the cards: panels keep their boxes.
            MagneticPixels::Failed => {
                if let Some(window) = &s.zone_log.window {
                    window.failed_readback();
                }
                s.card_picture = None;
                if listed && let Some(src) = &mut self.zone_source {
                    src.give_up_cards();
                    self.refresh_zone();
                }
            }
            MagneticPixels::Idle | MagneticPixels::Waiting(_) => {}
        }
    }

    /// Zones came in at `now`, the provider's or the window list: with
    /// [`ZonesLight::Settled`], nothing changes under a lit zone (its chain stays too; the
    /// next move picks with what came in), but for the window level lit while its parts were
    /// on their way ([`State::late_parts`]) or a refined popup margin ([`State::reclip_zone`]).
    /// Only a pointer that has settled gets its first
    /// light by them. With [`ZonesLight::Always`], the hover is tested again.
    fn zones_came(&mut self, now: Instant) {
        let lit = self.session.as_ref().and_then(|s| s.selection.zone());
        if let Some(lit) = lit {
            if self.reclip_zone(lit, now) {
                return;
            }
            if self.zones_light == ZonesLight::Settled {
                if self.late_parts(now) {
                    self.redraw_timer();
                }
                return;
            }
        }
        if lit.is_none()
            && let Some(p) = self.session.as_ref().and_then(|s| s.last_pointer)
            && self.light_due_control(p, now)
        {
            self.redraw_timer();
            return;
        }
        self.refresh_zone();
    }

    /// Popup refinement may expose more of an already lit control. Ordinary
    /// parts delivery must leave the level under a stationary pointer alone.
    fn reclip_zone(&mut self, lit: Rect, now: Instant) -> bool {
        let (Some(s), Some(src)) = (&self.session, &self.zone_source) else {
            return false;
        };
        let (Some((index, id, bounds)), Some(p)) = (s.zones.recheck, s.last_pointer) else {
            return false;
        };
        let held = s.zones.level.holds(lit);
        if (!held && self.zones_light == ZonesLight::Always)
            || s.zones.occluders.is_empty()
            || s.press.is_some()
            || s.zones.ctrl_at.is_some()
            || !self.zones_on(s)
        {
            return false;
        }
        let list = if s.selection.windows().is_empty() {
            src.windows().unwrap_or(&[])
        } else {
            s.selection.windows()
        };
        if list
            .get(index)
            .is_none_or(|w| w.id != id || w.bounds != bounds)
        {
            return false;
        }
        let above = list[..index]
            .iter()
            .filter(|w| {
                w.bounds.intersect(&bounds).is_some()
                    && !self
                        .windows
                        .iter()
                        .any(|o| o.hwnd.0 as usize as u64 == w.id)
                    && !src.is_desktop(w.id)
            })
            .map(|w| w.bounds);
        if above.eq(s.zones.occluders.iter().copied()) {
            return false;
        }
        let Some(index) = s.zones.chain.iter().position(|z| z.rect == lit) else {
            return false;
        };
        let mut depth = s.zones.chain[index].depth;
        if !s.zones.uncovered.iter().any(|z| z.depth == depth) {
            return false;
        }
        let late = s.zones.late.filter(|late| {
            late.window == lit && now.saturating_duration_since(late.since) <= LATE_PARTS
        });
        let Some(s) = &mut self.session else {
            return false;
        };
        let picked = if late.is_some() && (s.zones.pace.shown() || s.zones.pace.tick(now)) {
            // Only a bare window may take a new default while at rest.
            self.zone_at(p)
        } else {
            // The new provider tree can have an entirely different path at
            // this point. Only the covers of the selected source may change.
            if self.zone_hit(p).is_none_or(|(_, hit, _)| hit != id) {
                self.refresh_zone();
                return true;
            }
            let Some(s) = &mut self.session else {
                return false;
            };
            let scale = s
                .zones
                .scale_for(self.layout.monitor_at(p).map_or(100, |m| m.scale_percent));
            s.zones.chain.clone_from(&s.zones.uncovered);
            s.zones.clip_chain(id, p, scale, Some(&mut depth));
            // Match the final collapse in zone_at, including when the strips
            // already nest or repairing a crossing made two levels coincide.
            ZoneLevel::default().build_tracking(&mut s.zones.chain, scale, Some(&mut depth));
            let next = s
                .zones
                .chain
                .iter()
                .find(|z| z.depth == depth)
                .map(|z| z.rect);
            s.zones.level.reclip_held(lit, next);
            // The resting chain is frozen. A new move or wheel step must
            // still see all the levels that arrived with this delivery.
            s.zones.delivered();
            next
        };
        if self.light_zone(picked, p, now) {
            // Moving a margin must neither start nor extend the late-parts wait.
            if let Some(s) = &mut self.session
                && s.zones.window == Some(id)
                && let Some(current) = s.zones.late
            {
                s.zones.late = late.map(|old| LateParts {
                    window: current.window,
                    ..old
                });
            }
            self.redraw_timer();
        }
        // A popup and the hovered window's parts can arrive in the same poll.
        if late.is_some() && self.session.as_ref().is_some_and(|s| !s.zones.pace.shown()) {
            self.defer_late_parts(now);
        }
        true
    }

    fn defer_late_parts(&mut self, now: Instant) {
        if let Some(late) = self.session.as_mut().and_then(|s| s.zones.late.as_mut()) {
            late.wait = LateWait::Rest;
            self.arm_lens_timer(now);
        }
    }

    /// Zones came in at `now`: when the window level lit with no parts
    /// under the pointer under [`LATE_PARTS`] ago, the pointer rests and no button is held,
    /// the part they bring under it lights, once (window to part only; a part never swaps
    /// for another at rest).
    fn late_parts(&mut self, now: Instant) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        let Some(late) = &mut s.zones.late else {
            return false;
        };
        let window = late.window;
        if s.selection.zone() != Some(window)
            || now.saturating_duration_since(late.since) > LATE_PARTS
        {
            s.zones.late = None;
            return false;
        }
        let wait = std::mem::replace(&mut late.wait, LateWait::Delivery);
        if s.press.is_some() {
            return false;
        }
        // A duplicate may already have scheduled the native pane. Its
        // deadline and any intervening reply now belong to that same stop.
        if !matches!(wait, LateWait::Native(_)) && !s.zones.pace.shown() && !s.zones.pace.tick(now)
        {
            self.defer_late_parts(now);
            return false;
        }
        let Some(p) = s.last_pointer else {
            return false;
        };
        let zone = match wait {
            LateWait::Native(_) => self.refine_native(p),
            _ => self.zone_at(p),
        };
        // Parts not in yet for this window (another window's came): still armed.
        let Some(part) = zone.filter(|z| *z != window && window.intersect(z) == Some(*z)) else {
            return false;
        };
        if self.defer_native(p, part, now, wait) {
            return false;
        }
        if let Some(s) = &mut self.session {
            s.zones.late = None;
        }
        self.light_zone(Some(part), p, now)
    }

    /// The window can gain the native pane either at rest or on a
    /// duplicate move before the rest timer. Allow the same single wait.
    fn defer_native(&mut self, p: Point, part: Rect, now: Instant, wait: LateWait) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        let until = match wait {
            LateWait::Native(at) => at,
            _ => now + NATIVE_GRACE,
        };
        // Only in the first half of the original allowance, with room for
        // a late timer. Another delivery never extends the wait.
        if let Some(late) = &mut s.zones.late
            && now < until
            && until <= late.since + LATE_PARTS / 2
            && s.zones.occluders.is_empty()
            && part.contains(p)
            && matches!(s.zones.chain.as_slice(), [root, child]
                if root.rect == late.window && child.kind == ZoneKind::Child && child.rect == part)
            && let (Some(id), Some(src)) = (s.zones.window, &self.zone_source)
            && src.refining_child(id)
        {
            late.wait = LateWait::Native(until);
            self.arm_lens_timer(now);
            return true;
        }
        false
    }

    /// The last hit was the window and its single native child. Only a
    /// control inside that pane can improve it. On an empty or crossing
    /// reply keep the pane and leave the new tree for a real move or step.
    fn refine_native(&mut self, p: Point) -> Option<Rect> {
        let zones = &self.session.as_ref()?.zones;
        let [root, child] = zones.chain.as_slice() else {
            return self.zone_at(p);
        };
        let (window, root, child, level) = (zones.window, *root, *child, zones.level);
        let picked = self.pick_zone(p, !zones.following())?;
        let zones = &mut self.session.as_mut()?.zones;
        if zones.window == window
            && zones.occluders.is_empty()
            && zones.chain.first() == Some(&root)
            && !(picked.contains(p) && child.rect.intersect(&picked) == Some(picked))
        {
            zones.chain.clear();
            zones.chain.extend([root, child]);
            zones.level = level;
            zones.delivered();
            zones.chosen_at_rest = true;
            return Some(child.rect);
        }
        Some(picked)
    }

    /// Lights the zone under `p` with no button held, or none; true when that changed what
    /// shows. A press that holds a lit zone lets it go once the pointer is
    /// [`MIN_DRAG_PX`] from where it went down on either axis.
    pub(super) fn hover_zone(&mut self, p: Point) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if let Some(at) = s.zones.ctrl_at {
            if p == at {
                return false;
            }
            s.zones.ctrl_at = None;
        }
        if s.press == Some(Press::Selection) {
            return self.let_go_zone(p);
        }
        if s.press.is_some() {
            return false;
        }
        let now = self.move_at.unwrap_or_else(Instant::now);
        self.hover_zone_at(p, now)
    }

    /// [`State::hover_zone`] with no button held, the move at `now`.
    pub(super) fn hover_zone_at(&mut self, p: Point, now: Instant) -> bool {
        if self.zones_light == ZonesLight::Always {
            let zone = self.zone_at(p);
            return self.light_zone(zone, p, now);
        }
        // Settled: where zones may not show at all (another mode, a selection standing,
        // muted, or before the provider's session, which makes room for the pace) the move
        // costs nothing more than in `Always`, and the hover is cold. Otherwise the pace
        // takes it, and a zone lights only while it reads settled.
        if !self.session.as_ref().is_some_and(|s| self.zones_on(s)) {
            if let Some(s) = &mut self.session {
                if s.zones.opened_at.is_some_and(|at| at != p) {
                    s.zones.opened_at = None;
                }
                s.zones.cool();
                s.zone_log.blocked = Some(if s.zones.muted { "mute" } else { "inactive" });
            }
            return self.light_zone(None, p, now);
        }
        // Leave the delivery pending for the next actual move or wheel step.
        if let Some(s) = &self.session
            && s.zones.keep_at_rest(p, s.selection.zone())
            && self.zone_blocked(s, p).is_none()
            && self
                .zone_source
                .as_ref()
                .is_some_and(|src| !src.card_pending_at(p))
        {
            return false;
        }
        if !self.move_warped && self.light_due_control(p, now) {
            return true;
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
        // The pace keeps its samples while following too, for after Space or a press. A
        // game's snap-back of the pointer is no move of the hand.
        if !self.move_warped {
            s.zones.pace.sample(p, scale, now);
        }
        if s.zones.following() {
            let retry = s
                .zones
                .late
                .is_some_and(|l| matches!(l.wait, LateWait::Rest))
                && s.zones.rest.is_some_and(|(at, _)| at == p);
            let zone = self.follow_zone(p);
            let zone = self.held_step_up(zone, now);
            if retry
                && let Some(part) = zone
                && self.defer_native(p, part, now, LateWait::Rest)
            {
                return false;
            }
            return self.light_zone(zone, p, now);
        }
        let settled = s.zones.pace.shown();
        let zone = self.settled_zone(p, settled);
        let changed = self.light_zone(zone, p, now);
        if !settled {
            self.arm_lens_timer(now);
        }
        changed
    }

    /// A duplicate move or worker wake can run ahead of an already due timer.
    /// Use that deadline before another pace sample can restart the dwell.
    /// A provisional child or window must keep its full chance of gaining parts.
    fn light_due_control(&mut self, p: Point, now: Instant) -> bool {
        let Some(s) = &self.session else { return false };
        if s.zones.following()
            || s.zones.opened_at.is_some()
            || s.zones.rest.is_none_or(|(at, _)| at != p)
            || self.zones_light_due().is_none_or(|due| now < due)
        {
            return false;
        }
        let Some(zone) = self.follow_zone(p) else {
            return false;
        };
        let Some(s) = &mut self.session else {
            return false;
        };
        if !s
            .zones
            .chain
            .iter()
            .any(|z| z.rect == zone && z.kind == ZoneKind::Part)
            || !s.zones.pace.tick(now)
        {
            return false;
        }
        self.light_zone(Some(zone), p, now)
    }

    /// A Settled hover, from its first light through the moves that follow.
    fn follow_zone(&mut self, p: Point) -> Option<Rect> {
        self.pick_zone(p, true)
    }

    /// The zone the pointer at `p` lights at `now` with [`ZonesLight::Settled`]: when `settled`, the one under it as [`State::zone_at`]
    /// finds it; otherwise nothing new, only the zone already lit while the pointer is
    /// still in it, where something could light (the window under the pointer is still
    /// hit, so its zones are asked for before it settles there).
    fn settled_zone(&mut self, p: Point, settled: bool) -> Option<Rect> {
        let lit = self.session.as_ref()?.selection.zone();
        if settled {
            return self.follow_zone(p);
        }
        self.zone_hit(p)?;
        lit.filter(|zone| zone.contains(p))
    }

    /// Lights `zone` (or none), for the pointer at `p` at
    /// `now`; true when that changed what shows. The wheel's hint follows the rest; the
    /// breadcrumb goes where nothing is lit.
    fn light_zone(&mut self, zone: Option<Rect>, p: Point, now: Instant) -> bool {
        let settled = self.zones_light == ZonesLight::Settled;
        let Some(s) = &mut self.session else {
            return false;
        };
        if s.zones.rest.is_none_or(|(at, _)| at != p) {
            s.zones.rest = Some((p, now));
            s.zones.chosen_at_rest = false;
            if let Some(late) = &mut s.zones.late
                && matches!(late.wait, LateWait::Native(_))
            {
                late.wait = LateWait::Delivery;
            }
        }
        if zone.is_none() {
            s.zones.chosen_at_rest = false;
        }
        let eligible = (!settled || s.zones.following() || s.zones.pace.shown())
            && !matches!(
                s.zone_log.blocked,
                Some("ctrl" | "controls" | "mute" | "inactive" | "game")
            );
        let changed = s.selection.set_zone(zone);
        if changed
            && let (Some(id), Some(lit), Some((scale, _))) =
                (s.zones.window, s.selection.zone(), s.zones.scale)
        {
            s.marks_motion.zone_hover(id, lit, &s.zones.chain, scale);
        }
        s.zone_log
            .observe(now, eligible, s.selection.zone().is_some());
        s.zones.lit_is(s.selection.zone(), settled);
        if changed && settled {
            let parts = self.rectangle_zones == RectangleZones::Parts;
            arm_late_parts(s, zone, parts, now);
        }
        if zone.is_none() && zones_hint_shows(s) {
            self.end_hint(true);
        } else if changed && s.hint.as_ref().is_some_and(|(t, _)| t.crumb.is_some()) {
            // Another zone lit (a hover; the wheel picks its levels elsewhere): the
            // breadcrumb names the zone the wheel picked, so it fades where it was rather
            // than ride to a zone it does not name.
            self.end_hint(true);
        }
        if self.zones_hint_due().is_some() {
            self.arm_lens_timer(now);
        }
        changed
    }

    fn zone_blocked(&self, s: &Session, p: Point) -> Option<&'static str> {
        if s.zones.muted {
            Some("mute")
        } else if !self.zones_on(s) {
            Some("inactive")
        } else if s.bar.menu_open() || over_controls(s, p) {
            Some("controls")
        } else if self.ctrl_by_hand(s) {
            Some("ctrl")
        } else {
            None
        }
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
        if s.press.is_some() || !self.zones_on(s) || s.zones.ctrl_at.is_some() {
            return None;
        }
        if s.zones.following() {
            let late = s.zones.late?;
            let due = match late.wait {
                LateWait::Delivery => return None,
                LateWait::Rest => s.zones.pace.due()?,
                LateWait::Native(until) => until,
            };
            return (s.selection.zone() == Some(late.window) && due <= late.since + LATE_PARTS)
                .then_some(due);
        }
        s.zones.pace.due()
    }

    /// The lens's timer at `now` found the zones' moment due: once the pace reads settled,
    /// the zone under the resting pointer lights. Returns true when the lit zone changed.
    pub(super) fn settle_zone(&mut self, now: Instant) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if s.zones.following() {
            return self.late_parts(now);
        }
        let Some((p, _)) = s.zones.rest else {
            return false;
        };
        if !s.zones.pace.tick(now) {
            return false;
        }
        let mut zone = self.follow_zone(p);
        // A completed parts read can be in the queue while its wake is
        // still behind this timer. Use it before lighting a window or
        // committing to a native pane, without waiting or polling on moves.
        if self.rectangle_zones == RectangleZones::Parts
            && let Some(s) = &self.session
            && s.zones.occluders.is_empty()
            && let Some(last) = s.zones.chain.last()
            && Some(last.rect) == zone
            && last.rect.contains(p)
            && matches!(
                (s.zones.chain.len(), last.kind),
                (1, ZoneKind::Window) | (2, ZoneKind::Child)
            )
            && let (Some(id), Some(src)) = (s.zones.window, &mut self.zone_source)
            && src.poll_ready_parts(id, last.kind, p)
        {
            let bare = last.kind == ZoneKind::Window;
            self.note_zone_delivery();
            zone = if bare {
                self.follow_zone(p)
            } else {
                self.refine_native(p)
            };
            self.prefetch_zones();
            self.zones_to_snap();
        }
        self.light_zone(zone, p, now)
    }

    /// Warm with follow: what lights when `zone` is under the pointer at `now`. A step up
    /// from the lit zone to one that holds it waits out [`STEP_UP_HOLD`] while the pace
    /// reads travelling, the lit zone staying lit; anything else is `zone` itself.
    #[inline]
    fn held_step_up(&mut self, zone: Option<Rect>, now: Instant) -> Option<Rect> {
        let Some(s) = &self.session else {
            return zone;
        };
        let lit = s.selection.zone();
        // The usual move: what is lit is still what is under the pointer.
        if zone == lit && s.zones.step_up.is_none() {
            return zone;
        }
        self.step_up_from(lit, zone, now)
    }

    /// [`State::held_step_up`] where the zone under the pointer is not the lit one `lit`,
    /// or a hold is under way.
    fn step_up_from(
        &mut self,
        lit: Option<Rect>,
        zone: Option<Rect>,
        now: Instant,
    ) -> Option<Rect> {
        let Some(s) = &mut self.session else {
            return zone;
        };
        let up = matches!(
            (lit, zone),
            (Some(lit), Some(zone)) if zone != lit && zone.intersect(&lit) == Some(lit)
        );
        if !up || s.zones.pace.shown() {
            s.zones.step_up = None;
            return zone;
        }
        let Some(since) = s.zones.step_up else {
            // The clock is set once, as the hold starts: its moment does not move.
            s.zones.step_up = Some(now);
            self.arm_lens_timer(now);
            return lit;
        };
        if now.saturating_duration_since(since) >= STEP_UP_HOLD {
            s.zones.step_up = None;
            return zone;
        }
        lit
    }

    /// When a held step up lights, if the pointer does nothing till then.
    pub(super) fn zones_hold_due(&self) -> Option<Instant> {
        let s = self.session.as_ref()?;
        if s.press.is_some() {
            return None;
        }
        s.zones.step_up.map(|since| since + STEP_UP_HOLD)
    }

    /// The lens's timer at `now` found a held step up due: the zone under the resting
    /// pointer lights. Returns true when the lit zone changed.
    pub(super) fn end_step_up_hold(&mut self, now: Instant) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        s.zones.step_up = None;
        let Some((p, _)) = s.zones.rest else {
            return false;
        };
        let follows = s.zones.following();
        if !follows || !self.session.as_ref().is_some_and(|s| self.zones_on(s)) {
            return false;
        }
        let zone = self.zone_at(p);
        self.light_zone(zone, p, now)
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
    pub(super) fn show_zones_hint_from(&mut self, taker: super::Taker) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        let Some((p, _)) = s.zones.rest else {
            return false;
        };
        s.zones.hint_shown = true;
        self.zones_hint_shown = self.zones_hint_shown.saturating_add(1);
        self.zones_hint_changed = Some(self.zones_hint_shown);
        self.show_hint_from(ZONES_HINT.into(), p, HINT_SHOWS, taker)
    }

    /// The wheel stepped a level: the hint about it is done with for good (its count
    /// becomes [`ZONES_HINT_TIMES`], for Core to write), and the breadcrumb of the chain
    /// under the pointer shows pinned to the lit zone's top-left corner, for [`CRUMB_SHOWS`].
    /// Returns true when the hint was shown (which already calls [`State::redraw`]).
    fn show_crumbs(&mut self, picked: Option<Zone>) -> bool {
        if self.zones_hint_shown < ZONES_HINT_TIMES {
            self.zones_hint_shown = ZONES_HINT_TIMES;
            self.zones_hint_changed = Some(ZONES_HINT_TIMES);
        }
        let Some(s) = &mut self.session else {
            return false;
        };
        let Some(picked) = picked else {
            return false;
        };
        let Some(at) = s.zones.chain.iter().position(|z| *z == picked) else {
            return false;
        };
        // What the click takes: the zone as the selection holds it (cut to the screen).
        let rect = s.selection.zone().unwrap_or(picked.rect);
        let size = (rect.right - rect.left, rect.bottom - rect.top);
        let id = s.zones.window;
        let title = id
            .and_then(|id| {
                let src = self.zone_source.as_ref()?;
                let list = src.windows().unwrap_or_else(|| s.selection.windows());
                s.zones
                    .occluders_for
                    .filter(|&(_, wid, _)| wid == id)
                    .and_then(|(idx, _, _)| list.get(idx))
                    .filter(|w| w.id == id)
                    .or_else(|| list.iter().find(|w| w.id == id))
            })
            .map_or(std::borrow::Cow::Borrowed(""), snip_capture::title_of);
        let (text, crumb) = breadcrumb(&s.zones.chain, at, &title, size);
        self.show_crumb(text, crumb, rect, CRUMB_SHOWS)
    }

    /// The window under the pointer at `p` that may light a zone, as `(index in the list,
    /// id, bounds)`, or none: nothing over the bars, with the menu open or with Ctrl held
    /// (then the wheel's level starts over), on bare desktop or over the overlay's own
    /// windows. When the hit window changes, the windows above it that cover it are taken
    /// again ([`ZoneHover::occluders`]) and its zones are asked for; a move within the
    /// same window does neither.
    fn zone_hit(&mut self, p: Point) -> Option<(usize, u64, Rect)> {
        let s = self.session.as_ref()?;
        let blocked = self.zone_blocked(s, p);
        let s = self.session.as_mut()?;
        s.zone_log.blocked = blocked;
        if blocked.is_some() {
            s.zones.level.reset();
            s.zones.wheel_part = 0;
            s.zones.chain.clear();
            return None;
        }
        let src = self.zone_source.as_mut()?;
        // A shell band window is listed with its box, or out of reach for Start's host over
        // the whole work area, until its card is found in the frozen picture: in that box
        // nothing lights before then, neither the box (a jump list's holds its shadow
        // margin) nor a window behind it.
        if src.card_pending_at(p) {
            s.zone_log.blocked = Some(if src.popup_pending_at(p) {
                "popup_pending"
            } else {
                "card_pending"
            });
            s.zones.window = None;
            s.zones.level.reset();
            s.zones.wheel_part = 0;
            s.zones.chain.clear();
            // Reads the picture back for the cards, should nothing have asked yet.
            if src.needs_cards() {
                self.poll_cards();
            }
            return None;
        }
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
        // A move within the last window can only hit a different one if it
        // enters one of the overlapping frames already collected above it.
        // Leave the page check below in place even on this fast path.
        let hit = s
            .zones
            .occluders_for
            .filter(|(_, _, bounds)| {
                bounds.contains(p) && !s.zones.occluders.iter().any(|r| r.contains(p))
            })
            .or_else(|| {
                // Front to back, skipping our own windows and the shell's desktop.
                list.iter()
                    .enumerate()
                    .find(|(_, w)| {
                        w.bounds.contains(p)
                            && !own.iter().any(|o| o.hwnd.0 as usize as u64 == w.id)
                            && !src.is_desktop(w.id)
                    })
                    .map(|(idx, w)| (idx, w.id, w.bounds))
            });
        s.zones.window = hit.map(|(_, id, _)| id);
        let Some((win_idx, id, bounds)) = hit else {
            s.zone_log.blocked = Some(if list.is_empty() && src.windows().is_none() {
                "list_pending"
            } else if list.is_empty() {
                "empty_list"
            } else {
                "no_hit"
            });
            s.zones.level.reset();
            s.zones.wheel_part = 0;
            s.zones.chain.clear();
            return None;
        };
        // The full-screen game's window is only ever its own rectangle: no parts asked for.
        let parts = parts && id != s.zones.game && !s.card_trees.iter().any(|(w, _)| *w == id);
        // The windows above the hit one that overlap it trim its zones; taken again only
        // when the hit window (or the list) changed, and its zones are asked for then (a
        // request again for the same window and frame changes nothing).
        if s.zones.occluders_for != Some((win_idx, id, bounds)) {
            s.zones.collect_occluders(
                (win_idx, id, bounds),
                list[..win_idx]
                    .iter()
                    .filter(|w| {
                        w.bounds.intersect(&bounds).is_some()
                            && !own.iter().any(|o| o.hwnd.0 as usize as u64 == w.id)
                            && !src.is_desktop(w.id)
                    })
                    .map(|w| w.bounds),
            );
            // "Windows only" asks for no tree: the top-level window is the one level.
            if parts {
                s.zones.page = src.request_at(id, bounds, p);
                // Returning to a window whose gather completed while away:
                // no worker wake is coming. Keep readback off the move itself.
                if src.needs_panels(id)
                    && let Some(first) = own.first()
                {
                    poll_later(first.hwnd);
                }
            }
        } else if parts && s.zones.page.is_some_and(|page| !page.contains(p)) {
            s.zones.page = src.request_at(id, bounds, p);
        }
        // Over the game nothing lights until Space. Its occluders stay collected, so the next
        // move over it takes the fast path above.
        s.zone_log
            .hit
            .get_or_insert_with(|| self.move_at.unwrap_or_else(Instant::now));
        if id == s.zones.dark {
            s.zone_log.blocked = Some("game");
            s.zones.level.reset();
            s.zones.wheel_part = 0;
            s.zones.chain.clear();
            return None;
        }
        Some((win_idx, id, bounds))
    }

    /// The zone the pointer at `p` lights, or none: the default level of the chain under it
    /// ([`ZoneLevel::build`]), or the wheel's level, in the window [`State::zone_hit`]
    /// finds. "Windows only" lights the top-level window alone.
    fn zone_at(&mut self, p: Point) -> Option<Rect> {
        self.pick_zone(p, false)
    }

    /// First-light choices belong to settled hovers alone. Always, Space, a
    /// wheel step from dark and a click before the light use the usual pick.
    fn pick_zone(&mut self, p: Point, hover: bool) -> Option<Rect> {
        let (_, id, bounds) = self.zone_hit(p)?;
        let monitor = self
            .layout
            .monitor_at(p)
            .map(|m| (m.bounds, m.scale_percent));
        let parts = self.rectangle_zones == RectangleZones::Parts;
        let s = self.session.as_mut()?;
        let src = self.zone_source.as_ref()?;
        // `near`: where the walk ended, inside a row it picked across a gap beside `p`.
        // The game's window has no tree: its parts are never asked for ([`State::zone_hit`]).
        let tree = if parts {
            zone_tree(&s.card_trees, src.as_ref(), id)
        } else {
            None
        };
        let near = match tree {
            Some(tree) => tree.chain_into(p, &mut s.zones.chain),
            None => {
                s.zones.chain.clear();
                s.zones.chain.push(Zone {
                    rect: bounds,
                    kind: ZoneKind::Window,
                    depth: 0,
                    raw_depth: 0,
                    control: 0,
                });
                p
            }
        };
        // A chain is nested inside its root (the tree's window, which need not be the
        // listed frame). Only a root spanning a monitor edge needs clipping: parts clip to
        // the pointer's monitor, while the top-level window clips to the virtual desktop
        // (matching `Selection::set_zone`, so off-screen windows stay consistent with the
        // lit rect for wheel steps, near-collapse, occlusion and step-up holds). A level
        // reached across a gap must still hold the pointer or the end of the walk after
        // the clip.
        if let Some((m, _)) = monitor
            && let Some(root) = s.zones.chain.first().map(|z| z.rect)
            && root.intersect(&m) != Some(root)
        {
            let vb = self.layout.virtual_bounds();
            s.zones.chain.retain_mut(|z| {
                if z.kind == ZoneKind::Window {
                    let Some(r) = z.rect.intersect(&vb) else {
                        return false;
                    };
                    z.rect = r;
                    return true;
                }
                let Some(r) = z.rect.intersect(&m) else {
                    return false;
                };
                z.rect = r;
                zone_large_enough(&r) && (r.contains(p) || r.contains(near))
            });
        }
        let scale = s.zones.scale_for(monitor.map_or(100, |(_, scale)| scale));
        // Unclipped levels already meet the worker's size floor. Trim in
        // place, checking bridged levels at the nearest pixel inside them.
        if !s.zones.occluders.is_empty() {
            s.zones.uncovered.clone_from(&s.zones.chain);
            s.zones.uncovered_at = near;
            s.zones.clip_chain(id, p, scale, None);
        }
        let first = !s.zones.following();
        let zones = &mut s.zones;
        let held = zones.level.expanded_hold(p);
        let picked = if hover {
            zones
                .level
                .build_for_hover(&mut zones.chain, scale, p, first)
        } else {
            zones.level.build(&mut zones.chain, scale)
        };
        // A wheel choice on another branch is absent from the ordinary
        // walk. Check it again only while the pointer stays inside it.
        if let Some(previous) = held
            && zones.occluders.is_empty()
            && let Some(tree) = tree
            && let Some(choice) =
                zones
                    .level
                    .restore_wheel(previous, tree, p, scale, &mut zones.chain)
        {
            return Some(choice.rect);
        }
        picked.map(|z| z.rect)
    }

    /// Tests the hover again where the pointer last was, with no move (zones came in,
    /// Ctrl went down or up), and paints when that changed what shows. With
    /// [`ZonesLight::Settled`] the pace takes no sample: a zone lights only where the
    /// pointer has settled since it moved, and one that may not show goes.
    pub(super) fn refresh_zone(&mut self) {
        let Some(s) = &self.session else { return };
        if s.zones.ctrl_at.is_some() {
            return;
        }
        let Some(p) = s.last_pointer else { return };
        let changed = if self.zones_light == ZonesLight::Always || s.press.is_some() {
            self.hover_zone(p)
        } else if s.zones.following() && self.zones_on(s) {
            let now = Instant::now();
            let zone = self.follow_zone(p);
            let zone = self.held_step_up(zone, now);
            self.light_zone(zone, p, now)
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
        // A click takes a zone or a drag starts: either way the hover starts cold after.
        s.zones.cool();
        s.zones.unseen = None;
        s.zone_log.stop_dark(Instant::now());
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
    pub(super) fn take_unseen_zone(&mut self, p: Point) {
        let Some(s) = &mut self.session else { return };
        let Some(zone) = s.zones.unseen.take() else {
            return;
        };
        s.zones.press_at = None;
        if s.press == Some(Press::Selection) {
            let _ = s.selection.on_pointer(snip_geometry::Pointer::Move(p));
            s.selection.hold_zone(zone);
        }
    }

    /// The wheel (`delta` in Windows' wheel units, up positive) with no button held over a
    /// lit zone: one level larger per notch up, smaller down. With nothing lit yet (the
    /// first light still settling, or no move since the open), the wheel is a zone's intent
    /// all the same: its notch lights the zone at the pointer's last position, warms the
    /// hover and steps from it in the same motion. False when no zone is or can be lit
    /// there (the wheel is not the overlay's then).
    pub(super) fn zone_wheel(&mut self, delta: i32) -> bool {
        let Some(s) = &self.session else {
            return false;
        };
        if s.press.is_some() || s.bar.menu_open() || !self.zones_on(s) {
            return false;
        }
        let unlit = s.selection.zone().is_none();
        if !unlit && s.zones.chain.is_empty() {
            return false;
        }
        // Nothing lit: the zone the notch lights, where the pointer last was (none over the
        // bars, with Ctrl, on bare desktop or over a full-screen game's window).
        let first = match (unlit, s.last_pointer) {
            (false, _) => None,
            (true, Some(p)) => match self.zone_at(p) {
                Some(zone) => Some((zone, p)),
                None => return false,
            },
            (true, None) => return false,
        };
        let Some(s) = &mut self.session else {
            return false;
        };
        // The wheel is in use: late parts never change what it shows (part of a notch too).
        s.zones.late = None;
        // A smooth wheel reports parts of a notch: they add up, and a turn back starts over.
        if (s.zones.wheel_part > 0) != (delta > 0) {
            s.zones.wheel_part = 0;
        }
        s.zones.wheel_part += delta;
        let notches = s.zones.wheel_part / NOTCH;
        if notches == 0 {
            s.zones.chosen_at_rest = !unlit;
            return true;
        }
        s.zones.wheel_part -= notches * NOTCH;
        let mut changed = false;
        if let Some((zone, p)) = first {
            s.zones.opened_at = None;
            changed = self.light_zone(Some(zone), p, Instant::now());
        }
        let Some(s) = &mut self.session else {
            return false;
        };
        // Nor what the notch lit first.
        s.zones.late = None;
        s.zones.chosen_at_rest = true;
        let held_step_up = s.zones.step_up.is_some();
        let lit = s.selection.zone();
        // A delivery invalidates the hit test but leaves the resting light alone.
        // Rebuild on an explicit step so even a late part is reachable right away.
        if s.zones.occluders_for.is_none()
            && let Some(p) = s.last_pointer
        {
            self.zone_at(p);
        }
        let Some(s) = &mut self.session else {
            return false;
        };
        // Keep the repaired chain under other windows and the special
        // first upward step from a held child. Else an explicit notch can
        // reach whole page parts that cross the ordinary nested chain.
        if !held_step_up
            && self.rectangle_zones == RectangleZones::Parts
            && s.zones.occluders.is_empty()
            && let (Some(id), Some(p), Some(src)) =
                (s.zones.window, s.last_pointer, &self.zone_source)
            && let Some(tree) = zone_tree(&s.card_trees, src.as_ref(), id)
        {
            let scale = s.zones.scale_for(self.layout.nearest(p).scale_percent);
            s.zones
                .level
                .expand_wheel(tree, p, scale, &mut s.zones.chain);
        }
        let picked = match lit {
            Some(r) if held_step_up && !s.zones.chain.iter().any(|z| z.rect == r) => {
                if notches > 0 {
                    // During a step-up hold, `r` is a held child whose parent is the
                    // current default under the pointer: the first notch up lands on
                    // that parent instead of skipping past it.
                    s.zones.level.pick(&s.zones.chain).and_then(|parent| {
                        s.zones
                            .level
                            .wheel_from(&s.zones.chain, parent.rect, notches - 1)
                    })
                } else {
                    // The held child cannot step down here. Keep its original
                    // deadline so an up notch or the timer can still pick the parent.
                    return true;
                }
            }
            Some(r) => s.zones.level.wheel_from(&s.zones.chain, r, notches),
            None => None,
        };
        s.zones.step_up = None;
        changed |= s.selection.set_zone(picked.map(|z| z.rect));
        // `show_crumbs` calls `show_crumb` -> `redraw`, painting both the new zone and
        // its breadcrumb in one frame instead of presenting an intermediate frame with the
        // old hint.
        if !self.show_crumbs(picked) && changed {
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
        let Some(id) = s.zones.window.filter(|&id| id != s.zones.game) else {
            return;
        };
        let Some(tree) = zone_tree(&s.card_trees, src.as_ref(), id) else {
            return;
        };
        if let Some(targets) = s.zones.new_targets(id, tree) {
            s.magnetic.set_zone_rects(targets);
        }
    }
}

fn zone_tree<'a>(
    cards: &'a [(u64, ZoneTree)],
    src: &'a dyn ZoneProvider,
    id: u64,
) -> Option<&'a ZoneTree> {
    cards
        .iter()
        .find(|(w, _)| *w == id)
        .map(|(_, tree)| tree)
        .or_else(|| src.get(id))
}

pub(crate) mod retained;
