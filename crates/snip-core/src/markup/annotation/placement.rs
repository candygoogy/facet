//! Presentation-only state for the caption strip. Neither the hovered family
//! nor the position of the controls changes the document.

use super::{
    ControlId, Effect, FlyoutKind, FormatAction, Markup, Rect, caption_size, flyout, place_text,
};
use crate::markup::Held;
use snip_geometry::dip_to_px;
use snip_render::{TOOLBAR_GAP_DIP, ViewTransform, caption_fonts, place_toolbar};

impl Markup {
    /// Hit testing has already found the row. Only crossing into a different
    /// family costs a DirectWrite layout, never movement within a cell.
    pub(crate) fn hover_caption_font(&mut self, hit: Option<ControlId>) -> bool {
        let next = match hit {
            Some(ControlId::Format(FormatAction::Font(i)))
                if !self.pressed()
                    && self
                        .draft
                        .as_ref()
                        .is_some_and(|d| d.drag.is_none() && !d.label.text.is_empty()) =>
            {
                Some(i)
            }
            _ => None,
        };
        if next == self.font_preview {
            return false;
        }
        self.font_preview = next;
        let Some(d) = self.draft.as_ref() else {
            return false;
        };
        let mut preview = d.preview(self.tools.handle_scale());
        if let Some(name) = next.and_then(|i| caption_fonts().get(i as usize)) {
            let range = d.range();
            let range = if range.is_empty() {
                0..preview.text.len()
            } else {
                range
            };
            preview.format(range, |s| s.family = name);
            let (width, height) = caption_size(&preview, d.clip.width() as f32);
            let height = height.max(preview.min_height);
            place_text(&mut preview, d.anchor, d.clip, width, height);
        }
        self.tools.preview_text(&self.doc, d.id, preview);
        self.absorb(Effect::Redraw, None);
        true
    }

    pub(crate) fn clear_font_preview(&mut self) -> bool {
        self.hover_caption_font(None)
    }

    /// Only restore after release. A click on a toolbar command may commit
    /// the text before that same press is routed to its button.
    fn restore_caption_controls(&mut self) -> bool {
        if !self.caption_shifted
            || self.pressed()
            || self
                .flyout
                .as_ref()
                .is_some_and(|f| !matches!(f.kind, FlyoutKind::Caption(_)))
        {
            return false;
        }
        self.caption_shifted = false;
        let Some(strip) = &mut self.toolbar else {
            return false;
        };
        if let Some((monitor, scale)) = self.toolbar_monitor {
            let r = strip.bar.rect;
            let home = place_toolbar(
                strip.placed_for,
                r.size(),
                monitor,
                dip_to_px(TOOLBAR_GAP_DIP, scale),
            );
            strip.bar = strip.bar.translate(home.x - r.left, home.y - r.top);
        }
        if let (Some(f), Some(bounds)) = (&self.flyout, self.format_bounds) {
            self.flyout = Some(flyout(
                f.kind,
                strip.bar.rect,
                bounds,
                f.scale_percent,
                self.tools.style(),
            ));
        }
        true
    }

    /// Move only when obstructed. In particular, never chase the dimensions
    /// of a hovered font and never move a button between press and release.
    /// A right-click menu keeps its own anchor at the pointer.
    pub(crate) fn place_caption_controls(
        &mut self,
        view: ViewTransform,
        reserved: Option<Rect>,
    ) -> bool {
        let Some(d) = &self.draft else {
            return self.restore_caption_controls();
        };
        let (Some(bounds), Some(bar)) = (self.format_bounds, self.shown_toolbar()) else {
            return false;
        };
        if self.font_preview.is_some()
            || matches!(self.held, Some(Held::Toolbar(_) | Held::Flyout(_)))
        {
            return false;
        }
        let scale = bar.scale_percent;
        let gap = dip_to_px(TOOLBAR_GAP_DIP, scale);
        let fixed = self.row_width.is_some();
        let row = bar.rect;
        let panel = match &self.flyout {
            Some(f) if matches!(f.kind, FlyoutKind::Caption(_)) => f.rect,
            None if !fixed => Rect::default(),
            _ => return false,
        };
        // Use the actual frame, including the handles above it, even for
        // a rotated caption in a panned and zoomed editor.
        let unit = self.tools.handle_scale();
        let frame = d.label.edit_frame(unit);
        let area = view.to_target(d.label.bounds().grow(16. * unit));
        let (mid, _) = snip_draw::rotation_handle(&frame, unit);
        let point = view.point(mid);
        let reach = (24. * unit * view.scale).ceil() as i32;
        let text = area.union(&Rect {
            left: point.x as i32 - reach,
            right: point.x as i32 + reach,
            top: point.y as i32 - reach,
            bottom: point.y as i32 + reach,
        });
        if panel.intersect(&text).is_none() && (fixed || row.intersect(&text).is_none()) {
            return false;
        }
        // The editor's command row stays put. Quick markup has a floating
        // toolbar and a separate capture bar to keep accessible.
        let mut room = bounds;
        if let Some(r) =
            (if fixed { Some(row) } else { reserved }).and_then(|r| r.intersect(&bounds))
        {
            if r.top - bounds.top < bounds.bottom - r.bottom {
                room.top = r.bottom;
            } else {
                room.bottom = r.top;
            }
        }
        let bar_height = if fixed { 0 } else { row.height() as i32 };
        let height = bar_height + gap + panel.height() as i32;
        if height + 2 * gap > room.height() as i32 {
            return false;
        }
        let top = room.top + gap;
        let bottom = room.bottom - gap;
        let width = if fixed {
            panel.width()
        } else {
            row.width().max(panel.width())
        } as i32;
        let (x, y, below) = if text.top >= top + height {
            (row.left, top, true)
        } else if text.bottom <= bottom - height {
            (row.left, bottom - bar_height, false)
        } else {
            // A tall caption can still leave a clear column on either side.
            let left = if room.left + 2 * gap + width <= text.left {
                room.left + gap
            } else if room.right - 2 * gap - width >= text.right {
                room.right - gap - width
            } else {
                return false;
            };
            (left + (width - row.width() as i32) / 2, top, true)
        };
        let anchor = Rect {
            left: x,
            right: x + row.width() as i32,
            top: y,
            bottom: y + bar_height,
        };
        if let Some(f) = &self.flyout {
            let moved = flyout(f.kind, anchor, room, scale, self.tools.style());
            if moved.below != below || moved.rect.intersect(&text).is_some() {
                return false;
            }
            self.flyout = Some(moved);
        }
        if !fixed && let Some(s) = &mut self.toolbar {
            s.bar = s.bar.translate(x - row.left, y - row.top);
        }
        self.caption_shifted = true;
        true
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use snip_draw::{Object, TextBox, default_style};
    use snip_geometry::{Layout, Monitor, MonitorId, Point, PointF};
    use snip_render::FormatMenu;

    const SCREEN: Rect = Rect {
        left: 0,
        top: 0,
        right: 1500,
        bottom: 900,
    };

    fn layout() -> Layout {
        Layout::new(vec![Monitor {
            id: MonitorId(1),
            bounds: SCREEN,
            scale_percent: 100,
            hdr: false,
        }])
        .unwrap()
    }

    fn caption(editor: bool) -> Markup {
        let layout = layout();
        let mut m = Markup::new(SCREEN, default_style());
        if editor {
            m.set_row(100, SCREEN.right);
        } else {
            m.place_toolbar(&layout, SCREEN);
        }
        m.click_toolbar(ControlId::AddText, &layout);
        let at = PointF { x: 710., y: 390. };
        m.begin_label(Point { x: 710, y: 390 }, at, SCREEN, false);
        m.drag_label(at, false, true);
        for unit in "abcd".encode_utf16() {
            m.label_char(unit);
        }
        m
    }

    #[test]
    fn annotation_font_hover_reflows_only_the_preview_and_restores_the_original() {
        fn preview(m: &Markup) -> &TextBox {
            let Some(Object::Text(t)) = m.tools.in_progress() else {
                panic!("missing text preview")
            };
            t
        }
        let mut m = caption(true);
        m.label_key(0x25, false, true, false);
        m.format_click(ControlId::Format(FormatAction::Open(FormatMenu::Font)));
        let original = preview(&m).clone();
        let (p, id) = m
            .flyout
            .as_ref()
            .unwrap()
            .controls
            .iter()
            .find_map(|c| {
                let ControlId::Format(FormatAction::Font(i)) = c.id else {
                    return None;
                };
                (caption_fonts()[i as usize] != original.style.family).then_some((
                    Point {
                        x: c.rect.left,
                        y: c.rect.top,
                    },
                    c.id,
                ))
            })
            .unwrap();
        m.hover(Some(p));
        let shown = preview(&m).clone();
        assert_eq!(shown.style_at(0), original.style_at(0));
        assert_ne!(shown.style_at(3).family, original.style_at(3).family);
        let revision = m.revision();
        m.hover(Some(p));
        assert_eq!(revision, m.revision());
        m.hover(None);
        assert_eq!(*preview(&m), original);
        assert!(!m.doc.can_undo());
        m.hover(Some(p));
        m.clear_font_preview();
        m.format_click(id);
        assert_eq!(*preview(&m), shown);
    }

    #[test]
    fn annotation_controls_clear_the_caption_and_keep_the_same_hit_targets_until_release() {
        for editor in [false, true] {
            let mut m = caption(editor);
            let row = m.shown_toolbar().unwrap().rect;
            let panel = m.flyout.as_ref().unwrap().rect;
            let reserve = (!editor).then_some(Rect {
                bottom: 60,
                ..SCREEN
            });
            let view = if editor {
                ViewTransform {
                    scale: 1.5,
                    offset: PointF {
                        x: -355.,
                        y: panel.top as f32 - 585.,
                    },
                }
            } else {
                let d = m.draft.as_mut().unwrap();
                d.anchor.y = row.top as f32;
                d.layout();
                ViewTransform::IDENTITY
            };
            let text = view.to_target(m.draft.as_ref().unwrap().label.bounds());
            assert!(panel.intersect(&text).is_some() || row.intersect(&text).is_some());
            assert!(m.place_caption_controls(view, reserve));
            let shifted = m.shown_toolbar().unwrap().rect;
            assert_eq!(row == shifted, editor);
            for r in [shifted, m.flyout.as_ref().unwrap().rect] {
                assert!(text.intersect(&r).is_none());
                assert_eq!(SCREEN.intersect(&r), Some(r));
                assert!(reserve.and_then(|a| a.intersect(&r)).is_none());
            }
            assert!(!m.place_caption_controls(view, reserve));
            let relocated = m.flyout.as_ref().unwrap().rect;
            // A different insertion style must not move either row.
            m.format.style.bold = !m.format.style.bold;
            m.sync_format_bar();
            let original = m.flyout.clone().unwrap();
            assert_eq!(original.rect, relocated);
            assert!(m.caption_menu_by_key(view, &layout(), reserve));
            assert_eq!(m.pinned_format(), Some(&original));
            assert!(!m.place_caption_controls(view, reserve));
            assert_eq!(m.shown_toolbar().unwrap().rect, shifted);
            assert!(m.dismiss_caption_menu());
            assert_eq!(m.flyout.as_ref(), Some(&original));
            m.finish_label(true);
            m.held = Some(Held::Toolbar(ControlId::Pen));
            assert!(!m.place_caption_controls(view, reserve));
            assert_eq!(m.shown_toolbar().unwrap().rect, shifted);
            m.held = None;
            assert!(m.place_caption_controls(view, reserve));
            assert_eq!(m.shown_toolbar().unwrap().rect, row);
            assert_eq!(m.flyout.as_ref().unwrap().rect, panel);
        }
    }
}
