//! Caption menus share the draft and keyboard commands on both surfaces.
//! Opening a menu never commits, cancels or flattens the active text.
use super::{
    Click, Effect, FlyoutKind, FormatMenu, Grip, Instant, LetterStyle, Markup, Object, Point,
    PointF, Rect, caption_hit,
};
use snip_draw::Tool;
use snip_geometry::Layout;
use snip_render::CaptionCommand;

impl Markup {
    pub(crate) fn caption_menu_open(&self) -> bool {
        matches!(
            self.flyout.as_ref().map(|f| f.kind),
            Some(FlyoutKind::CaptionMenu { .. })
        )
    }

    pub(crate) fn pinned_format(&self) -> Option<&snip_render::Flyout> {
        self.pinned_format
            .as_deref()
            .filter(|_| self.caption_menu_open())
    }

    pub(crate) fn dismiss_caption_menu(&mut self) -> bool {
        if !self.caption_menu_open() {
            return false;
        }
        self.flyout = self.pinned_format.take().map(|f| *f);
        self.sync_format_bar();
        true
    }

    /// The first click is a normal Select gesture. Only a second press on
    /// that same topmost caption switches tools.
    pub(crate) fn check_text_click(&mut self, p: Point, at: PointF, layout: &Layout) {
        let previous = self.text_click.take();
        if self.tools.tool() != Tool::Select
            || self.flyout.is_some()
            || !self.labels_enabled
            || self.scan_text_on()
            || self.over_controls(p)
            || self.video
        {
            return;
        }
        // Select already hit-tests the first press. Recheck the topmost
        // object only for a double-click on a selected caption.
        let now = Instant::now();
        if let Some(id) = self.tools.selected()
            && previous.is_some_and(|click| click.follows(p, now))
            && matches!(self.doc.get(id), Some(Object::Text(_)))
            && snip_draw::hit_test(&self.doc, at, 0.) == Some(id)
        {
            self.choose_tool(Tool::Text);
            self.open_format_bar(layout);
        } else {
            self.text_click = Some(Click::first(p, now));
        }
    }

    /// Space can activate a menu item on keydown. Its translated character
    /// arrives after the menu has closed and must not overwrite selected text.
    pub(crate) fn caption_menu_key(&mut self, vk: u16) -> bool {
        let open = self.caption_menu_open();
        self.menu_space = open && vk == u16::from(b' ');
        open
    }

    pub(crate) fn caption_context(
        &mut self,
        p: Point,
        at: PointF,
        clip: Rect,
        layout: &Layout,
        capture_bar: Option<Rect>,
    ) -> Option<Effect> {
        self.text_click = None;
        if self.dismiss_caption_menu() {
            return Some(Effect::Redraw);
        }
        if !self.labels_enabled || self.scan_text_on() || self.video || self.pressed() {
            return None;
        }
        if self.over_controls(p) {
            return self.editing_label().then_some(Effect::None);
        }
        self.clear_font_preview();
        let scale = self.tools.handle_scale();
        let frame = if let Some(d) = &mut self.draft {
            let Some(grip) = d.grip(at, scale) else {
                // A click away ends editing without starting the snip over.
                return Some(self.finish_label(true));
            };
            !matches!(grip, Grip::Select)
        } else {
            if !matches!(self.tools.tool(), Tool::Select | Tool::Text)
                || !clip.contains(Point {
                    x: at.x.floor() as i32,
                    y: at.y.floor() as i32,
                })
                || !matches!(
                    snip_draw::hit_test(&self.doc, at, 0.).and_then(|id| self.doc.get(id)),
                    Some(Object::Text(_))
                )
            {
                return None;
            }
            self.choose_tool(Tool::Text);
            self.open_format_bar(layout);
            self.begin_label(p, at, clip, false);
            true
        };
        let d = self.draft.as_mut()?;
        if !frame {
            let hit = caption_hit(&d.label, at);
            if !d.range().contains(&hit.character) {
                d.cursor = hit.position();
                d.mark = d.cursor.offset;
                self.format.style = d.insertion();
            }
        }
        self.open_caption_menu(p, frame, layout, capture_bar);
        Some(Effect::Redraw)
    }

    /// Keep the selection and anchor the keyboard menu to the box itself.
    pub(crate) fn caption_menu_by_key(
        &mut self,
        view: snip_render::ViewTransform,
        layout: &Layout,
        capture_bar: Option<Rect>,
    ) -> bool {
        let Some(d) = &self.draft else { return false };
        if self.pressed() {
            return false;
        }
        if !self.caption_menu_open() {
            let bounds = view.to_target(d.label.bounds());
            self.clear_font_preview();
            self.open_caption_menu(
                Point {
                    x: bounds.left,
                    y: bounds.bottom,
                },
                false,
                layout,
                capture_bar,
            );
        }
        true
    }

    fn open_caption_menu(
        &mut self,
        p: Point,
        frame: bool,
        layout: &Layout,
        capture_bar: Option<Rect>,
    ) {
        let Some(d) = &mut self.draft else { return };
        d.last_click = None;
        d.drag = None;
        d.history.split();
        let selection = !d.range().is_empty();
        let rotated = d.label.angle != 0.;
        let forward = d.id.is_some_and(|id| self.doc.can_reorder(id, true));
        let backward = d.id.map_or_else(
            || self.doc.objects().next().is_some(),
            |id| self.doc.can_reorder(id, false),
        );
        let (undo, redo) = self.history_buttons();
        self.format.menu = FormatMenu::Closed;
        self.format.typed_size = None;
        self.show_label(false);
        self.hover(None);
        self.pinned_format = self
            .flyout
            .take()
            .filter(|f| matches!(f.kind, FlyoutKind::Caption(_)))
            .map(Box::new);
        self.show_flyout(
            FlyoutKind::CaptionMenu {
                frame,
                selection,
                undo,
                redo,
                rotated,
                forward,
                backward,
            },
            Rect {
                left: p.x,
                top: p.y,
                right: p.x + 1,
                bottom: p.y + 1,
            },
            layout,
        );
        if let (Some(strip), Some(row)) = (self.pinned_format.as_deref(), self.shown_toolbar()) {
            let controls = [row.rect, strip.rect, capture_bar.unwrap_or_default()];
            if let Some(menu) = &mut self.flyout {
                menu.avoid_controls(
                    p,
                    crate::markup::monitor_bounds(layout, menu.rect),
                    &controls,
                );
            }
        }
    }

    pub(in crate::markup) fn caption_command(&mut self, cmd: CaptionCommand) -> Effect {
        use CaptionCommand::*;
        if !self.dismiss_caption_menu() {
            return Effect::None;
        }
        let Some(d) = &mut self.draft else {
            return Effect::Redraw;
        };
        match cmd {
            Undo | Redo => return self.label_history(cmd == Redo),
            Cut | Copy | Paste | SelectAll => {
                let key = match cmd {
                    Cut => b'X',
                    Copy => b'C',
                    Paste => b'V',
                    _ => b'A',
                };
                return self
                    .label_key(key.into(), true, false, false)
                    .unwrap_or(Effect::Redraw);
            }
            ClearFormatting => {
                let before = super::history::State::new(d, self.format.style);
                let mut range = d.range();
                if range.is_empty() {
                    range = 0..d.label.text.len();
                }
                let plain = LetterStyle {
                    size: (28. * self.tools.handle_scale()).round().clamp(12., 96.) as u16,
                    ..Default::default()
                };
                d.label.format(range, |s| *s = plain);
                self.format.style = plain;
                d.finish_format(before, plain);
                return self.show_label(true);
            }
            ResetRotation => {
                d.checkpoint(super::Edit::Single, self.format.style);
                d.label.angle = 0.;
                return self.show_label(false);
            }
            Edit => return self.show_label(false),
            Delete => {
                let id = d.id;
                self.finish_label(false);
                if let Some(id) = id {
                    self.doc.remove(id);
                } else {
                    return Effect::Redraw;
                }
            }
            Forward | Backward | Duplicate => {
                let mut id = d.id;
                let clip = d.clip;
                let empty = d.label.text.trim().is_empty();
                if empty {
                    return Effect::Redraw;
                }
                self.finish_label(true);
                if id.is_none() {
                    id = self.doc.objects().next_back().map(|(id, _)| id);
                }
                let Some(id) = id else { return Effect::Redraw };
                if cmd == Duplicate {
                    let Some(Object::Text(mut copy)) = self.doc.get(id).cloned() else {
                        return Effect::Redraw;
                    };
                    let r = copy.rect;
                    let delta = 16. * self.tools.handle_scale();
                    let offset = |start: f32, end: f32, low: i32, high: i32| {
                        if end + delta <= high as f32 {
                            delta
                        } else {
                            (-delta).max(low as f32 - start).min(0.)
                        }
                    };
                    let x = offset(r.left, r.right, clip.left, clip.right);
                    let y = offset(r.top, r.bottom, clip.top, clip.bottom);
                    copy.rect.left += x;
                    copy.rect.right += x;
                    copy.rect.top += y;
                    copy.rect.bottom += y;
                    self.doc.add(Object::Text(copy));
                } else {
                    self.doc.reorder(id, cmd == Forward);
                }
            }
        }
        // Layer changes can invalidate dependent Pixelate samples.
        self.mark(self.canvas);
        self.refresh_toolbar();
        Effect::Changed
    }
}
