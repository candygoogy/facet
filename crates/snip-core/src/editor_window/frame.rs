//! Frame is optional document content. Only choices cross editor boundaries.
//! Keep expensive state, including in-flight wallpaper requests, out of an
//! editor that has never used Frame.

use super::*;
use snip_draw::frame::{Background, COLOURS, Frame};
use snip_geometry::frame::{Layout as Sheet, Ratio as Aspect, Shape, wallpaper::Wallpaper};
use snip_render::{FrameItem, FramePanel, FrameSlider, frame::preview};
use snip_settings::frame::{Look, Ratio, Style as Choices};
use std::sync::mpsc::{self, Receiver, TryRecvError};

mod display;
mod output;
pub(crate) use output::Output;

const LOOKS: [Look; 5] = [
    Look::Match,
    Look::Gradient,
    Look::Colour,
    Look::Wallpaper,
    Look::None,
];
const RATIOS: [Ratio; 4] = [Ratio::Auto, Ratio::Wide, Ratio::Standard, Ratio::Square];

fn shape(style: Choices) -> Shape {
    Shape {
        space: style.space,
        corners: style.corners,
        shadow: style.shadow,
        ratio: match style.ratio {
            Ratio::Auto => Aspect::Auto,
            Ratio::Wide => Aspect::Wide,
            Ratio::Standard => Aspect::Standard,
            Ratio::Square => Aspect::Square,
        },
    }
}

fn make(style: Choices, wallpaper: Option<Arc<Wallpaper>>) -> Option<Frame> {
    let background = match style.look {
        Look::Match => Background::Match(style.matched),
        Look::Gradient => Background::Gradient(style.gradient),
        Look::Colour => Background::Colour(
            COLOURS
                .get(style.colour as usize)
                .copied()
                .unwrap_or(style.custom),
        ),
        Look::Wallpaper => Background::Wallpaper {
            image: wallpaper?,
            blur: style.blur,
        },
        Look::None => Background::None,
    };
    Some(Frame {
        shape: shape(style),
        background,
    })
}

fn restored(frame: &Frame, mut style: Choices) -> Choices {
    style.space = frame.shape.space;
    style.corners = frame.shape.corners;
    style.shadow = frame.shape.shadow;
    style.ratio = match frame.shape.ratio {
        Aspect::Auto => Ratio::Auto,
        Aspect::Wide => Ratio::Wide,
        Aspect::Standard => Ratio::Standard,
        Aspect::Square => Ratio::Square,
    };
    style.look = match &frame.background {
        Background::Match(i) => {
            style.matched = *i;
            Look::Match
        }
        Background::Gradient(i) => {
            style.gradient = *i;
            Look::Gradient
        }
        Background::Colour(rgb) => {
            style.colour = COLOURS.iter().position(|c| c == rgb).map_or_else(
                || {
                    style.custom = *rgb;
                    5
                },
                |i| i as u8,
            );
            Look::Colour
        }
        Background::Wallpaper { blur, .. } => {
            style.blur = *blur;
            Look::Wallpaper
        }
        Background::None => Look::None,
    };
    style
}

struct Request {
    revision: u64,
    choices: Choices,
    receive: Receiver<Result<display::ReadyWallpaper, &'static str>>,
}

/// Only changes to the foreground invalidate Match. A frame revision
/// (including a Corners drag) can still reuse the same native samples.
#[derive(PartialEq, Eq)]
struct Source {
    crop: Rect,
    objects: Vec<u64>,
    spotlight: Option<snip_draw::spotlight::Spotlight>,
}

impl Source {
    fn new(doc: &snip_draw::Document, crop: Rect) -> Self {
        Self {
            crop,
            objects: doc.stamped().map(|(_, stamp, _)| stamp).collect(),
            spotlight: doc.spotlight().cloned(),
        }
    }
}

struct Sampling {
    source: Source,
    live: Option<Arc<()>>,
    receive: Receiver<Option<preview::Samples>>,
}

#[derive(Default)]
pub(super) struct Active {
    load: Option<Request>,
    display: display::Display,
    samples: Option<(Source, Option<preview::Samples>)>,
    sampling: Option<Sampling>,
    reserved: i32,
    exports: output::Exports,
}

impl State {
    fn active_frame(&mut self) -> &mut Active {
        self.framing.get_or_insert_with(Default::default)
    }

    pub(super) fn sheet(&self) -> Option<Sheet> {
        if self.crop.is_some() {
            return None;
        }
        self.markup.doc.frame_layout()
    }

    pub(super) fn frame_area(&self) -> Rect {
        let mut area = self.canvas();
        if let Some(active) = &self.framing {
            area.right -= active.reserved;
        }
        area
    }

    pub(super) fn narrow_panel(&self) -> bool {
        self.markup
            .flyout
            .as_ref()
            .is_some_and(|f| f.narrow_panel())
    }

    // At a manual zoom (or the editor's minimum zoom), the user can
    // pan to either edge. The panel side is outside the picture viewport.
    pub(super) fn picture_area(&self) -> Rect {
        if self.narrow_panel() && self.shown().right > self.frame_area().right as f32 {
            self.frame_area()
        } else {
            self.canvas()
        }
    }

    pub(super) fn place_frame_panel(&mut self) {
        let reserved = match self.markup.flyout.as_ref() {
            Some(f)
                if matches!(f.kind, FlyoutKind::Frame(_) | FlyoutKind::Spotlight(_))
                    && f.rect.left > self.canvas().left + self.px(12.) =>
            {
                self.canvas().right - f.rect.left + self.px(12.)
            }
            _ => 0,
        };
        if self.framing.as_ref().map_or(0, |a| a.reserved) == reserved {
            return;
        }
        let now = self.frame_now();
        let before = self.frame_before(now);
        self.active_frame().reserved = reserved;
        if self.fitted {
            self.fit();
            self.retarget_frame(before, now, false);
        } else {
            self.clamp();
            self.spot_view_changed();
        }
        self.spot_dirty();
    }

    pub(super) fn output_size(&self) -> Size {
        self.sheet()
            .map_or_else(|| self.visible().size(), Sheet::size)
    }

    pub(super) fn frame_panel(&self) -> FramePanel {
        let s = self.frame_style;
        let hue = self.framing.as_ref().and_then(|a| a.display.hue);
        FramePanel {
            on: self.markup.doc.frame().is_some(),
            look: LOOKS.iter().position(|l| *l == s.look).unwrap_or_default() as u8,
            swatch: match s.look {
                Look::Match => s.matched,
                Look::Gradient => s.gradient,
                Look::Colour => s.colour,
                _ => 0,
            },
            custom: s.custom,
            hue: hue.map(|h| (10. * h).round() as u16),
            shape: [
                s.space,
                s.corners,
                s.shadow,
                RATIOS
                    .iter()
                    .position(|r| *r == s.ratio)
                    .unwrap_or_default() as u8,
            ],
            blur: s.blur,
        }
    }

    fn refresh_panel(&mut self) {
        if let Some(FlyoutKind::Frame(old)) = self.markup.flyout.as_ref().map(|f| f.kind) {
            let next = self.frame_panel();
            if next != old {
                self.markup
                    .open_flyout_of(FlyoutKind::Frame(next), &self.layout);
            }
        }
    }

    pub(super) fn frame_loading(&self) -> bool {
        self.framing.as_ref().is_some_and(|a| {
            a.load
                .as_ref()
                .is_some_and(|r| r.revision == self.markup.doc.revision())
        })
    }

    pub(super) fn frame_item(&mut self, item: FrameItem, p: Point) {
        use FrameItem::*;
        let mut s = self.frame_style;
        match item {
            Toggle if self.markup.doc.frame().is_some() || self.frame_loading() => {
                self.commit_with_paper(None, s, false, None);
                return;
            }
            Toggle => {}
            Reset => {
                s = Choices {
                    look: s.look,
                    ..Choices::default()
                }
            }
            Look(i) => {
                if let Some(&v) = LOOKS.get(i as usize) {
                    s.look = v
                } else {
                    return;
                }
            }
            Ratio(i) => {
                if let Some(&v) = RATIOS.get(i as usize) {
                    s.ratio = v
                } else {
                    return;
                }
            }
            Swatch(i) => match s.look {
                snip_settings::frame::Look::Match if i < 3 => s.matched = i,
                snip_settings::frame::Look::Gradient if i < 6 => s.gradient = i,
                snip_settings::frame::Look::Colour if i < 6 => s.colour = i,
                _ => return,
            },
            Slider(key) => {
                if let Some(slider) = self
                    .markup
                    .flyout
                    .as_ref()
                    .and_then(|f| f.slider_for(ControlId::FrameItem(item)))
                {
                    self.frame_value(key, slider.value_at(p.x) as u8);
                }
                return;
            }
        }
        self.choose_frame(s, false);
    }

    pub(super) fn frame_value(&mut self, key: FrameSlider, value: u8) {
        let mut s = self.frame_style;
        use FrameSlider::*;
        match key {
            Space => s.space = value,
            Corners => s.corners = value,
            Shadow => s.shadow = value,
            Blur => s.blur = value,
            Red => s.custom[0] = value,
            Green => s.custom[1] = value,
            Blue => s.custom[2] = value,
        }
        if s != self.frame_style {
            self.choose_frame(s, true)
        }
    }

    fn choose_frame(&mut self, s: Choices, direct: bool) {
        let image = self.markup.doc.frame().and_then(|f| match &f.background {
            Background::Wallpaper { image, .. } => Some(image.clone()),
            _ => None,
        });
        if let Some(next) = make(s, image) {
            self.commit_with_paper(Some(next), s, direct, None);
        } else {
            // Dropping the previous receiver invalidates that exact request,
            // even if the document later returns to its former revision.
            let (send, receive) = mpsc::sync_channel(1);
            let answers = Arc::clone(&self.answers);
            let hwnd = self.hwnd.0 as isize;
            let at = self.to_screen(Point { x: 0, y: 0 });
            let desktop = self.client_rect().translate(at.x, at.y);
            let source = self.markup.doc.crop().unwrap_or_else(|| self.full());
            let client = self.client;
            let load =
                snip_output::open::wallpaper::load(self.capture_area, desktop, move |image| {
                    // Keep the current selection and picture intact until the first
                    // preview is ready. This rasterisation stays on the load worker.
                    let result = image
                        .and_then(|image| display::ReadyWallpaper::new(s, image, source, client));
                    if send.send(result).is_ok() {
                        answers.wake(hwnd)
                    }
                });
            self.active_frame().load = None;
            if load.is_ok() {
                let revision = self.markup.doc.revision();
                self.active_frame().load = Some(Request {
                    revision,
                    choices: s,
                    receive,
                });
            } else {
                self.wallpaper_failed("start worker");
            }
        }
    }

    fn wallpaper_failed(&mut self, step: &'static str) {
        warn!(step, "frame: could not load wallpaper");
        if self.markup.doc.frame().is_none() && self.frame_style.look == Look::Wallpaper {
            // A remembered wallpaper can fail before the first frame exists.
            // Leave this editor able to add a frame on the next press.
            self.frame_style.look = Look::Match;
            self.refresh_panel();
        }
        self.show_toast(ToastKind::Problem, "Couldn’t load the wallpaper".into());
    }

    pub(super) fn frame_answers(&mut self) {
        let Some(active) = self.framing.as_mut() else {
            return;
        };
        if let Some(request) = active.load.take()
            && self.markup.doc.revision() == request.revision
        {
            match request.receive.try_recv() {
                Ok(Ok(ready)) => match ready.upload(&self.renderer, request.choices) {
                    Ok((frame, paper)) => {
                        self.commit_with_paper(Some(frame), request.choices, false, Some(paper))
                    }
                    Err(step) => self.wallpaper_failed(step),
                },
                Ok(Err(step)) => self.wallpaper_failed(step),
                Err(TryRecvError::Empty) => active.load = Some(request),
                Err(TryRecvError::Disconnected) => self.wallpaper_failed("receive"),
            }
        }
        self.receive_preview();
        self.receive_samples();
    }

    fn remember_frame(&mut self, s: Choices) {
        if s != self.frame_style {
            self.frame_style = s;
            self.requests.push(EditorRequest::FrameStyle(s));
        }
    }

    fn commit_with_paper(
        &mut self,
        next: Option<Frame>,
        s: Choices,
        direct: bool,
        paper: Option<display::Paper>,
    ) {
        self.active_frame().load = None;
        if self.markup.doc.frame() == next.as_ref() {
            self.remember_frame(s);
            self.refresh_panel();
            return;
        }
        let now = Instant::now();
        let before = self.frame_before(now);
        let same_input = self
            .markup
            .doc
            .frame()
            .is_some_and(|old| old.shape.corners == s.corners)
            && self
                .framing
                .as_ref()
                .is_some_and(|a| a.display.current == Some(self.markup.doc.revision()));
        if !self.markup.doc.set_frame(next) {
            self.show_toast(
                ToastKind::Problem,
                "This frame is too large for the picture".into(),
            );
            return;
        }
        if let Some(paper) = paper {
            self.install_wallpaper(paper, now);
        }
        self.remember_frame(s);
        self.auto.note(Effect::Changed);
        self.markup.refresh_toolbar();
        self.frame_changed(before, now, direct, same_input);
    }

    pub(super) fn frame_history(&mut self, before: display::Position, now: Instant) {
        self.active_frame().load = None;
        if let Some(frame) = self.markup.doc.frame() {
            self.remember_frame(restored(frame, self.frame_style));
        }
        self.frame_changed(before, now, false, false);
    }

    fn frame_changed(
        &mut self,
        before: display::Position,
        now: Instant,
        direct: bool,
        same_input: bool,
    ) {
        if self.fitted {
            self.fit()
        } else {
            self.clamp();
            self.sync_zoom_slider();
        }
        self.retarget_frame(before, now, direct);
        self.prepare_preview(same_input);
        if direct {
            self.stop_frame_motion();
        }
        self.refresh_panel();
        self.spot_dirty();
    }

    fn sample_hue(&mut self, sheet: Sheet) -> Option<f32> {
        let doc = &self.markup.doc;
        let crop = sheet.source();
        let source = Source::new(doc, crop);
        if let Some(active) = &mut self.framing {
            if let Some(job) = &mut active.sampling
                && job.source != source
            {
                job.live = None;
            }
            if let Some((old, grid)) = &active.samples
                && *old == source
            {
                return grid.as_ref()?.hue(doc, sheet);
            }
            active.samples = None;
        }
        if preview::Samples::independent(doc) {
            let grid = preview::Samples::gather(&self.renderer, &self.picture, doc, crop)?;
            let hue = grid.hue(doc, sheet);
            self.active_frame().samples = Some((source, Some(grid)));
            return hue;
        }
        // One in flight, with no pending queue. On a stale reply, start
        // only the latest requested picture. Never use an old protected hue.
        if self.framing.as_ref().is_some_and(|a| a.sampling.is_some()) {
            return None;
        }
        let (send, receive) = mpsc::sync_channel(1);
        let live = Arc::new(());
        let check = Arc::downgrade(&live);
        let (answers, hwnd) = (Arc::clone(&self.answers), self.hwnd.0 as isize);
        let base = Arc::clone(&self.picture);
        let snapshot = doc.copy_for_painting();
        let backend = self.renderer.backend();
        std::thread::Builder::new()
            .name("frame-colours".into())
            .spawn(move || {
                let grid = Renderer::new(backend).ok().and_then(|r| {
                    preview::Samples::painted(&r, &base, &snapshot, crop, || {
                        check.strong_count() == 0
                    })
                });
                if send.send(grid).is_ok() {
                    answers.wake(hwnd);
                }
            })
            .ok()?;
        self.active_frame().sampling = Some(Sampling {
            source,
            live: Some(live),
            receive,
        });
        None
    }

    pub(super) fn reset_samples(&mut self) {
        if let Some(active) = &mut self.framing {
            active.samples = None;
            if let Some(job) = &mut active.sampling {
                job.live = None;
            }
        }
    }

    fn receive_samples(&mut self) {
        let Some(active) = &mut self.framing else {
            return;
        };
        let Some(job) = active.sampling.take() else {
            return;
        };
        let answer = match job.receive.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => {
                active.sampling = Some(job);
                return;
            }
            Err(TryRecvError::Disconnected) => None,
        };
        let doc = &self.markup.doc;
        let Some(sheet) = doc.frame_layout() else {
            return;
        };
        if !matches!(
            doc.frame().map(|f| &f.background),
            Some(Background::Match(_))
        ) {
            return;
        }
        if job.live.is_some() && job.source == Source::new(doc, sheet.source()) {
            active.samples = Some((job.source, answer));
        }
        active.display.current = None;
        self.check_preview();
    }
}

#[cfg(test)]
impl State {
    /// Shows the look `choices` with `image` in place of the desktop's own wallpaper,
    /// through the same request and reply as the worker's.
    pub(super) fn answer_wallpaper(&mut self, choices: Choices, image: Wallpaper) {
        let source = self.markup.doc.crop().unwrap_or_else(|| self.full());
        let ready = display::ReadyWallpaper::new(choices, Arc::new(image), source, self.client);
        let (send, receive) = mpsc::sync_channel(1);
        let revision = self.markup.doc.revision();
        self.active_frame().load = Some(Request {
            revision,
            choices,
            receive,
        });
        assert!(send.send(ready).is_ok());
        self.frame_answers();
    }

    /// Takes the workers' replies until the frame is drawn in full.
    pub(super) fn finish_frame(&mut self) {
        let start = Instant::now();
        while self
            .framing
            .as_ref()
            .is_some_and(|a| a.sampling.is_some() || a.display.working())
        {
            assert!(start.elapsed().as_secs() < 30, "the frame's workers answer");
            std::thread::sleep(std::time::Duration::from_millis(5));
            self.frame_answers();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wallpaper_failure_preserves_the_picture_and_allows_the_next_click() {
        for enabled in [false, true] {
            let e = super::super::spotlight::tests::editor();
            let mut s = e.state.borrow_mut();
            if enabled {
                s.frame_item(FrameItem::Look(1), Point::default());
            } else {
                // Wallpaper was remembered by a different editor.
                s.frame_style.look = Look::Wallpaper;
            }
            let revision = s.markup.doc.revision();
            let choices = Choices {
                look: Look::Wallpaper,
                ..s.frame_style
            };
            let (send, receive) = mpsc::sync_channel(1);
            s.active_frame().load = Some(Request {
                revision,
                choices,
                receive,
            });
            s.frame_answers();
            assert!(s.active_frame().load.is_some());
            assert_eq!(s.markup.doc.revision(), revision);
            assert!(send.send(Err("decode")).is_ok());
            s.frame_answers();
            assert!(s.active_frame().load.is_none());
            assert_eq!(s.markup.doc.revision(), revision);
            assert_eq!(
                s.frame_style.look,
                if enabled { Look::Gradient } else { Look::Match }
            );
            assert_eq!(s.markup.doc.frame().is_some(), enabled);
        }
    }

    #[test]
    fn choices_round_trip_through_history_without_opening_a_wallpaper() {
        for look in LOOKS {
            for ratio in RATIOS {
                let s = Choices {
                    look,
                    ratio,
                    custom: [5, 9, 13],
                    colour: 5,
                    matched: 2,
                    gradient: 3,
                    space: 99,
                    ..Choices::default()
                };
                if look == Look::Wallpaper {
                    assert!(make(s, None).is_none());
                    continue;
                }
                let f = make(s, None).unwrap();
                let restored = restored(&f, Choices::default());
                assert_eq!(make(restored, None).as_ref(), Some(&f));
                assert_eq!(restored.ratio, ratio);
            }
        }
    }

    #[test]
    fn reset_keeps_the_chosen_background_and_resets_its_settings() {
        use snip_geometry::frame::wallpaper::Position as Fit;
        for look in LOOKS {
            let e = super::super::spotlight::tests::editor();
            let mut s = e.state.borrow_mut();
            let changed = Choices {
                look,
                matched: 2,
                gradient: 3,
                colour: 5,
                custom: [5, 9, 13],
                space: 20,
                corners: 30,
                shadow: 10,
                ratio: Ratio::Square,
                blur: 80,
            };
            if look == Look::Wallpaper {
                let full = s.full();
                let wall = Wallpaper::new(full, full, Fit::Fill, [40, 20, 10], None).unwrap();
                s.answer_wallpaper(changed, wall);
            } else {
                s.choose_frame(changed, false);
            }
            assert_eq!(s.frame_style, changed);

            s.frame_item(FrameItem::Reset, Point::default());
            let reset = Choices {
                look,
                ..Choices::default()
            };
            assert_eq!(s.frame_style, reset);
            let shown = restored(s.markup.doc.frame().unwrap(), Choices::default());
            assert_eq!(shown, reset);
        }
    }

    #[test]
    fn second_frame_press_during_wallpaper_load_opens_options_without_cancelling() {
        use snip_geometry::frame::wallpaper::Position as Fit;
        let e = super::super::spotlight::tests::editor();
        let mut s = e.state.borrow_mut();
        let source = s.full();
        s.client = Size { w: 1400, h: 800 };
        s.relayout();
        let wall = Wallpaper::new(source, source, Fit::Fill, [40, 20, 10], None).unwrap();
        let choices = Choices {
            look: Look::Wallpaper,
            blur: 0,
            shadow: 0,
            ..Choices::default()
        };
        let ready =
            display::ReadyWallpaper::new(choices, Arc::new(wall), source, s.client).unwrap();
        s.frame_style = choices;
        let (send, receive) = mpsc::sync_channel(1);
        let revision = s.markup.doc.revision();
        s.active_frame().load = Some(Request {
            revision,
            choices,
            receive,
        });
        s.frame_answers();
        assert!(s.markup.doc.frame().is_none());

        s.click_toolbar(ControlId::Frame, false);
        assert!(
            matches!(
                s.markup.flyout.as_ref().map(|f| f.kind),
                Some(FlyoutKind::Frame(_))
            ),
            "second Frame press while loading should open options"
        );
        assert!(
            send.send(Ok(ready)).is_ok(),
            "second Frame press while loading cancelled the wallpaper request"
        );
        s.frame_answers();
        assert!(
            s.markup.doc.frame().is_some(),
            "wallpaper frame should arrive"
        );
        assert!(
            matches!(
                s.markup.flyout.as_ref().map(|f| f.kind),
                Some(FlyoutKind::Frame(FramePanel { on: true, .. }))
            ),
            "options panel should stay open and show the frame as on"
        );
    }
}
