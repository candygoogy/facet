//! The tools: pointer input in, objects and undo steps out.

use snip_geometry::{PointF, RectF};

use crate::arrow::constrain;
use crate::document::Document;
use crate::hit::{bounds, covered_reach, hit_test, ink_area, upright};
use crate::object::{
    Blur, BlurLook, Color, INK_CHUNK, Object, ObjectId, Redaction, Shape, ShapeKind, Stroke,
    TextBox,
};
use crate::rotate::{ROTATION_HANDLE_REACH_DIP, rotate_about, rotated_by_drag, rotation_handle};

/// The active tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    /// Ballpoint pen.
    Pen,
    /// Highlighter.
    Highlighter,
    /// Removes the object under the pointer.
    Eraser,
    /// Draws the shape; a press on an existing shape selects it instead.
    Shape(ShapeKind),
    /// Selects and moves objects other than ink. Shapes and blurs can also be resized.
    Select,
    /// Text placement and editing are handled by the owner.
    Text,
    /// Draws a blurred or pixelated rectangle; a press on an existing one selects it
    /// instead, as the Shapes tool does with shapes.
    Blur,
    /// The editor's crop; the editor handles its input.
    Crop,
    /// The colour picker; its owner handles its input.
    ColorPicker,
}

/// Colours and widths of the drawing tools.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    /// Pen colour and width.
    pub pen: (Color, f32),
    /// Highlighter colour (with its see-through alpha) and width.
    pub highlighter: (Color, f32),
    /// Shape outline colour and width.
    pub shape_outline: (Color, f32),
    /// Shape fill; `None` is transparent.
    pub shape_fill: Option<Color>,
    /// What the Blur tool draws, with a strength per look.
    pub blur: BlurStyle,
}

/// What the Blur tool draws: a blur or a pixelation ([`Object::Blur`]),
/// or a solid black box ([`Object::Redaction`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlurToolLook {
    /// A Gaussian blur.
    #[default]
    Blur,
    /// Blocks of one colour each.
    Pixelate,
    /// Solid black, which has no strength.
    BlackBox,
}

impl BlurToolLook {
    /// The look of the blur this draws; `None` for a black box.
    pub fn blur_look(self) -> Option<BlurLook> {
        match self {
            BlurToolLook::Blur => Some(BlurLook::Blur),
            BlurToolLook::Pixelate => Some(BlurLook::Pixelate),
            BlurToolLook::BlackBox => None,
        }
    }
}

/// The Blur tool's look, and the strength (1 to 10) of each look that has one: the blur
/// and the pixelation keep their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct BlurStyle {
    /// The look the next drag draws.
    pub look: BlurToolLook,
    /// The blur's strength.
    pub blur_strength: u8,
    /// The pixelation's strength.
    pub pixel_strength: u8,
}

impl BlurStyle {
    /// The strength of `look`.
    pub fn strength_of(&self, look: BlurLook) -> u8 {
        match look {
            BlurLook::Blur => self.blur_strength,
            BlurLook::Pixelate => self.pixel_strength,
        }
    }

    /// The current look's strength; `None` for a black box.
    pub fn strength(&self) -> Option<u8> {
        self.look.blur_look().map(|l| self.strength_of(l))
    }

    /// Sets the current look's strength; a black box has none to set.
    pub fn set_strength(&mut self, strength: u8) {
        match self.look {
            BlurToolLook::Blur => self.blur_strength = strength,
            BlurToolLook::Pixelate => self.pixel_strength = strength,
            BlurToolLook::BlackBox => {}
        }
    }

    /// The look and strength a blur drawn now takes; `None` for a black box.
    pub fn blur(&self) -> Option<(BlurLook, u8)> {
        self.look.blur_look().map(|l| (l, self.strength_of(l)))
    }
}

impl Default for Style {
    fn default() -> Style {
        Style {
            pen: (Color::default(), 0.0),
            highlighter: (Color::default(), 0.0),
            shape_outline: (Color::default(), 0.0),
            shape_fill: None,
            blur: BlurStyle::default(),
        }
    }
}

/// Pointer input in picture pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Input {
    /// The button went down.
    Down(PointF),
    /// The pointer moved (with or without the button).
    Move(PointF),
    /// The button came up.
    Up(PointF),
    /// The action was cut short (mouse capture lost, Esc): drop what is in progress.
    Cancel,
}

/// Modifier keys during the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    /// Shift: straight strokes, squares, circles, 45° lines.
    pub shift: bool,
}

/// A key's change to the selection (Snipping Tool's "Shape keyboard: move,
/// rotate, resize"), in picture pixels and degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KeyEdit {
    /// The arrows move the whole object.
    Move {
        /// Rightwards.
        dx: f32,
        /// Downwards.
        dy: f32,
    },
    /// Alt and the arrows: a shape turns about its centre, clockwise for a positive angle.
    Rotate {
        /// The turn, in degrees.
        degrees: f32,
    },
    /// Shift and the arrows: a shape's or blur's width and height change along its own
    /// sides, its left and top edges (a line's left and top end) staying where they are,
    /// never below [`MIN_SHAPE_DRAG`].
    Resize {
        /// The change of width.
        dw: f32,
        /// The change of height.
        dh: f32,
    },
}

/// What an input did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Nothing to show.
    None,
    /// Something on screen changed (a stroke in progress, a selection), not the document.
    Redraw,
    /// The document has a new undo step (or one was undone or redone).
    Changed,
}

/// Picture pixels the pointer must move before the pen adds a point.
pub const MIN_POINT_DISTANCE: f32 = 1.0;

/// How far from an object, in picture pixels, a press still lands on it.
pub const HIT_TOLERANCE: f32 = 4.0;

/// The smallest shape the Shapes tool adds, in picture pixels of drag.
pub const MIN_SHAPE_DRAG: f32 = 3.0;

/// The tools' state between inputs.
#[derive(Debug, Clone)]
pub struct ToolState {
    tool: Tool,
    style: Style,
    active: Option<Active>,
    selected: Option<ObjectId>,
    /// What the selected object is: which tools keep it selected.
    selected_kind: Picked,
    /// A few rectangles, not their union: a shape moved far is repainted where it was
    /// and where it is, not across the space between.
    changed: Vec<RectF>,
    /// Picture pixels to a DIP where the drawing shows, which places the rotation handle.
    px_per_dip: f32,
    /// The object the last input changed by a key ([`ToolState::key_edit`]): a key held
    /// on it adds to that undo step. Any other input ends it.
    key_run: Option<ObjectId>,
}

/// A pointer gesture or text edit in progress.
#[derive(Debug, Clone)]
enum Active {
    /// Ink being drawn; `object` is always a stroke.
    Ink { object: Object, start: PointF },
    /// A new shape or blur being dragged out from `anchor`.
    NewShape { object: Object, anchor: PointF },
    /// A document object being moved or resized; `object` is its new version.
    /// `reach` is every area marked changed since the press.
    Edit {
        id: ObjectId,
        original: Object,
        grab: PointF,
        handle: Grab,
        object: Object,
        reach: RectF,
    },
    /// Text being typed. A new annotation has no document id yet.
    Text {
        id: Option<ObjectId>,
        object: Object,
        /// Damage on cancel includes the hidden original. Pointer moves only
        /// need the previous and current frame, including dependent blurs.
        original: Option<RectF>,
        reach: RectF,
    },
    /// The eraser held down.
    Erasing,
    /// The rest of a drag that was cancelled: nothing happens until the button comes up.
    Ignored,
}

/// What a press of the Shapes, Blur or Select tool takes hold of, and draws on nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Boxes {
    /// Shapes; draws this one.
    Shape(ShapeKind),
    /// Blurs; draws one, or a black box ([`BlurToolLook::BlackBox`]).
    Blur,
    /// All movable objects. Draws nothing.
    Any,
}

impl Boxes {
    fn takes(self, o: &Object) -> bool {
        matches!(
            (self, o),
            (Boxes::Shape(_) | Boxes::Any, Object::Shape(_))
                | (Boxes::Blur | Boxes::Any, Object::Blur(_))
                | (Boxes::Any, Object::Redaction(_) | Object::Text(_))
        )
    }
}

/// What kind of object is selected: the Shapes tool keeps a shape selected, the Blur tool
/// a blur, only Select a redaction or text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Picked {
    Shape,
    Blur,
    SelectOnly,
}

impl Picked {
    fn of(o: &Object) -> Picked {
        match o {
            Object::Blur(_) => Picked::Blur,
            Object::Redaction(_) | Object::Text(_) => Picked::SelectOnly,
            _ => Picked::Shape,
        }
    }
}

/// Which part of a shape a press took hold of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grab {
    /// The whole shape moves.
    Body,
    /// One corner (a line's end) moves: its x is `a.x` or `b.x`, its y `a.y` or `b.y`
    /// (before a rectangle or oval is turned).
    Corner { x_from_a: bool, y_from_a: bool },
    /// The rotation handle: the shape turns.
    Rotate,
}

impl ToolState {
    /// No tool in use yet ([`Tool::Select`]), with `style`.
    pub fn new(style: Style) -> ToolState {
        ToolState {
            tool: Tool::Select,
            style,
            active: None,
            selected: None,
            selected_kind: Picked::Shape,
            changed: Vec::new(),
            px_per_dip: 1.0,
            key_run: None,
        }
    }

    /// Sets how many picture pixels make a DIP where the drawing shows (the monitor's
    /// scale, the editor's zoom): the rotation handle stands a fixed number of DIPs off
    /// its shape ([`crate::rotation_handle`]). 1.0 until set; ignored unless above 0.
    pub fn set_handle_scale(&mut self, picture_px_per_dip: f32) {
        if picture_px_per_dip > 0.0 && picture_px_per_dip.is_finite() {
            self.px_per_dip = picture_px_per_dip;
        }
    }

    /// Picture pixels to a DIP ([`ToolState::set_handle_scale`]).
    pub fn handle_scale(&self) -> f32 {
        debug_assert!(self.px_per_dip > 0.0 && self.px_per_dip.is_finite());
        self.px_per_dip
    }

    /// Whether a press at `p` takes hold of something with the active tool: a handle of
    /// the selection, or an object the tool moves.
    /// Drawing tools take hold of nothing.
    pub fn grabs(&self, doc: &Document, p: PointF) -> bool {
        self.boxes()
            .is_some_and(|boxes| self.grab(doc, p, boxes).is_some())
    }

    /// Whether a press at `p` lands on a handle of the selected shape or blur (a corner,
    /// an end, the rotation handle) that the active tool can drag.
    pub fn on_handle(&self, doc: &Document, p: PointF) -> bool {
        self.boxes()
            .and_then(|boxes| self.grab(doc, p, boxes))
            .is_some_and(|(_, _, g)| g != Grab::Body)
    }

    /// What a press of the active tool takes hold of; `None` for the drawing tools.
    fn boxes(&self) -> Option<Boxes> {
        match self.tool {
            Tool::Shape(kind) => Some(Boxes::Shape(kind)),
            Tool::Blur => Some(Boxes::Blur),
            Tool::Select => Some(Boxes::Any),
            _ => None,
        }
    }

    /// The active tool.
    pub fn tool(&self) -> Tool {
        self.tool
    }

    /// Switches tool, cancelling anything in progress. An object stays selected only
    /// for a tool that can move it.
    pub fn set_tool(&mut self, t: Tool) -> Effect {
        self.tool = t;
        self.key_run = None;
        let mut effect = self.cancel();
        let keeps = match t {
            Tool::Select => true,
            Tool::Shape(_) => self.selected_kind == Picked::Shape,
            Tool::Blur => self.selected_kind == Picked::Blur,
            _ => false,
        };
        if !keeps && self.selected.take().is_some() {
            effect = Effect::Redraw;
        }
        effect
    }

    /// The colours and widths.
    pub fn style(&self) -> &Style {
        &self.style
    }

    /// Changes the colours and widths for what is drawn next.
    pub fn set_style(&mut self, s: Style) {
        self.style = s;
    }

    /// Feeds one input to the active tool.
    pub fn on_input(&mut self, doc: &mut Document, input: Input, mods: Mods) -> Effect {
        self.key_run = None;
        let effect = match (input, &self.active) {
            (Input::Cancel, _) => self.cancel_all(),
            (Input::Up(_), Some(Active::Ignored)) => {
                self.active = None;
                Effect::None
            }
            (_, Some(Active::Ignored)) => Effect::None,
            _ => match self.tool {
                Tool::Pen | Tool::Highlighter => self.ink(doc, input, mods),
                Tool::Shape(kind) => self.shapes(doc, input, mods, Boxes::Shape(kind)),
                Tool::Blur => self.shapes(doc, input, mods, Boxes::Blur),
                Tool::Select => self.shapes(doc, input, mods, Boxes::Any),
                Tool::Eraser => self.erase(doc, input),
                Tool::Crop | Tool::ColorPicker | Tool::Text => Effect::None,
            },
        };
        self.tidy(doc);
        effect
    }

    /// Shows a text draft in place of `id`, or as a new annotation if `id` is absent.
    /// Repaint through covering blurs whenever a label changes underneath.
    pub fn preview_text(&mut self, doc: &Document, id: Option<ObjectId>, text: TextBox) {
        let area = text.edit_bounds();
        let object = Object::Text(text);
        let area = id.map_or(area, |id| covered_reach(doc, id, area));
        if let Some(Active::Text {
            id: current,
            object: draft,
            reach,
            ..
        }) = &mut self.active
            && *current == id
        {
            *draft = object;
            let previous = std::mem::replace(reach, area);
            self.mark(previous);
            if previous != area {
                self.mark(area);
            }
        } else {
            self.cancel_all();
            self.key_run = None;
            self.selected = None;
            self.active = Some(Active::Text {
                id,
                original: id.map(|_| area),
                object,
                reach: area,
            });
            self.mark(area);
        }
    }

    /// Removes the text draft without touching the document or any pointer gesture.
    pub fn end_text_preview(&mut self) {
        if matches!(self.active, Some(Active::Text { .. })) {
            self.cancel();
        }
    }

    /// What is being drawn or moved, painted on top; not yet in the document.
    pub fn in_progress(&self) -> Option<&Object> {
        match &self.active {
            Some(Active::Ink { object, .. })
            | Some(Active::Text { object, .. })
            | Some(Active::NewShape { object, .. })
            | Some(Active::Edit { object, .. }) => Some(object),
            _ => None,
        }
    }

    /// The document object being edited, which painting skips while
    /// [`ToolState::in_progress`] shows its new version.
    pub fn hidden(&self) -> Option<ObjectId> {
        match &self.active {
            Some(Active::Edit { id, .. }) => Some(*id),
            Some(Active::Text { id, .. }) => *id,
            _ => None,
        }
    }

    /// The selected object, which shows a frame and any applicable handles.
    pub fn selected(&self) -> Option<ObjectId> {
        self.selected
    }

    /// Lets go of the selected object.
    pub fn deselect(&mut self) {
        self.selected = None;
        self.key_run = None;
    }

    /// Cancels an action in progress, or else undoes the document's last step.
    pub fn undo(&mut self, doc: &mut Document) -> Effect {
        self.history_step(doc, Document::undo_onto)
    }

    /// Cancels an action in progress, or else redoes the document's last undone step.
    pub fn redo(&mut self, doc: &mut Document) -> Effect {
        self.history_step(doc, Document::redo_onto)
    }

    /// Picture pixels touched since the last call, for partial presents. `None` if none.
    pub fn changed_area(&mut self) -> Option<RectF> {
        self.changed_areas().reduce(|a, b| a.union(&b))
    }

    /// [`ToolState::changed_area`] as up to [`CHANGED_PARTS`] rectangles that cover it.
    /// Drain them so the next pointer move can reuse their storage.
    pub fn changed_areas(&mut self) -> std::vec::Drain<'_, RectF> {
        self.changed.drain(..)
    }

    fn history_step(
        &mut self,
        doc: &mut Document,
        step: fn(&mut Document, &mut dyn FnMut(RectF)) -> bool,
    ) -> Effect {
        self.key_run = None;
        let effect = match self.active {
            Some(Active::Ignored) | None => {
                if step(doc, &mut |area| self.mark(area)) {
                    Effect::Changed
                } else {
                    Effect::None
                }
            }
            Some(_) => self.cancel(),
        };
        self.tidy(doc);
        effect
    }

    /// Changes the selected object by a key ([`KeyEdit`]), as one undo
    /// step; `repeat` (Windows' repeat of a key held down) adds to the step the last key
    /// made on it instead. Nothing happens without a selection, while the button is held,
    /// or when the edit does not apply (text and black boxes only move).
    pub fn key_edit(&mut self, doc: &mut Document, edit: KeyEdit, repeat: bool) -> Effect {
        if self.active.is_some() {
            return Effect::None;
        }
        let Some(id) = self.selected else {
            return Effect::None;
        };
        let Some(old) = doc.get(id) else {
            return Effect::None;
        };
        let Some(new) = key_edited(old, edit).filter(|n| n != old) else {
            return Effect::None;
        };
        let (was, is) = (bounds(old), bounds(&new));
        let both = was.union(&is);
        // What is behind a blur shows through it.
        let area = covered_reach(doc, id, both);
        let joins = repeat && self.key_run == Some(id);
        let done = if joins {
            doc.replace_again(id, new)
        } else {
            doc.replace(id, new)
        };
        if !done {
            return Effect::None;
        }
        self.key_run = Some(id);
        if area == both {
            self.mark(was);
            self.mark(is);
        } else {
            self.mark(area);
        }
        Effect::Changed
    }

    /// Drops the current edit. For a held button, ignore the rest of its drag.
    fn cancel(&mut self) -> Effect {
        match self.active.take() {
            None => Effect::None,
            Some(Active::Ignored) => {
                self.active = Some(Active::Ignored);
                Effect::None
            }
            Some(Active::Erasing) => {
                self.active = Some(Active::Ignored);
                Effect::None
            }
            Some(other) => {
                self.mark_active(&other);
                if !matches!(other, Active::Text { .. }) {
                    self.active = Some(Active::Ignored);
                }
                Effect::Redraw
            }
        }
    }

    /// Drops what the held button was doing, button and all.
    fn cancel_all(&mut self) -> Effect {
        let effect = self.cancel();
        self.active = None;
        effect
    }

    fn ink(&mut self, doc: &mut Document, input: Input, mods: Mods) -> Effect {
        let highlighter = self.tool == Tool::Highlighter;
        let (color, width) = if highlighter {
            self.style.highlighter
        } else {
            self.style.pen
        };
        let p = match input {
            Input::Down(p) => {
                debug_assert!(
                    width > 0.0 && width.is_finite(),
                    "ink stroke width must be positive and finite"
                );
                debug_assert!(color.a > 0, "ink stroke opacity must be positive");
                self.selected = None;
                let object = Object::Stroke(Stroke {
                    points: vec![p].into(),
                    color,
                    width,
                    highlighter,
                });
                self.mark(segment_area(p, p, width));
                self.active = Some(Active::Ink { object, start: p });
                return Effect::Redraw;
            }
            Input::Move(p) | Input::Up(p) => p,
            Input::Cancel => return Effect::None,
        };
        let up = matches!(input, Input::Up(_));
        let Some(Active::Ink { object, start }) = &mut self.active else {
            return Effect::None;
        };
        // The freehand points a Shift replaces can lie anywhere: all of them are repainted.
        let old = mods.shift.then(|| bounds(object));
        let Object::Stroke(s) = object else {
            return Effect::None;
        };
        let mut area = None;
        if let Some(old) = old {
            // Only the endpoint moves while Shift stays down. Switching from a long
            // freehand stroke still releases its buffer before the line enters history.
            s.points.straighten(*start, p);
            area = Some(old.union(&segment_area(*start, p, s.width)));
        } else if let Some(&last) = s.points.last()
            && distance(last, p) >= MIN_POINT_DISTANCE
        {
            let completed = s.points.push(p);
            let mut a = segment_area(last, p, s.width);
            // The painter's curve (snip-render's ink) bends round the point before the new
            // one, between the middles of its two segments: those are repainted too.
            if let [.., before, _, _] = s.points[..] {
                a = a.union(&segment_area(before, last, s.width));
            }
            // The painter tessellates a chunk again with each point it gains, which can
            // shift smoothed edges anywhere along it, and only the new segment was
            // repainted: once a chunk is complete (it never changes again), all of it is
            // repainted once.
            if let Some(bounds) = completed {
                a = a.union(&bounds.grow(s.width / 2.0));
            }
            area = Some(a);
        }
        if up && let [only] = s.points[..] {
            let _ = s.points.push(only);
        }
        if let Some(a) = area {
            self.mark(a);
        }
        if up {
            if let Some(Active::Ink { mut object, .. }) = self.active.take() {
                // The same for the last chunk, which the stroke's end completes: the
                // chunks before it were repainted as they were completed.
                if let Object::Stroke(s) = &mut object {
                    s.points.commit();
                    let segments = s.points.len().saturating_sub(1);
                    let start = segments.saturating_sub(1) / INK_CHUNK * INK_CHUNK;
                    self.mark(ink_area(&s.points[start..], s.width));
                }
                doc.add(object);
            }
            Effect::Changed
        } else if area.is_some() {
            Effect::Redraw
        } else {
            Effect::None
        }
    }

    /// The Shapes, Blur and Select tools: `boxes` is what a press takes hold of, and what
    /// a press on nothing draws.
    fn shapes(&mut self, doc: &mut Document, input: Input, mods: Mods, boxes: Boxes) -> Effect {
        let p = match input {
            Input::Down(p) => return self.shape_down(doc, p, boxes),
            Input::Move(p) | Input::Up(p) => p,
            Input::Cancel => return Effect::None,
        };
        let before = self.in_progress().map(bounds);
        match &mut self.active {
            Some(Active::NewShape {
                object: Object::Shape(s),
                ..
            }) => {
                s.b = if mods.shift {
                    constrain(s.a, p, s.kind)
                } else {
                    p
                };
            }
            Some(Active::NewShape {
                object: Object::Blur(Blur { rect, .. }) | Object::Redaction(Redaction { rect }),
                anchor,
            }) => {
                *rect = upright(RectF {
                    left: anchor.x,
                    top: anchor.y,
                    right: p.x,
                    bottom: p.y,
                });
            }
            // Only the layout rectangle moves. Reuse the draft's string throughout the drag.
            Some(Active::Edit {
                original: Object::Text(original),
                grab,
                object: Object::Text(text),
                ..
            }) => {
                text.rect = shifted(original.rect, p.x - grab.x, p.y - grab.y);
            }
            Some(Active::Edit {
                original,
                grab,
                handle,
                object,
                ..
            }) => {
                *object = moved(original, *grab, *handle, p, mods.shift);
            }
            _ => return Effect::None,
        }
        let after = self.in_progress().map(bounds);
        if let (Some(b), Some(a)) = (before, after) {
            let both = b.union(&a);
            let mut area = both;
            if let Some(Active::Edit { id, reach, .. }) = &mut self.active {
                // What is behind a blur shows through it.
                area = covered_reach(doc, *id, area);
                *reach = reach.union(&area);
            }
            if area == both {
                // Where it was and where it is.
                self.mark(b);
                self.mark(a);
            } else {
                self.mark(area);
            }
        }
        if !matches!(input, Input::Up(_)) {
            return Effect::Redraw;
        }
        match self.active.take() {
            Some(Active::NewShape { object, .. }) if big_enough(&object) => {
                self.selected_kind = Picked::of(&object);
                let id = doc.add(object);
                // A black box is left unselected: only Select moves a redaction.
                self.selected = (self.selected_kind != Picked::SelectOnly).then_some(id);
                Effect::Changed
            }
            Some(Active::Edit {
                id,
                original,
                object,
                ..
            }) if object != original => {
                if doc.replace(id, object) {
                    Effect::Changed
                } else {
                    Effect::Redraw
                }
            }
            _ => Effect::Redraw,
        }
    }

    fn shape_down(&mut self, doc: &Document, p: PointF, boxes: Boxes) -> Effect {
        if let Some((id, object, handle)) = self.grab(doc, p, boxes) {
            self.selected = Some(id);
            self.selected_kind = Picked::of(object);
            self.active = Some(Active::Edit {
                id,
                original: object.clone(),
                grab: p,
                handle,
                reach: bounds(object),
                object: object.clone(),
            });
            return Effect::Redraw;
        }
        let had_selection = self.selected.take().is_some();
        let object = match boxes {
            Boxes::Shape(kind) => {
                let (outline, width) = self.style.shape_outline;
                debug_assert!(
                    width > 0.0 && width.is_finite(),
                    "shape outline width must be positive and finite"
                );
                Object::Shape(Shape {
                    kind,
                    a: p,
                    b: p,
                    outline,
                    width,
                    fill: self.style.shape_fill,
                    angle: 0.0,
                })
            }
            Boxes::Blur => {
                let rect = RectF {
                    left: p.x,
                    top: p.y,
                    right: p.x,
                    bottom: p.y,
                };
                match self.style.blur.blur() {
                    Some((look, strength)) => Object::Blur(Blur {
                        rect,
                        look,
                        strength,
                    }),
                    // Black box: a redaction, as Quick redact's.
                    None => Object::Redaction(Redaction { rect }),
                }
            }
            Boxes::Any => {
                return if had_selection {
                    Effect::Redraw
                } else {
                    Effect::None
                };
            }
        };
        self.active = Some(Active::NewShape { object, anchor: p });
        Effect::Redraw
    }

    /// What a press at `p` takes hold of: a handle of the selected shape or blur first,
    /// then the front-most object under the pointer, if `boxes` takes it.
    fn grab<'a>(
        &self,
        doc: &'a Document,
        p: PointF,
        boxes: Boxes,
    ) -> Option<(ObjectId, &'a Object, Grab)> {
        if let Some(id) = self.selected
            && let Some(o) = doc.get(id).filter(|o| boxes.takes(o))
        {
            // The rotation handle first: it stands outside the shape.
            if let Object::Shape(s) = o {
                let (handle, _) = rotation_handle(s, self.px_per_dip);
                let reach = (HIT_TOLERANCE + ROTATION_HANDLE_REACH_DIP) * self.px_per_dip;
                if distance(handle, p) <= reach {
                    return Some((id, o, Grab::Rotate));
                }
            }
            // Corners lie where the turn puts them (blurs never turn).
            let (centre, angle) = match o {
                Object::Shape(s) if s.carries_angle() => (s.centre(), s.angle),
                _ => (p, 0.0),
            };
            let (a, b, corners): (PointF, PointF, &[(bool, bool)]) = match o {
                Object::Shape(s) => (
                    s.a,
                    s.b,
                    match s.kind {
                        ShapeKind::Line | ShapeKind::Arrow => &[(true, true), (false, false)],
                        ShapeKind::Rectangle | ShapeKind::Oval => &FOUR_CORNERS,
                    },
                ),
                Object::Blur(bl) => {
                    let r = upright(bl.rect);
                    (
                        PointF {
                            x: r.left,
                            y: r.top,
                        },
                        PointF {
                            x: r.right,
                            y: r.bottom,
                        },
                        &FOUR_CORNERS,
                    )
                }
                _ => (p, p, &[]),
            };
            // Overlapping rings on small shapes: take the one closest to the press.
            let mut nearest = None;
            let mut reach = CORNER_RADIUS_DIP * self.px_per_dip;
            for &(x_from_a, y_from_a) in corners {
                let c = PointF {
                    x: if x_from_a { a.x } else { b.x },
                    y: if y_from_a { a.y } else { b.y },
                };
                let c = if angle == 0.0 {
                    c
                } else {
                    rotate_about(c, centre, angle)
                };
                let d = distance(c, p);
                if d <= reach {
                    nearest = Some(Grab::Corner { x_from_a, y_from_a });
                    reach = d;
                }
            }
            if let Some(handle) = nearest {
                return Some((id, o, handle));
            }
        }
        let id = hit_test(doc, p, HIT_TOLERANCE)?;
        doc.get(id)
            .filter(|o| boxes.takes(o))
            .map(|o| (id, o, Grab::Body))
    }

    fn erase(&mut self, doc: &mut Document, input: Input) -> Effect {
        match input {
            Input::Down(p) => {
                self.active = Some(Active::Erasing);
                self.erase_at(doc, p)
            }
            Input::Move(p) if matches!(self.active, Some(Active::Erasing)) => self.erase_at(doc, p),
            Input::Up(_) => {
                self.active = None;
                Effect::None
            }
            _ => Effect::None,
        }
    }

    fn erase_at(&mut self, doc: &mut Document, p: PointF) -> Effect {
        let Some(id) = hit_test(doc, p, HIT_TOLERANCE) else {
            return Effect::None;
        };
        let area = doc.get(id).map(|o| covered_reach(doc, id, bounds(o)));
        if !doc.remove(id) {
            return Effect::None;
        }
        if let Some(a) = area {
            self.mark(a);
        }
        Effect::Changed
    }

    /// Forgets a selection whose object is no longer in the document.
    fn tidy(&mut self, doc: &Document) {
        if self.selected.is_some_and(|id| doc.get(id).is_none()) {
            self.selected = None;
        }
        debug_assert!(self.selected.is_none_or(|id| doc.get(id).is_some()));
    }

    fn mark_active(&mut self, a: &Active) {
        match a {
            Active::Ink { object, .. } | Active::NewShape { object, .. } => {
                self.mark(bounds(object));
            }
            Active::Text {
                original, reach, ..
            } => {
                if let Some(first) = original {
                    self.mark(*first);
                }
                self.mark(*reach);
            }
            Active::Edit { reach, .. } => self.mark(*reach),
            Active::Erasing | Active::Ignored => {}
        }
    }

    fn mark(&mut self, r: RectF) {
        add_part(&mut self.changed, r);
    }
}

/// The corners of a rectangle, oval or blur: top left, top right, bottom right, bottom left.
const FOUR_CORNERS: [(bool, bool); 4] =
    [(true, true), (false, true), (false, false), (true, false)];

/// The 5 DIP handle and the outer half of its 2 DIP ring in snip-render's paint_handle.
const CORNER_RADIUS_DIP: f32 = 6.0;

/// Whether a new shape, blur or black box is worth keeping: a shape dragged at least
/// [`MIN_SHAPE_DRAG`], a blur or black box at least that wide and high.
fn big_enough(o: &Object) -> bool {
    match o {
        Object::Shape(s) => distance(s.a, s.b) >= MIN_SHAPE_DRAG,
        Object::Blur(Blur { rect, .. }) | Object::Redaction(Redaction { rect }) => {
            let r = upright(*rect);
            r.right - r.left >= MIN_SHAPE_DRAG && r.bottom - r.top >= MIN_SHAPE_DRAG
        }
        _ => false,
    }
}

/// The shape or blur as a drag from `grab` to `p` leaves it; `shift` snaps a rotation.
fn moved(original: &Object, grab: PointF, handle: Grab, p: PointF, shift: bool) -> Object {
    let (dx, dy) = (p.x - grab.x, p.y - grab.y);
    match (original, handle) {
        (Object::Shape(s), Grab::Rotate) => Object::Shape(rotated_by_drag(s, grab, p, shift)),
        (Object::Shape(s), Grab::Corner { x_from_a, y_from_a })
            if s.carries_angle() && s.angle != 0.0 =>
        {
            Object::Shape(resized_turned(s, x_from_a, y_from_a, dx, dy))
        }
        (Object::Shape(s), _) => {
            let (a, b) = move_corners(s.a, s.b, handle, dx, dy);
            Object::Shape(Shape { a, b, ..*s })
        }
        (Object::Blur(bl), _) => {
            let r = upright(bl.rect);
            let (a, b) = move_corners(
                PointF {
                    x: r.left,
                    y: r.top,
                },
                PointF {
                    x: r.right,
                    y: r.bottom,
                },
                handle,
                dx,
                dy,
            );
            Object::Blur(Blur {
                rect: upright(RectF {
                    left: a.x,
                    top: a.y,
                    right: b.x,
                    bottom: b.y,
                }),
                ..*bl
            })
        }
        // A redaction has no handles: it only moves.
        (Object::Redaction(r), _) => Object::Redaction(Redaction {
            rect: shifted(r.rect, dx, dy),
        }),
        (other, _) => other.clone(),
    }
}

fn shifted(r: RectF, dx: f32, dy: f32) -> RectF {
    RectF {
        left: r.left + dx,
        top: r.top + dy,
        right: r.right + dx,
        bottom: r.bottom + dy,
    }
}

/// `o` changed by `edit`, `None` where it does not apply.
fn key_edited(o: &Object, edit: KeyEdit) -> Option<Object> {
    let edited = match (o, edit) {
        (Object::Shape(s), KeyEdit::Move { dx, dy }) => {
            let (a, b) = move_corners(s.a, s.b, Grab::Body, dx, dy);
            Object::Shape(Shape { a, b, ..*s })
        }
        (Object::Shape(s), KeyEdit::Rotate { degrees }) => {
            Object::Shape(s.turned(degrees.to_radians()))
        }
        (Object::Shape(s), KeyEdit::Resize { dw, dh }) => {
            Object::Shape(resized_by_keys(s, dw, dh)?)
        }
        (Object::Blur(bl), KeyEdit::Move { dx, dy }) => Object::Blur(Blur {
            rect: shifted(bl.rect, dx, dy),
            ..*bl
        }),
        (Object::Blur(bl), KeyEdit::Resize { dw, dh }) => {
            let r = upright(bl.rect);
            Object::Blur(Blur {
                rect: RectF {
                    right: r.left + grown(r.right - r.left, dw, MIN_SHAPE_DRAG),
                    bottom: r.top + grown(r.bottom - r.top, dh, MIN_SHAPE_DRAG),
                    ..r
                },
                ..*bl
            })
        }
        (Object::Redaction(r), KeyEdit::Move { dx, dy }) => Object::Redaction(Redaction {
            rect: shifted(r.rect, dx, dy),
        }),
        (Object::Text(t), KeyEdit::Move { dx, dy }) => Object::Text(TextBox {
            rect: shifted(t.rect, dx, dy),
            ..t.clone()
        }),
        _ => return None,
    };
    Some(edited)
}

/// A length `len` changed by `by`, never below `min` (nor shorter than it was, when it was
/// below `min` already).
fn grown(len: f32, by: f32, min: f32) -> f32 {
    (len + by).max(min.min(len))
}

/// Shape `s` `dw` wider and `dh` higher along its own sides ([`KeyEdit::Resize`]): a
/// rectangle's or oval's left and top sides stay where they are in the picture, turned or
/// not; a line or arrow moves its right (and bottom) end, and keeps at least
/// [`MIN_SHAPE_DRAG`] of length. `None` when nothing changes.
fn resized_by_keys(s: &Shape, dw: f32, dh: f32) -> Option<Shape> {
    // Which of `a` and `b` is the right and the bottom one (`b` when level).
    let (x_from_a, y_from_a) = (s.a.x > s.b.x, s.a.y > s.b.y);
    let (w, h) = ((s.b.x - s.a.x).abs(), (s.b.y - s.a.y).abs());
    let min = if s.carries_angle() {
        MIN_SHAPE_DRAG
    } else {
        0.0
    };
    let (dw, dh) = (grown(w, dw, min) - w, grown(h, dh, min) - h);
    if dw == 0.0 && dh == 0.0 {
        return None;
    }
    let out = if s.carries_angle() && s.angle != 0.0 {
        // The corner's move in the picture: the sides' change turned with the shape.
        let d = rotate_about(PointF { x: dw, y: dh }, PointF { x: 0.0, y: 0.0 }, s.angle);
        resized_turned(s, x_from_a, y_from_a, d.x, d.y)
    } else {
        let (a, b) = move_corners(s.a, s.b, Grab::Corner { x_from_a, y_from_a }, dw, dh);
        Shape { a, b, ..*s }
    };
    (s.carries_angle() || distance(out.a, out.b) >= MIN_SHAPE_DRAG).then_some(out)
}

/// A turned rectangle or oval after its corner (`x_from_a`, `y_from_a` before turning) was
/// dragged by `dx`, `dy`: the opposite corner stays where it is in the picture, the angle
/// stays, and `a`-`b` become the new box, upright about the new centre.
fn resized_turned(s: &Shape, x_from_a: bool, y_from_a: bool, dx: f32, dy: f32) -> Shape {
    let c = s.centre();
    let pick = |xa: bool, ya: bool| PointF {
        x: if xa { s.a.x } else { s.b.x },
        y: if ya { s.a.y } else { s.b.y },
    };
    let held = rotate_about(pick(x_from_a, y_from_a), c, s.angle);
    let dragged = PointF {
        x: held.x + dx,
        y: held.y + dy,
    };
    let fixed = rotate_about(pick(!x_from_a, !y_from_a), c, s.angle);
    let centre = PointF {
        x: (dragged.x + fixed.x) / 2.0,
        y: (dragged.y + fixed.y) / 2.0,
    };
    // The diagonal from the fixed corner to the dragged one, in the shape's own frame.
    let u = rotate_about(
        PointF {
            x: dragged.x - fixed.x,
            y: dragged.y - fixed.y,
        },
        PointF { x: 0.0, y: 0.0 },
        -s.angle,
    );
    let (near, far) = (
        PointF {
            x: centre.x + u.x / 2.0,
            y: centre.y + u.y / 2.0,
        },
        PointF {
            x: centre.x - u.x / 2.0,
            y: centre.y - u.y / 2.0,
        },
    );
    Shape {
        a: PointF {
            x: if x_from_a { near.x } else { far.x },
            y: if y_from_a { near.y } else { far.y },
        },
        b: PointF {
            x: if x_from_a { far.x } else { near.x },
            y: if y_from_a { far.y } else { near.y },
        },
        ..*s
    }
}

/// Corners `a` and `b` after a drag by `dx`, `dy` on `handle`.
fn move_corners(mut a: PointF, mut b: PointF, handle: Grab, dx: f32, dy: f32) -> (PointF, PointF) {
    match handle {
        Grab::Body => {
            a = PointF {
                x: a.x + dx,
                y: a.y + dy,
            };
            b = PointF {
                x: b.x + dx,
                y: b.y + dy,
            };
        }
        Grab::Rotate => {}
        Grab::Corner { x_from_a, y_from_a } => {
            if x_from_a {
                a.x += dx;
            } else {
                b.x += dx;
            }
            if y_from_a {
                a.y += dy;
            } else {
                b.y += dy;
            }
        }
    }
    (a, b)
}

fn distance(a: PointF, b: PointF) -> f32 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
}

/// The pixels a segment of a line `width` wide paints on.
fn segment_area(a: PointF, b: PointF, width: f32) -> RectF {
    let h = width / 2.0;
    RectF {
        left: a.x.min(b.x) - h,
        top: a.y.min(b.y) - h,
        right: a.x.max(b.x) + h,
        bottom: a.y.max(b.y) + h,
    }
}

/// How many rectangles the changed area is kept in ([`ToolState::changed_areas`]).
pub const CHANGED_PARTS: usize = 4;

/// Adds `r` to `parts`: inside one, nothing; past [`CHANGED_PARTS`], the two whose union
/// adds the least area become their union.
fn add_part(parts: &mut Vec<RectF>, r: RectF) {
    let inside = |a: RectF, b: RectF| {
        a.left >= b.left && a.top >= b.top && a.right <= b.right && a.bottom <= b.bottom
    };
    if parts.iter().any(|&p| inside(r, p)) {
        return;
    }
    parts.retain(|&p| !inside(p, r));
    parts.push(r);
    let area = |a: RectF| (a.right - a.left).max(0.0) * (a.bottom - a.top).max(0.0);
    while parts.len() > CHANGED_PARTS {
        let mut best = (f32::MAX, 0, 1);
        for i in 0..parts.len() {
            for j in i + 1..parts.len() {
                let cost = area(parts[i].union(&parts[j])) - area(parts[i]) - area(parts[j]);
                if cost < best.0 {
                    best = (cost, i, j);
                }
            }
        }
        let (_, i, j) = best;
        let joined = parts[i].union(&parts[j]);
        parts.swap_remove(j);
        parts[i] = joined;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::default_style;
    use snip_geometry::Size;

    fn p(x: f32, y: f32) -> PointF {
        PointF { x, y }
    }

    const NO: Mods = Mods { shift: false };
    const SHIFT: Mods = Mods { shift: true };

    fn setup(tool: Tool) -> (ToolState, Document) {
        let mut t = ToolState::new(default_style());
        t.set_tool(tool);
        (t, Document::new(Size { w: 100, h: 100 }))
    }

    fn stroke(d: &Document) -> Stroke {
        match d.objects().last() {
            Some((_, Object::Stroke(s))) => s.clone(),
            other => panic!("not a stroke: {other:?}"),
        }
    }

    fn shape(d: &Document) -> Shape {
        match d.objects().last() {
            Some((_, Object::Shape(s))) => *s,
            other => panic!("not a shape: {other:?}"),
        }
    }

    #[test]
    fn pen_drag_adds_one_stroke_on_up() {
        let (mut t, mut d) = setup(Tool::Pen);
        t.on_input(&mut d, Input::Down(p(0.0, 0.0)), NO);
        for i in 1..=9 {
            assert_eq!(
                t.on_input(&mut d, Input::Move(p(i as f32 * 2.0, 0.0)), NO),
                Effect::Redraw
            );
        }
        assert!(t.in_progress().is_some());
        assert_eq!(d.objects().count(), 0);
        assert_eq!(
            t.on_input(&mut d, Input::Up(p(20.0, 0.0)), NO),
            Effect::Changed
        );
        assert_eq!(d.objects().count(), 1);
        let s = stroke(&d);
        assert_eq!(s.points.len(), 11);
        assert_eq!(
            (s.color, s.width, s.highlighter),
            (default_style().pen.0, 4.0, false)
        );
        assert!(t.in_progress().is_none());
    }

    #[test]
    fn highlighter_strokes_are_marked() {
        let (mut t, mut d) = setup(Tool::Highlighter);
        t.on_input(&mut d, Input::Down(p(0.0, 0.0)), NO);
        t.on_input(&mut d, Input::Up(p(30.0, 0.0)), NO);
        let s = stroke(&d);
        assert!(s.highlighter);
        assert_eq!(s.width, 16.0);
    }

    #[test]
    fn close_points_are_dropped() {
        let (mut t, mut d) = setup(Tool::Pen);
        t.on_input(&mut d, Input::Down(p(0.0, 0.0)), NO);
        for i in 1..=30 {
            t.on_input(&mut d, Input::Move(p(i as f32 * 0.3, 0.0)), NO);
        }
        t.on_input(&mut d, Input::Up(p(9.0, 0.0)), NO);
        assert!(stroke(&d).points.len() < 15);
    }

    #[test]
    fn shift_pen_reuses_the_two_points_of_a_straight_line() {
        let (mut t, mut d) = setup(Tool::Pen);
        t.on_input(&mut d, Input::Down(p(0.0, 0.0)), SHIFT);
        let mut previous = None;
        let mut replacements = 0;
        for i in 1..=50 {
            t.on_input(&mut d, Input::Move(p(i as f32, (i % 7) as f32)), SHIFT);
            let Some(Object::Stroke(s)) = t.in_progress() else {
                panic!("expected a stroke");
            };
            let points = s.points.as_ptr();
            replacements += usize::from(previous.replace(points).is_some_and(|p| p != points));
        }
        t.on_input(&mut d, Input::Up(p(50.0, 1.0)), SHIFT);
        assert_eq!(&stroke(&d).points[..], &[p(0.0, 0.0), p(50.0, 1.0)]);
        assert_eq!(replacements, 0);
    }

    #[test]
    fn click_makes_a_dot() {
        let (mut t, mut d) = setup(Tool::Pen);
        t.on_input(&mut d, Input::Down(p(5.0, 5.0)), NO);
        t.on_input(&mut d, Input::Up(p(5.0, 5.0)), NO);
        assert_eq!(&stroke(&d).points[..], &[p(5.0, 5.0), p(5.0, 5.0)]);
    }

    #[test]
    fn shape_drag_adds_the_shape_and_selects_it() {
        let (mut t, mut d) = setup(Tool::Shape(ShapeKind::Oval));
        t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO);
        t.on_input(&mut d, Input::Move(p(40.0, 30.0)), NO);
        assert_eq!(
            t.on_input(&mut d, Input::Up(p(50.0, 30.0)), NO),
            Effect::Changed
        );
        let s = shape(&d);
        assert_eq!(
            (s.kind, s.a, s.b),
            (ShapeKind::Oval, p(10.0, 10.0), p(50.0, 30.0))
        );
        assert_eq!(s.fill, None);
        assert_eq!(t.selected(), d.objects().last().map(|(id, _)| id));
    }

    #[test]
    fn shift_shape_is_constrained() {
        let (mut t, mut d) = setup(Tool::Shape(ShapeKind::Rectangle));
        t.on_input(&mut d, Input::Down(p(0.0, 0.0)), SHIFT);
        t.on_input(&mut d, Input::Up(p(40.0, 20.0)), SHIFT);
        assert_eq!(shape(&d).b, p(40.0, 40.0));
    }

    #[test]
    fn undersized_shape_and_blur_drags_add_nothing() {
        // A shape needs enough travel. A blur needs both dimensions to be large enough.
        for (tool, end) in [
            (Tool::Shape(ShapeKind::Rectangle), p(11.0, 11.0)),
            (Tool::Blur, p(80.0, 11.0)),
        ] {
            let (mut t, mut d) = setup(tool);
            t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO);
            assert_eq!(
                t.on_input(&mut d, Input::Up(end), NO),
                Effect::Redraw,
                "{tool:?}"
            );
            assert_eq!(d.objects().count(), 0, "{tool:?}");
        }
    }

    fn draw_rectangle(a: PointF, b: PointF) -> (ToolState, Document) {
        let (mut t, mut d) = setup(Tool::Shape(ShapeKind::Rectangle));
        t.on_input(&mut d, Input::Down(a), NO);
        t.on_input(&mut d, Input::Up(b), NO);
        (t, d)
    }

    #[test]
    fn a_press_on_a_shape_moves_it_as_one_step() {
        let (mut t, mut d) = draw_rectangle(p(10.0, 10.0), p(50.0, 50.0));
        let id = d.objects().last().map(|(id, _)| id);
        // Press on its top edge and drag by (5, 7).
        t.on_input(&mut d, Input::Down(p(30.0, 10.0)), NO);
        t.on_input(&mut d, Input::Move(p(33.0, 14.0)), NO);
        assert_eq!(t.hidden(), id);
        assert!(t.in_progress().is_some());
        assert_eq!(
            t.on_input(&mut d, Input::Up(p(35.0, 17.0)), NO),
            Effect::Changed
        );
        assert_eq!(d.objects().count(), 1);
        let s = shape(&d);
        assert_eq!((s.a, s.b), (p(15.0, 17.0), p(55.0, 57.0)));
        assert_eq!(t.hidden(), None);
        assert_eq!(t.selected(), id);
        t.undo(&mut d);
        assert_eq!(shape(&d).a, p(10.0, 10.0));
    }

    #[test]
    fn a_short_arrow_resizes_from_the_nearer_end() {
        let (mut t, mut d) = setup(Tool::Shape(ShapeKind::Arrow));
        let a = p(30.0, 30.0);
        let b = p(34.0, 30.0);
        let to = p(65.0, 40.0);
        t.on_input(&mut d, Input::Down(a), NO);
        t.on_input(&mut d, Input::Up(b), NO);
        t.on_input(&mut d, Input::Down(b), NO);
        t.on_input(&mut d, Input::Up(to), NO);
        assert_eq!((shape(&d).a, shape(&d).b), (a, to));
        t.undo(&mut d);
        assert_eq!((shape(&d).a, shape(&d).b), (a, b));
    }

    #[test]
    fn corner_handles_reach_as_far_as_the_display_scale_draws_them() {
        for (scale, off, resizes) in [(1.0, 10.0, false), (2.0, 10.0, true), (2.0, 13.0, false)] {
            let (mut t, mut d) = draw_rectangle(p(10.0, 10.0), p(50.0, 50.0));
            t.set_handle_scale(scale);
            t.on_input(&mut d, Input::Down(p(50.0 + off, 50.0)), NO);
            t.on_input(&mut d, Input::Up(p(80.0 + off, 70.0)), NO);
            let resized = d.objects().count() == 1 && shape(&d).b != p(50.0, 50.0);
            assert_eq!(resized, resizes, "{off} pixels off at {scale}");
        }
    }

    #[test]
    fn dragging_a_selected_corner_resizes() {
        let (mut t, mut d) = draw_rectangle(p(10.0, 10.0), p(50.0, 50.0));
        t.on_input(&mut d, Input::Down(p(50.0, 50.0)), NO);
        t.on_input(&mut d, Input::Up(p(70.0, 60.0)), NO);
        let s = shape(&d);
        assert_eq!((s.a, s.b), (p(10.0, 10.0), p(70.0, 60.0)));
    }

    #[test]
    fn taking_dirty_areas_keeps_the_buffer_for_the_next_move() {
        let (mut t, mut d) = setup(Tool::Pen);
        t.on_input(&mut d, Input::Down(p(0.0, 0.0)), NO);
        let mut cold_moves = 0;
        for i in 1..=50 {
            drop(t.changed_areas());
            cold_moves += usize::from(t.changed.capacity() == 0);
            t.on_input(&mut d, Input::Move(p(i as f32 * 2.0, 0.0)), NO);
        }
        assert_eq!(cold_moves, 0);
    }

    #[test]
    fn a_shape_moved_far_marks_where_it_was_and_where_it_is_not_between() {
        // Two rectangles, not their union.
        let (mut t, mut d) = draw_rectangle(p(10.0, 10.0), p(30.0, 30.0));
        t.on_input(&mut d, Input::Down(p(10.0, 20.0)), NO);
        let _ = t.changed_areas();
        t.on_input(&mut d, Input::Move(p(70.0, 80.0)), NO);
        let parts = t.changed_areas();
        let parts = parts.as_slice();
        assert_eq!(parts.len(), 2, "{parts:?}");
        let between = p(50.0, 50.0);
        assert!(
            parts.iter().all(|r| !(r.left <= between.x
                && between.x <= r.right
                && r.top <= between.y
                && between.y <= r.bottom)),
            "{parts:?}"
        );
    }

    #[test]
    fn select_tool_does_not_draw() {
        let (mut t, mut d) = setup(Tool::Select);
        assert_eq!(
            t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO),
            Effect::None
        );
        t.on_input(&mut d, Input::Up(p(50.0, 50.0)), NO);
        assert_eq!(d.objects().count(), 0);
    }

    #[test]
    fn eraser_removes_object_under_pointer() {
        let (mut t, mut d) = setup(Tool::Pen);
        for y in [10.0, 50.0] {
            t.on_input(&mut d, Input::Down(p(0.0, y)), NO);
            t.on_input(&mut d, Input::Up(p(90.0, y)), NO);
        }
        t.set_tool(Tool::Eraser);
        assert_eq!(
            t.on_input(&mut d, Input::Move(p(40.0, 10.0)), NO),
            Effect::None
        );
        assert_eq!(d.objects().count(), 2, "hovering must not erase");
        assert_eq!(
            t.on_input(&mut d, Input::Down(p(40.0, 30.0)), NO),
            Effect::None
        );
        assert_eq!(
            t.on_input(&mut d, Input::Move(p(40.0, 11.0)), NO),
            Effect::Changed
        );
        assert_eq!(
            t.on_input(&mut d, Input::Move(p(40.0, 49.0)), NO),
            Effect::Changed
        );
        t.on_input(&mut d, Input::Up(p(40.0, 49.0)), NO);
        assert_eq!(d.objects().count(), 0);
        t.undo(&mut d);
        assert_eq!(d.objects().count(), 1);
    }

    #[test]
    fn undo_during_a_stroke_cancels_it_only() {
        let (mut t, mut d) = setup(Tool::Pen);
        t.on_input(&mut d, Input::Down(p(0.0, 0.0)), NO);
        t.on_input(&mut d, Input::Up(p(10.0, 0.0)), NO);
        t.on_input(&mut d, Input::Down(p(0.0, 20.0)), NO);
        t.on_input(&mut d, Input::Move(p(30.0, 20.0)), NO);
        assert_eq!(t.undo(&mut d), Effect::Redraw);
        assert!(t.in_progress().is_none());
        assert_eq!(d.objects().count(), 1);
        assert!(!d.can_redo());
        // The rest of the cancelled drag draws nothing.
        assert_eq!(
            t.on_input(&mut d, Input::Move(p(40.0, 20.0)), NO),
            Effect::None
        );
        assert_eq!(
            t.on_input(&mut d, Input::Up(p(40.0, 20.0)), NO),
            Effect::None
        );
        assert_eq!(d.objects().count(), 1);
        assert_eq!(t.undo(&mut d), Effect::Changed);
        assert_eq!(d.objects().count(), 0);
        assert_eq!(t.redo(&mut d), Effect::Changed);
        assert_eq!(d.objects().count(), 1);
    }

    #[test]
    fn set_tool_during_a_drag_cancels_it() {
        let (mut t, mut d) = setup(Tool::Pen);
        t.on_input(&mut d, Input::Down(p(0.0, 0.0)), NO);
        t.on_input(&mut d, Input::Move(p(30.0, 0.0)), NO);
        assert_eq!(t.set_tool(Tool::Highlighter), Effect::Redraw);
        assert!(t.in_progress().is_none());
        t.on_input(&mut d, Input::Up(p(30.0, 0.0)), NO);
        assert_eq!(d.objects().count(), 0);
        assert_eq!(t.tool(), Tool::Highlighter);
    }

    #[test]
    fn cancel_drops_the_stroke() {
        let (mut t, mut d) = setup(Tool::Pen);
        t.on_input(&mut d, Input::Down(p(0.0, 0.0)), NO);
        t.on_input(&mut d, Input::Move(p(30.0, 0.0)), NO);
        assert_eq!(t.on_input(&mut d, Input::Cancel, NO), Effect::Redraw);
        assert!(t.in_progress().is_none());
        assert_eq!(d.objects().count(), 0);
    }

    #[test]
    fn stroke_may_leave_the_canvas() {
        let (mut t, mut d) = setup(Tool::Pen);
        t.on_input(&mut d, Input::Down(p(50.0, 50.0)), NO);
        t.on_input(&mut d, Input::Move(p(500.0, -50.0)), NO);
        t.on_input(&mut d, Input::Up(p(500.0, -50.0)), NO);
        assert!(stroke(&d).points.contains(&p(500.0, -50.0)));
    }

    #[test]
    fn live_ink_reuses_only_complete_chunks_and_shift_discards_them() {
        let (mut t, mut d) = setup(Tool::Highlighter);
        t.on_input(&mut d, Input::Down(p(0.0, 0.0)), NO);
        for i in 1..=16 * INK_CHUNK + 25 {
            t.on_input(&mut d, Input::Move(p((i * 3) as f32, (i % 79) as f32)), NO);
            if !matches!(i % INK_CHUNK, 0 | 1 | 25 | 255) {
                continue;
            }
            let Some(Object::Stroke(s)) = t.in_progress() else {
                panic!("no stroke")
            };
            let baseline = ink_area(&s.points, 0.0);
            let before = crate::hit::POINTS_READ.with(std::cell::Cell::get);
            assert_eq!(s.points.bounds(), baseline);
            let reads = crate::hit::POINTS_READ.with(std::cell::Cell::get) - before;
            assert!(reads <= INK_CHUNK, "read {reads} at {i}");
            for k in 0..i / INK_CHUNK {
                let chunk = &s.points[k * INK_CHUNK..=(k + 1) * INK_CHUNK];
                assert_eq!(
                    s.points.chunk(k),
                    Some((ink_area(chunk, 0.0), crate::ink_hash(chunk)))
                );
            }
            assert!(s.points.chunk(i / INK_CHUNK).is_none());
        }
        t.on_input(&mut d, Input::Move(p(7.0, 9.0)), SHIFT);
        let Some(Object::Stroke(s)) = t.in_progress() else {
            panic!("no stroke")
        };
        assert_eq!(
            s.points.bounds(),
            ink_area(&[p(0.0, 0.0), p(7.0, 9.0)], 0.0)
        );
        assert!(s.points.chunk(0).is_none());
    }

    #[test]
    fn sixty_thousand_point_stroke_is_one_undo_step() {
        // Each move reads only its new segment (and a chunk's points once it is complete):
        // a stroke read again on each move would read about 1.8 billion points here.
        crate::hit::POINTS_READ.with(|n| n.set(0));
        let (mut t, mut d) = setup(Tool::Pen);
        t.on_input(&mut d, Input::Down(p(0.0, 0.0)), NO);
        for i in 1..=60_000 {
            let x = (i % 500) as f32 * 2.0;
            let y = (i / 500) as f32 * 2.0;
            t.on_input(&mut d, Input::Move(p(x, y)), NO);
            let _ = t.changed_area();
        }
        t.on_input(&mut d, Input::Up(p(0.0, 300.0)), NO);
        assert_eq!(d.objects().count(), 1);
        assert_eq!(t.undo(&mut d), Effect::Changed);
        assert_eq!(d.objects().count(), 0);
        let read = crate::hit::POINTS_READ.with(std::cell::Cell::get);
        assert!(
            read <= 3 * 60_000,
            "{read} points read for a 60 000-point stroke"
        );
    }

    #[test]
    fn a_finished_stroke_marks_all_of_its_last_chunk_only() {
        // Its last chunk is tessellated again with the last point, which can move smoothed
        // edges anywhere along it: that chunk is repainted whole. The chunks before it
        // were repainted when they were complete.
        let (mut t, mut d) = setup(Tool::Highlighter);
        t.on_input(&mut d, Input::Down(p(0.0, 10.0)), NO);
        let mut completed = None;
        for i in 1..=INK_CHUNK + 40 {
            t.on_input(&mut d, Input::Move(p(i as f32 * 2.0, 10.0)), NO);
            let a = t.changed_area().unwrap_or_default();
            if i == INK_CHUNK {
                completed = Some(a);
            }
        }
        // The first chunk, from x 0 to 512, repainted whole as it was completed.
        let c = completed.unwrap_or_default();
        assert!(c.left <= 0.0 && c.right >= 512.0, "{c:?}");
        let end = (INK_CHUNK + 40) as f32 * 2.0;
        t.on_input(&mut d, Input::Up(p(end, 10.0)), NO);
        let a = t.changed_area().unwrap_or_default();
        assert!(a.left > 500.0 && a.left <= 512.0 && a.right >= end, "{a:?}");
    }

    #[test]
    fn shift_mid_stroke_marks_the_freehand_points_it_replaces() {
        // Freehand down to y = 100 and back up, then Shift: the straight line replaces
        // every point, so the area repainted must cover where the freehand went.
        let (mut t, mut d) = setup(Tool::Pen);
        t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO);
        t.on_input(&mut d, Input::Move(p(10.0, 100.0)), NO);
        t.on_input(&mut d, Input::Move(p(50.0, 10.0)), NO);
        let _ = t.changed_area();
        t.on_input(&mut d, Input::Move(p(60.0, 10.0)), SHIFT);
        let a = t.changed_area().unwrap_or_default();
        assert!(
            a.bottom >= 100.0,
            "the freehand points are repainted: {a:?}"
        );
    }

    #[test]
    fn changed_area_covers_the_new_segment_and_its_width() {
        let (mut t, mut d) = setup(Tool::Pen);
        t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO);
        let _ = t.changed_area();
        t.on_input(&mut d, Input::Move(p(20.0, 10.0)), NO);
        let a = t.changed_area().unwrap_or_default();
        assert!(
            a.left <= 8.0 && a.right >= 22.0 && a.top <= 8.0 && a.bottom >= 12.0,
            "{a:?}"
        );
        assert!(a.right - a.left < 20.0, "only the new segment: {a:?}");
        assert_eq!(t.changed_area(), None);
    }

    fn blur(d: &Document) -> Blur {
        match d.objects().last() {
            Some((_, Object::Blur(b))) => *b,
            other => panic!("not a blur: {other:?}"),
        }
    }

    fn r(left: f32, top: f32, right: f32, bottom: f32) -> RectF {
        RectF {
            left,
            top,
            right,
            bottom,
        }
    }

    fn annotation() -> TextBox {
        TextBox {
            rect: r(10.0, 10.0, 50.0, 30.0),
            text: "café".into(),
            style: crate::LetterStyle {
                size: 16,
                color: default_style().pen.0,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn text_preview_replaces_only_the_painted_version() {
        let (mut t, mut d) = setup(Tool::Text);
        let at = p(20.0, 20.0);
        for input in [Input::Down(at), Input::Move(at), Input::Up(at)] {
            assert_eq!(t.on_input(&mut d, input, NO), Effect::None);
        }
        let mut draft = annotation();
        draft.caret = Some(draft.text.len());
        t.preview_text(&d, None, draft.clone());
        assert_eq!(t.hidden(), None);
        assert_eq!(t.in_progress(), Some(&Object::Text(draft.clone())));
        assert_eq!(t.changed_area(), Some(draft.rect.grow(16.)));
        // A trip to the far edge must not keep repainting the entire journey.
        let mut moved = draft.clone();
        moved.rect.left += 800.;
        moved.rect.right += 800.;
        t.preview_text(&d, None, moved);
        t.preview_text(&d, None, draft.clone());
        assert!(t.changed_area().unwrap().right > 800.);
        t.preview_text(&d, None, draft.clone());
        assert_eq!(t.changed_area(), Some(draft.rect.grow(16.)));
        t.end_text_preview();
        assert_eq!(t.in_progress(), None);
        assert_eq!(t.changed_area(), Some(draft.rect.grow(16.)));
        assert!(!d.can_undo());

        let id = d.add(Object::Text(draft.clone()));
        let original = Object::Text(annotation());
        assert_eq!(d.get(id), Some(&original));
        d.mark_saved();
        t.preview_text(&d, Some(id), draft.clone());
        assert_eq!(t.changed_area(), Some(draft.rect.grow(16.)));
        draft.text = "é".into();
        draft.caret = Some(2);
        draft.rect.right = 25.0;
        t.preview_text(&d, Some(id), draft.clone());
        assert_eq!(t.changed_area(), Some(bounds(&original)));
        assert_eq!(t.hidden(), Some(id));
        assert_eq!(t.in_progress(), Some(&Object::Text(draft.clone())));
        assert_eq!(d.get(id), Some(&original));
        t.end_text_preview();
        assert_eq!(t.hidden(), None);
        assert_eq!(t.in_progress(), None);
        assert_eq!(t.changed_area(), Some(bounds(&original)));
        assert!(!d.is_modified());

        assert!(d.replace(id, Object::Text(draft.clone())));
        assert!(d.undo());
        assert_eq!(d.get(id), Some(&original));
        assert!(d.redo());
        draft.caret = None;
        assert_eq!(d.get(id), Some(&Object::Text(draft)));
    }

    #[test]
    fn select_moves_text_from_its_corner_and_by_key_without_resizing_or_turning() {
        let (mut t, mut d) = setup(Tool::Text);
        let original = Object::Text(annotation());
        let id = d.add(original.clone());
        let corner = p(10.0, 10.0);
        assert_eq!(hit_test(&d, p(6.0, 15.0), HIT_TOLERANCE), Some(id));
        assert_eq!(hit_test(&d, p(5.0, 15.0), HIT_TOLERANCE), None);
        assert!(!t.grabs(&d, corner));
        t.preview_text(&d, Some(id), annotation());
        assert_eq!(t.set_tool(Tool::Select), Effect::Redraw);
        assert!(t.grabs(&d, corner));
        t.on_input(&mut d, Input::Down(corner), NO);
        t.on_input(&mut d, Input::Up(corner), NO);
        assert_eq!(t.selected(), Some(id));
        assert!(!t.on_handle(&d, corner));
        t.on_input(&mut d, Input::Down(corner), NO);
        t.on_input(&mut d, Input::Move(p(11.0, 9.0)), NO);
        assert_eq!(t.hidden(), Some(id));
        assert_eq!(
            t.in_progress().map(bounds),
            Some(r(11.0, 9.0, 51.0, 29.0).grow(16.0))
        );
        assert_eq!(d.get(id), Some(&original));
        assert_eq!(
            t.on_input(&mut d, Input::Up(p(30.0, 5.0)), NO),
            Effect::Changed
        );
        let moved = Object::Text(TextBox {
            rect: r(30.0, 5.0, 70.0, 25.0),
            ..annotation()
        });
        assert_eq!(d.get(id), Some(&moved));
        for edit in [
            KeyEdit::Rotate { degrees: 45.0 },
            KeyEdit::Resize { dw: 2.0, dh: 2.0 },
        ] {
            assert_eq!(t.key_edit(&mut d, edit, false), Effect::None);
        }
        let right = KeyEdit::Move { dx: 1.0, dy: 0.0 };
        assert_eq!(t.key_edit(&mut d, right, false), Effect::Changed);
        assert_eq!(t.key_edit(&mut d, right, true), Effect::Changed);
        assert_eq!(
            d.get(id).map(bounds),
            Some(r(32.0, 5.0, 72.0, 25.0).grow(16.0))
        );
        t.undo(&mut d);
        assert_eq!(d.get(id), Some(&moved));
        t.undo(&mut d);
        assert_eq!(d.get(id), Some(&original));
        t.redo(&mut d);
        assert_eq!(d.get(id), Some(&moved));
        t.set_tool(Tool::Shape(ShapeKind::Rectangle));
        assert_eq!(t.selected(), None);
    }

    #[test]
    fn erase_and_delete_restore_text_in_place_on_undo() {
        let (mut t, mut d) = setup(Tool::Eraser);
        let at = p(30.0, 20.0);
        let back = d.add(Object::Redaction(Redaction {
            rect: annotation().rect,
        }));
        let id = d.add(Object::Text(annotation()));
        assert_eq!(t.on_input(&mut d, Input::Down(at), NO), Effect::Changed);
        t.on_input(&mut d, Input::Up(at), NO);
        assert_eq!(hit_test(&d, at, 0.0), Some(back));
        t.undo(&mut d);
        assert_eq!(hit_test(&d, at, 0.0), Some(id));
        t.set_tool(Tool::Select);
        t.on_input(&mut d, Input::Down(at), NO);
        t.on_input(&mut d, Input::Up(at), NO);
        assert_eq!(t.selected(), Some(id));
        assert!(d.remove(id));
        t.undo(&mut d);
        assert_eq!(d.get(id), Some(&Object::Text(annotation())));
        t.redo(&mut d);
        assert_eq!(t.selected(), None);
        assert_eq!(hit_test(&d, at, 0.0), Some(back));
    }

    #[test]
    fn select_moves_a_redaction_and_the_eraser_removes_it() {
        let (mut t, mut d) = setup(Tool::Select);
        let id = d.add(Object::Redaction(crate::Redaction {
            rect: r(10.0, 10.0, 50.0, 30.0),
        }));
        assert!(t.grabs(&d, p(20.0, 20.0)));
        t.on_input(&mut d, Input::Down(p(20.0, 20.0)), NO);
        t.on_input(&mut d, Input::Move(p(25.0, 22.0)), NO);
        assert_eq!(t.hidden(), Some(id));
        assert_eq!(
            t.on_input(&mut d, Input::Up(p(30.0, 25.0)), NO),
            Effect::Changed
        );
        let moved = Object::Redaction(crate::Redaction {
            rect: r(20.0, 15.0, 60.0, 35.0),
        });
        assert_eq!(d.get(id), Some(&moved));
        // The shape tools take no hold of it, nor keep it selected.
        t.set_tool(Tool::Shape(ShapeKind::Rectangle));
        assert_eq!(t.selected(), None);
        t.set_tool(Tool::Eraser);
        t.on_input(&mut d, Input::Down(p(40.0, 25.0)), NO);
        t.on_input(&mut d, Input::Up(p(40.0, 25.0)), NO);
        assert_eq!(d.objects().count(), 0);
        t.undo(&mut d);
        assert_eq!(d.get(id), Some(&moved));
    }

    #[test]
    fn blur_is_one_undo_step_and_movable() {
        let (mut t, mut d) = setup(Tool::Blur);
        t.on_input(&mut d, Input::Down(p(50.0, 40.0)), NO);
        t.on_input(&mut d, Input::Move(p(30.0, 30.0)), NO);
        assert!(matches!(t.in_progress(), Some(Object::Blur(_))));
        assert_eq!(
            t.on_input(&mut d, Input::Up(p(10.0, 10.0)), NO),
            Effect::Changed
        );
        assert_eq!(d.objects().count(), 1);
        let b = blur(&d);
        assert_eq!(b.rect, r(10.0, 10.0, 50.0, 40.0));
        assert_eq!(
            (b.look, b.strength),
            (BlurLook::Blur, crate::BLUR_DEFAULT_STRENGTH)
        );
        let id = d.objects().last().map(|(id, _)| id);
        assert_eq!(t.selected(), id);
        // A press inside moves it, as one step.
        t.on_input(&mut d, Input::Down(p(30.0, 25.0)), NO);
        t.on_input(&mut d, Input::Move(p(33.0, 27.0)), NO);
        assert_eq!(t.hidden(), id);
        assert_eq!(
            t.on_input(&mut d, Input::Up(p(35.0, 30.0)), NO),
            Effect::Changed
        );
        assert_eq!(d.objects().count(), 1);
        assert_eq!(blur(&d).rect, r(15.0, 15.0, 55.0, 45.0));
        assert!(t.undo(&mut d) == Effect::Changed);
        assert_eq!(blur(&d).rect, r(10.0, 10.0, 50.0, 40.0));
        assert!(t.undo(&mut d) == Effect::Changed);
        assert_eq!(d.objects().count(), 0);
    }

    #[test]
    fn blur_corner_resizes_and_stays_upright() {
        let (mut t, mut d) = setup(Tool::Blur);
        t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO);
        t.on_input(&mut d, Input::Up(p(50.0, 40.0)), NO);
        // The bottom-right corner, dragged past the top-left one.
        t.on_input(&mut d, Input::Down(p(50.0, 40.0)), NO);
        t.on_input(&mut d, Input::Up(p(0.0, 5.0)), NO);
        assert_eq!(blur(&d).rect, r(0.0, 5.0, 10.0, 10.0));
        assert_eq!(d.objects().count(), 1);
    }

    #[test]
    fn blur_takes_the_style() {
        let mut style = default_style();
        style.blur = BlurStyle {
            look: BlurToolLook::Pixelate,
            blur_strength: 9,
            pixel_strength: 2,
        };
        let mut t = ToolState::new(style);
        t.set_tool(Tool::Blur);
        let mut d = Document::new(Size { w: 100, h: 100 });
        t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO);
        t.on_input(&mut d, Input::Up(p(50.0, 40.0)), NO);
        assert_eq!((blur(&d).look, blur(&d).strength), (BlurLook::Pixelate, 2));
    }

    #[test]
    fn each_blur_look_keeps_its_own_strength() {
        let mut s = default_style().blur;
        s.look = BlurToolLook::Pixelate;
        s.set_strength(3);
        assert_eq!(
            (s.pixel_strength, s.blur_strength),
            (3, crate::BLUR_DEFAULT_STRENGTH)
        );
        s.look = BlurToolLook::Blur;
        assert_eq!(s.strength(), Some(crate::BLUR_DEFAULT_STRENGTH));
        s.set_strength(9);
        assert_eq!((s.blur_strength, s.pixel_strength), (9, 3));
        // A black box has no strength; setting one changes neither.
        s.look = BlurToolLook::BlackBox;
        assert_eq!(s.strength(), None);
        s.set_strength(1);
        assert_eq!((s.blur_strength, s.pixel_strength), (9, 3));
    }

    #[test]
    fn black_box_drag_adds_one_redaction() {
        let mut style = default_style();
        style.blur.look = BlurToolLook::BlackBox;
        let mut t = ToolState::new(style);
        t.set_tool(Tool::Blur);
        let mut d = Document::new(Size { w: 100, h: 100 });
        t.on_input(&mut d, Input::Down(p(50.0, 40.0)), NO);
        t.on_input(&mut d, Input::Move(p(30.0, 30.0)), NO);
        assert!(matches!(t.in_progress(), Some(Object::Redaction(_))));
        assert_eq!(
            t.on_input(&mut d, Input::Up(p(10.0, 10.0)), NO),
            Effect::Changed
        );
        let all: Vec<Object> = d.objects().map(|(_, o)| o.clone()).collect();
        assert_eq!(
            all,
            [Object::Redaction(crate::Redaction {
                rect: r(10.0, 10.0, 50.0, 40.0),
            })]
        );
        assert_eq!(t.undo(&mut d), Effect::Changed);
        assert_eq!(d.objects().count(), 0);
    }

    #[test]
    fn blur_tool_does_not_take_hold_of_shapes() {
        let (mut t, mut d) = draw_rectangle(p(10.0, 10.0), p(50.0, 50.0));
        t.set_tool(Tool::Blur);
        // The selected rectangle is let go, and a press on its edge draws a blur.
        assert_eq!(t.selected(), None);
        t.on_input(&mut d, Input::Down(p(30.0, 10.0)), NO);
        t.on_input(&mut d, Input::Up(p(70.0, 70.0)), NO);
        assert_eq!(d.objects().count(), 2);
        assert!(matches!(d.objects().last(), Some((_, Object::Blur(_)))));
        assert!(matches!(d.objects().next(), Some((_, Object::Shape(_)))));
    }

    /// A line from 10,50 to 90,50 with a blur over 30,30..70,70 in front of it.
    fn line_under_blur() -> (ToolState, Document) {
        let (mut t, mut d) = setup(Tool::Shape(ShapeKind::Line));
        t.on_input(&mut d, Input::Down(p(10.0, 50.0)), NO);
        t.on_input(&mut d, Input::Up(p(90.0, 50.0)), NO);
        t.set_tool(Tool::Blur);
        t.on_input(&mut d, Input::Down(p(30.0, 30.0)), NO);
        t.on_input(&mut d, Input::Up(p(70.0, 70.0)), NO);
        let _ = t.changed_area();
        (t, d)
    }

    fn covers(a: RectF, b: RectF) -> bool {
        a.left <= b.left && a.top <= b.top && a.right >= b.right && a.bottom >= b.bottom
    }

    #[test]
    fn moving_what_a_blur_covers_repaints_the_blur() {
        // The blurred pixels anywhere in the blur depend on what is under it.
        let (mut t, mut d) = line_under_blur();
        t.set_tool(Tool::Select);
        t.on_input(&mut d, Input::Down(p(15.0, 50.0)), NO);
        t.on_input(&mut d, Input::Move(p(15.0, 52.0)), NO);
        let a = t.changed_area().unwrap_or_default();
        assert!(covers(a, r(30.0, 30.0, 70.0, 70.0)), "{a:?}");
        t.on_input(&mut d, Input::Up(p(15.0, 52.0)), NO);
        let (mut t, mut d) = line_under_blur();
        t.set_tool(Tool::Eraser);
        t.on_input(&mut d, Input::Down(p(15.0, 50.0)), NO);
        let a = t.changed_area().unwrap_or_default();
        assert!(covers(a, r(30.0, 30.0, 70.0, 70.0)), "{a:?}");
    }

    #[test]
    fn moving_what_is_in_front_of_a_blur_does_not() {
        let (mut t, mut d) = line_under_blur();
        t.set_tool(Tool::Shape(ShapeKind::Line));
        t.on_input(&mut d, Input::Down(p(40.0, 50.0)), NO);
        t.on_input(&mut d, Input::Up(p(60.0, 50.0)), NO);
        assert_eq!(d.objects().count(), 3);
        t.set_tool(Tool::Select);
        let _ = t.changed_area();
        t.on_input(&mut d, Input::Down(p(50.0, 50.0)), NO);
        t.on_input(&mut d, Input::Move(p(50.0, 52.0)), NO);
        let a = t.changed_area().unwrap_or_default();
        assert!(a.left > 30.0 && a.right < 70.0 && a.top > 30.0, "{a:?}");
    }

    #[test]
    fn undo_and_redo_change_only_what_their_step_drew() {
        let (mut t, mut d) = setup(Tool::Pen);
        t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO);
        t.on_input(&mut d, Input::Up(p(20.0, 10.0)), NO);
        let drawn = t.changed_area();
        assert!(drawn.is_some_and(|a| a.right < 40.0 && a.bottom < 40.0));
        t.undo(&mut d);
        assert_eq!(t.changed_area(), drawn);
        t.redo(&mut d);
        assert_eq!(t.changed_area(), drawn);
        // A crop changes what shows of the whole picture.
        d.set_crop(Some(snip_geometry::Rect {
            left: 0,
            top: 0,
            right: 50,
            bottom: 50,
        }));
        t.undo(&mut d);
        let a = t.changed_area().unwrap_or_default();
        assert_eq!((a.left, a.top, a.right, a.bottom), (0.0, 0.0, 100.0, 100.0));
    }

    #[test]
    fn grouped_undo_and_redo_merge_with_pending_damage_in_paint_order() {
        let (mut tools, mut doc) = setup(Tool::Pen);
        let marks: Vec<_> = (0..20)
            .map(|i| {
                let x = 10.0 * (i % 5) as f32;
                let y = 12.0 * (i / 5) as f32;
                Object::Redaction(crate::Redaction {
                    rect: RectF {
                        left: x,
                        top: y,
                        right: x + 3.,
                        bottom: y + 4.,
                    },
                })
            })
            .collect();
        doc.add_many(marks.clone());
        let pending = RectF {
            left: 80.,
            top: 70.,
            right: 90.,
            bottom: 80.,
        };
        for redo in [false, true] {
            tools.mark(pending);
            let mut expected = vec![pending];
            for i in 0..marks.len() {
                let at = if redo { i } else { marks.len() - 1 - i };
                add_part(&mut expected, bounds(&marks[at]));
            }
            let effect = if redo {
                tools.redo(&mut doc)
            } else {
                tools.undo(&mut doc)
            };
            assert_eq!(effect, Effect::Changed);
            assert!(tools.changed_areas().eq(expected));
        }
    }

    // ---------- Rotation ----------

    fn near(a: PointF, b: PointF, by: f32) -> bool {
        (a.x - b.x).abs() <= by && (a.y - b.y).abs() <= by
    }

    fn degrees(d: f32) -> f32 {
        d.to_radians()
    }

    /// A rectangle from 20,30 to 80,70 (centre 50,50, outline 4 px), selected, with the
    /// Select tool on. Its rotation handle is 20 DIPs (here pixels) above the outline's
    /// outer edge: at 50,8.
    fn selected_rectangle() -> (ToolState, Document) {
        let (mut t, d) = draw_rectangle(p(20.0, 30.0), p(80.0, 70.0));
        t.set_tool(Tool::Select);
        assert!(t.selected().is_some());
        (t, d)
    }

    /// The point `r` pixels from 50,50, `deg` degrees clockwise from straight up.
    fn around_centre(deg: f32, r: f32) -> PointF {
        let a = degrees(deg);
        p(50.0 + r * a.sin(), 50.0 - r * a.cos())
    }

    #[test]
    fn the_rotation_handle_sits_above_the_top_edge() {
        let (t, d) = selected_rectangle();
        let (handle, _) = crate::rotation_handle(&shape(&d), t.handle_scale());
        assert!(near(handle, p(50.0, 8.0), 1e-3), "{handle:?}");
        // At 150 %: 30 picture pixels.
        let (handle, _) = crate::rotation_handle(&shape(&d), 1.5);
        assert!(near(handle, p(50.0, -2.0), 1e-3), "{handle:?}");
    }

    #[test]
    fn rotation_is_one_undo_step() {
        let (mut t, mut d) = selected_rectangle();
        t.on_input(&mut d, Input::Down(p(50.0, 8.0)), NO);
        assert_eq!(
            t.on_input(&mut d, Input::Move(p(70.0, 20.0)), NO),
            Effect::Redraw
        );
        assert_eq!(
            t.on_input(&mut d, Input::Up(p(92.0, 50.0)), NO),
            Effect::Changed
        );
        assert_eq!(d.objects().count(), 1);
        let s = shape(&d);
        assert!((s.angle - degrees(90.0)).abs() < 1e-4, "{}", s.angle);
        // Turned, not moved or resized.
        assert_eq!((s.a, s.b), (p(20.0, 30.0), p(80.0, 70.0)));
        assert_eq!(t.undo(&mut d), Effect::Changed);
        assert_eq!(shape(&d).angle, 0.0);
        assert_eq!(t.undo(&mut d), Effect::Changed);
        assert_eq!(d.objects().count(), 0);
    }

    #[test]
    fn shift_snaps_to_15_degrees() {
        let (mut t, mut d) = selected_rectangle();
        t.on_input(&mut d, Input::Down(p(50.0, 8.0)), SHIFT);
        t.on_input(&mut d, Input::Move(around_centre(37.0, 42.0)), SHIFT);
        t.on_input(&mut d, Input::Up(around_centre(37.0, 42.0)), SHIFT);
        let s = shape(&d);
        assert!((s.angle - degrees(30.0)).abs() < 1e-4, "{}", s.angle);
        // Without Shift, the angle follows the pointer.
        let (mut t, mut d) = selected_rectangle();
        t.on_input(&mut d, Input::Down(p(50.0, 8.0)), NO);
        t.on_input(&mut d, Input::Up(around_centre(37.0, 42.0)), NO);
        assert!((shape(&d).angle - degrees(37.0)).abs() < 1e-4);
    }

    #[test]
    fn rotated_resize_keeps_the_far_corner() {
        let (mut t, mut d) = setup(Tool::Select);
        d.add(Object::Shape(Shape {
            kind: ShapeKind::Rectangle,
            a: p(20.0, 30.0),
            b: p(80.0, 70.0),
            outline: Color::default(),
            width: 4.0,
            fill: None,
            angle: degrees(30.0),
        }));
        let [_, top_right, _, bottom_left] = shape(&d).corners();
        // Select it by its outline (the top-right corner), then drag that corner.
        t.on_input(&mut d, Input::Down(top_right), NO);
        t.on_input(&mut d, Input::Up(top_right), NO);
        assert!(t.selected().is_some());
        let to = p(top_right.x + 15.0, top_right.y - 10.0);
        t.on_input(&mut d, Input::Down(top_right), NO);
        t.on_input(&mut d, Input::Move(to), NO);
        assert_eq!(t.on_input(&mut d, Input::Up(to), NO), Effect::Changed);
        let s = shape(&d);
        let [_, tr, _, bl] = s.corners();
        assert!(
            near(bl, bottom_left, 0.01),
            "{bl:?} moved from {bottom_left:?}"
        );
        assert!(near(tr, to, 0.01), "{tr:?} is not under the pointer {to:?}");
        assert!((s.angle - degrees(30.0)).abs() < 1e-6);
    }

    #[test]
    fn line_rotation_turns_the_ends() {
        let (mut t, mut d) = setup(Tool::Shape(ShapeKind::Line));
        t.on_input(&mut d, Input::Down(p(0.0, 0.0)), NO);
        t.on_input(&mut d, Input::Up(p(100.0, 0.0)), NO);
        t.set_tool(Tool::Select);
        // The handle: 20 px from the outline (2 px) on the line's upper side, at its middle.
        let (handle, _) = crate::rotation_handle(&shape(&d), 1.0);
        assert!(near(handle, p(50.0, -22.0), 1e-3), "{handle:?}");
        t.on_input(&mut d, Input::Down(handle), NO);
        t.on_input(&mut d, Input::Move(p(90.0, -10.0)), NO);
        t.on_input(&mut d, Input::Up(p(90.0, 0.0)), NO);
        let s = shape(&d);
        assert!(near(s.a, p(50.0, -50.0), 1e-3), "{:?}", s.a);
        assert!(near(s.b, p(50.0, 50.0), 1e-3), "{:?}", s.b);
        assert_eq!(s.angle, 0.0, "lines have no angle");
    }

    #[test]
    fn blurs_have_no_rotation_handle() {
        let (mut t, mut d) = setup(Tool::Blur);
        t.on_input(&mut d, Input::Down(p(20.0, 30.0)), NO);
        t.on_input(&mut d, Input::Up(p(80.0, 70.0)), NO);
        t.set_tool(Tool::Select);
        // Where a shape's handle would be: nothing to take hold of.
        assert!(!t.grabs(&d, p(50.0, 10.0)));
        assert!(t.grabs(&d, p(50.0, 50.0)));
    }

    #[test]
    fn select_takes_hold_of_shapes_and_blurs_only() {
        let (mut t, mut d) = selected_rectangle();
        assert!(t.grabs(&d, p(50.0, 8.0)), "the rotation handle");
        assert!(t.grabs(&d, p(80.0, 70.0)), "a corner");
        assert!(t.grabs(&d, p(50.0, 30.0)), "the outline");
        assert!(!t.grabs(&d, p(50.0, 50.0)), "inside an unfilled rectangle");
        t.set_tool(Tool::Pen);
        t.on_input(&mut d, Input::Down(p(5.0, 90.0)), NO);
        t.on_input(&mut d, Input::Up(p(60.0, 90.0)), NO);
        t.set_tool(Tool::Select);
        assert!(!t.grabs(&d, p(30.0, 90.0)), "a stroke");
        t.set_tool(Tool::Pen);
        assert!(!t.grabs(&d, p(50.0, 30.0)), "a drawing tool takes nothing");
    }

    #[test]
    fn rotating_marks_the_turned_shape() {
        let (mut t, mut d) = selected_rectangle();
        let _ = t.changed_area();
        t.on_input(&mut d, Input::Down(p(50.0, 8.0)), NO);
        t.on_input(&mut d, Input::Move(around_centre(45.0, 42.0)), NO);
        let a = t.changed_area().unwrap_or_default();
        // Turned 45 deg, the 60 x 40 rectangle's corners reach 50 + 50 * cos(45 - 33.7).
        let reach = 36.06 * degrees(45.0 - 33.69).cos() + 2.0;
        assert!(a.right >= 50.0 + reach - 0.5, "{a:?}");
        assert!(a.top <= 50.0 - reach + 0.5, "{a:?}");
    }

    /// As Snipping Tool's shape keyboard: the arrows move the selected shape, Alt and the
    /// arrows turn it, Shift and the arrows change its width or height; a key held down
    /// (Windows' repeats) is one undo step, each new press another.
    #[test]
    fn keys_move_turn_and_resize_the_selected_shape() {
        let (mut t, mut d) = selected_rectangle();
        // A drag under way: the keys wait.
        t.on_input(&mut d, Input::Down(p(50.0, 30.0)), NO);
        assert_eq!(
            t.key_edit(&mut d, KeyEdit::Move { dx: 1.0, dy: 0.0 }, false),
            Effect::None
        );
        t.on_input(&mut d, Input::Cancel, NO);
        let _ = t.changed_area();
        assert_eq!(
            t.key_edit(&mut d, KeyEdit::Move { dx: 1.0, dy: 0.0 }, false),
            Effect::Changed
        );
        let s = shape(&d);
        assert_eq!((s.a, s.b), (p(21.0, 30.0), p(81.0, 70.0)));
        let a = t.changed_area().unwrap_or_default();
        assert!(a.left <= 18.0 && a.right >= 83.0, "{a:?}");
        // Held: the repeats join the press's step.
        t.key_edit(&mut d, KeyEdit::Move { dx: 0.0, dy: 10.0 }, true);
        t.key_edit(&mut d, KeyEdit::Move { dx: 0.0, dy: 10.0 }, true);
        assert_eq!(shape(&d).a, p(21.0, 50.0));
        d.undo();
        assert_eq!(
            shape(&d).a,
            p(20.0, 30.0),
            "one step for the press and its repeats"
        );
        d.redo();
        // A new press is a step of its own.
        t.key_edit(&mut d, KeyEdit::Resize { dw: 5.0, dh: 0.0 }, false);
        let s = shape(&d);
        assert_eq!(
            (s.a, s.b),
            (p(21.0, 50.0), p(86.0, 90.0)),
            "wider by 5, left edge kept"
        );
        t.key_edit(
            &mut d,
            KeyEdit::Resize {
                dw: 0.0,
                dh: -100.0,
            },
            false,
        );
        let s = shape(&d);
        assert!(
            (s.b.y - s.a.y - MIN_SHAPE_DRAG).abs() < 1e-3,
            "never below the smallest shape"
        );
        d.undo();
        assert_eq!(shape(&d).b, p(86.0, 90.0));
        t.key_edit(&mut d, KeyEdit::Rotate { degrees: 15.0 }, false);
        assert!((shape(&d).angle - degrees(15.0)).abs() < 1e-5);
        // Turned, a resize follows the shape's own sides: its top-left corner stays put.
        let corner = shape(&d).corners()[0];
        t.key_edit(&mut d, KeyEdit::Resize { dw: 10.0, dh: 0.0 }, false);
        let s = shape(&d);
        assert!(near(s.corners()[0], corner, 1e-3), "{:?}", s.corners());
        assert!((s.b.x - s.a.x - 75.0).abs() < 1e-3, "{s:?}");
        assert!((s.angle - degrees(15.0)).abs() < 1e-5);
        // Nothing selected: the keys do nothing.
        t.set_tool(Tool::Pen);
        assert_eq!(
            t.key_edit(&mut d, KeyEdit::Move { dx: 1.0, dy: 0.0 }, false),
            Effect::None
        );
    }

    #[test]
    fn keys_move_and_resize_a_blur_and_only_move_a_black_box() {
        let (mut t, mut d) = setup(Tool::Blur);
        t.on_input(&mut d, Input::Down(p(10.0, 10.0)), NO);
        t.on_input(&mut d, Input::Up(p(40.0, 30.0)), NO);
        t.key_edit(&mut d, KeyEdit::Move { dx: -1.0, dy: 0.0 }, false);
        t.key_edit(&mut d, KeyEdit::Resize { dw: 0.0, dh: 10.0 }, false);
        t.key_edit(&mut d, KeyEdit::Rotate { degrees: 15.0 }, false);
        match d.objects().next() {
            Some((_, Object::Blur(b))) => assert_eq!(b.rect, r(9.0, 10.0, 39.0, 40.0)),
            other => panic!("{other:?}"),
        }
        let id = d.add(Object::Redaction(Redaction {
            rect: r(50.0, 50.0, 60.0, 60.0),
        }));
        t.set_tool(Tool::Select);
        t.on_input(&mut d, Input::Down(p(55.0, 55.0)), NO);
        t.on_input(&mut d, Input::Up(p(55.0, 55.0)), NO);
        assert_eq!(t.selected(), Some(id));
        assert_eq!(
            t.key_edit(&mut d, KeyEdit::Resize { dw: 5.0, dh: 5.0 }, false),
            Effect::None
        );
        t.key_edit(&mut d, KeyEdit::Move { dx: 0.0, dy: 1.0 }, false);
        assert_eq!(
            d.get(id),
            Some(&Object::Redaction(Redaction {
                rect: r(50.0, 51.0, 60.0, 61.0),
            }))
        );
    }
}
