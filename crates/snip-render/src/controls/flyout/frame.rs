//! The Frame options panel. Only the controls are retained between paints.
//! All slider geometry is derived from the same labelled row used for input.

use super::*;
#[cfg(test)]
mod tests;
use snip_draw::frame::COLOURS;

/// Elements of the editor-only Frame flyout.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum FrameItem {
    /// Enable or disable this picture's frame.
    Toggle,
    /// Backgrounds in display order.
    Look(u8),
    /// Palette index, including the custom colour.
    Swatch(u8),
    /// Output shape in display order.
    Ratio(u8),
    /// Slider for an individual value.
    Slider(FrameSlider),
    /// Return to the standard look.
    Reset,
}

/// Slider identity survives layout, capture and keyboard focus.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum FrameSlider {
    /// Padding in source pixels.
    Space,
    /// Corner radius in source pixels.
    Corners,
    /// Shadow strength.
    Shadow,
    /// Wallpaper blur.
    Blur,
    /// Custom red channel.
    Red,
    /// Custom green channel.
    Green,
    /// Custom blue channel.
    Blue,
}

/// A presentation snapshot. No image, path or editor history is kept by the flyout.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct FramePanel {
    /// Switch state.
    pub on: bool,
    /// Index into the five background choices.
    pub look: u8,
    /// Active swatch in this background.
    pub swatch: u8,
    /// Custom RGB.
    pub custom: [u8; 3],
    /// Inferred hue in tenths of a degree. Missing means a neutral picture.
    pub hue: Option<u16>,
    /// Four shape values. The last is the index into the aspect choices.
    pub shape: [u8; 4],
    /// Wallpaper blur.
    pub blur: u8,
}

const LOOKS: [&str; 5] = ["Match", "Gradient", "Colour", "Wallpaper", "None"];
const RATIOS: [&str; 4] = ["Auto", "16:9", "4:3", "1:1"];
const WIDTH: f32 = 342.;
const HEIGHT: f32 = 374.;
const NARROW_HEIGHT: f32 = 418.;
const SHORT_HEIGHT: f32 = 268.;
const RGB_ROW: f32 = 44.;

impl FrameItem {
    pub(crate) fn label(self) -> &'static str {
        use FrameSlider::*;
        match self {
            Self::Toggle => "Frame",
            Self::Look(i) => LOOKS.get(usize::from(i)).copied().unwrap_or("Background"),
            Self::Ratio(i) => RATIOS.get(usize::from(i)).copied().unwrap_or("Ratio"),
            Self::Swatch(i) => [
                "Swatch 1", "Swatch 2", "Swatch 3", "Swatch 4", "Swatch 5", "Swatch 6",
            ]
            .get(usize::from(i))
            .copied()
            .unwrap_or("Swatch"),
            Self::Slider(id) => match id {
                Space => "Space",
                Corners => "Corners",
                Shadow => "Shadow",
                Blur => "Blur",
                Red => "Red",
                Green => "Green",
                Blue => "Blue",
            },
            Self::Reset => "Reset",
        }
    }
}

impl FramePanel {
    fn slider(self, id: FrameSlider) -> (u8, u8) {
        use FrameSlider::*;
        match id {
            Space => (self.shape[0], 100),
            Corners => (self.shape[1], 32),
            Shadow => (self.shape[2], 100),
            Blur => (self.blur, 100),
            Red => (self.custom[0], 255),
            Green => (self.custom[1], 255),
            Blue => (self.custom[2], 255),
        }
    }

    fn editing_rgb(self) -> bool {
        self.look == 2 && self.swatch == 5
    }

    fn swatches(self) -> u8 {
        match self.look {
            0 => 3,
            1 | 2 => 6,
            _ => 0,
        }
    }

    pub(super) fn layout(self, f: &mut Flyout, bounds: Rect, narrow: bool) {
        use FrameItem::*;
        use FrameSlider::*;
        let scale = f.scale_percent;
        let px = |dip| dip_to_px(dip, scale);
        // Keep the bottom commands reachable on a low work area. The row
        // heights shrink together, independently of monitor scaling.
        let width = if narrow { NARROW_PANEL } else { WIDTH };
        let w = px(width).min(bounds.width() as i32 - px(16.)).max(1);
        let room = (bounds.height() as i32 - px(64.)).max(1);
        let natural = if narrow {
            NARROW_HEIGHT + if self.editing_rgb() { 3. * RGB_ROW } else { 0. }
        } else {
            HEIGHT + if self.editing_rgb() { 104. } else { 0. }
        };
        let h = px(natural).min(room);
        let height = h as f32 * 100. / scale as f32;
        f.rect = sized(w, h);
        let x = |v: f32| (v * w as f32 / width).round() as i32;
        let y = |v: f32| {
            if narrow {
                // A transient size during a DPI change can be below the
                // minimum the editor normally enforces.
                px(v * (height / SHORT_HEIGHT).min(1.))
            } else {
                (v * h as f32 / natural).round() as i32
            }
        };
        let mut add = |item: FrameItem, l, top: f32, right, height, checked| {
            let state = if !self.on && item != Toggle {
                ControlState::Disabled
            } else {
                checked_if(checked)
            };
            let mut c = new_control(ControlId::FrameItem(item), state);
            c.rect = Rect {
                left: x(l),
                top: y(top),
                right: x(right),
                bottom: y(top + height),
            };
            if item == Swatch(5) && self.look == 2 {
                c.tooltip = "Custom colour";
            }
            f.controls.push(c);
        };
        if narrow {
            self.narrow_rows(height.max(SHORT_HEIGHT), add);
            return;
        }
        add(Toggle, 8., 10., 334., 32., false);
        let edges = [18., 71., 138., 196., 276., 324.];
        for (i, pair) in edges.windows(2).enumerate() {
            add(
                Look(i as u8),
                pair[0],
                56.,
                pair[1],
                31.,
                self.look == i as u8,
            );
        }
        for i in 0..self.swatches() {
            // The 2 DIP gap and 2 DIP ring meet the 16 DIP text margin.
            let left = 20. + f32::from(i) * 52.4;
            add(Swatch(i), left, 107., left + 40., 40., i == self.swatch);
        }
        if self.look == 3 {
            add(Slider(Blur), 16., 98., 326., 32., false);
        }
        let mut top = 161.;
        if self.editing_rgb() {
            for id in [Red, Green, Blue] {
                add(Slider(id), 16., top, 326., 32., false);
                top += 32.;
            }
            // The colour's rows are a group of their own.
            top += 8.;
        }
        for id in [Space, Corners, Shadow] {
            add(Slider(id), 16., top, 326., 32., false);
            top += 40.;
        }
        for i in 0..4 {
            let left = 18. + f32::from(i) * 76.5;
            add(
                Ratio(i),
                left,
                top + 4.,
                left + 76.5,
                31.,
                self.shape[3] == i,
            );
        }
        add(Reset, 278., top + 49., 334., 32., false);
    }

    // Keep type and thumbs at full size. First give up vertical gaps,
    // then share rows on the shortest work areas, in the same tab order.
    fn narrow_rows(self, h: f32, mut add: impl FnMut(FrameItem, f32, f32, f32, f32, bool)) {
        use FrameItem::*;
        use FrameSlider::*;
        let rgb = self.editing_rgb();
        // 330 DIP fits all three shape sliders on separate rows.
        let stacked_rgb = rgb && h >= 330. + 3. * RGB_ROW;
        // Keep Corners and Shadow on the same rows when the custom
        // swatch opens or closes, including during the palette blend.
        let short = h < 330. + RGB_ROW;
        let extra = if stacked_rgb {
            3. * RGB_ROW
        } else if rgb && !short {
            RGB_ROW
        } else {
            0.
        };
        let t = ((h - extra - SHORT_HEIGHT) / (NARROW_HEIGHT - SHORT_HEIGHT)).clamp(0., 1.);
        let space = |low: f32, high: f32| low + (high - low) * t;
        add(Toggle, 4., space(3., 10.), 228., space(22., 32.), false);
        let top = space(30., 52.);
        let row = space(20., 30.);
        for i in 0..5 {
            let (col, count, y) = if i < 3 {
                (i, 3., top)
            } else {
                (i - 3, 2., top + row + 2.)
            };
            let step = 204. / count;
            let left = 14. + f32::from(col) * step;
            add(Look(i), left, y, left + step, row, self.look == i);
        }
        let palette = top + 2. * row + 2.;
        let sliders = if short {
            space(143., 195.)
        } else {
            space(126., 177.) + extra
        };
        let size = space(22., 26.);
        // Anchor Colour's swatches above the space for RGB. A fading
        // preset must not cover the incoming channel labels.
        let swatches_end = if self.look == 2 && short {
            sliders - 40.
        } else {
            sliders - extra
        };
        for i in 0..self.swatches() {
            let left = 16. + f32::from(i) * ((200. - size) / 5.);
            add(
                Swatch(i),
                left,
                (palette + swatches_end - size) / 2.,
                left + size,
                size,
                i == self.swatch,
            );
        }
        if self.look == 3 {
            add(
                Slider(Blur),
                12.,
                palette + 2.,
                220.,
                sliders - palette - 19.,
                false,
            );
        }
        if rgb {
            for (i, id) in [Red, Green, Blue].into_iter().enumerate() {
                if stacked_rgb {
                    add(
                        Slider(id),
                        12.,
                        sliders - extra + i as f32 * RGB_ROW,
                        220.,
                        42.,
                        false,
                    );
                } else {
                    let left = 12. + i as f32 * 72.;
                    add(Slider(id), left, sliders - 40., left + 64., 38., false);
                }
            }
        }
        let sliders = if short && self.look == 2 && !rgb {
            swatches_end + 8.
        } else {
            sliders
        };
        let ratio = h - space(46., 86.);
        let pitch = (ratio - space(4., 8.) - sliders) / if short { 2. } else { 3. };
        add(Slider(Space), 12., sliders, 220., pitch, false);
        if short {
            add(Slider(Corners), 12., sliders + pitch, 110., pitch, false);
            add(Slider(Shadow), 122., sliders + pitch, 220., pitch, false);
        } else {
            add(Slider(Corners), 12., sliders + pitch, 220., pitch, false);
            add(
                Slider(Shadow),
                12.,
                sliders + 2. * pitch,
                220.,
                pitch,
                false,
            );
        }
        for i in 0..4 {
            let left = 14. + f32::from(i) * 51.;
            add(Ratio(i), left, ratio, left + 51., row, self.shape[3] == i);
        }
        add(
            Reset,
            172.,
            h - space(23., 42.),
            228.,
            space(21., 32.),
            false,
        );
    }
}

impl Flyout {
    // Make a paint-only layout. Input and accessibility use the destination
    // from the first frame, as they do during the opening slide.
    fn previous_frame(&self, old: FramePanel, rect: Rect) -> Self {
        let mut f = self.clone();
        f.kind = FlyoutKind::Frame(old);
        f.controls.clear();
        let mut available = rect;
        available.bottom += dip_to_px(64., self.scale_percent);
        available.right += dip_to_px(16., self.scale_percent);
        old.layout(&mut f, available, self.narrow_panel());
        f.translate(rect.left, rect.top)
    }

    pub(super) fn resizing_frame(&self, motion: &Motion) -> Option<Self> {
        let &(old, t, rect, _) = motion.frame_previous.as_deref()?;
        let FlyoutKind::Frame(panel) = self.kind else {
            return None;
        };
        if old.editing_rgb() == panel.editing_rgb() {
            return None;
        }
        let previous = self.previous_frame(old, rect);
        let mut shown = self.clone();
        let mix = |a: i32, b: i32| a + ((b - a) as f32 * t).round() as i32;
        let move_row = |r: &mut Rect, from: Rect| {
            r.left = mix(from.left, r.left);
            r.right = mix(from.right, r.right);
            r.top = mix(from.top, r.top);
            r.bottom = mix(from.bottom, r.bottom);
        };
        move_row(&mut shown.rect, rect);
        for c in &mut shown.controls {
            if let Some(from) = previous.controls.iter().find(|from| from.id == c.id) {
                move_row(&mut c.rect, from.rect);
            }
        }
        Some(shown)
    }

    /// An independent track for each frame value, or the single slider of
    /// an ordinary flyout. Shared by mouse, keyboard, accessibility and paint.
    pub fn slider_for(&self, id: ControlId) -> Option<Slider> {
        let (value, min, max) = match (self.kind, id) {
            (FlyoutKind::Frame(panel), ControlId::FrameItem(FrameItem::Slider(key))) => {
                let (v, max) = panel.slider(key);
                (v, 0u8, max)
            }
            (FlyoutKind::Spotlight(panel), ControlId::SpotItem(SpotItem::Dim)) => {
                (panel.dim, 20, 90)
            }
            (FlyoutKind::Spotlight(panel), ControlId::SpotItem(SpotItem::Blur)) => {
                (panel.blur, 0, 100)
            }
            _ => return self.slider.filter(|_| self.slider_id() == id),
        };
        let r = self.controls.iter().find(|c| c.id == id)?.rect;
        let px = |d| dip_to_px(d, self.scale_percent);
        let stacked = self.narrow_panel();
        let cy = if stacked {
            r.bottom - (px(THUMB) + 1) / 2 - px(1.)
        } else {
            (r.top + r.bottom) / 2
        };
        let track = Rect {
            left: r.left + px(if stacked { THUMB / 2. } else { 68. }),
            right: r.right - px(if stacked { THUMB / 2. } else { 40. }),
            top: cy - px(2.),
            bottom: cy + px(2.),
        };
        Some(Slider::new(
            track,
            px(THUMB),
            f32::from(min),
            f32::from(max),
            f32::from(value),
        ))
    }
}

impl FlyoutPainting<'_> {
    pub(super) fn paint_value_row(&self, p: &mut Painter<'_>, c: &Control) {
        let scale = self.f.scale_percent;
        let t = theme(self.dark);
        let mut r = RectF::from(c.rect);
        let Some(s) = self.f.slider_for(c.id) else {
            return;
        };
        if self.f.narrow_panel() {
            r.bottom = s.thumb.top as f32;
        }
        let size = if self.f.narrow_panel() && r.right - r.left < self.px(80.) {
            13.
        } else {
            14.
        };
        let body = self.text(size, 400, TextAlign::Start);
        p.text(c.tooltip, r, &body, t.icon);
        p.text_tabular(
            &(s.value as u8).to_string(),
            r,
            &TextStyle {
                align: TextAlign::End,
                ..body
            },
            t.icon_secondary,
        );
        let (from, t) = self.blend_of(c);
        let start = thumb_centre_dip(from);
        let centre = start + (thumb_centre_dip(c.state) - start) * t;
        let parts = slider_parts(&s, thumb_centre_px(centre, scale));
        paint_slider(p, &parts, self.accent, self.dark, scale);
    }

    pub(super) fn panel_link(&self, p: &mut Painter<'_>, c: &Control) {
        let mut r = RectF::from(c.rect);
        p.fill_round_rect(r, self.px(4.), self.fill(c));
        r.right -= self.px(8.);
        // Reset already fades with the rest of the Frame panel.
        let ink =
            if c.id == ControlId::SpotItem(SpotItem::Clear) && c.state == ControlState::Disabled {
                theme(self.dark).icon_disabled
            } else {
                self.on_fill(c, self.accent)
            };
        p.text(c.tooltip, r, &self.text(14., 400, TextAlign::End), ink);
    }

    pub(super) fn frame_panel(&self, p: &mut Painter<'_>, panel: FramePanel) {
        let controls = &self.f.controls;
        if let Some(toggle) = controls.first() {
            self.switch_row(p, toggle, panel.on);
        }
        let alpha = self
            .motion
            .frame_enabled
            .unwrap_or(if panel.on { 1. } else { 0. });
        let body = |p: &mut Painter<'_>| {
            if let Some(&(old, t, rect, reversed)) = self.motion.frame_previous.as_deref() {
                let ghost = self.f.previous_frame(old, rect);
                let previous = FlyoutPainting {
                    f: &ghost,
                    focus: None,
                    motion: &Motion::SETTLED,
                    ..*self
                };
                // Reveal the RGB rows only as space opens up for them.
                let mut palette = RectF::from(self.f.rect);
                if let Some(space) = controls
                    .iter()
                    .find(|c| c.id == ControlId::FrameItem(FrameItem::Slider(FrameSlider::Space)))
                {
                    palette.bottom = space.rect.top as f32;
                }
                p.clip(palette, |p| {
                    if reversed {
                        p.opacity_within(palette, t, |p| {
                            self.frame_options(p, panel, Some(palette))
                        });
                        p.opacity_within(palette, 1. - t, |p| {
                            previous.frame_options(p, old, Some(palette))
                        });
                    } else {
                        p.opacity_within(palette, 1. - t, |p| {
                            previous.frame_options(p, old, Some(palette))
                        });
                        p.opacity_within(palette, t, |p| {
                            self.frame_options(p, panel, Some(palette))
                        });
                    }
                });
                self.frame_options(p, panel, None);
            } else {
                self.frame_options(p, panel, None);
                self.frame_options(p, panel, Some(self.f.rect.into()));
            }
        };
        p.opacity_within(self.f.rect.into(), 0.42 + 0.58 * alpha, body);
    }

    fn frame_options(&self, p: &mut Painter<'_>, panel: FramePanel, choices: Option<RectF>) {
        use FrameItem::*;
        let t = theme(self.dark);
        let controls = &self.f.controls;
        let radius = self.px(4.);
        let label = self.text(13., 400, TextAlign::Center);
        if choices.is_none() {
            for (ratio, at) in [
                (
                    false,
                    self.motion.flyout_segment.unwrap_or(f32::from(panel.look)),
                ),
                (
                    true,
                    self.motion.frame_ratio.unwrap_or(f32::from(panel.shape[3])),
                ),
            ] {
                let segments = controls.iter().filter(|c| {
                    matches!(
                        (ratio, c.id),
                        (false, ControlId::FrameItem(Look(_)))
                            | (true, ControlId::FrameItem(Ratio(_)))
                    )
                });
                let mut boxes = segments.clone().map(|c| c.rect);
                if let (Some(a), Some(b)) = (boxes.next(), boxes.next_back()) {
                    p.fill_round_rect(
                        RectF::from(Rect {
                            right: b.right,
                            bottom: b.bottom,
                            ..a
                        })
                        .grow(self.px(2.)),
                        self.px(6.),
                        t.track,
                    );
                }
                for c in segments.clone() {
                    p.fill_round_rect(c.rect.into(), radius, self.fill(c));
                }
                if let Some(thumb) =
                    super::super::looks::segment_thumb_rect(segments.map(|c| c.rect), at)
                {
                    self.raised(p, thumb, radius, 1.);
                }
            }
        }
        for c in controls {
            let ControlId::FrameItem(item) = c.id else {
                continue;
            };
            let palette = matches!(
                item,
                Swatch(_)
                    | Slider(
                        FrameSlider::Blur
                            | FrameSlider::Red
                            | FrameSlider::Green
                            | FrameSlider::Blue
                    )
            );
            if palette != choices.is_some() {
                continue;
            }
            let r = RectF::from(c.rect);
            match item {
                Toggle => continue,
                Look(_) | Ratio(_) => {
                    let ink = if c.state == ControlState::Checked || t.contrast.is_some() {
                        t.icon
                    } else {
                        t.icon_secondary
                    };
                    p.text(c.tooltip, r, &label, self.on_fill(c, ink));
                }
                Slider(_) => {
                    // A sliding boundary through the middle of a label leaves
                    // a thin strip of text above Space. Fade the row as it fits.
                    if let Some(area) = choices
                        && r.bottom > area.bottom
                    {
                        let amount = 2. * (area.bottom - r.top) / (r.bottom - r.top).max(1.) - 1.;
                        if amount > 0. {
                            p.opacity_within(r, amount, |p| self.paint_value_row(p, c));
                        }
                        continue;
                    }
                    self.paint_value_row(p, c);
                }
                Swatch(i) => self.frame_swatch(p, c, panel, i),
                Reset => self.panel_link(p, c),
            }
            self.focus_ring(p, c, radius);
        }
        if choices.is_none() {
            return;
        }
        let message = match panel.look {
            3 => "Copies include your wallpaper.",
            4 => "The checked area stays transparent in a PNG.",
            _ => return,
        };
        let mut r = RectF::from(self.f.rect);
        if self.f.narrow_panel() {
            r.left += self.px(12.);
            r.right -= self.px(12.);
            let row = |id| {
                controls
                    .iter()
                    .find(|c| c.id == ControlId::FrameItem(id))
                    .map(|c| c.rect)
            };
            if let Some(space) = row(Slider(FrameSlider::Space)) {
                r.bottom = space.top as f32;
                let style = self.text(13., 400, TextAlign::Start);
                if let Some(blur) = row(Slider(FrameSlider::Blur)) {
                    r.top = blur.bottom as f32;
                    p.text(message, r, &style, t.icon_secondary);
                } else if let Some(last) = row(Look(4)) {
                    r.top = (last.bottom as f32 + r.bottom) * 0.5 - self.px(18.);
                    r.bottom = r.top + self.px(36.);
                    p.text_lines(message, r, &style, t.icon_secondary, 2);
                }
            }
            return;
        }
        let unit = (r.bottom - r.top) / HEIGHT;
        r.left += self.px(16.);
        r.right -= self.px(16.);
        r.bottom = r.top + 151. * unit;
        r.top += if panel.look == 3 { 126. } else { 97. } * unit;
        p.text(
            message,
            r,
            &self.text(13., 400, TextAlign::Start),
            t.icon_secondary,
        );
    }

    fn frame_swatch(&self, p: &mut Painter<'_>, c: &Control, panel: FramePanel, i: u8) {
        let r = RectF::from(c.rect);
        let t = theme(self.dark);
        let radius = self.px(6.);
        let ring = self.px(2.);
        let rgb = |[r, g, b]: [u8; 3]| [b, g, r, 255];
        p.clip_round_rect(r, radius, |p| {
            let a = PointF {
                x: r.left,
                y: r.top,
            };
            let b = PointF {
                x: r.right,
                y: r.bottom,
            };
            if panel.look == 2 {
                if i == 5 && panel.swatch != 5 {
                    p.fill_rect_gradient(
                        r,
                        a,
                        b,
                        &[
                            (0., rgb([238, 85, 85])),
                            (0.25, rgb([238, 204, 68])),
                            (0.45, rgb([85, 187, 85])),
                            (0.65, rgb([68, 187, 221])),
                            (0.85, rgb([85, 85, 221])),
                            (1., rgb([221, 85, 187])),
                        ],
                    );
                    let mid = PointF {
                        x: (a.x + b.x) * 0.5,
                        y: (a.y + b.y) * 0.5,
                    };
                    p.fill_ellipse(mid, self.px(9.), self.px(9.), [15, 20, 25, 155]);
                    p.text("+", r, &self.text(16., 600, TextAlign::Center), [255; 4]);
                } else {
                    p.fill_rect(
                        r,
                        rgb(COLOURS.get(i as usize).copied().unwrap_or(panel.custom)),
                    );
                }
            } else if let Some(stops) = crate::frame::swatch(panel.look == 0, i, panel.hue) {
                let (from, to) = if panel.look == 0 && i == 1 {
                    (PointF { x: b.x, y: a.y }, PointF { x: a.x, y: b.y })
                } else {
                    (a, b)
                };
                p.fill_rect_gradient(r, from, to, &stops);
            }
        });
        p.stroke_round_rect(r.grow(-0.5), radius, 1., t.divider_strong);
        let chosen = self.weight(c, |s| s == ControlState::Checked);
        let over = self.weight(c, |s| {
            matches!(s, ControlState::Hovered | ControlState::Pressed)
        });
        if chosen + over > 0. {
            p.stroke_round_rect(
                r.grow(self.px(4.) - ring * 0.5),
                radius + ring,
                ring,
                fade(t.icon, (chosen + over * 0.52).min(1.)),
            );
        }
    }
}
