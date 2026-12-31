//! Editor Spotlight controls. The hit rectangles also position the
//! accessible child elements and the two slider tracks.
use super::*;

/// Commands in the Spotlight panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpotItem {
    /// Step to the next smaller part.
    Smaller,
    /// Step to the next larger part.
    Larger,
    /// Amount of black.
    Dim,
    /// Soften the background.
    Blur,
    /// Remove all lights.
    Clear,
}

impl SpotItem {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Smaller => "Smaller part",
            Self::Larger => "Larger part",
            Self::Dim => "Dim",
            Self::Blur => "Blur",
            Self::Clear => "Clear",
        }
    }
}

/// Geometry only. No UI Automation text from a captured window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SpotPanel {
    /// Current selection kind, or how to start.
    pub label: &'static str,
    /// Size in original pixels, or zero with no pick.
    pub size: snip_geometry::Size,
    /// Number of active lights.
    pub count: u8,
    /// A snapshot of parts is available.
    pub parts: bool,
    /// Reachable wheel levels for the last light.
    pub steps: [bool; 2],
    /// Background dimming.
    pub dim: u8,
    /// Background softness.
    pub blur: u8,
}

const WIDTH: f32 = 266.;
const HEIGHT: f32 = 288.;
const NARROW_HEIGHT: f32 = 328.;

impl SpotPanel {
    pub(super) fn layout(self, f: &mut Flyout, bounds: Rect, narrow: bool) {
        let px = |d| dip_to_px(d, f.scale_percent);
        let (width, height) = if narrow {
            (NARROW_PANEL, NARROW_HEIGHT)
        } else {
            (WIDTH, HEIGHT)
        };
        let w = px(width).min(bounds.width() as i32 - px(16.)).max(1);
        let h = px(height).min(bounds.height() as i32 - px(64.)).max(1);
        f.rect = sized(w, h);
        let x = |v: f32| (v * w as f32 / width).round() as i32;
        let y = |v: f32| (v * h as f32 / height).round() as i32;
        use SpotItem::*;
        let (step, dim, blur, slider) = if narrow {
            (58., 105., 154., 47.)
        } else {
            (53., 100., 140., 32.)
        };
        let edge = if narrow { 12. } else { 16. };
        let right = width - edge;
        for (id, left, top, right, tall, enabled) in [
            (Smaller, right - 68., step, right - 36., 32., self.steps[0]),
            (Larger, right - 32., step, right, 32., self.steps[1]),
            (Dim, edge, dim, right, slider, true),
            (Blur, edge, blur, right, slider, true),
            (
                Clear,
                width - 64.,
                height - 44.,
                width - 8.,
                32.,
                self.count != 0,
            ),
        ] {
            let state = if enabled {
                ControlState::Normal
            } else {
                ControlState::Disabled
            };
            let mut c = new_control(ControlId::SpotItem(id), state);
            c.rect = Rect {
                left: x(left),
                right: x(right),
                top: y(top),
                bottom: y(top + tall),
            };
            f.controls.push(c);
        }
    }
}

impl FlyoutPainting<'_> {
    pub(super) fn spot_panel(&self, p: &mut Painter<'_>, panel: SpotPanel) {
        let t = theme(self.dark);
        let rect = RectF::from(self.f.rect);
        let narrow = self.f.narrow_panel();
        let u = (rect.bottom - rect.top) / if narrow { NARROW_HEIGHT } else { HEIGHT };
        let x = self.px(if narrow { 12. } else { 16. });
        let row = |y: f32, h: f32| RectF {
            left: rect.left + x,
            right: rect.right - x,
            top: rect.top + y * u,
            bottom: rect.top + (y + h) * u,
        };
        p.text(
            "Spotlight",
            row(12., 28.),
            &self.text(14., 600, TextAlign::Start),
            t.icon,
        );
        p.text(
            &format!("{} of 3", panel.count),
            row(12., 28.),
            &self.text(13., 400, TextAlign::End),
            t.icon_secondary,
        );
        for top in [48., if narrow { 100. } else { 90. }] {
            p.fill_rect(row(top, 1.), t.divider_strong);
        }
        let mut label = if narrow { row(54., 40.) } else { row(53., 32.) };
        label.right -= self.px(74.);
        let style = self.text(13., 400, TextAlign::Start);
        if panel.size.w == 0 {
            p.text(panel.label, label, &style, t.icon);
        } else if narrow {
            let mid = (label.top + label.bottom) * 0.5;
            p.text(
                panel.label,
                RectF {
                    bottom: mid,
                    ..label
                },
                &style,
                t.icon,
            );
            let size = format!("{} × {}", panel.size.w, panel.size.h);
            p.text(&size, RectF { top: mid, ..label }, &style, t.icon_secondary);
        } else {
            let name = format!("{} · {} × {}", panel.label, panel.size.w, panel.size.h);
            p.text(&name, label, &style, t.icon);
        }
        if narrow {
            let help = if panel.parts {
                "Scroll up for a larger part or down for a smaller one. Shift adds a light. A fourth replaces the oldest."
            } else {
                "Drag to draw a light, or Shift-drag to add another. Click a light again to remove it."
            };
            p.text_lines(help, row(211., 72.), &style, t.icon_secondary, 4);
        } else {
            let help = if panel.parts {
                [
                    "Scroll up for a larger part or down",
                    "for a smaller one. Shift adds a light.",
                    "A fourth replaces the oldest.",
                ]
            } else {
                [
                    "Drag to draw a light, or Shift-drag",
                    "to add another. Click a light again",
                    "to remove it.",
                ]
            };
            for (i, line) in help.iter().enumerate() {
                p.text(
                    line,
                    row(182. + i as f32 * 18., 18.),
                    &self.text(13., 400, TextAlign::Start),
                    t.icon_secondary,
                );
            }
        }
        let radius = self.px(4.);
        for c in &self.f.controls {
            let ControlId::SpotItem(item) = c.id else {
                continue;
            };
            let r = RectF::from(c.rect);
            if self.f.slider_for(c.id).is_some() {
                self.paint_value_row(p, c);
            } else if item == SpotItem::Clear {
                self.panel_link(p, c);
            } else {
                let name = if item == SpotItem::Larger { "+" } else { "−" };
                p.fill_round_rect(r, radius, self.fill(c));
                p.text(
                    name,
                    r,
                    &self.text(18., 400, TextAlign::Center),
                    if c.state == ControlState::Disabled {
                        t.icon_disabled
                    } else {
                        self.on_fill(c, t.icon)
                    },
                );
            }
            self.focus_ring(p, c, radius);
        }
    }
}
