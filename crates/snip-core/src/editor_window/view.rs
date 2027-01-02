//! Where the picture is: zoom, pan, fit and points.

use super::*;

/// A zoom gliding to the window's zoom and pan ([`ZOOM_GLIDE`]): the zoom and pan it
/// started from, and when.
#[derive(Debug, Clone, Copy)]
pub(super) struct ZoomGlide {
    from: (Zoom, PointF),
    pub(super) since: Instant,
}

/// The zoom and pan `e` (0.0 to 1.0, eased) of the way from `from` to `to`: about the one
/// window point that shows the same picture point in both (the point the buttons zoom
/// about, or Fit's), the zoom changing at an even rate per frame (geometrically). Only
/// the pan glides when the zoom stays.
fn glide_view(from: (Zoom, PointF), to: (Zoom, PointF), e: f32) -> (Zoom, PointF) {
    let ((z0, p0), (z1, p1)) = (from, to);
    let (f0, f1) = (z0.factor, z1.factor);
    if e >= 1.0 {
        return to;
    }
    let lerp = |a: f32, b: f32| a + (b - a) * e;
    if (f0 - f1).abs() <= f32::EPSILON * f0.max(f1) {
        return (
            z1,
            PointF {
                x: lerp(p0.x, p1.x),
                y: lerp(p0.y, p1.y),
            },
        );
    }
    let f = f0 * (f1 / f0).powf(e);
    // The picture point q with q * f0 + p0 == q * f1 + p1, shown at a == q * f0 + p0.
    let axis = |p0: f32, p1: f32| {
        let q = (p1 - p0) / (f0 - f1);
        q * f0 + p0 - q * f
    };
    (
        Zoom { factor: f },
        PointF {
            x: axis(p0.x, p1.x),
            y: axis(p0.y, p1.y),
        },
    )
}

impl State {
    pub(super) fn px(&self, dip: f32) -> i32 {
        dip_to_px(dip, self.scale)
    }

    /// The client area, window pixels.
    pub(super) fn client_rect(&self) -> Rect {
        Rect {
            left: 0,
            top: 0,
            right: self.client.w as i32,
            bottom: self.client.h as i32,
        }
    }

    pub(super) fn full(&self) -> Rect {
        Rect {
            left: 0,
            top: 0,
            right: self.picture.size.w as i32,
            bottom: self.picture.size.h as i32,
        }
    }

    /// The part of the picture shown: all of it while cropping, else the crop.
    pub(super) fn visible(&self) -> Rect {
        if self.crop.is_some() {
            return self.full();
        }
        self.markup.doc.crop().unwrap_or_else(|| self.full())
    }

    pub(super) fn canvas(&self) -> Rect {
        canvas_area(self.client, self.px(COMMAND_ROW_DIP))
    }

    pub(super) fn shown(&self) -> RectF {
        shown_rect(self.pan, self.zoom, self.output_size())
    }

    /// From picture pixels to window pixels.
    pub(super) fn view(&self) -> ViewTransform {
        if let Some(v) = self.painted_view() {
            return v;
        }
        if let Some(sheet) = self.sheet() {
            return snip_render::frame::view(sheet, self.pan, self.zoom.factor);
        }
        let v = self.visible();
        ViewTransform {
            scale: self.zoom.factor,
            offset: PointF {
                x: self.pan.x - v.left as f32 * self.zoom.factor,
                y: self.pan.y - v.top as f32 * self.zoom.factor,
            },
        }
    }

    /// The picture point under window pixel `p` (its centre).
    pub(super) fn picture_at(&self, p: Point) -> PointF {
        self.view().to_picture(crate::markup::centre(p))
    }

    /// Whether window pixel `p` shows the picture.
    pub(super) fn on_picture(&self, p: Point) -> bool {
        let at = crate::markup::centre(p);
        let s = if self.sheet().is_some() {
            self.on_screen(self.visible())
        } else {
            self.shown()
        };
        self.picture_area().contains(p)
            && at.x >= s.left
            && at.x < s.right
            && at.y >= s.top
            && at.y < s.bottom
    }

    /// The crop rectangle on screen.
    pub(super) fn crop_on_screen(&self) -> Option<Rect> {
        self.crop.map(|c| round_px(self.on_screen(c)))
    }

    /// Picture rectangle `r` (picture pixels) where it shows, in window pixels.
    pub(super) fn on_screen(&self, r: Rect) -> RectF {
        let v = self.view();
        let a = v.point(PointF {
            x: r.left as f32,
            y: r.top as f32,
        });
        let b = v.point(PointF {
            x: r.right as f32,
            y: r.bottom as f32,
        });
        RectF {
            left: a.x,
            top: a.y,
            right: b.x,
            bottom: b.y,
        }
    }

    /// The crop rectangle painted at `at` (on screen) and, while the crop tool comes on or
    /// goes, how it looks then (`None`: in full): the crop tool's, or the one that went
    /// while its marks and dim fade out. Settled (`at` `None`), the crop tool's only.
    pub(super) fn crop_painted(&self, at: Option<Instant>) -> Option<(Rect, Option<CropLook>)> {
        let look = at.and_then(|now| self.crop_motion.look(now));
        let r = match self.crop {
            Some(r) => r,
            None => look.and(self.crop_gone)?,
        };
        Some((round_px(self.on_screen(r)), look))
    }

    /// The zoom that fits the picture in the window ("Best fit").
    fn fit_zoom(&self) -> Zoom {
        let area = self.frame_area();
        let picture = self.output_size();
        let mut viewport = fit_viewport(area, self.scale);
        if self.narrow_panel() {
            // The reservation includes the gap on the panel side. Even a
            // panorama wider than the manual zoom floor allows must fit.
            viewport.w = (area.right - area.left - self.px(12.)).max(1) as u32;
            let across = viewport.w as f32 / picture.w.max(1) as f32;
            return Zoom {
                factor: Zoom::fit(picture, viewport).factor.min(across),
            };
        }
        Zoom::fit(picture, viewport)
    }

    /// Zooms to fit the window and centres the picture, at once.
    pub(super) fn fit(&mut self) {
        self.zoom_glide = None;
        self.zoom = self.fit_zoom();
        self.fitted = true;
        self.pan = PointF { x: 0.0, y: 0.0 };
        self.clamp();
        self.spot_view_changed();
        self.whole = true;
        self.sync_zoom_slider();
    }

    /// A tall picture opens fitted to the window's width with its top at the canvas's
    /// top ([`Zoom::fit_width`]). "Best fit" stays what it is.
    pub(super) fn open_at_width(&mut self) {
        let Some(zoom) =
            Zoom::fit_width(self.output_size(), fit_viewport(self.canvas(), self.scale))
        else {
            return;
        };
        self.zoom = zoom;
        self.fitted = false;
        // As far down as the picture's top may go: the canvas's top.
        self.pan.y = f32::MAX;
        self.clamp();
        self.sync_zoom_slider();
    }

    /// The open zoom flyout's slider and percentage show the zoom as it is now.
    pub(super) fn sync_zoom_slider(&mut self) {
        let fit = self.fit_zoom().factor;
        let factor = self.zoom.factor;
        if let Some(f) = &mut self.markup.flyout {
            let percent = (factor * 100.0).round() as u32;
            f.set_zoom(zoom_slider_position(factor, fit), percent);
        }
    }

    /// The zoom slider pressed or dragged at `x`: the zoom its position stands for, about
    /// the canvas's centre, at once.
    pub(super) fn zoom_slide(&mut self, x: i32) {
        let Some(s) = self
            .markup
            .flyout
            .as_ref()
            .filter(|f| f.kind == FlyoutKind::Zoom)
            .and_then(|f| f.slider)
        else {
            return;
        };
        let factor = zoom_at_slider(s.value_at(x), self.fit_zoom().factor);
        self.zoom_slider_to(factor);
    }

    /// The arrow keys on the zoom slider: `n` zoom steps (as Ctrl+plus and Ctrl+minus)
    /// about the canvas's centre, kept between best fit and maximum zoom, the slider's
    /// ends.
    pub(super) fn zoom_slider_step(&mut self, n: i32) {
        let fit = self.fit_zoom().factor;
        let factor = (self.zoom.factor * ZOOM_STEP.powi(n)).clamp(fit, MAX_ZOOM);
        self.zoom_slider_to(factor);
    }

    /// Home and End on the zoom slider: best fit, or maximum zoom (`end`), its ends.
    pub(super) fn zoom_slider_end(&mut self, end: bool) {
        let factor = if end {
            MAX_ZOOM
        } else {
            self.fit_zoom().factor
        };
        self.zoom_slider_to(factor);
    }

    pub(super) fn zoom_slider_to(&mut self, factor: f32) {
        if factor != self.zoom.factor {
            let (z, pan) = self.zoom.set(factor, self.canvas_centre(), self.pan);
            self.set_view(z, pan);
        }
    }

    pub(super) fn clamp(&mut self) {
        let v = self.output_size();
        let shown = (v.w as f32 * self.zoom.factor, v.h as f32 * self.zoom.factor);
        let area = self.frame_area();
        self.pan = clamp_pan(self.pan, shown, area);
        if self.narrow_panel() && shown.0 <= area.width() as f32 {
            // Leave a small image where it was. Move a larger one only
            // until its right edge clears the panel.
            let centred = clamp_pan(self.pan, shown, self.canvas());
            self.pan.x = centred.x.min((area.right as f32 - shown.0).floor());
        }
    }

    /// Zooms by `n` steps around window point `around`, at once.
    pub(super) fn zoom_by(&mut self, n: i32, around: PointF) {
        let (z, pan) = self.zoom.step(n, around, self.pan);
        if n < 0 && z.factor > self.zoom.factor {
            // Zoom out from an automatic fit below the manual minimum.
            return;
        }
        self.set_view(z, pan);
    }

    /// The zoom and pan shown at `now`: where a zoom glides ([`ZoomGlide`]), else the
    /// window's own.
    pub(super) fn shown_view_at(&self, now: Instant) -> (Zoom, PointF) {
        let to = (self.zoom, self.pan);
        let Some(g) = self.zoom_glide else { return to };
        let t = now.saturating_duration_since(g.since).as_secs_f32() / ZOOM_GLIDE.as_secs_f32();
        glide_view(g.from, to, snip_render::glide(t.min(1.0)))
    }

    /// Whether a zoom still glides at `now`.
    pub(super) fn zoom_gliding(&self, now: Instant) -> bool {
        self.zoom_glide
            .is_some_and(|g| now.saturating_duration_since(g.since) < ZOOM_GLIDE)
    }

    /// `change` changes the zoom (a zoom button, its key, Fit): it glides there from what
    /// shows now, over [`ZOOM_GLIDE`] (at once with Windows' "Animation effects" off).
    /// Input uses where it lands from now on.
    pub(super) fn glide(&mut self, change: impl FnOnce(&mut State)) {
        let now = Instant::now();
        let from = self.shown_view_at(now);
        let origin = self.visible();
        let before = self.zoom.factor;
        change(self);
        self.glide_from(from, origin, now);
        if self.zoom.factor != before {
            self.show_zoom_chip();
        }
    }

    /// The zoom changed: the chip says the new percentage at once, fading in if it was not
    /// showing, and stays [`ZOOM_CHIP_HOLD`] after the last step that changed what it says.
    /// A step within the same percentage (the slider's every move) costs a comparison.
    fn show_zoom_chip(&mut self) {
        let c = self.canvas();
        let percent = (self.zoom.factor * 100.0).round() as u32;
        let key = (percent, c, self.scale);
        if self.zoom_chip.is_some() && self.zoom_chip_key == Some(key) {
            return;
        }
        self.zoom_chip_key = Some(key);
        // Its bottom sits ZOOM_CHIP_ABOVE_DIP over the canvas's bottom edge: the tooltip's
        // own gap below `top` is taken off.
        let bottom = c.bottom - self.px(ZOOM_CHIP_ABOVE_DIP) + self.px(6.0);
        // The old text's buffer, written again.
        let mut text = match self.zoom_chip.take().map(|t| t.text) {
            Some(Cow::Owned(s)) => s,
            _ => String::new(),
        };
        text.clear();
        let _ = std::fmt::Write::write_fmt(&mut text, format_args!("{percent}%"));
        self.zoom_chip = Some(tooltip_above(
            text,
            (c.left + c.right) / 2,
            (bottom, bottom),
            self.scale,
            c,
        ));
        self.zoom_chip_until = self.frame_now() + ZOOM_CHIP_HOLD;
        if !self.arm_timer(ZOOM_CHIP_TIMER, ZOOM_CHIP_HOLD) {
            self.zoom_chip = None;
        }
    }

    /// The view glides from `from` (zoom and pan), shown at `since` for the part of the
    /// picture `origin`, to the window's own. The pan places the visible part's top-left,
    /// so when that part changed (the crop tool on or off, a crop undone) the old pan is
    /// first moved to the new part's top-left: the glide starts from what showed.
    pub(super) fn glide_from(&mut self, from: (Zoom, PointF), origin: Rect, since: Instant) {
        let (zoom, pan) = from;
        let v = self.visible();
        let from = (
            zoom,
            PointF {
                x: pan.x + (v.left - origin.left) as f32 * zoom.factor,
                y: pan.y + (v.top - origin.top) as f32 * zoom.factor,
            },
        );
        if self.animations && from != (self.zoom, self.pan) {
            self.zoom_glide = Some(ZoomGlide { from, since });
        }
    }

    /// A zoom or a scroll: only the canvas changes, the command row stays (the closest safe step to
    /// `Present1`'s scroll rectangle). A zoom
    /// gliding stops where it lands.
    pub(super) fn set_view(&mut self, zoom: Zoom, pan: PointF) {
        self.stop_frame_motion();
        self.zoom_glide = None;
        let zoomed = zoom.factor != self.zoom.factor;
        let previous = self.pan;
        self.zoom = zoom;
        self.pan = pan;
        self.clamp();
        // A wheel turn against an edge must not strand the picture at
        // the panel's fit when it closes.
        self.fitted &= !zoomed
            && self.narrow_panel()
            && (self.pan == previous || zoom.factor < crate::editor::MIN_ZOOM);
        self.spot_view_changed();
        self.parts.push(self.canvas());
        self.sync_zoom_slider();
        if zoomed {
            self.show_zoom_chip();
        }
    }

    pub(super) fn canvas_centre(&self) -> PointF {
        let c = self.canvas();
        PointF {
            x: (c.left + c.right) as f32 / 2.0,
            y: (c.top + c.bottom) as f32 / 2.0,
        }
    }
}
