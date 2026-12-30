//! The overlay's colour picker reached from the capture bar's
//! More tools menu, it replaces the capture bar with its own bar and shows a magnifier
//! beside the pointer, with the value under it. Until a colour is fixed the bar shows the
//! one under the pointer, live (its value in the secondary ink, not clickable), from the
//! magnifier's own pixels: a move repaints the magnifier, and the bar only when that colour
//! changes. A click fixes the colour on the bar; clicking its value there copies it.
//!
//! The magnifier needs the frozen screen's pixels at every move. Reading 11 × 11 pixels
//! back from the graphics card at each move would wait for the card each time, so the
//! whole desktop is read back once when the picker opens ([`start_read_without_pointer`], without
//! waiting), and each move then copies its pixels from memory. No move waits for the whole
//! desktop: until it is in, a move reads the 11 × 11 pixels around its point.
//!
//! Opened by its own key ([`Picker::by_key`]) the picker opens with the overlay, the
//! pointer already on the pixel wanted: the 11 × 11 pixels around it are read first. With
//! no dim to ride, its magnifier fades in over 83 ms where it first appears
//! ([`snip_render::LOUPE`]), so the first frame does not wait for them: the magnifier
//! appears at the frame they come in by (with "Animation effects" off, they are waited for
//! and it shows in the first frame). The whole desktop is read once that first frame is
//! out ([`Picker::presented`]). Until the pointer-free picture is in, the magnifier shows
//! the first one, which may hold the pointer right under it; when it comes the pixels are
//! read again ([`Picker::reread`]; the whole desktop's only from then), and a pick before
//! then waits for it.
//!
//! The editor shows the same bar for its colour picker; the functions at the end run it in
//! both windows.

use std::time::{Duration, Instant};

use snip_capture::{Frozen, Readback, start_read_without_pointer};
use snip_geometry::{Bitmap, Layout, Point, Rect, Region, Selection};
use snip_render::{
    Bar, BarResponse, Cells, ColorFormat, ControlId, ControlState, LOUPE, MAGNIFIER_CELLS,
    Magnifier, MagnifierView, MenuKey, Presence, Readout, cells_around, magnifier,
};
use snip_settings::PickerCopyFormat;
use tracing::{info, warn};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_ESCAPE, VK_RETURN, VK_SPACE, VK_TAB, VK_UP,
};

/// The desktop's pixels.
enum Pixels {
    /// Not asked for yet: by its key the picker asks once its first frame is out, or, while
    /// the pointer-free picture is on its way, once it is in ([`Picker::presented`],
    /// [`Picker::reread`]).
    Later,
    /// On their way back from the graphics card.
    Reading(Readback),
    /// In memory: the virtual desktop's, its top-left at the picker's `origin`.
    Ready(Bitmap),
    /// They could not be read: the picker shows no magnifier and picks no colour.
    Failed,
}

/// The [`MAGNIFIER_CELLS`]² pixels around a point, read ahead of the desktop's.
enum Around {
    /// On their way back from the graphics card: the pixels of the virtual desktop from
    /// `origin` on.
    Reading { read: Readback, origin: Point },
    /// In, as [`cells_around`] gives them.
    Ready(Bitmap),
}

/// The colour picker while it is open.
pub(crate) struct Picker {
    /// The capture bar it replaced, shown again by Back.
    pub(crate) capture_bar: Bar,
    /// An empty selection, shown instead of the session's while picking: the selection,
    /// its marks, Quick markup's toolbar and drawing stay as they are, unseen.
    pub(crate) blank: Selection,
    /// How the value is written.
    pub(crate) format: ColorFormat,
    /// The colour on the bar (`[b, g, r, a]`; alpha 0: none yet), fixed by a click (or
    /// Enter).
    pub(crate) color: [u8; 4],
    /// The colour under the pointer as the magnifier last showed it (alpha 0: none yet):
    /// the bar shows it until a colour is fixed ([`Picker::live`]).
    live: [u8; 4],
    /// The magnifier and the pixels it shows, while the pointer is on the screen (not on
    /// the bar).
    shown: Option<(Magnifier, Bitmap)>,
    /// Where the desktop's pixels start: the virtual desktop's top-left.
    origin: Point,
    pixels: Pixels,
    /// The pixels around a point, read ahead of the whole desktop's (where the picker opened
    /// by its key, then where the pointer last went): they serve that point until the
    /// desktop's pixels are in.
    around: Option<(Point, Around)>,
    /// Where the pointer last was on the screen ([`Picker::follow`]): the magnifier shows
    /// there once its pixels are in ([`Picker::poll`]).
    at: Option<Point>,
    /// Opened from the capture bar's More tools: Back (and Esc) return to it. Opened by its
    /// own key there is no capture bar to return to: no Back, and Esc closes the overlay.
    pub(crate) can_return: bool,
    /// Fade only on crossing between the bar and the picture, never on a move.
    fade: MagnifierFade,
    /// One compositor refresh of the bar's monitor: used as a one-refresh head start for
    /// the key-opened magnifier's fade-in so the frame its pixels arrive already paints it.
    frame_period: Duration,
    /// Timestamp recorded when the magnifier first appeared (for deterministic tests).
    #[cfg(test)]
    magnifier_first_at: Option<Instant>,
}

/// Only the last 11 by 11 cells stay for the exit. Hit testing and sampling use
/// the live cells alone. The editor and capture screen share this transition.
pub(crate) struct MagnifierFade {
    presence: Presence,
    leaving: Option<(Magnifier, Bitmap)>,
}

impl MagnifierFade {
    pub(crate) fn new(animations: bool) -> Self {
        Self {
            presence: Presence::new(LOUPE, animations),
            leaving: None,
        }
    }

    pub(crate) fn set_enabled(&mut self, on: bool) {
        self.presence.set_enabled(on);
        if !on {
            self.leaving = None;
        }
    }

    pub(crate) fn enter(&mut self, now: Instant, lead: Duration) {
        // Give the first pixels a head start, but never backdate a reversal.
        let since = if self.presence.running(now) {
            now
        } else {
            now.checked_sub(lead).unwrap_or(now)
        };
        self.leaving = None;
        self.presence.set(true, since);
    }

    pub(crate) fn leave(&mut self, image: (Magnifier, Bitmap), now: Instant) {
        self.presence.set(false, now);
        self.leaving = self.running(now).then_some(image);
    }

    pub(crate) fn running(&self, now: Instant) -> bool {
        self.presence.running(now)
    }

    pub(crate) fn view<'a>(
        &'a self,
        live: Option<&'a (Magnifier, Bitmap)>,
        now: Instant,
    ) -> Option<MagnifierView<'a>> {
        let (m, cells) = live.or(self.leaving.as_ref())?;
        let opacity = match self.presence.at(now) {
            Some(pose) => pose.opacity,
            None if live.is_some() => 1.0,
            None => return None,
        };
        if cells.size.w != snip_render::MAGNIFIER_CELLS {
            return None;
        }
        Some(MagnifierView {
            magnifier: *m,
            cells: Cells::Pixels(cells),
            readout: Readout::Colour,
            opacity,
        })
    }
}

impl Picker {
    /// Opens the picker over `frozen` (the screen of `layout`), in place of `capture_bar`,
    /// and starts reading the desktop's pixels back.
    pub(crate) fn new(
        frozen: &Frozen,
        layout: &Layout,
        capture_bar: Bar,
        blank: Selection,
        format: ColorFormat,
    ) -> Picker {
        let pixels = read(frozen, layout.virtual_bounds());
        Picker::with(layout, capture_bar, blank, format, pixels)
    }

    fn with(
        layout: &Layout,
        capture_bar: Bar,
        blank: Selection,
        format: ColorFormat,
        pixels: Pixels,
    ) -> Picker {
        let bounds = layout.virtual_bounds();
        Picker {
            capture_bar,
            blank,
            format,
            color: [0; 4],
            live: [0; 4],
            shown: None,
            origin: Point {
                x: bounds.left,
                y: bounds.top,
            },
            pixels,
            around: None,
            at: None,
            can_return: true,
            fade: MagnifierFade::new(false),
            frame_period: Duration::ZERO,
            #[cfg(test)]
            magnifier_first_at: None,
        }
    }

    /// A picker opened in place may be returning before its last fade finished.
    pub(crate) fn resume(
        &mut self,
        on: bool,
        period: Duration,
        leaving: Option<Box<MagnifierFade>>,
    ) {
        if let Some(fade) = leaving {
            self.fade = *fade;
        }
        self.fade.set_enabled(on);
        self.frame_period = period;
    }

    /// Opens the picker by its own key, with the overlay over `frozen` just frozen: no Back
    /// ([`Picker::can_return`]). The 11 × 11 pixels around `at` are started ahead of Frame 1
    /// (tried twice):
    /// with `animations` (Windows' "Animation effects") off they are waited for so the
    /// magnifier shows in Frame 1; with `animations` on they are not waited for, and show on
    /// Frame 1 if ready by paint time or on the frame they arrive ([`Picker::poll`]). Only
    /// the whole desktop's readback stays deferred until after Frame 1 ([`Picker::presented`]).
    #[allow(
        clippy::too_many_arguments,
        reason = "internal key-opened picker state"
    )]
    pub(crate) fn by_key(
        frozen: &Frozen,
        layout: &Layout,
        capture_bar: Bar,
        blank: Selection,
        format: ColorFormat,
        at: Option<Point>,
        animations: bool,
        frame_period: Duration,
    ) -> Picker {
        let start = |at| start_around(frozen, layout, at);
        let around = at.and_then(|at| Some((at, start(at).or_else(|| start(at))?)));
        let mut picker = Picker {
            around,
            at,
            can_return: false,
            fade: MagnifierFade::new(animations),
            frame_period,
            ..Picker::with(layout, capture_bar, blank, format, Pixels::Later)
        };
        if !animations {
            picker.settle_around(true);
        }
        picker
    }

    /// A frame of the picker opened by its key is out, over `frozen` (the screen of
    /// `layout`): the whole desktop's pixels are asked for, unless they were, or the
    /// pointer-free picture is still on its way ([`Picker::reread`] asks for them then).
    /// True when the magnifier waits for them, its own pixels not read: it needs a frame to
    /// show in ([`Picker::poll`]).
    pub(crate) fn presented(&mut self, frozen: &Frozen, layout: &Layout) -> bool {
        if !matches!(self.pixels, Pixels::Later) || frozen.clean_pending() {
            return false;
        }
        self.pixels = read(frozen, layout.virtual_bounds());
        self.waits_for_desktop()
    }

    /// Whether the magnifier has a place but no pixels until the whole desktop's come in.
    fn waits_for_desktop(&self) -> bool {
        self.shown.is_none() && self.at.is_some() && matches!(self.pixels, Pixels::Reading(_))
    }

    /// The frozen screen changed (the pointer-free picture came in): its pixels are read
    /// again, those around the pointer at `at` first and waited for, and the magnifier
    /// shows them at once, still where it was, without fading in again.
    pub(crate) fn reread(&mut self, frozen: &Frozen, layout: &Layout, at: Option<Point>) {
        self.around =
            at.and_then(|at| read_around(frozen, layout, at).map(|c| (at, Around::Ready(c))));
        // A pick may have waited for just one monitor. Refresh the magnifier
        // now, but wait for the remaining answers before reading every pixel.
        // Keep the whole-screen fallback if the small read failed.
        self.pixels = if self.around.is_some() && frozen.clean_pending() {
            Pixels::Later
        } else {
            read(frozen, layout.virtual_bounds())
        };
        self.follow(at, layout, Some(frozen));
    }

    /// Before a frame: the pixels read ahead around the pointer (or the whole desktop's
    /// pixels after a failed small read) came in, without waiting for them. True when the
    /// magnifier now shows (or shows other pixels).
    pub(crate) fn poll(&mut self, layout: &Layout) -> bool {
        let reading = |p: &Picker| matches!(p.around, Some((_, Around::Reading { .. })));
        if reading(self) {
            self.settle_around(false);
            if reading(self) {
                return false;
            }
            return self.follow(self.at, layout, None);
        }
        if self.shown.is_none()
            && self.at.is_some()
            && matches!(self.pixels, Pixels::Reading(_) | Pixels::Ready(_))
            && self.desktop(false).is_some()
        {
            return self.follow(self.at, layout, None);
        }
        false
    }

    /// The pixels read ahead around a point, taken once the graphics card has copied them
    /// (with `wait`, waited for). Gone when they could not be read.
    fn settle_around(&mut self, wait: bool) {
        let Some((at, Around::Reading { read, origin })) = &mut self.around else {
            return;
        };
        let (at, origin) = (*at, *origin);
        let got = if wait {
            read.wait().map(Some)
        } else {
            read.poll()
        };
        match got {
            Ok(None) => {}
            Ok(Some(picture)) => {
                let cells = cells_around(&picture.bitmap, origin, at);
                self.around = Some((at, Around::Ready(cells)));
            }
            Err(e) => {
                warn!("colour picker: cannot read the pixels at the pointer: {e}");
                self.around = None;
            }
        }
    }

    /// The desktop's pixels, if the graphics card has copied them (with `wait`, waiting for
    /// it).
    fn desktop(&mut self, wait: bool) -> Option<&Bitmap> {
        if let Pixels::Reading(r) = &mut self.pixels {
            let got = if wait { r.wait().map(Some) } else { r.poll() };
            match got {
                Ok(None) => {}
                Ok(Some(picture)) => {
                    info!(
                        w = picture.bitmap.size.w,
                        h = picture.bitmap.size.h,
                        "colour picker: the screen's pixels are in"
                    );
                    self.pixels = Pixels::Ready(picture.bitmap);
                }
                Err(e) => {
                    warn!("colour picker: cannot read the screen back: {e}");
                    self.pixels = Pixels::Failed;
                }
            }
        }
        if matches!(self.pixels, Pixels::Ready(_)) {
            self.around = None;
        }
        match &self.pixels {
            Pixels::Ready(b) => Some(b),
            Pixels::Later | Pixels::Reading(_) | Pixels::Failed => None,
        }
    }

    /// The pixels around `at`, the pixel under it in the middle; `None` without pixels.
    /// Never waits for the whole desktop's (unless there is no `frozen` to read around
    /// `at` from, and `wait`): until they are in, those read ahead around `at` serve it,
    /// or the 11 × 11 pixels around it are read and waited for. Without `wait`, pixels
    /// read ahead around `at` and still on their way give `None` (the magnifier shows once
    /// they are in, [`Picker::poll`]).
    fn cells(
        &mut self,
        at: Point,
        frozen: Option<&Frozen>,
        layout: &Layout,
        wait: bool,
    ) -> Option<Bitmap> {
        let origin = self.origin;
        if let Some(desktop) = self.desktop(wait && frozen.is_none()) {
            return Some(cells_around(desktop, origin, at));
        }
        if self.around.as_ref().is_some_and(|(p, _)| *p == at) {
            self.settle_around(wait);
            match &self.around {
                Some((_, Around::Ready(cells))) => return Some(cells.clone()),
                Some((_, Around::Reading { .. })) => return None,
                // They could not be read: read again.
                None => {}
            }
        }
        let cells = read_around(frozen?, layout, at)?;
        self.around = Some((at, Around::Ready(cells.clone())));
        Some(cells)
    }

    /// The pointer is at `at` on the screen (`None`: on the bar, or gone) of `layout`, frozen
    /// in `frozen`: the magnifier follows it. True when the magnifier moved, appeared, went
    /// or shows other pixels.
    pub(crate) fn follow(
        &mut self,
        at: Option<Point>,
        layout: &Layout,
        frozen: Option<&Frozen>,
    ) -> bool {
        self.at = at;
        let changed = if let (Some(at), Pixels::Ready(desktop), Some((panel, cells))) =
            (at, &self.pixels, &mut self.shown)
        {
            let m = layout.nearest(at);
            let next = magnifier(at, m.bounds, m.scale_percent);
            let pixels = refresh_cells(desktop, self.origin, at, cells);
            let moved = *panel != next;
            *panel = next;
            pixels || moved
        } else {
            let next = at.and_then(|at| {
                let cells = self.cells(at, frozen, layout, false)?;
                let m = layout.nearest(at);
                Some((magnifier(at, m.bounds, m.scale_percent), cells))
            });
            let changed = next != self.shown;
            if self.shown.is_none() && next.is_some() {
                let now = Instant::now();
                self.fade.enter(now, self.frame_period);
                #[cfg(test)]
                {
                    self.magnifier_first_at = Some(now);
                }
            }
            if next.is_none()
                && let Some(old) = self.shown.take()
            {
                self.fade.leave(old, Instant::now());
            }
            self.shown = next;
            changed
        };
        if let Some((_, cells)) = &self.shown {
            let c = centre(cells);
            if c[3] > 0 {
                self.live = c;
            }
        }
        changed
    }

    /// A click (or Enter) with the pointer at `at` (on the screen of `layout`, frozen in
    /// `frozen`): the colour there is fixed. Returns `None` when no valid colour could be
    /// sampled (leaving `self.color` untouched), `Some(true)` when the fixed colour changed,
    /// or `Some(false)` when the same colour was sampled again.
    pub(crate) fn fix(
        &mut self,
        at: Point,
        frozen: Option<&Frozen>,
        layout: &Layout,
    ) -> Option<bool> {
        let c = match &self.pixels {
            Pixels::Ready(desktop) => desktop_pixel(desktop, self.origin, at)?,
            _ => centre(&self.cells(at, frozen, layout, true)?),
        };
        if c[3] == 0 {
            return None;
        }
        let changed = c != self.color;
        self.color = c;
        Some(changed)
    }

    /// The magnifier as the overlay paints it at `now`, while it shows.
    pub(crate) fn view(&self, now: Instant) -> Option<MagnifierView<'_>> {
        self.fade.view(self.shown.as_ref(), now)
    }

    pub(crate) fn set_enabled(&mut self, on: bool) {
        self.fade.set_enabled(on);
    }

    /// Back to the capture bar. Keep only the fading cells, never the desktop.
    pub(crate) fn take_fade(&mut self, now: Instant) -> Option<Box<MagnifierFade>> {
        if let Some(old) = self.shown.take() {
            self.fade.leave(old, now);
        }
        self.fade
            .running(now)
            .then(|| Box::new(std::mem::replace(&mut self.fade, MagnifierFade::new(false))))
    }

    /// Whether the magnifier still fades at `now`, or its pixels are on their way: it
    /// needs a frame at every refresh.
    pub(crate) fn magnifier_moving(&self, now: Instant) -> bool {
        self.fade.running(now)
            || matches!(self.around, Some((_, Around::Reading { .. })))
            || self.waits_for_desktop()
    }

    /// Timestamp recorded when the magnifier first appeared.
    #[cfg(test)]
    pub(crate) fn magnifier_first_at(&self) -> Option<Instant> {
        self.magnifier_first_at
    }

    /// Whether the whole desktop's pixels are in memory (not still on their way).
    #[cfg(test)]
    pub(crate) fn desktop_in(&self) -> bool {
        matches!(self.pixels, Pixels::Ready(_))
    }

    /// Whether the initial 11 x 11 (`around`) and whole-desktop (`desktop`) readbacks have
    /// been queued yet.
    #[cfg(test)]
    pub(crate) fn readbacks_started(&self) -> (bool, bool) {
        (self.around.is_some(), !matches!(self.pixels, Pixels::Later))
    }

    /// Simulates a whole-desktop readback failure for tests.
    #[cfg(test)]
    pub(crate) fn fail_desktop_for_test(&mut self) {
        self.pixels = Pixels::Failed;
    }

    /// Causes the next `count` calls to `start_around` on this thread to fail, for testing
    /// recovery without pointer movement.
    #[cfg(test)]
    pub(crate) fn fail_start_around_for_test(count: u32) {
        FAIL_START_AROUND.with(|c| c.set(count));
    }

    /// The colour under the pointer the bar shows while none is fixed; `None` once one
    /// is, or before the magnifier has shown a pixel.
    pub(crate) fn live(&self) -> Option<[u8; 4]> {
        (self.color[3] == 0 && self.live[3] > 0).then_some(self.live)
    }

    /// The colour's value as the bar shows it, or `None` without a colour.
    pub(crate) fn value(&self) -> Option<String> {
        (self.color[3] > 0).then(|| self.format.text(self.color))
    }
}

/// One pixel from the desktop already in memory, in virtual screen coordinates.
fn desktop_pixel(desktop: &Bitmap, origin: Point, at: Point) -> Option<[u8; 4]> {
    let x = u32::try_from(i64::from(at.x) - i64::from(origin.x)).ok()?;
    let y = u32::try_from(i64::from(at.y) - i64::from(origin.y)).ok()?;
    desktop.pixel(x, y)
}

/// Refresh the same cell bitmap as the pointer moves. Clip once to the virtual
/// desktop, copying a row at a time and keeping off-screen cells transparent.
fn refresh_cells(source: &Bitmap, origin: Point, at: Point, cells: &mut Bitmap) -> bool {
    const N: usize = MAGNIFIER_CELLS as usize;
    let mut next = [0; N * N * 4];
    let (width, height) = (i64::from(source.size.w), i64::from(source.size.h));
    let n = i64::from(MAGNIFIER_CELLS);
    let x = i64::from(at.x) - i64::from(origin.x) - n / 2;
    let y = i64::from(at.y) - i64::from(origin.y) - n / 2;
    let left = x.max(0);
    let right = (x + n).min(width);
    if left < right {
        let bytes = ((right - left) * 4) as usize;
        for row in y.max(0)..(y + n).min(height) {
            let from = ((row * width + left) * 4) as usize;
            let to = (((row - y) * n + left - x) * 4) as usize;
            next[to..to + bytes].copy_from_slice(&source.bgra[from..from + bytes]);
        }
    }
    if cells.bgra == next {
        return false;
    }
    cells.bgra.copy_from_slice(&next);
    true
}

/// The pixel in the middle of `cells`.
fn centre(cells: &Bitmap) -> [u8; 4] {
    cells
        .pixel(cells.size.w / 2, cells.size.h / 2)
        .unwrap_or_default()
}

#[cfg(test)]
thread_local! {
    static FAIL_START_AROUND: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The [`MAGNIFIER_CELLS`]² pixels of `frozen` around `at`, on their way back from the
/// graphics card; `None` when they cannot be read.
fn start_around(frozen: &Frozen, layout: &Layout, at: Point) -> Option<Around> {
    #[cfg(test)]
    if FAIL_START_AROUND.with(|c| {
        let n = c.get();
        if n > 0 {
            c.set(n - 1);
            true
        } else {
            false
        }
    }) {
        return None;
    }
    let half = (MAGNIFIER_CELLS / 2) as i32;
    let around = Rect {
        left: at.x - half,
        top: at.y - half,
        right: at.x + half + 1,
        bottom: at.y + half + 1,
    };
    let part = around.intersect(&layout.virtual_bounds())?;
    let read = start_read_without_pointer(frozen, &Region::Rect(part))
        .inspect_err(|e| warn!("colour picker: cannot read the pixels at the pointer: {e}"))
        .ok()?;
    let origin = Point {
        x: part.left,
        y: part.top,
    };
    Some(Around::Reading { read, origin })
}

/// [`start_around`], waited for: the pixels as [`cells_around`] gives them.
fn read_around(frozen: &Frozen, layout: &Layout, at: Point) -> Option<Bitmap> {
    let Around::Reading { mut read, origin } = start_around(frozen, layout, at)? else {
        return None;
    };
    let picture = read
        .wait()
        .inspect_err(|e| warn!("colour picker: cannot read the pixels at the pointer: {e}"))
        .ok()?;
    Some(cells_around(&picture.bitmap, origin, at))
}

fn read(frozen: &Frozen, bounds: Rect) -> Pixels {
    match start_read_without_pointer(frozen, &Region::Rect(bounds)) {
        Ok(r) => Pixels::Reading(r),
        Err(e) => {
            warn!("colour picker: cannot read the screen back: {e}");
            Pixels::Failed
        }
    }
}

// ---------- The picker's bar, the overlay's and the editor's ----------
//
// Both windows show the same bar ([`snip_render::color_picker_bar`]; the editor's placed by
// [`snip_render::editor_picker_bar`]) and these functions run it in both, so it looks and
// answers the same in each.

/// The picker's bar `fresh`, made again for `color`, `format` and "Copy on click" (`on`),
/// with the buttons' looks of `old`, the bar it replaces: a value that changed format, or
/// that can now be clicked, starts at rest; the toggle shows `on`. A bar of other buttons
/// keeps none.
pub(crate) fn bar_again(
    old: &Bar,
    fresh: Bar,
    color: [u8; 4],
    format: ColorFormat,
    on: bool,
) -> Bar {
    if old.controls.len() != fresh.controls.len() {
        return fresh;
    }
    let mut b = fresh.with_states_of(old);
    let value = format.value_id();
    if let Some(c) = b.controls.iter_mut().find(|c| c.id == value) {
        if color[3] == 0 {
            c.state = ControlState::Disabled;
        } else if c.state == ControlState::Disabled {
            c.state = ControlState::Normal;
        }
    }
    if let Some(c) = b
        .controls
        .iter_mut()
        .find(|c| c.id == ControlId::CopyOnClick)
    {
        if on {
            c.state = ControlState::Checked;
        } else if c.state == ControlState::Checked {
            c.state = ControlState::Normal;
        }
    }
    b
}

/// The bar shows `c` as its value's colour, in place (no new bar): the live colour under
/// the pointer, while none is fixed. True when it changed.
pub(crate) fn show_colour(bar: &mut Bar, c: [u8; 4]) -> bool {
    let value = bar
        .ink
        .iter_mut()
        .find(|(id, _)| matches!(id, ControlId::HexValue | ControlId::RgbValue));
    match value {
        Some((_, ink)) if *ink != c => {
            *ink = c;
            true
        }
        _ => false,
    }
}

/// The format "Copy on click" copies in: the setting's, or with `last` the format of the
/// value last copied by hand from the bar (`last_copied`).
pub(crate) fn copy_format(setting: PickerCopyFormat, last_copied: ColorFormat) -> ColorFormat {
    match setting {
        PickerCopyFormat::Last => last_copied,
        PickerCopyFormat::Hex => ColorFormat::Hex,
        PickerCopyFormat::Rgb => ColorFormat::Rgb,
    }
}

/// What a key did on the picker's bar ([`bar_key`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BarKey {
    /// Not one of the bar's keys.
    NotMine,
    /// The bar used it (its menu or its focus changed): paint it again.
    Used,
    /// A button or a menu item acts.
    Activate(ControlId),
    /// Enter with no button focused: the colour under the pointer is picked ("Press
    /// "Enter" to select a colour").
    Pick,
    /// Esc with the menu closed: Back.
    Back,
}

/// Virtual-key `vk` (`shift` and `alt` held or not) on the picker's `bar`, keyboard focus
/// on `focus`: Esc closes its menu, else goes Back; Enter picks the colour under the
/// pointer unless a button has the focus (Space or Enter then acts on it, a drop-down's
/// opening its menu); Alt+Down opens or closes the focused drop-down's menu; the arrows
/// move in the open menu; Tab and Shift+Tab move the focus. Other keys are not the bar's.
pub(crate) fn bar_key(
    bar: &mut Bar,
    focus: &mut Option<ControlId>,
    vk: u16,
    shift: bool,
    alt: bool,
) -> BarKey {
    let response = |r: BarResponse| match r {
        BarResponse::Activated(id) => BarKey::Activate(id),
        BarResponse::Handled | BarResponse::Ignored => BarKey::Used,
    };
    let menu_open = bar.menu_open();
    match vk {
        v if v == VK_ESCAPE.0 => {
            if menu_open {
                bar.key(*focus, MenuKey::Escape);
                BarKey::Used
            } else {
                BarKey::Back
            }
        }
        v if v == VK_RETURN.0 || v == VK_SPACE.0 => {
            let key = if v == VK_RETURN.0 {
                MenuKey::Enter
            } else {
                MenuKey::Space
            };
            if menu_open || focus.is_some_and(|f| bar.is_dropdown(f)) {
                response(bar.key(*focus, key))
            } else if let Some(id) = *focus {
                BarKey::Activate(id)
            } else if key == MenuKey::Enter {
                BarKey::Pick
            } else {
                BarKey::Used
            }
        }
        v if v == VK_DOWN.0 && alt => response(bar.key(*focus, MenuKey::AltDown)),
        v if (v == VK_UP.0 || v == VK_DOWN.0) && menu_open => {
            let key = if v == VK_UP.0 {
                MenuKey::Up
            } else {
                MenuKey::Down
            };
            bar.key(*focus, key);
            BarKey::Used
        }
        v if v == VK_TAB.0 => {
            // Tab leaves an open menu from its button, picking nothing.
            if menu_open {
                *focus = Some(bar.menu.button);
                bar.close_menu();
            }
            *focus = Some(bar.next_focus(*focus, shift));
            BarKey::Used
        }
        _ => BarKey::NotMine,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_geometry::{Mode, Monitor, MonitorId};

    fn ready() -> (Picker, Layout) {
        let monitor = |id, left, top, scale_percent| Monitor {
            id: MonitorId(id),
            bounds: Rect {
                left,
                top,
                right: left + 640,
                bottom: 320,
            },
            scale_percent,
            hdr: false,
        };
        let layout = Layout::new(vec![monitor(1, -640, -64, 100), monitor(2, 0, 0, 150)]).unwrap();
        let mut desktop = Bitmap::new(layout.virtual_bounds().size());
        for (i, p) in desktop.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i % 1280, i / 1280);
            if x < 640 || y >= 64 {
                *p = [x as u8, y as u8, 7, 255];
            }
        }
        let format = ColorFormat::Hex;
        let bar = snip_render::color_picker_bar(&layout.monitors()[0], [0; 4], format, false);
        let blank = Selection::new(Mode::Rectangle, layout.clone(), Vec::new(), 4);
        (
            Picker::with(&layout, bar, blank, format, Pixels::Ready(desktop)),
            layout,
        )
    }

    #[test]
    fn magnifier_turns_from_live_opacity_and_stops_with_effects_off() {
        let (mut picker, layout) = ready();
        let lead = Duration::from_secs_f64(1.0 / 60.0);
        picker.resume(true, lead, None);
        let point = Some(Point { x: 60, y: 30 });
        picker.follow(point, &layout, None);
        let start = picker.magnifier_first_at().unwrap();
        let first = picker.view(start).unwrap().opacity;
        assert_eq!(
            first,
            lead.as_secs_f32() / snip_render::MOVING_FADE.as_secs_f32()
        );
        let leaving = start + snip_render::MOVING_FADE;
        let fade = picker.take_fade(leaving).unwrap();
        let halfway = leaving + snip_render::CLOSE / 2;
        assert_eq!(fade.view(None, halfway).unwrap().opacity, 0.5);
        picker.resume(true, lead, Some(fade));
        picker.fade.enter(halfway, lead);
        assert_eq!(picker.fade.presence.at(halfway).unwrap().opacity, 0.5);
        picker.fade.set_enabled(false);
        assert!(!picker.fade.running(halfway));
        assert!(picker.fade.view(None, halfway).is_none());
    }

    #[test]
    fn motion_pass_picker_leaves_a_paint_only_image_over_the_bar() {
        let (mut picker, layout) = ready();
        picker.fade.set_enabled(true);
        let at = Point { x: 60, y: 30 };
        picker.follow(Some(at), &layout, None);
        picker.fade.presence = Presence::shown_at_once(LOUPE, true);
        let start = Instant::now();
        assert!(picker.follow(None, &layout, None));
        let end = Instant::now() + snip_render::CLOSE;
        assert!(picker.shown.is_none());
        assert!(picker.magnifier_moving(start));
        assert_eq!(picker.view(start).unwrap().opacity, 1.0);
        assert!(picker.view(end).is_none());
        assert!(!picker.magnifier_moving(end));
    }

    #[test]
    fn picker_moves_match_fresh_cells_across_seams_edges_and_gaps() {
        let (mut picker, layout) = ready();
        for (x, y) in [
            (-32, 1),
            (-1, 0),
            (0, 0),
            (0, 0),
            (10, -5),
            (639, 319),
            (-640, -64),
        ] {
            let at = Point { x, y };
            let Pixels::Ready(desktop) = &picker.pixels else {
                unreachable!()
            };
            let m = layout.nearest(at);
            let want = (
                magnifier(at, m.bounds, m.scale_percent),
                cells_around(desktop, picker.origin, at),
            );
            let changed = picker.shown.as_ref() != Some(&want);
            assert_eq!(picker.follow(Some(at), &layout, None), changed);
            assert_eq!(picker.shown.as_ref(), Some(&want));
        }
        assert!(picker.follow(None, &layout, None));
        assert!(picker.shown.is_none());
    }

    #[test]
    fn picker_click_reads_the_centre_and_keeps_the_last_colour_on_a_miss() {
        let (mut picker, layout) = ready();
        let at = Point { x: -640, y: -64 };
        assert_eq!(picker.fix(at, None, &layout), Some(true));
        assert_eq!(picker.fix(at, None, &layout), Some(false));
        for (x, y) in [(0, -1), (-641, 10), (640, 1), (i32::MAX, i32::MIN)] {
            assert_eq!(picker.fix(Point { x, y }, None, &layout), None);
            assert_eq!(picker.color, [0, 0, 7, 255]);
        }
    }
}
