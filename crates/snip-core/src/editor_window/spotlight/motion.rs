//! Keep the spring cosmetic. Hit testing and output always use the chosen
//! source rectangle, even half way between two targets.
use super::*;
use snip_geometry::design::motion as table;
use snip_render::{LineOpacity, Spring, appear_out_px};

const VEIL: Duration = Duration::from_millis(table::FAST_MS);

struct Mark {
    spring: Spring,
    fade: LineOpacity,
}

impl Mark {
    fn new(r: Rect, scale: u32, now: Instant, animate: bool, enter: bool) -> Self {
        let target = RectF::from(r);
        let mut spring = Spring::new(
            table::SPRING_PER_S,
            if animate && enter {
                target.grow(appear_out_px(scale))
            } else {
                target
            },
            now,
        );
        spring.retarget(target, now);
        let fade = LineOpacity {
            from: if animate { 0. } else { 1. },
            ..LineOpacity::full(now)
        };
        Self { spring, fade }
    }

    fn set(&mut self, r: Option<Rect>, scale: u32, now: Instant) {
        let to = if let Some(r) = r {
            if self.spring.target() != r.into() {
                self.spring.retarget_peer(r.into(), scale, now);
            }
            1.
        } else {
            0.
        };
        if self.fade.to != to {
            self.fade = LineOpacity {
                from: self.fade.at(now),
                to,
                since: now,
            };
        }
    }

    fn running(&self, now: Instant) -> bool {
        !self.fade.done(now) || (self.fade.to > 0. && !self.spring.seated(now))
    }
}

#[derive(Default)]
pub(super) struct Motion {
    hover: Option<Mark>,
    lights: Vec<Mark>,
    veil: Option<LineOpacity>,
}

impl Motion {
    pub(super) fn veil(&self, now: Instant) -> f32 {
        let Some(v) = self.veil else { return 0. };
        let rate = now.saturating_duration_since(v.since).as_secs_f32() / VEIL.as_secs_f32();
        v.from + (v.to - v.from).clamp(-rate, rate)
    }

    pub(super) fn running(&self, now: Instant) -> bool {
        self.veil.is_some_and(|v| self.veil(now) != v.to)
            || self
                .hover
                .iter()
                .chain(&self.lights)
                .any(|m| m.running(now))
    }

    pub(super) fn point(&mut self, r: Option<Rect>, scale: u32, now: Instant, animate: bool) {
        if animate
            && let Some(m) = &mut self.hover
            && (m.fade.to > 0. || !m.fade.done(now))
        {
            m.set(r, scale, now);
        } else {
            self.hover = r.map(|r| Mark::new(r, scale, now, animate, true));
        }
    }

    pub(super) fn sync(
        &mut self,
        lights: &[Light],
        scale: u32,
        now: Instant,
        animate: bool,
        direct: bool,
    ) {
        let to = if lights.is_empty() { 0. } else { 1. };
        let from = if animate { self.veil(now) } else { to };
        self.veil = Some(LineOpacity {
            from,
            to,
            since: now,
        });
        if !animate || direct {
            self.lights = lights
                .iter()
                .map(|l| Mark::new(l.rect, scale, now, false, false))
                .collect();
            return;
        }
        // Retarget a single changed level. Shift and removal cross-fade
        // independently. Keep the final holes open as the whole veil lifts.
        let mut old = std::mem::take(&mut self.lights);
        old.retain(|m| from > 0. && (m.fade.to != 0. || !m.fade.done(now)));
        if lights.is_empty() {
            self.lights = old;
            return;
        }
        let mut add = None;
        for l in lights {
            if let Some(i) = old
                .iter()
                .position(|m| m.spring.target() == RectF::from(l.rect))
            {
                let mut m = old.remove(i);
                m.set(Some(l.rect), scale, now);
                self.lights.push(m);
            } else {
                if let Some(prev) = add {
                    self.lights.push(Mark::new(prev, scale, now, true, false));
                }
                add = Some(l.rect);
            }
        }
        if let Some(rect) = add {
            let mut m = if from > 0.
                && let Some(i) = old.iter().rposition(|m| m.fade.to > 0.)
            {
                old.remove(i)
            } else {
                Mark::new(rect, scale, now, from > 0., false)
            };
            m.set(Some(rect), scale, now);
            self.lights.push(m);
        }
        for mut m in old.into_iter().rev().take(3) {
            m.set(None, scale, now);
            self.lights.push(m);
        }
    }

    pub(super) fn draw(
        &self,
        p: &mut Painter<'_>,
        layer: &snip_render::SpotlightLayer,
        image: &snip_render::Image,
        part: Rect,
        shown: RectF,
        now: Instant,
    ) {
        let mut holes = [(RectF::default(), 0.); 6];
        for (hole, m) in holes.iter_mut().zip(&self.lights) {
            *hole = (m.spring.at(now), m.fade.at(now));
        }
        layer.paint(
            p,
            image,
            part,
            shown,
            &holes[..self.lights.len()],
            self.veil(now),
        );
    }

    pub(super) fn outline(
        &self,
        p: &mut Painter<'_>,
        view: snip_render::ViewTransform,
        scale: u32,
        radius: f32,
        now: Instant,
    ) {
        if let Some(m) = &self.hover {
            let alpha = m.fade.at(now);
            if alpha <= 0. {
                return;
            }
            let r = m.spring.at(now);
            let a = view.point(PointF {
                x: r.left,
                y: r.top,
            });
            let b = view.point(PointF {
                x: r.right,
                y: r.bottom,
            });
            let r = RectF {
                left: a.x,
                top: a.y,
                right: b.x,
                bottom: b.y,
            };
            let u = scale as f32 / 100.;
            let radius = snip_render::SpotlightLayer::radius(r, radius * view.scale);
            p.stroke_round_rect(r, radius, 4. * u, [0, 0, 0, (110. * alpha) as u8]);
            p.stroke_round_rect(r, radius, 2. * u, [255, 255, 255, (255. * alpha) as u8]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn spotlight_reverses_without_jumping_and_reduced_motion_settles_at_once() {
        let start = Instant::now();
        let r = Rect {
            left: 10,
            top: 10,
            right: 100,
            bottom: 100,
        };
        let a = Light {
            rect: r,
            part: None,
        };
        let mut m = Motion::default();
        m.sync(&[a], 100, start, true, false);
        let mid = start + VEIL / 2;
        assert!((m.veil(mid) - 0.5).abs() < 0.001);
        m.sync(&[], 100, mid, true, false);
        assert!((m.veil(mid) - 0.5).abs() < 0.001);
        assert!(!m.running(mid + VEIL));
        m.point(Some(r), 100, mid, true);
        m.point(
            Some(r.translate(100, 0)),
            100,
            mid + Duration::from_millis(10),
            true,
        );
        assert!(m.running(mid + Duration::from_millis(10)));
        m.sync(&[a], 100, mid, false, false);
        m.point(Some(r), 100, mid, false);
        assert_eq!(m.veil(mid), 1.);
        assert!(!m.running(mid));
        assert_eq!(m.hover.unwrap().spring.at(mid), r.into());
    }
}
