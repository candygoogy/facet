//! Only the frame fades. Never retain a copy of the user's text for an exit.
use super::{Instant, Markup, Rect, TextBox};

/// How long the frame takes to fade the whole way, in or out, linear: Windows 11's fade
/// (`ControlFasterAnimationDuration`). Part of the way takes its share, from what shows.
const FRAME_FADE_S: f32 = snip_geometry::design::motion::FASTER_MS as f32 / 1000.0;
/// Where a fresh frame's fade in starts: a quarter shown, so it is there at once.
const FRAME_FROM: f32 = 0.25;

#[derive(Clone, Debug)]
pub(in crate::markup) struct FrameFade {
    shape: TextBox,
    began: Instant,
    /// Its opacity when it set off, and where it goes (1.0 in, 0.0 out).
    from: f32,
    to: f32,
    opacity: f32,
}

impl FrameFade {
    fn at(&self, now: Instant) -> f32 {
        let way = (self.to - self.from).abs();
        if way <= 0.0 {
            return self.to;
        }
        let t = (now.saturating_duration_since(self.began).as_secs_f32() / (FRAME_FADE_S * way))
            .min(1.);
        self.from + (self.to - self.from) * t
    }

    /// It sets off at `now` towards `to`, from what shows.
    fn turn(&mut self, to: f32, now: Instant) {
        self.from = self.at(now);
        self.to = to;
        self.began = now;
    }
}

impl Markup {
    pub(crate) fn caption_frame(&self) -> Option<(&TextBox, f32)> {
        self.caption_fade
            .as_ref()
            .map(|fade| (&fade.shape, fade.opacity))
    }

    /// Return the damage in picture coordinates and whether to schedule another frame.
    pub(crate) fn step_caption(&mut self, now: Instant, animate: bool) -> Option<(Rect, bool)> {
        if !animate {
            self.caption_fade = None;
            return None;
        }
        let visible = self.draft.is_some();
        if visible && self.caption_fade.is_none() {
            self.caption_fade = Some(Box::new(FrameFade {
                shape: TextBox::default(),
                began: now,
                from: FRAME_FROM,
                to: 1.,
                opacity: FRAME_FROM,
            }));
        }
        let f = self.caption_fade.as_mut()?;
        let to = if visible { 1. } else { 0. };
        if f.to != to {
            f.turn(to, now);
        }
        if let Some(d) = &self.draft {
            f.shape.rect = d.label.rect;
            f.shape.angle = d.label.angle;
            f.shape.handle_scale = self.tools.handle_scale();
            if f.opacity == 1. {
                return None;
            }
        }
        f.opacity = f.at(now);
        let moving = f.opacity != f.to;
        let area = crate::markup::outer(f.shape.edit_bounds(), 2.);
        if !visible && !moving {
            self.caption_fade = None;
        }
        self.revision += 1;
        Some((area, moving))
    }
}
