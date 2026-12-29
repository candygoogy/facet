//! The selection state machine: what the pointer and keys do while the overlay is open.

use crate::{ClosedPath, FreeformPath, Layout, Point, Rect};

/// How a zone is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Drag a rectangle.
    Rectangle,
    /// Click a window.
    Window,
    /// The whole monitor under the pointer.
    FullScreen,
    /// Draw a closed shape.
    Freeform,
}

/// A window that can be picked in Window mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    /// The window's handle, as a number.
    pub id: u64,
    /// Its visible bounds, without the shadow.
    pub bounds: Rect,
    /// Its title, or empty when the list was made without titles (the system's snapshots
    /// are: `snip_capture::title_of` reads one when asked).
    pub title: String,
}

/// A part of the selection the pointer can grab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Handle {
    /// Top edge.
    N,
    /// Bottom edge.
    S,
    /// Right edge.
    E,
    /// Left edge.
    W,
    /// Top-right corner.
    NE,
    /// Top-left corner.
    NW,
    /// Bottom-right corner.
    SE,
    /// Bottom-left corner.
    SW,
    /// The inside: dragging it moves the whole selection.
    Body,
}

/// A pointer event, in physical pixels on the virtual desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pointer {
    /// The pointer moved.
    Move(Point),
    /// The main button went down.
    Down(Point),
    /// The main button came up.
    Up(Point),
}

/// A key the selection reacts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelKey {
    /// Cancel the whole capture; during keyboard selection, leave it.
    Escape,
    /// Accept the selection. The selection itself ignores it (the caller acts on it),
    /// except during keyboard selection, whose rectangle it selects.
    Confirm,
}

/// A selected zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Region {
    /// A rectangle (Rectangle, Window and Full screen modes).
    Rect(Rect),
    /// A closed shape (Freeform mode).
    Path(ClosedPath),
}

/// What the caller should do after an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing the selection draws has changed.
    None,
    /// Something the selection draws has changed: paint again.
    Redraw,
    /// The pointer was released on a valid selection.
    Selected(Region),
    /// The capture is cancelled.
    Cancelled,
}

/// A drag must move at least this far on both axes to select anything.
// TODO(F7 observe): Rectangle: minimum size
pub const MIN_DRAG_PX: i32 = 3;

/// The smallest selection, in pixels on each side: what a drag of `MIN_DRAG_PX` makes.
/// Resizing stops here.
const MIN_SIZE_PX: i32 = MIN_DRAG_PX + 1;

#[derive(Debug, Clone)]
enum Phase {
    /// Nothing selected and no button down.
    Idle,
    /// A rectangle is being dragged out. Both points are inside the virtual bounds.
    Dragging { anchor: Point, current: Point },
    /// A freeform shape is being drawn. Its points are inside the virtual bounds.
    Drawing(FreeformPath),
    /// A region is selected.
    Selected,
    /// Rectangle and Freeform modes: the button went down outside the selected region. The
    /// region stays as it is until the drag is far enough to count, as for a first
    /// selection; then it goes and a new rectangle or shape is drawn from `anchor`.
    Restarting {
        anchor: Point,
        /// Freeform mode: the shape drawn so far, and the pixels it covers.
        path: Option<(FreeformPath, Rect)>,
    },
    /// A handle of the selected rectangle is being dragged.
    Adjusting {
        handle: Handle,
        start: Point,
        original: Rect,
    },
    /// Rectangle mode, keyboard selection ([`Selection::start_keyboard`]): the arrow keys
    /// move and resize this rectangle, inside the virtual bounds, until Enter selects it.
    Keyboard(Rect),
}

/// The selection on the overlay, driven by pointer and key events.
///
/// Every region it holds is non-empty and inside the layout's virtual bounds.
#[derive(Debug, Clone)]
pub struct Selection {
    mode: Mode,
    layout: Layout,
    /// Front to back.
    windows: Vec<WindowInfo>,
    handle_px: i32,
    phase: Phase,
    /// Set in the `Selected` and `Adjusting` phases.
    region: Option<Region>,
    /// Index into `windows` of the window under the pointer, in Window mode.
    hover: Option<usize>,
    /// Index into `windows` of the window picked in Window mode, while the region is its
    /// rectangle ([`Selection::picked_window`]).
    picked: Option<usize>,
    /// The last pointer position seen.
    pointer: Option<Point>,
    /// Rectangle mode: the zone lit under the pointer ([`Selection::set_zone`]), with
    /// nothing selected; a press holds it until it is taken or let go. `None` in other
    /// modes and phases.
    zone: Option<Rect>,
    /// How far, in pixels, a press on a lit zone may move on either axis and still click
    /// it ([`Selection::set_zone_slop`]); [`MIN_DRAG_PX`] until set.
    zone_slop: u32,
    /// The bounds of the freeform shape selected or being drawn, kept as it grows.
    freeform_bounds: Option<Rect>,
    /// Counts the changes to what the selection draws ([`Selection::revision`]).
    revision: u64,
}

impl Selection {
    /// A selection with nothing selected yet. `windows` are listed front to back;
    /// `handle_px` is how far from an edge, in pixels, a handle can be grabbed.
    pub fn new(mode: Mode, layout: Layout, windows: Vec<WindowInfo>, handle_px: i32) -> Selection {
        Selection {
            mode,
            layout,
            windows,
            handle_px: handle_px.max(0),
            phase: Phase::Idle,
            region: None,
            hover: None,
            picked: None,
            pointer: None,
            zone: None,
            zone_slop: MIN_DRAG_PX.unsigned_abs(),
            freeform_bounds: None,
            revision: 0,
        }
    }

    /// A number that changes whenever what the selection draws may have changed (the
    /// region, the rectangle or shape being drawn, the window under the pointer, the mode),
    /// and stays the same otherwise: compare two to tell whether to paint again.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Where the last pointer event was; `None` before the first.
    pub fn pointer(&self) -> Option<Point> {
        self.pointer
    }

    /// Whether the selection follows the pointer now: a rectangle or a freeform shape being
    /// drawn (a new one included, pressed outside the selection), or a handle of the
    /// selection being dragged. False in Window and Full screen modes, where a press only
    /// picks what is under it.
    pub fn follows_pointer(&self) -> bool {
        matches!(
            self.phase,
            Phase::Dragging { .. }
                | Phase::Drawing(_)
                | Phase::Adjusting { .. }
                | Phase::Restarting { .. }
        )
    }

    /// The handle being dragged while the selected rectangle is resized or moved
    /// ([`Handle::Body`]); `None` otherwise.
    pub fn adjusting(&self) -> Option<Handle> {
        match self.phase {
            Phase::Adjusting { handle, .. } => Some(handle),
            _ => None,
        }
    }

    /// The handle being dragged, the press origin, and the original rectangle before the
    /// resize began; `None` when not adjusting a handle.
    pub fn adjusting_state(&self) -> Option<(Handle, Point, Rect)> {
        match self.phase {
            Phase::Adjusting {
                handle,
                start,
                original,
            } => Some((handle, start, original)),
            _ => None,
        }
    }

    /// The fixed anchor corner of a rectangle drag under way (or a restart drag waiting to
    /// pass the minimum size); `None` otherwise.
    pub fn dragging_anchor(&self) -> Option<Point> {
        match self.phase {
            Phase::Dragging { anchor, .. } | Phase::Restarting { anchor, path: None } => {
                Some(anchor)
            }
            _ => None,
        }
    }

    /// The desktop windows passed when the selection opened, front to back.
    pub fn windows(&self) -> &[WindowInfo] {
        &self.windows
    }

    /// Narrows the windows named in `narrowed` (by id) to what they show, as a look that
    /// ended after the selection opened found it. In Window mode with nothing selected, the
    /// window under the pointer is looked for again. True when what the selection draws
    /// changed.
    pub fn narrow_windows(&mut self, narrowed: &[(u64, Rect)]) -> bool {
        let hovered = self.hover_window().map(|w| w.bounds);
        let mut any = false;
        for w in &mut self.windows {
            if let Some(&(_, shown)) = narrowed.iter().find(|(id, _)| *id == w.id)
                && w.bounds != shown
            {
                w.bounds = shown;
                any = true;
            }
        }
        if !any || self.mode != Mode::Window || !matches!(self.phase, Phase::Idle) {
            return false;
        }
        let before = self.hover;
        self.hover = self.pointer.and_then(|p| self.window_at(p));
        let changed = self.hover != before || self.hover_window().map(|w| w.bounds) != hovered;
        if changed {
            self.revision += 1;
        }
        changed
    }

    /// Whether the drag under way counts: a rectangle or freeform shape drawn past the
    /// minimum size (a release now would select it), or a handle of the selection moved at
    /// least [`MIN_DRAG_PX`] either way. A click, or a smaller drag, does not count. The
    /// overlay's capture bar leaves while one does.
    pub fn drag_counts(&self) -> bool {
        let min = MIN_DRAG_PX.unsigned_abs();
        match &self.phase {
            Phase::Dragging { anchor, current } => {
                self.zone.is_none()
                    && anchor.x.abs_diff(current.x) >= min
                    && anchor.y.abs_diff(current.y) >= min
            }
            Phase::Drawing(_) => self
                .freeform_bounds
                .is_some_and(|b| b.width() >= min && b.height() >= min),
            Phase::Adjusting { start, .. } => self
                .pointer
                .is_some_and(|p| p.x.abs_diff(start.x) >= min || p.y.abs_diff(start.y) >= min),
            Phase::Idle | Phase::Selected | Phase::Restarting { .. } | Phase::Keyboard(_) => false,
        }
    }

    /// The pixels the freeform shape selected or being drawn covers (its points' bounds,
    /// right and bottom exclusive); `None` without one. Kept as the shape grows, so asking
    /// costs nothing.
    pub fn freeform_bounds(&self) -> Option<Rect> {
        match (&self.phase, &self.region) {
            (Phase::Drawing(_), _) | (_, Some(Region::Path(_))) => self.freeform_bounds,
            _ => None,
        }
    }

    /// The current mode.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Switches mode and drops any selection. In Full screen mode the monitor under the
    /// last known pointer position is selected at once.
    pub fn set_mode(&mut self, mode: Mode) -> Outcome {
        self.revision += 1;
        self.mode = mode;
        self.phase = Phase::Idle;
        self.region = None;
        self.hover = None;
        self.zone = None;
        match (mode, self.pointer) {
            (Mode::FullScreen, Some(p)) => self.select_monitor(p),
            (Mode::Window, Some(p)) => {
                self.hover = self.window_at(p);
                Outcome::Redraw
            }
            _ => Outcome::Redraw,
        }
    }

    /// Handles a pointer event.
    pub fn on_pointer(&mut self, ev: Pointer) -> Outcome {
        let drawing = matches!(self.phase, Phase::Dragging { .. } | Phase::Drawing(_));
        let outcome = self.pointer_event(ev);
        // A release that selects nothing ends the drawing, and what it drew goes.
        let ended = drawing && !matches!(self.phase, Phase::Dragging { .. } | Phase::Drawing(_));
        if outcome != Outcome::None || ended {
            self.revision += 1;
        }
        outcome
    }

    fn pointer_event(&mut self, ev: Pointer) -> Outcome {
        let p = match ev {
            Pointer::Move(p) | Pointer::Down(p) | Pointer::Up(p) => p,
        };
        self.pointer = Some(p);
        // Each arm puts back the phase it leaves the selection in.
        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Idle => self.idle(ev, p),
            Phase::Dragging {
                anchor,
                current: before,
            } => {
                let current = self.clamp_point(p);
                match ev {
                    Pointer::Move(_) | Pointer::Down(_) => {
                        self.phase = Phase::Dragging { anchor, current };
                        // A press on a lit zone draws nothing until it is let go.
                        if current == before || self.zone.is_some() {
                            Outcome::None
                        } else {
                            Outcome::Redraw
                        }
                    }
                    // A click on a lit zone takes it, as if it had been dragged out; a release
                    // past the drag threshold from the press is a drag, the zone let go.
                    Pointer::Up(_)
                        if self.zone.is_some()
                            && anchor.x.abs_diff(current.x) < self.zone_slop
                            && anchor.y.abs_diff(current.y) < self.zone_slop =>
                    {
                        match self.zone.take() {
                            Some(zone) => self.select(Region::Rect(zone)),
                            None => Outcome::None,
                        }
                    }
                    Pointer::Up(_) => {
                        self.zone = None;
                        let dragged_far_enough = anchor.x.abs_diff(current.x)
                            >= MIN_DRAG_PX.unsigned_abs()
                            && anchor.y.abs_diff(current.y) >= MIN_DRAG_PX.unsigned_abs();
                        if dragged_far_enough {
                            let rect = Rect::from_points(anchor, current);
                            debug_assert!(
                                rect.width() >= MIN_SIZE_PX as u32
                                    && rect.height() >= MIN_SIZE_PX as u32,
                                "dragged selection rect must meet minimum size"
                            );
                            self.select(Region::Rect(rect))
                        } else {
                            // A click or a tiny drag selects nothing.
                            self.phase = Phase::Idle;
                            Outcome::None
                        }
                    }
                }
            }
            Phase::Drawing(mut path) => {
                let count = path.points().len();
                let q = self.clamp_point(p);
                path.push(q);
                let grew = path.points().len() != count;
                if grew {
                    self.freeform_bounds = Some(grow_to(self.freeform_bounds, q));
                }
                match ev {
                    Pointer::Move(_) | Pointer::Down(_) => {
                        self.phase = Phase::Drawing(path);
                        if grew { Outcome::Redraw } else { Outcome::None }
                    }
                    // A click or a tiny shape selects nothing.
                    Pointer::Up(_) => match path.close() {
                        Some(closed) => self.select(Region::Path(closed)),
                        None => Outcome::None,
                    },
                }
            }
            Phase::Selected => match (ev, self.handle_at(p), &self.region) {
                (Pointer::Down(_), Some(handle), Some(Region::Rect(original))) => {
                    self.phase = Phase::Adjusting {
                        handle,
                        start: p,
                        original: *original,
                    };
                    Outcome::None
                }
                // A press outside the selection starts a new one, once dragged far enough.
                // TODO(F7 observe): After release, Quick markup on: handles and toolbar stay.
                (Pointer::Down(_), None, Some(region)) if self.restarts_here(region, p) => {
                    let q = self.clamp_point(p);
                    let path = (self.mode == Mode::Freeform).then(|| {
                        let mut path = FreeformPath::new();
                        path.push(q);
                        (path, grow_to(None, q))
                    });
                    self.phase = Phase::Restarting { anchor: q, path };
                    Outcome::None
                }
                _ => {
                    self.phase = Phase::Selected;
                    Outcome::None
                }
            },
            Phase::Restarting { anchor, path } => self.restarting(ev, anchor, path, p),
            // The pointer moving leaves the keyboard's rectangle as it is; a press drops it
            // and starts a drag, as with nothing selected.
            Phase::Keyboard(rect) => match ev {
                Pointer::Down(_) => self.idle(ev, p),
                Pointer::Move(_) | Pointer::Up(_) => {
                    self.phase = Phase::Keyboard(rect);
                    Outcome::None
                }
            },
            Phase::Adjusting {
                handle,
                start,
                original,
            } => {
                let adjusted = self.adjust(handle, start, original, p);
                let same = self.region == Some(Region::Rect(adjusted));
                self.region = Some(Region::Rect(adjusted));
                self.phase = match ev {
                    Pointer::Up(_) => Phase::Selected,
                    Pointer::Move(_) | Pointer::Down(_) => Phase::Adjusting {
                        handle,
                        start,
                        original,
                    },
                };
                // A release always counts: the caller places things for the final region.
                if same && !matches!(ev, Pointer::Up(_)) {
                    Outcome::None
                } else {
                    Outcome::Redraw
                }
            }
        }
    }

    /// A right-click: in Rectangle and Freeform modes, drops the selection and any drag
    /// under way, back to how the overlay opened in that mode (`Redraw`). With nothing to
    /// drop, and in Window and Full screen modes, it does nothing (`None`).
    pub fn clear(&mut self) -> Outcome {
        let by_hand = matches!(self.mode, Mode::Rectangle | Mode::Freeform);
        if !by_hand || (matches!(self.phase, Phase::Idle) && self.region.is_none()) {
            return Outcome::None;
        }
        self.revision += 1;
        self.phase = Phase::Idle;
        self.region = None;
        self.zone = None;
        self.freeform_bounds = None;
        Outcome::Redraw
    }

    /// Clears any standing selection regardless of mode (including Window and FullScreen)
    /// without re-selecting the monitor: used when leaving Video mode back to Photo mode with
    /// Quick markup off so no orphan selection stays on screen.
    pub fn clear_any(&mut self) -> Outcome {
        if matches!(self.phase, Phase::Idle)
            && self.region.is_none()
            && self.picked.is_none()
            && self.zone.is_none()
        {
            return Outcome::None;
        }
        self.revision += 1;
        self.phase = Phase::Idle;
        self.region = None;
        self.picked = None;
        self.zone = None;
        self.freeform_bounds = None;
        self.hover = if self.mode == Mode::Window {
            self.pointer.and_then(|p| self.window_at(p))
        } else {
            None
        };
        Outcome::Redraw
    }

    /// Whether a press of the main button at `p` would start a new selection: a region is
    /// selected, `p` is on none of its handles, and the mode starts over there (outside a
    /// rectangle, outside a freeform shape). The overlay holds such a press back once
    /// something is drawn on the selection.
    pub fn press_restarts(&self, p: Point) -> bool {
        match (&self.phase, &self.region) {
            (Phase::Selected, Some(region)) => {
                self.handle_at(p).is_none() && self.restarts_here(region, p)
            }
            _ => false,
        }
    }

    /// Puts back `earlier`, a copy of this selection from before a right-click cleared it
    /// ([`Selection::clear`]): its region and phase come back, and the revision moves on,
    /// so whoever compares revisions sees the change.
    pub fn restore(&mut self, earlier: Selection) {
        let revision = self.revision.max(earlier.revision) + 1;
        *self = earlier;
        self.revision = revision;
    }

    /// Handles a key. Escape cancels in every phase but keyboard selection, which it leaves
    /// (`Redraw`, back to nothing selected); Confirm changes nothing, except during
    /// keyboard selection, whose rectangle it selects.
    pub fn on_key(&mut self, key: SelKey) -> Outcome {
        if let Phase::Keyboard(rect) = self.phase {
            self.revision += 1;
            return match key {
                SelKey::Escape => {
                    self.phase = Phase::Idle;
                    Outcome::Redraw
                }
                SelKey::Confirm => self.select(Region::Rect(rect)),
            };
        }
        match key {
            SelKey::Escape => {
                self.revision += 1;
                self.phase = Phase::Idle;
                self.region = None;
                self.hover = None;
                self.zone = None;
                Outcome::Cancelled
            }
            SelKey::Confirm => Outcome::None,
        }
    }

    /// The selected region, once something is selected.
    pub fn region(&self) -> Option<&Region> {
        self.region.as_ref()
    }

    /// The rectangle being dragged out right now, or moved and resized by the keyboard,
    /// for painting it and its size label.
    /// `None` while a press holds a lit zone: it shows the zone, not a rectangle.
    pub fn dragging_rect(&self) -> Option<Rect> {
        match self.phase {
            Phase::Dragging { .. } if self.zone.is_some() => None,
            Phase::Dragging { anchor, current } => Some(Rect::from_points(anchor, current)),
            Phase::Keyboard(rect) => Some(rect),
            _ => None,
        }
    }

    /// Starts keyboard selection, as Enter does in Snipping Tool ("Press "Enter" key to
    /// start selecting an area"): in Rectangle mode with nothing selected or dragged, a
    /// rectangle half the size of the monitor under the pointer (the first, without one),
    /// centred on it (`Redraw`). Otherwise nothing (`None`).
    // TODO(F7 observe): the rectangle Snipping Tool starts keyboard selection with.
    pub fn start_keyboard(&mut self) -> Outcome {
        if self.mode != Mode::Rectangle
            || !matches!(self.phase, Phase::Idle)
            || self.region.is_some()
        {
            return Outcome::None;
        }
        self.zone = None;
        let vb = self.layout.virtual_bounds();
        let monitor = match self.pointer {
            Some(at) => Some(self.layout.nearest(at)),
            None => self.layout.monitors().first(),
        };
        let Some(m) = monitor.map(|m| m.bounds) else {
            return Outcome::None;
        };
        let (w, h) = (m.width() / 2, m.height() / 2);
        let (w, h) = (
            i64::from(w).max(i64::from(MIN_SIZE_PX)),
            i64::from(h).max(i64::from(MIN_SIZE_PX)),
        );
        let left = i64::from(m.left) + (i64::from(m.width()) - w) / 2;
        let top = i64::from(m.top) + (i64::from(m.height()) - h) / 2;
        let clamp_i32 =
            |v: i64| i32::try_from(v).unwrap_or(if v < 0 { i32::MIN } else { i32::MAX });
        let rect = Rect {
            left: clamp_i32(left),
            top: clamp_i32(top),
            right: clamp_i32(left + w),
            bottom: clamp_i32(top + h),
        }
        .clamp_to(&vb);
        self.revision += 1;
        self.phase = Phase::Keyboard(rect);
        Outcome::Redraw
    }

    /// The rectangle of keyboard selection while it runs ([`Selection::start_keyboard`]);
    /// `None` otherwise.
    pub fn keyboard_rect(&self) -> Option<Rect> {
        match self.phase {
            Phase::Keyboard(rect) => Some(rect),
            _ => None,
        }
    }

    /// The rectangle the arrow keys move and resize ([`Selection::keyboard_step`]): keyboard
    /// selection's while it runs, or in Rectangle mode the selected rectangle while it
    /// stands (no handle dragged, no new one drawn). `None` otherwise.
    pub fn arrow_rect(&self) -> Option<Rect> {
        match (&self.phase, &self.region) {
            (Phase::Keyboard(rect), _) => Some(*rect),
            (Phase::Selected, Some(Region::Rect(rect))) if self.mode == Mode::Rectangle => {
                Some(*rect)
            }
            _ => None,
        }
    }

    /// An arrow key on [`Selection::arrow_rect`]'s rectangle: moves it by `dx`, `dy` pixels,
    /// or with `resize` moves its bottom-right corner, inside the virtual bounds and no
    /// smaller than the minimum size. During keyboard selection the rectangle stays the
    /// keyboard's; a standing selection stays selected, moved. `Redraw` when it changed,
    /// `None` when it did not or there is no such rectangle.
    pub fn keyboard_step(&mut self, dx: i32, dy: i32, resize: bool) -> Outcome {
        let Some(rect) = self.arrow_rect() else {
            return Outcome::None;
        };
        let vb = self.layout.virtual_bounds();
        let moved = if resize {
            Rect {
                right: rect
                    .right
                    .saturating_add(dx)
                    .max(rect.left.saturating_add(MIN_SIZE_PX))
                    .min(vb.right),
                bottom: rect
                    .bottom
                    .saturating_add(dy)
                    .max(rect.top.saturating_add(MIN_SIZE_PX))
                    .min(vb.bottom),
                ..rect
            }
        } else {
            move_clamped(rect, dx, dy, vb)
        };
        if moved == rect {
            return Outcome::None;
        }
        self.revision += 1;
        match self.phase {
            Phase::Keyboard(_) => self.phase = Phase::Keyboard(moved),
            _ => self.region = Some(Region::Rect(moved)),
        }
        Outcome::Redraw
    }

    /// The points of the freeform shape being drawn right now, for painting it.
    pub fn drawing_points(&self) -> Option<&[Point]> {
        match &self.phase {
            Phase::Drawing(path) => Some(path.points()),
            _ => None,
        }
    }

    /// The window under the pointer in Window mode, to highlight it.
    pub fn hover_window(&self) -> Option<&WindowInfo> {
        self.hover.and_then(|i| self.windows.get(i))
    }

    /// Rectangle mode, nothing selected and no button held: lights `zone` (clipped to the
    /// virtual bounds), or nothing. A press then holds it: released before
    /// [`Selection::release_zone`], it selects the zone as a drag of that rectangle would,
    /// the way Window mode's click selects its window. True when what the selection shows
    /// changed; other modes and phases ignore it.
    pub fn set_zone(&mut self, zone: Option<Rect>) -> bool {
        if self.mode != Mode::Rectangle
            || !matches!(self.phase, Phase::Idle)
            || self.region.is_some()
        {
            return false;
        }
        let zone = zone.and_then(|r| r.intersect(&self.layout.virtual_bounds()));
        if zone == self.zone {
            return false;
        }
        self.zone = zone;
        self.revision += 1;
        true
    }

    /// A press that holds a lit zone moved too far for a click: the zone goes, and the drag
    /// draws its rectangle from the press point as it would have without one, or from
    /// `anchor` (the press point snapped, as a press with no zone lit would have been). True
    /// when a zone went.
    pub fn release_zone(&mut self, anchor: Option<Point>) -> bool {
        if !matches!(self.phase, Phase::Dragging { .. }) || self.zone.take().is_none() {
            return false;
        }
        if let Some(p) = anchor {
            let p = self.clamp_point(p);
            if let Phase::Dragging { anchor, .. } = &mut self.phase {
                *anchor = p;
            }
        }
        self.revision += 1;
        true
    }

    /// A press that lit nothing is a click on `zone` (clipped to the virtual bounds), as the
    /// overlay decided: the release that comes next takes it as a click on a lit zone
    /// would, wherever the drag's start was snapped. True when it holds it now; only while
    /// a press in Rectangle mode holds no zone.
    pub fn hold_zone(&mut self, zone: Rect) -> bool {
        let Phase::Dragging { anchor, current } = &mut self.phase else {
            return false;
        };
        if self.mode != Mode::Rectangle || self.region.is_some() || self.zone.is_some() {
            return false;
        }
        let Some(zone) = zone.intersect(&self.layout.virtual_bounds()) else {
            return false;
        };
        *anchor = *current;
        self.zone = Some(zone);
        self.revision += 1;
        true
    }

    /// How far, in pixels, the press on a lit zone may move on either axis and still click
    /// it (the overlay's slop in DIPs, at the pointer's monitor), never under
    /// [`MIN_DRAG_PX`].
    pub fn set_zone_slop(&mut self, px: u32) {
        self.zone_slop = px.max(MIN_DRAG_PX.unsigned_abs());
    }

    /// The zone lit in Rectangle mode, held by a press or not.
    pub fn zone(&self) -> Option<Rect> {
        self.zone
    }

    /// What the highlight shows, in the look of Window mode's: the window under the pointer
    /// in Window mode, the lit zone in Rectangle mode.
    pub fn hover_rect(&self) -> Option<Rect> {
        match self.mode {
            Mode::Window => self.hover_window().map(|w| w.bounds),
            Mode::Rectangle => self.zone,
            Mode::FullScreen | Mode::Freeform => None,
        }
    }

    /// The window picked in Window mode, while the selection is still its rectangle (not
    /// moved by a handle since): a recording follows it, not the place it was.
    pub fn picked_window(&self) -> Option<&WindowInfo> {
        let w = self.picked.and_then(|i| self.windows.get(i))?;
        let rect = w.bounds.intersect(&self.layout.virtual_bounds())?;
        (self.mode == Mode::Window && self.region == Some(Region::Rect(rect))).then_some(w)
    }

    /// Whether there is any window to pick in Window mode.
    pub fn has_windows(&self) -> bool {
        !self.windows.is_empty()
    }

    /// The handle of the selected rectangle under `p`, if any. Edges can be grabbed within
    /// `handle_px` on either side; where two edges are in reach, the nearer one wins.
    pub fn handle_at(&self, p: Point) -> Option<Handle> {
        let Some(Region::Rect(r)) = &self.region else {
            return None;
        };
        let reach = i64::from(self.handle_px);
        let (x, y) = (i64::from(p.x), i64::from(p.y));
        let (left, top, right, bottom) = (
            i64::from(r.left),
            i64::from(r.top),
            i64::from(r.right),
            i64::from(r.bottom),
        );
        if x < left - reach || x > right + reach || y < top - reach || y > bottom + reach {
            return None;
        }
        let near = |a: i64, b: i64| (a - b).abs();
        let horizontal = if near(x, left) <= reach && near(x, left) <= near(x, right) {
            Some(Handle::W)
        } else if near(x, right) <= reach {
            Some(Handle::E)
        } else {
            None
        };
        let vertical = if near(y, top) <= reach && near(y, top) <= near(y, bottom) {
            Some(Handle::N)
        } else if near(y, bottom) <= reach {
            Some(Handle::S)
        } else {
            None
        };
        match (horizontal, vertical) {
            (Some(Handle::W), Some(Handle::N)) => Some(Handle::NW),
            (Some(Handle::E), Some(Handle::N)) => Some(Handle::NE),
            (Some(Handle::W), Some(Handle::S)) => Some(Handle::SW),
            (Some(Handle::E), Some(Handle::S)) => Some(Handle::SE),
            (Some(h), None) | (None, Some(h)) => Some(h),
            _ => r.contains(p).then_some(Handle::Body),
        }
    }

    fn idle(&mut self, ev: Pointer, p: Point) -> Outcome {
        match self.mode {
            Mode::Rectangle => match ev {
                Pointer::Down(_) => {
                    let q = self.clamp_point(p);
                    self.phase = Phase::Dragging {
                        anchor: q,
                        current: q,
                    };
                    Outcome::Redraw
                }
                Pointer::Move(_) | Pointer::Up(_) => Outcome::None,
            },
            // TODO(F7 observe): Window: highlight look, what counts as a window, click to pick
            // (picked on release, by the topmost window under the pointer).
            Mode::Window => {
                let hover = self.window_at(p);
                let changed = hover != self.hover;
                self.hover = hover;
                let picked = hover
                    .and_then(|i| self.windows.get(i))
                    .and_then(|w| w.bounds.intersect(&self.layout.virtual_bounds()));
                match (ev, picked) {
                    (Pointer::Up(_), Some(r)) => {
                        let outcome = self.select(Region::Rect(r));
                        self.picked = hover;
                        outcome
                    }
                    _ if changed => Outcome::Redraw,
                    _ => Outcome::None,
                }
            }
            // TODO(F7 observe): Full screen: which monitor is taken (under the mouse, or all)
            Mode::FullScreen => self.select_monitor(p),
            Mode::Freeform => match ev {
                Pointer::Down(_) => {
                    let mut path = FreeformPath::new();
                    let q = self.clamp_point(p);
                    self.freeform_bounds = Some(grow_to(None, q));
                    path.push(q);
                    self.phase = Phase::Drawing(path);
                    Outcome::Redraw
                }
                Pointer::Move(_) | Pointer::Up(_) => Outcome::None,
            },
        }
    }

    /// Whether a press at `p`, on no handle, starts a new selection in place of `region`:
    /// in Rectangle mode anywhere off the rectangle and its handles, in Freeform mode
    /// anywhere off the shape. Window and Full screen modes pick, they draw nothing.
    fn restarts_here(&self, region: &Region, p: Point) -> bool {
        match (self.mode, region) {
            (Mode::Rectangle, Region::Rect(_)) => true,
            (Mode::Freeform, Region::Path(path)) => !path.contains(p),
            _ => false,
        }
    }

    /// The `Restarting` phase: the old region stays until the drag from `anchor` is far
    /// enough to select something (the rules of a first selection), then the new rectangle
    /// or shape replaces it on the screen. A release before that leaves it as it was.
    fn restarting(
        &mut self,
        ev: Pointer,
        anchor: Point,
        path: Option<(FreeformPath, Rect)>,
        p: Point,
    ) -> Outcome {
        let current = self.clamp_point(p);
        let path = path.map(|(mut path, bounds)| {
            path.push(current);
            (path, grow_to(Some(bounds), current))
        });
        let released = matches!(ev, Pointer::Up(_));
        let min = MIN_DRAG_PX.unsigned_abs();
        let counts = match &path {
            None => anchor.x.abs_diff(current.x) >= min && anchor.y.abs_diff(current.y) >= min,
            Some((path, bounds)) => {
                bounds.width() >= min && bounds.height() >= min && path.has_three_distinct()
            }
        };
        if !counts {
            self.phase = if released {
                Phase::Selected
            } else {
                Phase::Restarting { anchor, path }
            };
            return Outcome::None;
        }
        self.region = None;
        self.phase = match path {
            None => Phase::Dragging { anchor, current },
            Some((path, bounds)) => {
                self.freeform_bounds = Some(bounds);
                Phase::Drawing(path)
            }
        };
        // A drag so quick that no move came before its release still selects.
        if released {
            return self.pointer_event(ev);
        }
        Outcome::Redraw
    }

    fn select(&mut self, region: Region) -> Outcome {
        match &region {
            Region::Rect(r) => {
                debug_assert!(!r.is_empty(), "selected rect must be non-empty");
                debug_assert_eq!(
                    r.intersect(&self.layout.virtual_bounds()),
                    Some(*r),
                    "selected rect must lie within virtual bounds"
                );
            }
            Region::Path(path) => {
                let b = path.bounds();
                debug_assert!(!b.is_empty(), "selected path must be non-empty");
                debug_assert_eq!(
                    b.intersect(&self.layout.virtual_bounds()),
                    Some(b),
                    "selected path must lie within virtual bounds"
                );
            }
        }
        if let Region::Path(path) = &region {
            self.freeform_bounds = Some(path.bounds());
        }
        self.region = Some(region.clone());
        self.phase = Phase::Selected;
        self.hover = None;
        self.picked = None;
        self.zone = None;
        Outcome::Selected(region)
    }

    fn select_monitor(&mut self, p: Point) -> Outcome {
        let bounds = self.layout.nearest(p).bounds;
        match bounds.intersect(&self.layout.virtual_bounds()) {
            Some(r) => self.select(Region::Rect(r)),
            None => Outcome::None,
        }
    }

    fn window_at(&self, p: Point) -> Option<usize> {
        self.windows.iter().position(|w| w.bounds.contains(p))
    }

    /// `p` moved to the nearest pixel inside the virtual bounds.
    fn clamp_point(&self, p: Point) -> Point {
        let vb = self.layout.virtual_bounds();
        Point {
            x: p.x.min(vb.right.saturating_sub(1)).max(vb.left),
            y: p.y.min(vb.bottom.saturating_sub(1)).max(vb.top),
        }
    }

    /// `original` with `handle` dragged from `start` to `p`, kept inside the virtual bounds
    /// and at least `MIN_SIZE_PX` on each side (unless it started smaller).
    fn adjust(&self, handle: Handle, start: Point, original: Rect, p: Point) -> Rect {
        let vb = self.layout.virtual_bounds();
        let dx = p.x.saturating_sub(start.x);
        let dy = p.y.saturating_sub(start.y);
        if handle == Handle::Body {
            return move_clamped(original, dx, dy, vb);
        }
        let mut r = original;
        if matches!(handle, Handle::W | Handle::NW | Handle::SW) {
            r.left = original
                .left
                .saturating_add(dx)
                .min(original.right.saturating_sub(MIN_SIZE_PX))
                .max(vb.left);
        }
        if matches!(handle, Handle::E | Handle::NE | Handle::SE) {
            r.right = original
                .right
                .saturating_add(dx)
                .max(original.left.saturating_add(MIN_SIZE_PX))
                .min(vb.right);
        }
        if matches!(handle, Handle::N | Handle::NW | Handle::NE) {
            r.top = original
                .top
                .saturating_add(dy)
                .min(original.bottom.saturating_sub(MIN_SIZE_PX))
                .max(vb.top);
        }
        if matches!(handle, Handle::S | Handle::SW | Handle::SE) {
            r.bottom = original
                .bottom
                .saturating_add(dy)
                .max(original.top.saturating_add(MIN_SIZE_PX))
                .min(vb.bottom);
        }
        r
    }
}

/// Moves `rect` by `(dx, dy)` and clamps it inside `bounds` in `i64`, preserving its size
/// even when `dx` or `dy` would saturate `i32` addition.
fn move_clamped(rect: Rect, dx: i32, dy: i32, bounds: Rect) -> Rect {
    let span = |start: i32, end: i32| if end > start { end.abs_diff(start) } else { 0 };
    let clamp_i32 = |v: i64| i32::try_from(v).unwrap_or(if v < 0 { i32::MIN } else { i32::MAX });
    let axis = |start: i32, len: u32, delta: i32, min: i32, max: i32| -> (i32, i32) {
        let len = i64::from(len).min(i64::from(span(min, max)));
        let latest = (i64::from(max) - len).max(i64::from(min));
        let new_start = (i64::from(start) + i64::from(delta)).clamp(i64::from(min), latest);
        (clamp_i32(new_start), clamp_i32(new_start + len))
    };
    let (left, right) = axis(rect.left, rect.width(), dx, bounds.left, bounds.right);
    let (top, bottom) = axis(rect.top, rect.height(), dy, bounds.top, bounds.bottom);
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

/// `bounds` grown to take in pixel `p` (right and bottom exclusive).
fn grow_to(bounds: Option<Rect>, p: Point) -> Rect {
    let px = Rect {
        left: p.x,
        top: p.y,
        right: p.x.saturating_add(1),
        bottom: p.y.saturating_add(1),
    };
    bounds.map_or(px, |b| b.union(&px))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{point as p, rect as r};
    use crate::{Monitor, MonitorId};

    const HANDLE: i32 = 8;

    fn monitor(id: u32, bounds: Rect) -> Monitor {
        Monitor {
            id: MonitorId(id),
            bounds,
            scale_percent: 100,
            hdr: false,
        }
    }

    fn one_monitor() -> Layout {
        Layout::new(vec![monitor(1, r(0, 0, 3840, 2160))]).unwrap()
    }

    fn two_monitors() -> Layout {
        Layout::new(vec![
            monitor(1, r(0, 0, 3840, 2160)),
            monitor(2, r(3840, 0, 5760, 1080)),
        ])
        .unwrap()
    }

    fn windows() -> Vec<WindowInfo> {
        vec![
            WindowInfo {
                id: 1,
                bounds: r(0, 0, 500, 500),
                title: "A".into(),
            },
            WindowInfo {
                id: 2,
                bounds: r(0, 0, 3840, 2160),
                title: "B".into(),
            },
        ]
    }

    fn rect_mode() -> Selection {
        Selection::new(Mode::Rectangle, one_monitor(), vec![], HANDLE)
    }

    fn freeform_mode() -> Selection {
        Selection::new(Mode::Freeform, one_monitor(), vec![], HANDLE)
    }

    fn dragging(mut s: Selection, from: Point, to: Point) -> Selection {
        s.on_pointer(Pointer::Down(from));
        s.on_pointer(Pointer::Move(to));
        s
    }

    fn selected_rect(s: &Selection) -> Option<Rect> {
        match s.region() {
            Some(Region::Rect(r)) => Some(*r),
            _ => None,
        }
    }

    /// Rectangle mode with 100,100..401,301 selected.
    fn with_selection() -> Selection {
        let mut s = dragging(rect_mode(), p(100, 100), p(400, 300));
        s.on_pointer(Pointer::Up(p(400, 300)));
        assert_eq!(selected_rect(&s), Some(r(100, 100, 401, 301)));
        s
    }

    #[test]
    fn a_press_restarts_only_outside_the_selection_and_its_handles() {
        let s = with_selection();
        assert!(s.press_restarts(p(700, 500)));
        // Inside, and on a handle just outside the edge: no.
        assert!(!s.press_restarts(p(200, 200)));
        assert!(!s.press_restarts(p(100 - HANDLE, 200)));
        // Nothing selected yet: a press makes the first selection, it does not restart.
        assert!(!rect_mode().press_restarts(p(700, 500)));
    }

    #[test]
    fn restore_brings_back_a_cleared_selection_with_a_new_revision() {
        let mut s = with_selection();
        let earlier = s.clone();
        assert_eq!(s.clear(), Outcome::Redraw);
        let cleared = s.revision();
        s.restore(earlier);
        assert_eq!(selected_rect(&s), Some(r(100, 100, 401, 301)));
        assert!(s.revision() > cleared);
        // Usable as before: a drag outside starts a new one.
        assert!(s.press_restarts(p(700, 500)));
    }

    #[test]
    fn drag_selects_rectangle() {
        let mut s = rect_mode();
        assert_eq!(s.on_pointer(Pointer::Down(p(100, 100))), Outcome::Redraw);
        assert_eq!(s.on_pointer(Pointer::Move(p(400, 300))), Outcome::Redraw);
        assert_eq!(s.dragging_rect(), Some(r(100, 100, 401, 301)));
        assert_eq!(
            s.on_pointer(Pointer::Up(p(400, 300))),
            Outcome::Selected(Region::Rect(r(100, 100, 401, 301)))
        );
        assert_eq!(selected_rect(&s), Some(r(100, 100, 401, 301)));
        assert_eq!(s.dragging_rect(), None);
        // Enter confirms only a keyboard selection. The completed drag stays as it is.
        assert_eq!(s.on_key(SelKey::Confirm), Outcome::None);
        assert_eq!(selected_rect(&s), Some(r(100, 100, 401, 301)));
    }

    #[test]
    fn a_click_a_tiny_drag_or_a_thin_drag_selects_nothing() {
        // A click, under the minimum both ways, under it one way.
        for up in [p(100, 100), p(101, 101), p(102, 102), p(400, 101)] {
            let mut s = rect_mode();
            s.on_pointer(Pointer::Down(p(100, 100)));
            assert!(s.follows_pointer());
            let revision = s.revision();
            assert_eq!(s.on_pointer(Pointer::Up(up)), Outcome::None, "{up:?}");
            assert_ne!(s.revision(), revision, "{up:?}");
            assert!(s.region().is_none());
            assert!(!s.follows_pointer());
            // The overlay stays usable: a real drag still works afterwards.
            s.on_pointer(Pointer::Down(p(10, 10)));
            assert!(matches!(
                s.on_pointer(Pointer::Up(p(20, 20))),
                Outcome::Selected(_)
            ));
        }
    }

    #[test]
    fn only_drags_follow_the_pointer() {
        let mut s = with_selection();
        assert!(!s.follows_pointer());
        // A handle of the selection.
        s.on_pointer(Pointer::Down(p(400, 300)));
        assert!(s.follows_pointer());
        s.on_pointer(Pointer::Up(p(420, 320)));
        assert!(!s.follows_pointer());
        // Full screen: a press picks the monitor, nothing is dragged.
        let mut f = Selection::new(Mode::FullScreen, one_monitor(), vec![], HANDLE);
        f.on_pointer(Pointer::Down(p(100, 100)));
        assert!(!f.follows_pointer());
    }

    #[test]
    fn hover_in_window_mode_reports_window() {
        let mut s = Selection::new(Mode::Window, one_monitor(), windows(), HANDLE);
        assert_eq!(s.on_pointer(Pointer::Move(p(600, 600))), Outcome::Redraw);
        assert_eq!(s.hover_window().map(|w| w.title.as_str()), Some("B"));
        assert_eq!(s.on_pointer(Pointer::Move(p(601, 600))), Outcome::None);
        s.on_pointer(Pointer::Move(p(10, 10)));
        assert_eq!(s.hover_window().map(|w| w.title.as_str()), Some("A"));
    }

    /// A flyout's clear margin narrowed away after the selection opened: the pointer in the
    /// margin finds the window under it; over the flyout's panel, the panel's bounds.
    #[test]
    fn windows_narrowed_later_are_hovered_by_what_they_show() {
        let wins = vec![
            WindowInfo {
                id: 7,
                bounds: r(100, 100, 600, 600),
                title: "Flyout".into(),
            },
            WindowInfo {
                id: 2,
                bounds: r(0, 0, 3840, 2160),
                title: "B".into(),
            },
        ];
        let mut s = Selection::new(Mode::Window, one_monitor(), wins, HANDLE);
        s.on_pointer(Pointer::Move(p(150, 150)));
        assert_eq!(s.hover_window().map(|w| w.id), Some(7));
        let revision = s.revision();
        assert!(s.narrow_windows(&[(7, r(200, 200, 500, 500))]));
        assert!(s.revision() > revision);
        assert_eq!(s.hover_window().map(|w| w.id), Some(2), "in the margin");
        s.on_pointer(Pointer::Move(p(300, 300)));
        assert_eq!(
            s.hover_window().map(|w| w.bounds),
            Some(r(200, 200, 500, 500))
        );
        assert!(
            !s.narrow_windows(&[(7, r(200, 200, 500, 500))]),
            "nothing new"
        );
    }

    #[test]
    fn window_partly_off_screen_is_cut_to_the_desktop() {
        let wins = vec![WindowInfo {
            id: 9,
            bounds: r(-100, -50, 300, 200),
            title: "C".into(),
        }];
        let mut s = Selection::new(Mode::Window, one_monitor(), wins, HANDLE);
        s.on_pointer(Pointer::Down(p(10, 10)));
        assert_eq!(
            s.on_pointer(Pointer::Up(p(10, 10))),
            Outcome::Selected(Region::Rect(r(0, 0, 300, 200)))
        );
    }

    #[test]
    fn click_on_no_window_selects_nothing() {
        let mut s = Selection::new(Mode::Window, one_monitor(), vec![], HANDLE);
        s.on_pointer(Pointer::Down(p(10, 10)));
        assert_eq!(s.on_pointer(Pointer::Up(p(10, 10))), Outcome::None);
        assert!(s.region().is_none());
    }

    #[test]
    fn full_screen_selects_monitor_under_pointer() {
        let mut s = Selection::new(Mode::Rectangle, two_monitors(), vec![], HANDLE);
        s.on_pointer(Pointer::Move(p(4000, 10)));
        assert_eq!(
            s.set_mode(Mode::FullScreen),
            Outcome::Selected(Region::Rect(r(3840, 0, 5760, 1080)))
        );
    }

    #[test]
    fn full_screen_without_a_known_pointer_waits_for_it() {
        let mut s = Selection::new(Mode::FullScreen, two_monitors(), vec![], HANDLE);
        assert!(s.region().is_none());
        assert_eq!(
            s.on_pointer(Pointer::Move(p(10, 10))),
            Outcome::Selected(Region::Rect(r(0, 0, 3840, 2160)))
        );
    }

    #[test]
    fn escape_cancels() {
        let phases: [fn() -> Selection; 4] = [
            rect_mode,
            || dragging(rect_mode(), p(100, 100), p(200, 200)),
            with_selection,
            || dragging(with_selection(), p(200, 200), p(210, 200)),
        ];
        for phase in phases {
            let mut s = phase();
            assert_eq!(s.on_key(SelKey::Escape), Outcome::Cancelled);
        }
    }

    #[test]
    fn keyboard_selection_starts_centred_then_moves_resizes_and_confirms() {
        // Rectangle mode only, and only with nothing selected or dragged.
        let mut window = Selection::new(Mode::Window, two_monitors(), windows(), HANDLE);
        assert_eq!(window.start_keyboard(), Outcome::None);
        let mut s = Selection::new(Mode::Rectangle, two_monitors(), vec![], HANDLE);
        s.on_pointer(Pointer::Move(p(4000, 100)));
        let before = s.revision();
        // Enter: half the pointer's monitor (1920 x 1080), centred on it.
        assert_eq!(s.start_keyboard(), Outcome::Redraw);
        assert!(s.revision() > before);
        assert_eq!(s.keyboard_rect(), Some(r(4320, 270, 5280, 810)));
        assert_eq!(s.dragging_rect(), s.keyboard_rect());
        assert!(s.region().is_none() && !s.follows_pointer());
        // Arrows move it; Shift+arrows move its bottom-right corner.
        assert_eq!(s.keyboard_step(-1, 0, false), Outcome::Redraw);
        assert_eq!(s.keyboard_step(0, 10, true), Outcome::Redraw);
        assert_eq!(s.keyboard_rect(), Some(r(4319, 270, 5279, 820)));
        // Moving stops at the desktop's edge, the size kept; resizing at the minimum size.
        s.keyboard_step(10_000, 0, false);
        assert_eq!(s.keyboard_rect(), Some(r(4800, 270, 5760, 820)));
        assert_eq!(s.keyboard_step(10, 0, false), Outcome::None);
        s.keyboard_step(-10_000, -10_000, true);
        assert_eq!(s.keyboard_rect(), Some(r(4800, 270, 4804, 274)));
        // The mouse moving changes nothing; Esc leaves keyboard selection, the overlay stays.
        assert_eq!(s.on_pointer(Pointer::Move(p(10, 10))), Outcome::None);
        assert_eq!(s.on_key(SelKey::Escape), Outcome::Redraw);
        assert_eq!(s.keyboard_rect(), None);
        assert_eq!(s.dragging_rect(), None);
        // Enter again starts over; a second Enter selects the rectangle.
        s.start_keyboard();
        assert_eq!(s.keyboard_rect(), Some(r(960, 540, 2880, 1620)));
        assert_eq!(s.start_keyboard(), Outcome::None);
        assert_eq!(
            s.on_key(SelKey::Confirm),
            Outcome::Selected(Region::Rect(r(960, 540, 2880, 1620)))
        );
        assert_eq!(s.keyboard_rect(), None);
        assert_eq!(s.start_keyboard(), Outcome::None);
        // Selected, it stands: the arrows move and resize it the same way, and it stays
        // selected.
        assert_eq!(s.arrow_rect(), Some(r(960, 540, 2880, 1620)));
        assert_eq!(s.keyboard_step(1, 0, false), Outcome::Redraw);
        assert_eq!(s.keyboard_step(0, -10, true), Outcome::Redraw);
        assert_eq!(s.region(), Some(&Region::Rect(r(961, 540, 2881, 1610))));
        assert_eq!(s.keyboard_rect(), None);
        // Not while a handle is dragged, nor in another mode than Rectangle.
        s.on_pointer(Pointer::Down(p(2881, 1000)));
        assert_eq!(s.arrow_rect(), None);
        assert_eq!(s.keyboard_step(1, 0, false), Outcome::None);
        let mut window = Selection::new(Mode::Window, two_monitors(), windows(), HANDLE);
        window.on_pointer(Pointer::Down(p(50, 50)));
        window.on_pointer(Pointer::Up(p(50, 50)));
        assert!(window.region().is_some());
        assert_eq!(window.keyboard_step(1, 0, false), Outcome::None);
        // A press during keyboard selection starts a drag from scratch, as with none.
        let mut s = rect_mode();
        s.start_keyboard();
        assert_eq!(s.on_pointer(Pointer::Down(p(10, 10))), Outcome::Redraw);
        assert_eq!(s.keyboard_rect(), None);
        assert_eq!(s.dragging_rect(), Some(r(10, 10, 11, 11)));
    }

    #[test]
    fn handles_are_found_on_edges_and_corners() {
        let s = with_selection();
        assert_eq!(s.handle_at(p(401, 200)), Some(Handle::E));
        assert_eq!(s.handle_at(p(100, 200)), Some(Handle::W));
        assert_eq!(s.handle_at(p(250, 98)), Some(Handle::N));
        assert_eq!(s.handle_at(p(250, 305)), Some(Handle::S));
        assert_eq!(s.handle_at(p(97, 97)), Some(Handle::NW));
        assert_eq!(s.handle_at(p(404, 304)), Some(Handle::SE));
        assert_eq!(s.handle_at(p(250, 200)), Some(Handle::Body));
        assert_eq!(s.handle_at(p(600, 600)), None);
        assert_eq!(rect_mode().handle_at(p(100, 100)), None);
    }

    #[test]
    fn a_drag_counts_once_past_the_minimum_size() {
        // A click, or a drag below the minimum, does not count (the capture bar stays).
        let mut s = rect_mode();
        assert!(!s.drag_counts());
        s.on_pointer(Pointer::Down(p(100, 100)));
        assert!(!s.drag_counts());
        s.on_pointer(Pointer::Move(p(100 + MIN_DRAG_PX - 1, 140)));
        assert!(!s.drag_counts());
        s.on_pointer(Pointer::Move(p(100 + MIN_DRAG_PX, 100 + MIN_DRAG_PX)));
        assert!(s.drag_counts());
        // Released: selected, no drag.
        s.on_pointer(Pointer::Up(p(300, 300)));
        assert!(!s.drag_counts());
        // A resize counts once the handle moved the minimum.
        s.on_pointer(Pointer::Down(p(300, 200)));
        assert!(!s.drag_counts());
        s.on_pointer(Pointer::Move(p(301, 200)));
        assert!(!s.drag_counts());
        s.on_pointer(Pointer::Move(p(300 + MIN_DRAG_PX, 200)));
        assert!(s.drag_counts());
        s.on_pointer(Pointer::Up(p(300 + MIN_DRAG_PX, 200)));
        // A press outside counts only once it starts the new selection.
        s.on_pointer(Pointer::Down(p(1000, 1000)));
        assert!(!s.drag_counts());
        s.on_pointer(Pointer::Move(p(1001, 1001)));
        assert!(!s.drag_counts());
        s.on_pointer(Pointer::Move(p(1100, 1100)));
        assert!(s.drag_counts());
        // Freeform: once the shape's bounds pass the minimum both ways.
        let mut f = freeform_mode();
        f.on_pointer(Pointer::Down(p(100, 100)));
        f.on_pointer(Pointer::Move(p(101, 101)));
        assert!(!f.drag_counts());
        f.on_pointer(Pointer::Move(p(140, 101)));
        assert!(!f.drag_counts());
        f.on_pointer(Pointer::Move(p(140, 140)));
        assert!(f.drag_counts());
    }

    #[test]
    fn resize_stops_at_a_minimum_size() {
        let mut s = with_selection();
        s.on_pointer(Pointer::Down(p(401, 200)));
        s.on_pointer(Pointer::Move(p(0, 200)));
        let rect = selected_rect(&s).unwrap();
        assert_eq!(rect.left, 100);
        assert!(rect.width() > MIN_DRAG_PX as u32);
    }

    #[test]
    fn body_drag_moves_and_clamps() {
        let mut s = with_selection();
        s.on_pointer(Pointer::Down(p(250, 200)));
        s.on_pointer(Pointer::Move(p(-250, 200)));
        s.on_pointer(Pointer::Up(p(-250, 200)));
        let rect = selected_rect(&s).unwrap();
        assert_eq!(rect.left, 0);
        assert_eq!((rect.width(), rect.height()), (301, 201));
        assert_eq!((rect.top, rect.bottom), (100, 301));
    }

    #[test]
    fn dragging_past_the_edge_clamps() {
        let mut s = rect_mode();
        s.on_pointer(Pointer::Down(p(3800, 2100)));
        let rect = match s.on_pointer(Pointer::Up(p(9000, 9000))) {
            Outcome::Selected(Region::Rect(r)) => r,
            other => panic!("expected a selection, got {other:?}"),
        };
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (3800, 2100, 3840, 2160)
        );
    }

    #[test]
    fn set_mode_drops_the_selection() {
        let mut s = with_selection();
        assert_eq!(s.set_mode(Mode::Window), Outcome::Redraw);
        assert!(s.region().is_none());
        assert_eq!(s.mode(), Mode::Window);
    }

    #[test]
    fn freeform_drag_yields_path_region() {
        let mut s = freeform_mode();
        assert_eq!(s.on_pointer(Pointer::Down(p(100, 100))), Outcome::Redraw);
        // Around a 200 x 200 square, 5 moves per side.
        let corners = [
            p(100, 100),
            p(300, 100),
            p(300, 300),
            p(100, 300),
            p(100, 100),
        ];
        for side in corners.windows(2) {
            for step in 1..=5 {
                let x = side[0].x + (side[1].x - side[0].x) * step / 5;
                let y = side[0].y + (side[1].y - side[0].y) * step / 5;
                assert_eq!(s.on_pointer(Pointer::Move(p(x, y))), Outcome::Redraw);
            }
        }
        assert!(s.drawing_points().is_some_and(|pts| pts.len() > 3));
        let path = match s.on_pointer(Pointer::Up(p(100, 100))) {
            Outcome::Selected(Region::Path(path)) => path,
            other => panic!("expected a path, got {other:?}"),
        };
        assert_eq!(path.bounds(), r(100, 100, 301, 301));
        assert!(path.contains(p(200, 200)));
        assert!(matches!(s.region(), Some(Region::Path(_))));
        assert!(s.drawing_points().is_none());
        // A path has no handles.
        assert_eq!(s.handle_at(p(200, 200)), None);
    }

    #[test]
    fn freeform_click_selects_nothing() {
        let mut s = freeform_mode();
        s.on_pointer(Pointer::Down(p(100, 100)));
        assert_eq!(s.on_pointer(Pointer::Up(p(100, 100))), Outcome::None);
        assert!(s.region().is_none());
        assert!(s.drawing_points().is_none());
    }

    #[test]
    fn freeform_points_are_kept_on_the_desktop() {
        let mut s = freeform_mode();
        s.on_pointer(Pointer::Down(p(3800, 2100)));
        s.on_pointer(Pointer::Move(p(9000, 2100)));
        s.on_pointer(Pointer::Move(p(9000, 9000)));
        let Outcome::Selected(Region::Path(path)) = s.on_pointer(Pointer::Up(p(3800, 9000))) else {
            panic!("expected a path");
        };
        assert_eq!(path.bounds(), r(3800, 2100, 3840, 2160));
    }

    #[test]
    fn a_move_that_changes_nothing_asks_for_no_redraw() {
        let mut s = rect_mode();
        s.on_pointer(Pointer::Down(p(100, 100)));
        assert_eq!(s.on_pointer(Pointer::Move(p(200, 200))), Outcome::Redraw);
        let revision = s.revision();
        assert_eq!(s.on_pointer(Pointer::Move(p(200, 200))), Outcome::None);
        // Past the desktop's edge the point is clamped: still where it was.
        s.on_pointer(Pointer::Move(p(5000, 200)));
        let revision_at_edge = s.revision();
        assert_ne!(revision_at_edge, revision);
        assert_eq!(s.on_pointer(Pointer::Move(p(6000, 200))), Outcome::None);
        assert_eq!(s.revision(), revision_at_edge);
        assert!(matches!(
            s.on_pointer(Pointer::Up(p(300, 300))),
            Outcome::Selected(_)
        ));
        assert_ne!(s.revision(), revision_at_edge);

        // Resizing against the smallest size: the region stays, so no redraw, but the
        // release still counts.
        s.on_pointer(Pointer::Down(p(300, 300)));
        assert_eq!(s.on_pointer(Pointer::Move(p(50, 50))), Outcome::Redraw);
        let revision = s.revision();
        assert_eq!(s.on_pointer(Pointer::Move(p(40, 40))), Outcome::None);
        assert_eq!(s.revision(), revision);
        assert_eq!(s.on_pointer(Pointer::Up(p(40, 40))), Outcome::Redraw);
    }

    #[test]
    fn freeform_bounds_follow_the_shape() {
        let mut s = freeform_mode();
        assert_eq!(s.freeform_bounds(), None);
        s.on_pointer(Pointer::Down(p(100, 100)));
        assert_eq!(s.freeform_bounds(), Some(r(100, 100, 101, 101)));
        s.on_pointer(Pointer::Move(p(300, 120)));
        assert_eq!(s.on_pointer(Pointer::Move(p(300, 120))), Outcome::None);
        s.on_pointer(Pointer::Move(p(200, 300)));
        assert_eq!(s.freeform_bounds(), Some(r(100, 100, 301, 301)));
        s.on_pointer(Pointer::Up(p(200, 300)));
        assert_eq!(s.freeform_bounds(), Some(r(100, 100, 301, 301)));
        s.set_mode(Mode::Rectangle);
        assert_eq!(s.freeform_bounds(), None);
    }

    /// Freeform mode with a 200 x 200 square at 100,100 selected.
    fn with_freeform_selection() -> Selection {
        let mut s = freeform_mode();
        s.on_pointer(Pointer::Down(p(100, 100)));
        for q in [p(300, 100), p(300, 300), p(100, 300)] {
            s.on_pointer(Pointer::Move(q));
        }
        assert!(matches!(
            s.on_pointer(Pointer::Up(p(100, 300))),
            Outcome::Selected(Region::Path(_))
        ));
        s
    }

    #[test]
    fn a_quick_drag_without_a_move_replaces_the_selection() {
        let mut s = with_selection();
        s.on_pointer(Pointer::Down(p(1000, 800)));
        assert_eq!(
            s.on_pointer(Pointer::Up(p(1200, 900))),
            Outcome::Selected(Region::Rect(r(1000, 800, 1201, 901)))
        );
        // Too short to select anything: the old one stays.
        s.on_pointer(Pointer::Down(p(700, 500)));
        assert_eq!(s.on_pointer(Pointer::Up(p(702, 600))), Outcome::None);
        assert_eq!(selected_rect(&s), Some(r(1000, 800, 1201, 901)));
    }

    #[test]
    fn a_drag_outside_the_selection_replaces_it() {
        let mut s = with_selection();
        let revision = s.revision();
        // The press changes nothing yet: the old selection stays on the screen.
        assert_eq!(s.on_pointer(Pointer::Down(p(1000, 800))), Outcome::None);
        assert!(s.follows_pointer());
        assert_eq!(selected_rect(&s), Some(r(100, 100, 401, 301)));
        assert_eq!(s.dragging_rect(), None);
        assert_eq!(s.revision(), revision);
        // Not far enough on one axis: still the old one.
        assert_eq!(s.on_pointer(Pointer::Move(p(1100, 802))), Outcome::None);
        assert_eq!(selected_rect(&s), Some(r(100, 100, 401, 301)));
        // Far enough: the old one goes, only the new one shows.
        assert_eq!(s.on_pointer(Pointer::Move(p(1200, 900))), Outcome::Redraw);
        assert_ne!(s.revision(), revision);
        assert!(s.region().is_none());
        assert_eq!(s.dragging_rect(), Some(r(1000, 800, 1201, 901)));
        assert!(s.follows_pointer());
        assert_eq!(
            s.on_pointer(Pointer::Up(p(1200, 900))),
            Outcome::Selected(Region::Rect(r(1000, 800, 1201, 901)))
        );
        assert_eq!(selected_rect(&s), Some(r(1000, 800, 1201, 901)));
        assert!(!s.follows_pointer());
    }

    #[test]
    fn a_click_or_tiny_drag_outside_the_selection_keeps_it() {
        let cases: [(&str, &[Point], Point); 2] = [
            ("click", &[], p(1000, 800)),
            // Under the minimum both ways, and far on one axis only (thin drag).
            (
                "tiny and thin drag",
                &[p(1002, 802), p(1300, 801)],
                p(1300, 801),
            ),
        ];
        for (row, moves, up) in cases {
            let mut s = with_selection();
            let revision = s.revision();
            assert_eq!(
                s.on_pointer(Pointer::Down(p(1000, 800))),
                Outcome::None,
                "{row}"
            );
            for &m in moves {
                assert_eq!(s.on_pointer(Pointer::Move(m)), Outcome::None, "{row} {m:?}");
            }
            assert_eq!(s.on_pointer(Pointer::Up(up)), Outcome::None, "{row}");
            assert_eq!(selected_rect(&s), Some(r(100, 100, 401, 301)), "{row}");
            assert_eq!(s.revision(), revision, "{row}");
            assert!(!s.follows_pointer(), "{row}");
            // Still selected as before: its handles still resize it.
            s.on_pointer(Pointer::Down(p(401, 200)));
            s.on_pointer(Pointer::Up(p(451, 200)));
            assert_eq!(selected_rect(&s), Some(r(100, 100, 451, 301)), "{row}");
        }
    }

    #[test]
    fn a_new_drag_that_shrinks_back_selects_nothing() {
        let mut s = with_selection();
        s.on_pointer(Pointer::Down(p(1000, 800)));
        s.on_pointer(Pointer::Move(p(1200, 900)));
        // Once it counted, the old selection is gone for good, as for a first selection.
        assert_eq!(s.on_pointer(Pointer::Up(p(1001, 801))), Outcome::None);
        assert!(s.region().is_none());
        assert!(!s.follows_pointer());
    }

    #[test]
    fn presses_inside_and_on_handles_still_move_and_resize() {
        let mut s = with_selection();
        // Just outside the edge, within the handle's reach: a resize of the right edge
        // only, whatever the pointer does vertically.
        s.on_pointer(Pointer::Down(p(405, 200)));
        s.on_pointer(Pointer::Move(p(505, 220)));
        assert_eq!(s.dragging_rect(), None);
        s.on_pointer(Pointer::Up(p(505, 220)));
        assert_eq!(selected_rect(&s), Some(r(100, 100, 501, 301)));
        // Inside: a move.
        s.on_pointer(Pointer::Down(p(200, 200)));
        s.on_pointer(Pointer::Move(p(210, 210)));
        s.on_pointer(Pointer::Up(p(210, 210)));
        assert_eq!(selected_rect(&s), Some(r(110, 110, 511, 311)));
    }

    #[test]
    fn window_mode_ignores_a_press_outside_the_pick() {
        let mut s = Selection::new(Mode::Window, one_monitor(), windows(), HANDLE);
        s.on_pointer(Pointer::Down(p(10, 10)));
        assert_eq!(
            s.on_pointer(Pointer::Up(p(10, 10))),
            Outcome::Selected(Region::Rect(r(0, 0, 500, 500)))
        );
        assert_eq!(selected_rect(&s), Some(r(0, 0, 500, 500)));
        s.on_pointer(Pointer::Down(p(1000, 1000)));
        assert!(!s.follows_pointer());
        s.on_pointer(Pointer::Move(p(1500, 1500)));
        s.on_pointer(Pointer::Up(p(1500, 1500)));
        assert_eq!(selected_rect(&s), Some(r(0, 0, 500, 500)));
    }

    #[test]
    fn a_freeform_drag_outside_the_shape_draws_a_new_one() {
        let mut s = with_freeform_selection();
        let old = s.region().cloned();
        let revision = s.revision();
        assert_eq!(s.on_pointer(Pointer::Down(p(1000, 1000))), Outcome::None);
        assert!(s.follows_pointer());
        assert_eq!(s.on_pointer(Pointer::Move(p(1100, 1001))), Outcome::None);
        assert_eq!(s.region(), old.as_ref());
        assert_eq!(s.freeform_bounds(), Some(r(100, 100, 301, 301)));
        assert_eq!(s.revision(), revision);
        // A third point that spans both axes: the new shape counts and replaces the old.
        assert_eq!(s.on_pointer(Pointer::Move(p(1100, 1100))), Outcome::Redraw);
        assert!(s.region().is_none());
        assert_eq!(s.drawing_points().map(<[Point]>::len), Some(3));
        assert_eq!(s.freeform_bounds(), Some(r(1000, 1000, 1101, 1101)));
        s.on_pointer(Pointer::Move(p(1000, 1100)));
        let Outcome::Selected(Region::Path(path)) = s.on_pointer(Pointer::Up(p(1000, 1100))) else {
            panic!("expected a new shape");
        };
        assert_eq!(path.bounds(), r(1000, 1000, 1101, 1101));
    }

    #[test]
    fn a_freeform_click_outside_or_a_drag_inside_the_shape_keeps_it() {
        let mut s = with_freeform_selection();
        let old = s.region().cloned();
        let revision = s.revision();
        for at in [p(1000, 1000), p(200, 200)] {
            s.on_pointer(Pointer::Down(at));
            s.on_pointer(Pointer::Move(p(at.x + 1, at.y + 1)));
            assert_eq!(
                s.on_pointer(Pointer::Up(p(at.x + 1, at.y + 1))),
                Outcome::None
            );
        }
        // Inside the shape a drag does not start a new one either.
        s.on_pointer(Pointer::Down(p(200, 200)));
        assert!(!s.follows_pointer());
        s.on_pointer(Pointer::Move(p(250, 260)));
        s.on_pointer(Pointer::Up(p(250, 260)));
        assert_eq!(s.region(), old.as_ref());
        assert_eq!(s.revision(), revision);
    }

    #[test]
    fn right_click_clears_the_selection_and_any_drag() {
        let phases: [fn() -> Selection; 7] = [
            // Selected.
            with_selection,
            // Dragging a first rectangle.
            || dragging(rect_mode(), p(100, 100), p(200, 200)),
            // Resizing.
            || dragging(with_selection(), p(401, 200), p(450, 200)),
            // Pressed outside the selection, not far enough yet.
            || {
                let mut s = with_selection();
                s.on_pointer(Pointer::Down(p(1000, 800)));
                s
            },
            // Dragging a new rectangle in place of the selection.
            || dragging(with_selection(), p(1000, 800), p(1200, 900)),
            // Drawing a freeform shape.
            || dragging(freeform_mode(), p(100, 100), p(200, 150)),
            // A freeform shape selected.
            with_freeform_selection,
        ];
        for (i, phase) in phases.into_iter().enumerate() {
            let mut s = phase();
            let mode = s.mode();
            let revision = s.revision();
            assert_eq!(s.clear(), Outcome::Redraw, "phase {i}");
            assert_ne!(s.revision(), revision, "phase {i}");
            assert!(s.region().is_none(), "phase {i}");
            assert_eq!(s.dragging_rect(), None, "phase {i}");
            assert!(s.drawing_points().is_none(), "phase {i}");
            assert_eq!(s.freeform_bounds(), None, "phase {i}");
            assert!(!s.follows_pointer(), "phase {i}");
            assert_eq!(s.mode(), mode, "phase {i}");
            // The rest of the drag does nothing; a new one selects as after opening.
            s.on_pointer(Pointer::Move(p(2000, 1500)));
            assert_eq!(
                s.on_pointer(Pointer::Up(p(2000, 1500))),
                Outcome::None,
                "phase {i}"
            );
            assert!(s.region().is_none(), "phase {i}");
            s.on_pointer(Pointer::Down(p(10, 10)));
            for q in [p(60, 10), p(10, 60)] {
                s.on_pointer(Pointer::Move(q));
            }
            assert!(
                matches!(s.on_pointer(Pointer::Up(p(60, 60))), Outcome::Selected(_)),
                "phase {i}"
            );
        }
    }

    #[test]
    fn right_click_with_nothing_to_clear_does_nothing() {
        let mut idle = rect_mode();
        idle.on_pointer(Pointer::Move(p(100, 100)));
        let revision = idle.revision();
        assert_eq!(idle.clear(), Outcome::None);
        assert_eq!(idle.revision(), revision);
        // After a click that selected nothing.
        idle.on_pointer(Pointer::Down(p(100, 100)));
        idle.on_pointer(Pointer::Up(p(100, 100)));
        let revision = idle.revision();
        assert_eq!(idle.clear(), Outcome::None);
        assert_eq!(idle.revision(), revision);
        // Window and Full screen modes keep what they picked.
        let mut window = Selection::new(Mode::Window, one_monitor(), windows(), HANDLE);
        window.on_pointer(Pointer::Down(p(10, 10)));
        window.on_pointer(Pointer::Up(p(10, 10)));
        assert_eq!(window.clear(), Outcome::None);
        assert_eq!(selected_rect(&window), Some(r(0, 0, 500, 500)));
        let mut full = Selection::new(Mode::FullScreen, one_monitor(), vec![], HANDLE);
        full.on_pointer(Pointer::Move(p(10, 10)));
        assert_eq!(full.clear(), Outcome::None);
        assert_eq!(selected_rect(&full), Some(r(0, 0, 3840, 2160)));
    }
}
