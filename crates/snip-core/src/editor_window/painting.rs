//! What a frame shows.

use super::*;

/// The canvas under an open flyout, painted off-screen once, for the flyout's acrylic.
pub(super) struct FlyoutScene {
    image: Image,
    target: Target,
    /// Where its top-left pixel is in the window.
    origin: Point,
    /// What it shows ([`State::canvas_key`]).
    key: u64,
    /// How many of [`State::under`]'s changes it shows already.
    pub(super) seen: usize,
}

impl FlyoutScene {
    pub(super) fn behind(&self) -> Behind<'_> {
        Behind {
            image: &self.image,
            origin: self.origin,
        }
    }
    /// Where it lies in the window.
    pub(super) fn area(&self) -> Rect {
        let size = self.target.size();
        Rect {
            left: self.origin.x,
            top: self.origin.y,
            right: self.origin.x + size.w as i32,
            bottom: self.origin.y + size.h as i32,
        }
    }
}

impl State {
    /// What decides the picture of the canvas in `area` under a panel, besides the drawing,
    /// Scan text's words and chips, which [`State::under`] tells by where they changed: where
    /// it is, the view, the crop, the scale, the theme and the accent.
    pub(super) fn canvas_key(&self, area: Rect) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        area.hash(&mut h);
        let v = self.view();
        (
            v.scale.to_bits(),
            v.offset.x.to_bits(),
            v.offset.y.to_bits(),
        )
            .hash(&mut h);
        (self.visible(), self.crop).hash(&mut h);
        (self.dark, self.mica, self.client.w, self.client.h).hash(&mut h);
        (self.accent, snip_render::contrast::generation(), self.scale).hash(&mut h);
        if self.sheet().is_some() {
            self.markup.doc.revision().hash(&mut h);
        }
        self.wheeling.hash(&mut h);
        h.finish()
    }

    /// Whether `scene`, the picture of the canvas in `area` under a panel, is out of date:
    /// what its key holds changed, or one of `changed` (window pixels where the canvas
    /// changed: an edit, Scan text's highlights or chips) that it does not show yet lies
    /// under it. Other repaints leave it.
    pub(super) fn canvas_scene_stale(
        &self,
        area: Option<Rect>,
        scene: Option<&FlyoutScene>,
        changed: &[Rect],
    ) -> bool {
        match (area, scene) {
            (Some(area), Some(scene)) => {
                scene.key != self.canvas_key(area)
                    || changed
                        .iter()
                        .skip(scene.seen)
                        .any(|c| c.intersect(&scene.area()).is_some())
            }
            (Some(_), None) => true,
            (None, _) => false,
        }
    }

    /// How far the flyout showing is into its opening, `None` once open (or with none).
    pub(super) fn flyout_reveal(&self) -> Option<f32> {
        self.flyout_appear().map(|a| a.opacity)
    }

    /// How the flyout showing looks while it opens: its opacity and its slide; `None` once
    /// open (or with none).
    pub(super) fn flyout_appear(&self) -> Option<snip_render::Appear> {
        self.markup.flyout.as_ref()?;
        self.flyout_motion.live(self.frame_now())
    }

    /// The area under the open flyout its acrylic reads: the flyout grown by the blur's
    /// reach (three standard deviations), inside the window.
    pub(super) fn scene_area(&self) -> Option<Rect> {
        self.sample_area(self.markup.flyout.as_ref()?.rect)
    }

    pub(super) fn sample_area(&self, rect: Rect) -> Option<Rect> {
        rect.grow(self.px(ACRYLIC_REACH_DIP))
            .intersect(&self.client_rect())
    }

    /// Paints what the window shows under the open flyout (and round it, by the blur's reach),
    /// for its acrylic. None without acrylic.
    pub(super) fn make_flyout_scene(&mut self) {
        self.flyout_scene = None;
        if !self.acrylic {
            return;
        }
        let area = self.scene_area().or_else(|| {
            // A reset can arrive between closing a flyout and its last frame.
            let (closing, _) = self.flyout_motion.ghost(self.frame_now())?;
            self.sample_area(closing.rect)
        });
        self.flyout_scene = area.and_then(|r| self.flyout_sample(r));
    }

    pub(super) fn flyout_sample(&self, area: Rect) -> Option<FlyoutScene> {
        #[cfg(test)]
        self.flyout_scenes.set(self.flyout_scenes.get() + 1);
        self.panel_scene(area, "flyout")
    }

    pub(super) fn panel_scene(&self, area: Rect, panel: &str) -> Option<FlyoutScene> {
        match self.scene_under(area) {
            Ok(target) => Some(FlyoutScene {
                image: target.as_image(),
                target,
                origin: Point {
                    x: area.left,
                    y: area.top,
                },
                key: self.canvas_key(area),
                seen: self.under.len(),
            }),
            Err(e) => {
                warn!("editor: cannot paint under the {panel}: {e}");
                None
            }
        }
    }

    /// Paints what the window shows in `area` under its panels (the canvas, on Mica's base
    /// colour) off-screen.
    fn scene_under(&self, area: Rect) -> Result<Target, WinError> {
        let mut target = self.renderer.offscreen(area.size())?;
        {
            let mut p = target.begin()?;
            p.translate(-area.left as f32, -area.top as f32, |p| {
                let base = snip_render::window::mica_base(self.dark);
                p.fill_rect(RectF::from(area), base);
                // As it is once the highlights and chips have faded in or out.
                self.paint_canvas_layer(p, None, Some(area), None);
            });
            p.finish()?;
        }
        Ok(target)
    }

    /// Makes what the flyout's frames need (what lies under it, its blurred backdrop and
    /// its shadow, in [`State::backdrop`]) before its first frame, painting nothing.
    pub(super) fn prepare_flyout(&mut self) {
        self.make_flyout_scene();
        let Some(f) = self.markup.flyout.clone() else {
            return;
        };
        let behind = self.flyout_scene.as_ref().map(FlyoutScene::behind);
        let Some(target) = self.target.as_mut() else {
            return;
        };
        let nowhere = RectF::default();
        let (dark, accent) = (self.dark, self.accent);
        let backdrop = &self.backdrop;
        let prepared = target.begin().and_then(|mut p| {
            p.clip(nowhere, |p| {
                paint_flyout_with(
                    p,
                    &f,
                    dark,
                    accent,
                    None,
                    &Motion::SETTLED,
                    backdrop,
                    behind,
                );
            });
            p.finish()
        });
        if let Err(e) = prepared {
            warn!("editor: cannot prepare the flyout: {e}");
        }
    }

    /// Paints `parts` (window pixels; all of it with `None`) into `target`.
    pub(super) fn paint_into(
        &self,
        target: &mut Target,
        parts: Option<&[Rect]>,
    ) -> Result<(), WinError> {
        let client = self.client_rect();
        let areas: Vec<Rect> = match parts {
            Some(p) => p.iter().filter_map(|r| r.intersect(&client)).collect(),
            None => vec![client],
        };
        let now = self.frame_now();
        let frame = CanvasFrame {
            now,
            objects: paint_list(
                &self.markup.doc,
                self.markup.tools.in_progress(),
                self.markup.tools.hidden(),
            ),
            highlights: self.shown_highlights(),
            fades: self.chip_copies.fades(now),
        };
        let mut p = target.begin()?;
        for area in areas {
            p.clip(RectF::from(area), |p| {
                p.clear([0, 0, 0, 0]);
                self.paint_scene(p, area, &frame);
            });
        }
        p.finish()
    }

    fn paint_scene(&self, p: &mut Painter<'_>, area: Rect, frame: &CanvasFrame<'_>) {
        let now = frame.now;
        if snip_render::window::frame_paints_base(self.mica) {
            let base = snip_render::window::mica_base(self.dark);
            p.fill_rect(RectF::from(area), base);
        }
        let canvas = self.canvas();
        let reach = dip_to_px(SHADOW_REACH_DIP, self.scale);
        if area.intersect(&canvas).is_some() {
            self.paint_canvas_layer(p, Some(now), Some(area), Some(frame));
            // Scan text's glow round the picture while it reads.
            p.clip(RectF::from(canvas), |p| {
                self.paint_scan_glow(p, now);
            });
            // A message's toast over the canvas, under the command row: it comes out from under
            // the row.
            if let Some(t) = self.toast_shown()
                && area.intersect(&t.area()).is_some()
            {
                let behind = self.toast_scene.as_ref().map(FlyoutScene::behind);
                p.clip(RectF::from(canvas), |p| {
                    paint_bar_toast(p, &t, self.dark, &self.toast_backdrop, behind);
                });
            }
        }
        if let Some(bar) = self.markup.shown_toolbar()
            && area.intersect(&bar.rect).is_some()
        {
            // Turning into the crop bar or back: the old buttons blend into the new, inside
            // the row.
            p.clip(RectF::from(bar.rect), |p| {
                if let Some((ghost, a)) = self.row_motion.ghost(now) {
                    bar_appearing(p, ghost.scale_percent, Some(a), |p| {
                        let settled = &Motion::SETTLED;
                        paint_command_row(p, &ghost, self.dark, self.accent, None, settled);
                    });
                }
                let entering = self.row_motion.live(now);
                let looks = self.row_looks.motion(now);
                bar_appearing(p, bar.scale_percent, entering, |p| {
                    let (dark, accent) = (self.dark, self.accent);
                    paint_command_row(p, bar, dark, accent, self.row_focus, &looks);
                });
            });
        }
        // The colour picker's bar that went, fading out and sliding up over its acrylic.
        if let Some((ghost, e)) = self.picker_leaving.as_ref().and_then(|m| m.bar_ghost(now))
            && area.intersect(&ghost.rect.grow(reach)).is_some()
        {
            let behind = self
                .picker_scene
                .as_ref()
                .filter(|_| self.picker.is_none())
                .map(FlyoutScene::behind);
            let motion = Motion {
                bar_entrance: Some(e),
                ..Motion::SETTLED
            };
            paint_bar_with(
                p,
                &ghost,
                self.dark,
                self.accent,
                None,
                &motion,
                &self.picker_backdrop,
                behind,
            );
        }
        // The colour picker's bar over the canvas and its toast, under the flyouts.
        if let Some(k) = &self.picker
            && (area.intersect(&k.bar.rect.grow(reach)).is_some()
                || (k.bar.menu_open() && area.intersect(&k.bar.menu.rect.grow(reach)).is_some()))
        {
            let behind = self.picker_scene.as_ref().map(FlyoutScene::behind);
            paint_bar_with(
                p,
                &k.bar,
                self.dark,
                self.accent,
                k.focus,
                &k.motion.motion(now),
                &self.picker_backdrop,
                behind,
            );
        }
        self.paint_over_canvas(p, area);
    }

    /// The canvas with the picture, its drawing, the selected shape's frame and the crop:
    /// what the flyouts' acrylic shows blurred. Scan text's highlights and chips as they
    /// fade in and out at `at`; settled with `None` (for the acrylic's picture).
    fn paint_canvas_layer(
        &self,
        p: &mut Painter<'_>,
        at: Option<Instant>,
        area: Option<Rect>,
        frame: Option<&CanvasFrame<'_>>,
    ) {
        let words_ghost = at
            .and_then(|now| self.words_motion.ghost(now))
            .map(|(h, a)| (h, a.opacity));
        let words_fade = at
            .and_then(|now| self.words_motion.live(now))
            .map(|a| a.opacity);
        let canvas = self.canvas();
        let framing = self.frame_position(at);
        let view = self.view();
        let crop = self.crop_painted(at);
        // While the crop tool comes on or goes round a crop applied before, the part kept
        // shows as at rest and the rest of the picture round it fades in or out with the
        // dim, at this opacity.
        let kept = self.markup.doc.crop().unwrap_or_else(|| self.full());
        let around = crop
            .and_then(|(_, look)| look)
            .filter(|_| kept != self.full())
            .map(|look| look.dim);
        let (part, shown) = match around {
            Some(_) => (kept, self.on_screen(kept)),
            None => (
                self.visible(),
                framing.map_or_else(|| self.shown(), |pos| pos.sheet),
            ),
        };
        let shown_px = shown.whole_pixels();
        let fade = around.unwrap_or(0.0);
        paint_canvas_faded(p, canvas, shown_px, 1.0 - fade, self.dark, self.scale);
        let spot_time = at.unwrap_or_else(|| self.frame_now());
        // While the rest fades round the part kept, both are drawn from the whole picture's.
        let (whole, whole_shown) = match around {
            Some(_) => (self.full(), self.on_screen(self.full())),
            None => (part, framing.map_or(shown, |pos| pos.picture)),
        };
        let spot = self.spot_layer(p, whole, whole_shown, spot_time);
        let owned_list;
        let list = match frame {
            Some(f) => &f.objects,
            None => {
                owned_list = paint_list(
                    &self.markup.doc,
                    self.markup.tools.in_progress(),
                    self.markup.tools.hidden(),
                );
                &owned_list
            }
        };
        // Where the picture shows whole though a crop is applied, so do its filters.
        let uncropped = (kept != self.full() && crop.is_some()).then(|| list.uncropped());
        let whole_list = uncropped.as_ref().unwrap_or(list);
        let list = if part == self.full() {
            whole_list
        } else {
            list
        };
        let backing = self.image.as_ref().map(|image| Backing {
            image,
            origin: Point::default(),
        });
        let prepare = |p: &mut Painter<'_>, list: &PaintList<'_>, shown: RectF| {
            let mut filters = snip_render::PreparedFilters::default();
            p.clip(shown, |p| {
                filters = list.prepare_filters(p, backing.as_ref(), view)
            });
            filters
        };
        let paint_part = |p: &mut Painter<'_>,
                          list: &PaintList<'_>,
                          part: Rect,
                          shown: RectF,
                          filters: snip_render::PreparedFilters| {
            if let Some(image) = &self.image {
                // A wheel burst, or a zoom gliding: the quick interpolation until it settles
                // (a panel's glass shows where the zoom lands from its start).
                if spot {
                    self.draw_spot(p, image, part, shown, spot_time);
                } else if self.wheeling || (at.is_some() && self.zoom_glide.is_some()) {
                    p.bitmap_quick(image, part, shown);
                } else {
                    p.bitmap(image, part, shown);
                }
                p.clip(shown, |p| {
                    // Scan text's highlights lie on the picture, under the drawing; those
                    // that went fade out under those shown.
                    if let Some((g, opacity)) = &words_ghost {
                        let place = self.words_view(g.origin);
                        paint_text_layer_faded(p, g, place, self.accent, *opacity);
                    }
                    let owned_highlights;
                    let highlights = match frame {
                        Some(f) => f.highlights.as_ref(),
                        None => {
                            owned_highlights = self.shown_highlights();
                            owned_highlights.as_ref()
                        }
                    };
                    if let Some(h) = highlights {
                        let place = self.words_view(h.origin);
                        let opacity = words_fade.unwrap_or(1.0);
                        paint_text_layer_faded(p, h, place, self.accent, opacity);
                    }
                    let cull = area.and_then(|a| a.intersect(&canvas)).map(|vis| {
                        let tl = view.to_picture(PointF {
                            x: (vis.left - 1) as f32,
                            y: (vis.top - 1) as f32,
                        });
                        let br = view.to_picture(PointF {
                            x: (vis.right + 1) as f32,
                            y: (vis.bottom + 1) as f32,
                        });
                        RectF {
                            left: tl.x.min(br.x),
                            top: tl.y.min(br.y),
                            right: tl.x.max(br.x),
                            bottom: tl.y.max(br.y),
                        }
                    });
                    let frame = self.markup.caption_frame();
                    filters.paint(
                        p,
                        backing.as_ref(),
                        list,
                        view,
                        cull,
                        self.accent,
                        self.dark,
                        frame.map_or(1., |(_, a)| a),
                    );
                    if let Some((geometry, opacity)) = frame
                        && !self.markup.editing_label()
                    {
                        snip_render::paint_caption_frame(
                            p,
                            geometry,
                            view,
                            self.accent,
                            self.dark,
                            opacity,
                        );
                    }
                });
            }
        };
        p.clip(RectF::from(self.picture_area()), |p| {
            if let Some(pos) = framing {
                p.clip(pos.sheet, |p| {
                    self.paint_paper(p, pos, at);
                    if pos.radius > 0. {
                        let filters = prepare(p, list, pos.picture);
                        p.clip_round_rect(pos.picture, pos.radius, |p| {
                            paint_part(p, list, part, pos.picture, filters)
                        });
                    } else {
                        paint_part(p, list, part, pos.picture, Default::default());
                    }
                });
            } else {
                paint_part(p, list, part, shown, Default::default());
            }
            self.spot_outline(p, spot_time);
            let edge = framing.map_or_else(|| RectF::from(shown_px), |pos| pos.sheet);
            paint_picture_edge_faded(p, edge, 1.0 - fade, self.scale);
            // The whole picture round the part kept, dimmed, with its own shadow and edge:
            // one layer at the fade's opacity, so that over the part kept only the dim
            // changes.
            if let (Some(k), Some((c, _))) = (around, crop)
                && k > 0.0
            {
                let full = self.full();
                let (whole, whole_px) = (self.on_screen(full), self.on_screen(full).whole_pixels());
                let bounds = whole_px.grow(self.px(PICTURE_SHADOW_REACH_DIP));
                let dim_only = CropLook {
                    dim: 1.0,
                    grow: 0.0,
                    marks: 0.0,
                };
                let filters = prepare(p, whole_list, whole);
                p.opacity_within(RectF::from(bounds), k, |p| {
                    paint_picture_shadow(p, canvas, whole_px, 1.0, self.dark, self.scale);
                    paint_part(p, whole_list, full, whole, filters);
                    paint_picture_edge_faded(p, whole_px, 1.0, self.scale);
                    paint_crop_with(p, whole_px, c, self.scale, dim_only);
                });
            }
            if let Some(o) = self.markup.selected_object() {
                paint_selection_frame(p, o, view, self.accent, self.markup.tools.handle_scale());
            }
            if let Some((c, look)) = crop {
                let look = look.unwrap_or(CropLook::IN);
                // Round a crop applied before, the dim came with the layer above.
                let look = match around {
                    Some(_) => CropLook { dim: 0.0, ..look },
                    None => look,
                };
                paint_crop_with(p, shown_px, c, self.scale, look);
            }
            let owned_fades;
            let fades: &[CopyFade] = match frame {
                Some(f) => &f.fades,
                None => {
                    owned_fades = self.chip_copies.fades(at.unwrap_or_else(Instant::now));
                    &owned_fades
                }
            };
            // Chips that went fade out, under those shown, which fade in: each in a layer
            // while it fades, opaque once in.
            let chip = |p: &mut Painter<'_>, c: &Chip, hovered: Option<ControlId>| {
                let (dark, accent) = (self.dark, self.accent);
                paint_chip_with(p, c, hovered, dark, accent, &self.backdrop, fades);
            };
            // Each layer no larger than its chip paints (`chip_layer`), not the canvas.
            let reach = self.px(SHADOW_REACH_DIP);
            if let Some(now) = at {
                for (c, opacity) in self.chips_motion.ghosts(now) {
                    p.opacity_within(chip_layer(&c, reach), opacity, |p| chip(p, &c, None));
                }
            }
            for c in self.shown_chips() {
                let hovered = self.scan.shared.chip_hover;
                match at.and_then(|now| self.chips_motion.live(c, now)) {
                    Some(o) if o <= 0.0 => {}
                    Some(o) if o < 1.0 => {
                        p.opacity_within(chip_layer(c, reach), o, |p| chip(p, c, hovered));
                    }
                    _ => chip(p, c, hovered),
                }
            }
        });
    }

    /// The open flyout, the magnifier and the tooltip, over everything, culled against `area`.
    fn paint_over_canvas(&self, p: &mut Painter<'_>, area: Rect) {
        let reach = dip_to_px(SHADOW_REACH_DIP, self.scale);
        if let Some(strip) = self.markup.pinned_format()
            && area.intersect(&strip.rect.grow(reach)).is_some()
        {
            let behind = self.pinned_scene.as_ref().map(FlyoutScene::behind);
            paint_flyout_with(
                p,
                strip,
                self.dark,
                self.accent,
                None,
                &Motion::SETTLED,
                &self.pinned_backdrop,
                behind,
            );
        }
        // A flyout that closed fades out and slides back, over its acrylic while no other
        // flyout has taken it.
        if let Some((g, t)) = self.flyout_motion.ghost(self.frame_now())
            && area.intersect(&g.rect.grow(reach)).is_some()
        {
            let behind = self
                .flyout_scene
                .as_ref()
                .filter(|_| self.markup.flyout.is_none())
                .map(FlyoutScene::behind);
            paint_flyout_with(
                p,
                &g,
                self.dark,
                self.accent,
                None,
                &Motion::flyout_appearing(t),
                &self.backdrop,
                behind,
            );
        }
        if let Some(f) = &self.markup.flyout
            && area
                .intersect(&self.flyout_looks.paint_bounds(f).grow(reach))
                .is_some()
        {
            let mut motion = match self.flyout_appear() {
                Some(a) => Motion::flyout_appearing(a),
                None => Motion::SETTLED,
            };
            self.flyout_looks.add_to(&mut motion, self.frame_now());
            let behind = self.flyout_scene.as_ref().map(FlyoutScene::behind);
            paint_flyout_with(
                p,
                f,
                self.dark,
                self.accent,
                self.flyout_focus,
                &motion,
                &self.backdrop,
                behind,
            );
        }
        let now = self.frame_now();
        if let Some(view) = self.magnifier_fade.view(self.magnifier.as_ref(), now)
            && area.intersect(&view.magnifier.area()).is_some()
        {
            view.paint(p, self.dark, &self.backdrop);
        }
        if let Some((t, a)) = self.tip_motion.ghost(now)
            && area.intersect(&t.rect.grow(reach)).is_some()
        {
            paint_tooltip_with(p, &t, self.dark, self.scale, a.opacity, &self.backdrop);
        }
        if let Some(t) = &self.tooltip
            && area.intersect(&t.rect.grow(reach)).is_some()
        {
            let opacity = self.tip_motion.live(now).map_or(1.0, |a| a.opacity);
            paint_tooltip_with(p, t, self.dark, self.scale, opacity, &self.backdrop);
        }
        if let Some((t, a)) = self.zoom_chip_motion.ghost(now)
            && area.intersect(&t.rect.grow(reach)).is_some()
        {
            paint_tooltip_tabular(p, &t, self.dark, self.scale, a.opacity, &self.backdrop);
        }
        if let Some(t) = &self.zoom_chip
            && area.intersect(&t.rect.grow(reach)).is_some()
        {
            let opacity = self.zoom_chip_motion.live(now).map_or(1.0, |a| a.opacity);
            paint_tooltip_tabular(p, t, self.dark, self.scale, opacity, &self.backdrop);
        }
        self.paint_question(p, now);
    }
}

/// Per-frame canvas data hoisted once before painting multiple dirty rectangles.
struct CanvasFrame<'a> {
    now: Instant,
    objects: PaintList<'a>,
    highlights: Option<Highlights>,
    fades: Vec<CopyFade>,
}
