//! The text row uses the same acrylic, interaction states and swatches as Shapes.
use super::*;
use snip_draw::{Alignment, LetterStyle};

/// Expanded control in the caption strip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FormatMenu {
    /// Just the strip.
    #[default]
    Closed,
    /// Windows font families.
    Font,
    /// Common sizes in image pixels.
    Size,
    /// Paragraph alignment.
    Paragraph,
    /// Text colour.
    Ink,
    /// Highlight colour, including None.
    Marker,
}

/// Current values for a text box or insertion point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FormatBar {
    /// Type at the active end of the selection.
    pub style: LetterStyle,
    /// Paragraph alignment.
    pub align: Alignment,
    /// Hide the contrast stroke.
    pub plain: bool,
    /// Active list or palette.
    pub menu: FormatMenu,
    /// Position in the installed font collection.
    pub font_index: usize,
    /// Number of leading characters matched by typing in the family field.
    pub font_prefix: usize,
    /// Number being typed in the active size field.
    pub typed_size: Option<u16>,
}

/// Buttons shared by Quick markup and the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormatAction {
    /// Toggle a drop-down.
    Open(FormatMenu),
    /// Choose a family.
    Font(u32),
    /// Change pages in the installed font collection.
    FontPage(i8),
    /// Choose an exact size.
    Size(u16),
    /// Make smaller or larger.
    Step(i8),
    /// Bold.
    Bold,
    /// Italic.
    Italic,
    /// Underline.
    Underline,
    /// Left, centre or right.
    Align(Alignment),
    /// Toggle the contrast stroke.
    Outline,
}

impl FormatAction {
    pub(crate) fn face(self) -> (&'static str, char) {
        use FormatAction::*;
        match self {
            Open(FormatMenu::Font) => ("Font", CHEVRON),
            Open(FormatMenu::Size) => ("Font size", CHEVRON),
            Open(FormatMenu::Paragraph) => ("Text alignment", CHEVRON),
            Open(FormatMenu::Ink) => ("Text colour", '\u{E8D3}'),
            Open(FormatMenu::Marker) => ("Text highlight", '\u{E7E6}'),
            Open(FormatMenu::Closed) => ("Close", '\u{E711}'),
            FontPage(n) if n < 0 => ("Previous fonts", '\u{E76B}'),
            FontPage(_) => ("Next fonts", '\u{E76C}'),
            Font(index) => (
                crate::caption_fonts()
                    .get(index as usize)
                    .map_or("Font", String::as_str),
                '\0',
            ),
            Size(_) => ("Font size", '\0'),
            Step(n) if n < 0 => ("Smaller (Ctrl + -)", '\u{E738}'),
            Step(_) => ("Larger (Ctrl + +)", '\u{E710}'),
            Bold => ("Bold (Ctrl + B)", '\u{E8DD}'),
            Italic => ("Italic (Ctrl + I)", '\u{E8DB}'),
            Underline => ("Underline (Ctrl + U)", '\u{E8DC}'),
            Align(Alignment::Left) => ("Align left", '\u{E8E4}'),
            Align(Alignment::Center) => ("Centre", '\u{E8E3}'),
            Align(Alignment::Right) => ("Align right", '\u{E8E2}'),
            Outline => ("Contrasting outline", '\u{E7B5}'),
        }
    }
}

impl Flyout {
    /// The caption strip and its expanded choices share the toolbar hover timer.
    pub fn format_tooltip(&self, id: ControlId, bounds: Rect) -> Option<crate::Tooltip> {
        let FlyoutKind::Caption(bar) = self.kind else {
            return None;
        };
        let c = self.controls.iter().find(|c| c.id == id)?;
        let text = match id {
            ControlId::Format(FormatAction::Size(n)) => format!("Font size {n}").into(),
            ControlId::Swatch(TRANSPARENT_INDEX) if bar.menu == FormatMenu::Marker => {
                "No highlight".into()
            }
            _ => c.tooltip.into(),
        };
        // Anchor to the outer edge so the tip never covers the next row.
        let rect = Rect {
            left: c.rect.left,
            right: c.rect.right,
            ..self.rect
        };
        Some(super::super::tooltip::control_tip(
            text,
            rect,
            self.below,
            self.scale_percent,
            bounds,
        ))
    }

    /// Keep a relocated format row anchored when a context click changes
    /// the caret style or closes an expanded font or colour picker.
    pub fn keep_format_position(&mut self, previous: &Flyout) {
        if self.scale_percent != previous.scale_percent
            || self.rect.width() != previous.rect.width()
        {
            return;
        }
        if let (Some(new), Some(old)) = (self.controls.first(), previous.controls.first()) {
            self.shift_by(old.rect.left - new.rect.left, old.rect.top - new.rect.top);
            self.below = previous.below;
        }
    }

    /// Keep the main row next to its toolbar when the menu grows upwards.
    pub(super) fn expand_above(&mut self) {
        let Some(last) = self
            .controls
            .iter()
            .position(|c| c.id == ControlId::Format(FormatAction::Outline))
        else {
            return;
        };
        let row_height = self.controls[last].rect.bottom + self.controls[0].rect.top;
        let extra = self.rect.bottom - row_height;
        let popup_dy = self.controls[0].rect.top - row_height;
        for (i, c) in self.controls.iter_mut().enumerate() {
            c.rect = c
                .rect
                .translate(0, if i <= last { extra } else { popup_dy });
        }
        for (_, _, rect) in &mut self.swatches {
            *rect = rect.translate(0, popup_dy);
        }
    }

    pub(super) fn format_row(&mut self, bar: FormatBar, available: i32) {
        use FormatAction::*;
        use FormatMenu as Menu;
        let scale = self.scale_percent;
        let px = |n| dip_to_px(n, scale);
        let pad = px(6.);
        let gap = px(2.);
        let h = px(34.);
        let mut x = pad;
        let mut y = pad;
        let mut right = 0;
        let limit = available.max(px(192.));
        let mut add = |action: FormatAction, w: i32, x: i32, y: i32, checked: bool| {
            let mut c = new_control(ControlId::Format(action), checked_if(checked));
            c.rect = Rect {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            };
            self.controls.push(c);
        };
        let s = bar.style;
        for (action, width, checked) in [
            (Open(Menu::Font), 180., bar.menu == Menu::Font),
            (Open(Menu::Size), 80., bar.menu == Menu::Size),
            (Bold, 38., s.bold),
            (Italic, 38., s.italic),
            (Underline, 38., s.underline),
            (Open(Menu::Paragraph), 52., bar.menu == Menu::Paragraph),
            (Open(Menu::Ink), 52., bar.menu == Menu::Ink),
            (Open(Menu::Marker), 52., bar.menu == Menu::Marker),
            (Outline, 34., !bar.plain),
        ] {
            let w = px(width);
            if x + w + pad > limit && x > pad {
                x = pad;
                y += h + gap;
            }
            add(action, w, x, y, checked);
            right = right.max(x + w + pad);
            x += w + gap;
        }
        y += h + pad;
        match bar.menu {
            Menu::Closed => {}
            Menu::Paragraph => {
                for (i, align) in [Alignment::Left, Alignment::Center, Alignment::Right]
                    .into_iter()
                    .enumerate()
                {
                    add(
                        Align(align),
                        h,
                        right / 2 - h / 2 + (i as i32 - 1) * (h + gap),
                        y,
                        bar.align == align,
                    );
                }
                y += h + pad;
            }
            Menu::Font => {
                let names = crate::caption_fonts();
                let cols = (right / px(158.)).clamp(2, 3);
                let width = right - 2 * pad - 2 * (h + gap);
                let w = (width + gap) / cols;
                let start = bar.font_index / 9 * 9;
                let rows = (9 + cols - 1) / cols;
                let middle = y + (rows - 1) * (h + gap) / 2;
                add(FontPage(-1), h, pad, middle, false);
                add(FontPage(1), h, right - pad - h, middle, false);
                for i in 0..names.len().saturating_sub(start).min(9) {
                    let i = i as i32;
                    add(
                        Font((start + i as usize) as u32),
                        w - gap,
                        pad + h + gap + i % cols * w,
                        y + i / cols * (h + gap),
                        i as usize + start == bar.font_index,
                    );
                }
                y += rows * (h + gap) + pad;
            }
            Menu::Size => {
                let sizes = [
                    8, 10, 12, 14, 16, 18, 20, 24, 28, 32, 36, 40, 48, 56, 64, 72, 76, 80, 96, 112,
                    128, 144, 192, 256,
                ];
                let cols = (right / px(46.)).clamp(3, 8);
                let w = (right - 2 * pad + gap) / cols;
                for (i, n) in sizes.into_iter().enumerate() {
                    add(
                        Size(n),
                        w - gap,
                        pad + i as i32 % cols * w,
                        y + i as i32 / cols * (h + gap),
                        n == bar.typed_size.unwrap_or(s.size),
                    );
                }
                y += (sizes.len() as i32 + cols - 1) / cols * (h + gap) + pad;
            }
            Menu::Ink | Menu::Marker => {
                let marker = bar.menu == Menu::Marker;
                let current = if marker { s.highlight } else { Some(s.color) };
                let first = self.controls.len();
                y = self.grid(y, current, marker, px) + pad;
                let dx = (right
                    - self.controls[first + COLUMNS - 1].rect.right
                    - self.controls[first].rect.left)
                    / 2;
                for (control, (_, _, rect)) in
                    self.controls[first..].iter_mut().zip(&mut self.swatches)
                {
                    rect.left += dx;
                    rect.right += dx;
                    control.rect = *rect;
                }
            }
        }
        self.rect = sized(right, y);
    }
}

impl FlyoutPainting<'_> {
    pub(super) fn format_row(&self, p: &mut Painter<'_>, bar: FormatBar) {
        use FormatAction::*;
        use FormatMenu as Menu;
        let t = theme(self.dark);
        let radius = self.px(4.);
        for c in &self.f.controls {
            let ControlId::Format(action) = c.id else {
                continue;
            };
            let r = RectF::from(c.rect);
            let field = matches!(action, Open(Menu::Font | Menu::Size));
            if field {
                p.fill_round_rect(r, radius, t.raised);
            }
            let checked = self.weight(c, |state| state == ControlState::Checked);
            let fill = mix(self.fill(c), fade(self.accent, 0.16), checked);
            p.fill_round_rect(r, radius, fill);
            if field || checked > 0. {
                let edge = if field { t.divider_strong } else { [0; 4] };
                let line = self.px(1.).max(1.);
                p.stroke_round_rect(
                    r.grow(-line / 2.),
                    radius,
                    line,
                    mix(edge, self.accent, checked),
                );
            }
            let ink = self.on_fill(
                c,
                if field {
                    t.icon
                } else {
                    mix(t.icon, self.accent, checked)
                },
            );
            let centred = self.text(14., 400, TextAlign::Center);
            let icon = TextStyle {
                family: ICON_FONT,
                size: self.px(16.),
                ..centred
            };
            let arrow = RectF {
                left: r.right - self.px(20.),
                right: r.right - self.px(3.),
                ..r
            };
            if matches!(action, Open(_)) {
                glyph(
                    p,
                    CHEVRON,
                    arrow,
                    &TextStyle {
                        size: self.px(10.),
                        ..icon
                    },
                    self.on_fill(c, t.icon_secondary),
                );
            }
            match action {
                Open(Menu::Font | Menu::Size) => {
                    let label = RectF {
                        left: r.left + self.px(9.),
                        right: arrow.left,
                        ..r
                    };
                    let size = bar.typed_size.unwrap_or(bar.style.size).to_string();
                    let name = if action == Open(Menu::Font) {
                        if bar.menu == Menu::Font {
                            crate::caption_fonts()
                                .get(bar.font_index)
                                .map_or(bar.style.family, String::as_str)
                        } else {
                            bar.style.family
                        }
                    } else {
                        &size
                    };
                    let style = self.text(14., 400, TextAlign::Start);
                    if bar.menu == Menu::Font && action == Open(Menu::Font) && bar.font_prefix > 0 {
                        let end = name
                            .char_indices()
                            .nth(bar.font_prefix)
                            .map_or(name.len(), |(i, _)| i);
                        let x =
                            (label.left + p.text_advance(&name[..end], &style)).min(label.right);
                        let y = label.bottom - self.px(5.);
                        p.line(
                            PointF { x: label.left, y },
                            PointF { x, y },
                            self.px(1.),
                            self.accent,
                        );
                    }
                    if bar.menu == Menu::Size && action == Open(Menu::Size) {
                        let end = (label.left + p.text_advance(&size, &style) + self.px(1.))
                            .min(label.right);
                        let top = r.top + self.px(7.);
                        let bottom = r.bottom - self.px(7.);
                        if bar.typed_size.is_some() {
                            p.line(
                                PointF { x: end, y: top },
                                PointF { x: end, y: bottom },
                                self.px(1.),
                                ink,
                            );
                        } else {
                            p.fill_round_rect(
                                RectF {
                                    left: label.left - self.px(1.),
                                    right: end,
                                    top,
                                    bottom,
                                },
                                self.px(2.),
                                fade(self.accent, 0.28),
                            );
                        }
                    }
                    p.text_lines(name, label, &style, ink, 1);
                }
                Font(_) => p.text_lines(
                    c.tooltip,
                    r.grow(-self.px(3.)),
                    &TextStyle {
                        family: c.tooltip,
                        ..centred
                    },
                    ink,
                    1,
                ),
                Size(n) => p.text(&n.to_string(), r, &centred, ink),
                Open(Menu::Paragraph) => {
                    let face = RectF {
                        right: arrow.left,
                        ..r
                    };
                    glyph(p, Align(bar.align).face().1, face, &icon, ink);
                }
                Open(Menu::Ink | Menu::Marker) => {
                    let x = (r.left + arrow.left) / 2.;
                    let sample = if action == Open(Menu::Ink) {
                        Some(bar.style.color)
                    } else {
                        bar.style.highlight
                    };
                    let face = RectF {
                        right: arrow.left,
                        bottom: r.bottom - self.px(5.),
                        ..r
                    };
                    if action == Open(Menu::Ink) {
                        p.text("A", face, &self.text(16., 600, TextAlign::Center), ink);
                    } else {
                        glyph(p, c.icon, face, &icon, ink);
                    }
                    let strip = RectF {
                        left: x - self.px(9.),
                        right: x + self.px(9.),
                        top: r.bottom - self.px(8.),
                        bottom: r.bottom - self.px(4.),
                    };
                    if let Some(col) = sample {
                        p.fill_round_rect(strip, 1., [col.b, col.g, col.r, 255]);
                    } else {
                        p.line(
                            PointF {
                                x: strip.left,
                                y: strip.bottom,
                            },
                            PointF {
                                x: strip.right,
                                y: strip.top,
                            },
                            1.,
                            ink,
                        );
                    }
                    p.stroke_round_rect(strip, 1., 1., t.divider_strong);
                }
                Outline => {
                    // Show the actual effect on the same typeface as Text colour.
                    let style = self.text(18., 700, TextAlign::Center);
                    let d = (self.f.scale_percent as f32 / 100.).max(1.);
                    let k = d * std::f32::consts::FRAC_1_SQRT_2;
                    for (x, y) in [
                        (-d, 0.),
                        (d, 0.),
                        (0., -d),
                        (0., d),
                        (-k, -k),
                        (-k, k),
                        (k, -k),
                        (k, k),
                    ] {
                        p.text(
                            "A",
                            RectF {
                                left: r.left + x,
                                top: r.top + y,
                                right: r.right + x,
                                bottom: r.bottom + y,
                            },
                            &style,
                            ink,
                        );
                    }
                    p.text("A", r, &style, crate::text_on_accent(ink));
                }
                _ => glyph(p, c.icon, r, &icon, ink),
            }
            self.focus_ring(p, c, radius);
        }
        self.swatches(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn annotation_bar_keeps_each_choice_inside_its_hit_area_at_each_scale() {
        for scale in [100, 125, 150, 200] {
            let px = |n| dip_to_px(n, scale);
            for width in [360., 1024.] {
                let bounds = Rect {
                    left: 0,
                    top: 0,
                    right: px(width),
                    bottom: px(640.),
                };
                for menu in [
                    FormatMenu::Closed,
                    FormatMenu::Font,
                    FormatMenu::Size,
                    FormatMenu::Paragraph,
                    FormatMenu::Ink,
                    FormatMenu::Marker,
                ] {
                    for anchor in [
                        Rect {
                            bottom: px(48.),
                            ..bounds
                        },
                        Rect {
                            top: bounds.bottom - px(48.),
                            ..bounds
                        },
                    ] {
                        let kind = FlyoutKind::Caption(FormatBar {
                            menu,
                            ..Default::default()
                        });
                        let f = flyout(kind, anchor, bounds, scale, &snip_draw::default_style());
                        assert!(
                            f.rect.intersect(&anchor).is_none()
                                && bounds.intersect(&f.rect) == Some(f.rect),
                            "{scale} {menu:?} {:?}",
                            f.rect
                        );
                        for c in &f.controls {
                            assert_eq!(c.rect.intersect(&f.rect), Some(c.rect));
                            let tip = f.format_tooltip(c.id, bounds).unwrap();
                            assert!(!tip.text.is_empty());
                            assert_eq!(tip.rect.intersect(&bounds), Some(tip.rect));
                            assert!(tip.rect.intersect(&c.rect).is_none());
                            if c.id == ControlId::Format(FormatAction::Bold) {
                                assert_eq!(tip.text, "Bold (Ctrl + B)");
                            }
                            for p in [
                                Point {
                                    x: c.rect.left,
                                    y: c.rect.top,
                                },
                                Point {
                                    x: c.rect.right - 1,
                                    y: c.rect.bottom - 1,
                                },
                            ] {
                                assert_eq!(f.hit(p), Some(c.id));
                            }
                        }
                    }
                }
            }
        }
    }
}
