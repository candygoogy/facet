//! A 16 px delay dial: a ring with a hand at twelve for no delay, or an accent arc sweeping
//! clockwise for 3, 5 and 10 seconds. When animated (in the toolbar field), changing the
//! delay sweeps the arc smoothly over 220 ms.

use std::cell::RefCell;
use std::f32::consts::{FRAC_PI_2, TAU};
use std::time::Duration;

use crate::theme::palette;
use crate::widgets::motion::{Transition, transition};
use gpui::{
    App, ElementId, Hsla, IntoElement, ParentElement as _, Path, PathBuilder, Pixels, Point,
    RenderOnce, Styled as _, Window, canvas, div, point, px,
};

/// How long the dial's arc takes to sweep from one delay to the next.
const SWEEP: Duration = crate::widgets::motion::NORMAL;

/// The dial's size in DIPs.
const SIZE: f32 = 16.0;

/// Maps delay seconds (0, 3, 5, 10) to the dial's fraction of a full turn.
pub fn delay_fraction(seconds: u8) -> f32 {
    match seconds {
        0 => 0.0,
        3 => 0.3,
        5 => 0.5,
        _ => 1.0,
    }
}

/// A 16 px delay dial showing `fraction` of a full turn (`0.0..=1.0`).
#[derive(IntoElement)]
pub struct DelayDial {
    id: Option<ElementId>,
    fraction: f32,
    ink: Option<Hsla>,
}

impl DelayDial {
    /// A static dial for menu rows (no transition state).
    pub fn static_dial(fraction: f32) -> DelayDial {
        DelayDial {
            id: None,
            fraction: fraction.clamp(0.0, 1.0),
            ink: None,
        }
    }

    /// An animated dial keyed by `id` (the toolbar's delay field).
    pub fn animated(id: impl Into<ElementId>, fraction: f32) -> DelayDial {
        DelayDial {
            id: Some(id.into()),
            fraction: fraction.clamp(0.0, 1.0),
            ink: None,
        }
    }

    /// Overrides the neutral ring/hand ink (defaults to the theme's text colour).
    pub fn ink(mut self, ink: Hsla) -> DelayDial {
        self.ink = Some(ink);
        self
    }
}

/// Maximum cached dial ring / static-fraction entries (covers the toolbar dial plus every
/// static delay-menu row simultaneously without thrashing).
const CACHE_CAP: usize = 16;

type CenterBits = (u32, u32);

fn center_bits(center: Point<Pixels>) -> CenterBits {
    (f32::from(center.x).to_bits(), f32::from(center.y).to_bits())
}

fn fraction_bits(f: f32) -> u32 {
    if f <= 0.01 {
        0.0_f32.to_bits()
    } else if f >= 0.999 {
        1.0_f32.to_bits()
    } else {
        f.to_bits()
    }
}

/// Thread-local cache of tessellated [`Path`]s (`Arc<[PathCurve]>`) for the invariant dial ring
/// and resting/static fractions, avoiding per-frame `lyon` tessellation on idle redraws.
struct DialCache {
    rings: Vec<(CenterBits, Option<Path>)>,
    inners: Vec<((CenterBits, u32), Option<Path>)>,
    #[cfg(test)]
    ring_builds: usize,
    #[cfg(test)]
    inner_builds: usize,
}

impl DialCache {
    const fn new() -> Self {
        Self {
            rings: Vec::new(),
            inners: Vec::new(),
            #[cfg(test)]
            ring_builds: 0,
            #[cfg(test)]
            inner_builds: 0,
        }
    }
}

thread_local! {
    static DIAL_CACHE: RefCell<DialCache> = const { RefCell::new(DialCache::new()) };
}

/// Builds a stroked polyline approximation of an arc centred at `center` with radius `radius`,
/// sweeping clockwise from `start_angle` through `sweep` radians.
fn build_arc(
    center: Point<Pixels>,
    radius: f32,
    start_angle: f32,
    sweep: f32,
    stroke_width: f32,
) -> Option<Path> {
    let steps = ((sweep.abs() / TAU) * 36.0).ceil().clamp(6.0, 48.0) as usize;
    let mut builder = PathBuilder::stroke(px(stroke_width));
    for i in 0..=steps {
        #[allow(clippy::cast_precision_loss)]
        let t = i as f32 / steps as f32;
        let angle = start_angle + sweep * t;
        let pt = point(
            center.x + px(radius * angle.cos()),
            center.y + px(radius * angle.sin()),
        );
        if i == 0 {
            builder.move_to(pt);
        } else {
            builder.line_to(pt);
        }
    }
    builder.build().ok()
}

/// Builds a filled circle centred at `center` with radius `radius`.
fn build_dot(center: Point<Pixels>, radius: f32) -> Option<Path> {
    let steps = 16usize;
    let mut builder = PathBuilder::fill();
    for i in 0..steps {
        #[allow(clippy::cast_precision_loss)]
        let angle = (i as f32 / steps as f32) * TAU;
        let pt = point(
            center.x + px(radius * angle.cos()),
            center.y + px(radius * angle.sin()),
        );
        if i == 0 {
            builder.move_to(pt);
        } else {
            builder.line_to(pt);
        }
    }
    builder.close();
    builder.build().ok()
}

/// Builds a pie from 12 o'clock clockwise through `share` of a turn.
fn build_wedge(center: Point<Pixels>, radius: f32, share: f32) -> Option<Path> {
    let sweep = share * TAU;
    let steps = ((share * 36.0).ceil() as usize).max(2);
    let mut builder = PathBuilder::fill();
    builder.move_to(center);
    for i in 0..=steps {
        #[allow(clippy::cast_precision_loss)]
        let angle = -FRAC_PI_2 + sweep * (i as f32 / steps as f32);
        builder.line_to(point(
            center.x + px(radius * angle.cos()),
            center.y + px(radius * angle.sin()),
        ));
    }
    builder.close();
    builder.build().ok()
}

/// Builds the dial's interior geometry: clock hands at 0, a disc at 1, or a pie wedge between.
fn build_inner(center: Point<Pixels>, f: f32) -> Option<Path> {
    if f <= 0.01 {
        let mut hands = PathBuilder::stroke(px(1.2));
        hands.move_to(point(center.x, center.y - px(3.4)));
        hands.line_to(center);
        hands.line_to(point(center.x + px(2.2), center.y + px(1.4)));
        hands.build().ok()
    } else if f >= 0.999 {
        build_dot(center, 4.4)
    } else {
        build_wedge(center, 6.2, f)
    }
}

/// Returns cached `(ring, inner)` [`Path`]s for `(center, f)`. The invariant ring is always
/// cached; the interior is cached for static/resting fractions and built uncached during active
/// sweep animations so transient frames do not evict resting entries.
fn dial_paths(center: Point<Pixels>, f: f32, animating: bool) -> (Option<Path>, Option<Path>) {
    let c_key = center_bits(center);
    let ring = DIAL_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some((_, path)) = cache.rings.iter().find(|(k, _)| *k == c_key) {
            return path.clone();
        }
        let built = build_arc(center, 6.2, -FRAC_PI_2, TAU, 1.2);
        #[cfg(test)]
        {
            cache.ring_builds += 1;
        }
        if cache.rings.len() >= CACHE_CAP {
            cache.rings.remove(0);
        }
        cache.rings.push((c_key, built.clone()));
        built
    });
    let inner = if animating {
        build_inner(center, f)
    } else {
        let key = (c_key, fraction_bits(f));
        DIAL_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            if let Some((_, path)) = cache.inners.iter().find(|(k, _)| *k == key) {
                return path.clone();
            }
            let built = build_inner(center, f);
            #[cfg(test)]
            {
                cache.inner_builds += 1;
            }
            if cache.inners.len() >= CACHE_CAP {
                cache.inners.remove(0);
            }
            cache.inners.push((key, built.clone()));
            built
        })
    };
    (ring, inner)
}

impl RenderOnce for DelayDial {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let target = self.fraction;
        let f = match self.id {
            Some(id) => transition(
                ElementId::from((id, "dial-sweep")),
                target,
                Transition::new(SWEEP).easing(crate::widgets::motion::decelerate()),
                window,
                cx,
            )
            .clamp(0.0, 1.0),
            None => target,
        };
        let animating = (f - target).abs() > 1e-4;
        let ink = self.ink.unwrap_or(p.text);
        let inner_colour = if f <= 0.01 || f >= 0.999 {
            ink
        } else {
            ink.opacity(0.85)
        };

        // The dial: a ring; at rest a clock's hands, armed a pie of the delay's
        // share of a turn from 12 o'clock, full as a disc inside the ring.
        div().flex_none().size(px(SIZE)).child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    let (ring, inner) = dial_paths(bounds.center(), f, animating);
                    if let Some(path) = ring {
                        window.paint_path(path, ink);
                    }
                    if let Some(path) = inner {
                        window.paint_path(path, inner_colour);
                    }
                },
            )
            .size_full(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reset_cache() {
        DIAL_CACHE.with(|cell| *cell.borrow_mut() = DialCache::new());
    }

    fn cache_builds() -> (usize, usize) {
        DIAL_CACHE.with(|cell| {
            let c = cell.borrow();
            (c.ring_builds, c.inner_builds)
        })
    }

    #[test]
    fn dial_cache_reuses_ring_and_resting_fractions_and_bypasses_sweep_inner() {
        reset_cache();
        let c1 = point(px(16.0), px(24.0));
        let c2 = point(px(48.0), px(24.0));

        // First static build populates ring + inner once.
        let (r1, i1) = dial_paths(c1, 0.3, false);
        assert!(r1.is_some() && i1.is_some());
        assert_eq!(cache_builds(), (1, 1));

        // Repeated idle paints hit cache with zero rebuilds.
        for _ in 0..5 {
            let (r, i) = dial_paths(c1, 0.3, false);
            assert!(r.is_some() && i.is_some());
        }
        assert_eq!(cache_builds(), (1, 1));

        // Another dial at a second position caches independently without evicting `c1`.
        let _ = dial_paths(c2, 0.0, false);
        let _ = dial_paths(c1, 0.3, false);
        assert_eq!(cache_builds(), (2, 2));

        // Active sweep reuses cached ring and bypasses the inner cache so resting entries stay warm.
        let (rs, is) = dial_paths(c1, 0.42, true);
        assert!(rs.is_some() && is.is_some());
        assert_eq!(cache_builds(), (2, 2));
        let _ = dial_paths(c1, 0.3, false);
        assert_eq!(cache_builds(), (2, 2));
    }
}
