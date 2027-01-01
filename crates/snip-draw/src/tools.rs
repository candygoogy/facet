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
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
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
    #[default]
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
#[derive(Debug, Clone, Copy, Default, PartialEq)]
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
    pub(crate) fn blur_look(self) -> Option<BlurLook> {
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
pub(crate) const MIN_POINT_DISTANCE: f32 = 1.0;

/// How far from an object, in picture pixels, a press still lands on it.
pub(crate) const HIT_TOLERANCE: f32 = 4.0;

/// The smallest shape the Shapes tool adds, in picture pixels of drag.
pub(crate) const MIN_SHAPE_DRAG: f32 = 3.0;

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
            Some(Active::Ignored | Active::Erasing) => {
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
                    let (a, b) = blur_corners(bl.rect);
                    (a, b, &FOUR_CORNERS)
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

fn blur_corners(rect: RectF) -> (PointF, PointF) {
    let r = upright(rect);
    (
        PointF {
            x: r.left,
            y: r.top,
        },
        PointF {
            x: r.right,
            y: r.bottom,
        },
    )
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
            let (a, b) = blur_corners(bl.rect);
            let (a, b) = move_corners(a, b, handle, dx, dy);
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
mod tests;
