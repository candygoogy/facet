//! The Text extractor's own looks, as Snipping Tool's measured on 2026-11-27: the glow round
//! the rectangle while its text is read. What says no text was found is the toast under its
//! bar ([`super::toast::bar_toast`]).
//!
//! The glow is a stroke just outside the rectangle's edge, its corners rounded, coloured by
//! a conic gradient centred on the rectangle that turns clockwise ([`glow_colour`]). Direct2D
//! has no conic brush: a square bitmap of the gradient ([`conic_pixels`]), made once per
//! window, is the stroke's brush, turned about the rectangle's centre at each frame.

use std::time::{Duration, Instant};

use snip_geometry::design::motion as table;
use snip_geometry::{Rect, RectF, dip_to_px};

use crate::painter::Painter;

/// How fast the glow's colours turn, clockwise, in degrees per millisecond: one turn in
/// 1.56 s.
pub const GLOW_TURN_DEG_PER_MS: f32 = table::GLOW_TURN_DEG_PER_MS;
/// How long the glow takes to fade out over the words found.
pub const GLOW_FADE: Duration = Duration::from_millis(table::GLOW_FADE_MS);
/// How long a Scan text scan reads before its glow shows (`FAST_MS`): a quick scan never
/// shows it.
pub const SCAN_GLOW_DELAY: Duration = Duration::from_millis(table::FAST_MS);
/// The glow's width at its widest, in DIPs (10 px at 150 %): how far it reaches past the
/// rectangle's edge.
pub const GLOW_WIDEST_DIP: f32 = 10.0 / 1.5;
/// Its width at the release (8 px at 150 %), and once it has settled (9 px), in DIPs.
const GLOW_START_DIP: f32 = 8.0 / 1.5;
const GLOW_SETTLED_DIP: f32 = 9.0 / 1.5;
/// When the glow is widest, and when it has settled, after the release. Snipping Tool
/// steps its width at about 21 Hz; here it eases between these.
const GLOW_WIDEST_AT: Duration = Duration::from_millis(table::GLOW_WIDEST_MS);
const GLOW_SETTLED_AT: Duration = Duration::from_millis(table::GLOW_SETTLED_MS);

/// The gradient's stops, by angle clockwise from its pink, `[b, g, r, a]`: pink #F67090,
/// violet #D060FF at 45 degrees either side, blue-violet #4E50EC opposite.
const PINK: [u8; 4] = [0x90, 0x70, 0xf6, 0xff];
const VIOLET: [u8; 4] = [0xff, 0x60, 0xd0, 0xff];
const BLUE_VIOLET: [u8; 4] = [0xec, 0x50, 0x4e, 0xff];
const STOPS: [(f32, [u8; 4]); 5] = [
    (0.0, PINK),
    (45.0, VIOLET),
    (180.0, BLUE_VIOLET),
    (315.0, VIOLET),
    (360.0, PINK),
];

/// The glow at one moment, ready to paint ([`extractor_glow`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExtractorGlow {
    /// How far its colours have turned clockwise since the release, in degrees: its pink
    /// lies this far clockwise from 3 o'clock.
    pub turn_deg: f32,
    /// The stroke's width, in DIPs.
    pub width_dip: f32,
    /// Its opacity, 0.0 to 1.0.
    pub opacity: f32,
}

/// The glow `since` the release, `fading` for this long over the words found; `None` once
/// it has faded. With Windows' "Animation effects" off (`animations` false) it stands
/// still, at its widest, and goes at once instead of fading.
pub fn extractor_glow(
    since: Duration,
    fading: Option<Duration>,
    animations: bool,
) -> Option<ExtractorGlow> {
    if !animations {
        return fading.is_none().then_some(ExtractorGlow {
            turn_deg: 0.0,
            width_dip: GLOW_WIDEST_DIP,
            opacity: 1.0,
        });
    }
    let opacity = match fading {
        None => 1.0,
        Some(f) if f >= GLOW_FADE => return None,
        Some(f) => 1.0 - f.as_secs_f32() / GLOW_FADE.as_secs_f32(),
    };
    let ms = since.as_secs_f32() * 1000.0;
    Some(ExtractorGlow {
        turn_deg: (ms * GLOW_TURN_DEG_PER_MS).rem_euclid(360.0),
        width_dip: glow_width(since),
        opacity,
    })
}

/// Scan text's glow at `now` for a scan that started at `started`, fading out since
/// `fading`: the Text extractor's glow from [`SCAN_GLOW_DELAY`] after the start; `None`
/// before that and once it has faded.
pub fn scan_glow(
    started: Instant,
    fading: Option<Instant>,
    now: Instant,
    animations: bool,
) -> Option<ExtractorGlow> {
    let shows = started + SCAN_GLOW_DELAY;
    if now < shows {
        return None;
    }
    let since = |t: Instant| now.saturating_duration_since(t);
    extractor_glow(since(shows), fading.map(since), animations)
}

/// The glow's width `since` the release, in DIPs: from its start to its widest, then to
/// where it settles, eased between.
fn glow_width(since: Duration) -> f32 {
    let ease = |t: f32| {
        let t = t.clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    if since <= GLOW_WIDEST_AT {
        let t = since.as_secs_f32() / GLOW_WIDEST_AT.as_secs_f32();
        GLOW_START_DIP + (GLOW_WIDEST_DIP - GLOW_START_DIP) * ease(t)
    } else {
        let t = (since - GLOW_WIDEST_AT).as_secs_f32()
            / (GLOW_SETTLED_AT - GLOW_WIDEST_AT).as_secs_f32();
        GLOW_WIDEST_DIP + (GLOW_SETTLED_DIP - GLOW_WIDEST_DIP) * ease(t)
    }
}

/// The gradient's colour `deg` degrees clockwise from its pink, `[b, g, r, a]`: the stops
/// blended in sRGB between them.
pub fn conic_colour(deg: f32) -> [u8; 4] {
    let d = deg.rem_euclid(360.0);
    let (mut from, mut to) = (STOPS[0], STOPS[1]);
    for pair in STOPS.windows(2) {
        if d <= pair[1].0 {
            (from, to) = (pair[0], pair[1]);
            break;
        }
    }
    let t = (d - from.0) / (to.0 - from.0);
    let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    [
        mix(from.1[0], to.1[0]),
        mix(from.1[1], to.1[1]),
        mix(from.1[2], to.1[2]),
        0xff,
    ]
}

/// The glow's colour in the direction `direction_deg` (clockwise from 3 o'clock, seen from
/// the rectangle's centre) while it shows `glow`.
pub fn glow_colour(direction_deg: f32, glow: &ExtractorGlow) -> [u8; 4] {
    conic_colour(direction_deg - glow.turn_deg)
}

/// The gradient as an `n` by `n` bitmap centred on its middle, BGRA (opaque, so
/// premultiplied too): pink at 3 o'clock, clockwise as on the screen.
pub(crate) fn conic_pixels(n: u32) -> Vec<u8> {
    let half = n as f32 / 2.0;
    let mut out = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let (dx, dy) = (x as f32 + 0.5 - half, y as f32 + 0.5 - half);
            out.extend(conic_colour(dy.atan2(dx).to_degrees()));
        }
    }
    out
}

/// Paints `glow` just outside the rectangle `r` (its outer edge, pixels) at `scale`
/// percent: a stroke whose inner edge is the rectangle's, its outer corners rounded. The
/// Text extractor's round its selection, and Scan text's round the picture it reads.
pub fn paint_extractor_glow(p: &mut Painter<'_>, r: Rect, glow: &ExtractorGlow, scale: u32) {
    if glow.opacity <= 0.0 || r.is_empty() {
        return;
    }
    let w = glow.width_dip * scale as f32 / 100.0;
    let line = RectF::from(r).grow(w / 2.0);
    p.stroke_round_rect_conic(line, w / 2.0, w, glow.turn_deg, glow.opacity);
}

/// How far the glow paints past the rectangle's edge at `scale`, in pixels, with room.
pub fn glow_reach_px(scale: u32) -> i32 {
    dip_to_px(GLOW_WIDEST_DIP, scale) + 2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn the_gradient_has_its_stops_where_measured() {
        assert_eq!(conic_colour(0.0), PINK);
        assert_eq!(conic_colour(360.0), PINK);
        assert_eq!(conic_colour(45.0), VIOLET);
        assert_eq!(conic_colour(-45.0), VIOLET);
        assert_eq!(conic_colour(180.0), BLUE_VIOLET);
        // Halfway between pink and violet, each channel halfway.
        assert_eq!(conic_colour(22.5), [0xc8, 0x68, 0xe3, 0xff]);
    }

    #[test]
    fn the_glow_turns_clockwise_one_turn_in_1_56_s_pink_at_3_oclock_at_the_release() {
        let at = |t: u64| extractor_glow(ms(t), None, true).unwrap();
        // At the release, pink at 3 o'clock (0 degrees), blue-violet at 9.
        assert_eq!(glow_colour(0.0, &at(0)), PINK);
        assert_eq!(glow_colour(180.0, &at(0)), BLUE_VIOLET);
        // 0.231 degrees a millisecond: after 1000 ms pink has gone 231 degrees clockwise.
        assert_eq!(glow_colour(231.0, &at(1000)), PINK);
        assert_eq!(glow_colour(51.0, &at(1000)), BLUE_VIOLET);
        // A whole turn in about 1.56 s.
        assert!((at(1558).turn_deg - 0.0).abs() < 0.5 || at(1558).turn_deg > 359.5);
    }

    #[test]
    fn the_glow_widens_then_settles_and_fades_over_the_words() {
        let width = |t: u64| extractor_glow(ms(t), None, true).unwrap().width_dip;
        assert!((width(0) - GLOW_START_DIP).abs() < 1e-4);
        assert!((width(97) - GLOW_WIDEST_DIP).abs() < 1e-4);
        assert!((width(400) - GLOW_SETTLED_DIP).abs() < 1e-4);
        assert!(width(50) > width(0) && width(50) < width(97));
        let fading = |f: u64| extractor_glow(ms(300), Some(ms(f)), true).map(|g| g.opacity);
        assert_eq!(fading(0), Some(1.0));
        assert!(fading(75).is_some_and(|o| (o - 0.5).abs() < 1e-3));
        assert_eq!(fading(150), None);
        // Without animations: still, widest, gone at once.
        let still = extractor_glow(ms(500), None, false).unwrap();
        assert_eq!((still.turn_deg, still.width_dip), (0.0, GLOW_WIDEST_DIP));
        assert_eq!(extractor_glow(ms(500), Some(ms(0)), false), None);
    }
}
