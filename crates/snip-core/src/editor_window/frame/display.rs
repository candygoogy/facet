//! Maintain independent paper and shadow textures. The foreground stays on
//! the normal high-quality editor path, including the tile cache, handles,
//! selection and text. A worker sees only wallpaper and shadow parameters.

use super::*;

const ENTER: f32 = 0.250;
const EXIT: f32 = 0.167;
const CHANGE: f32 = 0.083;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::editor_window) struct Position {
    pub(in crate::editor_window) sheet: RectF,
    pub(in crate::editor_window) picture: RectF,
    pub(in crate::editor_window) radius: f32,
    amount: f32,
    paper: f32,
}

impl Position {
    fn between(self, to: Self, elapsed: f32) -> Self {
        let t = if to.amount == 0. {
            snip_render::accelerate((elapsed / EXIT).min(1.))
        } else {
            snip_render::glide((elapsed / ENTER).min(1.))
        };
        let mix = |a: f32, b: f32| a + (b - a) * t;
        let rect = |a: RectF, b: RectF| RectF {
            left: mix(a.left, b.left),
            top: mix(a.top, b.top),
            right: mix(a.right, b.right),
            bottom: mix(a.bottom, b.bottom),
        };
        Self {
            sheet: rect(self.sheet, to.sheet),
            picture: rect(self.picture, to.picture),
            radius: mix(self.radius, to.radius),
            amount: mix(self.amount, to.amount),
            paper: self.paper + (to.paper - self.paper) * (elapsed / CHANGE).min(1.),
        }
    }

    pub(in crate::editor_window) fn transform(self, part: Rect) -> ViewTransform {
        let scale = (self.picture.right - self.picture.left) / part.width() as f32;
        ViewTransform {
            scale,
            offset: PointF {
                x: self.picture.left - part.left as f32 * scale,
                y: self.picture.top - part.top as f32 * scale,
            },
        }
    }
}

#[derive(Clone, PartialEq)]
struct Key {
    background: Background,
    size: Size,
    hue: Option<f32>,
    limit: Size,
}

impl Key {
    fn texture(&self) -> Option<Bitmap> {
        preview::paper(&self.background, self.size, self.hue, self.limit)
    }
}

pub(super) struct Paper {
    key: Key,
    image: Option<Image>,
}

fn wallpaper_limit(client: Size) -> Size {
    Size {
        w: client.w.clamp(1, 2560),
        h: client.h.clamp(1, 1600),
    }
}

pub(super) struct ReadyWallpaper(Key, Bitmap);

impl ReadyWallpaper {
    pub(super) fn new(
        s: Choices,
        image: Arc<Wallpaper>,
        source: Rect,
        client: Size,
    ) -> Result<Self, &'static str> {
        let sheet = Sheet::new(source, shape(s)).ok_or("layout")?;
        let key = Key {
            background: Background::Wallpaper {
                image,
                blur: s.blur,
            },
            size: sheet.size(),
            hue: None,
            limit: wallpaper_limit(client),
        };
        let pixels = key.texture().ok_or("rasterise")?;
        Ok(Self(key, pixels))
    }

    pub(super) fn upload(
        self,
        renderer: &Renderer,
        choices: Choices,
    ) -> Result<(Frame, Paper), &'static str> {
        let Self(key, pixels) = self;
        let image = renderer.image(&pixels).map_err(|_| "upload")?;
        let frame = Frame {
            background: key.background.clone(),
            shape: shape(choices),
        };
        Ok((
            frame,
            Paper {
                key,
                image: Some(image),
            },
        ))
    }
}

impl Paper {
    fn paint(&self, p: &mut Painter<'_>, state: &State, sheet: RectF, opacity: f32) {
        if opacity <= 0. {
            return;
        }
        let draw = |p: &mut Painter<'_>| match self.key.background {
            Background::None => {
                preview::checker(p, sheet, state.canvas(), state.dark, state.px(9.))
            }
            Background::Colour([r, g, b]) => p.fill_rect(sheet, [b, g, r, 255]),
            _ => {
                if let Some(image) = &self.image {
                    let size = image.size();
                    p.bitmap_quick(
                        image,
                        Rect {
                            left: 0,
                            top: 0,
                            right: size.w as i32,
                            bottom: size.h as i32,
                        },
                        sheet,
                    );
                }
            }
        };
        if opacity >= 1. {
            draw(p)
        } else {
            p.opacity_within(sheet, opacity, draw)
        }
    }
}

type Atlas = (preview::Edge, Bitmap);
type Wall = (Key, Bitmap);

#[derive(Default)]
pub(super) struct Display {
    pub(super) current: Option<u64>,
    pub(super) hue: Option<f32>,
    generation: u64,
    limit: Option<Size>,
    paper: Option<Paper>,
    fading: Option<(Paper, Instant)>,
    shadow: Option<(preview::Edge, Image)>,
    job: Option<Receiver<(Option<Atlas>, Option<Wall>)>>,
    travel: Option<(Position, Instant, bool)>,
    painting: Option<Position>,
}

impl Display {
    #[cfg(test)]
    pub(super) fn working(&self) -> bool {
        self.job.is_some()
    }

    fn set_paper(&mut self, new: Paper, fade: bool, now: Instant) {
        let start = match &self.fading {
            Some((from, start)) if fade && from.key == new.key => {
                let left = std::time::Duration::from_secs_f32(CHANGE)
                    .saturating_sub(now.saturating_duration_since(*start));
                now.checked_sub(left).unwrap_or(now)
            }
            _ => now,
        };
        let old = self.paper.replace(new);
        self.fading = old.filter(|_| fade).map(|p| (p, start));
    }
    fn running(&self, now: Instant) -> bool {
        self.travel.is_some_and(|(_, start, out)| {
            now.saturating_duration_since(start).as_secs_f32() < if out { EXIT } else { ENTER }
        }) || self
            .fading
            .as_ref()
            .is_some_and(|(_, start)| now.saturating_duration_since(*start).as_secs_f32() < CHANGE)
    }
}

impl State {
    fn destination(&self) -> Position {
        let sheet = self.shown();
        let layout = self.sheet();
        let amount = if layout.is_some() { 1. } else { 0. };
        Position {
            sheet,
            picture: self.on_screen(self.visible()),
            radius: layout.map_or(0., |l| l.radius() * self.zoom.factor),
            amount,
            paper: amount,
        }
    }

    pub(in crate::editor_window) fn frame_before(&self, now: Instant) -> Position {
        let to = self.destination();
        match self.framing.as_ref().and_then(|a| a.display.travel) {
            Some((from, since, _)) => {
                from.between(to, now.saturating_duration_since(since).as_secs_f32())
            }
            None => to,
        }
    }

    pub(super) fn retarget_frame(&mut self, before: Position, now: Instant, direct: bool) {
        self.zoom_glide = None;
        let to = self.destination();
        let travel =
            (self.animations && !direct && before != to).then_some((before, now, to.amount == 0.));
        self.active_frame().display.travel = travel;
    }

    pub(in crate::editor_window) fn stop_frame_motion(&mut self) {
        if let Some(active) = &mut self.framing {
            active.display.travel = None;
            active.display.fading = None;
        }
    }

    pub(in crate::editor_window) fn frame_running(&self, now: Instant) -> bool {
        self.framing
            .as_ref()
            .is_some_and(|a| a.display.running(now))
    }

    pub(in crate::editor_window) fn sample_frame(&mut self, now: Instant) {
        let Some(active) = &mut self.framing else {
            return;
        };
        if !active.display.running(now) {
            active.display.travel = None;
            active.display.fading = None;
            if self.markup.doc.frame().is_none() {
                active.display = Display::default();
            }
            return;
        }
        let position = self.frame_before(now);
        self.active_frame().display.painting = Some(position);
    }

    pub(in crate::editor_window) fn finish_frame_paint(&mut self) {
        if let Some(active) = &mut self.framing {
            active.display.painting = None;
        }
    }

    pub(in crate::editor_window) fn frame_position(&self, at: Option<Instant>) -> Option<Position> {
        if self.crop.is_some() {
            return None;
        }
        if at.is_some()
            && let Some(sample) = self.framing.as_ref()?.display.painting
        {
            return Some(sample);
        }
        self.sheet().map(|_| self.destination())
    }

    pub(in crate::editor_window) fn painted_view(&self) -> Option<ViewTransform> {
        Some(
            self.framing
                .as_ref()?
                .display
                .painting?
                .transform(self.visible()),
        )
    }

    pub(in crate::editor_window) fn paint_paper(
        &self,
        p: &mut Painter<'_>,
        pos: Position,
        at: Option<Instant>,
    ) {
        let Some(active) = &self.framing else { return };
        let d = &active.display;
        let mut opacity = pos.paper;
        if let (Some((old, start)), Some(now)) = (&d.fading, at) {
            let t = (now.saturating_duration_since(*start).as_secs_f32() / CHANGE).min(1.);
            if t < 1. {
                old.paint(p, self, pos.sheet, pos.paper);
                opacity *= t;
            }
        }
        if let Some(paper) = &d.paper {
            paper.paint(p, self, pos.sheet, opacity)
        }
        if let Some((edge, image)) = &d.shadow {
            let paint = |p: &mut Painter<'_>| {
                edge.paint(p, image, pos.picture, pos.transform(self.visible()).scale)
            };
            if pos.amount >= 1. {
                paint(p)
            } else {
                p.opacity_within(pos.sheet, pos.amount, paint)
            }
        }
    }

    pub(in crate::editor_window) fn check_preview(&mut self) {
        if self.markup.doc.frame().is_none() || self.crop.is_some() {
            return;
        }
        let rev = self.markup.doc.revision();
        if self.framing.as_ref().is_none_or(|a| {
            a.display.current != Some(rev)
                || a.display.generation != self.built_on
                || a.display.limit != Some(self.client)
        }) {
            self.prepare_preview(false);
            self.refresh_panel();
            self.invalidate_frame();
        }
    }

    pub(super) fn install_wallpaper(&mut self, paper: Paper, now: Instant) {
        let (generation, fade) = (self.built_on, self.animations);
        let d = &mut self.active_frame().display;
        if d.generation != generation {
            *d = Display {
                generation,
                ..Display::default()
            };
        }
        d.set_paper(paper, fade, now);
    }

    pub(super) fn prepare_preview(&mut self, reuse_hue: bool) {
        let Some(sheet) = self.sheet() else {
            self.reset_samples();
            return;
        };
        let Some(frame) = self.markup.doc.frame().cloned() else {
            return;
        };
        let rev = self.markup.doc.revision();
        let edge = preview::Edge::new(sheet, frame.shape);
        let now = Instant::now();
        let matched = matches!(frame.background, Background::Match(_));
        let old = self.framing.as_ref().map(|a| &a.display);
        let unchanged =
            old.is_some_and(|d| d.current == Some(rev) && d.generation == self.built_on);
        let was_match = old
            .and_then(|d| d.paper.as_ref())
            .is_some_and(|p| matches!(p.key.background, Background::Match(_)));
        let hue = if !matched {
            None
        } else if (reuse_hue || unchanged) && was_match {
            old.and_then(|d| d.hue)
        } else {
            self.sample_hue(sheet)
        };
        let wallpaper = matches!(frame.background, Background::Wallpaper { .. });
        let key = Key {
            background: frame.background,
            size: sheet.size(),
            hue,
            limit: if wallpaper {
                wallpaper_limit(self.client)
            } else {
                Size { w: 128, h: 128 }
            },
        };
        let renderer = self.renderer.clone();
        let (generation, client, animations) = (self.built_on, self.client, self.animations);
        let (answers, hwnd) = (Arc::clone(&self.answers), self.hwnd.0 as isize);
        let d = &mut self.active_frame().display;
        if d.generation != generation {
            let travel = d.travel;
            *d = Display {
                travel,
                generation,
                ..Display::default()
            };
        }
        // Never keep a derived swatch in a transition once the pixels or
        // their protection may have changed.
        if !unchanged && !reuse_hue {
            d.fading = None;
            if was_match {
                d.paper = None;
            }
        }
        d.current = Some(rev);
        d.limit = Some(client);
        d.hue = hue;
        let changed = d.paper.as_ref().is_none_or(|paper| paper.key != key);
        let mut wall = None;
        if changed {
            if wallpaper {
                wall = Some(key);
            } else {
                let fade = animations
                    && d.paper
                        .as_ref()
                        .is_some_and(|p| p.key.background != key.background);
                let image = key.texture().and_then(|b| renderer.image(&b).ok());
                d.set_paper(Paper { key, image }, fade, now);
            }
        }
        if frame.shape.shadow == 0 {
            d.shadow = None;
        }
        let need_edge =
            frame.shape.shadow > 0 && d.shadow.as_ref().is_none_or(|(old, _)| *old != edge);
        if d.job.is_some() || (!need_edge && wall.is_none()) {
            return;
        }
        let (send, receive) = mpsc::sync_channel(1);
        // Only one rasterisation at a time. On completion, compare with the
        // latest desired keys. Intermediate slider positions are never queued.
        if std::thread::Builder::new()
            .name("frame-preview".into())
            .spawn(move || {
                let atlas = if need_edge {
                    edge.bitmap().map(|b| (edge, b))
                } else {
                    None
                };
                let paper = wall.and_then(|key| key.texture().map(|b| (key, b)));
                if send.send((atlas, paper)).is_ok() {
                    answers.wake(hwnd)
                }
            })
            .is_ok()
        {
            d.job = Some(receive);
        }
    }

    pub(super) fn receive_preview(&mut self) {
        let Some(d) = self.framing.as_mut().map(|a| &mut a.display) else {
            return;
        };
        let Some(job) = d.job.take() else { return };
        let (atlas, wall) = match job.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                d.job = Some(job);
                return;
            }
            Err(TryRecvError::Disconnected) => return,
        };
        let Some(frame) = self.markup.doc.frame() else {
            return;
        };
        let Some(sheet) = self.markup.doc.frame_layout() else {
            return;
        };
        let mut produced = false;
        if let Some((edge, b)) = atlas {
            produced = true;
            if edge == preview::Edge::new(sheet, frame.shape) {
                let Ok(image) = self.renderer.image(&b) else {
                    return;
                };
                d.shadow = Some((edge, image));
            }
        }
        if let Some((key, b)) = wall {
            produced = true;
            if key.background == frame.background && key.size == sheet.size() {
                let Ok(image) = self.renderer.image(&b) else {
                    return;
                };
                let fade = self.animations
                    && d.paper
                        .as_ref()
                        .is_some_and(|p| !matches!(p.key.background, Background::Wallpaper { .. }));
                d.set_paper(
                    Paper {
                        key,
                        image: Some(image),
                    },
                    fade,
                    Instant::now(),
                );
            }
        }
        if produced {
            self.prepare_preview(false);
            self.invalidate_frame();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_pixel_border_leaves_every_sheet_pixel_intact() {
        let e = crate::editor_window::spotlight::tests::editor();
        let s = e.state.borrow();
        let mut target = s.renderer.offscreen(Size { w: 500, h: 400 }).unwrap();
        let sheet = RectF {
            left: 100.5,
            top: 150.5,
            right: 400.5,
            bottom: 350.5,
        };
        let red = [0, 0, 255, 255];
        for scale in [100, 125, 150, 175, 200, 225, 250] {
            let mut p = target.begin().unwrap();
            p.clear([255; 4]);
            p.clip(sheet, |p| p.fill_rect(sheet.grow(2.), red));
            paint_picture_edge_faded(&mut p, sheet, 1., false, scale);
            p.finish().unwrap();
            let image = target.read_back().unwrap();
            for ((x, y), (a, b)) in [
                ((100, 240), (99, 240)),
                ((399, 240), (400, 240)),
                ((200, 150), (200, 149)),
                ((200, 349), (200, 350)),
            ] {
                assert_eq!(image.pixel(x, y), Some(red), "{scale}% at {x},{y}");
                let edge = image.pixel(a, b).unwrap();
                assert!(
                    edge[2] < 210 && edge[1] == edge[2],
                    "{scale}% at {a},{b}: {edge:?}"
                );
            }
        }
    }

    #[test]
    fn narrow_panel_frame_border_meets_the_sheet_on_all_four_sides() {
        let e = crate::editor_window::spotlight::tests::editor();
        let mut s = e.state.borrow_mut();
        s.client = Size { w: 600, h: 500 };
        s.dark = false;
        s.frame_style.look = Look::Colour;
        s.frame_style.colour = 5;
        s.frame_style.custom = [255, 0, 0];
        s.frame_style.space = 52;
        s.toggle_frame();
        s.finish_frame();
        let mut target = s.renderer.offscreen(s.client).unwrap();
        for scale in [100, 125, 150, 175, 200, 225, 250] {
            s.scale = scale;
            s.zoom = Zoom { factor: 1.001 };
            s.pan = PointF {
                x: 100.75,
                y: 180.9,
            };
            let r = round_px(s.shown());
            let mut p = target.begin().unwrap();
            p.fill_rect(RectF::from(s.canvas()), [255; 4]);
            s.paint_canvas_layer(&mut p, None, None, None);
            p.finish().unwrap();
            let pixels = target.read_back().unwrap();
            for (x, y) in [
                (r.left - 1, 240),
                (r.right, 240),
                (230, r.top - 1),
                (230, r.bottom),
            ] {
                let pixel = pixels.pixel(x as u32, y as u32).unwrap();
                assert!(pixel[2] < 210, "{scale}% {x},{y}: {pixel:?}");
            }
        }
    }

    #[test]
    fn wallpaper_is_ready_before_selection_and_stale_answers_are_discarded() {
        use snip_geometry::frame::wallpaper::Position as Fit;
        for stale in [false, true] {
            let e = crate::editor_window::spotlight::tests::editor();
            let mut s = e.state.borrow_mut();
            let source = s.full();
            s.client = source.size();
            let wall = Wallpaper::new(source, source, Fit::Fill, [40, 20, 10], None).unwrap();
            let choices = Choices {
                look: Look::Wallpaper,
                blur: 0,
                shadow: 0,
                ..Choices::default()
            };
            let ready = ReadyWallpaper::new(choices, Arc::new(wall), source, s.client).unwrap();
            let (send, receive) = mpsc::sync_channel(1);
            let revision = s.markup.doc.revision();
            s.active_frame().load = Some(Request {
                revision,
                choices,
                receive,
            });
            s.frame_answers();
            assert!(s.markup.doc.frame().is_none());
            assert!(s.active_frame().display.paper.is_none());
            assert!(send.send(Ok(ready)).is_ok());
            if stale {
                assert!(s.markup.doc.set_frame(make(Choices::default(), None)));
            }
            s.frame_answers();
            assert_eq!(s.frame_style.look == Look::Wallpaper, !stale);
            let d = &s.active_frame().display;
            assert_eq!(d.paper.as_ref().is_some_and(|p| p.image.is_some()), !stale);
            assert!(d.job.is_none());
        }
    }

    #[test]
    fn reversing_paper_preserves_its_blend() {
        let surface = |i| Paper {
            key: Key {
                background: Background::Gradient(i),
                size: Size::default(),
                limit: Size::default(),
                hue: None,
            },
            image: None,
        };
        let mut d = Display::default();
        let now = Instant::now();
        d.set_paper(surface(0), false, now);
        d.set_paper(surface(1), true, now);
        let back = now + std::time::Duration::from_millis(22);
        d.set_paper(surface(0), true, back);
        let (_, start) = d.fading.unwrap();
        assert_eq!(
            back.duration_since(start),
            std::time::Duration::from_secs_f32(CHANGE) - std::time::Duration::from_millis(22)
        );
    }

    #[test]
    fn picture_and_corner_glide_together_and_paper_finishes_first() {
        let sheet = RectF {
            left: 0.,
            top: 0.,
            right: 100.,
            bottom: 100.,
        };
        let start = Position {
            sheet,
            picture: sheet,
            radius: 0.,
            amount: 0.,
            paper: 0.,
        };
        let end = Position {
            sheet,
            picture: RectF {
                left: 10.,
                top: 10.,
                right: 90.,
                bottom: 90.,
            },
            radius: 10.,
            amount: 1.,
            paper: 1.,
        };
        let mid = start.between(end, CHANGE);
        assert_eq!(mid.paper, 1.);
        assert_eq!(mid.picture.left, mid.radius);
        assert!(mid.radius > 0. && mid.radius < 10.);
        assert_eq!(start.between(end, ENTER), end);
        assert_eq!(mid.between(start, 0.), mid);
        assert_eq!(end.between(start, EXIT), start);
    }
}
