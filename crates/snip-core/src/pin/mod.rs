//! Pin to screen: pictures kept on top of everything in their own small windows.
//!
//! [`PinManager`] owns any number of pins. Each is a borderless topmost window
//! ([`window`]) whose picture is held once on the graphics card, copied there from what the
//! overlay or the editor already holds ([`PinManager::pin`], [`snip_render::paint_capture`]),
//! so pinning makes no trip to the processor. One hidden window waits ready
//! ([`PinManager::prepare_spare`]), so a pin shows within a frame of the request.
//!
//! The pin's own input is handled by its window: a drag moves it, Ctrl+wheel (and a
//! touchpad pinch) zooms around the pointer, Shift+wheel and the thumb wheel change the opacity, a middle
//! click resets both, the arrow keys nudge it, a double-click or Esc closes it. A pin can
//! let the mouse through ([`PinManager::set_click_through`]); the last one closed can be
//! brought back ([`PinManager::take_closed`], [`PinManager::restore`]). What the rest of
//! Facet may want to answer (the chrome, the menu) comes out of [`PinManager::take_events`]
//! as [`PinEvent`]s; call it after each message, as Core's loop does. Pins do not survive a
//! restart, are captured like any window and never touch the clipboard.

#[cfg(test)]
mod measure;
mod window;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use snip_draw::Document;
use snip_geometry::{Bitmap, Point, Rect, Region, Size, pin_size};
use snip_render::{Image, PIN_HINT, PIN_THROUGH_TIP, Renderer, paint_capture};
use snip_win::WinError;
use tracing::{info, warn};
use windows::Win32::Foundation::HWND;

use window::{Note, Notes, PinWindow};

/// Whether `hwnd` is a pin's chrome window (which a capture's overlay may hold,
/// [`PinManager::cover`]).
pub(crate) fn is_chrome_window(hwnd: HWND) -> bool {
    window::is_chrome_window(hwnd)
}

/// How many times in all the pins' hint ([`snip_render::PIN_HINT`]) shows; never again once a
/// pin has been zoomed (`[screenshots] pin_hint_shown` counts them).
pub const PIN_HINT_TIMES: u8 = 3;

/// Names one pin for as long as Core runs; never reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PinId(pub u64);

/// Something that happened to a pin, for the pin's chrome and menu (ring, close button,
/// right-click menu; their windows follow the pin) to answer. Points and rects are physical
/// pixels on the virtual desktop.
#[derive(Debug, Clone, PartialEq)]
pub enum PinEvent {
    /// The pointer came over the pin.
    HoverEnter(PinId),
    /// The pointer left the pin.
    HoverLeave(PinId),
    /// A right-click (or Shift+F10, the menu key) on the pin, at `at`: its menu opens there.
    ContextMenu {
        /// The pin.
        id: PinId,
        /// Where the menu opens.
        at: Point,
    },
    /// The pin got (`true`) or lost the keyboard focus.
    Focus {
        /// The pin.
        id: PinId,
        /// Whether it has the focus now.
        focused: bool,
    },
    /// A key the pin itself does not use (all but Esc), while it has the focus: Ctrl+C,
    /// Ctrl+S and the zoom keys are the chrome's to answer.
    Key {
        /// The pin.
        id: PinId,
        /// The virtual-key code.
        vk: u16,
        /// Ctrl was down.
        ctrl: bool,
        /// Shift was down.
        shift: bool,
    },
    /// A drag ended, or a display change moved the pin: it is at `rect` now. (During a
    /// drag the window moves with no event: follow it with [`PinManager::hwnd`].)
    Moved {
        /// The pin.
        id: PinId,
        /// Its window now.
        rect: Rect,
    },
    /// Ctrl+wheel (or [`PinManager::set_zoom`]) zoomed the pin to `zoom` (1.0 is 100 %); its
    /// window is `rect` now.
    Zoomed {
        /// The pin.
        id: PinId,
        /// The zoom.
        zoom: f32,
        /// Its window now.
        rect: Rect,
    },
    /// Shift+wheel, the thumb wheel, a middle click (or [`PinManager::set_opacity`]) set
    /// the pin's opacity, in percent.
    Opacity {
        /// The pin.
        id: PinId,
        /// The opacity.
        percent: u8,
    },
    /// The pin's window is on a monitor of another display scale: the picture keeps its
    /// physical pixels; the chrome takes the new scale.
    DpiChanged {
        /// The pin.
        id: PinId,
        /// The new scale, in percent.
        scale_percent: u32,
    },
    /// The pointer has rested on the pin while hints are left: its hint may show at `at`
    /// (in the pin's window), with [`PinManager::show_hint`].
    Hint {
        /// The pin.
        id: PinId,
        /// The pointer, in the pin's window.
        at: Point,
    },
    /// The pointer has rested on a click-through pin's badge: its tooltip
    /// ([`snip_render::PIN_THROUGH_TIP`]) may show at `at` (in the pin's window), with
    /// [`PinManager::show_through_tip`].
    ThroughTip {
        /// The pin.
        id: PinId,
        /// The pointer, in the pin's window.
        at: Point,
    },
    /// The pin lets the mouse through (`on`) or takes it again
    /// ([`PinManager::set_click_through`], or a click on its badge).
    ClickThrough {
        /// The pin.
        id: PinId,
        /// Whether it lets the mouse through now.
        on: bool,
    },
    /// Ctrl+drag on the pin passed the drag's threshold: its picture is to be dragged out
    /// as a file (the main button is still down; the pin stays where it is).
    DragOut {
        /// The pin.
        id: PinId,
        /// Where the press was, in the pin's window.
        at: Point,
    },
    /// The pin started closing (double-click, Esc, [`PinManager::close`]): its chrome goes
    /// now. Its window fades out by itself.
    Closing(PinId),
    /// The pin is gone.
    Closed(PinId),
}

/// What a pin's menu or keys asked for that needs its PNG ([`PinManager::png`]), kept
/// until the PNG comes when it had not yet ([`PinManager::wait_for_png`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinRequest {
    /// Copy, asked for at the ticket: what is copied while it waits stays.
    Copy(snip_output::ClipTicket),
    /// Save as.
    SaveAs,
    /// Open in editor.
    Edit,
    /// Drag out as a file, the press `at` this point of the pin's window (Ctrl+drag): done
    /// only while the main button is still down.
    DragOut(Point),
}

/// How the pins behave; the defaults are the product's.
#[derive(Debug, Clone, Copy)]
pub struct PinOptions {
    /// Show the windows. Tests that must put nothing on the screen turn it off.
    pub show: bool,
    /// Animate the close; by default Windows' "Animation effects".
    pub animate: Option<bool>,
}

impl Default for PinOptions {
    fn default() -> Self {
        PinOptions {
            show: true,
            animate: None,
        }
    }
}

/// The last pin closed, kept so it can be brought back ([`PinManager::restore`]): its
/// picture as a PNG (not on the graphics card), its window's place, its zoom and opacity.
#[derive(Debug, Clone)]
pub struct ClosedPin {
    /// Restoring starts a new pin for the same picture.
    pub capture: Option<u64>,
    /// The picture.
    pub png: Arc<Vec<u8>>,
    /// The picture came from a file or the clipboard, so its alpha is part of the artwork.
    pub opened_picture: bool,
    /// File name to suggest on transfer, without the original directory.
    pub transfer_name: Option<Arc<str>>,
    /// Its view on the virtual desktop as it closed: the whole picture at its zoom, its
    /// window unless it was zoomed in past its monitor.
    pub rect: Rect,
    /// Its zoom (1.0 is 100 %).
    pub zoom: f32,
    /// Its opacity, in percent.
    pub opacity: u8,
    /// Its drag image, when it had one.
    pub thumb: Option<Arc<Bitmap>>,
}

/// One pin.
struct Pin {
    id: PinId,
    capture: Option<u64>,
    window: PinWindow,
    opened_picture: bool,
    transfer_name: Option<Arc<str>>,
    /// The picture as a PNG, for copying, saving or opening it in the editor; it comes a
    /// little after the pin, from a worker thread ([`PinManager::set_png`]).
    png: PinPng,
    /// The picture scaled down for a drag's image ([`snip_output::drag_thumbnail`]), made
    /// with the PNG.
    thumb: Option<Arc<Bitmap>>,
}

/// An absent picture is either on its way or unavailable. Only the former
/// can keep an action waiting, and only the last action is kept.
#[derive(Default)]
struct PinPng {
    bytes: Option<Arc<Vec<u8>>>,
    waiting: Option<PinRequest>,
    failed: bool,
}

impl PinPng {
    fn wait(&mut self, request: PinRequest) -> bool {
        if self.failed {
            return false;
        }
        self.waiting = Some(request);
        true
    }

    fn finish(&mut self, png: Option<Arc<Vec<u8>>>) -> Option<PinRequest> {
        match png.filter(|bytes| !bytes.is_empty()) {
            Some(bytes) => {
                self.bytes = Some(bytes);
                self.failed = false;
            }
            None if self.bytes.is_none() => self.failed = true,
            None => return None, // A late failure cannot undo a successful delivery.
        }
        self.waiting.take()
    }
}

/// New pins get increasing ids. Rebuilding keeps their order and removals only
/// leave gaps. Keep a short scan for a few pins and the first hit for Close all.
fn pin_index<T>(pins: &VecDeque<T>, id: PinId, mut key: impl FnMut(&T) -> PinId) -> Option<usize> {
    // At twelve pins, a scan averages six or seven comparisons on a hit.
    if pins.len() <= 12 {
        return pins.iter().position(|p| key(p) == id);
    }
    if pins.front().is_some_and(|p| key(p) == id) {
        return Some(0);
    }
    pins.binary_search_by_key(&id, key).ok()
}

/// Owns the pins, on the thread that made it (Core's UI thread), which must run a message
/// loop. Dropping it closes every pin at once.
pub struct PinManager {
    options: PinOptions,
    /// Creation order. Closing them all usually removes the front each time.
    pins: VecDeque<Pin>,
    /// A hidden window with its layer, ready for the next pin.
    spare: Option<PinWindow>,
    /// The windows' notes, read by [`PinManager::take_events`].
    notes: Notes,
    /// The spare was used or deferred while pins were off ([`PinManager::wants_spare`]).
    refill: bool,
    /// Showing a pin's change failed since the last [`PinManager::take_failed`].
    failed: bool,
    /// How many more times the hint may show, shared with the windows, which wait for the
    /// pointer to rest only while some are left.
    hints_left: Rc<Cell<u8>>,
    /// What paints a zoom's label in the zoom's own commit, shared with the windows: the
    /// renderer the chrome is shown with ([`PinManager::show_chrome`], and the like).
    painter: Rc<RefCell<Option<Rc<Renderer>>>>,
    /// The last pin closed, while it can come back: only the latest, never one whose PNG had
    /// not come.
    closed: Option<ClosedPin>,
    next_id: u64,
    /// The pins whose chrome a capture's overlay holds ([`PinManager::cover`]).
    cover: Option<Cover>,
}

/// The chromes a capture's overlay holds: their pins' windows (which keep them for as long as
/// they live, reused or not), and whether they fade back in already.
struct Cover {
    pins: Vec<HWND>,
    back: bool,
    /// Lent at the capture key's prefix, no overlay shown yet ([`PinManager::lend_ahead`]).
    ahead: bool,
}

impl Default for PinManager {
    fn default() -> Self {
        PinManager::new(PinOptions::default())
    }
}

impl PinManager {
    /// No pins, and no spare window yet ([`PinManager::prepare_spare`]).
    pub fn new(options: PinOptions) -> Self {
        PinManager {
            options,
            pins: VecDeque::new(),
            spare: None,
            notes: Rc::new(RefCell::new(VecDeque::new())),
            refill: false,
            failed: false,
            hints_left: Rc::new(Cell::new(0)),
            painter: Rc::new(RefCell::new(None)),
            closed: None,
            next_id: 1,
            cover: None,
        }
    }

    fn animate(&self) -> bool {
        self.options
            .animate
            .unwrap_or_else(snip_win::animations_enabled)
    }

    /// Makes the hidden spare window when there is none, so the next pin only needs its
    /// picture. Call it when the UI thread has a moment (not during an overlay's fade).
    pub fn prepare_spare(&mut self, renderer: &Renderer) {
        if self.spare.as_ref().is_some_and(|w| w.state.destroyed.get()) {
            self.spare = None;
        }
        if self.spare.is_some() {
            return;
        }
        match PinWindow::new(
            renderer,
            &self.notes,
            &self.hints_left,
            &self.painter,
            self.animate(),
        ) {
            Ok(w) => {
                self.spare = Some(w);
                self.refill = false;
            }
            Err(e) => warn!("pin: cannot prepare a window: {e}"),
        }
    }

    /// While pins are off, keep no hidden window or chrome. Let an overlay
    /// return any borrowed chrome before dropping its window.
    pub(crate) fn defer_spare(&mut self) {
        if !self.is_covered() {
            self.spare = None;
            self.refill = true;
        }
    }

    /// Whether [`PinManager::prepare_spare`] should make a window once pins are enabled.
    pub fn wants_spare(&self) -> bool {
        self.refill && self.spare.is_none()
    }

    /// Pins what a capture of `region` shows (virtual-desktop pixels): `parts`, images on
    /// `renderer`'s device placed with their top-left pixel at a point (the frozen
    /// monitors, as [`Renderer::texture_image`] shows them), with `drawing` painted over
    /// them, cut to the region. The pin shows at once at the region's place, at 100 %,
    /// without taking the focus: on top of every topmost window, the closing overlay's
    /// included, whose frozen picture shows the same pixels there, so only the pin's landing
    /// is seen ([`land_on`]); or, with `below` (our own windows), directly under the lowest of
    /// them.
    pub fn pin(
        &mut self,
        renderer: &Renderer,
        parts: &[(&Image, Point)],
        drawing: Option<&Document>,
        region: &Region,
        below: &[isize],
    ) -> Result<PinId, WinError> {
        let bounds = match region {
            Region::Rect(r) => *r,
            Region::Path(p) => p.bounds(),
        };
        let id = PinId(self.next_id);
        let look = Look {
            at: Point {
                x: bounds.left,
                y: bounds.top,
            },
            zoom: 1.0,
            opacity: 100,
            grow_from: None,
            lift: true,
        };
        self.make(renderer, id, parts, drawing, region, below, look)?;
        self.next_id += 1;
        // A new pin while the others are hidden: they all show again.
        self.show_all();
        Ok(id)
    }

    /// Pins what [`PinManager::pin`] would for `region` (here in the parts' own pixels, such
    /// as an editor's picture's), with the picture's top-left pixel at `at` on the virtual
    /// desktop instead of the region's place. With `grow_from` (where the picture shows
    /// now, on the desktop) it grows from there into place as it shows.
    pub fn pin_at(
        &mut self,
        renderer: &Renderer,
        parts: &[(&Image, Point)],
        drawing: Option<&Document>,
        region: &Region,
        at: Point,
        grow_from: Option<Rect>,
    ) -> Result<PinId, WinError> {
        let id = PinId(self.next_id);
        let look = Look {
            at,
            zoom: 1.0,
            opacity: 100,
            grow_from,
            lift: true,
        };
        self.make(renderer, id, parts, drawing, region, &[], look)?;
        self.next_id += 1;
        self.show_all();
        Ok(id)
    }

    /// Makes pin `id` of `region` of `parts` with `drawing`, shown as `look` says, under
    /// the lowest of `below`.
    #[allow(clippy::too_many_arguments, reason = "one pin's full description")]
    fn make(
        &mut self,
        renderer: &Renderer,
        id: PinId,
        parts: &[(&Image, Point)],
        drawing: Option<&Document>,
        region: &Region,
        below: &[isize],
        look: Look,
    ) -> Result<(), WinError> {
        let bounds = match region {
            Region::Rect(r) => *r,
            Region::Path(p) => p.bounds(),
        };
        let size = bounds.size();
        if size.w == 0 || size.h == 0 {
            return Err(WinError::new(
                "pin: an empty picture",
                windows::Win32::Foundation::E_INVALIDARG.0,
            ));
        }
        let started = std::time::Instant::now();
        let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1000.0;
        let spare = self
            .spare
            .as_ref()
            .is_some_and(|w| !w.state.destroyed.get());
        let window = match self.spare.take().filter(|w| !w.state.destroyed.get()) {
            Some(w) => w,
            None => PinWindow::new(
                renderer,
                &self.notes,
                &self.hints_left,
                &self.painter,
                self.animate(),
            )?,
        };
        self.refill = true;
        let animate = self.animate();
        window.reset(id, size, animate);
        window.state.zoom.set(look.zoom);
        window.state.opacity.set(look.opacity);
        let view = pin_rect(look.at, size, look.zoom);
        // A pin brought back zoomed in past its monitor shows only its part there.
        let margin = window
            .state
            .chrome
            .borrow()
            .as_ref()
            .map_or(0, |c| c.layer.margin());
        // The monitors read once: for its monitor, its scale, and its zoom steps after.
        let layout = snip_win::monitors().ok();
        let screen = window::screen_in(layout.as_ref(), view);
        let mut placed = window::place_view(view, screen, margin, look.zoom);
        let rect = placed.window;
        // The frame, laid out first: painting it again (only on a monitor of another scale
        // than the spare's) commits the layer.
        let scale = layout
            .as_ref()
            .map(|l| l.nearest(window::centre(rect)).scale_percent)
            .unwrap_or_else(|| window::scale_of(window.hwnd));
        window.state.screens.replace(layout);
        if let Some(c) = window.state.chrome.borrow().as_ref() {
            // The margin of the monitor's scale, should it differ from the spare's.
            let margin = snip_render::pin_chrome_margin(scale);
            if margin != c.layer.margin() {
                placed = window::place_view(view, screen, margin, look.zoom);
            }
            let chrome_look = window::chrome_look(&window.state);
            // The ring's lift plays from the commit that shows the picture, just below.
            if let Err(e) = c
                .layer
                .layout_frame(renderer, view.size(), placed.around, scale, chrome_look)
                .and_then(|()| c.layer.pinned(look.lift))
            {
                warn!("pin: cannot lay out its frame: {e}");
            }
        }
        window.state.placed.set(placed);
        let framed_ms = ms(started);
        let shown = (|| {
            let layer = &window.state.layer;
            let mut target = renderer.pin_picture(layer, size)?;
            layer.set_zoom(look.zoom, placed.offset)?;
            layer.set_opacity(f32::from(look.opacity) / 100.0)?;
            if let (Some(from), true) = (look.grow_from, animate) {
                layer.grow_from(from.translate(-rect.left, -rect.top), rect.size())?;
            }
            paint_capture(renderer, &mut target, parts, drawing, region)?;
            // Commits the picture, zoom and opacity together, before the window shows.
            target.present()?;
            Ok::<_, WinError>(())
        })();
        // A window that failed may be broken with the device: it is not kept, and the
        // owner checks the device ([`PinManager::take_failed`]).
        if shown.is_err() {
            self.failed = true;
        }
        shown?;
        let painted_ms = ms(started);
        // On top (no `below`, the common case): no walk of the Z order, no list.
        let under = if below.is_empty() {
            None
        } else {
            let hwnds: Vec<HWND> = below
                .iter()
                .map(|&h| HWND(h as *mut core::ffi::c_void))
                .collect();
            window::lowest_of(&hwnds)
        };
        let show = self.options.show;
        let chrome = window
            .state
            .chrome
            .borrow()
            .as_ref()
            .map(|c| (c.hwnd, c.layer.margin()));
        // A reused window whose chrome an overlay still holds, its pin under that overlay:
        // it stays above it until the give-back puts it over the pin ([`window::uncover`]).
        // Over a pin on top it would lie under the picture.
        let keep_z = window.state.covered.get() && under.is_some();
        // Both windows in one call to Windows where it takes it; else, or without a chrome,
        // one call each.
        let together = chrome.is_some_and(|(c, _)| {
            window::show_with_chrome(window.hwnd, c, rect, placed.chrome, under, keep_z, show)
        });
        if !together {
            window.show_at(rect, under, show);
        }
        window.refresh_boost_gate();
        if let Some((c, margin)) = chrome {
            window.state.follower.set(Some((c, margin)));
            match (together, keep_z) {
                (true, _) => {}
                (false, true) => window::show_chrome_at(c, placed.chrome, show),
                (false, false) => window::show_chrome_over(c, window.hwnd, placed.chrome, show),
            }
        }
        info!(
            id = id.0,
            w = size.w,
            h = size.h,
            spare,
            framed_ms,
            painted_ms,
            shown_ms = ms(started),
            "pin: shown"
        );
        if window.state.trace_on() {
            window.state.record_trace(
                window.hwnd,
                crate::frame_trace::PinTraceKind::Show,
                None,
                None,
                None,
            );
        }
        window::made(window.hwnd);
        self.pins.push_back(Pin {
            id,
            capture: None,
            window,
            opened_picture: false,
            transfer_name: None,
            png: PinPng::default(),
            thumb: None,
        });
        Ok(())
    }

    /// Lays the pin's chrome out again for the pin's size and scale now (making it if the
    /// window could not make it ahead), and shows it as the pin's state asks: its ring
    /// brightens and its close button fades in while it is hovered.
    pub fn show_chrome(&self, renderer: &Rc<Renderer>, id: PinId) {
        self.keep_painter(renderer);
        let Some(p) = self.find(id) else { return };
        if self.lay_out_chrome(renderer, p) {
            p.window.state.commit("its chrome");
        }
    }

    /// Keeps `renderer` for the windows to paint a zoom's label with, in the zoom's commit.
    fn keep_painter(&self, renderer: &Rc<Renderer>) {
        let kept = self
            .painter
            .borrow()
            .as_ref()
            .is_some_and(|r| Rc::ptr_eq(r, renderer));
        if !kept {
            self.painter.replace(Some(Rc::clone(renderer)));
        }
    }

    /// [`PinManager::show_chrome`] up to its commit, which the caller makes (with what it
    /// changes next). False when there is no chrome to show: the pin is closing, or its
    /// chrome could not be made.
    fn lay_out_chrome(&self, renderer: &Renderer, p: &Pin) -> bool {
        let s = &p.window.state;
        if s.closing.get() {
            return false;
        }
        let pin_hwnd = p.window.hwnd;
        let scale = window::scale_of(pin_hwnd);
        let look = window::chrome_look(s);
        // Its view on the monitor it was last placed for, the chrome reaching past it by its
        // scale's margin (a new scale's, after a DPI change).
        let was = window::placed_now(pin_hwnd, s);
        let placed = window::place_view(
            was.view,
            was.screen,
            snip_render::pin_chrome_margin(scale),
            s.zoom.get(),
        );
        if s.chrome.borrow().is_none() {
            match window::make_chrome(renderer, &s.layer, pin_hwnd, scale, look) {
                Ok(c) => *s.chrome.borrow_mut() = Some(c),
                Err(e) => {
                    warn!("pin: cannot make its chrome: {e}");
                    return false;
                }
            }
        }
        {
            let chrome = s.chrome.borrow();
            let Some(c) = chrome.as_ref() else {
                return false;
            };
            if let Err(e) = c.layer.layout(
                Some(renderer),
                placed.view.size(),
                placed.around,
                scale,
                look,
            ) {
                warn!("pin: cannot lay out its chrome: {e}");
            }
            let margin = c.layer.margin();
            s.follower.set(Some((c.hwnd, margin)));
            s.placed.set(placed);
            window::show_chrome_at(c.hwnd, placed.chrome, self.options.show);
        }
        window::sync_chrome(s);
        // A new scale may size the badge anew.
        if s.through.get() {
            window::sync_badge(pin_hwnd, s);
        }
        true
    }

    /// Shows `text` in the pin's label (its zoom, its opacity), under it or, near the
    /// bottom of its monitor, inside its bottom edge (above a pin too low for that), kept
    /// on its monitor; it holds a moment and fades.
    /// A zoom shows its own label in its own commit, laid out with it: the same text for the
    /// same news is not shown again here.
    pub fn show_label(&self, renderer: &Rc<Renderer>, id: PinId, text: &str) {
        self.keep_painter(renderer);
        let Some(p) = self.find(id) else { return };
        let s = &p.window.state;
        if s.label_shown.replace(false)
            && s.chrome
                .borrow()
                .as_ref()
                .is_some_and(|c| c.layer.label_shows(text))
        {
            return;
        }
        // The chrome and the label in one commit (the label's).
        if !self.lay_out_chrome(renderer, p) {
            return;
        }
        let chrome = s.chrome.borrow();
        let Some(c) = chrome.as_ref() else { return };
        let rect = p.window.rect();
        let area = window::window_rect(c.hwnd);
        // The pin's monitor (the one most of it is on), in the chrome window's pixels.
        let monitor = snip_win::monitors()
            .ok()
            .and_then(|l| {
                l.monitors()
                    .iter()
                    .filter_map(|m| m.bounds.intersect(&rect).map(|part| (part, m.bounds)))
                    .max_by_key(|(part, _)| u64::from(part.width()) * u64::from(part.height()))
                    .map(|(_, bounds)| bounds)
            })
            .unwrap_or(Rect {
                left: i32::MIN / 4,
                top: i32::MIN / 4,
                right: i32::MAX / 4,
                bottom: i32::MAX / 4,
            })
            .translate(-area.left, -area.top);
        let shown = c
            .layer
            .label(renderer, text, monitor)
            .and_then(|()| s.layer.commit());
        if let Err(e) = shown {
            s.failed("its label", &e);
        }
    }

    /// The hint has shown `times` times so far (`[screenshots] pin_hint_shown`): it may
    /// show until [`PIN_HINT_TIMES`].
    pub fn set_hint_shown(&mut self, times: u8) {
        self.hints_left.set(PIN_HINT_TIMES.saturating_sub(times));
    }

    /// Shows the hint on pin `id` beside the pointer at `at` (in the pin's window,
    /// [`PinEvent::Hint`]), kept on the pointer's monitor, when hints are left: the number
    /// of times it has shown now, to remember. `None` when it does not show.
    pub fn show_hint(&self, renderer: &Rc<Renderer>, id: PinId, at: Point) -> Option<u8> {
        self.keep_painter(renderer);
        let left = self.hints_left.get();
        let p = self.find(id)?;
        if left == 0 || !Self::show_tip(renderer, p, at, PIN_HINT) {
            return None;
        }
        self.hints_left.set(left - 1);
        Some(PIN_HINT_TIMES - (left - 1))
    }

    /// Shows the tooltip [`PIN_THROUGH_TIP`] on click-through pin `id`'s badge, beside the
    /// pointer at `at` (in the pin's window, [`PinEvent::ThroughTip`]).
    pub fn show_through_tip(&self, renderer: &Rc<Renderer>, id: PinId, at: Point) {
        self.keep_painter(renderer);
        if let Some(p) = self.find(id)
            && p.window.state.through.get()
        {
            Self::show_tip(renderer, p, at, PIN_THROUGH_TIP);
        }
    }

    /// Shows `text` in the hint's look on pin `p` beside the pointer at `at` (in the pin's
    /// window), kept on the pointer's monitor. False when it does not show.
    fn show_tip(renderer: &Renderer, p: &Pin, at: Point, text: &'static str) -> bool {
        let s = &p.window.state;
        if s.closing.get() || s.hint_up.get() {
            return false;
        }
        let chrome = s.chrome.borrow();
        let Some(c) = chrome.as_ref() else {
            return false;
        };
        let pin = window::window_rect(p.window.hwnd);
        let area = window::window_rect(c.hwnd);
        let pointer = Point {
            x: pin.left + at.x,
            y: pin.top + at.y,
        };
        let monitor = snip_win::monitors()
            .ok()
            .map(|l| l.nearest(pointer).bounds)
            .and_then(|m| m.intersect(&area))
            .unwrap_or(area);
        let local = |r: Rect| r.translate(-area.left, -area.top);
        let shown = c
            .layer
            .hint(
                renderer,
                text,
                Point {
                    x: pointer.x - area.left,
                    y: pointer.y - area.top,
                },
                local(monitor),
            )
            .and_then(|()| s.layer.commit());
        if let Err(e) = shown {
            s.failed("its hint", &e);
            return false;
        }
        s.hint_up.set(true);
        true
    }

    /// A pin was zoomed: the hint shows no more, on any pin. True when it still could
    /// until now (the count to remember is then [`PIN_HINT_TIMES`]).
    pub fn hint_done(&self) -> bool {
        if self.hints_left.replace(0) == 0 {
            return false;
        }
        for p in &self.pins {
            window::hide_hint(&p.window.state);
        }
        true
    }

    /// After the graphics device was lost: every pin is made again on `renderer`'s new
    /// device from its PNG, at the same place, zoom and opacity, keeping its id. A pin
    /// whose PNG has not come yet cannot be: it closes. A pin already closing is not made
    /// again: it is gone at once. Returns the pins made again and the ones closed
    /// ([`PinEvent::Closed`] follows for those, and for the closing ones).
    pub fn rebuild(&mut self, renderer: &Renderer) -> (usize, Vec<PinId>) {
        // Closing pins end here; their window (and its fade) goes with the old device.
        let ending: Vec<PinId> = self
            .pins
            .iter()
            .filter(|p| p.window.state.closing.get())
            .map(|p| p.id)
            .collect();
        {
            let mut notes = self.notes.borrow_mut();
            notes.retain(|n| !matches!(n, Note::Gone(id) if ending.contains(id)));
            notes.extend(ending.iter().map(|&id| Note::Event(PinEvent::Closed(id))));
        }
        let old: Vec<Rebuilt> = self
            .pins
            .iter()
            .filter(|p| !p.window.state.closing.get())
            .map(|p| {
                let s = &p.window.state;
                (
                    p.id,
                    s.placed.get().view,
                    s.zoom.get(),
                    s.opacity.get(),
                    (
                        p.png.bytes.clone(),
                        p.thumb.clone(),
                        p.opened_picture,
                        p.capture,
                    ),
                    (s.through.get(), s.hidden.get()),
                )
            })
            .collect();
        // The windows and the spare held layers of the old device. Notes already queued stay
        // (their pins keep their ids); the old windows' drops add none.
        self.pins.clear();
        self.spare = None;
        self.cover = None;
        let mut made = 0;
        let mut closed = Vec::new();
        for (id, rect, zoom, opacity, (png, thumb, opened_picture, capture), (through, hidden)) in
            old
        {
            let bitmap = png
                .as_deref()
                .and_then(|b| snip_output::encode::decode_png(b));
            let again = bitmap.ok_or_else(|| {
                WinError::new("pin: no picture yet", windows::Win32::Foundation::E_FAIL.0)
            });
            let again = again.and_then(|bitmap| {
                let image = renderer.image(&bitmap)?;
                let size = image.size();
                let region = Region::Rect(Rect {
                    left: 0,
                    top: 0,
                    right: size.w as i32,
                    bottom: size.h as i32,
                });
                let look = Look {
                    at: Point {
                        x: rect.left,
                        y: rect.top,
                    },
                    zoom,
                    opacity,
                    grow_from: None,
                    lift: false,
                };
                let parts = [(&image, Point { x: 0, y: 0 })];
                self.make(renderer, id, &parts, None, &region, &[], look)
            });
            match again {
                Ok(()) => {
                    if let Some(p) = self.find_mut(id) {
                        p.png.bytes = png;
                        p.thumb = thumb;
                        p.opened_picture = opened_picture;
                        p.capture = capture;
                        if through {
                            window::click_through(p.window.hwnd, &p.window.state, true);
                        }
                        if hidden {
                            window::hide(p.window.hwnd, &p.window.state, false);
                        }
                    }
                    made += 1;
                }
                Err(e) => {
                    warn!(
                        id = id.0,
                        "pin: cannot be made again after the device loss: {e}"
                    );
                    self.notes
                        .borrow_mut()
                        .push_back(Note::Event(PinEvent::Closed(id)));
                    closed.push(id);
                }
            }
        }
        info!(
            made,
            closed = closed.len(),
            "pin: made again on the new device"
        );
        (made, closed)
    }

    /// Pins `bitmap` (a picture in memory) with its top-left pixel at `at` on the virtual
    /// desktop, as [`PinManager::pin`] does; it is copied to the graphics card once.
    pub fn pin_bitmap(
        &mut self,
        renderer: &Renderer,
        bitmap: &Bitmap,
        at: Point,
    ) -> Result<PinId, WinError> {
        let image = renderer.image(bitmap)?;
        self.pin_image(renderer, &image, at)
    }

    /// Pins `bitmap` (a picture in memory: the clipboard's) as a new pin, with its window's
    /// top-left corner at `at` on the virtual desktop and its zoom `zoom` (1.0 is 100 %,
    /// kept within the picture's range, as [`PinManager::restore`] keeps it), with a new
    /// pin's motion; it is copied to the graphics card once. Hidden pins show again.
    pub fn pin_bitmap_zoomed(
        &mut self,
        renderer: &Renderer,
        bitmap: &Bitmap,
        at: Point,
        zoom: f32,
    ) -> Result<PinId, WinError> {
        let image = renderer.image(bitmap)?;
        let size = image.size();
        let region = Region::Rect(Rect {
            left: 0,
            top: 0,
            right: size.w as i32,
            bottom: size.h as i32,
        });
        let id = PinId(self.next_id);
        let shown = snip_geometry::pin_size(size, zoom);
        let place = Rect {
            left: at.x,
            top: at.y,
            right: at.x + shown.w as i32,
            bottom: at.y + shown.h as i32,
        };
        let (scale, screen) = monitor_for(place);
        let least = snip_geometry::pin_min_zoom(size, scale);
        let most = snip_geometry::pin_max_zoom(size, screen.size());
        let look = Look {
            at,
            zoom: zoom.clamp(least, most),
            opacity: 100,
            grow_from: None,
            lift: true,
        };
        let parts = [(&image, Point { x: 0, y: 0 })];
        self.make(renderer, id, &parts, None, &region, &[], look)?;
        self.next_id += 1;
        self.show_all();
        Ok(id)
    }

    /// Pins `image`, a picture already on `renderer`'s device (the editor's), with its
    /// top-left pixel at `at` on the virtual desktop, as [`PinManager::pin`] does: copied on
    /// the graphics card.
    pub fn pin_image(
        &mut self,
        renderer: &Renderer,
        image: &Image,
        at: Point,
    ) -> Result<PinId, WinError> {
        let size = image.size();
        let region = Region::Rect(Rect {
            left: at.x,
            top: at.y,
            right: at.x + size.w as i32,
            bottom: at.y + size.h as i32,
        });
        self.pin(renderer, &[(image, at)], None, &region, &[])
    }

    /// How many pins there are (closing ones included until they are gone).
    pub fn count(&self) -> usize {
        self.pins.len()
    }

    /// The pins, oldest first.
    pub fn ids(&self) -> Vec<PinId> {
        self.pins.iter().map(|p| p.id).collect()
    }

    fn find(&self, id: PinId) -> Option<&Pin> {
        let at = pin_index(&self.pins, id, |p| p.id)?;
        self.pins.get(at)
    }

    fn find_mut(&mut self, id: PinId) -> Option<&mut Pin> {
        let at = pin_index(&self.pins, id, |p| p.id)?;
        self.pins.get_mut(at)
    }

    /// The pin's chrome window's rect on the virtual desktop: its frame shows from the
    /// pin's first frame, hovered or not.
    pub fn chrome_rect(&self, id: PinId) -> Option<Rect> {
        let p = self.find(id)?;
        let chrome = p.window.state.chrome.borrow();
        chrome.as_ref().map(|c| window::window_rect(c.hwnd))
    }

    /// The pin's window, for the chrome to follow.
    pub fn hwnd(&self, id: PinId) -> Option<isize> {
        self.find(id).map(|p| p.window.hwnd.0 as isize)
    }

    /// The pin's window on the virtual desktop.
    pub fn rect(&self, id: PinId) -> Option<Rect> {
        self.find(id).map(|p| p.window.rect())
    }

    /// The pin's zoom (1.0 is 100 %).
    pub fn zoom(&self, id: PinId) -> Option<f32> {
        self.find(id).map(|p| p.window.state.zoom.get())
    }

    /// The pin's opacity, in percent.
    pub fn opacity(&self, id: PinId) -> Option<u8> {
        self.find(id).map(|p| p.window.state.opacity.get())
    }

    /// The picture's size in pixels.
    pub fn picture_size(&self, id: PinId) -> Option<Size> {
        self.find(id).map(|p| p.window.state.picture.get())
    }

    /// Zooms the pin to `zoom` around its centre (the menu's "Zoom 100%", Ctrl+0).
    pub fn set_zoom(&self, id: PinId, zoom: f32) {
        if let Some(p) = self.find(id).filter(|p| !p.window.state.closing.get()) {
            let centre = window::zoom_centre(p.window.hwnd, &p.window.state);
            let min = window::min_zoom(p.window.hwnd, &p.window.state);
            let max = window::max_zoom(&p.window.state, centre);
            let zoom = zoom.clamp(min, max);
            window::set_zoom(p.window.hwnd, &p.window.state, zoom, centre);
        }
    }

    /// Zooms the pin `notches` steps around its centre (Ctrl+plus, Ctrl+minus).
    pub fn zoom_by(&self, id: PinId, notches: i32) {
        if let Some(p) = self.find(id).filter(|p| !p.window.state.closing.get()) {
            let centre = window::zoom_centre(p.window.hwnd, &p.window.state);
            window::zoom_by(p.window.hwnd, &p.window.state, notches, centre);
        }
    }

    /// Sets the pin's opacity, in percent (kept within the pin's range).
    pub fn set_opacity(&self, id: PinId, percent: u8) {
        if let Some(p) = self.find(id).filter(|p| !p.window.state.closing.get()) {
            let percent = percent.clamp(snip_geometry::PIN_MIN_OPACITY, 100);
            window::set_opacity(p.window.hwnd, &p.window.state, percent, false);
        }
    }

    /// Back to 100 % size about its centre and full opacity (as a middle click).
    pub fn reset_view(&self, id: PinId) {
        if let Some(p) = self.find(id).filter(|p| !p.window.state.closing.get()) {
            window::reset_view(p.window.hwnd, &p.window.state);
        }
    }

    /// Has the pin let the mouse through to the windows under it (`on`), or take it again:
    /// no hover, drag, wheel or click reaches it meanwhile, and its badge shows it.
    /// [`PinEvent::ClickThrough`] follows when it changed.
    pub fn set_click_through(&self, id: PinId, on: bool) {
        if let Some(p) = self.find(id) {
            window::click_through(p.window.hwnd, &p.window.state, on);
        }
    }

    /// The window over a click-through pin's badge, the one part of it that takes the
    /// mouse; none before the pin first let the mouse through.
    pub fn badge_hwnd(&self, id: PinId) -> Option<isize> {
        let p = self.find(id)?;
        let chrome = p.window.state.chrome.borrow();
        window::badge_of(chrome.as_ref()?).map(|h| h.0 as isize)
    }

    /// Whether the pin lets the mouse through.
    pub fn is_click_through(&self, id: PinId) -> bool {
        self.find(id).is_some_and(|p| p.window.state.through.get())
    }

    /// How many pins let the mouse through (the tray menu's "Turn off click-through (N)").
    pub fn click_through_count(&self) -> usize {
        self.pins
            .iter()
            .filter(|p| p.window.state.through.get() && !p.window.state.closing.get())
            .count()
    }

    /// Every pin takes the mouse again.
    pub fn end_click_through(&self) {
        for p in &self.pins {
            window::click_through(p.window.hwnd, &p.window.state, false);
        }
    }

    /// Hides every pin (the tray menu's "Hide pins", a pin menu's "Hide all pins"): each
    /// fades out as a closing pin does and takes no input (no hover, so no zone or hint)
    /// until [`PinManager::show_all`], or a new pin, shows them again where they were.
    /// [`PinManager::close_all`] still closes them.
    pub fn hide_all(&mut self) {
        let mut n = 0;
        for p in &self.pins {
            if !p.window.state.hidden.get() && !p.window.state.closing.get() {
                window::hide(p.window.hwnd, &p.window.state, true);
                n += 1;
            }
        }
        if n > 0 {
            info!(pins = n, "pin: all hidden");
        }
    }

    /// Shows every hidden pin again, where it was, at its zoom, opacity and click-through,
    /// fading in as a pin appears.
    pub fn show_all(&mut self) {
        let mut n = 0;
        for p in &self.pins {
            if p.window.state.hidden.get() {
                window::show(p.window.hwnd, &p.window.state, self.options.show);
                n += 1;
            }
        }
        if n > 0 {
            info!(pins = n, "pin: all shown again");
        }
    }

    /// How many pins are hidden (the tray menu's "Show pins (N)").
    pub fn hidden_count(&self) -> usize {
        self.pins
            .iter()
            .filter(|p| p.window.state.hidden.get() && !p.window.state.closing.get())
            .count()
    }

    /// Whether the pin is hidden ([`PinManager::hide_all`]).
    pub fn is_hidden(&self, id: PinId) -> bool {
        self.find(id).is_some_and(|p| p.window.state.hidden.get())
    }

    /// Whether a closed pin can be brought back ([`PinManager::take_closed`]).
    pub fn can_restore(&self) -> bool {
        self.closed.is_some()
    }

    /// The last pin closed, taken (it can come back once): decode its PNG off the UI thread,
    /// then [`PinManager::restore`] it.
    pub fn take_closed(&mut self) -> Option<ClosedPin> {
        self.closed.take()
    }

    /// Brings back the closed pin `closed` whose picture is `bitmap` (its PNG decoded): at its
    /// place (moved onto a monitor if its own is gone), zoom and opacity, as a new pin with
    /// the creation motion, its PNG kept.
    pub fn restore(
        &mut self,
        renderer: &Renderer,
        bitmap: &Bitmap,
        closed: ClosedPin,
    ) -> Result<PinId, WinError> {
        let image = renderer.image(bitmap)?;
        let size = image.size();
        let region = Region::Rect(Rect {
            left: 0,
            top: 0,
            right: size.w as i32,
            bottom: size.h as i32,
        });
        let id = PinId(self.next_id);
        let (scale, screen) = monitor_for(closed.rect);
        let zoom = closed.zoom.clamp(
            snip_geometry::pin_min_zoom(size, scale),
            snip_geometry::pin_max_zoom(size, screen.size()),
        );
        // Closed zoomed past where it fills its monitor (moved to a smaller one): back at
        // that zoom, around the middle of what showed, rather than at the old corner.
        let view = if zoom < closed.zoom {
            let shown = closed.rect.intersect(&screen).unwrap_or(closed.rect);
            snip_geometry::pin_zoom_around(closed.rect, size, zoom, window::centre(shown))
        } else {
            closed.rect
        };
        let look = Look {
            at: Point {
                x: view.left,
                y: view.top,
            },
            zoom,
            opacity: closed.opacity.clamp(snip_geometry::PIN_MIN_OPACITY, 100),
            grow_from: None,
            lift: true,
        };
        let parts = [(&image, Point { x: 0, y: 0 })];
        self.make(renderer, id, &parts, None, &region, &[], look)?;
        self.next_id += 1;
        if let Some(p) = self.find_mut(id) {
            p.png.bytes = Some(closed.png);
            p.capture = closed.capture;
            p.thumb = closed.thumb;
            p.opened_picture = closed.opened_picture;
            p.transfer_name = closed.transfer_name;
            window::keep_on_screen(p.window.hwnd, &p.window.state);
        }
        self.show_all();
        info!(id = id.0, "pin: brought back");
        Ok(id)
    }

    pub(crate) fn track_capture(&mut self, id: PinId, capture: u64) {
        if let Some(pin) = self.find_mut(id) {
            pin.capture = Some(capture);
        }
    }

    /// A picture pinned without a capture also needs a stable id across restores.
    pub(crate) fn picture_id(&mut self, id: PinId) -> u64 {
        let own = (1 << 62) | id.0;
        self.find_mut(id)
            .map_or(own, |p| *p.capture.get_or_insert(own))
    }

    /// Keep the source editor's scan background when this pin is edited later.
    pub(crate) fn set_opened_picture(&mut self, id: PinId, opened: bool) {
        if let Some(pin) = self.find_mut(id) {
            pin.opened_picture = opened;
        }
    }

    pub(crate) fn transfer_name(&self, id: PinId) -> Option<Arc<str>> {
        self.find(id)?.transfer_name.clone()
    }

    pub(crate) fn set_transfer_name(&mut self, id: PinId, name: Option<Arc<str>>) {
        if let Some(pin) = self.find_mut(id) {
            pin.transfer_name = name;
        }
    }

    pub(crate) fn saved_name(&mut self, capture: u64, path: &std::path::Path) {
        for pin in &mut self.pins {
            if pin.capture == Some(capture) {
                pin.transfer_name = crate::sharing::leaf(path);
            }
        }
        if let Some(pin) = self
            .closed
            .as_mut()
            .filter(|pin| pin.capture == Some(capture))
        {
            pin.transfer_name = crate::sharing::leaf(path);
        }
    }

    pub(crate) fn opened_picture(&self, id: PinId) -> bool {
        self.find(id).is_some_and(|p| p.opened_picture)
    }

    /// The pin's picture as a PNG, once it has come ([`PinManager::set_png`]).
    pub fn png(&self, id: PinId) -> Option<Arc<Vec<u8>>> {
        self.find(id).and_then(|p| p.png.bytes.clone())
    }

    /// Keeps `png`, the pin's picture encoded on a worker thread, for its menu's actions.
    /// The picture's pixels on the graphics card stay the only full copy.
    /// Returns what was asked of the pin while it waited for it
    /// ([`PinManager::wait_for_png`]). Empty output reports failure just as
    /// [`PinManager::fail_png`] does and is never offered for a restore.
    pub fn set_png(&mut self, id: PinId, png: Arc<Vec<u8>>) -> Option<PinRequest> {
        self.find_mut(id)?.png.finish(Some(png))
    }

    /// No PNG will arrive. Return the waiting action once so it can report failure.
    pub fn fail_png(&mut self, id: PinId) -> Option<PinRequest> {
        self.find_mut(id)?.png.finish(None)
    }

    /// Whether this live pin needs a failure message instead of waiting for a PNG.
    pub fn png_unavailable(&self, id: PinId) -> bool {
        self.find(id)
            .is_some_and(|p| p.png.failed && !p.window.state.closing.get())
    }

    /// Keeps `thumb`, the pin's picture scaled down on a worker thread, as its drag image.
    pub fn set_thumb(&mut self, id: PinId, thumb: Bitmap) {
        if let Some(p) = self.find_mut(id) {
            p.thumb = Some(Arc::new(thumb));
        }
    }

    /// The pin's drag image, once made ([`PinManager::set_thumb`]).
    pub fn thumb(&self, id: PinId) -> Option<Arc<Bitmap>> {
        self.find(id).and_then(|p| p.thumb.clone())
    }

    /// Keeps `request`, asked of the pin before its PNG came, for [`PinManager::set_png`]
    /// to hand back; it replaces one kept before (one request waits per pin). False when
    /// there is no such pin, it is closing or the PNG failed.
    pub fn wait_for_png(&mut self, id: PinId, request: PinRequest) -> bool {
        self.find_mut(id)
            .is_some_and(|p| !p.window.state.closing.get() && p.png.wait(request))
    }

    /// Whether showing a pin's change failed since the last call (the graphics device may
    /// be lost): the owner checks the device and, if it was lost, calls
    /// [`PinManager::rebuild`]. Read after [`PinManager::take_events`].
    pub fn take_failed(&mut self) -> bool {
        std::mem::take(&mut self.failed)
    }

    /// Starts closing the pin: it takes no input from now and fades out (at once with
    /// animations off). [`PinEvent::Closed`] follows.
    pub fn close(&mut self, id: PinId) {
        if let Some(p) = self.find(id) {
            window::start_close(p.window.hwnd, &p.window.state);
        }
    }

    /// Starts closing every pin, as [`PinManager::close`].
    pub fn close_all(&mut self) {
        for p in &self.pins {
            window::start_close(p.window.hwnd, &p.window.state);
        }
    }

    /// Closes every pin at once, without a fade: Core quits, or the graphics device that
    /// held their pictures is gone.
    pub fn drop_all(&mut self) {
        let n = self.pins.len();
        self.pins.clear();
        // The spare's layer belonged to the old device too, when that is why.
        self.spare = None;
        self.cover = None;
        self.notes.borrow_mut().clear();
        if n > 0 {
            info!(pins = n, "pin: all closed at once");
        }
    }

    /// A capture's overlay is about to show over the pins: `owners` are its windows, each
    /// with its monitor's bounds. The overlay's frozen picture leaves the pins' chromes out,
    /// so each chrome's window is lent to the overlay window of the monitor under its pin's
    /// middle (the first one otherwise), to stay above it and fade out there
    /// ([`PinManager::fade_covered`]) rather than vanish as the overlay shows. Call it right
    /// before the overlay's windows show: a window call per pin, none without pins. Without
    /// `owners` nothing is lent, and chromes lent ahead ([`PinManager::lend_ahead`]) are
    /// their pins' again.
    pub fn cover(&mut self, owners: &[(isize, Rect)]) {
        let Some(&(first, _)) = owners.first() else {
            if self.lent_ahead() {
                self.uncover();
            }
            return;
        };
        let cover = self.cover.get_or_insert_with(|| Cover {
            pins: Vec::new(),
            back: false,
            ahead: false,
        });
        cover.back = false;
        cover.ahead = false;
        for p in &self.pins {
            let s = &p.window.state;
            if s.closing.get() {
                continue;
            }
            let owner = if owners.len() == 1 {
                first
            } else {
                let r = p.window.rect();
                let middle = Point {
                    x: r.left + r.width() as i32 / 2,
                    y: r.top + r.height() as i32 / 2,
                };
                owners
                    .iter()
                    .find(|(_, bounds)| bounds.contains(middle))
                    .map_or(first, |&(h, _)| h)
            };
            window::cover(s, HWND(owner as *mut core::ffi::c_void));
            if s.covered.get() && !cover.pins.contains(&p.window.hwnd) {
                cover.pins.push(p.window.hwnd);
            }
        }
        if cover.pins.is_empty() {
            self.cover = None;
        }
    }

    /// The capture key's prefix is held (Win+Shift, 51 to 500 ms before S in real use): what
    /// [`PinManager::cover`] does as the overlay shows is done now, while its windows (which
    /// live hidden between captures) are not shown: the chromes are lent to them and each
    /// chrome's fade made. The chromes stay where they are in the Z order (raising their new
    /// owners now would take them above every topmost window for as long as the prefix is
    /// held, over other pins and always-on-top windows); the show, which raises the overlay's
    /// windows, takes them above it. The open then finds them lent: a check per pin.
    /// Undone by [`PinManager::uncover`] when no capture follows ([`PinManager::lent_ahead`]).
    pub fn lend_ahead(&mut self, owners: &[(isize, Rect)]) {
        if self.cover.as_ref().is_some_and(|c| !c.ahead) {
            return;
        }
        self.cover(owners);
        let Some(cover) = self.cover.as_mut() else {
            return;
        };
        cover.ahead = true;
        self.each_covered(|_, s| {
            if let Some(Err(e)) = s.chrome.borrow().as_ref().map(|c| c.layer.prepare_cover()) {
                s.failed("its frame's fade", &e);
            }
        });
    }

    /// Whether the chromes were lent at the prefix and no overlay has shown since
    /// ([`PinManager::lend_ahead`]).
    pub fn lent_ahead(&self) -> bool {
        self.cover.as_ref().is_some_and(|c| c.ahead)
    }

    /// The overlay shows ([`PinManager::cover`]): the chromes it holds fade out.
    pub fn fade_covered(&mut self) {
        if let Some(c) = self.cover.as_mut() {
            c.back = false;
        }
        self.each_covered(|hwnd, s| window::fade_cover(hwnd, s, true));
    }

    /// The overlay closed and fades out: the chromes it holds fade back in over it. Once.
    pub fn reveal(&mut self) {
        if self.cover.as_ref().is_none_or(|c| c.back) {
            return;
        }
        self.each_covered(|hwnd, s| window::fade_cover(hwnd, s, false));
        if let Some(c) = self.cover.as_mut() {
            c.back = true;
        }
    }

    /// The overlay's windows are gone (or never showed): each chrome it held is its pin's
    /// again, directly above it, fading back in if it does not yet, and each pin takes the
    /// pointer again: a hover or press the overlay cut short ends unless the pointer is
    /// still over the pin.
    pub fn uncover(&mut self) {
        let mut at = windows::Win32::Foundation::POINT::default();
        // SAFETY: `at` is a live local; a failed read leaves the pointer unknown.
        let pointer = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut at) }
            .is_ok()
            .then_some(Point { x: at.x, y: at.y });
        self.uncover_at(pointer);
    }

    /// [`PinManager::uncover`] with the pointer at `pointer` (on the virtual desktop).
    fn uncover_at(&mut self, pointer: Option<Point>) {
        self.reveal();
        let Some(cover) = self.cover.take() else {
            return;
        };
        for p in self
            .pins
            .iter()
            .map(|p| &p.window)
            .chain(self.spare.as_ref())
        {
            if cover.pins.contains(&p.hwnd) {
                window::uncover(p.hwnd, &p.state, pointer);
            }
        }
    }

    /// Whether a capture's overlay holds the chromes ([`PinManager::cover`]) until
    /// [`PinManager::uncover`].
    pub fn is_covered(&self) -> bool {
        self.cover.is_some()
    }

    /// Calls `f` on each pin window whose chrome the overlay holds, the spare's included.
    fn each_covered(&self, f: impl Fn(HWND, &window::PinState)) {
        let Some(cover) = &self.cover else { return };
        for w in self
            .pins
            .iter()
            .map(|p| &p.window)
            .chain(self.spare.as_ref())
        {
            if cover.pins.contains(&w.hwnd) && w.state.covered.get() {
                f(w.hwnd, &w.state);
            }
        }
    }

    /// The pin's chrome window, for tests that look at the Z order.
    pub fn chrome_hwnd(&self, id: PinId) -> Option<isize> {
        let p = self.find(id)?;
        let chrome = p.window.state.chrome.borrow();
        chrome.as_ref().map(|c| c.hwnd.0 as isize)
    }

    /// What happened to the pins since the last call, oldest first; settles the closes
    /// that ended (a gone pin's window waits as the spare, or is destroyed).
    pub fn take_events(&mut self) -> Vec<PinEvent> {
        // Parking or destroying a window may post more notes. Leave those
        // for the next turn and never borrow the queue across a window call.
        let count = self.notes.borrow().len();
        let mut events = Vec::with_capacity(count);
        for _ in 0..count {
            let Some(note) = self.notes.borrow_mut().pop_front() else {
                break;
            };
            match note {
                Note::Event(e) => events.push(e),
                Note::Failed => self.failed = true,
                Note::Gone(id) => {
                    if let Some(at) = pin_index(&self.pins, id, |p| p.id)
                        && let Some(pin) = self.pins.remove(at)
                    {
                        // The latest closed, to bring back; one without its picture yet
                        // cannot be, and an older one is not the latest.
                        let s = &pin.window.state;
                        self.closed = pin.png.bytes.map(|png| ClosedPin {
                            capture: pin.capture,
                            png,
                            opened_picture: pin.opened_picture,
                            transfer_name: pin.transfer_name,
                            rect: s.placed.get().view,
                            zoom: s.zoom.get(),
                            opacity: s.opacity.get(),
                            thumb: pin.thumb,
                        });
                        // A destroyed window is never reused.
                        if self.spare.is_none() && !pin.window.state.destroyed.get() {
                            pin.window.park();
                            self.spare = Some(pin.window);
                        }
                        info!(id = id.0, "pin: closed");
                        events.push(PinEvent::Closed(id));
                    }
                }
            }
        }
        events
    }
}

/// What a pin is made again from after a device loss: its id, view, zoom, opacity, PNG,
/// and whether it lets the mouse through and is hidden.
type Rebuilt = (
    PinId,
    Rect,
    f32,
    u8,
    (Option<Arc<Vec<u8>>>, Option<Arc<Bitmap>>, bool, Option<u64>),
    (bool, bool),
);

/// For a new pin's view `rect`, from the monitors read once: the scale of the monitor under
/// its middle, where a window there takes its scale from (100 % when they cannot be read),
/// and the bounds of the monitor it is placed for ([`window::screen_in`]), which bound its
/// zoom ([`snip_geometry::pin_max_zoom`]).
fn monitor_for(rect: Rect) -> (u32, Rect) {
    let middle = Point {
        x: rect.left + rect.width() as i32 / 2,
        y: rect.top + rect.height() as i32 / 2,
    };
    let layout = snip_win::monitors().ok();
    let scale = layout
        .as_ref()
        .map_or(100, |l| l.nearest(middle).scale_percent);
    (scale, window::screen_in(layout.as_ref(), rect))
}

/// How a new pin shows.
#[derive(Debug, Clone, Copy)]
struct Look {
    /// Its window's top-left corner on the virtual desktop.
    at: Point,
    zoom: f32,
    /// In percent.
    opacity: u8,
    /// Where the picture shows now (an editor's), for it to grow from into place.
    grow_from: Option<Rect>,
    /// Its ring lifts and settles as it shows: a new pin, not one made again.
    lift: bool,
}

/// The window rect of a pin of `size` pixels at `zoom` whose window's top-left corner is
/// `at`.
fn pin_rect(at: Point, size: Size, zoom: f32) -> Rect {
    let s = pin_size(size, zoom);
    Rect {
        left: at.x,
        top: at.y,
        right: at.x + s.w as i32,
        bottom: at.y + s.h as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_pin_png_releases_the_last_action_once_and_never_queues_another() {
        for failure in [None, Some(Arc::new(Vec::new()))] {
            let mut png = PinPng::default();
            assert!(png.wait(PinRequest::Edit));
            assert!(png.wait(PinRequest::SaveAs));
            assert_eq!(png.finish(failure), Some(PinRequest::SaveAs));
            assert!(png.bytes.is_none() && png.failed);
            assert!(!png.wait(PinRequest::Edit));
            assert_eq!(png.finish(None), None);
        }
    }

    #[test]
    fn a_pin_png_that_arrives_after_an_error_has_no_stale_action() {
        let mut png = PinPng::default();
        assert_eq!(png.finish(None), None);
        assert!(!png.wait(PinRequest::SaveAs));
        let bytes = Arc::new(vec![1, 2, 3]);
        assert_eq!(png.finish(Some(Arc::clone(&bytes))), None);
        assert!(!png.failed);
        assert_eq!(png.finish(None), None);
        assert_eq!(png.bytes, Some(bytes));
        assert!(png.wait(PinRequest::Edit));
        assert_eq!(png.finish(Some(Arc::new(vec![4]))), Some(PinRequest::Edit));
    }

    #[test]
    fn a_batch_of_pin_events_finds_ids_after_gaps_and_queue_wrap() {
        let mut ids = VecDeque::with_capacity(32);
        ids.extend((1..=32).map(PinId));
        ids.drain(..19);
        ids.extend((33..=49).map(PinId));
        assert_eq!(ids.remove(6), Some(PinId(26)));
        assert_eq!(ids.remove(24), Some(PinId(45)));
        loop {
            for id in (0..=50).map(PinId) {
                let expected = ids.iter().position(|&i| i == id);
                assert_eq!(pin_index(&ids, id, |&i| i), expected);
            }
            if ids.pop_front().is_none() {
                break;
            }
        }
    }

    #[test]
    fn a_batch_of_pin_events_keeps_order_and_reports_each_failure_once() {
        let mut pins = PinManager::new(PinOptions {
            show: false,
            animate: Some(false),
        });
        for turn in 0..3 {
            let events: Vec<_> = (0..64)
                .map(|i| PinEvent::Closing(PinId(64 * turn + i)))
                .collect();
            for event in &events {
                pins.notes
                    .borrow_mut()
                    .push_back(Note::Event(event.clone()));
            }
            // A window may already be gone after a graphics reset.
            pins.notes.borrow_mut().push_back(Note::Gone(PinId(1)));
            pins.notes.borrow_mut().push_back(Note::Failed);
            assert_eq!(pins.take_events(), events);
            assert!(pins.take_events().is_empty());
            assert!(pins.take_failed());
            assert!(!pins.take_failed());
        }
    }

    /// The overlay lets go of a pin's chrome before its window is destroyed, and of nothing
    /// else it owns: it knows a chrome window by its class.
    #[test]
    fn a_chrome_window_is_known_by_its_class() {
        let chrome = window::create_chrome_window().unwrap();
        assert!(is_chrome_window(chrome));
        // SAFETY: a plain query of the desktop window.
        let desktop = unsafe { windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow() };
        assert!(!is_chrome_window(desktop));
        // SAFETY: our window, on this thread.
        unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(chrome) }.unwrap();
    }

    /// The pointer was over a pin, pressing it, as a capture's overlay covered it, so the pin
    /// never heard it leave: when the overlay gives the chrome back, the hover ends as a
    /// leave does with another window under the pointer, and the press with it, so the pin
    /// is neither left lifted nor dragged by the next move. With the pin under the pointer it
    /// stays hovered and is checked until settled; either way the check stops, so the pin
    /// wakes no more.
    #[test]
    fn the_give_back_ends_a_hover_and_press_the_overlay_cut_short() {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, KillTimer, SendMessageW, WM_LBUTTONDOWN, WM_MOUSEMOVE,
            WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        };
        snip_win::set_dpi_awareness().unwrap();
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let mut pins = PinManager::new(PinOptions {
            show: false,
            animate: Some(false),
        });
        let mut picture = Bitmap::new(Size { w: 40, h: 30 });
        picture.bgra.fill(0xff);
        let id = pins
            .pin_bitmap(&renderer, &picture, Point { x: 300, y: 200 })
            .unwrap();
        let pin = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
        let send = |msg: u32, x: i32, y: i32| {
            let lp = LPARAM(((y as u16 as isize) << 16) | x as u16 as isize);
            // SAFETY: our window, on this thread: a direct call.
            unsafe { SendMessageW(pin, msg, Some(WPARAM(0)), Some(lp)) };
        };
        // SAFETY: a hidden window of a system class, on this thread.
        let overlay = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                windows::core::w!("STATIC"),
                windows::core::w!(""),
                WS_POPUP,
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let owners = [(overlay.0 as isize, pins.rect(id).unwrap())];
        let leaves = |pins: &mut PinManager| {
            pins.take_events()
                .iter()
                .filter(|e| **e == PinEvent::HoverLeave(id))
                .count()
        };

        send(WM_MOUSEMOVE, 5, 5);
        send(WM_LBUTTONDOWN, 5, 5);
        pins.cover(&owners);
        pins.uncover_at(Some(Point { x: 900, y: 900 }));
        assert_eq!(leaves(&mut pins), 1, "the hover ends at the give-back");
        let at = pins.rect(id);
        send(WM_MOUSEMOVE, 200, 150);
        assert_eq!(pins.rect(id), at, "the press ended: the move drags nothing");

        // The check after a give-back that found the pin under the pointer.
        let s = Rc::clone(&pins.find(id).unwrap().window.state);
        let settles = |under: window::Under| {
            window::start_settle(pin, &s);
            let looks = (0..8)
                .position(|_| window::settle_hover(pin, &s, under))
                .map(|i| i + 1);
            // SAFETY: our window's timer, on this thread: none left to kill.
            let left = unsafe { KillTimer(Some(pin), window::TIMER_SETTLE) }.is_ok();
            (looks, s.settle_ticks.get(), left)
        };
        let (looks, ticks, left) = settles(window::Under::Pin);
        assert!(
            looks.is_some_and(|n| n <= 2),
            "settled over the pin: {looks:?}"
        );
        assert_eq!((ticks, left), (0, false), "the check stopped");
        assert_eq!(
            leaves(&mut pins),
            0,
            "still under the pointer: still hovered"
        );
        // The pointer turns out to be elsewhere (an overlay's window still over the pin).
        assert_eq!(settles(window::Under::Other), (Some(1), 0, false));
        assert_eq!(leaves(&mut pins), 1, "the hover ends as a leave does");
        // SAFETY: our window, on this thread.
        unsafe { DestroyWindow(overlay) }.unwrap();
    }

    /// A capture's pin lands over the closing overlay: given no window to go under, it shows
    /// above a topmost window already up, its chrome directly above it. So does one made
    /// from a window whose chrome that overlay still holds (a pin closed under it): left
    /// where the overlay keeps it, that chrome lay under the picture on top, the badge's
    /// inner part out of sight until the give-back.
    #[test]
    fn a_captures_pin_lands_over_the_closing_overlay() {
        use snip_geometry::Region;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GW_HWNDNEXT, GW_HWNDPREV, GW_OWNER, GetWindow,
            WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        };
        snip_win::set_dpi_awareness().unwrap();
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let mut pins = PinManager::new(PinOptions {
            show: false,
            animate: Some(false),
        });
        let mut picture = Bitmap::new(Size { w: 40, h: 30 });
        picture.bgra.fill(0xff);
        let image = renderer.image(&picture).unwrap();
        let at = Point { x: 300, y: 200 };
        let region = Region::Rect(Rect {
            left: at.x,
            top: at.y,
            right: at.x + 40,
            bottom: at.y + 30,
        });
        // SAFETY: a plain window of a system class, on this thread; never shown.
        let overlay = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                windows::core::w!("STATIC"),
                windows::core::w!(""),
                WS_POPUP,
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        // SAFETY: plain queries of our windows.
        let above = |h: HWND| unsafe { GetWindow(h, GW_HWNDPREV) }.ok();
        // SAFETY: a plain query of our window.
        let owner = |h: HWND| unsafe { GetWindow(h, GW_OWNER) }.ok();
        let over_overlay = |h: HWND| {
            let mut next = h;
            for _ in 0..4096 {
                // SAFETY: a plain query; the end of the Z order ends the walk.
                match unsafe { GetWindow(next, GW_HWNDNEXT) } {
                    Ok(n) if n == overlay => return true,
                    Ok(n) if !n.is_invalid() => next = n,
                    _ => break,
                }
            }
            false
        };
        let land = |pins: &mut PinManager| {
            let id = pins
                .pin(&renderer, &[(&image, at)], None, &region, &[])
                .unwrap();
            let handle = |h: isize| HWND(h as *mut core::ffi::c_void);
            (
                id,
                handle(pins.hwnd(id).unwrap()),
                handle(pins.chrome_hwnd(id).unwrap()),
            )
        };

        let (first, pin, chrome) = land(&mut pins);
        assert!(over_overlay(pin), "over the overlay");
        assert_eq!(above(pin), Some(chrome), "its chrome directly above it");

        // Closed while the overlay holds its chrome: its window is the next pin's.
        pins.cover(&[(overlay.0 as isize, pins.rect(first).unwrap())]);
        pins.close(first);
        pins.take_events();
        let (_, again, lent) = land(&mut pins);
        assert_eq!((again, lent), (pin, chrome), "the window is used again");
        assert_eq!(owner(lent), Some(overlay), "its chrome still the overlay's");
        assert!(over_overlay(again), "over the overlay");
        assert_eq!(above(again), Some(lent), "the lent chrome over its pin too");
        pins.uncover_at(None);
        assert_eq!(owner(lent), Some(again), "given back");
        assert_eq!(above(again), Some(lent), "and left where it is");
        // SAFETY: our window, on this thread.
        unsafe { DestroyWindow(overlay) }.unwrap();
    }

    /// A new pin is looked at once when it has landed: a hover that began under the still
    /// pointer stays with the pin under it and ends, as a leave does, with the pointer
    /// elsewhere; a pin not hovered is left as it is. The look is asked for as the pin shows
    /// and comes once.
    #[test]
    fn a_new_pin_is_looked_at_once_landed() {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SendMessageW, WM_MOUSEMOVE};
        snip_win::set_dpi_awareness().unwrap();
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let mut pins = PinManager::new(PinOptions {
            show: false,
            animate: Some(false),
        });
        let mut picture = Bitmap::new(Size { w: 40, h: 30 });
        picture.bgra.fill(0xff);
        let new_pin = |pins: &mut PinManager| {
            let id = pins
                .pin_bitmap(&renderer, &picture, Point { x: 300, y: 200 })
                .unwrap();
            let pin = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
            (id, pin, Rc::clone(&pins.find(id).unwrap().window.state))
        };
        // SAFETY: our window's timer, on this thread.
        let asked = |pin: HWND| unsafe { KillTimer(Some(pin), window::TIMER_LANDED) }.is_ok();
        let (id, pin, s) = new_pin(&mut pins);
        let hovers = |pins: &mut PinManager| {
            let events = pins.take_events();
            let count = |e: PinEvent| events.iter().filter(|x| **x == e).count();
            (
                count(PinEvent::HoverEnter(id)),
                count(PinEvent::HoverLeave(id)),
            )
        };

        // Not hovered: nothing changes, wherever the pointer is.
        window::landed(pin, &s, window::Under::Pin);
        assert_eq!(hovers(&mut pins), (0, 0));
        assert!(!asked(pin), "the look came: none is left to come");

        // SAFETY: our window, on this thread: a direct call.
        unsafe {
            SendMessageW(
                pin,
                WM_MOUSEMOVE,
                Some(WPARAM(0)),
                Some(LPARAM(0x0005_0005)),
            )
        };
        window::landed(pin, &s, window::Under::Pin);
        assert_eq!(
            hovers(&mut pins),
            (1, 0),
            "under the pointer: still hovered"
        );
        window::landed(pin, &s, window::Under::Other);
        assert_eq!(hovers(&mut pins), (0, 1), "the hover ends as a leave does");

        let (_, second, _) = new_pin(&mut pins);
        assert!(asked(second), "asked for as the pin shows");
    }

    /// The hover's check after a give-back: a hover with the pointer elsewhere (or unknown)
    /// ends; over the pin, a leave is asked for once and then it is settled; nothing while
    /// not hovered or covered again.
    #[test]
    fn the_hover_check_trusts_the_window_under_the_pointer() {
        use window::{Settle, Under, hover_verdict};
        for under in [Under::Pin, Under::Other, Under::Unknown] {
            for tracked in [false, true] {
                assert_eq!(hover_verdict(false, false, tracked, under), Settle::Done);
                assert_eq!(hover_verdict(true, true, tracked, under), Settle::Done);
            }
        }
        assert_eq!(hover_verdict(true, false, false, Under::Pin), Settle::Arm);
        assert_eq!(hover_verdict(true, false, true, Under::Pin), Settle::Done);
        for tracked in [false, true] {
            assert_eq!(
                hover_verdict(true, false, tracked, Under::Other),
                Settle::Leave
            );
            assert_eq!(
                hover_verdict(true, false, tracked, Under::Unknown),
                Settle::Leave
            );
        }
    }

    /// `drop_all` and `rebuild` destroy all existing pin and chrome windows, so they must also
    /// clear `self.cover` rather than leaving destroyed HWNDs for a later `uncover`.
    #[test]
    fn drop_all_and_rebuild_clear_stale_cover() {
        snip_win::set_dpi_awareness().unwrap();
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let mut pins = PinManager::new(PinOptions {
            show: false,
            animate: Some(false),
        });
        let mut picture = Bitmap::new(Size { w: 40, h: 30 });
        picture.bgra.fill(0xff);
        let _id = pins
            .pin_bitmap(&renderer, &picture, Point { x: 100, y: 100 })
            .unwrap();
        pins.cover = Some(Cover {
            pins: Vec::new(),
            back: false,
            ahead: false,
        });
        pins.rebuild(&renderer);
        assert!(pins.cover.is_none(), "rebuild must clear stale cover");

        pins.cover = Some(Cover {
            pins: Vec::new(),
            back: false,
            ahead: false,
        });
        pins.drop_all();
        assert!(pins.cover.is_none(), "drop_all must clear stale cover");
    }
}
