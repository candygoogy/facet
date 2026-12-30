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
const HEIGHT: f32 = 284.;

impl SpotPanel {
    pub(super) fn layout(self, f: &mut Flyout, bounds: Rect) {
        let px = |d| dip_to_px(d, f.scale_percent);
        let w = px(WIDTH).min(bounds.width() as i32 - px(16.)).max(1);
        let h = px(HEIGHT).min(bounds.height() as i32 - px(64.)).max(1);
        f.rect = sized(w, h);
        let x = |v: f32| (v * w as f32 / WIDTH).round() as i32;
        let y = |v: f32| (v * h as f32 / HEIGHT).round() as i32;
        use SpotItem::*;
        for (id, left, top, right, enabled) in [
            (Smaller, 180., 50., 212., self.steps[0]),
            (Larger, 216., 50., 248., self.steps[1]),
            (Dim, 16., 94., 250., true),
            (Blur, 16., 134., 250., true),
            (Clear, 183., 238., 250., self.count != 0),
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
                bottom: y(top + 32.),
            };
            f.controls.push(c);
        }
    }
}

impl FlyoutPainting<'_> {
    pub(super) fn spot_panel(&self, p: &mut Painter<'_>, panel: SpotPanel) {
        let t = theme(self.dark);
        let rect = RectF::from(self.f.rect);
        let u = (rect.bottom - rect.top) / HEIGHT;
        let x = self.px(16.);
        let row = |y: f32, h: f32| RectF {
            left: rect.left + x,
            right: rect.right - x,
            top: rect.top + y * u,
            bottom: rect.top + (y + h) * u,
        };
        p.text(
            "Spotlight",
            row(12., 28.),
            &self.text(16., 600, TextAlign::Start),
            t.icon,
        );
        p.text(
            &format!("{} of 3", panel.count),
            row(12., 28.),
            &self.text(13., 400, TextAlign::End),
            t.icon_secondary,
        );
        for top in [49., 88.] {
            p.fill_rect(row(top, 1.), t.divider_strong);
        }
        let mut label = row(50., 32.);
        label.right -= self.px(74.);
        let name = if panel.size.w > 0 {
            format!("{} · {} × {}", panel.label, panel.size.w, panel.size.h)
        } else {
            panel.label.to_owned()
        };
        p.text(&name, label, &self.text(13., 400, TextAlign::Start), t.icon);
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
                row(175. + i as f32 * 18., 18.),
                &self.text(13., 400, TextAlign::Start),
                t.icon_secondary,
            );
        }
        let radius = self.px(4.);
        for c in &self.f.controls {
            let ControlId::SpotItem(item) = c.id else {
                continue;
            };
            let r = RectF::from(c.rect);
            if self.f.slider_for(c.id).is_some() {
                self.paint_value_row(p, c);
            } else {
                let (name, colour, size) = match item {
                    SpotItem::Larger => ("+", t.icon, 18.),
                    SpotItem::Smaller => ("−", t.icon, 18.),
                    _ => ("Clear", self.accent, 14.),
                };
                p.fill_round_rect(r, radius, self.fill(c));
                p.text(
                    name,
                    r,
                    &self.text(size, 400, TextAlign::Center),
                    if c.state == ControlState::Disabled {
                        t.icon_disabled
                    } else {
                        self.on_fill(c, colour)
                    },
                );
            }
            self.focus_ring(p, c, radius);
        }
    }
}
