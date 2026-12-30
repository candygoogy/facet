//! A draft stays outside the document, including its cursor and range selection.
//! Committing a draft creates a single undo step.
use super::{
    ControlId, Effect, FlyoutKind, Held, Markup, Object, Point, PointF, Rect, RectF, flyout,
};
pub(super) use selection::Click;
use selection::SelectionUnit;
use snip_draw::{LetterStyle, ObjectId, PALETTE, TextBox};
use snip_render::{CaptionCaret, FormatAction, FormatBar, FormatMenu, caption_hit, caption_size};
use std::ops::Range;
use std::time::Instant;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT,
};

mod context;
mod guides;
mod history;
mod motion;
pub(super) use motion::FrameFade;
mod placement;
mod resize;
use history::{Edit, History};
mod selection;
use resize::{Edge, Resize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LabelCursor {
    Text,
    Handle(snip_geometry::Handle),
}

#[derive(Debug, Clone)]
pub(super) struct Draft {
    history: History,
    id: Option<ObjectId>,
    anchor: PointF,
    clip: Rect,
    label: TextBox,
    cursor: CaptionCaret,
    mark: usize,
    high: Option<u16>,
    /// Cut only this draft's current selection after the clipboard accepts it.
    cut_on_copy: bool,
    drag: Option<Drag>,
    last_click: Option<Click>,
}

#[derive(Debug, Clone, Copy)]
enum Grip {
    Select,
    Move,
    Rotate,
    Resize(Edge),
}

#[derive(Debug, Clone)]
enum Drag {
    Create { start: PointF },
    Select { last: PointF, unit: SelectionUnit },
    Move { start: PointF, rect: RectF },
    Rotate { start: PointF, angle: f32 },
    Resize(Resize),
}

fn place_text(label: &mut TextBox, anchor: PointF, clip: Rect, width: f32, height: f32) {
    guides::place(label, anchor, clip, width, height);
}

impl Draft {
    fn layout(&mut self) {
        let (width, height) = caption_size(&self.label, self.clip.width() as f32);
        self.place(width, height.max(self.label.min_height));
    }

    fn place(&mut self, width: f32, height: f32) {
        place_text(&mut self.label, self.anchor, self.clip, width, height);
    }

    fn preview(&self, scale: f32) -> TextBox {
        let mut preview = self.label.clone();
        preview.caret = Some(self.cursor.offset);
        preview.caret_trailing = self.cursor.trailing;
        preview.selection = Some(self.mark);
        preview.handle_scale = scale;
        guides::feedback(&mut preview, self.clip, self.drag.as_ref());
        preview
    }

    fn range(&self) -> Range<usize> {
        self.mark.min(self.cursor.offset)..self.mark.max(self.cursor.offset)
    }

    fn can_delete(&self, back: bool) -> bool {
        !self.range().is_empty()
            || if back {
                self.cursor.offset > 0
            } else {
                self.cursor.offset < self.label.text.len()
            }
    }

    fn insertion(&self) -> LetterStyle {
        let i = if self.cursor.offset >= self.mark && self.cursor.offset != 0 {
            self.cursor.offset - 1
        } else {
            self.cursor.offset
        };
        self.label.style_at(i)
    }

    fn insert(&mut self, value: &str, style: LetterStyle) {
        self.last_click = None;
        self.drag = None;
        let range = self.range();
        let cursor = range.start + value.len();
        self.label.replace_text(range, value, style);
        self.cursor = if value.is_empty() || value.ends_with('\n') {
            CaptionCaret::at(cursor)
        } else {
            CaptionCaret::after(cursor)
        };
        self.mark = cursor;
    }

    fn character(&mut self, unit: u16, style: LetterStyle) -> bool {
        if (0xd800..=0xdbff).contains(&unit) {
            self.high = Some(unit);
            return false;
        }
        let ch = if (0xdc00..=0xdfff).contains(&unit) {
            self.high
                .take()
                .and_then(|high| char::decode_utf16([high, unit]).next()?.ok())
        } else {
            self.high = None;
            char::from_u32(u32::from(unit))
        };
        let Some(ch) = ch.filter(|c| !c.is_control()) else {
            return false;
        };
        self.checkpoint(Edit::Typing, style);
        if ch.is_whitespace() {
            self.history.split();
        }
        self.insert(ch.encode_utf8(&mut [0; 4]), style);
        true
    }

    fn drag(&mut self, at: PointF, snap: bool, scale: f32) -> bool {
        let Some(drag) = &mut self.drag else {
            return false;
        };
        match drag {
            Drag::Select { last, unit } => {
                if *last == at {
                    return false;
                }
                *last = at;
                let next = unit.extend(&self.label, self.mark, at);
                if (self.mark, self.cursor) == next {
                    return false;
                }
                // A tiny wobble can switch glyph edges at the same insertion
                // point. It should not cancel the next double or triple click.
                if (self.mark, self.cursor.offset) != (next.0, next.1.offset) {
                    self.last_click = None;
                }
                (self.mark, self.cursor) = next;
            }
            Drag::Create { start } => {
                let end_x = at.x.clamp(self.clip.left as f32, self.clip.right as f32);
                let end_y = at.y.clamp(self.clip.top as f32, self.clip.bottom as f32);
                let width = (end_x - start.x).abs();
                let height = (end_y - start.y).abs();
                // Ignore small movements independently on each axis.
                let wrap = (width >= 6. * scale).then_some(width.max(self.label.em()));
                let min_height = if height >= 6. * scale { height } else { 0. };
                let anchor = PointF {
                    x: if wrap.is_some() {
                        start.x.min(end_x)
                    } else {
                        start.x
                    },
                    y: if min_height > 0. {
                        start.y.min(end_y)
                    } else {
                        start.y
                    },
                };
                if wrap == self.label.wrap
                    && min_height == self.label.min_height
                    && anchor == self.anchor
                {
                    return false;
                }
                self.label.wrap = wrap;
                self.label.min_height = min_height;
                self.anchor = anchor;
                self.layout();
            }
            Drag::Move { start, rect } => {
                let r = *rect;
                self.anchor = PointF {
                    x: r.left + (at.x - start.x),
                    y: r.top + (at.y - start.y),
                };
                guides::align(&mut self.anchor, &self.label, self.clip, scale, r);
                self.place(r.right - r.left, r.bottom - r.top);
            }
            Drag::Rotate { start, angle } => {
                let centre = self.label.frame().centre();
                let bearing = |p: PointF| (p.x - centre.x).atan2(centre.y - p.y);
                let a = *angle + (bearing(at) - bearing(*start));
                self.label.angle = if *start == at {
                    *angle
                } else {
                    guides::turn(a, snap)
                };
            }
            Drag::Resize(resize) => {
                let Some((anchor, width, height)) =
                    resize.update(&mut self.label, at, self.clip, snap)
                else {
                    return false;
                };
                self.anchor = anchor;
                self.place(width, height);
            }
        }
        true
    }

    fn grip(&self, at: PointF, scale: f32) -> Option<Grip> {
        let shape = self.label.edit_frame(scale);
        let r = RectF {
            left: shape.a.x,
            top: shape.a.y,
            right: shape.b.x,
            bottom: shape.b.y,
        };
        let p = self.label.local(at);
        let (grab, turn) = self.label.edit_handles(scale);
        let middle = shape.centre().x;
        let target = if p.x < middle { grab } else { turn };
        // The two halves meet at the centre, including the divider.
        let dx = if p.x < middle {
            target.x - p.x
        } else {
            p.x - target.x
        };
        if dx.max(0.).hypot(p.y - target.y) <= 12. * scale {
            return Some(if p.x < middle {
                Grip::Move
            } else {
                Grip::Rotate
            });
        }
        // Keep the first and last letters selectable. The remaining padding
        // inside and outside each edge gives the frame a continuous hit area.
        if contains(self.label.rect.grow(scale), p) {
            return Some(Grip::Select);
        }
        if !contains(r.grow(8. * scale), p) {
            return None;
        }
        let right = p.x >= shape.centre().x;
        let bottom = p.y >= shape.centre().y;
        let dx = (p.x - if right { r.right } else { r.left }).abs();
        let dy = (p.y - if bottom { r.bottom } else { r.top }).abs();
        // Keep the middle grip reachable even at the smallest font size.
        if dx <= (9. * scale).min((r.right - r.left) * 0.35)
            && dy <= (9. * scale).min((r.bottom - r.top) * 0.35)
        {
            return Some(Grip::Resize(Edge::Corner { right, bottom }));
        }
        if dx <= 6. * scale {
            return Some(Grip::Resize(Edge::Width { right }));
        }
        if dy <= 6. * scale {
            return Some(Grip::Resize(Edge::Height { bottom }));
        }
        Some(Grip::Move)
    }
}

fn contains(r: RectF, p: PointF) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

impl Draft {
    fn cursor_for(&self, grip: Grip) -> LabelCursor {
        use snip_geometry::Handle;
        let axis = match grip {
            Grip::Select => return LabelCursor::Text,
            Grip::Move | Grip::Rotate => return LabelCursor::Handle(Handle::Body),
            Grip::Resize(Edge::Width { .. }) => 0,
            Grip::Resize(Edge::Height { .. }) => 2,
            Grip::Resize(Edge::Corner { right, bottom }) => {
                if right == bottom {
                    1
                } else {
                    3
                }
            }
        };
        let turn = (self.label.angle / std::f32::consts::FRAC_PI_4).round() as i32;
        LabelCursor::Handle(
            [Handle::E, Handle::SE, Handle::N, Handle::NE][(axis + turn).rem_euclid(4) as usize],
        )
    }
}

impl Markup {
    /// Hold the press cursor through the drag, even across a grip or toolbar.
    pub(crate) fn held_label_cursor(&self) -> Option<LabelCursor> {
        if !matches!(self.held, Some(super::Held::Label)) {
            return None;
        }
        let d = self.draft.as_ref()?;
        let grip = match d.drag.as_ref()? {
            Drag::Select { .. } | Drag::Create { .. } => Grip::Select,
            Drag::Move { .. } => Grip::Move,
            Drag::Rotate { .. } => Grip::Rotate,
            Drag::Resize(resize) => Grip::Resize(resize.edge),
        };
        Some(d.cursor_for(grip))
    }

    pub(crate) fn grip_tip_at(&self, p: Point, at: PointF) -> Option<super::TipTarget> {
        let d = self.draft.as_ref()?;
        let text = match d.grip(at, self.tools.handle_scale())? {
            Grip::Select => return None,
            Grip::Move => "Move text box",
            Grip::Rotate => "Rotate (Shift for 15° steps)",
            Grip::Resize(Edge::Corner { .. }) => "Resize box (Shift to scale text)",
            Grip::Resize(Edge::Width { .. }) => "Resize width and wrap text",
            Grip::Resize(Edge::Height { .. }) => "Resize height",
        };
        Some(super::TipTarget::Grip(p, text))
    }

    pub(crate) fn label_handle(&self, at: PointF) -> Option<snip_geometry::Handle> {
        let d = self.draft.as_ref()?;
        match d.cursor_for(d.grip(at, self.tools.handle_scale())?) {
            LabelCursor::Handle(h) => Some(h),
            LabelCursor::Text => None,
        }
    }

    pub(crate) fn update_handle_scale(&mut self, scale: f32) {
        let old = self.tools.handle_scale();
        self.tools.set_handle_scale(scale);
        if self.tools.handle_scale() != old && self.editing_label() {
            self.show_label(false);
        }
    }

    pub(crate) fn editing_label(&self) -> bool {
        self.draft.is_some()
    }

    pub(crate) fn label_modified(&self) -> bool {
        self.draft
            .as_ref()
            .is_some_and(|d| match d.id.and_then(|id| self.doc.get(id)) {
                Some(Object::Text(original)) => original != &d.label,
                _ => !d.label.text.trim().is_empty(),
            })
    }

    pub(crate) fn label_stamp(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        if !self.label_modified() {
            return 0;
        }
        let Some(d) = &self.draft else {
            return 0;
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        1u8.hash(&mut h);
        d.id.map(|id| id.0).hash(&mut h);
        let l = &d.label;
        l.text.hash(&mut h);
        for v in [
            l.rect.left,
            l.rect.top,
            l.rect.right,
            l.rect.bottom,
            l.angle,
            l.min_height,
        ] {
            v.to_bits().hash(&mut h);
        }
        l.wrap.map(f32::to_bits).hash(&mut h);
        (l.alignment as u8).hash(&mut h);
        l.plain.hash(&mut h);
        let hash_style = |s: &LetterStyle, h: &mut std::collections::hash_map::DefaultHasher| {
            s.family.hash(h);
            s.size.hash(h);
            [s.color.r, s.color.g, s.color.b, s.color.a].hash(h);
            s.highlight.map(|c| [c.r, c.g, c.b, c.a]).hash(h);
            s.bold.hash(h);
            s.italic.hash(h);
            s.underline.hash(h);
        };
        hash_style(&l.style, &mut h);
        l.changes.len().hash(&mut h);
        for (at, style) in &l.changes {
            at.hash(&mut h);
            hash_style(style, &mut h);
        }
        h.finish()
    }

    pub(crate) fn on_format_bar(&self, p: Point) -> bool {
        self.flyout
            .as_ref()
            .is_some_and(|f| matches!(f.kind, FlyoutKind::Caption(_)) && f.rect.contains(p))
    }

    pub(crate) fn keeps_label(&self, p: Point, at: PointF) -> bool {
        self.caption_menu_open()
            || self.on_format_bar(p)
            // Disabled history buttons still belong to the draft. Finishing
            // it here could enable a document command under the same press.
            || self.shown_toolbar().is_some_and(|bar| {
                bar.controls.iter().any(|c| {
                    matches!(c.id, ControlId::AddText | ControlId::Undo | ControlId::Redo)
                        && c.rect.contains(p)
                })
            })
            || !self.over_controls(p)
                && self
                    .draft
                    .as_ref()
                    .is_some_and(|d| d.grip(at, self.tools.handle_scale()).is_some())
    }

    pub(super) fn begin_label(&mut self, p: Point, at: PointF, clip: Rect, shift: bool) -> Effect {
        let scale = self.tools.handle_scale();
        self.format.menu = FormatMenu::Closed;
        self.format.typed_size = None;
        if let Some(d) = &mut self.draft
            && let Some(grip) = d.grip(at, scale)
        {
            d.history.split();
            if !matches!(grip, Grip::Select) {
                d.begin_gesture(self.format.style);
            }
            let previous = d.last_click.take();
            d.drag = Some(match grip {
                Grip::Select => {
                    let drag = d.select(p, at, shift, previous);
                    self.format.style = d.insertion();
                    drag
                }
                Grip::Move => Drag::Move {
                    start: at,
                    rect: d.label.rect,
                },
                Grip::Rotate => Drag::Rotate {
                    start: at,
                    angle: d.label.angle,
                },
                Grip::Resize(edge) => Drag::Resize(Resize::new(&d.label, edge, at, clip, scale)),
            });
            return self.show_label(false);
        }
        let previous = self.finish_label(true);
        let existing = self.doc.objects().rev().find_map(|(id, o)| {
            let Object::Text(t) = o else { return None };
            contains(t.rect, t.local(at)).then(|| (id, t.clone()))
        });
        let (id, label, cursor) = if let Some((id, t)) = existing {
            let cursor = caption_hit(&t, at).position();
            self.format = FormatBar {
                style: t.style_at(cursor.offset),
                align: t.alignment,
                plain: t.plain,
                ..Default::default()
            };
            (Some(id), t, cursor)
        } else {
            (
                None,
                TextBox {
                    rect: RectF {
                        left: at.x,
                        top: at.y,
                        right: at.x,
                        bottom: at.y,
                    },
                    style: self.format.style,
                    alignment: self.format.align,
                    plain: self.format.plain,
                    ..Default::default()
                },
                CaptionCaret::default(),
            )
        };
        let anchor = PointF {
            x: label.rect.left,
            y: label.rect.top,
        };
        let drag = Some(if id.is_some() {
            Drag::Select {
                last: at,
                unit: SelectionUnit::Character,
            }
        } else {
            Drag::Create { start: at }
        });
        self.draft = Some(Draft {
            history: History::default(),
            id,
            anchor,
            clip,
            label,
            cursor,
            mark: cursor.offset,
            high: None,
            cut_on_copy: false,
            last_click: (id.is_some() && !shift).then(|| Click::first(p, Instant::now())),
            drag,
        });
        let effect = self.show_label(id.is_none());
        if previous == Effect::Changed {
            previous
        } else {
            effect
        }
    }

    pub(super) fn drag_label(&mut self, at: PointF, shift: bool, up: bool) -> Effect {
        let Some(d) = &mut self.draft else {
            return Effect::None;
        };
        let changed = d.drag(at, shift, self.tools.handle_scale());
        let releasing_handle = up
            && matches!(
                d.drag,
                Some(Drag::Move { .. } | Drag::Resize(_) | Drag::Rotate { .. })
            );
        if up {
            d.end_gesture();
            d.drag = None;
        }
        if changed || releasing_handle {
            self.format.style = d.insertion();
            self.show_label(false)
        } else {
            Effect::None
        }
    }

    pub(super) fn end_label_drag(&mut self) -> Effect {
        let Some(d) = self.draft.as_mut() else {
            return Effect::None;
        };
        if d.drag.take().is_none() {
            return Effect::None;
        }
        d.end_gesture();
        self.format.style = d.insertion();
        self.show_label(false)
    }

    fn show_label(&mut self, layout: bool) -> Effect {
        self.sync_format_bar();
        let (undo, redo) = self.history_buttons();
        if let Some(b) = self.shown_toolbar_mut() {
            for c in &mut b.controls {
                let enabled = match c.id {
                    ControlId::Undo => undo,
                    ControlId::Redo => redo,
                    _ => continue,
                };
                if !enabled {
                    c.state = snip_render::ControlState::Disabled;
                } else if c.state == snip_render::ControlState::Disabled {
                    c.state = snip_render::ControlState::Normal;
                }
            }
        }
        let Some(d) = self.draft.as_mut() else {
            return Effect::None;
        };
        // A new selection, edit or undo retires a pending Cut.
        d.cut_on_copy = false;
        if layout {
            d.layout();
        }
        self.font_preview = None;
        let preview = d.preview(self.tools.handle_scale());
        self.tools.preview_text(&self.doc, d.id, preview);
        self.absorb(Effect::Redraw, None)
    }
    pub(super) fn sync_format_bar(&mut self) {
        let (Some(previous), Some(bounds), Some(bar)) =
            (&self.flyout, self.format_bounds, self.shown_toolbar())
        else {
            return;
        };
        let kind = FlyoutKind::Caption(self.format);
        if !matches!(previous.kind, FlyoutKind::Caption(_))
            || (previous.kind == kind && previous.scale_percent == bar.scale_percent)
        {
            return;
        }
        let mut next = flyout(
            kind,
            bar.rect,
            bounds,
            bar.scale_percent,
            self.tools.style(),
        );
        if self.caption_shifted && self.format.menu == FormatMenu::Closed {
            next.keep_format_position(previous);
        }
        self.flyout = Some(next);
    }

    pub(crate) fn open_format_bar(&mut self, layout: &super::Layout) {
        let Some(bar) = self.shown_toolbar() else {
            return;
        };
        let anchor = bar.rect;
        if self.format_bounds.is_none() && self.draft.is_none() {
            self.format.style.size =
                (28. * self.tools.handle_scale()).round().clamp(12., 96.) as u16;
        }
        self.format.typed_size = None;
        self.format_bounds = Some(super::monitor_bounds(layout, anchor));
        self.format.menu = FormatMenu::Closed;
        self.show_flyout(FlyoutKind::Caption(self.format), anchor, layout);
    }

    pub(super) fn format_click(&mut self, id: ControlId) -> Effect {
        use FormatAction::*;
        if let Some(d) = &mut self.draft {
            d.last_click = None;
        }
        let menu = self.format.menu;
        self.format.font_prefix = 0;
        self.format.menu = FormatMenu::Closed;
        self.format.typed_size = None;
        let mut style = self.format.style;
        let action = match id {
            ControlId::Format(FontPage(step)) => {
                self.format.menu = FormatMenu::Font;
                self.font_page(step);
                return Effect::Redraw;
            }
            ControlId::Format(Open(m)) => {
                if m != menu {
                    self.format.menu = m;
                    if m == FormatMenu::Font {
                        self.format.font_index = snip_render::caption_fonts()
                            .iter()
                            .position(|name| name == style.family)
                            .unwrap_or_default();
                    }
                }
                self.sync_format_bar();
                return Effect::Redraw;
            }
            ControlId::Format(cmd) => Some(cmd),
            ControlId::Swatch(_) => None,
            _ => return Effect::None,
        };
        let swatch = if let ControlId::Swatch(i) = id {
            PALETTE.get(i as usize).map(|p| p.color)
        } else {
            None
        };
        let before = style;
        let apply = |s: &mut LetterStyle| match action {
            Some(Bold) => s.bold = !before.bold,
            Some(Italic) => s.italic = !before.italic,
            Some(Underline) => s.underline = !before.underline,
            Some(Font(index)) => {
                if let Some(name) = snip_render::caption_fonts().get(index as usize) {
                    s.family = name;
                }
            }
            Some(Size(size)) => s.size = size,
            Some(Step(n)) => s.size = (s.size as i32 + i32::from(n)).clamp(8, 256) as u16,
            None if menu == FormatMenu::Ink => s.color = swatch.unwrap_or(s.color),
            None if menu == FormatMenu::Marker => s.highlight = swatch,
            _ => {}
        };
        apply(&mut style);
        self.format.style = style;
        match action {
            Some(Outline) => self.format.plain = !self.format.plain,
            Some(Align(a)) => self.format.align = a,
            _ => {}
        }
        if let Some(d) = &mut self.draft {
            let prior = history::State::new(d, before);
            d.label.alignment = self.format.align;
            d.label.plain = self.format.plain;
            let range = d.range();
            if !range.is_empty() || d.label.text.is_empty() {
                d.label.format(range, apply);
            } else if matches!(action, Some(Step(_) | Size(_) | Font(_))) {
                d.label.format(0..d.label.text.len(), apply);
            }
            d.finish_format(prior, style);
        }
        self.show_label(true);
        Effect::Redraw
    }

    pub(crate) fn format_field(&self) -> bool {
        matches!(self.format.menu, FormatMenu::Font | FormatMenu::Size)
            && matches!(
                self.flyout.as_ref().map(|f| f.kind),
                Some(FlyoutKind::Caption(_))
            )
    }

    pub(crate) fn format_wheel(&mut self, delta: i32) -> bool {
        if !self.format_field() || self.format.menu != FormatMenu::Font || delta == 0 {
            return false;
        }
        self.clear_font_preview();
        self.font_page(if delta > 0 { -1 } else { 1 });
        true
    }

    fn font_page(&mut self, step: i8) {
        self.format.font_prefix = 0;
        let count = snip_render::caption_fonts().len();
        let pages = count.div_ceil(9);
        let at = (self.format.font_index / 9) as isize;
        self.format.font_index = (at + isize::from(step)).rem_euclid(pages as isize) as usize * 9;
        self.sync_format_bar();
    }

    fn field_key(&mut self, vk: u16) -> Effect {
        use FormatAction::*;
        let fonts = self.format.menu == FormatMenu::Font;
        match vk {
            k if k == VK_ESCAPE.0 => {
                self.format.menu = FormatMenu::Closed;
                self.format.typed_size = None;
            }
            k if k == VK_RETURN.0 => {
                let cmd = if fonts {
                    Font(self.format.font_index as u32)
                } else {
                    Size(
                        self.format
                            .typed_size
                            .unwrap_or(self.format.style.size)
                            .clamp(8, 256),
                    )
                };
                return self.format_click(ControlId::Format(cmd));
            }
            k if k == VK_BACK.0 && fonts => {
                self.format.font_prefix = self.format.font_prefix.saturating_sub(1);
            }
            k if k == VK_BACK.0 => {
                self.format.typed_size = self.format.typed_size.map(|n| n / 10).filter(|n| *n != 0);
            }
            0x21 | 0x22 if fonts => self.font_page(if vk == 0x21 { -1 } else { 1 }),
            0x25..=0x28 => {
                let inc = vk == VK_DOWN.0 || vk == VK_RIGHT.0;
                if fonts {
                    self.format.font_prefix = 0;
                    let len = snip_render::caption_fonts().len();
                    self.format.font_index =
                        (self.format.font_index + if inc { 1 } else { len - 1 }) % len;
                } else {
                    let n = self.format.typed_size.unwrap_or(self.format.style.size);
                    self.format.typed_size = Some(
                        if vk == VK_DOWN.0 || vk == VK_LEFT.0 {
                            n.saturating_sub(1)
                        } else {
                            n + 1
                        }
                        .clamp(8, 256),
                    );
                }
            }
            _ => return Effect::None,
        }
        self.sync_format_bar();
        Effect::Redraw
    }

    pub(crate) fn label_char(&mut self, unit: u16) -> Effect {
        if self.caption_menu_open()
            || (std::mem::take(&mut self.menu_space) && unit == u16::from(b' '))
        {
            return Effect::None;
        }
        self.clear_font_preview();
        if self.format_field() {
            if self.format.menu == FormatMenu::Size && (48..=57).contains(&unit) {
                let n = self.format.typed_size.unwrap_or(0) * 10 + unit - 48;
                self.format.typed_size = Some(if n > 999 { unit - 48 } else { n });
            } else if self.format.menu == FormatMenu::Font
                && let Some(ch) = char::from_u32(u32::from(unit)).filter(|c| !c.is_control())
            {
                let fonts = snip_render::caption_fonts();
                let matched = self.format.font_prefix;
                let current = &fonts[self.format.font_index];
                // Keep only the matching prefix length. Names come from the system
                // list, and the query never becomes part of the caption.
                let matches = |name: &str, count: usize| {
                    let prefix = current.chars().take(count).chain(std::iter::once(ch));
                    name.chars()
                        .take(count + 1)
                        .flat_map(char::to_lowercase)
                        .eq(prefix.flat_map(char::to_lowercase))
                };
                if let Some(i) = fonts.iter().position(|name| matches(name, matched)) {
                    self.format.font_index = i;
                    self.format.font_prefix += 1;
                } else if let Some(i) = (1..=fonts.len())
                    .map(|n| (self.format.font_index + n) % fonts.len())
                    .find(|&i| matches(&fonts[i], 0))
                {
                    self.format.font_index = i;
                    self.format.font_prefix = 1;
                }
            } else {
                return Effect::None;
            }
            self.sync_format_bar();
            return Effect::Redraw;
        }
        if self
            .draft
            .as_mut()
            .is_some_and(|d| d.character(unit, self.format.style))
        {
            self.format.menu = FormatMenu::Closed;
            self.show_label(true)
        } else {
            Effect::None
        }
    }

    pub(crate) fn take_caption_copy(&mut self) -> Option<String> {
        self.caption_copy.take()
    }

    /// Called only on success for the latest caption copy.
    pub(crate) fn caption_copied(&mut self) -> Effect {
        let Some(d) = &mut self.draft else {
            return Effect::None;
        };
        if !std::mem::take(&mut d.cut_on_copy) || d.range().is_empty() {
            return Effect::None;
        }
        d.checkpoint(Edit::Single, self.format.style);
        d.insert("", self.format.style);
        self.show_label(true)
    }

    pub(crate) fn label_key(
        &mut self,
        vk: u16,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) -> Option<Effect> {
        self.clear_font_preview();
        // AltGr comes through as Ctrl+Alt. A field accepts translated input
        // even before there is a caption, so never forward it as a shortcut.
        if ctrl && alt && self.format_field() {
            return Some(Effect::None);
        }
        if self.format_field() && !alt {
            if !ctrl {
                return Some(self.field_key(vk));
            }
            if vk == u16::from(b'A') {
                self.format.font_prefix = 0;
                self.format.typed_size = None;
                self.sync_format_bar();
                return Some(Effect::Redraw);
            }
            if matches!(vk, 0x43 | 0x58 | 0x56) {
                return Some(Effect::None);
            }
        }
        if ctrl && !alt && self.editing_label() && matches!(vk, 0x5a | 0x59) {
            return Some(self.label_history(shift || vk == 0x59));
        }
        let d = self.draft.as_mut()?;
        d.last_click = None;
        if ctrl {
            d.history.split();
        }
        if alt && !ctrl {
            return None;
        }
        if ctrl && !alt {
            let action = match vk {
                0x23..=0x25 | 0x27 => {
                    d.cursor = CaptionCaret::at(match vk {
                        k if k == VK_HOME.0 => 0,
                        k if k == VK_END.0 => d.label.text.len(),
                        _ => d.word_edge(vk == VK_RIGHT.0),
                    });
                    if !shift {
                        d.mark = d.cursor.offset;
                    }
                    self.format.style = d.insertion();
                    return Some(self.show_label(false));
                }
                k if k == VK_BACK.0 || k == VK_DELETE.0 => {
                    if !d.can_delete(k == VK_BACK.0) {
                        return Some(Effect::None);
                    }
                    d.checkpoint(Edit::Single, self.format.style);
                    if d.range().is_empty() {
                        d.mark = d.word_edge(k == VK_DELETE.0);
                    }
                    d.insert("", self.format.style);
                    return Some(self.show_label(true));
                }
                0x41 => {
                    d.mark = 0;
                    d.cursor = CaptionCaret::at(d.label.text.len());
                    self.format.style = d.insertion();
                    return Some(self.show_label(false));
                }
                // Ctrl+C keeps copying the picture unless text is selected.
                0x43 | 0x58 if !d.range().is_empty() => {
                    self.caption_copy = Some(d.label.text[d.range()].replace('\n', "\r\n"));
                    d.cut_on_copy = vk == 0x58;
                    return Some(Effect::None);
                }
                0x56 => {
                    if let Some(text) = (self.read_clipboard_text)().filter(|s| !s.is_empty()) {
                        let text = text.replace("\r\n", "\n").replace('\r', "\n");
                        d.checkpoint(Edit::Single, self.format.style);
                        d.insert(&text, self.format.style);
                        return Some(self.show_label(true));
                    }
                    return Some(Effect::None);
                }
                0x42 => FormatAction::Bold,
                0x49 => FormatAction::Italic,
                0x55 => FormatAction::Underline,
                0xbb | 0x6b => FormatAction::Step(2),
                0xbd | 0x6d => FormatAction::Step(-2),
                0x43 | 0x53 | 0x54 | 0x5a | 0x59 | 0x57 => return None,
                _ => return Some(Effect::None),
            };
            return Some(self.format_click(ControlId::Format(action)));
        }
        if vk == VK_ESCAPE.0 {
            if self.format.menu != FormatMenu::Closed {
                self.format.menu = FormatMenu::Closed;
                self.sync_format_bar();
                return Some(Effect::Redraw);
            }
            return Some(self.finish_label(false));
        }
        if vk == VK_RETURN.0 {
            if !shift {
                return Some(self.finish_label(true));
            }
            d.checkpoint(Edit::Single, self.format.style);
            d.insert("\n", self.format.style);
            return Some(self.show_label(true));
        }
        if vk == VK_BACK.0 || vk == VK_DELETE.0 {
            if !d.can_delete(vk == VK_BACK.0) {
                return Some(Effect::None);
            }
            let action = if !d.range().is_empty() {
                Edit::Single
            } else if vk == VK_BACK.0 {
                Edit::Backspace
            } else {
                Edit::Delete
            };
            d.checkpoint(action, self.format.style);
        }
        let len = d.label.text.len();
        if !d.navigate(vk, shift, self.format.style) {
            return Some(Effect::None);
        }
        self.format.style = d.insertion();
        let layout = len != d.label.text.len();
        Some(self.show_label(layout))
    }

    pub(crate) fn finish_label(&mut self, commit: bool) -> Effect {
        self.dismiss_caption_menu();
        self.font_preview = None;
        let Some(draft) = self.draft.take() else {
            return Effect::None;
        };
        // A press belongs to the history it started on. If a key ends this
        // draft before mouse-up, the release must not edit the document.
        if matches!(
            self.held,
            Some(Held::Toolbar(ControlId::Undo | ControlId::Redo))
        ) {
            self.held = Some(Held::Swallowed);
        }
        self.tools.end_text_preview();
        self.refresh_toolbar();
        self.absorb(Effect::Redraw, None);
        if !commit {
            return Effect::Redraw;
        }
        let empty = draft.label.text.trim().is_empty();
        let label = Object::Text(draft.label);
        match draft.id {
            Some(id) if empty => {
                self.doc.remove(id);
            }
            Some(id) if self.doc.get(id) == Some(&label) => return Effect::Redraw,
            Some(id) => {
                self.doc.replace(id, label);
            }
            None if empty => return Effect::Redraw,
            None => {
                self.doc.add(label);
            }
        }
        self.refresh_toolbar();
        Effect::Changed
    }
}
