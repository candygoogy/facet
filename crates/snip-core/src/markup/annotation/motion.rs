//! Only the frame fades. Never retain a copy of the user's text for an exit.
use super::{Instant, Markup, Rect, TextBox};

#[derive(Clone, Debug)]
pub(in crate::markup) struct FrameFade {
    shape: TextBox,
    began: Instant,
    opacity: f32,
    leaving: bool,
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
        let entering = visible && self.caption_fade.as_ref().is_none_or(|f| f.leaving);
        if entering {
            self.caption_fade = Some(Box::new(FrameFade {
                shape: TextBox::default(),
                began: now,
                opacity: 0.,
                leaving: false,
            }));
        }
        let f = self.caption_fade.as_mut()?;
        if let Some(d) = &self.draft {
            f.shape.rect = d.label.rect;
            f.shape.angle = d.label.angle;
            f.shape.handle_scale = self.tools.handle_scale();
            if f.opacity == 1. {
                return None;
            }
        } else if !f.leaving {
            f.began = now;
            f.leaving = true;
        }
        let t = (now.saturating_duration_since(f.began).as_secs_f32() / 0.10).min(1.);
        let remaining = (1. - t) * (1. - t);
        f.opacity = if visible {
            1. - 0.75 * remaining
        } else {
            f.opacity.min(remaining)
        };
        let area = crate::markup::outer(f.shape.edit_bounds(), 2.);
        if !visible && t >= 1. {
            self.caption_fade = None;
        }
        self.revision += 1;
        Some((area, t < 1.))
    }
}
