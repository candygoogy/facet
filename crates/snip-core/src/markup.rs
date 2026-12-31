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
/// through goes into the stroke in order, also those Windows folded into one move message
///.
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
    panel_layout: snip_render::PanelLayout,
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

/// The pixels `r` touches, grown by `by`.
fn outer(r: RectF, by: f32) -> Rect {
    Rect {
        left: (r.left - by).floor() as i32,
        top: (r.top - by).floor() as i32,
        right: (r.right + by).ceil() as i32,
        bottom: (r.bottom + by).ceil() as i32,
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
    layout
        .nearest(Point {
            x: (r.left + r.right) / 2,
            y: (r.top + r.bottom) / 2,
        })
        .bounds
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

/// Whether an overlay's Quick markup toolbar has "Scan text" with `[text] enabled` at
/// `enabled`, set as a capture sets it ([`Markup::set_text_tools`]); for tests.
pub(crate) fn toolbar_has_scan_text(enabled: bool) -> bool {
    let canvas = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    let mut m = Markup::new(canvas, snip_draw::default_style());
    m.set_text_tools(text_tools_for(enabled));
    m.toolbar_bar(100)
        .controls
        .iter()
        .any(|c| c.id == ControlId::ScanText)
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
            panel_layout: Default::default(),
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
        self.panel_layout.resize(width, scale);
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
    pub fn drawing_tool(&self) -> bool {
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
        let mut area = outer(bounds(o), reach);
        if let Object::Shape(s) = o {
            let (handle, foot) = rotation_handle(s, self.tools.handle_scale());
            let line = RectF {
                left: handle.x.min(foot.x),
                top: handle.y.min(foot.y),
                right: handle.x.max(foot.x),
                bottom: handle.y.max(foot.y),
            };
            area = area.union(&outer(line, reach));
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
            add_part(&mut self.dirty, outer(c, reach), CHANGED_PARTS);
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
    pub fn route_pointer(
        &mut self,
        sel: &Selection,
        p: Point,
        kind: PointerKind,
        mods: Mods,
    ) -> Route {
        let at = centre(p);
        if kind == PointerKind::Down && matches!(self.tools.tool(), Tool::Text | Tool::Select) {
            self.label_clip = match sel.region() {
                Some(Region::Rect(r)) => *r,
                Some(Region::Path(path)) => path.bounds(),
                None => self.canvas,
            };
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
        match self.held.take() {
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
        fresh.panel_layout = self.panel_layout;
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
        let area = self
            .doc
            .get(id)
            .map(|o| outer(covered_reach(&self.doc, id, bounds(o)), self.frame_reach()));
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
        let corner = Point {
            x: bounds.right - 1,
            y: bounds.bottom - 1,
        };
        let monitor = layout.nearest(corner);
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
        let corner = Point {
            x: bounds.right - 1,
            y: bounds.bottom - 1,
        };
        let m = layout.nearest(corner);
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
        let corner = Point {
            x: bounds.right - 1,
            y: bounds.bottom - 1,
        };
        let m = layout.nearest(corner);
        let monitors: Vec<Rect> = layout.monitors().iter().map(|m| m.bounds).collect();
        let (m, zone) = match recording_zone(bounds, &monitors) {
            Some((i, part)) => (layout.monitors().get(i).unwrap_or(m), part),
            None => (m, bounds),
        };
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
        let corner = Point {
            x: bounds.right - 1,
            y: bounds.bottom - 1,
        };
        let m = layout.nearest(corner);
        let monitors: Vec<Rect> = layout.monitors().iter().map(|m| m.bounds).collect();
        let (m, zone) = match recording_zone(bounds, &monitors) {
            Some((i, part)) => {
                let m = layout.monitors().get(i).unwrap_or(m);
                let zone = if is_window { bounds } else { part };
                (m, zone)
            }
            None => (m, bounds),
        };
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
            ControlId::Undo => {
                self.close_flyout();
                let e = self.undo();
                self.refresh_toolbar();
                return Some(combine(e));
            }
            ControlId::Redo => {
                self.close_flyout();
                let e = self.redo();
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
        if self.video {
            return None;
        }
        self.shown_toolbar()?;
        if self.tools.tool() == Tool::Blur && !self.scan_text_on() {
            return Some(Effect::None);
        }
        self.click_toolbar(ControlId::Blur, layout)
    }

    /// Ctrl+W: the Select tool becomes active (it stays so when it is). `None` when there
    /// is no toolbar (no selection yet) or on the Record side: the key does nothing.
    pub(crate) fn choose_select(&mut self, layout: &Layout) -> Option<Effect> {
        if self.video {
            return None;
        }
        self.shown_toolbar()?;
        if self.tools.tool() == Tool::Select && !self.scan_text_on() {
            return Some(Effect::None);
        }
        self.click_toolbar(ControlId::Select, layout)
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
        self.flyout = Some(self.panel_layout.flyout(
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

    /// The narrow layout while a widening panel waits for the picture.
    pub(crate) fn narrow_flyout(&self, kind: FlyoutKind, layout: &Layout) -> Option<Flyout> {
        let anchor = self.flyout_anchor(kind)?;
        Some(snip_render::PanelLayout::default().flyout(
            kind,
            anchor,
            monitor_bounds(layout, anchor),
            self.shown_toolbar()?.scale_percent,
            self.tools.style(),
        ))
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
        let Some(Object::Blur(b)) = self.doc.get(id) else {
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
        let area = outer(covered_reach(&self.doc, id, b.rect), self.frame_reach());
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

/// `fresh` with the hovered and pressed looks of `old`'s buttons kept, where `fresh` has a
/// button at rest: the toolbar made again for a new tool or colour keeps the pointer's
/// marks, while what the tools decide (checked, disabled) is fresh.
/// The width of a Start bar's front slot, in pixels; `None` for another bar.
fn zone_slot(bar: &Bar) -> Option<i32> {
    bar.controls
        .iter()
        .find(|c| matches!(c.id, ControlId::RecZoneSize(_)))
        .map(|c| c.rect.right - c.rect.left)
}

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
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use snip_draw::{BlurLook, BlurToolLook, Object, default_style};
    use snip_geometry::{Bitmap, Mode, Monitor, MonitorId, Outcome, Pointer};
    use snip_render::{Backend, Renderer, flatten};

    const MONITOR: Rect = Rect {
        left: 0,
        top: 0,
        right: 1600,
        bottom: 1000,
    };

    fn layout() -> Layout {
        Layout::new(vec![Monitor {
            id: MonitorId(1),
            bounds: MONITOR,
            scale_percent: 100,
            hdr: false,
        }])
        .unwrap()
    }

    fn at(x: i32, y: i32) -> Point {
        Point { x, y }
    }

    /// A rectangle selected from `a` to `b` (the last pixel included).
    fn selected(a: Point, b: Point) -> Selection {
        let mut s = Selection::new(Mode::Rectangle, layout(), Vec::new(), 8);
        s.on_pointer(Pointer::Down(a));
        s.on_pointer(Pointer::Move(b));
        let outcome = s.on_pointer(Pointer::Up(b));
        assert!(matches!(outcome, Outcome::Selected(_)), "{outcome:?}");
        s
    }

    fn markup_for(sel: &Selection) -> Markup {
        let mut m = Markup::new(MONITOR, default_style());
        if let Some(Region::Rect(r)) = sel.region() {
            m.place_toolbar(&layout(), *r);
        }
        m
    }

    fn button(m: &Markup, id: ControlId) -> Point {
        let r = m
            .shown_toolbar()
            .unwrap()
            .controls
            .iter()
            .find(|c| c.id == id)
            .unwrap()
            .rect;
        at((r.left + r.right) / 2, (r.top + r.bottom) / 2)
    }

    /// A click on toolbar button `id`, through the routing as the overlay does it.
    fn click(m: &mut Markup, sel: &Selection, id: ControlId) {
        let p = button(m, id);
        assert_eq!(
            m.route_pointer(sel, p, PointerKind::Down, Mods::default()),
            Route::ToToolbar(id)
        );
        assert_eq!(
            m.route_pointer(sel, p, PointerKind::Up, Mods::default()),
            Route::ToToolbar(id)
        );
        m.click_toolbar(id, &layout());
    }

    /// Pick a tool on a 400 by 300 selection starting at (100, 100).
    fn with_tool(tool: ControlId) -> (Selection, Markup) {
        let sel = selected(at(100, 100), at(499, 399));
        let mut m = markup_for(&sel);
        click(&mut m, &sel, tool);
        (sel, m)
    }

    const NO: Mods = Mods { shift: false };

    fn drag(m: &mut Markup, sel: &Selection, a: Point, b: Point) -> Route {
        m.route_pointer(sel, a, PointerKind::Down, NO);
        m.route_pointer(sel, b, PointerKind::Move, NO);
        m.route_pointer(sel, b, PointerKind::Up, NO)
    }

    #[test]
    fn annotation_without_scan_text_rejects_empty_edits_and_unfocused_typing() {
        let sel = selected(at(100, 100), at(1200, 700));
        let mut m = markup_for(&sel);
        assert!(
            m.shown_toolbar()
                .unwrap()
                .controls
                .iter()
                .all(|c| c.id != ControlId::ScanText)
        );
        click(&mut m, &sel, ControlId::AddText);
        for kind in [PointerKind::Down, PointerKind::Up] {
            m.route_pointer(&sel, at(350, 350), kind, NO);
        }
        assert!(m.editing_label());
        for unit in [0xdc00, 0xd800, 13, 0x20] {
            m.label_char(unit);
        }
        assert!(m.take_drawing().is_none());
        assert!(!m.doc.can_undo());
        m.enable_labels(false);
        assert_eq!(state_of(&m, ControlId::AddText), ControlState::Disabled);
        assert_ne!(m.tools.tool(), Tool::Text);
    }

    fn quick_caption() -> Markup {
        let sel = selected(at(100, 100), at(1200, 700));
        let mut m = markup_for(&sel);
        click(&mut m, &sel, ControlId::AddText);
        for kind in [PointerKind::Down, PointerKind::Up] {
            m.route_pointer(&sel, at(350, 350), kind, NO);
        }
        for unit in "one".encode_utf16() {
            m.label_char(unit);
        }
        m.label_key(0x0d, false, true, false);
        for unit in "私🌱".encode_utf16() {
            m.label_char(unit);
        }
        m.label_key(0x41, true, false, false);
        m
    }

    #[test]
    fn ime_escape_and_enter_belong_to_the_composition_first() {
        for key in [0x1b, 0x0d] {
            let mut m = quick_caption();
            // A WM_IME_STARTCOMPOSITION followed by an unconverted key.
            m.start_composition();
            m.compose("", "ni", 2);
            m.label_key(key, false, false, false);
            assert!(m.editing_label(), "key {key} ended the label");
            assert_eq!(draft(&m).text, if key == 0x1b { "one\n私🌱" } else { "ni" });
            assert!(!m.composing());
        }
    }

    #[test]
    fn ime_preedit_survives_a_tool_change() {
        let mut m = quick_caption();
        // WM_IME_COMPOSITION carries GCS_COMPSTR, no WM_CHAR yet.
        m.compose("", "ni", 2);
        assert_eq!(draft(&m).text, "ni");
        m.click_toolbar(ControlId::Pen, &layout());
        let (_, Object::Text(label)) = m.doc.objects().next().unwrap() else {
            panic!()
        };
        assert_eq!(label.text, "ni");
    }

    #[test]
    fn ime_partial_result_then_cancel_and_undo_restore_rich_selection() {
        let mut m = quick_caption();
        let original = draft(&m);
        m.start_composition();
        m.start_composition();
        m.compose("", "ni", 2);
        m.compose("你", "🌱hao", 1);
        assert_eq!(draft(&m).caret, Some("你".len()));
        m.compose("", "🌱hao", 3);
        assert_eq!(draft(&m).text, "你🌱hao");
        assert_eq!(draft(&m).caret, Some("你🌱h".len()));
        m.compose("", "", 0);
        assert_eq!(draft(&m).text, "你");
        assert_eq!(m.compose("", "", 0), Effect::None);
        m.label_key(0x5a, true, false, false);
        assert_eq!(draft(&m), original);
        m.label_key(0x59, true, false, false);
        assert_eq!(draft(&m).text, "你");
        m.compose("好", "", 0);
        m.compose("", "", 0);
        assert_eq!(draft(&m).text, "你好");
        assert!(!m.doc.can_undo());
    }

    #[test]
    fn ime_interrupted_draft_keeps_text_without_leaking_the_caret() {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::*;
        for msg in [
            WM_KILLFOCUS,
            WM_ACTIVATE,
            WM_DISPLAYCHANGE,
            WM_INPUTLANGCHANGE,
            WM_CLOSE,
            WM_IME_SETCONTEXT,
            WM_LBUTTONDOWN,
            crate::uia::WM_UIA_ACT,
        ] {
            let mut m = quick_caption();
            m.compose("", "にほん", 2);
            assert!(m.ime_caret().is_some());
            assert_eq!(
                crate::ime::message(HWND::default(), &mut m, msg, WPARAM(0), LPARAM(0)),
                None
            );
            assert!(!m.composing());
            m.compose("", "", 0);
            let doc = m.take_drawing().unwrap();
            let (_, Object::Text(t)) = doc.objects().next().unwrap() else {
                panic!()
            };
            assert_eq!(t.text, "にほん");
            assert_eq!((t.caret, t.selection), (None, None));
        }
    }

    #[test]
    fn quick_caption_copy_and_cut_leave_the_selection_until_the_owner_answers() {
        let mut m = quick_caption();
        for key in *b"CX" {
            m.label_key(key.into(), true, false, false);
            assert_eq!(m.take_caption_copy().as_deref(), Some("one\r\n私🌱"));
            assert!(m.take_caption_copy().is_none());
            assert_eq!(draft(&m).text, "one\n私🌱");
            assert_eq!(draft(&m).selection, Some(0));
        }
    }

    #[test]
    fn a_quick_caption_cut_applies_only_to_the_unchanged_selection() {
        let cut = |m: &mut Markup| {
            m.label_key(b'X'.into(), true, false, false);
            assert!(m.take_caption_copy().is_some());
        };
        let mut m = quick_caption();
        cut(&mut m);
        m.label_key(0x25, false, true, false); // Shift+Left, a different selection.
        let changed = draft(&m);
        assert_eq!(m.caption_copied(), Effect::None);
        assert_eq!(draft(&m), changed);

        m.label_key(b'A'.into(), true, false, false);
        cut(&mut m);
        m.label_key(b'C'.into(), true, false, false);
        assert!(m.take_caption_copy().is_some());
        assert_eq!(m.caption_copied(), Effect::None);
        assert_eq!(draft(&m).text, "one\n私🌱");

        cut(&mut m);
        assert_eq!(m.caption_copied(), Effect::Redraw);
        assert!(draft(&m).text.is_empty());
        m.label_key(b'Z'.into(), true, false, false);
        assert_eq!(draft(&m).text, "one\n私🌱");
        assert_eq!(draft(&m).selection, Some(0));

        cut(&mut m);
        m.label_char(b'z'.into());
        assert_eq!(m.caption_copied(), Effect::None);
        assert_eq!(draft(&m).text, "z");
    }

    fn editor_caption() -> Markup {
        let mut m = Markup::for_editor(MONITOR, default_style(), 100, MONITOR.right);
        m.choose_tool(Tool::Text);
        let point = at(180, 260);
        m.begin_label(point, centre(point), MONITOR, false);
        m.end_label_drag();
        for unit in "one".encode_utf16() {
            m.label_char(unit);
        }
        m.label_key(0x0d, false, true, false);
        for unit in "私🌱".encode_utf16() {
            m.label_char(unit);
        }
        m.label_key(0x41, true, false, false);
        m
    }

    #[test]
    fn editor_caption_paste_replaces_the_selection_and_undo_restores_it() {
        let mut m = editor_caption();
        let selected = draft(&m);
        m.read_clipboard_text = || Some("first\r\nsecond\r🌱".into());
        m.label_key(b'V'.into(), true, false, false);
        assert_eq!(draft(&m).text, "first\nsecond\n🌱");
        m.label_key(b'Z'.into(), true, false, false);
        assert_eq!(draft(&m), selected);
    }

    #[test]
    fn editor_caption_copy_and_cut_return_before_the_clipboard_answers() {
        use crate::win_input::PendingText;

        for (key, ok) in [(b'C', true), (b'X', false), (b'X', true)] {
            let mut m = editor_caption();
            let selected = draft(&m);
            assert_eq!(
                m.label_key(key.into(), true, false, false),
                Some(Effect::None)
            );
            let Some(text) = m.take_caption_copy() else {
                panic!("{} did not queue the selection", char::from(key));
            };
            assert!(m.take_caption_copy().is_none());
            let mut answer = None;
            let mut pending = Some(PendingText::ask(
                |text, reply| {
                    assert_eq!(text, "one\r\n私🌱");
                    answer = Some(reply);
                },
                &text,
                (),
                None,
            ));
            assert!(PendingText::take(&mut pending).is_none());
            assert_eq!(draft(&m), selected);
            answer.unwrap()(ok);
            if PendingText::take(&mut pending).is_some() {
                m.caption_copied();
            }
            if key == b'X' && ok {
                assert!(draft(&m).text.is_empty());
                m.label_key(b'Z'.into(), true, false, false);
            }
            assert_eq!(draft(&m), selected);
        }
    }

    #[test]
    fn editor_caption_menu_cut_cannot_remove_later_typing_or_a_finished_caption() {
        for finish in [false, true] {
            let mut m = editor_caption();
            assert!(m.caption_menu_by_key(snip_render::ViewTransform::IDENTITY, &layout(), None));
            m.caption_command(snip_render::CaptionCommand::Cut);
            assert!(m.take_caption_copy().is_some());
            if finish {
                m.finish_label(true);
                assert_eq!(m.caption_copied(), Effect::None);
                assert!(
                    matches!(m.doc.objects().next(), Some((_, Object::Text(t))) if t.text == "one\n私🌱")
                );
            } else {
                m.label_char(b'z'.into());
                m.label_key(b'A'.into(), true, false, false);
                assert_eq!(m.caption_copied(), Effect::None);
                assert_eq!(draft(&m).text, "z");
            }
        }
    }

    #[test]
    fn annotation_formats_only_the_selected_range_and_commits_one_edit() {
        use ControlId::Format;
        use snip_render::{FormatAction::*, FormatMenu};
        let (sel, mut m) = with_tool(ControlId::AddText);
        let point = at(140, 180);
        drag(&mut m, &sel, point, point);
        for unit in "one two".encode_utf16() {
            m.label_char(unit);
        }
        for _ in 0..3 {
            m.label_key(0x25, false, true, false);
        }
        flyout_click(&mut m, &sel, Format(Open(FormatMenu::Font)));
        for unit in "sEgOe uI".encode_utf16() {
            m.label_char(unit);
        }
        assert_eq!(
            snip_render::caption_fonts()[m.format.font_index],
            "Segoe UI"
        );
        assert_eq!(m.format.font_prefix, 8);
        m.label_key(0x08, false, false, false);
        assert_eq!(m.format.font_prefix, 7);
        assert!(m.format_wheel(-120));
        assert_eq!(m.format.font_prefix, 0);
        let face = snip_render::caption_fonts()[m.format.font_index].as_str();
        for id in [
            Format(Font(m.format.font_index as u32)),
            Format(Bold),
            Format(Italic),
            Format(Underline),
            Format(Open(FormatMenu::Ink)),
            ControlId::Swatch(3),
            Format(Open(FormatMenu::Marker)),
            ControlId::Swatch(5),
            Format(Open(FormatMenu::Paragraph)),
            Format(Align(snip_draw::Alignment::Center)),
        ] {
            let at = flyout_control(&m, id);
            assert!(m.keeps_label(at, centre(at)));
            flyout_click(&mut m, &sel, id);
            assert!(m.editing_label() && !m.doc.can_undo());
        }
        flyout_click(&mut m, &sel, Format(Open(FormatMenu::Size)));
        for digit in "41".encode_utf16() {
            m.label_char(digit);
        }
        m.label_key(0x0d, false, false, false);
        assert!(m.editing_label());
        assert_eq!(m.finish_label(true), Effect::Changed);
        {
            let Object::Text(t) = m.doc.objects().next().unwrap().1 else {
                panic!()
            };
            assert_eq!(t.text, "one two");
            assert!(!t.plain && !t.style.bold && t.style.highlight.is_none());
            assert_eq!(t.alignment, snip_draw::Alignment::Center);
            assert_eq!(t.changes.len(), 1);
            let s = t.style_at(4);
            assert!(s.bold && s.italic && s.underline);
            assert_eq!((s.family, s.size), (face, 41));
            assert_eq!(s.color, PALETTE[3].color);
            assert_eq!(s.highlight, Some(PALETTE[5].color));
            assert!(t.caret.is_none() && t.selection.is_none());
        }
        assert!(m.doc.undo());
        assert!(!m.doc.can_undo());
    }

    #[test]
    fn annotation_home_and_end_stay_on_the_clicked_visual_line() {
        let (sel, mut m) = with_tool(ControlId::AddText);
        drag(&mut m, &sel, at(175, 195), at(265, 195));
        for unit in "WWWWWWWW".encode_utf16() {
            m.label_char(unit);
        }
        let t = draft(&m);
        let hit = |x, y| snip_render::caption_hit(&t, PointF { x, y }).caret;
        let y = t.rect.top + t.em() * 0.7;
        let boundary = hit(t.rect.right + 8., y);
        assert!(boundary > 0 && boundary < t.text.len());
        let inside = at(t.rect.left as i32 + 3, y as i32);
        drag(&mut m, &sel, inside, inside);
        m.label_key(0x23, false, false, false); // End
        assert_eq!(draft(&m).caret, Some(boundary));
        m.label_key(0x24, false, true, false); // Shift+Home from the trailing edge
        let line = draft(&m);
        assert_eq!((line.selection, line.caret), (Some(boundary), Some(0)));
        let second = at(inside.x, (y + t.em() * 1.4) as i32);
        drag(&mut m, &sel, second, second);
        m.label_key(0x24, false, false, false);
        assert_eq!(draft(&m).caret, Some(boundary));
        m.label_key(0x23, true, false, false); // Ctrl+End still addresses the whole box.
        assert_eq!(draft(&m).caret, Some(t.text.len()));
    }

    #[test]
    fn annotation_vertical_navigation_recovers_the_column_after_a_short_row() {
        let (sel, mut m) = with_tool(ControlId::AddText);
        let point = at(145, 165);
        drag(&mut m, &sel, point, point);
        for unit in "abcd\nx\nabcd".encode_utf16() {
            if unit == 10 {
                m.label_key(0x0d, false, true, false);
            } else {
                m.label_char(unit);
            }
        }
        m.label_key(0x25, false, false, false); // before the final d
        m.label_key(0x26, false, true, false);
        assert_eq!(draft(&m).caret, Some(6)); // end of the short row
        m.label_key(0x26, false, true, false);
        let t = draft(&m);
        assert_eq!((t.selection, t.caret), (Some(10), Some(3)));
        m.label_key(0x28, false, true, false);
        m.label_key(0x28, false, true, false);
        assert_eq!(draft(&m).caret, Some(10));
    }

    #[test]
    fn annotation_drag_cursor_stays_with_its_press_and_releases_at_pointer_up() {
        let (sel, mut m) = with_tool(ControlId::AddText);
        drag(&mut m, &sel, at(180, 195), at(360, 270));
        for unit in "one two".encode_utf16() {
            m.label_char(unit);
        }
        let t = draft(&m);
        let frame = t.edit_frame(t.handle_scale);
        let text = at(t.rect.left as i32 + 1, 214);
        let side = at(frame.b.x as i32, frame.centre().y as i32);
        let border = at(frame.a.x as i32 - 7, frame.a.y as i32 + 15);
        assert_eq!(m.label_handle(centre(border)), Some(Handle::Body));
        assert_eq!(m.label_handle(centre(text)), None);
        m.route_pointer(&sel, text, PointerKind::Down, NO);
        m.route_pointer(&sel, side, PointerKind::Move, NO);
        assert_eq!(m.held_label_cursor(), Some(LabelCursor::Text));
        m.route_pointer(&sel, side, PointerKind::Up, NO);
        assert_eq!(m.held_label_cursor(), None);
        assert_eq!(draft(&m).rect, t.rect);
        m.route_pointer(&sel, side, PointerKind::Down, NO);
        m.route_pointer(&sel, at(300, 215), PointerKind::Move, NO);
        assert_eq!(m.held_label_cursor(), Some(LabelCursor::Handle(Handle::E)));
        m.route_pointer(&sel, side, PointerKind::Up, NO);
        assert_eq!(m.held_label_cursor(), None);
    }

    #[test]
    fn annotation_double_click_selects_the_hit_word_and_drags_in_whole_words() {
        let (sel, mut m) = with_tool(ControlId::AddText);
        let point = at(140, 180);
        drag(&mut m, &sel, point, point);
        for unit in "one café three".encode_utf16() {
            m.label_char(unit);
        }
        let Object::Text(t) = m.tools.in_progress().unwrap() else {
            panic!()
        };
        // Hit the trailing half of the last letter, where a single click would
        // put the insertion point immediately before the space.
        let hit = |byte| {
            let y = ((t.rect.top + t.rect.bottom) / 2.) as i32;
            let x = (t.rect.left as i32..t.rect.right as i32)
                .find(|&x| {
                    snip_render::caption_hit(
                        t,
                        PointF {
                            x: x as f32,
                            y: y as f32,
                        },
                    )
                    .caret
                        == byte
                })
                .unwrap();
            at(x, y)
        };
        let (left, word, right) = (hit(1), hit(9), hit(12));
        let selected = |m: &Markup| {
            let Object::Text(t) = m.tools.in_progress().unwrap() else {
                panic!()
            };
            let (a, b) = (t.selection.unwrap(), t.caret.unwrap());
            t.text[a.min(b)..a.max(b)].to_owned()
        };
        drag(&mut m, &sel, word, word);
        assert_eq!(selected(&m), "");
        m.route_pointer(&sel, word, PointerKind::Down, NO);
        assert_eq!(selected(&m), "café");
        // Wobbling over the same word must not rebuild the preview.
        assert_eq!(
            m.route_pointer(&sel, at(word.x - 1, word.y), PointerKind::Move, NO),
            Route::ToTool(Effect::None)
        );
        m.route_pointer(&sel, left, PointerKind::Move, NO);
        assert_eq!(selected(&m), "one café");
        m.route_pointer(&sel, right, PointerKind::Move, NO);
        assert_eq!(selected(&m), "café three");
        m.route_pointer(&sel, word, PointerKind::Up, NO);
        assert_eq!(selected(&m), "café");
        m.label_char(u16::from(b'X'));
        let Object::Text(t) = m.tools.in_progress().unwrap() else {
            panic!()
        };
        assert_eq!(t.text, "one X three");
    }

    #[test]
    fn annotation_triple_click_selects_a_wrapped_paragraph_and_shift_click_extends_it() {
        let (sel, mut m) = with_tool(ControlId::AddText);
        drag(&mut m, &sel, at(175, 155), at(270, 155));
        let paragraph = "one two three";
        for unit in paragraph.encode_utf16() {
            m.label_char(unit);
        }
        m.label_key(0x0d, false, true, false);
        m.label_char(u16::from(b'X'));
        let t = draft(&m);
        let first = at(t.rect.left as i32 + 4, (t.rect.top + t.em() * 0.7) as i32);
        for _ in 0..3 {
            drag(&mut m, &sel, first, first);
        }
        let range = |m: &Markup| {
            let t = draft(m);
            t.text[t.selection.unwrap()..t.caret.unwrap()].to_owned()
        };
        assert_eq!(range(&m), paragraph);
        let last = at(
            t.rect.right as i32 - 2,
            (t.rect.bottom - t.em() * 0.7) as i32,
        );
        for k in [PointerKind::Down, PointerKind::Up] {
            m.route_pointer(&sel, last, k, Mods { shift: true });
        }
        assert_eq!(range(&m), t.text);
    }

    #[test]
    fn annotation_altgr_characters_do_not_trigger_control_shortcuts() {
        use snip_render::{FormatAction, FormatMenu};
        let (sel, mut m) = with_tool(ControlId::AddText);
        flyout_click(
            &mut m,
            &sel,
            ControlId::Format(FormatAction::Open(FormatMenu::Font)),
        );
        assert!(m.format_field() && !m.editing_label());
        for key in b"SCZ" {
            assert!(matches!(
                m.label_key(u16::from(*key), true, false, true),
                Some(Effect::None)
            ));
        }
        m.label_key(0x1b, false, false, false);
        let point = at(140, 180);
        drag(&mut m, &sel, point, point);
        m.label_char(u16::from(b'!'));
        // Windows reports Ctrl+Alt for AltGr. Replay the key and translated
        // character separately, as on a Polish keyboard, without switching layouts.
        for (key, ch) in [(b'A', 'ą'), (b'S', 'ś'), (b'Z', 'ż'), (b'X', 'ź')] {
            assert!(matches!(
                m.label_key(u16::from(key), true, false, true),
                Some(Effect::None)
            ));
            m.label_char(ch as u16);
        }
        assert_eq!(draft(&m).text, "!ąśżź");
    }

    #[test]
    fn annotation_navigation_and_deletion_keep_graphemes_whole() {
        let (sel, mut m) = with_tool(ControlId::AddText);
        let point = at(140, 180);
        drag(&mut m, &sel, point, point);
        for unit in "e\u{301}👩‍💻!".encode_utf16() {
            m.label_char(unit);
        }
        m.label_key(0x25, false, false, false); // Left past the punctuation.
        m.label_key(0x25, false, true, false); // Shift+Left selects the joined emoji.
        let Object::Text(t) = m.tools.in_progress().unwrap() else {
            panic!()
        };
        assert_eq!(&t.text[t.caret.unwrap()..t.selection.unwrap()], "👩‍💻");
        m.label_key(0x2e, false, false, false); // Delete the selection.
        m.label_key(0x08, false, false, false); // Backspace removes the accented letter.
        let Object::Text(t) = m.tools.in_progress().unwrap() else {
            panic!()
        };
        assert_eq!(t.text, "!");
    }

    #[test]
    fn annotation_drag_sets_width_and_word_selection_preserves_unicode() {
        let (sel, mut m) = with_tool(ControlId::AddText);
        for (start, end) in [(150, 360), (360, 150)] {
            drag(&mut m, &sel, at(start, 205), at(end, 205));
            let Object::Text(t) = m.tools.in_progress().unwrap() else {
                panic!()
            };
            assert_eq!(t.wrap, Some(210.));
            assert!((t.rect.left - 150.).abs() <= 1.);
            for unit in "one  caf\u{e9}!".encode_utf16() {
                m.label_char(unit);
            }
            // One word to the left of the punctuation, then replace only that word.
            m.label_key(0x25, true, false, false);
            m.label_key(0x25, true, true, false);
            m.label_char(u16::from(b'X'));
            m.label_key(0x24, true, false, false);
            m.label_key(0x27, true, true, false);
            m.label_char(u16::from(b'Y'));
            let Object::Text(t) = m.tools.in_progress().unwrap() else {
                panic!()
            };
            assert_eq!(t.text, "YX!");
            m.finish_label(false);
        }
    }

    fn draft(m: &Markup) -> snip_draw::TextBox {
        let Some(Object::Text(t)) = m.tools.in_progress() else {
            panic!("expected an active text box")
        };
        t.clone()
    }

    #[test]
    fn annotation_entire_edges_resize_and_corners_reflow_without_scaling() {
        let (sel, mut m) = with_tool(ControlId::AddText);
        drag(&mut m, &sel, at(160, 180), at(320, 280));
        m.label_char(u16::from(b'A'));
        let t = draft(&m);
        let f = t.edit_frame(t.handle_scale);
        for x in [f.a.x, f.b.x] {
            for y in [f.a.y, f.b.y] {
                let edge = |x: f32, y: f32| m.label_handle(PointF { x, y });
                assert_eq!(edge(x, f.a.y + 20.), Some(Handle::E));
                assert_eq!(edge(f.a.x + 20., y), Some(Handle::N));
                let dir = if (x == f.a.x) == (y == f.a.y) {
                    Handle::SE
                } else {
                    Handle::NE
                };
                assert_eq!(edge(x + 5., y - 5.), Some(dir));
            }
        }
        let start = at(f.b.x as i32 - 4, f.b.y as i32 - 4);
        drag(&mut m, &sel, start, at(start.x + 37, start.y - 17));
        let changed = draft(&m);
        assert_eq!(changed.frame().a, t.frame().a);
        assert_eq!(changed.rect.right, t.rect.right + 37.);
        assert_eq!(changed.rect.bottom, t.rect.bottom - 17.);
        assert_eq!(changed.style, t.style);
    }

    #[test]
    fn annotation_move_and_format_tips_use_the_visible_controls() {
        let (sel, mut m) = with_tool(ControlId::AddText);
        drag(&mut m, &sel, at(175, 192), at(355, 277));
        m.label_char(u16::from(b'A'));
        let t = draft(&m);
        let grab = t.edit_handles(t.handle_scale).0;
        let p = at(grab.x as i32, grab.y as i32);
        let tip = m.grip_tip_at(p, grab).unwrap();
        assert_eq!(
            m.markup_tip(tip, 100, MONITOR).unwrap().0.text,
            "Move text box"
        );
        assert!(m.grip_tip_at(p, t.frame().centre()).is_none());
        drag(&mut m, &sel, p, at(p.x + 18, p.y + 29));
        let moved = draft(&m);
        assert_eq!(moved.rect.left, t.rect.left + 18.);
        assert_eq!(moved.rect.top, t.rect.top + 29.);
        assert_eq!((moved.wrap, moved.min_height), (t.wrap, t.min_height));
        let id = ControlId::Format(snip_render::FormatAction::Outline);
        let over = m.control_tip_at(flyout_control(&m, id)).unwrap();
        assert_eq!(over, TipTarget::Format(id));
        let (tip, area) = m.markup_tip(over, 100, MONITOR).unwrap();
        assert_eq!(tip.text, "Contrasting outline");
        assert_eq!(area, m.flyout.as_ref().unwrap().rect);
        m.close_flyout();
        assert!(m.markup_tip(over, 100, MONITOR).is_none());
    }

    #[test]
    fn annotation_context_keeps_selected_text_and_esc_restores_the_strip() {
        use snip_render::CaptionCommand as Cmd;
        let (sel, mut m) = with_tool(ControlId::AddText);
        let point = at(170, 208);
        drag(&mut m, &sel, point, point);
        for unit in "one two".encode_utf16() {
            m.label_char(unit);
        }
        m.label_key(0x41, true, false, false);
        let p = at(189, 224);
        let clip = region_for_test(&sel);
        let strip = m.flyout.as_ref().unwrap().rect;
        let over_format = at(strip.left + 12, strip.top + 10);
        m.caption_context(p, centre(p), clip, &layout(), None)
            .unwrap();
        assert!(!m.flyout.as_ref().unwrap().rect.contains(over_format));
        assert_eq!(m.pinned_format().unwrap().rect, strip);
        assert!(
            m.over_controls(over_format),
            "formatting strip lost while menu is open"
        );
        assert_eq!(draft(&m).selection, Some(0));
        assert!(m.caption_menu_key(0x20));
        assert!(m.dismiss_caption_menu());
        m.label_char(0x20);
        assert!(m.pinned_format().is_none());
        assert_eq!(draft(&m).text, "one two");
        assert!(matches!(
            m.flyout.as_ref().unwrap().kind,
            FlyoutKind::Caption(_)
        ));
        assert!(m.caption_menu_by_key(snip_render::ViewTransform::IDENTITY, &layout(), None));
        assert_eq!(draft(&m).selection, Some(0));
        flyout_click(
            &mut m,
            &sel,
            ControlId::CaptionCommand(Cmd::ClearFormatting),
        );
        assert_eq!(draft(&m).text, "one two");
        m.label_key(0x42, true, false, false);
        assert!(draft(&m).style.bold);
        click(&mut m, &sel, ControlId::Undo);
        assert!(!draft(&m).style.bold);
        click(&mut m, &sel, ControlId::Redo);
        assert!(draft(&m).style.bold);
        assert!(!m.doc.can_undo());
        let end = at(236, 224);
        m.label_key(0x27, false, false, false);
        m.caption_context(end, centre(end), clip, &layout(), None)
            .unwrap();
        assert!(m.keeps_label(at(110, 110), centre(at(110, 110))));
        let before = draft(&m);
        assert!(matches!(
            drag(&mut m, &sel, over_format, over_format),
            Route::Swallowed
        ));
        assert_eq!(draft(&m), before);
        assert!(!m.caption_menu_open());
        assert_eq!(draft(&m).text, "one two");
    }

    #[test]
    fn annotation_lost_drag_clears_guides_and_fade_retains_only_geometry() {
        use std::time::Duration;
        let (sel, mut m) = with_tool(ControlId::AddText);
        drag(&mut m, &sel, at(160, 180), at(320, 280));
        m.label_char(b'A' as u16);
        let t = draft(&m);
        let b = t.edit_frame(t.handle_scale).b;
        let corner = at(b.x as i32, b.y as i32);
        m.route_pointer(&sel, corner, PointerKind::Down, NO);
        m.route_pointer(
            &sel,
            at(corner.x + 25, corner.y + 32),
            PointerKind::Move,
            NO,
        );
        assert_eq!(draft(&m).feedback, snip_draw::TextFeedback::Resizing);
        m.capture_lost();
        assert_eq!(draft(&m).feedback, snip_draw::TextFeedback::Idle);
        m.undo();
        assert_eq!(draft(&m), t);
        m.format_click(ControlId::Format(snip_render::FormatAction::Size(
            t.style.size,
        )));
        assert!(m.history_buttons().1);
        let start = std::time::Instant::now();
        let end = start + Duration::from_millis(120);
        assert!(m.step_caption(start, true).unwrap().1);
        assert!(!m.step_caption(end, true).unwrap().1);
        assert!(m.step_caption(end, true).is_none());
        m.finish_label(true);
        assert!(m.step_caption(end, true).unwrap().1);
        let (frame, _) = m.caption_frame().unwrap();
        assert_eq!(frame.rect, t.rect);
        assert!(frame.text.is_empty() && frame.changes.is_empty());
        m.step_caption(end, false);
        assert!(m.caption_frame().is_none());
    }

    /// The caption's frame fades linearly over 83 ms from what shows, both ways: ended
    /// half-way in, it fades out from there on the next frame (it stalled until a falling
    /// curve came down to it); begun again half-way out, it comes back from there (it
    /// dropped to a quarter). Frame by frame at 60 and 240 Hz.
    #[test]
    fn the_caption_frame_turns_back_from_what_shows() {
        use std::time::Duration;
        for hz in [60u64, 240] {
            let frame = Duration::from_nanos(1_000_000_000 / hz);
            let (sel, mut m) = with_tool(ControlId::AddText);
            drag(&mut m, &sel, at(160, 180), at(320, 280));
            m.label_char(b'A' as u16);
            let alpha = |m: &Markup| m.caption_frame().map_or(0.0, |(_, a)| a);
            let t0 = std::time::Instant::now();
            m.step_caption(t0, true);
            assert!(
                (alpha(&m) - 0.25).abs() < 1e-4,
                "{hz} Hz: starts at a quarter"
            );
            let mut last = alpha(&m);
            let mut n = 1;
            let turned = t0 + Duration::from_millis(20);
            while t0 + frame * n < turned {
                m.step_caption(t0 + frame * n, true);
                let a = alpha(&m);
                let want = 0.25 + (frame * n).as_secs_f32() / 0.083;
                assert!((a - want).abs() < 1e-3, "{hz} Hz in {n}: {a} not {want}");
                last = a;
                n += 1;
            }
            m.finish_label(true);
            let out = t0 + frame * n;
            m.step_caption(out, true);
            let at_turn = alpha(&m);
            let one = frame.as_secs_f32() / 0.083;
            assert!(
                at_turn <= last + one + 1e-3,
                "{hz} Hz: {last} then {at_turn}"
            );
            m.step_caption(out + frame, true);
            let next = alpha(&m);
            assert!(next < at_turn, "{hz} Hz: stalls at {at_turn} (next {next})");
            // Begun again while it fades out: from where it is, not from a quarter.
            drag(&mut m, &sel, at(350, 300), at(470, 380));
            m.label_char(b'B' as u16);
            assert!(m.draft.is_some());
            m.step_caption(out + frame, true);
            let back = alpha(&m);
            assert!((back - next).abs() < 1e-4, "{hz} Hz: {next} then {back}");
            m.step_caption(out + frame * 2, true);
            assert!(alpha(&m) > back, "{hz} Hz: comes back in");
        }
    }

    fn region_for_test(sel: &Selection) -> Rect {
        let Some(Region::Rect(r)) = sel.region() else {
            panic!()
        };
        *r
    }

    #[test]
    fn annotation_undo_tracks_words_geometry_and_redo_without_leaving_edit_mode() {
        let (sel, mut m) = with_tool(ControlId::AddText);
        let p = at(160, 198);
        drag(&mut m, &sel, p, p);
        for unit in "one two".encode_utf16() {
            m.label_key(
                (unit as u8).to_ascii_uppercase().into(),
                false,
                false,
                false,
            );
            m.label_char(unit);
        }
        let t = draft(&m);
        let b = t.edit_frame(t.handle_scale).b;
        drag(
            &mut m,
            &sel,
            at(b.x as i32, b.y as i32),
            at(b.x as i32 + 31, b.y as i32 + 18),
        );
        assert_ne!(draft(&m).rect, t.rect);
        m.label_key(0x5a, true, false, false);
        assert_eq!(draft(&m), t);
        m.label_key(0x5a, true, false, false);
        assert_eq!(draft(&m).text, "one ");
        m.label_key(0x5a, true, true, false);
        assert_eq!(draft(&m).text, "one two");
        m.label_char(b'!' as u16);
        assert!(!m.history_buttons().1);
        m.finish_label(true);
        assert!(m.doc.undo());
        assert!(m.doc.objects().next().is_none());
    }

    #[test]
    fn annotation_select_double_click_and_frame_commands_keep_layers_undoable() {
        use snip_render::CaptionCommand as Cmd;
        let (sel, mut m) = with_tool(ControlId::AddText);
        let p = at(221, 210);
        drag(&mut m, &sel, p, p);
        m.label_char(b'A' as u16);
        m.finish_label(true);
        click(&mut m, &sel, ControlId::Select);
        let body = at(234, 227);
        for _ in 0..2 {
            m.check_text_click(body, centre(body), &layout());
            drag(&mut m, &sel, body, body);
        }
        let t = draft(&m);
        let f = t.edit_frame(t.handle_scale);
        let frame = at(f.b.x as i32, f.b.y as i32);
        let clip = region_for_test(&sel);
        m.caption_context(frame, centre(frame), clip, &layout(), None)
            .unwrap();
        assert!(m.pinned_format().is_some());
        flyout_click(&mut m, &sel, ControlId::CaptionCommand(Cmd::Duplicate));
        let ids = |m: &Markup| m.doc.objects().map(|(id, _)| id).collect::<Vec<_>>();
        let before = ids(&m);
        assert_eq!(before.len(), 2);
        let overlap = at(244, 235);
        m.caption_context(overlap, centre(overlap), clip, &layout(), None)
            .unwrap();
        flyout_click(&mut m, &sel, ControlId::CaptionCommand(Cmd::Backward));
        assert_eq!(ids(&m), [before[1], before[0]]);
        m.undo();
        assert_eq!(ids(&m), before);
        m.caption_context(overlap, centre(overlap), clip, &layout(), None)
            .unwrap();
        flyout_click(&mut m, &sel, ControlId::CaptionCommand(Cmd::Delete));
        assert_eq!(ids(&m), [before[0]]);
        m.undo();
        assert_eq!(ids(&m), before);
    }

    #[test]
    fn annotation_vertical_grips_keep_the_opposite_edge_and_leave_the_text_alone() {
        let (sel, mut m) = with_tool(ControlId::AddText);
        let start = at(195, 205);
        drag(&mut m, &sel, start, start);
        for unit in "Two words".encode_utf16() {
            m.label_char(unit);
        }
        let original = draft(&m);
        let resize = |m: &mut Markup, bottom: bool, dy: i32| {
            let t = draft(m);
            let f = t.edit_frame(t.handle_scale);
            let handle = at(
                f.centre().x as i32,
                if bottom { f.b.y } else { f.a.y } as i32,
            );
            assert_eq!(m.label_handle(centre(handle)), Some(Handle::N));
            drag(m, &sel, handle, at(handle.x, handle.y + dy));
        };
        resize(&mut m, true, 40);
        let grown = draft(&m);
        assert_eq!(grown.rect.top, original.rect.top);
        assert_eq!(grown.rect.bottom, original.rect.bottom + 40.);
        resize(&mut m, false, -25);
        let tall = draft(&m);
        assert_eq!(tall.rect.top, original.rect.top - 25.);
        assert_eq!(tall.rect.bottom, grown.rect.bottom);
        assert_eq!(tall.rect.left, original.rect.left);
        assert_eq!(tall.rect.right, original.rect.right);
        assert_eq!((tall.em(), tall.wrap), (original.em(), original.wrap));
        assert_eq!(m.finish_label(true), Effect::Changed);
        drag(&mut m, &sel, start, start);
        m.label_char(u16::from(b'!'));
        assert_eq!(draft(&m).rect.bottom, tall.rect.bottom);
        resize(&mut m, true, 600);
        let limit = draft(&m);
        assert!(limit.edit_frame(limit.handle_scale).b.y < 400.);
        assert_eq!(limit.rect.top, tall.rect.top);
        resize(&mut m, true, -320);
        let small = draft(&m);
        assert_eq!(
            small.rect.bottom - small.rect.top,
            original.rect.bottom - original.rect.top
        );
    }

    #[test]
    fn annotation_drawn_upward_grows_along_its_rotated_vertical_axis() {
        let (sel, mut m) = with_tool(ControlId::AddText);
        drag(&mut m, &sel, at(340, 285), at(220, 205));
        m.label_char(u16::from(b'A'));
        let t = draft(&m);
        assert_eq!((t.wrap, t.min_height), (Some(120.), 80.));
        assert_eq!(t.frame().a, centre(at(220, 205)));
        let c = t.frame().centre();
        let handle = t.edit_handles(t.handle_scale).1;
        // Exact picture points exercise the editor path, independent of screen zoom.
        let stroke = |m: &mut Markup, a: PointF, b: PointF| {
            for (p, kind) in [
                (a, PointerKind::Down),
                (b, PointerKind::Move),
                (b, PointerKind::Up),
            ] {
                m.route_canvas(at(p.x as i32, p.y as i32), p, true, kind, NO);
            }
        };
        stroke(
            &mut m,
            handle,
            PointF {
                x: c.x + (c.y - handle.y),
                y: c.y + (handle.x - c.x),
            },
        );
        let rotated = draft(&m);
        let frame = rotated.edit_frame(rotated.handle_scale);
        let bottom = PointF {
            x: c.x - (frame.b.y - c.y),
            y: c.y,
        };
        assert_eq!(m.label_handle(bottom), Some(Handle::E));
        stroke(
            &mut m,
            bottom,
            PointF {
                x: bottom.x - 32.,
                y: bottom.y,
            },
        );
        let grown = draft(&m);
        assert!((grown.min_height - 112.).abs() < 0.01);
        assert_eq!(grown.wrap, t.wrap);
        let fixed = |t: &snip_draw::TextBox| {
            let frame = t.frame();
            snip_draw::rotate_about(
                PointF {
                    x: frame.centre().x,
                    y: frame.a.y,
                },
                frame.centre(),
                t.angle,
            )
        };
        let (a, b) = (fixed(&rotated), fixed(&grown));
        assert!((a.x - b.x).hypot(a.y - b.y) < 0.01);
        let corners = grown.edit_frame(grown.handle_scale).corners();
        let p = corners[2];
        stroke(
            &mut m,
            p,
            PointF {
                x: p.x - 16.,
                y: p.y + 24.,
            },
        );
        let wide = draft(&m);
        let fixed = wide.edit_frame(wide.handle_scale).corners()[0];
        assert!((fixed.x - corners[0].x).hypot(fixed.y - corners[0].y) < 0.01);
        assert!((wide.wrap.unwrap() - 144.).abs() < 0.01);
        assert!((wide.min_height - 128.).abs() < 0.01);
    }

    #[test]
    fn annotation_handles_wrap_scale_turn_and_reopen_from_picture_coordinates() {
        let (sel, mut m) = with_tool(ControlId::AddText);
        let start = at(150, 205);
        drag(&mut m, &sel, start, start);
        for unit in "Two words".encode_utf16() {
            m.label_char(unit);
        }
        let t = draft(&m);
        let first = at(t.rect.left as i32 + 1, t.frame().centre().y as i32);
        assert!(
            m.label_handle(centre(first)).is_none(),
            "the first letter must be selectable"
        );
        let frame = t.edit_frame(t.handle_scale);
        let side = at(frame.b.x as i32, frame.centre().y as i32);
        drag(&mut m, &sel, side, at(side.x - 38, side.y));
        let wrapped = draft(&m);
        assert!(wrapped.rect.bottom > t.rect.bottom);
        assert_eq!(wrapped.em(), t.em());
        let corner = wrapped.edit_frame(wrapped.handle_scale).b;
        let corner = at(corner.x as i32, corner.y as i32);
        let end = at(corner.x + 20, corner.y + 20);
        for (p, k) in [
            (corner, PointerKind::Down),
            (end, PointerKind::Move),
            (end, PointerKind::Up),
        ] {
            m.route_pointer(&sel, p, k, Mods { shift: true });
        }
        let larger = draft(&m);
        assert!(larger.em() > t.em());
        let handle = larger.edit_handles(larger.handle_scale).1;
        let c = larger.frame().centre();
        drag(
            &mut m,
            &sel,
            at(handle.x as i32, handle.y as i32),
            at((c.x + c.y - handle.y) as i32, (c.y + handle.x - c.x) as i32),
        );
        let turned = draft(&m);
        assert!((turned.angle - std::f32::consts::FRAC_PI_2).abs() < 0.03);
        assert_eq!(m.finish_label(true), Effect::Changed);
        let at = PointF { x: c.x, y: c.y };
        m.route_canvas(start, at, true, PointerKind::Down, NO);
        m.route_canvas(start, at, true, PointerKind::Up, NO);
        assert_eq!(draft(&m).text, "Two words");
        m.label_key(0x41, true, false, false);
        m.label_char(u16::from(b'X'));
        assert_eq!(draft(&m).text, "X");
        m.finish_label(false);
        assert_eq!(m.doc.objects().count(), 1);
    }

    #[test]
    fn handle_wins_over_tool() {
        let (sel, mut m) = with_tool(ControlId::Pen);
        assert_eq!(m.tools.tool(), Tool::Pen);
        // On the right edge: the E handle.
        let route = m.route_pointer(&sel, at(499, 250), PointerKind::Down, NO);
        assert_eq!(route, Route::ToSelection);
        assert_eq!(
            m.route_pointer(&sel, at(520, 250), PointerKind::Move, NO),
            Route::ToSelection
        );
        assert!(m.doc.objects().next().is_none());
    }

    #[test]
    fn finishing_a_drag_for_copy_keeps_the_last_shift_preview() {
        for kind in [
            ShapeKind::Rectangle,
            ShapeKind::Oval,
            ShapeKind::Line,
            ShapeKind::Arrow,
        ] {
            let mut m = Markup::for_editor(MONITOR, default_style(), 100, 1600);
            m.choose_tool(Tool::Shape(kind));
            let a = at(300, 200);
            let b = at(400, 269);
            m.route_canvas(a, centre(a), true, PointerKind::Down, NO);
            m.route_canvas(b, centre(b), true, PointerKind::Move, Mods { shift: true });
            let preview = m.tools.in_progress().unwrap().clone();
            assert_eq!(m.finish_drag(), Effect::Changed);
            m.route_canvas(b, centre(b), true, PointerKind::Up, NO);
            assert_eq!(m.selected_object(), Some(&preview), "{kind:?}");
            assert_eq!(m.undo(), Effect::Changed);
            assert!(m.doc.objects().next().is_none());
            assert_eq!(m.redo(), Effect::Changed);
            assert_eq!(m.doc.objects().next().unwrap().1, &preview);
        }
    }

    #[test]
    fn drag_keeps_its_route_outside_the_selection() {
        let (sel, mut m) = with_tool(ControlId::Pen);
        let route = m.route_pointer(&sel, at(300, 250), PointerKind::Down, NO);
        assert!(matches!(route, Route::ToTool(_)), "{route:?}");
        assert!(m.take_dirty().is_some());
        for p in [at(450, 300), at(700, 700), at(-50, 900)] {
            let route = m.route_pointer(&sel, p, PointerKind::Move, NO);
            assert!(matches!(route, Route::ToTool(_)), "{route:?} at {p:?}");
        }
        let up = m.route_pointer(&sel, at(-50, 900), PointerKind::Up, NO);
        assert_eq!(up, Route::ToTool(Effect::Changed));
        assert_eq!(m.doc.objects().count(), 1);
        // The next press inside draws again; outside, it is the selection's.
        assert_eq!(
            m.route_pointer(&sel, at(900, 900), PointerKind::Down, NO),
            Route::ToSelection
        );
    }

    #[test]
    fn open_flyout_wins_over_the_selection() {
        // A selection over the whole monitor: the toolbar sits inside it, and the flyout
        // opens over the selection.
        let sel = selected(at(0, 0), at(1599, 999));
        let mut m = markup_for(&sel);
        click(&mut m, &sel, ControlId::Pen);
        click(&mut m, &sel, ControlId::Pen);
        let f = m.flyout.clone().unwrap();
        assert_eq!(f.kind, FlyoutKind::Pen);
        let (id, _, r) = f.swatches[0];
        let p = at((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        assert_eq!(sel.handle_at(p), Some(Handle::Body));
        assert_eq!(
            m.route_pointer(&sel, p, PointerKind::Down, NO),
            Route::ToFlyout(id)
        );
        assert_eq!(
            m.route_pointer(&sel, p, PointerKind::Up, NO),
            Route::ToFlyout(id)
        );
        m.click_flyout(id, p, &layout());
        assert_eq!(m.tools.style().pen.0, PALETTE[0].color);
        assert!(m.doc.objects().next().is_none());
    }

    #[test]
    fn a_second_click_on_the_active_tool_opens_its_flyout_and_a_third_closes_it() {
        let (sel, mut m) = with_tool(ControlId::Highlighter);
        assert!(m.flyout.is_none());
        click(&mut m, &sel, ControlId::Highlighter);
        assert_eq!(
            m.flyout.as_ref().map(|f| f.kind),
            Some(FlyoutKind::Highlighter)
        );
        click(&mut m, &sel, ControlId::Highlighter);
        assert!(m.flyout.is_none());
        // Another tool closes it.
        click(&mut m, &sel, ControlId::Highlighter);
        click(&mut m, &sel, ControlId::Eraser);
        assert!(m.flyout.is_none());
        assert_eq!(m.tools.tool(), Tool::Eraser);
    }

    #[test]
    fn a_press_outside_the_flyout_closes_it_and_does_nothing_else() {
        let (sel, mut m) = with_tool(ControlId::Pen);
        click(&mut m, &sel, ControlId::Pen);
        assert!(m.flyout.is_some());
        assert_eq!(
            m.route_pointer(&sel, at(300, 200), PointerKind::Down, NO),
            Route::Swallowed
        );
        assert!(m.flyout.is_none());
        assert_eq!(
            m.route_pointer(&sel, at(310, 210), PointerKind::Move, NO),
            Route::Swallowed
        );
        m.route_pointer(&sel, at(310, 210), PointerKind::Up, NO);
        assert!(m.doc.objects().next().is_none());
    }

    #[test]
    fn the_slider_sets_the_pen_width() {
        let (sel, mut m) = with_tool(ControlId::Pen);
        click(&mut m, &sel, ControlId::Pen);
        let s = m.flyout.as_ref().unwrap().slider.unwrap();
        let y = (s.track.top + s.track.bottom) / 2;
        let p = at(s.track.right - 1, y);
        assert_eq!(
            m.route_pointer(&sel, p, PointerKind::Down, NO),
            Route::ToFlyout(ControlId::Thickness)
        );
        m.click_flyout(ControlId::Thickness, p, &layout());
        assert_eq!(m.tools.style().pen.1, s.max);
        // Dragged off the slider, it still follows.
        let left = at(s.track.left - 200, y + 300);
        assert_eq!(
            m.route_pointer(&sel, left, PointerKind::Move, NO),
            Route::ToFlyout(ControlId::Thickness)
        );
        m.slide(left.x, &layout());
        assert_eq!(m.tools.style().pen.1, s.min);
    }

    fn last_blur(m: &Markup) -> snip_draw::Blur {
        match m.doc.objects().last() {
            Some((_, Object::Blur(b))) => *b,
            other => panic!("not a blur: {other:?}"),
        }
    }

    fn flyout_control(m: &Markup, id: ControlId) -> Point {
        let r = m
            .flyout
            .as_ref()
            .unwrap()
            .controls
            .iter()
            .find(|c| c.id == id)
            .unwrap()
            .rect;
        at((r.left + r.right) / 2, (r.top + r.bottom) / 2)
    }

    fn flyout_click(m: &mut Markup, sel: &Selection, id: ControlId) -> Effect {
        let p = flyout_control(m, id);
        assert_eq!(
            m.route_pointer(sel, p, PointerKind::Down, NO),
            Route::ToFlyout(id)
        );
        assert_eq!(
            m.route_pointer(sel, p, PointerKind::Up, NO),
            Route::ToFlyout(id)
        );
        m.click_flyout(id, p, &layout())
    }

    #[test]
    fn the_blur_button_draws_a_blur() {
        let (sel, mut m) = with_tool(ControlId::Blur);
        assert_eq!(m.tools.tool(), Tool::Blur);
        assert!(m.drawing_tool());
        let up = drag(&mut m, &sel, at(150, 150), at(300, 250));
        assert_eq!(up, Route::ToTool(Effect::Changed));
        let b = last_blur(&m);
        assert_eq!(Some((b.look, b.strength)), default_style().blur.blur());
        assert!(m.take_dirty().is_some());
    }

    #[test]
    fn the_blur_flyout_restyles_the_selected_blur_as_one_step() {
        let (sel, mut m) = with_tool(ControlId::Blur);
        m.route_pointer(&sel, at(150, 150), PointerKind::Down, NO);
        m.route_pointer(&sel, at(300, 250), PointerKind::Up, NO);
        assert!(m.tools.selected().is_some());
        click(&mut m, &sel, ControlId::Blur);
        assert_eq!(m.flyout.as_ref().map(|f| f.kind), Some(FlyoutKind::Blur));
        let _ = m.take_dirty();
        // A look: the style for the next blur, and the selected one, as one step.
        assert_eq!(
            flyout_click(&mut m, &sel, ControlId::BlurLookPixelate),
            Effect::Changed
        );
        assert_eq!(m.tools.style().blur.look, BlurToolLook::Pixelate);
        assert_eq!(last_blur(&m).look, BlurLook::Pixelate);
        assert!(m.take_dirty().is_some());
        // The intensity, dragged along the slider: one step for the whole drag.
        let s = m.flyout.as_ref().unwrap().slider.unwrap();
        let y = (s.track.top + s.track.bottom) / 2;
        let p = at(s.track.left, y);
        assert_eq!(
            m.route_pointer(&sel, p, PointerKind::Down, NO),
            Route::ToFlyout(ControlId::BlurStrength)
        );
        m.click_flyout(ControlId::BlurStrength, p, &layout());
        assert_eq!(last_blur(&m).strength, 1);
        for x in [s.track.left + 20, s.track.right] {
            assert_eq!(
                m.route_pointer(&sel, at(x, y), PointerKind::Move, NO),
                Route::ToFlyout(ControlId::BlurStrength)
            );
            assert_eq!(m.slide(x, &layout()), Effect::Changed);
        }
        m.route_pointer(&sel, at(s.track.right, y), PointerKind::Up, NO);
        assert_eq!(last_blur(&m).strength, 10);
        assert_eq!(m.tools.style().blur.pixel_strength, 10);
        assert!(m.take_dirty().is_some());
        m.undo();
        assert_eq!(
            (last_blur(&m).look, last_blur(&m).strength),
            (BlurLook::Pixelate, snip_draw::BLUR_DEFAULT_STRENGTH)
        );
        m.undo();
        assert_eq!(last_blur(&m).look, BlurLook::Blur);
        m.undo();
        assert!(m.doc.objects().next().is_none());
    }

    /// Drags the open flyout's slider to `x`.
    fn slide_to(m: &mut Markup, sel: &Selection, x: i32) {
        let s = m.flyout.as_ref().unwrap().slider.unwrap();
        let p = at(x, (s.track.top + s.track.bottom) / 2);
        m.route_pointer(sel, p, PointerKind::Down, NO);
        m.click_flyout(ControlId::BlurStrength, p, &layout());
        m.route_pointer(sel, p, PointerKind::Up, NO);
    }

    fn slider_value(m: &Markup) -> Option<f32> {
        m.flyout.as_ref().unwrap().slider.map(|s| s.value)
    }

    #[test]
    fn each_blur_look_keeps_its_own_strength() {
        let (sel, mut m) = with_tool(ControlId::Blur);
        click(&mut m, &sel, ControlId::Blur);
        let six = f32::from(snip_draw::BLUR_DEFAULT_STRENGTH);
        flyout_click(&mut m, &sel, ControlId::BlurLookPixelate);
        let left = m.flyout.as_ref().unwrap().slider.unwrap().track.left;
        slide_to(&mut m, &sel, left);
        let b = m.tools.style().blur;
        assert_eq!((b.pixel_strength, b.blur_strength), (1, 6));
        // Blur shows and changes its own value.
        flyout_click(&mut m, &sel, ControlId::BlurLookBlur);
        assert_eq!(slider_value(&m), Some(six));
        let right = m.flyout.as_ref().unwrap().slider.unwrap().track.right;
        slide_to(&mut m, &sel, right);
        let b = m.tools.style().blur;
        assert_eq!((b.blur_strength, b.pixel_strength), (10, 1));
        flyout_click(&mut m, &sel, ControlId::BlurLookPixelate);
        assert_eq!(slider_value(&m), Some(1.0));
    }

    #[test]
    fn the_flyout_slider_looks_pressed_while_a_press_holds_it() {
        let (sel, mut m) = with_tool(ControlId::Blur);
        click(&mut m, &sel, ControlId::Blur);
        let state = |m: &Markup| {
            let f = m.flyout.as_ref().unwrap();
            let id = f.slider_id();
            f.controls.iter().find(|c| c.id == id).unwrap().state
        };
        let s = m.flyout.as_ref().unwrap().slider.unwrap();
        let p = at(s.track.left, (s.track.top + s.track.bottom) / 2);
        m.route_pointer(&sel, p, PointerKind::Down, NO);
        // The drag lays the flyout out again; the press still shows.
        m.click_flyout(ControlId::BlurStrength, p, &layout());
        assert_eq!(state(&m), ControlState::Pressed);
        m.route_pointer(&sel, p, PointerKind::Up, NO);
        assert_eq!(state(&m), ControlState::Hovered);
    }

    #[test]
    fn black_box_draws_a_redaction_as_one_step() {
        let (sel, mut m) = with_tool(ControlId::Blur);
        click(&mut m, &sel, ControlId::Blur);
        flyout_click(&mut m, &sel, ControlId::BlurLookBlackBox);
        assert_eq!(m.tools.style().blur.look, BlurToolLook::BlackBox);
        assert_eq!(slider_value(&m), None);
        m.close_flyout();
        let up = drag(&mut m, &sel, at(150, 150), at(300, 250));
        assert_eq!(up, Route::ToTool(Effect::Changed));
        let all: Vec<&Object> = m.doc.objects().map(|(_, o)| o).collect();
        let [Object::Redaction(r)] = all.as_slice() else {
            panic!("not one redaction: {all:?}");
        };
        assert_eq!(
            (r.rect.right - r.rect.left, r.rect.bottom - r.rect.top),
            (150.0, 100.0)
        );
        m.undo();
        assert!(m.doc.objects().next().is_none());
    }

    #[test]
    fn the_blur_flyout_leaves_other_objects_alone() {
        let (sel, mut m) = with_tool(ControlId::Shapes);
        m.route_pointer(&sel, at(150, 150), PointerKind::Down, NO);
        m.route_pointer(&sel, at(300, 250), PointerKind::Up, NO);
        click(&mut m, &sel, ControlId::Blur);
        click(&mut m, &sel, ControlId::Blur);
        assert_eq!(
            flyout_click(&mut m, &sel, ControlId::BlurLookPixelate),
            Effect::None
        );
        assert!(matches!(
            m.doc.objects().last(),
            Some((_, Object::Shape(_)))
        ));
        assert_eq!(m.tools.style().blur.look, BlurToolLook::Pixelate);
    }

    #[test]
    fn ctrl_u_chooses_the_blur_tool() {
        let sel = selected(at(100, 100), at(499, 399));
        let mut m = markup_for(&sel);
        assert_eq!(m.choose_blur(&layout()), Some(Effect::None));
        assert_eq!(m.tools.tool(), Tool::Blur);
        // Again: it stays, and opens no flyout.
        assert_eq!(m.choose_blur(&layout()), Some(Effect::None));
        assert!(m.flyout.is_none());
        assert_eq!(state_of(&m, ControlId::Blur), ControlState::Checked);
        // With no toolbar (no selection yet), the key does nothing.
        let mut none = Markup::new(MONITOR, default_style());
        assert_eq!(none.choose_blur(&layout()), None);
    }

    fn state_of(m: &Markup, id: ControlId) -> ControlState {
        m.shown_toolbar()
            .unwrap()
            .controls
            .iter()
            .find(|c| c.id == id)
            .unwrap()
            .state
    }

    #[test]
    fn ctrl_w_and_the_button_choose_select() {
        let sel = selected(at(100, 100), at(499, 399));
        let mut m = markup_for(&sel);
        // Select is the tool at the start, and its button shows it.
        assert_eq!(m.tools.tool(), Tool::Select);
        assert_eq!(state_of(&m, ControlId::Select), ControlState::Checked);
        click(&mut m, &sel, ControlId::Pen);
        assert_eq!(state_of(&m, ControlId::Select), ControlState::Normal);
        // Ctrl+W from the pen.
        assert_eq!(m.choose_select(&layout()), Some(Effect::None));
        assert_eq!(m.tools.tool(), Tool::Select);
        assert_eq!(state_of(&m, ControlId::Select), ControlState::Checked);
        assert!(m.flyout.is_none());
        // The button from the pen, and again on itself: it stays, no flyout.
        click(&mut m, &sel, ControlId::Pen);
        click(&mut m, &sel, ControlId::Select);
        assert_eq!(m.tools.tool(), Tool::Select);
        click(&mut m, &sel, ControlId::Select);
        assert!(m.flyout.is_none());
        // A press on nothing draws nothing: the inside drags the selection, as before.
        assert_eq!(
            m.route_pointer(&sel, at(300, 250), PointerKind::Down, NO),
            Route::ToSelection
        );
        m.route_pointer(&sel, at(350, 300), PointerKind::Up, NO);
        assert!(m.doc.objects().next().is_none());
        // With no toolbar (no selection yet), the key does nothing.
        let mut none = Markup::new(MONITOR, default_style());
        assert_eq!(none.choose_select(&layout()), None);
    }

    /// A rectangle from 200,200 to 300,260 drawn on the overlay, then the Select tool.
    fn rectangle_then_select(sel: &Selection) -> Markup {
        let mut m = markup_for(sel);
        click(&mut m, sel, ControlId::Shapes);
        drag(&mut m, sel, at(200, 200), at(300, 260));
        click(&mut m, sel, ControlId::Select);
        m
    }

    #[test]
    fn select_takes_hold_of_a_shape_and_turns_it_by_its_handle() {
        let sel = selected(at(100, 100), at(499, 399));
        let mut m = rectangle_then_select(&sel);
        assert!(m.tools.selected().is_some());
        // The rotation handle: 20 DIPs above the outline (4 px) at 100 %.
        let handle = at(250, 200 - 2 - 20);
        assert!(matches!(
            m.route_pointer(&sel, handle, PointerKind::Down, NO),
            Route::ToTool(_)
        ));
        m.route_pointer(&sel, at(350, 230), PointerKind::Move, NO);
        m.route_pointer(&sel, at(350, 230), PointerKind::Up, NO);
        match m.doc.objects().next() {
            Some((_, Object::Shape(s))) => {
                assert!(
                    (s.angle - std::f32::consts::FRAC_PI_2).abs() < 1e-3,
                    "{}",
                    s.angle
                )
            }
            other => panic!("{other:?}"),
        }
        // Its outline takes hold of it too (moving it), not the selection: turned, it is
        // 60 wide and 100 high.
        assert!(matches!(
            m.route_pointer(&sel, at(280, 230), PointerKind::Down, NO),
            Route::ToTool(_)
        ));
        m.route_pointer(&sel, at(280, 230), PointerKind::Up, NO);
    }

    #[test]
    fn the_rotation_handle_outside_the_selection_still_turns_the_shape() {
        // The shape's top is 10 px under the selection's: its handle stands outside.
        let sel = selected(at(100, 190), at(499, 399));
        let mut m = rectangle_then_select(&sel);
        let handle = at(250, 178);
        assert!(matches!(
            m.route_pointer(&sel, handle, PointerKind::Down, NO),
            Route::ToTool(_)
        ));
        m.route_pointer(&sel, handle, PointerKind::Up, NO);
        // Elsewhere outside, a press still goes to the selection.
        assert_eq!(
            m.route_pointer(&sel, at(600, 150), PointerKind::Down, NO),
            Route::ToSelection
        );
    }

    #[test]
    fn the_frame_area_holds_the_rotation_handle() {
        let sel = selected(at(100, 100), at(499, 399));
        let m = rectangle_then_select(&sel);
        let frame = m.frame_area().unwrap();
        // The handle's centre is at 250,178, painted 5 px round with a 2 px ring.
        assert!(frame.top <= 178 - 7, "{frame:?}");
        assert!(frame.left <= 250 - 7 && frame.right >= 250 + 7, "{frame:?}");
    }

    /// The Start bar's front slot fits the zone's size: resized to a size with another
    /// digit count while it shows, the slot glides to its new width over 250 ms, the right
    /// edge where the new place has it and every button on its final pixels from the
    /// first frame; at once without Windows' animations.
    #[test]
    fn the_start_bar_s_slot_glides_to_the_new_size() {
        let mut m = Markup::new(MONITOR, default_style());
        m.set_video(true);
        let small = Rect {
            left: 100,
            top: 100,
            right: 500,
            bottom: 400,
        };
        m.place_toolbar(&layout(), small);
        let slot = |m: &Markup| zone_slot(m.shown_toolbar().unwrap()).unwrap();
        let narrow = slot(&m);
        assert!(m.start_glide.is_none());
        let big = Rect {
            right: 1200,
            ..small
        };
        m.place_toolbar(&layout(), big);
        let mut end = Markup::new(MONITOR, default_style());
        end.set_video(true);
        end.place_toolbar(&layout(), big);
        let fitted = end.shown_toolbar().unwrap().clone();
        let wide = zone_slot(&fitted).unwrap();
        assert!(wide > narrow, "1100 is a digit more than 400");
        let t0 = Instant::now();
        let ms = std::time::Duration::from_millis;
        let cells = |b: &Bar| -> Vec<Rect> { b.controls.iter().skip(1).map(|c| c.rect).collect() };
        assert!(m.step_start_glide(t0, true));
        let first = m.shown_toolbar().unwrap().clone();
        assert_eq!(slot(&m), narrow);
        assert_eq!(first.rect.right, fitted.rect.right);
        assert_eq!(cells(&first), cells(&fitted));
        assert!(m.step_start_glide(t0 + ms(100), true));
        let mid = slot(&m);
        assert!(mid > narrow && mid < wide, "{mid}");
        assert!(!m.step_start_glide(t0 + ms(250), true));
        assert_eq!(m.shown_toolbar().unwrap().rect, fitted.rect);
        assert!(m.start_glide.is_none());
        // Without animations: there at once.
        m.place_toolbar(&layout(), small);
        assert!(!m.step_start_glide(t0, false));
        assert_eq!(slot(&m), narrow);
    }

    #[test]
    fn the_handle_follows_the_monitor_scale() {
        let sel = selected(at(100, 100), at(499, 399));
        let mut m = rectangle_then_select(&sel);
        assert_eq!(m.tools.handle_scale(), 1.0);
        let scaled = Layout::new(vec![Monitor {
            id: MonitorId(1),
            bounds: MONITOR,
            scale_percent: 150,
            hdr: false,
        }])
        .unwrap();
        if let Some(Region::Rect(r)) = sel.region() {
            m.place_toolbar(&scaled, *r);
        }
        assert_eq!(m.tools.handle_scale(), 1.5);
    }

    #[test]
    fn undo_and_redo_buttons_follow_the_history() {
        let sel = selected(at(100, 100), at(499, 399));
        let mut m = markup_for(&sel);
        assert_eq!(state_of(&m, ControlId::Undo), ControlState::Disabled);
        click(&mut m, &sel, ControlId::Pen);
        m.route_pointer(&sel, at(200, 200), PointerKind::Down, NO);
        m.route_pointer(&sel, at(300, 250), PointerKind::Up, NO);
        m.refresh_toolbar();
        assert_ne!(state_of(&m, ControlId::Undo), ControlState::Disabled);
        click(&mut m, &sel, ControlId::Undo);
        assert!(m.doc.objects().next().is_none());
        assert_ne!(state_of(&m, ControlId::Redo), ControlState::Disabled);
        // Undo marks where the drawing was, not the whole desktop.
        let dirty = m.take_dirty().unwrap();
        let drawn = Rect {
            left: 200,
            top: 200,
            right: 300,
            bottom: 250,
        };
        assert_eq!(dirty.intersect(&drawn), Some(drawn));
        assert!(dirty.width() < 200 && dirty.height() < 150, "{dirty:?}");
    }

    #[test]
    fn delete_removes_the_selected_shape() {
        let (sel, mut m) = with_tool(ControlId::Shapes);
        drag(&mut m, &sel, at(200, 200), at(300, 300));
        assert!(m.tools.selected().is_some());
        assert!(m.delete_selected());
        assert!(m.doc.objects().next().is_none());
        assert!(!m.delete_selected());
    }

    #[test]
    fn a_confirmed_capture_takes_the_drawing_and_its_undo_history() {
        let (sel, mut m) = with_tool(ControlId::Pen);
        drag(&mut m, &sel, at(200, 200), at(300, 200));
        let canvas = m.doc.canvas();
        let mut drawing = m.take_drawing().unwrap();
        assert_eq!(drawing.objects().count(), 1);
        assert!(drawing.undo());
        assert!(drawing.objects().next().is_none());
        assert_eq!(m.doc.canvas(), canvas);
        assert!(!m.has_drawing());
        assert!(!m.doc.can_undo());
    }

    #[test]
    fn starting_over_keeps_the_old_drawing_and_history_for_a_restore() {
        let (sel, mut m) = with_tool(ControlId::Pen);
        drag(&mut m, &sel, at(200, 200), at(300, 200));
        drag(&mut m, &sel, at(200, 300), at(300, 300));
        assert!(m.has_drawing());
        let before = m.revision();
        let old = m.start_over();
        // Nothing drawn, no history, no toolbar; the pen stays chosen.
        assert!(!m.has_drawing());
        assert!(!m.doc.can_undo());
        assert!(m.toolbar.is_none());
        assert_eq!(m.tools.tool(), Tool::Pen);
        assert!(m.revision() > before);
        assert_eq!(m.take_dirty(), Some(MONITOR));
        m.restore(old);
        assert_eq!(m.doc.objects().count(), 2);
        assert!(m.toolbar.is_some());
        // The whole history came back: two undos empty it.
        m.undo();
        m.undo();
        assert!(!m.has_drawing());
        assert_eq!(m.take_dirty(), Some(MONITOR));
    }

    #[test]
    fn annotation_editor_scan_expansion_keeps_each_button_reachable() {
        for width in [740, 848, 888] {
            let mut m = Markup::for_editor(MONITOR, default_style(), 100, width);
            m.set_text_tools(TextTools::Off);
            for scan in [false, true, false] {
                m.set_scan_text(scan);
                let row = m.shown_toolbar().unwrap();
                for c in &row.controls {
                    if c.state != ControlState::Disabled {
                        assert_eq!(row.hit(button(&m, c.id)), Some(c.id), "{width} {scan}");
                    }
                }
                assert!(
                    row.controls
                        .windows(2)
                        .all(|pair| pair[0].rect.right <= pair[1].rect.left)
                );
            }
        }
    }

    #[test]
    fn annotation_actions_fit_a_narrow_monitor_even_after_scan_expands() {
        let bounds = Rect {
            left: -1280,
            top: 0,
            right: 0,
            bottom: 960,
        };
        let layout = Layout::new(vec![Monitor {
            id: MonitorId(1),
            bounds,
            scale_percent: 200,
            hdr: false,
        }])
        .unwrap();
        let mut m = Markup::new(bounds, default_style());
        m.set_text_tools(TextTools::Off);
        m.set_record_action(RecordAction::Available);
        m.place_toolbar(
            &layout,
            Rect {
                left: -540,
                top: 230,
                right: -5,
                bottom: 500,
            },
        );
        for scan in [false, true, false] {
            m.set_scan_text(scan);
            let b = m.shown_toolbar().unwrap();
            assert!(b.rect.left >= bounds.left && b.rect.right <= bounds.right);
            for c in &b.controls {
                assert!(bounds.contains(button(&m, c.id)));
            }
        }
    }

    #[test]
    fn a_toolbar_inside_the_selection_stays_centred_when_scan_text_widens_it() {
        // Re-placed from its new width; outside it keeps its left.
        let bar = |m: &Markup| m.shown_toolbar().unwrap().rect;
        let mut m = Markup::new(MONITOR, default_style());
        m.set_text_tools(TextTools::Off);
        m.place_toolbar(&layout(), MONITOR);
        let at_rest = bar(&m);
        m.set_scan_text(true);
        let wide = bar(&m);
        assert!(wide.width() > at_rest.width(), "{at_rest:?} {wide:?}");
        assert!((wide.left + wide.right - 1600).abs() <= 1, "{wide:?}");
        assert_eq!(wide.top, at_rest.top);
        let mut m = Markup::new(MONITOR, default_style());
        m.set_text_tools(TextTools::Off);
        let outside = Rect {
            left: 600,
            top: 100,
            right: 1000,
            bottom: 500,
        };
        m.place_toolbar(&layout(), outside);
        let at_rest = bar(&m);
        m.set_scan_text(true);
        assert_eq!(bar(&m).left, at_rest.left);
        assert_eq!(bar(&m).top, at_rest.top);
    }

    #[test]
    fn drawing_survives_a_selection_resize() {
        // A dot at (300,300); the selection shrinks to 250,250..350,350;
        // the copy has the dot at (50,50).
        let mut sel = selected(at(100, 100), at(499, 499));
        let mut m = markup_for(&sel);
        click(&mut m, &sel, ControlId::Pen);
        m.route_pointer(&sel, at(300, 300), PointerKind::Down, NO);
        m.route_pointer(&sel, at(300, 300), PointerKind::Up, NO);
        assert_eq!(m.doc.objects().count(), 1);
        for (from, to) in [(at(100, 100), at(250, 250)), (at(499, 499), at(349, 349))] {
            assert_eq!(
                m.route_pointer(&sel, from, PointerKind::Down, NO),
                Route::ToSelection
            );
            sel.on_pointer(Pointer::Down(from));
            sel.on_pointer(Pointer::Move(to));
            sel.on_pointer(Pointer::Up(to));
            m.route_pointer(&sel, to, PointerKind::Up, NO);
        }
        let region = sel.region().cloned().unwrap();
        let r = match &region {
            Region::Rect(r) => *r,
            Region::Path(p) => p.bounds(),
        };
        assert_eq!(
            r,
            Rect {
                left: 250,
                top: 250,
                right: 350,
                bottom: 350
            }
        );
        let mut base = Bitmap::new(r.size());
        base.bgra.fill(0xff);
        let renderer = Renderer::new(Backend::Software).unwrap();
        let doc = m.take_drawing().unwrap();
        let flat = flatten(&renderer, &base, &doc, at(r.left, r.top), &region).unwrap();
        let pen = default_style().pen.0;
        assert_eq!(flat.pixel(50, 50), Some([pen.b, pen.g, pen.r, 0xff]));
        assert_eq!(flat.pixel(10, 10), Some([0xff; 4]));
    }

    #[test]
    fn choose_blur_and_select_ignore_video_mode_and_exit_scan_text() {
        let sel = selected(at(100, 100), at(499, 399));
        let lay = layout();
        let mut m = markup_for(&sel);
        m.set_text_tools(TextTools::Off);

        // Video side has no drawing tools: shortcuts must not switch tools.
        m.set_video(true);
        assert!(m.choose_blur(&lay).is_none());
        assert!(m.choose_select(&lay).is_none());

        // Back on Snip side: choosing Blur or Select while Scan text is on must leave Scan
        // text even if that tool was already active before Scan text opened.
        m.set_video(false);
        assert!(m.choose_blur(&lay).is_some());
        assert_eq!(m.tools.tool(), Tool::Blur);
        m.set_scan_text(true);
        assert!(m.scan_text_on());
        assert!(m.choose_blur(&lay).is_some());
        assert!(!m.scan_text_on());
        assert_eq!(m.tools.tool(), Tool::Blur);

        assert!(m.choose_select(&lay).is_some());
        assert_eq!(m.tools.tool(), Tool::Select);
        m.set_scan_text(true);
        assert!(m.scan_text_on());
        assert!(m.choose_select(&lay).is_some());
        assert!(!m.scan_text_on());
        assert_eq!(m.tools.tool(), Tool::Select);
    }

    #[test]
    fn click_toolbar_and_shortcuts_propagate_label_commit_effect() {
        let sel = selected(at(100, 100), at(499, 399));
        let lay = layout();
        let type_draft = |m: &mut Markup| {
            m.click_toolbar(ControlId::AddText, &lay);
            m.route_pointer(&sel, at(220, 220), PointerKind::Down, NO);
            m.route_pointer(&sel, at(220, 220), PointerKind::Up, NO);
            for unit in "hello".encode_utf16() {
                m.label_char(unit);
            }
            assert!(m.editing_label());
        };

        // Switching to Pen while editing a modified caption must report Effect::Changed.
        let mut m = markup_for(&sel);
        type_draft(&mut m);
        assert_eq!(
            m.click_toolbar(ControlId::Pen, &lay),
            Some(Effect::Changed),
            "click_toolbar(Pen) dropped Effect::Changed from finish_label(true)"
        );
        assert_eq!(m.doc.objects().count(), 1);

        // Ctrl+U (choose_blur) and Ctrl+W (choose_select) must also report Effect::Changed.
        let mut m = markup_for(&sel);
        type_draft(&mut m);
        assert_eq!(
            m.choose_blur(&lay),
            Some(Effect::Changed),
            "choose_blur dropped Effect::Changed from finish_label(true)"
        );
        assert_eq!(m.doc.objects().count(), 1);

        let mut m = markup_for(&sel);
        type_draft(&mut m);
        assert_eq!(
            m.choose_select(&lay),
            Some(Effect::Changed),
            "choose_select dropped Effect::Changed from finish_label(true)"
        );
        assert_eq!(m.doc.objects().count(), 1);

        // Opening RedactOptions while editing a caption must commit it and report Changed.
        let mut m = markup_for(&sel);
        m.set_text_tools(TextTools::Off);
        type_draft(&mut m);
        assert_eq!(
            m.click_toolbar(ControlId::RedactOptions, &lay),
            Some(Effect::Changed),
            "click_toolbar(RedactOptions) dropped Effect::Changed from finish_label(true)"
        );
        assert_eq!(m.doc.objects().count(), 1);
    }

    #[test]
    fn a_new_box_repaints_the_blur_that_reads_it_even_on_redo() {
        let (sel, mut m) = with_tool(ControlId::Blur);
        click(&mut m, &sel, ControlId::Blur);
        flyout_click(&mut m, &sel, ControlId::BlurLookBlackBox);
        m.close_flyout();
        let area = Rect {
            left: 301,
            top: 150,
            right: 460,
            bottom: 250,
        };
        m.doc.add(Object::Blur(snip_draw::Blur {
            rect: area.into(),
            look: snip_draw::BlurLook::Blur,
            strength: 5,
        }));
        drop(m.take_dirty_parts());
        assert_eq!(
            drag(&mut m, &sel, at(150, 150), at(300, 250)),
            Route::ToTool(Effect::Changed)
        );
        let check = |m: &mut Markup| {
            assert!(
                m.take_dirty_parts()
                    .any(|d| d.intersect(&area) == Some(area))
            )
        };
        check(&mut m);
        m.undo();
        check(&mut m);
        m.redo();
        check(&mut m);
    }
}
