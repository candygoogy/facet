//! Quick markup on the overlay: the drawing and its tools, the
//! toolbar beside the selection with its flyouts, and where each press of the main button
//! goes ([`Markup::route_pointer`]).
//!
//! The drawing's canvas is the whole virtual desktop and its points are virtual-desktop
//! pixels, so a drawing stays where it is on the screen when the selection is moved or
//! resized; it shows only inside the selection, and the copy cuts it to the selection.
//! The overlay and editor paint the same drawing.

mod annotation;
pub(crate) use annotation::LabelCursor;

use std::time::Instant;

use snip_draw::{
    Blur, BlurToolLook, CHANGED_PARTS, Color, Document, Effect, HIGHLIGHTER_ALPHA, Input, KeyEdit,
    Mods, Object, PALETTE, ShapeKind, Style, Tool, ToolState, bounds, covered_reach,
    rotation_handle,
};
use snip_geometry::video::{even_size, recording_zone};
use snip_geometry::{
    Handle, Layout, Point, PointF, Rect, RectF, Region, Selection, Size, add_part, dip_to_px,
};
use snip_render::{
    Bar, ControlId, ControlState, FRAME_REACH_PX, Flyout, FlyoutKind, RecMic, RecordAction, Slider,
    StartBarState, TOOLBAR_GAP_DIP, TextMenuKind, TextTools, ToolbarKind, command_row,
    crop_toolbar, flyout, glide_slot_px, markup_toolbar_with_pin, place_toolbar, slot_glide_share,
    start_bar_with_slot, start_size, text_menu,
};
use snip_win::{MovePoint, MoveTrail};

use crate::text_actions::RedactOptions;
use crate::tool_memory::ToolMemory;

/// What a hover timer is waiting for. Grip positions are in window pixels,
/// even when the editor has zoomed the underlying text box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TipTarget {
    Bar(ControlId),
    Chip(ControlId),
    Markup(ControlId),
    Format(ControlId),
    Grip(Point, &'static str),
}

impl Markup {
    pub(crate) fn control_tip_at(&self, p: Point) -> Option<TipTarget> {
        if let Some(f) = &self.flyout
            && f.rect.contains(p)
        {
            return match f.kind {
                FlyoutKind::Caption(_) => f.hit(p).map(TipTarget::Format),
                _ => None,
            };
        }
        self.shown_toolbar()?.hit(p).map(TipTarget::Markup)
    }

    pub(crate) fn markup_tip(
        &self,
        target: TipTarget,
        scale: u32,
        bounds: Rect,
    ) -> Option<(snip_render::Tooltip, Rect)> {
        match target {
            TipTarget::Markup(id) => {
                let b = self.shown_toolbar()?;
                let tip = snip_render::tooltip_for(b, id, bounds)?;
                // Never over an open flyout, which says more about the tool than its name.
                let covers = |f: &Flyout| f.rect.intersect(&tip.rect).is_some();
                if self.flyout.as_ref().is_some_and(covers) {
                    return None;
                }
                Some((tip, b.rect))
            }
            TipTarget::Format(id) => {
                let f = self.flyout.as_ref()?;
                f.format_tooltip(id, bounds).map(|t| (t, f.rect))
            }
            TipTarget::Grip(p, text) if self.editing_label() => {
                let gap = dip_to_px(14., scale);
                let tip =
                    snip_render::tooltip_above(text, p.x, (p.y - gap, p.y + gap), scale, bounds);
                // Unlike a bar, the canvas never swaps tips immediately.
                Some((tip, Rect::default()))
            }
            _ => None,
        }
    }
}

/// What the main button did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerKind {
    /// It went down.
    Down,
    /// The pointer moved while it was held.
    Move,
    /// It came up.
    Up,
}

/// Where a press, and the rest of its drag, goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// The selection: made, moved or resized as without Quick markup.
    ToSelection,
    /// The drawing tool, with what it did.
    ToTool(Effect),
    /// A toolbar button: on `Up`, a click on it.
    ToToolbar(ControlId),
    /// A flyout's control: on `Up`, a click on it; the thickness slider follows the drag.
    ToFlyout(ControlId),
    /// Scan text mode: a press inside the selection, and the rest of its drag, selects
    /// recognised words.
    ToText,
    /// Nothing: a press on a panel but no control, or one that only closed the flyout. The
    /// rest of its drag does nothing either.
    Swallowed,
}

/// The toolbar beside a finished selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Strip {
    pub(crate) bar: Bar,
    /// The selection's bounds the toolbar is placed for.
    pub(crate) placed_for: Rect,
    /// Hidden while the selection is moved or resized; shown again, placed for the new
    /// bounds, on release.
    pub(crate) hidden: bool,
    /// Placed inside the selection, there being no room outside it: the monitor and gap it
    /// was placed with, to place it again, centred, when its width changes. `None` beside the selection, where it keeps its top-left.
    pub(crate) inside: Option<(Rect, i32)>,
}

/// What the toolbar does after the selection may have changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StripStep {
    /// Stays as it is.
    Keep,
    /// Hides until the drag ends.
    Hide,
    /// Shows again where it was: the drag ended where the toolbar is placed for.
    Show,
    /// Moves beside these selection bounds, its buttons' looks kept.
    Place(Rect),
}

/// What `strip` does now that the selection's bounds are `bounds`, while the selection is
/// being dragged (`dragging`) or not. During a drag the toolbar hides once the selection
/// changes (it would trail the pointer and blur a new backdrop each frame); after it, the
/// toolbar is placed for wherever the selection ended.
pub(crate) fn strip_step(strip: &Strip, bounds: Option<Rect>, dragging: bool) -> StripStep {
    let Some(bounds) = bounds else {
        return StripStep::Keep;
    };
    let moved = bounds != strip.placed_for;
    match (dragging, strip.hidden, moved) {
        (true, false, true) => StripStep::Hide,
        (false, _, true) => StripStep::Place(bounds),
        (false, true, false) => StripStep::Show,
        _ => StripStep::Keep,
    }
}

/// A stroke's take of the pointer's path ([`MoveTrail`]): every position the pointer went
/// through goes into the stroke in order, even those Windows folded into one move message.
#[derive(Debug, Clone)]
pub(crate) struct InkTrail {
    trail: MoveTrail,
    /// The system's history answered the last look: a frame may then read the pointer
    /// ahead of the queued moves (the overlay's `State::catches_up`).
    pub(crate) reads: bool,
    /// The system's history at the last look, newest first: kept from one move to the next,
    /// so a stroke's moves read it without allocating.
    history: Vec<MovePoint>,
    /// The positions the last look added ([`InkTrail::take`]), kept likewise.
    fresh: Vec<Point>,
}

impl InkTrail {
    pub(crate) fn new(start: MovePoint) -> InkTrail {
        InkTrail {
            trail: MoveTrail::new(start),
            reads: false,
            history: Vec::with_capacity(snip_win::MOVE_HISTORY),
            fresh: Vec::new(),
        }
    }

    /// The positions to add for `m`, oldest first: a move message's (`ahead` false), or
    /// where the pointer is at a frame (`ahead`, its time unknown). From the history when
    /// it holds `m`; else a message's position alone, and nothing for a frame's (it would
    /// come before the moves still queued). `history` fills its buffer with the positions
    /// up to `m`, newest first ([`snip_win::move_history_into`]).
    pub(crate) fn take(
        &mut self,
        m: MovePoint,
        ahead: bool,
        history: fn(MovePoint, &mut Vec<MovePoint>),
    ) -> &[Point] {
        self.fresh.clear();
        if !ahead && self.trail.covers(m) {
            return &self.fresh;
        }
        self.history.clear();
        history(m, &mut self.history);
        self.reads = !self.history.is_empty();
        if self.history.is_empty() {
            if !ahead {
                self.trail.record(m);
                self.fresh.push(m.at);
            }
            return &self.fresh;
        }
        self.trail.merge_into(&self.history, &mut self.fresh);
        &self.fresh
    }
}

/// What the held button is doing for markup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    Selection,
    Tool,
    Label,
    Toolbar(ControlId),
    Flyout(ControlId),
    /// A panel thumb held at its original x. Several exact values can
    /// share a pixel, so start converting x to a value only on motion.
    Thumb(ControlId, i32),
    Text,
    Swallowed,
}

/// Where a press goes when neither the toolbar nor its flyout takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Press {
    /// The drawing tool.
    Tool,
    /// Scan text's word selection.
    Text,
    /// The selection.
    Selection,
}

impl Press {
    /// The tool's when it `draws`, else the selection's.
    fn draws(draws: bool) -> Press {
        if draws { Press::Tool } else { Press::Selection }
    }
}

/// Quick markup's state for one overlay session.
#[derive(Debug, Clone)]
pub struct Markup {
    /// The drawing, in virtual-desktop pixels.
    pub doc: Document,
    /// The tools.
    pub tools: ToolState,
    draft: Option<annotation::Draft>,
    font_preview: Option<u32>,
    caption_shifted: bool,
    caption_fade: Option<Box<annotation::FrameFade>>,
    text_click: Option<annotation::Click>,
    menu_space: bool,
    read_clipboard_text: fn() -> Option<String>,
    caption_copy: Option<String>,
    /// The caption strip stays painted behind its menu. Only the top
    /// flyout receives input until the menu is dismissed.
    pinned_format: Option<Box<Flyout>>,
    format: snip_render::FormatBar,
    format_bounds: Option<Rect>,
    label_clip: Rect,
    labels_enabled: bool,
    /// Available width and preferred scale for Quick Markup, including
    /// after a change of tool or the extra Scan text actions appearing.
    toolbar_monitor: Option<(Rect, u32)>,
    /// The toolbar, once a selection is made.
    pub(crate) toolbar: Option<Strip>,
    /// The toolbar's open flyout.
    pub(crate) flyout: Option<Flyout>,
    /// The whole virtual desktop: what an undo may change.
    canvas: Rect,
    /// The shape the Shapes button draws.
    shape: ShapeKind,
    held: Option<Held>,
    /// A drag finished by a key keeps the last preview's point and Shift constraint.
    held_at: (PointF, Mods),
    /// The selected blur was restyled by the slider during this press: further changes
    /// of the same drag amend that undo step.
    restyled: bool,
    /// Virtual-desktop pixels the drawing changed since [`Markup::take_dirty`], in a few
    /// rectangles ([`snip_geometry::add_part`]).
    dirty: Vec<Rect>,
    revision: u64,
    /// In the editor: the width of the window's command row, which the toolbar spans
    /// ([`snip_render::command_row`]); `None` on the overlay.
    row_width: Option<i32>,
    /// The tool last chosen, shared with the overlay and the editors.
    memory: ToolMemory,
    /// The toolbar's text tools: hidden with `[text] enabled = false`.
    /// [`TextTools::On`] is Scan text mode: presses inside the selection
    /// select words instead of drawing, and no drawing tool shows as chosen.
    text_tools: TextTools,
    /// Whether the overlay toolbar includes "Start recording" (combined capture mode).
    record_action: RecordAction,
    /// Pin to screen is on (`[screenshots] pins`): the overlay toolbar has its Pin button.
    pins: bool,
    /// A scan is under way: the Scan text button looks pressed.
    scanning: bool,
    /// The overlay's Record side: the toolbar is the Start bar, and a
    /// press inside the selection never draws.
    video: bool,
    /// The Start bar's sound switches: the system sound, the microphone.
    record_sound: (bool, bool),
    /// The bounds of the window picked in Window mode, which is recorded whole, parts off
    /// the screen too: the Start bar shows its size, not the part on the desktop.
    picked_window: Option<Rect>,
    /// The work area of the monitor of these bounds: the Start bar stays inside it, as
    /// the record bar that takes its place does. Tests replace it.
    work_area: fn(Rect) -> Rect,
    /// The Start bar's front slot gliding to the width of a new zone size, while it does.
    start_glide: Option<StartGlide>,
}

/// The Start bar's front slot gliding from `from` to `to` pixels, its right edge held:
/// the bar is laid out again at each frame's width for `zone` inside `area` at `scale`.
#[derive(Debug, Clone, Copy)]
struct StartGlide {
    from: i32,
    to: i32,
    /// Its first frame (`None`: not painted yet).
    began: Option<Instant>,
    zone: Rect,
    area: Rect,
    scale: u32,
}

/// The work area of the monitor whose bounds are `monitor` (the part the taskbar leaves),
/// or the whole monitor when Windows cannot say.
fn work_area_of(monitor: Rect) -> Rect {
    snip_render::window::transient::work_area_for(monitor)
        .ok()
        .and_then(|(work, _)| work.intersect(&monitor))
        .unwrap_or(monitor)
}

/// A palette colour as the highlighter uses it, see-through.
fn highlighter_ink(c: Color) -> Color {
    Color {
        a: HIGHLIGHTER_ALPHA,
        ..c
    }
}

fn corner_monitor(layout: &Layout, bounds: Rect) -> &snip_geometry::Monitor {
    layout.nearest(Point {
        x: bounds.right - 1,
        y: bounds.bottom - 1,
    })
}

fn recorded_part<'a>(
    layout: &'a Layout,
    bounds: Rect,
    monitors: &[Rect],
) -> (&'a snip_geometry::Monitor, Rect) {
    let m = corner_monitor(layout, bounds);
    match recording_zone(bounds, monitors) {
        Some((i, part)) => (layout.monitors().get(i).unwrap_or(m), part),
        None => (m, bounds),
    }
}

/// The centre of pixel `p`, where a press puts ink.
pub(crate) fn centre(p: Point) -> PointF {
    PointF {
        x: p.x as f32 + 0.5,
        y: p.y as f32 + 0.5,
    }
}

/// Whether `p` is inside the selection's region.
fn inside(sel: &Selection, p: Point) -> Option<Handle> {
    match sel.region()? {
        Region::Rect(_) => sel.handle_at(p),
        Region::Path(path) => path.contains(p).then_some(Handle::Body),
    }
}

/// The monitor bounds around `p`, which flyouts stay inside.
fn monitor_bounds(layout: &Layout, r: Rect) -> Rect {
    layout.nearest(r.centre()).bounds
}

/// The text tools a toolbar shows with `[text] enabled` at `enabled`: "Scan text" at rest,
/// or none.
pub(crate) fn text_tools_for(enabled: bool) -> TextTools {
    if enabled {
        TextTools::Off
    } else {
        TextTools::Hidden
    }
}

impl Markup {
    /// No drawing yet over the virtual desktop `canvas`, no tool, with `style` (the one
    /// last used in this session).
    pub fn new(canvas: Rect, style: Style) -> Markup {
        Markup {
            doc: Document::new(canvas.size()),
            tools: ToolState::new(style),
            draft: None,
            font_preview: None,
            caption_shifted: false,
            caption_fade: None,
            text_click: None,
            menu_space: false,
            read_clipboard_text: snip_output::clipboard::read_text,
            caption_copy: None,
            pinned_format: None,
            format: Default::default(),
            format_bounds: None,
            label_clip: canvas,
            labels_enabled: true,
            toolbar_monitor: None,
            toolbar: None,
            flyout: None,
            canvas,
            shape: ShapeKind::default(),
            held: None,
            held_at: Default::default(),
            restyled: false,
            dirty: Vec::new(),
            revision: 0,
            row_width: None,
            memory: ToolMemory::default(),
            text_tools: TextTools::Hidden,
            record_action: RecordAction::Hidden,
            pins: true,
            video: false,
            scanning: false,
            record_sound: (true, false),
            picked_window: None,
            work_area: if cfg!(test) { |m| m } else { work_area_of },
            start_glide: None,
        }
    }

    /// Which text tools the toolbar shows ([`text_tools_for`] the settings): it is redrawn
    /// with them where it is.
    pub(crate) fn set_text_tools(&mut self, tools: TextTools) {
        self.text_tools = tools;
        self.refresh_toolbar();
    }

    /// Whether the overlay toolbar includes "Start recording" (combined capture mode on a
    /// recordable mode): the toolbar is redrawn with it where it is.
    pub(crate) fn set_record_action(&mut self, action: RecordAction) {
        if self.record_action != action {
            self.record_action = action;
            self.refresh_toolbar();
        }
    }

    /// Whether the overlay toolbar has its Pin button (`[screenshots] pins`): the toolbar is
    /// redrawn with it, or without it and no gap, where it is.
    pub(crate) fn set_pins(&mut self, on: bool) {
        if self.pins != on {
            self.pins = on;
            self.refresh_toolbar();
        }
    }

    /// The overlay's Record side, or not: the toolbar placed from now on is the Start bar
    /// ([`snip_render::start_bar`]), and nothing is drawn.
    pub(crate) fn set_video(&mut self, on: bool) {
        self.video = on;
    }

    /// The window picked in Window mode (its bounds), or `None`: set before the toolbar is
    /// placed for a selection, so the Start bar shows the size recorded.
    pub(crate) fn set_picked_window(&mut self, bounds: Option<Rect>) {
        self.picked_window = bounds;
    }

    /// The Start bar's sound switches (`[recording] system_sound`, `microphone`): the
    /// Start bar shown takes them where it is.
    pub(crate) fn set_record_sound(&mut self, system_sound: bool, microphone: bool) {
        self.record_sound = (system_sound, microphone);
        let Some(strip) = self.toolbar.as_ref().filter(|_| self.video) else {
            return;
        };
        let Some(size) = strip.bar.controls.iter().find_map(|c| match c.id {
            ControlId::RecZoneSize(size) => Some(size),
            _ => None,
        }) else {
            return;
        };
        // The bar's width never depends on its switches: made anywhere, moved to where
        // the shown one is.
        let anywhere = Rect {
            left: i32::MIN / 2,
            top: i32::MIN / 2,
            right: i32::MAX / 2,
            bottom: i32::MAX / 2,
        };
        let fresh = snip_render::start_bar(
            Rect::default(),
            anywhere,
            strip.bar.scale_percent,
            &self.start_state(size),
        );
        // Its right edge where the shown one's is (its slot may be gliding: the next frame
        // of the glide lays it out at its width).
        let fresh = fresh.translate(
            strip.bar.rect.right - fresh.rect.right,
            strip.bar.rect.top - fresh.rect.top,
        );
        let bar = keep_looks(fresh, &strip.bar);
        if let Some(strip) = &mut self.toolbar {
            strip.bar = bar;
        }
    }

    /// What the Start bar shows for a zone recorded at `size`.
    fn start_state(&self, size: Size) -> StartBarState {
        let (system_sound, microphone) = self.record_sound;
        StartBarState {
            size,
            system_sound,
            mic: if microphone { RecMic::On } else { RecMic::Off },
        }
    }

    /// Whether Scan text mode is on ([`TextTools::On`]).
    pub(crate) fn scan_text_on(&self) -> bool {
        self.text_tools == TextTools::On
    }

    /// The selection and editor use Shift at release for picture copies.
    /// Scan text keeps its ordinary copy commands even with Shift held.
    pub(crate) fn copy_as_png_file(&self, shift: bool) -> bool {
        shift && !self.scan_text_on()
    }

    /// Only a focused window can receive translated characters. Never let
    /// typing in an unfocused overlay reach a full-screen app by surprise.
    pub(crate) fn enable_labels(&mut self, enabled: bool) {
        if self.labels_enabled == enabled {
            return;
        }
        self.labels_enabled = enabled;
        if !enabled && self.tools.tool() == Tool::Text {
            self.finish_label(true);
            self.choose_tool(Tool::Select);
        }
        self.refresh_toolbar();
    }

    /// Turns Scan text mode on or off, when the text tools show; the toolbar follows.
    pub(crate) fn set_scan_text(&mut self, on: bool) {
        if self.text_tools == TextTools::Hidden {
            return;
        }
        if on {
            self.finish_label(true);
        }
        let tools = if on { TextTools::On } else { TextTools::Off };
        if tools != self.text_tools {
            self.close_flyout();
            self.text_tools = tools;
            self.refresh_toolbar();
        }
    }

    /// A scan is under way (`on`) or not: the Scan text button looks pressed meanwhile.
    pub(crate) fn set_scanning(&mut self, on: bool) {
        if self.scanning != on {
            self.scanning = on;
            self.refresh_toolbar();
        }
    }

    /// Shares `memory` (Core's one, for the overlay and every editor) and switches to the
    /// tool it starts with; tools chosen from now on are
    /// remembered there.
    pub(crate) fn start_from(&mut self, memory: &ToolMemory) {
        self.memory = memory.clone();
        let tool = memory.start();
        if let Tool::Shape(kind) = tool {
            self.shape = kind;
        }
        let _ = self.tools.set_tool(tool);
        self.refresh_toolbar();
    }

    /// The editor's markup over a picture of `canvas` pixels (its top-left at 0, 0), with
    /// `style`; its toolbar is the command row of a window `width` pixels wide at `scale`
    /// percent ([`Markup::set_row`]).
    pub(crate) fn for_editor(canvas: Rect, style: Style, scale: u32, width: i32) -> Markup {
        let mut m = Markup::new(canvas, style);
        m.set_row(scale, width);
        m
    }

    /// The editor's command row for a window `width` pixels wide at `scale` percent: the
    /// editor bar, or the crop bar while the crop tool is on, spread across the width.
    pub(crate) fn set_row(&mut self, scale: u32, width: i32) {
        self.caption_shifted = false;
        self.row_width = Some(width);
        self.toolbar_monitor = None;
        let old = self.toolbar.take();
        let mut bar = self.toolbar_bar(scale);
        if let Some(old) = &old {
            bar = keep_looks(bar, &old.bar);
        }
        self.toolbar = Some(Strip {
            placed_for: bar.rect,
            bar,
            hidden: false,
            inside: None,
        });
    }

    /// Whether a drawing tool is chosen: presses inside the selection draw.
    pub(crate) fn drawing_tool(&self) -> bool {
        matches!(
            self.tools.tool(),
            Tool::Pen | Tool::Highlighter | Tool::Eraser | Tool::Shape(_) | Tool::Blur | Tool::Text
        )
    }

    /// The toolbar as shown, if it shows.
    pub(crate) fn shown_toolbar(&self) -> Option<&Bar> {
        self.toolbar.as_ref().filter(|s| !s.hidden).map(|s| &s.bar)
    }

    /// The toolbar as shown, to change.
    pub(crate) fn shown_toolbar_mut(&mut self) -> Option<&mut Bar> {
        self.toolbar
            .as_mut()
            .filter(|s| !s.hidden)
            .map(|s| &mut s.bar)
    }

    /// Whether `p` is on the toolbar or the open flyout.
    pub(crate) fn over_controls(&self, p: Point) -> bool {
        self.shown_toolbar().is_some_and(|b| b.rect.contains(p))
            || self.flyout.as_ref().is_some_and(|f| f.rect.contains(p))
            || self.pinned_format().is_some_and(|f| f.rect.contains(p))
    }

    /// Whether the held button is drawing (a stroke, a shape, the eraser).
    pub(crate) fn holds_tool(&self) -> bool {
        self.held == Some(Held::Tool)
    }

    /// Whether the held button drags something that follows the pointer: a tool (a stroke,
    /// a shape or blur drawn, moved, resized or turned, the eraser) or a flyout's slider.
    pub(crate) fn drags(&self) -> bool {
        matches!(
            self.held,
            Some(
                Held::Tool
                    | Held::Label
                    | Held::Thumb(..)
                    | Held::Flyout(
                        ControlId::Thickness
                            | ControlId::BlurStrength
                            | ControlId::ZoomLevel
                            | ControlId::FrameItem(snip_render::FrameItem::Slider(_))
                            | ControlId::SpotItem(
                                snip_render::SpotItem::Dim | snip_render::SpotItem::Blur
                            )
                    )
            )
        )
    }

    /// Whether the held button draws ink (the pen or the highlighter): its frames add
    /// every point the pointer went through, in order.
    pub(crate) fn inking(&self) -> bool {
        self.holds_tool() && matches!(self.tools.tool(), Tool::Pen | Tool::Highlighter)
    }

    /// A number that changes whenever the drawing, the tool's work in progress or the
    /// selected shape may have changed.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// The pixels the drawing changed since the last call, virtual-desktop coordinates.
    #[cfg(test)]
    pub(crate) fn take_dirty(&mut self) -> Option<Rect> {
        std::mem::take(&mut self.dirty)
            .into_iter()
            .reduce(|a, b| a.union(&b))
    }

    /// [`Markup::take_dirty`] as the few rectangles it is kept in. Their list stays
    /// allocated for the next changes: a stroke's moves take them without allocating.
    pub(crate) fn take_dirty_parts(&mut self) -> std::vec::Drain<'_, Rect> {
        for area in &mut self.dirty {
            *area = self.doc.filter_damage((*area).into()).whole_pixels();
        }
        self.dirty.drain(..)
    }

    /// The selected shape as it shows now (its new version while it is moved).
    pub(crate) fn selected_object(&self) -> Option<&Object> {
        let id = self.tools.selected()?;
        if self.tools.hidden() == Some(id) {
            return self.tools.in_progress();
        }
        self.doc.get(id)
    }

    /// Takes the drawing when confirming a capture. The exit fade uses the marks already
    /// on screen, so it needs no second copy of the strokes or their undo history.
    pub(crate) fn take_drawing(&mut self) -> Option<Document> {
        self.finish_label(true);
        self.has_drawing().then(|| {
            let empty = Document::new(self.doc.canvas());
            std::mem::replace(&mut self.doc, empty)
        })
    }

    fn mark(&mut self, r: Rect) {
        add_part(&mut self.dirty, r, CHANGED_PARTS);
        self.revision += 1;
    }

    /// How far, in picture pixels, a selected shape's frame and handles reach past its
    /// bounds: [`FRAME_REACH_PX`] DIPs, or as many picture pixels where a DIP is smaller
    /// than one (the editor zoomed in).
    fn frame_reach(&self) -> f32 {
        FRAME_REACH_PX * self.tools.handle_scale().max(1.0)
    }

    /// The selected shape's frame, which a change of selection repaints: its bounds, and
    /// for a shape its rotation handle and the line to it.
    pub(crate) fn frame_area(&self) -> Option<Rect> {
        let o = self.selected_object()?;
        let reach = self.frame_reach();
        let mut area = bounds(o).grow(reach).whole_pixels();
        if let Object::Shape(s) = o {
            let (handle, foot) = rotation_handle(s, self.tools.handle_scale());
            let line = RectF {
                left: handle.x.min(foot.x),
                top: handle.y.min(foot.y),
                right: handle.x.max(foot.x),
                bottom: handle.y.max(foot.y),
            };
            area = area.union(&line.grow(reach).whole_pixels());
        }
        Some(area)
    }

    /// Takes what the tools changed into the dirty area, with the selected shape's frame
    /// before (`frame_before`) and now.
    fn absorb(&mut self, effect: Effect, frame_before: Option<Rect>) -> Effect {
        let reach = self.frame_reach();
        let changed = self.tools.changed_areas();
        let count = changed.len();
        for c in changed {
            add_part(&mut self.dirty, c.grow(reach).whole_pixels(), CHANGED_PARTS);
        }
        self.revision += count as u64;
        let frame_now = self.frame_area();
        if frame_before != frame_now || (effect != Effect::None && frame_now.is_some()) {
            for r in [frame_before, frame_now].into_iter().flatten() {
                self.mark(r);
            }
        }
        if effect != Effect::None && count == 0 && frame_now.is_none() {
            self.revision += 1;
        }
        effect
    }

    fn input(&mut self, input: Input, mods: Mods) -> Effect {
        let before = self.frame_area();
        let effect = self.tools.on_input(&mut self.doc, input, mods);
        self.absorb(effect, before)
    }

    /// Where a press at `p` (and the rest of its drag) goes, and what it did if it went to
    /// the drawing tool. In order: an open flyout, the toolbar (a press elsewhere closes
    /// the flyout and does nothing else); a selection handle; with a drawing tool, the
    /// inside of the selection; everything else the selection. A drag keeps the route its
    /// press took until `Up`, wherever the pointer goes.
    pub(crate) fn route_pointer(
        &mut self,
        sel: &Selection,
        p: Point,
        kind: PointerKind,
        mods: Mods,
    ) -> Route {
        let at = centre(p);
        if kind == PointerKind::Down && matches!(self.tools.tool(), Tool::Text | Tool::Select) {
            self.label_clip = sel.region().map_or(self.canvas, Region::bounds);
        }
        // Inside the selection a drawing tool draws, and the Select tool takes hold of a
        // shape or blur (elsewhere the inside drags the selection, as with no tool);
        // outside it, only a handle of the selected shape (its rotation handle can stand
        // past the selection's edge). The selection's own handles come first.
        // In Scan text mode the inside selects words instead.
        let body = kind == PointerKind::Down && inside(sel, p) == Some(Handle::Body);
        if body && self.scan_text_on() {
            return self.route(p, at, Press::Text, kind, mods);
        }
        let draws = kind == PointerKind::Down
            && !self.video
            && match inside(sel, p) {
                Some(Handle::Body) => self.drawing_tool() || self.tools.grabs(&self.doc, at),
                None => self.tools.on_handle(&self.doc, at),
                Some(_) => false,
            };
        self.route(p, at, Press::draws(draws), kind, mods)
    }

    /// The editor's [`Markup::route_pointer`]: `p` in the window's pixels, `at` the picture
    /// point under it, `on_picture` whether a press there lands on the picture (where a
    /// drawing tool draws). [`Route::ToSelection`] means the canvas, not markup: the editor
    /// handles it (the crop, the colour picker, nothing); [`Route::ToText`], in Scan text
    /// mode, a press on the picture that selects words.
    pub(crate) fn route_canvas(
        &mut self,
        p: Point,
        at: PointF,
        on_picture: bool,
        kind: PointerKind,
        mods: Mods,
    ) -> Route {
        if kind == PointerKind::Down && matches!(self.tools.tool(), Tool::Text | Tool::Select) {
            self.label_clip = self.doc.crop().unwrap_or(self.canvas);
        }
        // In Scan text mode a press on the picture selects words instead.
        if kind == PointerKind::Down && on_picture && self.scan_text_on() {
            return self.route(p, at, Press::Text, kind, mods);
        }
        // On the picture a drawing tool draws and the Select tool takes hold of what is
        // there (a press on nothing lets the selected shape go); anywhere, a shape's handle
        // (its rotation handle can stand off the picture) is taken.
        let picks = self.drawing_tool() || self.tools.tool() == Tool::Select;
        let draws = kind == PointerKind::Down
            && ((picks && on_picture) || self.tools.on_handle(&self.doc, at));
        self.route(p, at, Press::draws(draws), kind, mods)
    }

    /// Routing: `p` is where the pointer is among the controls, `at` the drawing point
    /// under it, `press` where a press there goes past the toolbar and its flyout.
    fn route(
        &mut self,
        p: Point,
        at: PointF,
        press: Press,
        kind: PointerKind,
        mods: Mods,
    ) -> Route {
        let route = self.route_held(p, at, press, kind, mods);
        self.show_held(Some(p));
        route
    }

    fn route_held(
        &mut self,
        p: Point,
        at: PointF,
        press: Press,
        kind: PointerKind,
        mods: Mods,
    ) -> Route {
        match kind {
            PointerKind::Down => self.down(p, at, press, mods),
            PointerKind::Move => match self.held {
                Some(Held::Label) => Route::ToTool(self.drag_label(at, mods.shift, false)),
                Some(Held::Tool) => {
                    self.held_at = (at, mods);
                    Route::ToTool(self.input(Input::Move(at), mods))
                }
                Some(Held::Selection) | None => Route::ToSelection,
                Some(Held::Toolbar(id)) => Route::ToToolbar(id),
                Some(Held::Thumb(_, x)) if x == p.x => Route::Swallowed,
                Some(Held::Thumb(id, _)) => {
                    self.held = Some(Held::Flyout(id));
                    Route::ToFlyout(id)
                }
                Some(Held::Flyout(id)) => Route::ToFlyout(id),
                Some(Held::Text) => Route::ToText,
                Some(Held::Swallowed) => Route::Swallowed,
            },
            PointerKind::Up => match self.held.take() {
                Some(Held::Label) => Route::ToTool(self.drag_label(at, mods.shift, true)),
                Some(Held::Tool) => Route::ToTool(self.input(Input::Up(at), mods)),
                Some(Held::Selection) => Route::ToSelection,
                Some(Held::Text) => Route::ToText,
                Some(Held::Toolbar(id)) => {
                    let on = self.shown_toolbar().and_then(|b| b.hit(p));
                    if on == Some(id) {
                        Route::ToToolbar(id)
                    } else {
                        Route::Swallowed
                    }
                }
                Some(Held::Thumb(id, x)) => {
                    if x == p.x {
                        Route::Swallowed
                    } else {
                        Route::ToFlyout(id)
                    }
                }
                Some(Held::Flyout(
                    id @ (ControlId::Thickness
                    | ControlId::BlurStrength
                    | ControlId::ZoomLevel
                    | ControlId::FrameItem(snip_render::FrameItem::Slider(_))
                    | ControlId::SpotItem(
                        snip_render::SpotItem::Dim | snip_render::SpotItem::Blur,
                    )),
                )) => Route::ToFlyout(id),
                Some(Held::Flyout(id)) => {
                    let on = self.flyout.as_ref().and_then(|f| f.hit(p));
                    if on == Some(id) {
                        Route::ToFlyout(id)
                    } else {
                        Route::Swallowed
                    }
                }
                Some(Held::Swallowed) | None => Route::Swallowed,
            },
        }
    }

    fn down(&mut self, p: Point, at: PointF, press: Press, mods: Mods) -> Route {
        // A press during a drag (another button's): the drag goes on.
        if let Some(Held::Tool) = self.held {
            return Route::ToTool(Effect::None);
        }
        self.clear_font_preview();
        self.restyled = false;
        if self.caption_menu_open() && !self.flyout.as_ref().is_some_and(|f| f.rect.contains(p)) {
            self.dismiss_caption_menu();
            self.held = Some(Held::Swallowed);
            return Route::Swallowed;
        }
        if let Some(f) = &self.flyout {
            if f.rect.contains(p) {
                return match f.hit(p) {
                    Some(id)
                        if matches!(f.kind, FlyoutKind::Frame(_) | FlyoutKind::Spotlight(_))
                            && f.slider_for(id).is_some_and(|s| s.thumb.contains(p)) =>
                    {
                        self.held = Some(Held::Thumb(id, p.x));
                        Route::Swallowed
                    }
                    Some(id) => {
                        self.held = Some(Held::Flyout(id));
                        Route::ToFlyout(id)
                    }
                    None => {
                        self.held = Some(Held::Swallowed);
                        Route::Swallowed
                    }
                };
            }
            // A press elsewhere closes it and does nothing else; on the toolbar it goes on
            // to its button, whose click decides ([`Markup::click_toolbar`]).
            if !matches!(f.kind, FlyoutKind::Caption(_))
                && !self.shown_toolbar().is_some_and(|b| b.rect.contains(p))
            {
                self.close_flyout();
                self.held = Some(Held::Swallowed);
                return Route::Swallowed;
            }
        }
        if let Some(bar) = self.shown_toolbar()
            && bar.rect.contains(p)
        {
            return match bar.hit(p) {
                Some(id) => {
                    self.held = Some(Held::Toolbar(id));
                    Route::ToToolbar(id)
                }
                None => {
                    self.held = Some(Held::Swallowed);
                    Route::Swallowed
                }
            };
        }
        if self.tools.tool() == Tool::Text
            && (matches!(press, Press::Tool) || self.keeps_label(p, at))
        {
            self.held = Some(Held::Label);
            return Route::ToTool(self.begin_label(p, at, self.label_clip, mods.shift));
        }
        match press {
            Press::Tool => {
                self.held = Some(Held::Tool);
                self.held_at = (at, mods);
                Route::ToTool(self.input(Input::Down(at), mods))
            }
            Press::Text => {
                self.held = Some(Held::Text);
                Route::ToText
            }
            Press::Selection => {
                self.held = Some(Held::Selection);
                Route::ToSelection
            }
        }
    }

    /// The press ended without a release (the capture was lost): a stroke ends where the
    /// pointer is, anything else is dropped.
    pub(crate) fn lost_release(&mut self, p: Point) -> Effect {
        let held = self.held.take();
        self.show_held(None);
        match held {
            Some(Held::Tool) => self.input(Input::Up(centre(p)), Mods::default()),
            Some(Held::Label) => self.end_label_drag(),
            _ => Effect::None,
        }
    }

    /// The selection is about to change under the drawing (another mode): what is under way
    /// ends as it shows, and the selected shape is let go, or keys would still change it
    /// unseen.
    pub(crate) fn leave_drawing(&mut self) -> Effect {
        let ended = self.finish_drag();
        let before = self.frame_area();
        self.tools.deselect();
        let let_go = if before.is_some() {
            Effect::Redraw
        } else {
            Effect::None
        };
        let let_go = self.absorb(let_go, before);
        if ended == Effect::None { let_go } else { ended }
    }

    /// A key that copies or saves came during a tool's drag: the
    /// stroke, shape or blur ends where the drag last went, as its release would end it
    /// (one undo step), so the output holds it. The rest of the press does nothing.
    pub(crate) fn finish_drag(&mut self) -> Effect {
        if self.editing_label() {
            return self.finish_label(true);
        }
        match self.held {
            Some(Held::Tool) => {
                self.held = Some(Held::Swallowed);
                let (at, mods) = self.held_at;
                self.input(Input::Up(at), mods)
            }
            _ => Effect::None,
        }
    }

    /// The mouse capture was lost mid-press (in the editor): what the tool was
    /// doing is dropped as [`Input::Cancel`] drops it, and the rest of the press does
    /// nothing.
    pub(crate) fn capture_lost(&mut self) -> Effect {
        let effect = if self.editing_label() {
            self.end_label_drag()
        } else {
            self.input(Input::Cancel, Mods::default())
        };
        self.held = None;
        self.show_held(None);
        effect
    }

    /// Removes every object as one undo step ("Erase all", and the overlay's right-click
    /// that starts over), dropping what the tool was doing.
    pub(crate) fn clear_drawing(&mut self) -> Effect {
        self.finish_label(false);
        let before = self.frame_area();
        let erased = self.doc.clear();
        let _ = self.tools.set_tool(self.tools.tool());
        let mut effect = Effect::None;
        if erased {
            self.mark(self.canvas);
            effect = Effect::Changed;
        }
        self.absorb(effect, before)
    }

    /// Runs `edit` on the drawing (Quick redact, Redact text, removing redactions), which
    /// may add or remove objects; when it did, all of it repaints, Undo and Redo follow,
    /// and the effect is [`Effect::Changed`]. What `edit` returned comes back with it.
    pub(crate) fn edit_drawing<R>(&mut self, edit: impl FnOnce(&mut Document) -> R) -> (R, Effect) {
        let before = self.frame_area();
        let count = self.doc.objects().count();
        let out = edit(&mut self.doc);
        let mut effect = Effect::None;
        if self.doc.objects().count() != count {
            // A selected object that went is forgotten at the tools' next input.
            let _ = self.tools.set_tool(self.tools.tool());
            self.mark(self.canvas);
            effect = Effect::Changed;
        }
        let effect = self.absorb(effect, before);
        self.refresh_toolbar();
        (out, effect)
    }

    /// What Quick redact covers: the session's options, as its flyout shows them.
    pub(crate) fn redact_options(&self) -> RedactOptions {
        self.memory.redact()
    }

    /// Whether anything is drawn: then a press outside the selection is held back (changing
    /// your mind).
    pub(crate) fn has_drawing(&self) -> bool {
        self.doc.objects().next().is_some()
    }

    /// Starts over for a right-click that cleared the selection: the drawing, its history,
    /// the toolbar and its flyout go, the tool and the style stay. Returns markup as it was,
    /// for [`Markup::restore`].
    pub(crate) fn start_over(&mut self) -> Markup {
        let tool = self.tools.tool();
        let mut fresh = Markup::new(self.canvas, *self.tools.style());
        let _ = fresh.tools.set_tool(tool);
        fresh.shape = self.shape;
        fresh.format = self.format;
        fresh.format.menu = snip_render::FormatMenu::Closed;
        fresh.format_bounds = self.format_bounds;
        fresh.labels_enabled = self.labels_enabled;
        fresh.row_width = self.row_width;
        fresh.memory = self.memory.clone();
        // Its words go with the selection: Scan text mode ends.
        fresh.text_tools = match self.text_tools {
            TextTools::On => TextTools::Off,
            t => t,
        };
        fresh.record_action = self.record_action;
        fresh.pins = self.pins;
        fresh.video = self.video;
        fresh.record_sound = self.record_sound;
        fresh.revision = self.revision + 1;
        fresh.dirty = vec![self.canvas];
        let mut old = std::mem::replace(self, fresh);
        old.held = None;
        old.restyled = false;
        old.close_flyout();
        old
    }

    /// Puts back `old`, markup as [`Markup::start_over`] found it: the drawing with its whole
    /// history, the tool, the toolbar. All of it repaints.
    pub(crate) fn restore(&mut self, old: Markup) {
        let revision = self.revision.max(old.revision) + 1;
        *self = old;
        self.revision = revision;
        self.dirty = vec![self.canvas];
    }

    /// Whether a press at `p` would reach the inside of the selection `sel` and so move it:
    /// no drawing tool takes it and the Select tool finds nothing there to take hold of
    /// ([`Markup::route_pointer`]'s rule for the inside).
    pub(crate) fn press_moves(&self, sel: &Selection, p: Point) -> bool {
        inside(sel, p) == Some(Handle::Body)
            && (self.video
                || (!self.scan_text_on()
                    && !self.drawing_tool()
                    && !self.tools.grabs(&self.doc, centre(p))))
    }

    /// Whether `p` is on a handle of the selected shape (its rotation handle can stand
    /// outside the selection). Never true on the Record side, where ink is hidden.
    pub(crate) fn on_shape_handle(&self, p: Point) -> bool {
        !self.video
            && (self.tools.on_handle(&self.doc, centre(p))
                || self.label_handle(centre(p)).is_some())
    }

    /// Whether a press is under way (the main button is held for markup).
    pub(crate) fn pressed(&self) -> bool {
        self.held.is_some()
    }

    /// Whether the main button is held dragging a Scan text / Text extractor selection.
    pub(crate) fn selecting_text(&self) -> bool {
        self.held == Some(Held::Text)
    }

    /// Switches to `tool` (the editor's crop and colour picker, which markup's toolbar
    /// clicks do not choose), closing the flyout; the toolbar shows it.
    pub(crate) fn choose_tool(&mut self, tool: Tool) -> Effect {
        self.close_flyout();
        let before = self.frame_area();
        let e = self.tools.set_tool(tool);
        let effect = self.absorb(e, before);
        self.refresh_toolbar();
        effect
    }

    /// Drops what the tool is doing (Esc, the right button): the stroke or shape under way
    /// goes, the document stays as it was.
    pub(crate) fn cancel(&mut self) -> Effect {
        if self.editing_label() {
            return self.finish_label(false);
        }
        if self.held == Some(Held::Tool) {
            self.held = Some(Held::Swallowed);
        }
        self.input(Input::Cancel, Mods::default())
    }

    /// Undo (Ctrl+Z, the Undo button): cancels a stroke under way, or else undoes the last
    /// step.
    pub(crate) fn undo(&mut self) -> Effect {
        if self.editing_label() {
            return self.label_history(false);
        }
        self.history(ToolState::undo)
    }

    /// Redo (Ctrl+Y, the Redo button).
    pub(crate) fn redo(&mut self) -> Effect {
        if self.editing_label() {
            return self.label_history(true);
        }
        self.history(ToolState::redo)
    }

    fn history(&mut self, step: fn(&mut ToolState, &mut Document) -> Effect) -> Effect {
        let before = self.frame_area();
        let crop = self.doc.crop();
        let effect = step(&mut self.tools, &mut self.doc);
        if self.doc.crop() != crop {
            // The tools mark the canvas from 0, 0; the desktop can start elsewhere.
            let _ = self.tools.changed_area();
            self.mark(self.canvas);
        }
        self.absorb(effect, before)
    }

    /// Delete: removes the selected shape. True when there was one.
    pub(crate) fn delete_selected(&mut self) -> bool {
        let Some(id) = self.tools.selected() else {
            return false;
        };
        if self.tools.in_progress().is_some() {
            return false;
        }
        // Include the rotation handle outside the object and any blurs showing it.
        let frame = self.frame_area();
        let area = self.doc.get(id).map(|o| {
            covered_reach(&self.doc, id, bounds(o))
                .grow(self.frame_reach())
                .whole_pixels()
        });
        if !self.doc.remove(id) {
            return false;
        }
        // The tools forget the selection at their next input; this one changes nothing.
        let _ = self.tools.set_tool(self.tools.tool());
        for r in [area, frame].into_iter().flatten() {
            self.mark(r);
        }
        true
    }

    /// A key's change to the selected shape ([`ToolState::key_edit`]), its frame and what
    /// it covered repainted.
    pub(crate) fn key_edit(&mut self, edit: KeyEdit, repeat: bool) -> Effect {
        let before = self.frame_area();
        let effect = self.tools.key_edit(&mut self.doc, edit, repeat);
        self.absorb(effect, before)
    }

    /// Places the toolbar beside selection `bounds`, on the monitor of their bottom-right
    /// corner, its buttons for the tools as they are.
    pub(crate) fn place_toolbar(&mut self, layout: &Layout, bounds: Rect) {
        // The drawing shows on the selection's monitor: its DIPs place the rotation handle.
        let monitor = corner_monitor(layout, bounds);
        let scale = monitor.scale_percent;
        self.caption_shifted = false;
        self.toolbar_monitor = Some((monitor.bounds, scale));
        self.update_handle_scale(scale as f32 / 100.0);
        let old = self.toolbar.take();
        let (mut bar, inside) = self.toolbar_at(layout, bounds);
        self.start_glide = None;
        // A Start bar shown whose zone's size needs another width: its slot glides there
        // from the width it has, the right edge where the new one's is.
        if let Some(old) = old.as_ref().filter(|o| !o.hidden)
            && let (Some(from), Some(to)) = (zone_slot(&old.bar), zone_slot(&bar))
            && from != to
            && let Some((zone, area, scale, state)) = self.start_place(layout, bounds)
        {
            bar = start_bar_with_slot(zone, area, scale, &state, from);
            self.start_glide = Some(StartGlide {
                from,
                to,
                began: None,
                zone,
                area,
                scale,
            });
        }
        if let Some(old) = &old {
            bar = keep_looks(bar, &old.bar);
        }
        self.toolbar = Some(Strip {
            bar,
            placed_for: bounds,
            hidden: false,
            inside,
        });
        if matches!(
            self.flyout.as_ref().map(|f| f.kind),
            Some(FlyoutKind::Caption(_))
        ) {
            self.open_format_bar(layout);
        }
    }

    /// The toolbar placed for selection `bounds`, and the monitor and gap it was placed
    /// with when that is inside the selection ([`Strip::inside`]).
    fn toolbar_at(&self, layout: &Layout, bounds: Rect) -> (Bar, Option<(Rect, i32)>) {
        let m = corner_monitor(layout, bounds);
        // The Start bar places itself by the same rule, 8 DIPs from the part recorded (on
        // the monitor holding most of the selection), inside that monitor's work area: the
        // record bar that takes its place does the same.
        if let Some((zone, area, scale, state)) = self.start_place(layout, bounds) {
            let bar = snip_render::start_bar(zone, area, scale, &state);
            let inside = (bar.rect.top < bounds.bottom && bar.rect.bottom > bounds.top)
                .then_some((area, dip_to_px(TOOLBAR_GAP_DIP, scale)));
            return (bar, inside);
        }
        let bar = self.fitting_toolbar(m.scale_percent);
        let gap = dip_to_px(TOOLBAR_GAP_DIP, m.scale_percent);
        let at = place_toolbar(bounds, bar.rect.size(), m.bounds, gap);
        let bar = bar.translate(at.x, at.y);
        // Neither wholly below nor wholly above the selection: inside it.
        let inside = (bar.rect.top < bounds.bottom && bar.rect.bottom > bounds.top)
            .then_some((m.bounds, gap));
        (bar, inside)
    }

    /// On the Record side, where the Start bar for selection `bounds` goes: the part
    /// recorded, the work area it stays in, the scale, and what it shows.
    fn start_place(
        &self,
        layout: &Layout,
        bounds: Rect,
    ) -> Option<(Rect, Rect, u32, StartBarState)> {
        if !self.video {
            return None;
        }
        let monitors: Vec<Rect> = layout.monitors().iter().map(|m| m.bounds).collect();
        let (m, zone) = recorded_part(layout, bounds, &monitors);
        let area = (self.work_area)(m.bounds);
        let size = self
            .picked_window
            .map_or_else(|| start_size(bounds, &monitors), |w| even_size(w.size()));
        let state = self.start_state(size);
        Some((zone, area, m.scale_percent, state))
    }

    /// The counting-down record bar and state at the exact rectangle `facet-video.exe`'s
    /// `ControlBar` will occupy for `bounds`, used as the target of the overlay's
    /// standing-toolbar (mark-up toolbar or Start bar) morph animation.
    ///
    /// For `is_window` (`Target::Window`), keeps `bounds` unclipped on the dominant monitor
    /// to match `facet-video.exe`'s `geo_of` placement even when a window overhangs a screen
    /// edge.
    pub(crate) fn record_bar_target(
        &self,
        layout: &Layout,
        bounds: Rect,
        is_window: bool,
    ) -> (Bar, snip_render::RecordBarState) {
        let monitors: Vec<Rect> = layout.monitors().iter().map(|m| m.bounds).collect();
        let (m, part) = recorded_part(layout, bounds, &monitors);
        let zone = if is_window { bounds } else { part };
        let area = (self.work_area)(m.bounds);
        let state = snip_render::RecordBarState {
            paused: false,
            elapsed_ms: 0,
            system_sound: self.record_sound.0,
            mic: if self.record_sound.1 {
                RecMic::On
            } else {
                RecMic::Off
            },
        };
        let bar = snip_render::record_bar_counting(zone, area, m.scale_percent, &state);
        (bar, state)
    }

    /// One frame at `now` of the Start bar's slot gliding to a new width (`animate`:
    /// Windows' "Animation effects"; off, it is there at once): the bar laid out at the
    /// frame's width, its buttons' looks kept. Whether it still glides.
    pub(crate) fn step_start_glide(&mut self, now: Instant, animate: bool) -> bool {
        let Some(g) = self.start_glide.as_mut() else {
            return false;
        };
        let began = *g.began.get_or_insert(now);
        let g = *g;
        let share = slot_glide_share(
            now.saturating_duration_since(began).as_millis() as u64,
            animate,
        );
        let done = share >= 1.0;
        if done {
            self.start_glide = None;
        }
        let Some(strip) = self.toolbar.as_ref() else {
            self.start_glide = None;
            return false;
        };
        let Some(size) = strip.bar.controls.iter().find_map(|c| match c.id {
            ControlId::RecZoneSize(size) => Some(size),
            _ => None,
        }) else {
            self.start_glide = None;
            return false;
        };
        let px = glide_slot_px(g.from, g.to, share);
        let fresh = start_bar_with_slot(g.zone, g.area, g.scale, &self.start_state(size), px);
        let bar = keep_looks(fresh, &strip.bar);
        if let Some(strip) = &mut self.toolbar {
            strip.bar = bar;
        }
        !done
    }

    /// Measure before fitting to the current client. During a DPI change
    /// that client still has the old monitor's dimensions.
    pub(crate) fn natural_toolbar(&self, scale: u32) -> Bar {
        let (undo, redo) = self.history_buttons();
        let kind = match self.row_width {
            Some(_) => ToolbarKind::Editor,
            None => ToolbarKind::Overlay,
        };
        if kind == ToolbarKind::Editor && self.tools.tool() == Tool::Crop {
            crop_toolbar(scale)
        } else {
            let mut bar = markup_toolbar_with_pin(
                kind,
                scale,
                self.tools.tool(),
                self.tools.style(),
                undo,
                redo,
                self.text_tools,
                self.record_action,
                self.pins,
            );
            if !self.labels_enabled
                && let Some(c) = bar.controls.iter_mut().find(|c| c.id == ControlId::AddText)
            {
                c.state = ControlState::Disabled;
            }
            // In Scan text mode it is the chosen one, no drawing tool; while it scans, it
            // looks pressed.
            if self.scan_text_on() {
                for c in &mut bar.controls {
                    c.state = match (c.id, c.state) {
                        (ControlId::ScanText, _) if self.scanning => ControlState::Pressed,
                        (ControlId::ScanText, s) => s,
                        (_, ControlState::Checked) => ControlState::Normal,
                        (_, s) => s,
                    };
                }
            }
            if kind == ToolbarKind::Editor
                && matches!(
                    self.flyout.as_ref().map(|f| f.kind),
                    Some(FlyoutKind::Spotlight(_))
                )
            {
                for c in &mut bar.controls {
                    if c.id == ControlId::Spotlight {
                        c.state = ControlState::Checked;
                    } else if c.state == ControlState::Checked {
                        c.state = ControlState::Normal;
                    }
                }
            }
            if kind == ToolbarKind::Editor && self.doc.frame().is_some() {
                for c in &mut bar.controls {
                    if c.id == ControlId::Frame {
                        c.state = ControlState::Checked;
                    }
                }
            }
            bar
        }
    }

    fn toolbar_bar(&self, scale: u32) -> Bar {
        let bar = self.natural_toolbar(scale);
        match self.row_width {
            Some(width) => command_row(&bar, width),
            None => bar,
        }
    }

    /// On a narrow display keep every action reachable. Controls are
    /// rounded to whole pixels separately, so check the scaled result.
    fn fitting_toolbar(&self, scale: u32) -> Bar {
        let Some((monitor, preferred)) = self.toolbar_monitor else {
            return self.toolbar_bar(scale);
        };
        let mut scale = preferred;
        let mut bar = self.toolbar_bar(scale);
        while bar.rect.width() > monitor.width() && scale > 1 {
            let ratio = u64::from(scale) * u64::from(monitor.width()) / u64::from(bar.rect.width());
            scale = (ratio as u32).clamp(1, scale - 1);
            bar = self.toolbar_bar(scale);
        }
        bar
    }

    /// Makes the toolbar's buttons show the tools as they are now (the active tool, the
    /// ink colours, Undo and Redo), where it is.
    pub(crate) fn refresh_toolbar(&mut self) {
        // The Start bar has no tool to show.
        if self.video {
            return;
        }
        let Some(strip) = &self.toolbar else { return };
        let fresh = self.fitting_toolbar(strip.bar.scale_percent);
        let fresh = match (self.row_width, strip.inside) {
            (Some(_), _) => fresh,
            // Inside the selection it stays centred on it at its new width.
            (None, Some((monitor, gap))) if !self.caption_shifted => {
                let at = place_toolbar(strip.placed_for, fresh.rect.size(), monitor, gap);
                fresh.translate(at.x, at.y)
            }
            (None, _) => {
                let left = self.toolbar_monitor.map_or(strip.bar.rect.left, |(m, _)| {
                    strip
                        .bar
                        .rect
                        .left
                        .min(m.right.saturating_sub(fresh.rect.width() as i32))
                        .max(m.left)
                });
                fresh.translate(left, strip.bar.rect.top)
            }
        };
        let bar = keep_looks(fresh, &strip.bar);
        if let Some(strip) = &mut self.toolbar {
            strip.bar = bar;
        }
    }

    /// The pointer moved to `p` with no button held (`None`: it left): the toolbar's and
    /// the flyout's buttons under it look hovered. True when something changed.
    pub(crate) fn hover(&mut self, p: Option<Point>) -> bool {
        let mut changed = self.shown_toolbar_mut().is_some_and(|b| b.hover(p));
        let hit = p.and_then(|p| self.flyout.as_ref()?.hit(p));
        if let Some(f) = &mut self.flyout {
            for c in &mut f.controls {
                let to = match c.state {
                    ControlState::Normal if hit == Some(c.id) => ControlState::Hovered,
                    ControlState::Hovered if hit != Some(c.id) => ControlState::Normal,
                    _ => continue,
                };
                c.state = to;
                changed = true;
            }
        }
        changed | self.hover_caption_font(hit)
    }

    /// Closes the open flyout. True when one was open. (The flyout is no part of the
    /// drawing's revision: the overlay tells its changes by the flyout itself.)
    pub(crate) fn close_flyout(&mut self) -> bool {
        self.clear_font_preview();
        self.pinned_format = None;
        self.flyout.take().is_some()
    }

    /// A click on toolbar button `id` that markup handles (a tool, Undo, Redo): a tool
    /// becomes active, or opens its flyout when it already is (a second click closes it);
    /// any other button closes the flyout. Returns what the drawing did; `None` for a
    /// button markup does not handle (Copy, Save as, Discard), which the overlay acts on.
    pub(crate) fn click_toolbar(&mut self, id: ControlId, layout: &Layout) -> Option<Effect> {
        if self.editing_label() && matches!(id, ControlId::Undo | ControlId::Redo) {
            return Some(self.label_history(id == ControlId::Redo));
        }
        let committed = if id != ControlId::AddText {
            self.finish_label(true)
        } else {
            Effect::None
        };
        let combine = |e: Effect| match (committed, e) {
            (Effect::Changed, _) | (_, Effect::Changed) => Effect::Changed,
            (Effect::Redraw, _) | (_, Effect::Redraw) => Effect::Redraw,
            (Effect::None, Effect::None) => Effect::None,
        };
        let tool = match id {
            ControlId::Select => Tool::Select,
            ControlId::Pen => Tool::Pen,
            ControlId::Highlighter => Tool::Highlighter,
            ControlId::Eraser => Tool::Eraser,
            ControlId::Shapes => Tool::Shape(self.shape),
            ControlId::AddText if self.labels_enabled => Tool::Text,
            ControlId::Blur => Tool::Blur,
            ControlId::Undo | ControlId::Redo => {
                self.close_flyout();
                let e = if id == ControlId::Undo {
                    self.undo()
                } else {
                    self.redo()
                };
                self.refresh_toolbar();
                return Some(combine(e));
            }
            // Quick redact's chevron: its options open, or close on a second click.
            ControlId::RedactOptions => {
                let open = self
                    .flyout
                    .as_ref()
                    .is_some_and(|f| matches!(f.kind, FlyoutKind::Redact { .. }));
                if open {
                    self.close_flyout();
                } else {
                    self.open_flyout(id, layout);
                }
                return Some(combine(Effect::None));
            }
            _ => {
                self.close_flyout();
                return None;
            }
        };
        let active = match (self.tools.tool(), tool) {
            (Tool::Shape(_), Tool::Shape(_)) => true,
            (a, b) => a == b,
        };
        let mut effect = Effect::None;
        // A tool picked in Scan text mode ends it; the tool is chosen, its flyout stays
        // shut. The words found stay until the selection changes.
        let leaves_text = self.scan_text_on();
        if leaves_text {
            self.text_tools = TextTools::Off;
        }
        if active && leaves_text {
            self.close_flyout();
        } else if active {
            if self
                .flyout
                .as_ref()
                .is_some_and(|f| flyout_owner(f.kind) == id)
            {
                self.close_flyout();
            } else {
                self.open_flyout(id, layout);
            }
        } else {
            self.close_flyout();
            let before = self.frame_area();
            let e = self.tools.set_tool(tool);
            self.memory.chose(tool);
            effect = self.absorb(e, before);
        }
        self.refresh_toolbar();
        if tool == Tool::Text && (!active || leaves_text) {
            self.open_format_bar(layout);
        }
        Some(combine(effect))
    }

    /// Ctrl+U: the blur tool becomes active (it stays so when it is; no flyout opens).
    /// `None` when there is no toolbar (no selection yet) or on the Record side: the key
    /// does nothing.
    pub(crate) fn choose_blur(&mut self, layout: &Layout) -> Option<Effect> {
        self.choose_toolbar_tool(Tool::Blur, ControlId::Blur, layout)
    }

    /// Ctrl+W: the Select tool becomes active (it stays so when it is). `None` when there
    /// is no toolbar (no selection yet) or on the Record side: the key does nothing.
    pub(crate) fn choose_select(&mut self, layout: &Layout) -> Option<Effect> {
        self.choose_toolbar_tool(Tool::Select, ControlId::Select, layout)
    }

    fn choose_toolbar_tool(
        &mut self,
        tool: Tool,
        button: ControlId,
        layout: &Layout,
    ) -> Option<Effect> {
        if self.video {
            return None;
        }
        self.shown_toolbar()?;
        if self.tools.tool() == tool && !self.scan_text_on() {
            return Some(Effect::None);
        }
        self.click_toolbar(button, layout)
    }

    /// Opens the flyout of toolbar button `id`.
    fn open_flyout(&mut self, id: ControlId, layout: &Layout) {
        let kind = match id {
            ControlId::AddText => return self.open_format_bar(layout),
            ControlId::Pen => FlyoutKind::Pen,
            ControlId::Highlighter => FlyoutKind::Highlighter,
            ControlId::Eraser => FlyoutKind::Eraser,
            ControlId::Shapes => FlyoutKind::Shapes(self.shape),
            ControlId::Blur => FlyoutKind::Blur,
            ControlId::RedactOptions => {
                let RedactOptions { emails, phones } = self.memory.redact();
                FlyoutKind::Redact { emails, phones }
            }
            _ => return,
        };
        let Some(anchor) = self
            .shown_toolbar()
            .and_then(|b| b.controls.iter().find(|c| c.id == id))
            .map(|c| c.rect)
        else {
            return;
        };
        self.show_flyout(kind, anchor, layout);
    }

    /// Opens the flyout of `kind` under its toolbar button (the editor's zoom and More
    /// flyouts).
    pub(crate) fn open_flyout_of(&mut self, kind: FlyoutKind, layout: &Layout) {
        if let Some(anchor) = self.flyout_anchor(kind) {
            self.show_flyout(kind, anchor, layout);
        }
    }

    /// Opens the flyout of `kind` at `anchor` (the editor's right-click menu at the
    /// pointer, a 1-pixel rectangle).
    pub(crate) fn show_flyout(&mut self, kind: FlyoutKind, anchor: Rect, layout: &Layout) {
        let scale = self.shown_toolbar().map_or(100, |b| b.scale_percent);
        self.clear_font_preview();
        self.flyout = Some(flyout(
            kind,
            anchor,
            monitor_bounds(layout, anchor),
            scale,
            self.tools.style(),
        ));
        self.show_held(None);
    }

    /// The flyout's slider looks pressed while a press holds it, and a switch row while a
    /// press holds it with the pointer on it (`p`, `None` when unknown); once the press
    /// ends, each looks hovered or not as the pointer is on it.
    fn show_held(&mut self, p: Option<Point>) {
        let held = self.held;
        let Some(f) = &mut self.flyout else { return };
        let slider = f.slider.is_some().then(|| f.slider_id());
        let hit = p.and_then(|p| f.hit(p));
        let switches: Vec<bool> = f
            .controls
            .iter()
            .map(|c| f.switch(c.id).is_some())
            .collect();
        for (c, switch) in f.controls.iter_mut().zip(switches) {
            let is_slider = slider == Some(c.id)
                || matches!(
                    c.id,
                    ControlId::FrameItem(snip_render::FrameItem::Slider(_))
                        | ControlId::SpotItem(
                            snip_render::SpotItem::Dim | snip_render::SpotItem::Blur
                        )
                );
            if !is_slider && !switch {
                continue;
            }
            let holds = held == Some(Held::Flyout(c.id))
                || matches!(held, Some(Held::Thumb(id, _)) if id == c.id);
            if holds && (is_slider || p.is_none() || hit == Some(c.id)) {
                c.state = ControlState::Pressed;
            } else if c.state == ControlState::Pressed {
                c.state = if hit == Some(c.id) {
                    ControlState::Hovered
                } else {
                    ControlState::Normal
                };
            }
        }
    }

    /// Opens the text menu with its top-left corner at the pointer `at` (Scan text mode's
    /// or the Text extractor's right-click), at the scale of the monitor there, with the
    /// items of `kind`. It closes as the other flyouts do.
    pub(crate) fn open_text_menu(&mut self, kind: TextMenuKind, at: Point, layout: &Layout) {
        let monitor = layout.nearest(at);
        self.flyout = Some(text_menu(kind, at, monitor.bounds, monitor.scale_percent));
    }

    /// The flyout laid out again for the style as it is now, where it is.
    fn refresh_flyout(&mut self, layout: &Layout) {
        let Some(f) = &self.flyout else { return };
        let kind = match f.kind {
            FlyoutKind::Shapes(_) => FlyoutKind::Shapes(self.shape),
            k => k,
        };
        let anchor = self.flyout_anchor(kind).unwrap_or(f.rect);
        self.show_flyout(kind, anchor, layout);
    }

    /// The button a flyout of `kind` hangs from.
    fn flyout_anchor(&self, kind: FlyoutKind) -> Option<Rect> {
        if matches!(kind, FlyoutKind::Caption(_)) {
            return Some(self.shown_toolbar()?.rect);
        }
        let id = flyout_owner(kind);
        self.shown_toolbar()?
            .controls
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.rect)
    }

    /// A click on flyout control `id`: a colour, a shape, a colour button (its swatch
    /// grid opens in the flyout's place), Erase all. Returns what the drawing did.
    pub(crate) fn click_flyout(&mut self, id: ControlId, p: Point, layout: &Layout) -> Effect {
        let Some(kind) = self.flyout.as_ref().map(|f| f.kind) else {
            return Effect::None;
        };
        if let ControlId::CaptionCommand(cmd) = id {
            return self.caption_command(cmd);
        }
        if matches!(kind, FlyoutKind::Caption(_)) {
            return self.format_click(id);
        }
        let mut style = *self.tools.style();
        let mut effect = Effect::None;
        match id {
            ControlId::Swatch(i) => {
                let color = PALETTE.get(usize::from(i)).map(|n| n.color);
                match kind {
                    FlyoutKind::Pen => {
                        if let Some(c) = color {
                            style.pen.0 = c;
                        }
                    }
                    FlyoutKind::Highlighter => {
                        if let Some(c) = color {
                            style.highlighter.0 = highlighter_ink(c);
                        }
                    }
                    FlyoutKind::OutlineColors => {
                        if let Some(c) = color {
                            style.shape_outline.0 = c;
                        }
                    }
                    // Past the palette: No fill.
                    FlyoutKind::FillColors => style.shape_fill = color,
                    _ => {}
                }
                self.tools.set_style(style);
                // A colour grid of the shapes flyout goes back to it.
                if matches!(kind, FlyoutKind::OutlineColors | FlyoutKind::FillColors) {
                    if let Some(anchor) = self.flyout_anchor(FlyoutKind::Shapes(self.shape)) {
                        self.show_flyout(FlyoutKind::Shapes(self.shape), anchor, layout);
                    }
                } else {
                    self.refresh_flyout(layout);
                }
            }
            ControlId::ShapeRectangle
            | ControlId::ShapeOval
            | ControlId::ShapeLine
            | ControlId::ShapeArrow => {
                self.shape = match id {
                    ControlId::ShapeOval => ShapeKind::Oval,
                    ControlId::ShapeLine => ShapeKind::Line,
                    ControlId::ShapeArrow => ShapeKind::Arrow,
                    _ => ShapeKind::Rectangle,
                };
                let before = self.frame_area();
                let e = self.tools.set_tool(Tool::Shape(self.shape));
                self.memory.chose(Tool::Shape(self.shape));
                effect = self.absorb(e, before);
                self.refresh_flyout(layout);
            }
            ControlId::OutlineColor | ControlId::FillColor => {
                let grid = if id == ControlId::OutlineColor {
                    FlyoutKind::OutlineColors
                } else {
                    FlyoutKind::FillColors
                };
                if let Some(anchor) = self.flyout_anchor(kind) {
                    self.show_flyout(grid, anchor, layout);
                }
            }
            ControlId::EraseAll => {
                effect = self.clear_drawing();
                self.close_flyout();
            }
            ControlId::BlurLookBlur | ControlId::BlurLookPixelate | ControlId::BlurLookBlackBox => {
                style.blur.look = match id {
                    ControlId::BlurLookPixelate => BlurToolLook::Pixelate,
                    ControlId::BlurLookBlackBox => BlurToolLook::BlackBox,
                    _ => BlurToolLook::Blur,
                };
                self.tools.set_style(style);
                effect = self.restyle_blur(false);
                self.refresh_flyout(layout);
            }
            ControlId::Thickness | ControlId::BlurStrength => effect = self.slide(p.x, layout),
            // Quick redact's switches: kept for the session, shared with the other windows.
            ControlId::RedactEmails | ControlId::RedactPhones => {
                if let Some(f) = &mut self.flyout
                    && f.toggle(id).is_some()
                    && let FlyoutKind::Redact { emails, phones } = f.kind
                {
                    self.memory.set_redact(RedactOptions { emails, phones });
                }
            }
            _ => {}
        }
        self.refresh_toolbar();
        effect
    }

    /// The selected blur takes the blur style (the flyout's look and that look's intensity):
    /// one undo step, or with `again` an amendment of the step this press made. What it
    /// changed is marked, blurs in front of it included. Black box leaves it as it is.
    fn restyle_blur(&mut self, again: bool) -> Effect {
        let Some(id) = self.tools.selected() else {
            return Effect::None;
        };
        if self.tools.in_progress().is_some() {
            return Effect::None;
        }
        let Some(old @ Object::Blur(b)) = self.doc.get(id) else {
            return Effect::None;
        };
        let Some((look, strength)) = self.tools.style().blur.blur() else {
            return Effect::None;
        };
        if (b.look, b.strength) == (look, strength) {
            return Effect::None;
        }
        let new = Object::Blur(Blur {
            look,
            strength,
            ..*b
        });
        // The old feather and the frame around the box; [`Markup::take_dirty_parts`] adds the
        // blurs in front.
        let frame = b.rect.grow(self.frame_reach());
        let area = bounds(old).union(&frame).whole_pixels();
        let done = if again {
            self.doc.replace_again(id, new)
        } else {
            self.doc.replace(id, new)
        };
        if !done {
            return Effect::None;
        }
        self.mark(area);
        Effect::Changed
    }

    /// The flyout's slider is pressed or dragged at `x`: the width of the flyout's tool,
    /// or the blur's intensity (which restyles the selected blur, one undo step for the
    /// whole drag). Returns what the drawing did.
    pub(crate) fn slide(&mut self, x: i32, layout: &Layout) -> Effect {
        let Some(value) = self
            .flyout
            .as_ref()
            .and_then(|f| f.slider)
            .map(|s| s.value_at(x))
        else {
            return Effect::None;
        };
        self.slide_to(value, layout)
    }

    /// The flyout's slider moved by `delta` arrow-key steps (one unit each), as
    /// [`Markup::slide`] moves it. Each key is its own undo step on a selected blur.
    pub(crate) fn step_slider(&mut self, delta: i32, layout: &Layout) -> Effect {
        self.key_slider(|s| s.step(delta), layout)
    }

    /// The flyout's slider sent to its right end (`end`, the End key) or its left one
    /// (Home), as [`Markup::step_slider`] moves it.
    pub(crate) fn slider_to_end(&mut self, end: bool, layout: &Layout) -> Effect {
        self.key_slider(|s| if end { s.max } else { s.min }, layout)
    }

    fn key_slider(&mut self, to: impl FnOnce(&Slider) -> f32, layout: &Layout) -> Effect {
        let Some(value) = self.flyout.as_ref().and_then(|f| f.slider).map(|s| to(&s)) else {
            return Effect::None;
        };
        self.restyled = false;
        self.slide_to(value, layout)
    }

    fn slide_to(&mut self, value: f32, layout: &Layout) -> Effect {
        let Some(f) = &self.flyout else {
            return Effect::None;
        };
        let Some(slider) = f.slider else {
            return Effect::None;
        };
        if value == slider.value {
            return Effect::None;
        }
        let mut style = *self.tools.style();
        let kind = f.kind;
        match kind {
            FlyoutKind::Pen => style.pen.1 = value,
            FlyoutKind::Highlighter => style.highlighter.1 = value,
            FlyoutKind::Shapes(_) => style.shape_outline.1 = value,
            // Whole units from 1 to 10 (`Slider::value_at` rounds and clamps).
            // The current look's own (a black box shows no slider).
            FlyoutKind::Blur => style.blur.set_strength(value as u8),
            _ => return Effect::None,
        }
        self.tools.set_style(style);
        let mut effect = Effect::None;
        if kind == FlyoutKind::Blur {
            effect = self.restyle_blur(self.restyled);
            if effect == Effect::Changed {
                self.restyled = true;
            }
        }
        self.refresh_flyout(layout);
        effect
    }
}

/// The toolbar button a flyout of `kind` belongs to.
pub(crate) fn flyout_owner(kind: FlyoutKind) -> ControlId {
    match kind {
        FlyoutKind::Caption(_) => ControlId::AddText,
        FlyoutKind::Pen => ControlId::Pen,
        FlyoutKind::Highlighter => ControlId::Highlighter,
        FlyoutKind::Eraser => ControlId::Eraser,
        FlyoutKind::Frame(_) => ControlId::Frame,
        FlyoutKind::Spotlight(_) => ControlId::Spotlight,
        FlyoutKind::Zoom => ControlId::Zoom,
        FlyoutKind::More { .. } => ControlId::More,
        FlyoutKind::Shapes(_) | FlyoutKind::OutlineColors | FlyoutKind::FillColors => {
            ControlId::Shapes
        }
        FlyoutKind::Blur => ControlId::Blur,
        FlyoutKind::Redact { .. } => ControlId::RedactOptions,
        // No toolbar button: it opens at the pointer.
        FlyoutKind::Context { .. } | FlyoutKind::TextMenu(_) | FlyoutKind::CaptionMenu { .. } => {
            ControlId::MenuCopy
        }
    }
}

/// The width of a Start bar's front slot, in pixels; `None` for another bar.
fn zone_slot(bar: &Bar) -> Option<i32> {
    bar.controls
        .iter()
        .find(|c| matches!(c.id, ControlId::RecZoneSize(_)))
        .map(|c| c.rect.right - c.rect.left)
}

/// `fresh` with the hovered and pressed looks of `old`'s buttons kept, where `fresh` has a
/// button at rest: the toolbar made again for a new tool or colour keeps the pointer's
/// marks, while what the tools decide (checked, disabled) is fresh.
fn keep_looks(mut fresh: Bar, old: &Bar) -> Bar {
    for c in &mut fresh.controls {
        if c.state != ControlState::Normal {
            continue;
        }
        if let Some(o) = old.controls.iter().find(|o| o.id == c.id)
            && matches!(o.state, ControlState::Hovered | ControlState::Pressed)
        {
            c.state = o.state;
        }
    }
    fresh
}

#[cfg(test)]
mod tests;
