//! A pin's chrome (pin to screen, look A "Badge"): always, a soft two-layer shadow under the
//! picture, round it the pinned ring (a crisp 2 DIP border in Windows' accent with 4 DIP outer
//! corners, the picture left square) and on its top-left corner the pin badge (Fluent's
//! InfoBadge: an accent circle with the Pin glyph); in High Contrast, the highlight colours,
//! without glow or badge shadow. A soft accent glow comes round the ring while the pin is
//! hovered, focused or dragged, and the shadow deepens while it is dragged (half as much while
//! it is hovered). The badge and button change size at the small-pin threshold with a short
//! motion and some hysteresis ([`pin_small`]). On hover, a small
//! close button in its top-right corner; while the wheel zooms or fades it, a label under it
//! ("150%", "Opacity 60%"); the first few times the pointer rests on a pin, the hint
//! [`PIN_HINT`]. A new pin's shadow rises, its ring settles from a wider one and its badge
//! lands, over [`LIFT_MS`] ([`PinChrome::pinned`]).
//!
//! The chrome lives in a window of its own, left out of captures, that follows the pin
//! `margin` pixels larger each side ([`pin_chrome_margin`]). Its visuals are on the pin's
//! own DirectComposition device ([`PinLayer`]), so a zoom and the ring that follows it
//! show in the same commit. Every fade is played by the compositor: the shadow rises and
//! lifts, the ring settles, the glow, the badge, the button and its hover and press, the
//! label and the hint, with no frame painted and no timer. Only the label's text is
//! painted again when it changes.
//!
//! The shadows, the ring, its glow and its lift are nine-slices: the art round a small
//! square painted once per scale (and accent), shown by eight visuals that clip and stretch
//! it round the pin ([`frame_slices`]), so a zoom only moves them. The badge (in two sizes),
//! the button's three looks (rest, hover, pressed) and the hint are small surfaces painted
//! once per scale. The pin's layer gives the frame its close and entrance, and its opacity:
//! the shadow gone on a see-through pin, the ring and badge never under
//! [`crate::pin_layer::RING_FLOOR`], so a see-through pin still shows it is pinned
//! ([`PinLayer::set_frame`]).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::time::{Duration, Instant};

use snip_geometry::design::motion;
use snip_geometry::{Point, PointF, Rect, RectF, Size, dip_to_px};
use snip_win::WinError;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::D2D1_BRUSH_PROPERTIES;
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, IDCompositionAnimation,
    IDCompositionDevice, IDCompositionEffect, IDCompositionEffectGroup,
    IDCompositionMatrixTransform, IDCompositionScaleTransform, IDCompositionSurface,
    IDCompositionTransform, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::core::Interface;

use crate::controls::paint::{
    ShadowDip, glyph, label_rect, paint_label_panel, paint_passing_label, shadow_layers,
};
use crate::controls::{Tooltip, hint_beside, hint_text_width, on_accent, paint_tooltip_with};
use crate::easing::{CubicCurve, CubicPiece, decelerate, glide_curve, linear_curve, open_curve};
use crate::painter::{ICON_FONT, Painter, TextAlign, TextStyle};
use crate::pin_layer::{PinLayer, compositor_animation};
use crate::renderer::{Renderer, SurfaceLayer, Targets, win};

/// The close button's side and its inset from the picture's top-right corner, in DIPs; on a
/// small pin ([`SMALL_DIP`]) the smaller pair.
const BUTTON_DIP: (f32, f32) = (28.0, 6.0);
const SMALL_BUTTON_DIP: (f32, f32) = (22.0, 3.0);
/// The least room between the badge and the close button, in DIPs.
const BUTTON_GAP_DIP: f32 = 2.0;
/// A pin narrower or lower than this (DIPs) takes the small button and badge.
const SMALL_DIP: (f32, f32) = (90.0, 60.0);
/// A small pin takes the large button and badge again only once it is this much past
/// [`SMALL_DIP`] each way (DIPs): a zoom hovering at the threshold does not flip them back
/// and forth ([`pin_small`]).
const SMALL_HYSTERESIS_DIP: f32 = 8.0;
/// How long the badge and button take to change size at the threshold, eased on
/// decelerate: Fluent's "fast", so the change keeps up with the wheel.
const MORPH_MS: u64 = motion::FAST_MS;
/// The button's glyph (Cancel) size, and on a small pin.
const GLYPH_DIP: (f32, f32) = (12.0, 10.0);
/// The label's gap under the pin (or above its bottom edge, inside it).
const LABEL_GAP_DIP: f32 = 8.0;
/// The label's height ([`label_rect`]'s) and how far its shadow reaches, in DIPs.
const LABEL_HEIGHT_DIP: f32 = 24.0;
const LABEL_SHADOW_PX: i32 = crate::controls::paint::LABEL_SHADOW_PX;
/// How long the label stays after the last notch, before it fades (the magnifier's hold).
const LABEL_HOLD_MS: u64 = 800;
/// Windows' caption close button on hover and pressed (`#C42B1C`; pressed at 90 %).
const CLOSE_HOT: [u8; 4] = [0x1c, 0x2b, 0xc4, 0xff];
const CLOSE_PRESSED: [u8; 4] = [0x1a, 0x27, 0xb0, 0xe6];

/// The pin's shadow at rest, the board's `0 2px 4px rgb(0 0 0 / 0.24), 0 16px 40px rgb(0 0
/// 0 / 0.44)`: per layer, down, blur standard deviation (half the CSS blur), colour.
const REST_SHADOW: [ShadowDip; 2] = [
    (2.0, 2.0, [0x00, 0x00, 0x00, 0x3d]),
    (16.0, 20.0, [0x00, 0x00, 0x00, 0x70]),
];
/// The deeper shadow while the pin is dragged, over the resting one: `0 4px 8px rgb(0 0 0 /
/// 0.24), 0 28px 64px rgb(0 0 0 / 0.5)`.
const UP_SHADOW: [ShadowDip; 2] = [
    (4.0, 4.0, [0x00, 0x00, 0x00, 0x3d]),
    (28.0, 32.0, [0x00, 0x00, 0x00, 0x80]),
];

/// An accent ring round the pin, outside the picture: its border's width and its outer
/// corners' radius in DIPs (the inner edge stays square, so no pixel of the picture is
/// covered).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Ring {
    pub(crate) border_dip: f32,
    pub(crate) radius_dip: f32,
}

/// The pinned ring, always shown whole: 2 DIP, 4 DIP outer corners, no glow at rest.
pub(crate) const PINNED_RING: Ring = Ring {
    border_dip: 2.0,
    radius_dip: 4.0,
};

/// The ring's lift as a pin appears, over the pinned ring and fading out over [`LIFT_MS`]
/// on decelerate: 4 DIP with 6 DIP outer corners.
pub(crate) const LIFT_RING: Ring = Ring {
    border_dip: 4.0,
    radius_dip: 6.0,
};

/// The glow round the pinned ring while the pin is hovered, focused or dragged: the
/// accent's soft shadow of the ring's outer edge (CSS `0 0 8px`, at 55 %), its blur's
/// standard deviation in DIPs and its alpha.
const GLOW: (f32, f32) = (4.0, 0.55);

/// How long a new pin's entrance takes (the shadow rising, the ring settling, the badge
/// landing): the motion table's normal.
pub const LIFT_MS: u64 = motion::NORMAL_MS;

/// The badge's diameter and glyph size in DIPs, and on a small pin ([`SMALL_DIP`]).
const BADGE_DIP: (f32, f32) = (22.0, 12.0);
const SMALL_BADGE_DIP: (f32, f32) = (16.0, 9.0);
/// The badge's dark hairline (1 DIP, black 30 %) and its shadow (`0 2px 5px`, black 35 %).
const BADGE_EDGE: [u8; 4] = [0x00, 0x00, 0x00, 0x4d];
const BADGE_SHADOW: ShadowDip = (2.0, 2.5, [0x00, 0x00, 0x00, 0x59]);
/// Room round the badge's circle in its art, in DIPs: the hairline, then the shadow.
const BADGE_PAD_DIP: f32 = 11.0;
/// Segoe Fluent Icons' Pin (its outline and needle) over PinFill (its head filled), as
/// Fluent layers a filled icon: a solid mark, where the outline alone, about a pixel thin,
/// breaks up at 125 %, 150 % and 175 %.
const PIN_GLYPH: char = '\u{E718}';
const PIN_FILL_GLYPH: char = '\u{E842}';
/// The badge's glyph on a click-through pin: TouchPointer, the clicks go through it.
const THROUGH_GLYPH: char = '\u{E7C9}';
/// How far TouchPointer is raised in the badge, in DIPs (at least a pixel): its box sits
/// about this much low in its em square, so centred as text it looked a pixel low.
const THROUGH_RAISE_DIP: f32 = 0.6;
/// How much of the accent's colour a click-through pin's badge keeps (the rest is its grey),
/// and how much of its light: solid and dimmed, as the pin no longer takes the mouse, its
/// glyph at full strength.
const THROUGH_SATURATION: f32 = 0.35;
const THROUGH_LIGHT: f32 = 0.62;
/// How far the deeper shadow comes in while the pointer is over the pin (1 while dragged):
/// the pin rises a little under the hand, with its glow.
const HOVER_LIFT: f32 = 0.5;
/// The badge lands from this scale, [`motion::FASTER_MS`] after the pin shows.
const BADGE_FROM: f32 = 1.35;

/// The hint the first few times the pointer rests on a pin. Facet's own string.
pub const PIN_HINT: &str = "Ctrl + scroll to zoom";
/// The tooltip on a click-through pin's badge, the one part of it that still takes the mouse.
/// Facet's own string.
pub const PIN_THROUGH_TIP: &str = "Click to turn off click-through";
/// How far a hint's shadow reaches past its panel, in DIPs (the flyout shadow's).
const HINT_SHADOW_DIP: f32 = 32.0;

/// How far the chrome's window reaches past the pin each side, in pixels at
/// `scale_percent`: room for the shadows, the ring and its lift and glow, the badge, and the
/// label under the pin.
pub fn pin_chrome_margin(scale_percent: u32) -> i32 {
    let label = dip_to_px(LABEL_GAP_DIP + LABEL_HEIGHT_DIP + 2.0, scale_percent) + LABEL_SHADOW_PX;
    let badge = -badge_at(false, scale_percent);
    [
        label,
        badge,
        FrameArt::shadow(&REST_SHADOW, scale_percent).reach,
        FrameArt::shadow(&UP_SHADOW, scale_percent).reach,
        FrameArt::ring(PINNED_RING, scale_percent).reach,
        FrameArt::ring(LIFT_RING, scale_percent).reach,
        FrameArt::glow(scale_percent).reach,
    ]
    .into_iter()
    .max()
    .unwrap_or(label)
}

/// A ring's border width in pixels at `scale_percent`, at least one.
fn border_px(ring: Ring, scale_percent: u32) -> i32 {
    dip_to_px(ring.border_dip, scale_percent).max(1)
}

/// A ring's outer corners' radius in pixels at `scale_percent`, at least its border.
fn radius_px(ring: Ring, scale_percent: u32) -> i32 {
    dip_to_px(ring.radius_dip, scale_percent).max(border_px(ring, scale_percent))
}

/// A part of the frame's picture, painted once per scale: a square `2 * inner + 1` pixels a
/// side, its top-left `reach` pixels in, with a shadow, a ring or a glow round it. Within
/// `inner` pixels of an edge the art along that edge is as it is along a long one (a
/// shadow's blur, a ring's round corner): the middle row and column can be stretched to any
/// length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameArt {
    /// Room past the square each side: what is painted there, a shadow's offset included.
    pub(crate) reach: i32,
    /// Half the square, less its middle pixel.
    pub(crate) inner: i32,
    /// How far down the art is moved (a shadow's offset), in pixels: where a pin is shorter
    /// than the square, its top and bottom halves meet this much below its middle, where
    /// the art's two halves have the same value, so the shadow beside it has no seam...
    pub(crate) down: i32,
    /// ...but at least this far above its bottom edge, where the art's nearest layer (a
    /// shadow's contact layer) still reaches: none of it is lost.
    pub(crate) keep: i32,
}

impl FrameArt {
    /// A shadow's of `layers` at `scale_percent`.
    pub(crate) fn shadow(layers: &[ShadowDip], scale_percent: u32) -> FrameArt {
        let sigma = layers.iter().map(|l| l.1).fold(0.0, f32::max);
        let dy = layers.iter().map(|l| l.0).fold(0.0, f32::max);
        let s = scale_percent as f32 / 100.0;
        let keep = layers
            .iter()
            .map(|&(dy, sigma, _)| ((dy + 3.0 * sigma) * s).ceil() as i32)
            .min()
            .unwrap_or(0);
        FrameArt {
            keep,
            ..FrameArt::of(0, sigma, dy, 1, scale_percent)
        }
    }

    /// `ring`'s at `scale_percent`: its border, its round outer corners within the square's
    /// unstretched part.
    pub(crate) fn ring(ring: Ring, scale_percent: u32) -> FrameArt {
        let border = border_px(ring, scale_percent);
        let corner = radius_px(ring, scale_percent) - border + 1;
        FrameArt::of(border, 0.0, 0.0, corner, scale_percent)
    }

    /// The pinned ring's glow at `scale_percent`: past the ring's border, its blur.
    pub(crate) fn glow(scale_percent: u32) -> FrameArt {
        let border = border_px(PINNED_RING, scale_percent);
        let corner = radius_px(PINNED_RING, scale_percent) - border + 1;
        FrameArt::of(border, GLOW.0, 0.0, corner, scale_percent)
    }

    /// For what reaches `out` pixels past the square, then a blur of `sigma` DIPs moved
    /// `dy` DIPs down, with at least `min_inner` pixels unstretched along each edge.
    fn of(out: i32, sigma: f32, dy: f32, min_inner: i32, scale_percent: u32) -> FrameArt {
        let s = scale_percent as f32 / 100.0;
        let inner = ((3.0 * sigma * s).ceil() as i32).max(min_inner).max(1);
        FrameArt {
            reach: out + inner + (dy * s).ceil() as i32 + 1,
            inner,
            down: (dy * s).round() as i32,
            keep: 0,
        }
    }

    /// The square, in the picture's pixels.
    fn square(self) -> RectF {
        let (a, b) = (self.reach as f32, (self.reach + self.side()) as f32);
        RectF {
            left: a,
            top: a,
            right: b,
            bottom: b,
        }
    }

    /// The square's side.
    fn side(self) -> i32 {
        2 * self.inner + 1
    }

    /// The picture's side.
    pub(crate) fn size(self) -> i32 {
        self.side() + 2 * self.reach
    }
}

/// One part of the frame: the part of its picture inside `clip` (the picture's pixels),
/// scaled by `scale` and moved by `offset` into the pin's pixels (its picture's top-left
/// pixel at 0, 0).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Slice {
    pub(crate) clip: RectF,
    pub(crate) scale: (f32, f32),
    pub(crate) offset: (f32, f32),
    /// Stretched along an axis: sampled nearest-neighbour.
    pub(crate) stretched: bool,
}

/// Along one axis of a pin `len` pixels long: the frame picture's three spans
/// (`[from, to)`, scale, offset). When the pin is shorter than the square the first ends
/// and the last starts at one place, so they never overlap, and the middle one is empty:
/// at the pin's middle, `down` pixels further (the art's offset along this axis, where its
/// two halves agree) but `keep` pixels clear of its far end, kept within the square's
/// unstretched parts.
fn frame_axis(art: FrameArt, len: i32, (down, keep): (i32, i32)) -> [(f32, f32, f32, f32); 3] {
    let (reach, inner) = (art.reach, art.inner);
    let square_end = reach + art.side();
    let mid = reach + inner;
    let half = if len > 2 * inner {
        len / 2
    } else {
        (len / 2 + down)
            .min(len - keep)
            .max(len / 2)
            .min(inner)
            .max(len - inner)
    };
    let first = (0, mid.min(reach + half), 1, -reach);
    let middle = if len > 2 * inner {
        let scale = len - 2 * inner;
        (mid, mid + 1, scale, inner - scale * mid)
    } else {
        (mid, mid, 1, 0)
    };
    let last_offset = len - square_end;
    let last = (
        (mid + 1).max(square_end - (len - half)),
        art.size(),
        1,
        last_offset,
    );
    [first, middle, last]
        .map(|(a, b, scale, offset)| (a as f32, b as f32, scale as f32, offset as f32))
}

/// The frame's eight parts round a pin of `pin` pixels (the middle one would be under the
/// picture).
pub(crate) fn frame_slices(art: FrameArt, pin: Size) -> [Slice; 8] {
    let xs = frame_axis(art, pin.w as i32, (0, 0));
    let ys = frame_axis(art, pin.h as i32, (art.down, art.keep));
    let mut out = [Slice {
        clip: RectF::default(),
        scale: (1.0, 1.0),
        offset: (0.0, 0.0),
        stretched: false,
    }; 8];
    let parts = (0..3)
        .flat_map(|row| (0..3).map(move |col| (row, col)))
        .filter(|&(row, col)| (row, col) != (1, 1));
    for (slot, (row, col)) in out.iter_mut().zip(parts) {
        let (x0, x1, sx, ox) = xs[col];
        let (y0, y1, sy, oy) = ys[row];
        *slot = Slice {
            clip: RectF {
                left: x0,
                top: y0,
                right: x1,
                bottom: y1,
            },
            scale: (sx, sy),
            offset: (ox, oy),
            stretched: row == 1 || col == 1,
        };
    }
    out
}

/// A ring's eight parts ([`frame_slices`]) with nothing left under the badge: its top arm
/// starts at `clear` pixels right of the pin's left edge, its left arm `clear` pixels down
/// from its top edge, and the corner between them is gone. So a badge that is not opaque
/// (landing, dimmed on a click-through pin, on a see-through pin) never shows the ring's
/// arms meeting through it. The corner part is the ring's round corner only (its `inner` is
/// the corner's radius), which lies within the badge.
pub(crate) fn clear_of_badge(slices: [Slice; 8], clear: i32) -> [Slice; 8] {
    let clear = clear as f32;
    let mut out = slices;
    // In [`frame_slices`]' order: 0 the top-left corner, 1 and 2 the rest of the top row,
    // 3 the left side's middle, 5 the bottom-left corner.
    let empty = |s: &mut Slice| {
        s.clip.right = s.clip.left;
        s.clip.bottom = s.clip.top;
    };
    empty(&mut out[0]);
    for (i, across) in [(1, true), (2, true), (3, false), (5, false)] {
        let s = &mut out[i];
        let (scale, offset, from, to) = if across {
            (s.scale.0, s.offset.0, s.clip.left, s.clip.right)
        } else {
            (s.scale.1, s.offset.1, s.clip.top, s.clip.bottom)
        };
        // Where the part shows in the pin's pixels.
        let (start, end) = (from * scale + offset, to * scale + offset);
        if start >= clear || end <= start {
            continue;
        }
        if end <= clear {
            empty(s);
        } else if scale > 1.0 {
            // A stretched part shows one column (or row) of the art: it is stretched over
            // what is left instead, so every edge stays on a whole pixel.
            let scale = end - clear;
            let offset = clear - from * scale;
            if across {
                (s.scale.0, s.offset.0) = (scale, offset);
            } else {
                (s.scale.1, s.offset.1) = (scale, offset);
            }
        } else if across {
            s.clip.left = clear - offset;
        } else {
            s.clip.top = clear - offset;
        }
    }
    out
}

/// How far from the pin's top-left corner, each way, its ring is cleared under the badge
/// ([`clear_of_badge`]): to the whole pixel where the ring's arm leaves the badge's circle,
/// so the circle's smoothed edge still lies over the arm.
fn badge_clear(small: bool, scale_percent: u32) -> i32 {
    let (diameter, _) = if small { SMALL_BADGE_DIP } else { BADGE_DIP };
    let r = diameter / 2.0 * scale_percent as f32 / 100.0;
    let half_arm = border_px(PINNED_RING, scale_percent) as f32 / 2.0;
    (badge_centre(scale_percent) + (r * r - half_arm * half_arm).sqrt()).floor() as i32
}

/// The four bands of a picture `all` pixels a side that lie outside `r`: above, below,
/// left and right of it, never overlapping.
fn bands_outside(r: RectF, all: f32) -> [RectF; 4] {
    [
        RectF {
            left: 0.0,
            top: 0.0,
            right: all,
            bottom: r.top,
        },
        RectF {
            left: 0.0,
            top: r.bottom,
            right: all,
            bottom: all,
        },
        RectF {
            left: 0.0,
            top: r.top,
            right: r.left,
            bottom: r.bottom,
        },
        RectF {
            left: r.right,
            top: r.top,
            right: all,
            bottom: r.bottom,
        },
    ]
}

/// Paints `ring`'s art (`art`, [`FrameArt::ring`]) at `scale_percent`: its border in
/// `accent` (premultiplied BGRA) round the square, its outer corners round, its inner edge
/// square. Inside the square, where the picture shows, nothing; outside the border, nothing
/// (the glow is its own art, [`paint_glow_art`]).
pub(crate) fn paint_ring_art(
    p: &mut Painter<'_>,
    art: FrameArt,
    ring: Ring,
    accent: [u8; 4],
    scale_percent: u32,
) {
    let square = art.square();
    let outer = square.grow(border_px(ring, scale_percent) as f32);
    let radius = radius_px(ring, scale_percent) as f32;
    for band in bands_outside(square, art.size() as f32) {
        p.clip(band, |p| p.fill_round_rect(outer, radius, accent));
    }
}

/// Paints the pinned ring's glow (`art`, [`FrameArt::glow`]) at `scale_percent`: the soft
/// shadow of the ring's round outer edge in `accent` at [`GLOW`]'s alpha, outside the
/// square only (the ring covers its part of it), as CSS draws a box shadow.
pub(crate) fn paint_glow_art(
    p: &mut Painter<'_>,
    art: FrameArt,
    accent: [u8; 4],
    scale_percent: u32,
) {
    let square = art.square();
    let outer = square.grow(border_px(PINNED_RING, scale_percent) as f32);
    let radius = radius_px(PINNED_RING, scale_percent) as f32;
    let [b, g, r, a] = accent;
    // Straight alpha, as a shadow takes it; the accent is opaque, or made so.
    let unpremultiply = |c: u8| {
        if a == 0 {
            0
        } else {
            (u32::from(c) * 255 / u32::from(a)).min(255) as u8
        }
    };
    let colour = [
        unpremultiply(b),
        unpremultiply(g),
        unpremultiply(r),
        (GLOW.1 * 255.0).round() as u8,
    ];
    let layers = shadow_layers([(0.0, GLOW.0, colour)], scale_percent);
    let backdrop = p.control_shadows();
    for band in bands_outside(square, art.size() as f32) {
        p.clip(band, |p| {
            p.soft_shadow(&backdrop, outer, radius, &layers, 1.0)
        });
    }
}

/// Paints a shadow's art (`art`, [`FrameArt::shadow`] of `layers`) at `scale_percent`:
/// the square's shadow, outside it only.
fn paint_shadow_art(
    p: &mut Painter<'_>,
    art: FrameArt,
    layers: [ShadowDip; 2],
    scale_percent: u32,
) {
    let square = art.square();
    let layers = shadow_layers(layers, scale_percent);
    let backdrop = p.control_shadows();
    for band in bands_outside(square, art.size() as f32) {
        p.clip(band, |p| {
            p.soft_shadow(&backdrop, square, 0.0, &layers, 1.0)
        });
    }
}

/// The side of the badge's art in pixels at `scale_percent` (even), on a small pin with
/// `small`.
fn badge_side(small: bool, scale_percent: u32) -> i32 {
    let (diameter, _) = if small { SMALL_BADGE_DIP } else { BADGE_DIP };
    let s = scale_percent as f32 / 100.0;
    2 * ((diameter / 2.0 + BADGE_PAD_DIP) * s).ceil() as i32
}

/// The badge's centre in the pin's pixels (its top-left pixel at 0, 0), each way: on the
/// pinned ring's middle line, so the ring's two arms run into the badge's centre. Half a
/// pixel in where the ring's border is an odd number of pixels.
fn badge_centre(scale_percent: u32) -> f32 {
    -(border_px(PINNED_RING, scale_percent) as f32) / 2.0
}

/// Where the badge's art's top-left pixel is in the pin's pixels, each way: a whole pixel,
/// so the art is never resampled.
fn badge_at(small: bool, scale_percent: u32) -> i32 {
    (badge_centre(scale_percent) - (badge_side(small, scale_percent) / 2) as f32).floor() as i32
}

/// The badge's centre in its art's pixels ([`badge_centre`] less [`badge_at`]).
fn badge_centre_in_art(small: bool, scale_percent: u32) -> f32 {
    badge_centre(scale_percent) - badge_at(small, scale_percent) as f32
}

/// The badge's circle at `scale_percent`, on a small pin with `small`, in its art's pixels:
/// its centre and its radius.
fn badge_circle(small: bool, scale_percent: u32) -> (PointF, f32) {
    let (diameter, _) = if small { SMALL_BADGE_DIP } else { BADGE_DIP };
    let c = badge_centre_in_art(small, scale_percent);
    (
        PointF { x: c, y: c },
        diameter / 2.0 * scale_percent as f32 / 100.0,
    )
}

/// Paints the badge's depth, `side` pixels a side ([`badge_side`]), at `scale_percent`: a
/// dark hairline round its circle and a soft shadow under it, the small one's with `small`,
/// and nothing inside the circle, so a badge that is not opaque shows no dark disc through
/// it. The depth lies under the ring (the ring runs clean over it) and the circle over both
/// ([`PinChrome`]).
pub(crate) fn paint_badge_depth(p: &mut Painter<'_>, side: i32, small: bool, scale_percent: u32) {
    let s = scale_percent as f32 / 100.0;
    let (centre, r) = badge_circle(small, scale_percent);
    let circle = RectF {
        left: centre.x - r,
        top: centre.y - r,
        right: centre.x + r,
        bottom: centre.y + r,
    };
    // The square less the circle (a pixel inside its edge, which the circle's smoothed edge
    // lies over): even-odd, one figure that goes round the square, in to the circle, round
    // it and out again.
    let all = side as f32;
    let hole = r - 1.0;
    let mut outline = vec![
        PointF { x: 0.0, y: 0.0 },
        PointF { x: all, y: 0.0 },
        PointF { x: all, y: all },
        PointF { x: 0.0, y: all },
        PointF {
            x: 0.0,
            y: centre.y,
        },
    ];
    let steps = 64;
    outline.extend((0..=steps).map(|i| {
        let a = std::f32::consts::PI + i as f32 / steps as f32 * std::f32::consts::TAU;
        PointF {
            x: centre.x + hole * a.cos(),
            y: centre.y + hole * a.sin(),
        }
    }));
    outline.push(PointF {
        x: 0.0,
        y: centre.y,
    });
    let backdrop = p.control_shadows();
    let layers = shadow_layers([BADGE_SHADOW], scale_percent);
    let edge = (s.round()).max(1.0);
    p.clip_badge(&outline, |p| {
        p.soft_shadow(&backdrop, circle, r, &layers, 1.0);
        p.fill_ellipse(centre, r + edge, r + edge, BADGE_EDGE);
    });
}

/// Paints the badge's face, `side` pixels a side ([`badge_side`]), at `scale_percent`: a
/// circle of `fill` round [`badge_centre_in_art`] with the Pin glyph (with `through`, the
/// click-through one) in `ink`, the small one with `small`.
pub(crate) fn paint_badge_face(
    p: &mut Painter<'_>,
    (small, through): (bool, bool),
    (fill, ink): ([u8; 4], [u8; 4]),
    scale_percent: u32,
) {
    let (_, glyph_dip) = if small { SMALL_BADGE_DIP } else { BADGE_DIP };
    let (centre, r) = badge_circle(small, scale_percent);
    let circle = RectF {
        left: centre.x - r,
        top: centre.y - r,
        right: centre.x + r,
        bottom: centre.y + r,
    };
    p.fill_ellipse(centre, r, r, fill);
    let style = TextStyle {
        family: ICON_FONT,
        size: dip_to_px(glyph_dip, scale_percent) as f32,
        weight: 400,
        align: TextAlign::Center,
    };
    if through {
        let raise = (THROUGH_RAISE_DIP * scale_percent as f32 / 100.0)
            .round()
            .max(1.0);
        let raised = RectF {
            top: circle.top - raise,
            bottom: circle.bottom - raise,
            ..circle
        };
        glyph(p, THROUGH_GLYPH, raised, &style, ink);
    } else {
        glyph(p, PIN_FILL_GLYPH, circle, &style, ink);
        glyph(p, PIN_GLYPH, circle, &style, ink);
    }
}

/// The whole badge as it shows over a desktop: its depth (with `depth`) and its face.
#[cfg(test)]
fn paint_badge_art(
    p: &mut Painter<'_>,
    side: i32,
    look: (bool, bool),
    colours: ([u8; 4], [u8; 4]),
    depth: bool,
    scale_percent: u32,
) {
    if depth {
        paint_badge_depth(p, side, look.0, scale_percent);
    }
    paint_badge_face(p, look, colours, scale_percent);
}

/// The colour of the glyph on the pin's badge over `accent` (premultiplied BGRA): black or
/// white, whichever contrasts more, as WinUI's TextOnAccentFillColorPrimary.
pub fn text_on_accent(accent: [u8; 4]) -> [u8; 4] {
    on_accent(accent).0
}

/// Where the close button of a pin `pin` pixels in size is, in the pin window's pixels, at
/// `scale_percent`: its top-right corner, smaller on a small pin (`small`, [`pin_small`]). `None` on a pin too
/// small to hold it clear of the badge (as ShareX hides its bar): such a pin closes with a
/// double-click, Esc or its menu.
pub fn pin_close_button(pin: Size, scale_percent: u32, small: bool) -> Option<Rect> {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let (side, inset) = button_dip(small);
    let (side, inset) = (px(side), px(inset));
    let right = pin.w as i32 - inset;
    let button = Rect {
        left: right - side,
        top: inset,
        right,
        bottom: inset + side,
    };
    let badge = badge_clear(small, scale_percent);
    let fits = button.left >= badge + px(BUTTON_GAP_DIP) && button.bottom + inset <= pin.h as i32;
    fits.then_some(button)
}

/// Where the badge's circle is on a pin `pin` pixels in size, in the pin window's pixels (its
/// top-left corner at 0, 0; the circle reaches past it), at `scale_percent`: the square round
/// it, smaller on a small pin (`small`, [`pin_small`]). A click-through pin takes the mouse
/// there only.
pub fn pin_badge(scale_percent: u32, small: bool) -> Rect {
    let (diameter, _) = if small { SMALL_BADGE_DIP } else { BADGE_DIP };
    // The circle's centre, as [`PinChrome::place`] puts it.
    let centre = badge_centre(scale_percent);
    let r = diameter / 2.0 * scale_percent as f32 / 100.0;
    let (lo, hi) = ((centre - r).floor() as i32, (centre + r).ceil() as i32);
    Rect {
        left: lo,
        top: lo,
        right: hi,
        bottom: hi,
    }
}

/// Whether a pin of `pin` pixels at `scale_percent` takes the small badge and button, `was`
/// what it took until now: it becomes small under [`SMALL_DIP`], and large again only
/// [`SMALL_HYSTERESIS_DIP`] past it each way, so a zoom at the threshold does not flip them.
pub fn pin_small(pin: Size, scale_percent: u32, was: bool) -> bool {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let past = if was { SMALL_HYSTERESIS_DIP } else { 0.0 };
    (pin.w as i32) < px(SMALL_DIP.0 + past) || (pin.h as i32) < px(SMALL_DIP.1 + past)
}

/// The colours of a click-through pin's badge on `accent` (premultiplied BGRA, opaque):
/// the accent dimmed (most of its colour and some of its light gone), solid, and the glyph
/// on it at full strength, black or white as contrasts more.
pub(crate) fn through_colours(accent: [u8; 4]) -> ([u8; 4], [u8; 4]) {
    let [b, g, r, a] = accent;
    let unpremultiply = |c: u8| {
        if a == 0 {
            0.0
        } else {
            (f32::from(c) / f32::from(a)).min(1.0)
        }
    };
    let (b, g, r) = (unpremultiply(b), unpremultiply(g), unpremultiply(r));
    let grey = 0.0722 * b + 0.7152 * g + 0.2126 * r;
    let dim = |c: f32| {
        let c = grey + (c - grey) * THROUGH_SATURATION;
        (c * THROUGH_LIGHT * 255.0).round().clamp(0.0, 255.0) as u8
    };
    let fill = [dim(b), dim(g), dim(r), 0xff];
    (fill, text_on_accent(fill))
}

/// Where one part goes from and to; `None` for one already there.
type Way = Option<(f32, f32)>;

/// Where a click-through turn takes the badge's opacity and its scale, each `(from, to)`
/// from what shows (`alpha`, `scale`) to its rest (`target`, 1.0); `None` for one already
/// there, which stays as it is.
pub(crate) fn badge_turn(alpha: f32, scale: f32, target: f32) -> (Way, Way) {
    let way = |from: f32, to: f32| ((from - to).abs() > 1e-3).then_some((from, to));
    (way(alpha, target), way(scale, 1.0))
}

/// The badge's own opacity: whole, on a click-through pin too (dimmed by its colour,
/// [`through_colours`], never made see-through), so with the ring's floor it never shows
/// under [`crate::pin_layer::RING_FLOOR`] ([`badge_opacity`]).
const fn badge_fade(_through: bool) -> f32 {
    1.0
}

/// How strongly the badge shows at rest on a pin at `opacity` (0 to 1), click-through or
/// not: the ring's opacity ([`crate::pin_layer::frame_opacities`]) times its own.
#[cfg(test)]
pub(crate) fn badge_opacity(opacity: f32, through: bool) -> f32 {
    crate::pin_layer::frame_opacities(opacity).1 * badge_fade(through)
}

fn button_dip(small: bool) -> (f32, f32) {
    if small { SMALL_BUTTON_DIP } else { BUTTON_DIP }
}

/// Where a hint's panel may go in the chrome's window of `window` pixels, within `bounds`
/// (the pointer's monitor there): `pad` pixels in from the window's edges, so the shadow
/// round the panel ([`HINT_SHADOW_DIP`]) is never cut off by the window, as it was beside a
/// small pin. The monitor's own edges stay as they are.
fn hint_room(bounds: Rect, window: Size, pad: i32) -> Rect {
    let inner = Rect {
        left: pad,
        top: pad,
        right: window.w as i32 - pad,
        bottom: window.h as i32 - pad,
    };
    bounds.intersect(&inner).unwrap_or(bounds)
}

/// Where a pin is in its chrome's window: the pin's top-left pixel in the window, and the
/// window's size. Usually the window is the pin `margin` larger each side
/// ([`Around::margin`]); round a pin larger than its monitor it is only its part there
/// ([`snip_geometry::pin_windows`]), so the pin may start far up and left of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Around {
    pub(crate) origin: Point,
    pub(crate) window: Size,
}

impl Around {
    /// The window of a pin of `pin` pixels, `margin` larger each side.
    pub(crate) fn margin(pin: Size, margin: i32) -> Around {
        Around {
            origin: Point {
                x: margin,
                y: margin,
            },
            window: Size {
                w: (pin.w as i32 + 2 * margin).max(0) as u32,
                h: (pin.h as i32 + 2 * margin).max(0) as u32,
            },
        }
    }

    /// The window at `window`, in the pin's own pixels (its top-left pixel at 0, 0).
    pub(crate) fn of(window: Rect) -> Around {
        Around {
            origin: Point {
                x: -window.left,
                y: -window.top,
            },
            window: window.size(),
        }
    }
}

/// Where the label's surface (`label` pixels, its shadow's room round it) goes in the chrome's
/// window `around` a pin of `pin` pixels, at `scale_percent`, kept on the pin's monitor
/// (`monitor`, in the window's pixels): centred under the pin, [`LABEL_GAP_DIP`] below it;
/// where the monitor ends sooner, inside the pin's bottom edge (on the monitor, the gap above
/// its bottom, when the pin reaches past it); on a pin too low to hold it there, above the
/// pin and its badge. Across, never past the monitor's sides (beside a small pin at the
/// screen's edge it was cut off there).
pub(crate) fn label_at(
    pin: Size,
    around: Around,
    label: Size,
    monitor: Rect,
    (scale_percent, small): (u32, bool),
) -> Point {
    let gap = dip_to_px(LABEL_GAP_DIP, scale_percent);
    let shadow = LABEL_SHADOW_PX;
    let (w, h) = (label.w as i32, label.h as i32);
    let panel = h - 2 * shadow;
    let Point { x: ox, y: oy } = around.origin;
    let window = Rect {
        left: 0,
        top: 0,
        right: around.window.w as i32,
        bottom: around.window.h as i32,
    };
    let room = monitor.intersect(&window).unwrap_or(window);
    let x = (ox + pin.w as i32 / 2 - w / 2)
        .min(room.right - w)
        .max(room.left);
    let below = oy + pin.h as i32 + gap;
    let y = if below + panel <= room.bottom {
        below
    } else if pin.h as i32 >= panel + 2 * gap {
        // A pin taller than the monitor ends below it: the label stays on it.
        (oy + pin.h as i32 - gap - panel).min(room.bottom - gap - panel)
    } else {
        let badge = pin_badge(scale_percent, small).top.min(0);
        oy + badge - gap - panel
    };
    Point { x, y: y - shadow }
}

/// How a fade eases. An opacity never leaves on accelerate (the rule of
/// `controls/motion.rs`: it would hang near full, then drop); only the close's shrink does
/// ([`PinLayer::fade_out`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ease {
    /// Fluent's decelerate: what enters.
    In,
    /// Even: what leaves, tooltips and hints.
    Linear,
}

/// The close button and ring follow the pointer together, in both directions.
const HOVER_FADE: (u64, Ease) = (motion::FASTER_MS, Ease::In);

fn button_fade_ms(pressed: bool) -> u64 {
    if pressed { 0 } else { HOVER_FADE.0 }
}

/// One opacity the compositor plays: where it was sent and when, so a fade turned back
/// halfway starts from where it is.
struct Fade {
    visual: IDCompositionVisual,
    effect: IDCompositionEffectGroup,
    curve: RefCell<Option<CubicCurve>>,
    start: Cell<Instant>,
    /// The value without a curve, or the curve's end.
    target: Cell<f32>,
}

impl Fade {
    fn new(device: &IDCompositionDevice, visual: IDCompositionVisual) -> Result<Fade, WinError> {
        // SAFETY: plain calls on a live device and visual.
        let effect = unsafe { device.CreateEffectGroup() }.map_err(win("render: pin chrome"))?;
        let fade = Fade {
            visual,
            effect,
            curve: RefCell::new(None),
            start: Cell::new(Instant::now()),
            target: Cell::new(1.0),
        };
        fade.set_now(0.0)?;
        Ok(fade)
    }

    /// Its opacity now.
    fn now(&self) -> f32 {
        match self.curve.borrow().as_ref() {
            Some(c) => c.at(self.start.get().elapsed().as_secs_f64()),
            None => self.target.get(),
        }
    }

    /// How long its curve has left to play, while it plays.
    fn left(&self) -> Option<Duration> {
        let curve = self.curve.borrow();
        let left = curve.as_ref()?.duration - self.start.get().elapsed().as_secs_f64();
        (left > 0.0).then(|| Duration::from_secs_f64(left))
    }

    /// At `value` from the next commit, without a fade.
    fn set_now(&self, value: f32) -> Result<(), WinError> {
        self.curve.replace(None);
        self.target.set(value);
        // SAFETY: plain calls on live objects of one device.
        unsafe {
            self.effect
                .SetOpacity2(value.clamp(0.0, 1.0))
                .and_then(|()| self.visual.SetEffect(&self.effect))
        }
        .map_err(win("render: pin chrome opacity"))
    }

    /// To `to` over `ms` (a full fade's time; a part of one takes its share), eased as
    /// `ease`; at once with `animate` off.
    fn to(
        &self,
        device: &IDCompositionDevice,
        to: f32,
        ms: u64,
        ease: Ease,
        animate: bool,
    ) -> Result<(), WinError> {
        let from = self.now();
        if self.target.get() == to && (self.curve.borrow().is_none() || (from - to).abs() < 1e-3) {
            return Ok(());
        }
        if !animate || ms == 0 || (from - to).abs() < 1e-3 {
            return self.set_now(to);
        }
        let seconds = ms as f64 / 1000.0 * f64::from((to - from).abs());
        let unit = match ease {
            Ease::In => decelerate_curve(seconds),
            Ease::Linear => linear_curve(seconds),
        };
        self.play(device, unit.lerp(from, to))
    }

    /// Plays `curve` from the next commit.
    fn play(&self, device: &IDCompositionDevice, curve: CubicCurve) -> Result<(), WinError> {
        let animation = compositor_animation(device, &curve).map_err(win("render: pin chrome"))?;
        // SAFETY: plain calls on live objects of one device; the animation is copied.
        unsafe {
            self.effect
                .SetOpacity(&animation)
                .and_then(|()| self.visual.SetEffect(&self.effect))
        }
        .map_err(win("render: pin chrome fade"))?;
        self.target.set(curve.end);
        self.start.set(Instant::now());
        self.curve.replace(Some(curve));
        Ok(())
    }
}

/// [`decelerate`] (`cubic-bezier(0, 0, 0, 1)`) over `seconds` for the compositor. Its slope
/// at the start is infinite, which no cubic in time matches, so it is followed in short
/// straight pieces, close where it turns fast.
pub(crate) fn decelerate_curve(seconds: f64) -> CubicCurve {
    const PIECES: usize = 16;
    let seconds = seconds.max(1e-3);
    // Pieces short at the start, where the curve turns fast: times on t².
    let times: Vec<f64> = (0..=PIECES)
        .map(|i| {
            let u = i as f64 / PIECES as f64;
            u * u
        })
        .collect();
    let pieces = times
        .windows(2)
        .map(|w| {
            let (a, b) = (w[0], w[1]);
            let (va, vb) = (decelerate(a as f32), decelerate(b as f32));
            CubicPiece {
                begin: a * seconds,
                constant: va,
                linear: ((vb - va) as f64 / ((b - a) * seconds)) as f32,
                quadratic: 0.0,
                cubic: 0.0,
            }
        })
        .collect();
    CubicCurve {
        pieces,
        duration: seconds,
        end: 1.0,
    }
}

/// `curve` starting `seconds` late, held at its start meanwhile.
fn delayed(curve: CubicCurve, seconds: f64) -> CubicCurve {
    let first = curve.pieces.first().map_or(curve.end, |p| p.constant);
    let mut pieces = vec![CubicPiece {
        begin: 0.0,
        constant: first,
        linear: 0.0,
        quadratic: 0.0,
        cubic: 0.0,
    }];
    pieces.extend(curve.pieces.iter().map(|p| CubicPiece {
        begin: p.begin + seconds,
        ..*p
    }));
    CubicCurve {
        pieces,
        duration: curve.duration + seconds,
        end: curve.end,
    }
}

/// The label's life: shown at once (it answers the wheel, notch by notch: a fade-in would
/// lag the hand; the board's "shows at once"), held [`LABEL_HOLD_MS`] after the last
/// change, then down to 0 evenly over [`motion::FAST_MS`], as tooltips go; with `animate`
/// off, gone at once after the hold.
fn label_curve(animate: bool) -> CubicCurve {
    let fast = motion::FAST_MS as f64 / 1000.0;
    let hold = LABEL_HOLD_MS as f64 / 1000.0;
    let piece = |begin: f64, constant: f32, linear: f32| CubicPiece {
        begin,
        constant,
        linear,
        quadratic: 0.0,
        cubic: 0.0,
    };
    if !animate {
        return CubicCurve {
            pieces: vec![piece(0.0, 1.0, 0.0)],
            duration: hold,
            end: 0.0,
        };
    }
    CubicCurve {
        pieces: vec![piece(0.0, 1.0, 0.0), piece(hold, 1.0, (-1.0 / fast) as f32)],
        duration: hold + fast,
        end: 0.0,
    }
}

/// The looks the chrome paints with: Windows' theme and accent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChromeLook {
    /// Windows' dark mode.
    pub dark: bool,
    /// The accent, for the ring and the badge (premultiplied BGRA, as the painter takes it):
    /// in High Contrast, its highlight colour.
    pub accent: [u8; 4],
    /// The badge's glyph on the accent ([`text_on_accent`]): in High Contrast, its
    /// highlight text colour.
    pub on_accent: [u8; 4],
    /// Windows' High Contrast is on: the ring and badge without glow or shadow.
    pub high_contrast: bool,
    /// Windows' "Animation effects": off, everything happens at once.
    pub animate: bool,
}

impl ChromeLook {
    /// What the ring's, glow's, lift's and badge's art is painted for, with the scale.
    fn ring_key(self) -> RingKey {
        (self.accent, self.on_accent, self.high_contrast)
    }
}

/// What the ring's, glow's, lift's and badge's art is painted for, besides the scale: the
/// accent, the colour on it and whether High Contrast is on.
type RingKey = ([u8; 4], [u8; 4], bool);

/// All inputs to a frame's clips and transforms. Showing the zoom label lays
/// the same frame out again just after the zoom has already placed it.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Placement {
    art: FrameArt,
    pin: Size,
    clear: Option<i32>,
}

impl Placement {
    fn apply<E>(
        self,
        placed: &Cell<Option<Self>>,
        set: impl FnOnce([Slice; 8]) -> Result<(), E>,
    ) -> Result<(), E> {
        if placed.get() == Some(self) {
            return Ok(());
        }
        let mut slices = frame_slices(self.art, self.pin);
        if let Some(clear) = self.clear {
            slices = clear_of_badge(slices, clear);
        }
        // A failed setter can leave a mixture of the old and new placement.
        placed.set(None);
        set(slices)?;
        placed.set(Some(self));
        Ok(())
    }
}

/// A nine-slice: eight visuals that show one small picture round the pin, clipped and
/// stretched ([`frame_slices`]), each through its own transform, and the art the picture
/// was painted for.
struct Nine {
    parts: [IDCompositionVisual; 8],
    transforms: [IDCompositionMatrixTransform; 8],
    art: Cell<Option<FrameArt>>,
    placed: Cell<Option<Placement>>,
}

impl Nine {
    /// Eight new visuals, children of `parent`, each with its transform.
    fn new(
        device: &IDCompositionDevice,
        parent: &IDCompositionVisual,
    ) -> windows::core::Result<Nine> {
        let part =
            || -> windows::core::Result<(IDCompositionVisual, IDCompositionMatrixTransform)> {
                let v = child(device, parent)?;
                // SAFETY: plain calls on live objects of one device, on this thread.
                let t = unsafe {
                    let t = device.CreateMatrixTransform()?;
                    v.SetTransform(&t)?;
                    t
                };
                Ok((v, t))
            };
        let made = [
            part()?,
            part()?,
            part()?,
            part()?,
            part()?,
            part()?,
            part()?,
            part()?,
        ];
        Ok(Nine {
            parts: made.clone().map(|(v, _)| v),
            transforms: made.map(|(_, t)| t),
            art: Cell::new(None),
            placed: Cell::new(None),
        })
    }
}

/// A new visual of `device`, on top of `parent`'s children.
fn child(
    device: &IDCompositionDevice,
    parent: &IDCompositionVisual,
) -> windows::core::Result<IDCompositionVisual> {
    // SAFETY: plain calls on live objects of one device, on this thread.
    unsafe {
        let v = device.CreateVisual()?;
        parent.AddVisual(&v, true, None::<&IDCompositionVisual>)?;
        Ok(v)
    }
}

/// The visuals a chrome is made of, before they are wrapped in fades.
struct Built {
    root: IDCompositionVisual,
    frame_origin: IDCompositionVisual,
    frame_root: IDCompositionVisual,
    shadow_group: IDCompositionVisual,
    ring_group: IDCompositionVisual,
    depth_place: IDCompositionVisual,
    depth: IDCompositionVisual,
    rest_root: IDCompositionVisual,
    rest: Nine,
    up_root: IDCompositionVisual,
    up: Nine,
    glow_root: IDCompositionVisual,
    glow: Nine,
    ring: Nine,
    lift_root: IDCompositionVisual,
    lift: Nine,
    badge_place: IDCompositionVisual,
    badge: IDCompositionVisual,
    badge_scale: IDCompositionScaleTransform,
    size_scale: IDCompositionScaleTransform,
    button_root: IDCompositionVisual,
    button_scale: IDCompositionScaleTransform,
    hot_root: IDCompositionVisual,
    pressed_root: IDCompositionVisual,
    looks: [IDCompositionVisual; 3],
    label: IDCompositionVisual,
    hint: IDCompositionVisual,
    /// The window's target, last ([`Targets`]).
    targets: Targets,
}

/// Makes the chrome's visuals for window `hwnd` on `device`, back to front: the frame (the
/// shadows, then the badge's depth, the glow, the ring, its lift and the badge), the
/// button, the label, the hint.
fn build(device: &IDCompositionDevice, hwnd: HWND) -> windows::core::Result<Built> {
    // SAFETY: plain calls on live objects of one device, on this thread.
    unsafe {
        let target = device.CreateTargetForHwnd(hwnd, true)?;
        let root = device.CreateVisual()?;
        let frame_origin = child(device, &root)?;
        let frame_root = child(device, &frame_origin)?;
        // Each group under the opacity the pin's layer gives it.
        let shadow_group = child(device, &frame_root)?;
        let ring_group = child(device, &frame_root)?;
        let rest_root = child(device, &shadow_group)?;
        let rest = Nine::new(device, &rest_root)?;
        // The badge's depth, under the ring, which runs clean over it; placed, scaled and
        // faded as the badge ([`PinChrome::place`], [`PinChrome::pinned`]).
        let depth_place = child(device, &ring_group)?;
        let depth = child(device, &depth_place)?;
        let up_root = child(device, &shadow_group)?;
        let up = Nine::new(device, &up_root)?;
        let glow_root = child(device, &ring_group)?;
        let glow = Nine::new(device, &glow_root)?;
        let ring_root = child(device, &ring_group)?;
        let ring = Nine::new(device, &ring_root)?;
        let lift_root = child(device, &ring_group)?;
        let lift = Nine::new(device, &lift_root)?;
        // The badge: placed by its parent, scaled about its own centre as it lands.
        let badge_place = child(device, &ring_group)?;
        let badge = child(device, &badge_place)?;
        let badge_scale = device.CreateScaleTransform()?;
        // Its size change at the small-pin threshold, about the same centre: the two scales
        // in one group, shared with the depth.
        let size_scale = device.CreateScaleTransform()?;
        let group = device.CreateTransformGroup(&[
            Some(badge_scale.cast::<IDCompositionTransform>()?),
            Some(size_scale.cast::<IDCompositionTransform>()?),
        ])?;
        badge.SetTransform(&group)?;
        depth.SetTransform(&group)?;
        let button_root = child(device, &root)?;
        // The button's size change at the threshold.
        let button_scale = device.CreateScaleTransform()?;
        button_root.SetTransform(&button_scale)?;
        let looks = [
            child(device, &button_root)?,
            device.CreateVisual()?,
            device.CreateVisual()?,
        ];
        let hot_root = child(device, &button_root)?;
        let pressed_root = child(device, &button_root)?;
        hot_root.AddVisual(&looks[1], true, None::<&IDCompositionVisual>)?;
        pressed_root.AddVisual(&looks[2], true, None::<&IDCompositionVisual>)?;
        let label = child(device, &root)?;
        let hint = child(device, &root)?;
        target.SetRoot(&root)?;
        Ok(Built {
            root,
            frame_origin,
            frame_root,
            shadow_group,
            ring_group,
            depth_place,
            depth,
            rest_root,
            rest,
            up_root,
            up,
            glow_root,
            glow,
            ring,
            lift_root,
            lift,
            badge_place,
            badge,
            badge_scale,
            size_scale,
            button_root,
            button_scale,
            hot_root,
            pressed_root,
            looks,
            label,
            hint,
            targets: Targets::new(target),
        })
    }
}

/// The chrome of one pin. Changes show from the pin layer's next commit
/// ([`PinLayer::commit`]).
pub struct PinChrome {
    device: IDCompositionDevice,
    /// Everything, kept with the chrome.
    _root: IDCompositionVisual,
    /// The same root, which [`PinChrome::cover`] fades.
    cover_root: IDCompositionVisual,
    /// The frame: a visual at the pin's top-left pixel, over the one the pin's layer fades,
    /// closes and grows ([`PinLayer::set_frame`]), over the shadows, then the glow, the
    /// ring, its lift and the badge.
    frame_origin: IDCompositionVisual,
    /// The resting shadow, under its rise as a pin appears.
    rest_fade: Fade,
    rest: Nine,
    /// The deeper shadow over it while the pin is dragged.
    up_fade: Fade,
    up: Nine,
    /// The scale the shadows were painted for, and whether in High Contrast (it has none).
    shadow_painted: Cell<Option<(u32, bool)>>,
    /// The glow round the ring, while the pin is hovered, focused or dragged.
    glow_fade: Fade,
    glow: Nine,
    /// The pinned ring, always whole.
    ring: Nine,
    /// A new pin's lift over the ring, fading out as it settles.
    lift_fade: Fade,
    lift: Nine,
    /// The scale and look the ring, glow, lift and badge were painted for.
    ring_painted: Cell<Option<(u32, RingKey)>>,
    /// The badge: placed by its parent, its look (the large one, the small one) under its
    /// fade and its landing scale.
    badge_place: IDCompositionVisual,
    badge: Fade,
    badge_scale: IDCompositionScaleTransform,
    /// The badge's landing scale the compositor plays, and since when, while one was sent:
    /// a click-through turn goes on from what it shows.
    badge_scale_curve: RefCell<Option<(CubicCurve, Instant)>>,
    /// The badge's (and its depth's) size change at the small-pin threshold, and the
    /// button's ([`PinChrome::morph`]).
    size_scale: IDCompositionScaleTransform,
    button_scale: IDCompositionScaleTransform,
    badge_looks: RefCell<Option<[IDCompositionSurface; 4]>>,
    /// Which look the badge shows ([`PinChrome::badge_look`]), once it shows one.
    badge_shown: Cell<Option<usize>>,
    /// The badge's depth under the ring: placed by its parent, its look (the large one, the
    /// small one) under the badge's fade and landing scale, which it shares.
    depth_place: IDCompositionVisual,
    depth: IDCompositionVisual,
    depth_looks: RefCell<Option<[IDCompositionSurface; 2]>>,
    depth_shown: Cell<Option<usize>>,
    /// Offset from the pin's corner to keep a click-through badge on screen.
    badge_shift: Cell<Point>,
    /// The pin lets the mouse through: its badge shows the click-through glyph, dimmed.
    through: Cell<bool>,
    /// The pointer is over the pin, and the pin is dragged: how far its deeper shadow comes
    /// in ([`HOVER_LIFT`], whole).
    hovered: Cell<bool>,
    lifted: Cell<bool>,
    /// The next layout is a new pin's: its badge and button size are its own, not the last
    /// pin's, and do not change with a motion.
    fresh: Cell<bool>,
    /// The button: its rest look under a fade, its hover and pressed looks over it, each
    /// under its own.
    button: Fade,
    hot: Fade,
    pressed: Fade,
    looks: [IDCompositionVisual; 3],
    /// The label.
    label: Fade,
    label_text: RefCell<String>,
    label_size: Cell<Size>,
    /// The label's surface, painted again in place while a new text keeps its size (each
    /// zoom or opacity notch changes the text).
    label_surface: RefCell<Option<IDCompositionSurface>>,
    /// The hint, painted on first use for a scale, theme, contrast theme and text, with its text's width and
    /// its shadow's room in pixels.
    hint: Fade,
    hint_painted: Cell<Option<(u32, bool, u32, &'static str)>>,
    hint_metrics: Cell<(f32, i32)>,
    /// How many pictures of its parts were painted.
    #[cfg(any(test, feature = "test-support"))]
    arts: Cell<usize>,
    /// The pin's size, the margin and the scale the chrome is laid out for, and whether its
    /// badge and button are the small ones ([`pin_small`]).
    pin: Cell<Size>,
    margin: Cell<i32>,
    /// The chrome's window in the pin's pixels, when it is not the pin [`PinChrome::margin`]
    /// larger each side: round a pin larger than its monitor ([`PinChrome::layout`]).
    window: Cell<Option<Rect>>,
    scale: Cell<u32>,
    small: Cell<bool>,
    /// The scale, look, contrast theme and button size the button was painted for.
    painted: Cell<Option<(u32, ChromeLook, u32, bool)>>,
    look: Cell<ChromeLook>,
    /// The whole chrome while a capture's overlay comes over the pin ([`PinChrome::cover`]):
    /// made the first time, so a chrome never covered keeps no effect on its root.
    cover: RefCell<Option<Fade>>,
    /// Its window's target, last ([`Targets`]).
    targets: Targets,
}

impl Renderer {
    /// The chrome of `layer`'s pin in window `hwnd` (with `WS_EX_NOREDIRECTIONBITMAP`, left
    /// out of captures, following the pin [`pin_chrome_margin`] larger each side), on the
    /// pin's device, its button hidden: made with the pin's window, ahead of the pin. Its
    /// frame, ring and badge show, and fade with the pin, from now on.
    pub fn pin_chrome(
        &self,
        layer: &PinLayer,
        hwnd: isize,
        scale_percent: u32,
        look: ChromeLook,
    ) -> Result<PinChrome, WinError> {
        self.dev().check()?;
        let device = layer.device.clone();
        let hwnd = HWND(hwnd as *mut c_void);
        let b = build(&device, hwnd).map_err(win("render: pin chrome setup"))?;
        let chrome = PinChrome {
            rest_fade: Fade::new(&device, b.rest_root)?,
            up_fade: Fade::new(&device, b.up_root)?,
            glow_fade: Fade::new(&device, b.glow_root)?,
            lift_fade: Fade::new(&device, b.lift_root)?,
            badge: Fade::new(&device, b.badge)?,
            button: Fade::new(&device, b.button_root)?,
            hot: Fade::new(&device, b.hot_root)?,
            pressed: Fade::new(&device, b.pressed_root)?,
            label: Fade::new(&device, b.label)?,
            hint: Fade::new(&device, b.hint)?,
            device,
            cover_root: b.root.clone(),
            _root: b.root,
            frame_origin: b.frame_origin,
            rest: b.rest,
            up: b.up,
            shadow_painted: Cell::new(None),
            glow: b.glow,
            ring: b.ring,
            lift: b.lift,
            ring_painted: Cell::new(None),
            badge_place: b.badge_place,
            badge_scale: b.badge_scale,
            badge_scale_curve: RefCell::new(None),
            size_scale: b.size_scale,
            button_scale: b.button_scale,
            badge_looks: RefCell::new(None),
            badge_shown: Cell::new(None),
            depth_place: b.depth_place,
            depth: b.depth,
            depth_looks: RefCell::new(None),
            depth_shown: Cell::new(None),
            badge_shift: Cell::new(Point::default()),
            through: Cell::new(false),
            hovered: Cell::new(false),
            lifted: Cell::new(false),
            fresh: Cell::new(true),
            looks: b.looks,
            label_text: RefCell::new(String::new()),
            label_size: Cell::new(Size::default()),
            label_surface: RefCell::new(None),
            hint_painted: Cell::new(None),
            hint_metrics: Cell::new((0.0, 0)),
            #[cfg(any(test, feature = "test-support"))]
            arts: Cell::new(0),
            pin: Cell::new(Size::default()),
            margin: Cell::new(pin_chrome_margin(scale_percent)),
            window: Cell::new(None),
            scale: Cell::new(scale_percent),
            small: Cell::new(false),
            painted: Cell::new(None),
            look: Cell::new(look),
            cover: RefCell::new(None),
            targets: b.targets.clone(),
        };
        // SAFETY: an effect of this device into a live visual of it.
        unsafe { chrome.depth.SetEffect(&chrome.badge.effect) }
            .map_err(win("render: pin badge depth"))?;
        chrome.paint_button(self)?;
        chrome.painted.set(Some((
            scale_percent,
            look,
            crate::contrast::generation(),
            chrome.small.get(),
        )));
        chrome.paint_shadows(self)?;
        chrome.paint_rings(self)?;
        // At rest until a pin comes ([`PinChrome::pinned`]).
        chrome.rest_fade.set_now(1.0)?;
        chrome.badge.set_now(1.0)?;
        chrome.place()?;
        layer.set_frame(&b.frame_root, &b.shadow_group, &b.ring_group, &b.targets)?;
        Ok(chrome)
    }
}

impl PinChrome {
    /// The margin its window takes each side of the pin, in pixels.
    pub fn margin(&self) -> i32 {
        self.margin.get()
    }

    /// Whether the pin shows the small badge and button now ([`pin_small`]).
    pub fn small(&self) -> bool {
        self.small.get()
    }

    /// Moves a click-through badge and its depth with its hit target, in whole
    /// pixels from the usual corner. Returns whether a commit is needed.
    pub fn shift_badge(&self, shift: Point) -> Result<bool, WinError> {
        let was = self.badge_shift.replace(shift);
        if was == shift {
            return Ok(false);
        }
        if let Err(e) = self.place() {
            self.badge_shift.set(was);
            return Err(e);
        }
        Ok(true)
    }

    /// Whether the label was last shown with `text` ([`PinChrome::label`]).
    pub fn label_shows(&self, text: &str) -> bool {
        *self.label_text.borrow() == text
    }

    /// How many pictures of its parts it has painted, for tests that check when it does.
    #[cfg(any(test, feature = "test-support"))]
    pub fn arts_painted(&self) -> usize {
        self.arts.get()
    }

    /// Where the pin is in the chrome's window, as last laid out.
    fn around(&self) -> Around {
        match self.window.get() {
            Some(window) => Around::of(window),
            None => Around::margin(self.pin.get(), self.margin.get()),
        }
    }

    /// Lays the chrome out for a pin of `pin` pixels whose chrome's window is `window` (in
    /// the pin's pixels, its top-left pixel at 0, 0; `None`: the pin [`pin_chrome_margin`]
    /// larger each side, as it is unless the pin is larger than its monitor,
    /// [`snip_geometry::pin_windows`]); for its window at `scale_percent` and in `look`,
    /// painting again what they change. Call it as the pin is zoomed or its view moves,
    /// before the pin layer's commit, so both show together.
    pub fn layout(
        &self,
        renderer: Option<&Renderer>,
        pin: Size,
        window: Option<Rect>,
        scale_percent: u32,
        look: ChromeLook,
    ) -> Result<(), WinError> {
        self.window.set(window);
        self.lay_out(renderer, pin, scale_percent, look, true)
    }

    /// As [`PinChrome::layout`], but paints only the frame, ring and badge again: for a pin
    /// being made, whose button waits for its first hover. Its badge and button size are
    /// its own from the start.
    pub fn layout_frame(
        &self,
        renderer: &Renderer,
        pin: Size,
        window: Option<Rect>,
        scale_percent: u32,
        look: ChromeLook,
    ) -> Result<(), WinError> {
        self.window.set(window);
        self.fresh.set(true);
        self.lay_out(Some(renderer), pin, scale_percent, look, false)
    }

    fn lay_out(
        &self,
        renderer: Option<&Renderer>,
        pin: Size,
        scale_percent: u32,
        look: ChromeLook,
        hover: bool,
    ) -> Result<(), WinError> {
        self.scale.set(scale_percent);
        self.look.set(look);
        self.margin.set(pin_chrome_margin(scale_percent));
        self.pin.set(pin);
        let fresh = self.fresh.replace(false);
        let was = self.small.get();
        let small = pin_small(pin, scale_percent, was && !fresh);
        self.small.set(small);
        if let Some(r) = renderer {
            if self.shadow_painted.get() != Some((scale_percent, look.high_contrast)) {
                self.paint_shadows(r)?;
            }
            if self.ring_painted.get() != Some((scale_percent, look.ring_key())) {
                self.paint_rings(r)?;
            }
        }
        let key = (scale_percent, look, crate::contrast::generation(), small);
        if hover
            && self.painted.get() != Some(key)
            && let Some(r) = renderer
        {
            self.paint_button(r)?;
            let text = self.label_text.borrow().clone();
            if !text.is_empty() {
                self.paint_label(r, &text)?;
            }
            self.painted.set(Some(key));
        }
        self.place()?;
        if fresh {
            self.morph(small, small)
        } else if small != was {
            self.morph(was, small)
        } else {
            Ok(())
        }
    }

    /// The badge and the button change size at the small-pin threshold (`was` to `small`):
    /// each shows its new look at once, scaled from the old one's size to its own over
    /// [`MORPH_MS`] on the glide curve, so neither jumps; at once with animations off, or for the
    /// same size (a new pin).
    fn morph(&self, was: bool, small: bool) -> Result<(), WinError> {
        let animate = self.look.get().animate && was != small;
        let diameter = |s: bool| if s { SMALL_BADGE_DIP.0 } else { BADGE_DIP.0 };
        let curve = glide_curve(MORPH_MS as f64 / 1000.0);
        let (pin, scale) = (self.pin.get(), self.scale.get());
        let origin = self.around().origin;
        let (ox, oy) = (origin.x as f32, origin.y as f32);
        let button = match (
            pin_close_button(pin, scale, was),
            pin_close_button(pin, scale, small),
        ) {
            (Some(old), Some(new)) if animate && old.width() != new.width() => {
                // The point the scale keeps still, so the new rect at `ratio` is the old.
                let ratio = old.width() as f32 / new.width().max(1) as f32;
                let still = |o: i32, n: i32| (o as f32 - ratio * n as f32) / (1.0 - ratio);
                Some((
                    ratio,
                    still(old.left, new.left) + ox,
                    still(old.top, new.top) + oy,
                ))
            }
            _ => None,
        };
        let run = || -> windows::core::Result<()> {
            // SAFETY: plain calls on live objects of one device; the animations are copied.
            unsafe {
                if animate {
                    let a = compositor_animation(
                        &self.device,
                        &curve.lerp(diameter(was) / diameter(small), 1.0),
                    )?;
                    self.size_scale.SetScaleX(&a)?;
                    self.size_scale.SetScaleY(&a)?;
                } else {
                    self.size_scale.SetScaleX2(1.0)?;
                    self.size_scale.SetScaleY2(1.0)?;
                }
                match button {
                    Some((ratio, x, y)) => {
                        let a = compositor_animation(&self.device, &curve.lerp(ratio, 1.0))?;
                        self.button_scale.SetCenterX2(x)?;
                        self.button_scale.SetCenterY2(y)?;
                        self.button_scale.SetScaleX(&a)?;
                        self.button_scale.SetScaleY(&a)
                    }
                    None => {
                        self.button_scale.SetScaleX2(1.0)?;
                        self.button_scale.SetScaleY2(1.0)
                    }
                }
            }
        };
        run().map_err(win("render: pin chrome size"))
    }

    /// Shows the ring's glow (`lit`: while the pin is hovered, has the focus or is dragged;
    /// never in High Contrast) or not, and the close button (`button`: while the pin is
    /// hovered) or not, fading between; while it is hovered its deeper shadow comes
    /// [`HOVER_LIFT`] of the way in, so the pin rises a little under the pointer. The
    /// button's hover and press looks fade out with it, as they are (they lie under its
    /// fade), and start dark when it comes back from nothing.
    pub fn show(&self, lit: bool, button: bool) -> Result<(), WinError> {
        let look = self.look.get();
        let fade = |f: &Fade, on: bool| {
            let (ms, ease) = HOVER_FADE;
            f.to(
                &self.device,
                if on { 1.0 } else { 0.0 },
                ms,
                ease,
                look.animate,
            )
        };
        fade(&self.glow_fade, lit && !look.high_contrast)?;
        if self.hovered.replace(button) != button {
            self.lift_shadow()?;
        }
        let room = pin_close_button(self.pin.get(), self.scale.get(), self.small.get()).is_some();
        let shown = button && room;
        if shown && self.button.now() < 1e-3 {
            // Unseen under the button's fade, which is at nothing.
            self.hot.set_now(0.0)?;
            self.pressed.set_now(0.0)?;
        }
        fade(&self.button, shown)
    }

    /// The pin is picked up (`up`: a drag has begun) or put down: the deeper shadow fades in
    /// over [`motion::FAST_MS`] on decelerate, or back (to the hover's lift, or out)
    /// evenly.
    pub fn lifted(&self, up: bool) -> Result<(), WinError> {
        self.lifted.set(up);
        self.lift_shadow()
    }

    /// The deeper shadow to where the pin's state puts it: whole while dragged,
    /// [`HOVER_LIFT`] while hovered, else none; rising over [`motion::FAST_MS`] on
    /// decelerate, settling evenly.
    fn lift_shadow(&self) -> Result<(), WinError> {
        let animate = self.look.get().animate;
        let to = if self.lifted.get() {
            1.0
        } else if self.hovered.get() {
            HOVER_LIFT
        } else {
            0.0
        };
        let ease = if to > self.up_fade.now() {
            Ease::In
        } else {
            Ease::Linear
        };
        self.up_fade
            .to(&self.device, to, motion::FAST_MS, ease, animate)
    }

    /// The pin has just appeared: its shadow rises (on the open curve), the lift over its
    /// ring (a wider border) settles into it (on decelerate), and its badge lands from
    /// [`BADGE_FROM`] times its size, [`motion::FASTER_MS`] later (on the open curve), each
    /// over [`LIFT_MS`], played by the compositor from the next commit; with animations off,
    /// or without `lift` (a pin made again after a device loss), all at rest at once.
    pub fn pinned(&self, lift: bool) -> Result<(), WinError> {
        let look = self.look.get();
        // A new pin takes the mouse.
        if self.through.replace(false) {
            self.badge_shift.set(Point::default());
            self.place()?;
        }
        self.glow_fade.set_now(0.0)?;
        self.up_fade.set_now(0.0)?;
        self.hovered.set(false);
        self.lifted.set(false);
        self.hint.set_now(0.0)?;
        let scale_to = |curve: Option<&CubicCurve>| -> Result<(), WinError> {
            self.badge_scale_curve
                .replace(curve.map(|c| (c.clone(), Instant::now())));
            let run = || -> windows::core::Result<()> {
                // SAFETY: plain calls on live objects of one device; the animation is copied.
                unsafe {
                    match curve {
                        Some(c) => {
                            let a = compositor_animation(&self.device, c)?;
                            self.badge_scale.SetScaleX(&a)?;
                            self.badge_scale.SetScaleY(&a)
                        }
                        None => {
                            self.badge_scale.SetScaleX2(1.0)?;
                            self.badge_scale.SetScaleY2(1.0)
                        }
                    }
                }
            };
            run().map_err(win("render: pin badge"))
        };
        if !lift || !look.animate {
            self.rest_fade.set_now(1.0)?;
            self.lift_fade.set_now(0.0)?;
            self.badge.set_now(1.0)?;
            return scale_to(None);
        }
        let seconds = LIFT_MS as f64 / 1000.0;
        let open = open_curve(seconds);
        self.rest_fade.play(&self.device, open.clone())?;
        self.lift_fade
            .play(&self.device, decelerate_curve(seconds).lerp(1.0, 0.0))?;
        let late = motion::FASTER_MS as f64 / 1000.0;
        self.badge.play(&self.device, delayed(open.clone(), late))?;
        scale_to(Some(&delayed(open.lerp(BADGE_FROM, 1.0), late)))
    }

    /// The pin lets the mouse through (`on`) or takes it again: its badge shows the
    /// click-through glyph on its dimmed, still solid colour ([`through_colours`]), or the
    /// Pin glyph on the accent. Its opacity and scale go on from what they show to their
    /// rest over [`LIFT_MS`] on the open curve ([`badge_turn`]): one still landing lands on,
    /// one at rest stays there (only a new pin's badge lands from [`BADGE_FROM`]). Played by
    /// the compositor from the next commit; at once with animations off.
    pub fn click_through(&self, on: bool) -> Result<(), WinError> {
        if self.through.replace(on) == on {
            return Ok(());
        }
        if !on {
            self.badge_shift.set(Point::default());
        }
        self.place()?;
        let target = badge_fade(on);
        let run = |scale: Option<IDCompositionAnimation>| -> windows::core::Result<()> {
            // SAFETY: plain calls on live objects of one device; the animation is copied.
            unsafe {
                match scale {
                    Some(a) => {
                        self.badge_scale.SetScaleX(&a)?;
                        self.badge_scale.SetScaleY(&a)
                    }
                    None => {
                        self.badge_scale.SetScaleX2(1.0)?;
                        self.badge_scale.SetScaleY2(1.0)
                    }
                }
            }
        };
        if !self.look.get().animate {
            self.badge.set_now(target)?;
            self.badge_scale_curve.replace(None);
            return run(None).map_err(win("render: pin badge"));
        }
        let scale_now = match self.badge_scale_curve.borrow().as_ref() {
            Some((c, since)) => c.at(since.elapsed().as_secs_f64()),
            None => 1.0,
        };
        let (alpha, scale) = badge_turn(self.badge.now(), scale_now, target);
        let open = open_curve(LIFT_MS as f64 / 1000.0);
        if let Some((from, to)) = alpha {
            self.badge.play(&self.device, open.lerp(from, to))?;
        }
        let Some((from, to)) = scale else {
            return Ok(());
        };
        let curve = open.lerp(from, to);
        let animation =
            compositor_animation(&self.device, &curve).map_err(win("render: pin badge"))?;
        self.badge_scale_curve
            .replace(Some((curve, Instant::now())));
        run(Some(animation)).map_err(win("render: pin badge"))
    }

    /// Windows' "Animation effects" turned `on` or off while the pin shows: turned off,
    /// every fade, the badge's landing and the badge's and button's change of size are at
    /// their end from the next commit and later changes are at once; turned on, nothing replays. The compositor plays them, so no
    /// frame was asked for either way.
    pub fn set_animate(&self, on: bool) -> Result<(), WinError> {
        let look = self.look.get();
        if look.animate == on {
            return Ok(());
        }
        self.look.set(ChromeLook {
            animate: on,
            ..look
        });
        if on {
            return Ok(());
        }
        for f in [
            &self.rest_fade,
            &self.up_fade,
            &self.glow_fade,
            &self.lift_fade,
            &self.badge,
            &self.button,
            &self.hot,
            &self.pressed,
            &self.label,
            &self.hint,
        ] {
            if f.left().is_some() {
                f.set_now(f.target.get())?;
            }
        }
        // The size changing at the small-pin threshold ([`PinChrome::morph`]) rests at 1.
        for scale in [&self.size_scale, &self.button_scale] {
            // SAFETY: plain values into a live transform.
            unsafe { scale.SetScaleX2(1.0).and_then(|()| scale.SetScaleY2(1.0)) }
                .map_err(win("render: pin chrome size"))?;
        }
        if self.badge_scale_curve.replace(None).is_some() {
            // SAFETY: plain values into a live transform.
            unsafe {
                self.badge_scale
                    .SetScaleX2(1.0)
                    .and_then(|()| self.badge_scale.SetScaleY2(1.0))
            }
            .map_err(win("render: pin badge"))?;
        }
        Ok(())
    }

    /// Which of the badge's four looks shows ([`PinChrome::paint_rings`]): the large or
    /// the small (`small`), each with the Pin glyph or, on a click-through pin, its own.
    fn badge_look(&self, small: bool) -> usize {
        usize::from(small) + 2 * usize::from(self.through.get())
    }

    /// The close button presses at once. Its hover and release blend
    /// over [`motion::FASTER_MS`]. While the button leaves or is gone they stay as they are
    /// and fade with it ([`PinChrome::show`]).
    pub fn button_state(&self, hot: bool, pressed: bool) -> Result<(), WinError> {
        if self.button.target.get() == 0.0 {
            return Ok(());
        }
        let animate = self.look.get().animate;
        // A fast click can beat the button's own entrance.
        if pressed && self.button.now() < 1.0 {
            self.button.set_now(1.0)?;
        }
        let target = |on: bool| if on { 1.0 } else { 0.0 };
        self.hot.to(
            &self.device,
            target(hot && !pressed),
            button_fade_ms(pressed),
            Ease::In,
            animate,
        )?;
        self.pressed.to(
            &self.device,
            target(pressed),
            button_fade_ms(pressed),
            Ease::In,
            animate,
        )
    }

    /// The button, label and hint gone at once: the pin closes or is put away. The frame,
    /// ring and badge stay, to fade with the pin ([`PinLayer::fade_out`]).
    pub fn hide_now(&self) -> Result<(), WinError> {
        for f in [
            &self.button,
            &self.hot,
            &self.pressed,
            &self.label,
            &self.hint,
        ] {
            f.set_now(0.0)?;
        }
        Ok(())
    }

    /// The pin closes: the button, label and hint fade out with it, over
    /// [`motion::MOVING_FADE_MS`] evenly, as the frame does ([`PinLayer::fade_out`]); at
    /// once with animations off.
    pub fn close(&self) -> Result<(), WinError> {
        let animate = self.look.get().animate;
        for f in [&self.button, &self.label, &self.hint] {
            f.to(
                &self.device,
                0.0,
                motion::MOVING_FADE_MS,
                Ease::Linear,
                animate,
            )?;
        }
        Ok(())
    }

    /// A capture's overlay comes over the pin (`covered`): the whole chrome, which the
    /// overlay's frozen picture leaves out, fades out over [`motion::FAST_MS`] evenly,
    /// as when the pin closes; or the overlay goes: it fades back in over the
    /// same time evenly. From where it is, should it turn halfway; at once with
    /// animations off. Shown from the next commit. Back in whole, the chrome lets go of the
    /// fade ([`PinChrome::settle_cover`]): how long the fade back in has left before then.
    pub fn cover(&self, covered: bool) -> Result<Option<Duration>, WinError> {
        let animate = self.look.get().animate;
        if covered {
            self.prepare_cover()?;
        }
        if let Some(fade) = self.cover.borrow().as_ref() {
            if covered {
                return fade
                    .to(&self.device, 0.0, motion::FAST_MS, Ease::Linear, animate)
                    .map(|()| None);
            }
            fade.to(&self.device, 1.0, motion::FAST_MS, Ease::Linear, animate)?;
        }
        self.settle_cover()
    }

    /// The chrome's fade back in ([`PinChrome::cover`]) has played: its root lets go of the
    /// fade, so the chrome is composed exactly as before the overlay came, its parts straight
    /// to the window again rather than through an off-screen picture of the whole chrome at
    /// each change. From the next commit. How long the fade has left, while it plays;
    /// nothing while the chrome is covered.
    pub fn settle_cover(&self) -> Result<Option<Duration>, WinError> {
        let mut cover = self.cover.borrow_mut();
        let Some(fade) = cover.as_ref().filter(|f| f.target.get() == 1.0) else {
            return Ok(None);
        };
        if let Some(left) = fade.left() {
            return Ok(Some(left));
        }
        // SAFETY: a live visual of this device; no effect takes its own away.
        unsafe { self.cover_root.SetEffect(None::<&IDCompositionEffect>) }
            .map_err(win("render: pin chrome cover"))?;
        *cover = None;
        Ok(None)
    }

    /// Makes what [`PinChrome::cover`] fades, at rest (fully shown), ahead of an overlay
    /// that may come (at the capture key's prefix), so its fade-out only plays.
    pub fn prepare_cover(&self) -> Result<(), WinError> {
        let mut cover = self.cover.borrow_mut();
        if cover.is_none() {
            let f = Fade::new(&self.device, self.cover_root.clone())?;
            f.set_now(1.0)?;
            *cover = Some(f);
        }
        Ok(())
    }

    /// Shows `text` in the label under the pin, kept on its monitor (`monitor`, in the
    /// chrome window's pixels) as [`label_at`] places it, held a moment after the last call
    /// and then faded. Shown from the pin layer's next commit, with whatever else changed
    /// (a zoom step's picture and frame): nothing here commits.
    pub fn label(&self, renderer: &Renderer, text: &str, monitor: Rect) -> Result<(), WinError> {
        if *self.label_text.borrow() != text {
            self.paint_label(renderer, text)?;
            self.label_text.replace(text.to_string());
        }
        self.place_label(monitor)?;
        let curve = label_curve(self.look.get().animate);
        self.label.play(&self.device, curve)
    }

    /// Shows the hint `text` ([`PIN_HINT`], [`PIN_THROUGH_TIP`]) beside the pointer at
    /// `pointer` (in the chrome window's pixels), in the overlay's hint look
    /// ([`hint_beside`]), kept inside `bounds` (the same pixels): it fades in over
    /// [`motion::FAST_MS`], evenly, as tooltips do.
    pub fn hint(
        &self,
        renderer: &Renderer,
        text: &'static str,
        pointer: Point,
        bounds: Rect,
    ) -> Result<(), WinError> {
        let contrast = crate::contrast::generation();
        let key = (self.scale.get(), self.look.get().dark, contrast, text);
        if self.hint_painted.get() != Some(key) {
            self.paint_hint(renderer, text)?;
            self.hint_painted.set(Some(key));
        }
        let (text_px, pad) = self.hint_metrics.get();
        let room = hint_room(bounds, self.around().window, pad);
        let t = hint_beside(text, text_px, pointer, room, self.scale.get());
        // SAFETY: plain values into a live visual.
        unsafe {
            self.hint
                .visual
                .SetOffsetX2((t.rect.left - pad) as f32)
                .and_then(|()| self.hint.visual.SetOffsetY2((t.rect.top - pad) as f32))
        }
        .map_err(win("render: pin hint"))?;
        let animate = self.look.get().animate;
        self.hint
            .to(&self.device, 1.0, motion::FAST_MS, Ease::Linear, animate)
    }

    /// The hint goes, fading out over [`motion::FAST_MS`], evenly.
    pub fn hide_hint(&self) -> Result<(), WinError> {
        let animate = self.look.get().animate;
        self.hint
            .to(&self.device, 0.0, motion::FAST_MS, Ease::Linear, animate)
    }

    /// Places the frame, the ring, its glow and lift, the badge and the button for the
    /// pin's size now.
    fn place(&self) -> Result<(), WinError> {
        let pin = self.pin.get();
        let scale = self.scale.get();
        let origin = self.around().origin;
        let (ox, oy) = (origin.x as f32, origin.y as f32);
        let small = self.small.get();
        let button = pin_close_button(pin, scale, small).unwrap_or_default();
        // The badge scales about its circle's centre as it lands.
        let half = badge_centre_in_art(small, scale);
        let shift = self.badge_shift.get();
        let art_at = badge_at(small, scale);
        let (x, y) = ((art_at + shift.x) as f32, (art_at + shift.y) as f32);
        let run = || -> windows::core::Result<()> {
            // SAFETY: plain values into a live visual of one device.
            unsafe {
                self.frame_origin.SetOffsetX2(ox)?;
                self.frame_origin.SetOffsetY2(oy)?;
                self.badge_place.SetOffsetX2(x)?;
                self.badge_place.SetOffsetY2(y)?;
                self.depth_place.SetOffsetX2(x)?;
                self.depth_place.SetOffsetY2(y)?;
                self.badge_scale.SetCenterX2(half)?;
                self.badge_scale.SetCenterY2(half)?;
                self.size_scale.SetCenterX2(half)?;
                self.size_scale.SetCenterY2(half)?;
            }
            let shown = self.badge_look(small);
            if self.badge_shown.get() != Some(shown)
                && let Some(looks) = self.badge_looks.borrow().as_ref()
            {
                // SAFETY: a surface of this device into a live visual of it.
                unsafe { self.badge.visual.SetContent(&looks[shown])? };
                self.badge_shown.set(Some(shown));
            }
            let depth = usize::from(small);
            if self.depth_shown.get() != Some(depth)
                && let Some(looks) = self.depth_looks.borrow().as_ref()
            {
                // SAFETY: a surface of this device into a live visual of it.
                unsafe { self.depth.SetContent(&looks[depth])? };
                self.depth_shown.set(Some(depth));
            }
            let clear = badge_clear(small, scale);
            for nine in [&self.rest, &self.up, &self.glow, &self.ring, &self.lift] {
                let Some(art) = nine.art.get() else { continue };
                let ring = std::ptr::eq(nine, &self.ring) || std::ptr::eq(nine, &self.lift);
                let placement = Placement {
                    art,
                    pin,
                    clear: (ring && shift == Point::default()).then_some(clear),
                };
                placement.apply(&nine.placed, |slices| -> windows::core::Result<()> {
                    for ((visual, transform), part) in
                        nine.parts.iter().zip(&nine.transforms).zip(slices)
                    {
                        let mut matrix = D2D1_BRUSH_PROPERTIES::default().transform;
                        matrix.M11 = part.scale.0;
                        matrix.M22 = part.scale.1;
                        matrix.M31 = part.offset.0;
                        matrix.M32 = part.offset.1;
                        let clip = D2D_RECT_F {
                            left: part.clip.left,
                            top: part.clip.top,
                            right: part.clip.right,
                            bottom: part.clip.bottom,
                        };
                        // SAFETY: plain values into a live visual and its transform, of one
                        // device. The clip is in the visual's own pixels: its transform moves it
                        // with the content.
                        unsafe {
                            visual.SetClip2(&clip)?;
                            transform.SetMatrix(&matrix)?;
                        }
                    }
                    Ok(())
                })?;
            }
            // Each look has room for the rest look's shadow round it ([`PinChrome::paint_button`]).
            let pad = LABEL_SHADOW_PX as f32;
            for v in &self.looks {
                // SAFETY: plain values into a live visual of one device.
                unsafe {
                    v.SetOffsetX2(ox + button.left as f32 - pad)?;
                    v.SetOffsetY2(oy + button.top as f32 - pad)?;
                }
            }
            Ok(())
        };
        run().map_err(win("render: pin chrome layout"))
    }

    fn place_label(&self, monitor: Rect) -> Result<(), WinError> {
        let at = label_at(
            self.pin.get(),
            self.around(),
            self.label_size.get(),
            monitor,
            (self.scale.get(), self.small.get()),
        );
        // SAFETY: plain values into a live visual.
        unsafe {
            self.label
                .visual
                .SetOffsetX2(at.x as f32)
                .and_then(|()| self.label.visual.SetOffsetY2(at.y as f32))
        }
        .map_err(win("render: pin chrome label"))
    }

    /// A surface of `size` pixels for `visual`, painted by `paint`.
    fn paint_surface(
        &self,
        renderer: &Renderer,
        visual: &IDCompositionVisual,
        size: Size,
        paint: impl FnOnce(&mut Painter<'_>),
    ) -> Result<IDCompositionSurface, WinError> {
        let size = Size {
            w: size.w.max(1),
            h: size.h.max(1),
        };
        let surface = self.new_surface(visual, size)?;
        self.paint_into(renderer, visual, &surface, size, paint)?;
        Ok(surface)
    }

    /// A new surface of `size` pixels (at least one each way), the content of `visual`.
    fn new_surface(
        &self,
        visual: &IDCompositionVisual,
        size: Size,
    ) -> Result<IDCompositionSurface, WinError> {
        // SAFETY: plain calls on live objects of one device, on this thread.
        unsafe {
            let surface = self
                .device
                .CreateSurface(
                    size.w.max(1),
                    size.h.max(1),
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )
                .map_err(win("render: pin chrome CreateSurface"))?;
            visual
                .SetContent(&surface)
                .map_err(win("render: pin chrome SetContent"))?;
            Ok(surface)
        }
    }

    /// [`PinChrome::paint_into`] without its commit: what is painted shows from the next one.
    fn paint_into_uncommitted(
        &self,
        renderer: &Renderer,
        visual: &IDCompositionVisual,
        surface: &IDCompositionSurface,
        size: Size,
        paint: impl FnOnce(&mut Painter<'_>),
    ) -> Result<(), WinError> {
        #[cfg(any(test, feature = "test-support"))]
        self.arts.set(self.arts.get() + 1);
        let ctx = renderer.context()?;
        let mut target = renderer.surface_target(
            ctx,
            size,
            SurfaceLayer {
                device: self.device.clone(),
                visual: visual.clone(),
                surface: surface.clone(),
                opaque: false,
                drawing: None,
                area: None,
                origin: None,
                trim: None,
                #[cfg(any(test, feature = "test-support"))]
                commit_tracker: None,
                _targets: self.targets.clone(),
            },
        )?;
        let mut p = target.begin()?;
        p.clear([0, 0, 0, 0]);
        paint(&mut p);
        p.finish()
    }

    fn paint_into(
        &self,
        renderer: &Renderer,
        visual: &IDCompositionVisual,
        surface: &IDCompositionSurface,
        size: Size,
        paint: impl FnOnce(&mut Painter<'_>),
    ) -> Result<(), WinError> {
        #[cfg(any(test, feature = "test-support"))]
        self.arts.set(self.arts.get() + 1);
        let ctx = renderer.context()?;
        let mut target = renderer.surface_target(
            ctx,
            size,
            SurfaceLayer {
                device: self.device.clone(),
                visual: visual.clone(),
                surface: surface.clone(),
                opaque: false,
                drawing: None,
                area: None,
                origin: None,
                trim: None,
                #[cfg(any(test, feature = "test-support"))]
                commit_tracker: None,
                _targets: self.targets.clone(),
            },
        )?;
        let mut p = target.begin()?;
        p.clear([0, 0, 0, 0]);
        paint(&mut p);
        p.finish()?;
        target.present()
    }

    /// `nine`'s picture, `art`'s, painted by `paint` into a new surface its eight parts
    /// show, the stretched ones sampled nearest-neighbour.
    fn paint_nine(
        &self,
        renderer: &Renderer,
        nine: &Nine,
        art: FrameArt,
        paint: impl FnOnce(&mut Painter<'_>),
    ) -> Result<(), WinError> {
        let side = art.size() as u32;
        // SAFETY: plain calls on live objects of one device, on this thread.
        let surface = unsafe {
            let surface = self
                .device
                .CreateSurface(
                    side,
                    side,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )
                .map_err(win("render: pin frame CreateSurface"))?;
            let slices = frame_slices(art, Size::default());
            for (part, slice) in nine.parts.iter().zip(slices) {
                part.SetContent(&surface)
                    .map_err(win("render: pin frame SetContent"))?;
                if slice.stretched {
                    part.SetBitmapInterpolationMode(
                        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    )
                    .map_err(win("render: pin frame"))?;
                }
            }
            surface
        };
        let size = Size { w: side, h: side };
        self.paint_into(renderer, &nine.parts[0], &surface, size, paint)?;
        nine.art.set(Some(art));
        Ok(())
    }

    /// The two shadows' pictures at the scale now (the resting one, the deeper one), for
    /// their eight parts each.
    fn paint_shadows(&self, renderer: &Renderer) -> Result<(), WinError> {
        let scale = self.scale.get();
        for (nine, layers) in [(&self.rest, REST_SHADOW), (&self.up, UP_SHADOW)] {
            let art = FrameArt::shadow(&layers, scale);
            self.paint_nine(renderer, nine, art, |p| {
                paint_shadow_art(p, art, layers, scale);
            })?;
        }
        let contrast = self.look.get().high_contrast;
        self.shadow_painted.set(Some((scale, contrast)));
        Ok(())
    }

    /// The ring's, its glow's (none in High Contrast) and its lift's pictures, and the
    /// badge's two looks, at the scale and in the look now.
    fn paint_rings(&self, renderer: &Renderer) -> Result<(), WinError> {
        let scale = self.scale.get();
        let look = self.look.get();
        for (nine, ring) in [(&self.ring, PINNED_RING), (&self.lift, LIFT_RING)] {
            let art = FrameArt::ring(ring, scale);
            self.paint_nine(renderer, nine, art, |p| {
                paint_ring_art(p, art, ring, look.accent, scale);
            })?;
        }
        let art = FrameArt::glow(scale);
        self.paint_nine(renderer, &self.glow, art, |p| {
            if !look.high_contrast {
                paint_glow_art(p, art, look.accent, scale);
            }
        })?;
        let colours = (look.accent, look.on_accent);
        // A click-through pin's badge: dimmed but solid; in High Contrast, its colours.
        let through = if look.high_contrast {
            colours
        } else {
            through_colours(look.accent)
        };
        let square = |small: bool| {
            let side = badge_side(small, scale);
            Size {
                w: side as u32,
                h: side as u32,
            }
        };
        let badge = |small: bool, through_look: bool| -> Result<IDCompositionSurface, WinError> {
            self.paint_surface(renderer, &self.badge.visual, square(small), |p| {
                let colours = if through_look { through } else { colours };
                paint_badge_face(p, (small, through_look), colours, scale);
            })
        };
        // No depth in High Contrast.
        let depth = |small: bool| -> Result<IDCompositionSurface, WinError> {
            self.paint_surface(renderer, &self.depth, square(small), |p| {
                if !look.high_contrast {
                    paint_badge_depth(p, badge_side(small, scale), small, scale);
                }
            })
        };
        self.depth_looks
            .replace(Some([depth(false)?, depth(true)?]));
        self.depth_shown.set(None);
        // In the order of [`PinChrome::badge_look`].
        let looks = [
            badge(false, false)?,
            badge(true, false)?,
            badge(false, true)?,
            badge(true, true)?,
        ];
        self.badge_looks.replace(Some(looks));
        // The look to show is set again by the next placing.
        self.badge_shown.set(None);
        self.ring_painted.set(Some((scale, look.ring_key())));
        Ok(())
    }

    /// The hint's panel with `text` at the scale and in the theme now, its text measured, in
    /// a surface with room for its shadow.
    fn paint_hint(&self, renderer: &Renderer, text: &'static str) -> Result<(), WinError> {
        let scale = self.scale.get();
        let dark = self.look.get().dark;
        let text_px = hint_text_width(renderer, text, scale)?;
        let pad = dip_to_px(HINT_SHADOW_DIP, scale);
        let far = Rect {
            left: 0,
            top: 0,
            right: i32::MAX / 4,
            bottom: i32::MAX / 4,
        };
        let panel = hint_beside(text, text_px, Point { x: 0, y: 0 }, far, scale).rect;
        let (w, h) = (panel.width() as i32, panel.height() as i32);
        let t = Tooltip {
            text: text.into(),
            rect: Rect {
                left: pad,
                top: pad,
                right: pad + w,
                bottom: pad + h,
            },
            crumb: None,
        };
        let size = Size {
            w: (w + 2 * pad) as u32,
            h: (h + 2 * pad) as u32,
        };
        self.paint_surface(renderer, &self.hint.visual, size, |p| {
            let backdrop = p.control_shadows();
            paint_tooltip_with(p, &t, dark, scale, 1.0, &backdrop);
        })?;
        self.hint_metrics.set((text_px, pad));
        Ok(())
    }

    /// The button's three looks at the scale and size now.
    fn paint_button(&self, renderer: &Renderer) -> Result<(), WinError> {
        let scale = self.scale.get();
        let small = self.small.get();
        let (side, _) = button_dip(small);
        let side_px = dip_to_px(side, scale);
        let glyph_dip = if small { GLYPH_DIP.1 } else { GLYPH_DIP.0 };
        let dark = self.look.get().dark;
        // Room round the panel for its shadow, as the label has ([`PinChrome::place`] moves
        // the looks out by it).
        let pad = LABEL_SHADOW_PX;
        let size = Size {
            w: (side_px + 2 * pad) as u32,
            h: (side_px + 2 * pad) as u32,
        };
        let r = RectF {
            left: pad as f32,
            top: pad as f32,
            right: (pad + side_px) as f32,
            bottom: (pad + side_px) as f32,
        };
        let radius = dip_to_px(4.0, scale) as f32;
        let style = TextStyle {
            family: ICON_FONT,
            size: dip_to_px(glyph_dip, scale) as f32,
            weight: 400,
            align: TextAlign::Center,
        };
        let theme = crate::controls::paint::theme(dark);
        let cancel = '\u{E711}';
        self.paint_surface(renderer, &self.looks[0], size, |p| {
            paint_label_panel(p, r, dark, scale);
            glyph(p, cancel, r, &style, theme.icon);
        })?;
        self.paint_surface(renderer, &self.looks[1], size, |p| {
            p.fill_round_rect(r, radius, CLOSE_HOT);
            glyph(p, cancel, r, &style, [0xff, 0xff, 0xff, 0xff]);
        })?;
        self.paint_surface(renderer, &self.looks[2], size, |p| {
            p.fill_round_rect(r, radius, CLOSE_PRESSED);
            glyph(p, cancel, r, &style, [0xb3, 0xb3, 0xb3, 0xb3]);
        })?;
        Ok(())
    }

    /// The label of `text`, the size label's look.
    fn paint_label(&self, renderer: &Renderer, text: &str) -> Result<(), WinError> {
        let scale = self.scale.get();
        let dark = self.look.get().dark;
        let shadow = LABEL_SHADOW_PX as f32;
        let r = label_rect(text, shadow, |_| shadow, scale);
        let size = Size {
            w: (r.right + shadow).ceil() as u32,
            h: (r.bottom + shadow).ceil() as u32,
        };
        let paint = |p: &mut Painter<'_>| paint_passing_label(p, text, r, dark, scale);
        let reuse = self.label_size.get() == size;
        let surface = self.label_surface.borrow().clone();
        // Not committed here: the label's text, place and fade show in the caller's commit,
        // with the zoom that changed them ([`PinChrome::label`]).
        if let Some(surface) = surface.filter(|_| reuse) {
            return self.paint_into_uncommitted(
                renderer,
                &self.label.visual,
                &surface,
                size,
                paint,
            );
        }
        self.label_size.set(size);
        self.label_surface.replace(None);
        let surface = self.new_surface(&self.label.visual, size)?;
        self.paint_into_uncommitted(renderer, &self.label.visual, &surface, size, paint)?;
        self.label_surface.replace(Some(surface));
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn motion_pass_close_press_is_immediate_and_hover_is_symmetric() {
        assert_eq!(button_fade_ms(true), 0);
        assert_eq!(button_fade_ms(false), motion::FASTER_MS);
        assert_eq!(HOVER_FADE, (motion::FASTER_MS, Ease::In));
    }

    /// A click-through turn never lands the badge again from 1.35 times its size: at rest
    /// it stays (no bounce, no fade from nothing); still landing, it goes on from what
    /// shows.
    #[test]
    fn a_click_through_turn_goes_on_from_what_the_badge_shows() {
        let target = badge_fade(true);
        assert_eq!(badge_turn(1.0, 1.0, target), (None, None));
        assert_eq!(
            badge_turn(0.4, 1.2, target),
            (Some((0.4, target)), Some((1.2, 1.0)))
        );
    }

    /// A hidden window for the compositor's tests, never shown; destroyed with the thread.
    pub(crate) fn hidden_window() -> isize {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        // SAFETY: a plain popup of the predefined STATIC class, without WS_VISIBLE.
        unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                windows::core::w!("STATIC"),
                windows::core::w!(""),
                WS_POPUP,
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap()
        .0 as isize
    }

    /// The pointer leaves the pin through its lit close button: the red look fades out with
    /// the button instead of going at once, and a button coming back from nothing starts
    /// dark.
    #[test]
    fn the_close_buttons_hover_look_fades_with_it() {
        let renderer = Renderer::new(crate::Backend::Software).unwrap();
        let layer = renderer.for_pin_window(hidden_window()).unwrap();
        let look = ChromeLook {
            dark: false,
            accent: [255, 0, 0, 255],
            on_accent: [255, 255, 255, 255],
            high_contrast: false,
            animate: false,
        };
        let chrome = renderer
            .pin_chrome(&layer, hidden_window(), 100, look)
            .unwrap();
        chrome.pin.set(Size { w: 400, h: 300 });
        chrome.show(true, true).unwrap();
        chrome.button_state(true, false).unwrap();
        assert_eq!(chrome.hot.now(), 1.0);
        chrome.look.set(ChromeLook {
            animate: true,
            ..look
        });
        chrome.show(true, false).unwrap();
        chrome.button_state(false, false).unwrap();
        assert!(
            chrome.button.curve.borrow().is_some(),
            "the button fades out"
        );
        assert_eq!((chrome.hot.now(), chrome.hot.target.get()), (1.0, 1.0));
        chrome.look.set(look);
        chrome.show(true, false).unwrap();
        chrome.show(true, true).unwrap();
        assert_eq!(chrome.hot.target.get(), 0.0, "back from nothing, dark");
    }

    /// After a capture's overlay, the chrome fades back in whole and then lets go of the
    /// fade: composed as before the overlay came, not through an off-screen picture of the
    /// whole chrome kept at full opacity.
    #[test]
    fn the_chrome_lets_go_of_the_covers_fade_once_back_in() {
        let renderer = Renderer::new(crate::Backend::Software).unwrap();
        let layer = renderer.for_pin_window(hidden_window()).unwrap();
        let look = ChromeLook {
            dark: false,
            accent: [255, 0, 0, 255],
            on_accent: [255, 255, 255, 255],
            high_contrast: false,
            animate: true,
        };
        let chrome = renderer
            .pin_chrome(&layer, hidden_window(), 100, look)
            .unwrap();
        let played = |chrome: &PinChrome| {
            let fade = chrome.cover.borrow();
            let fade = fade.as_ref().unwrap();
            let ago = Duration::from_millis(motion::FAST_MS + 1);
            fade.start.set(fade.start.get().checked_sub(ago).unwrap());
        };
        assert_eq!(chrome.cover(true).unwrap(), None);
        played(&chrome);
        let left = chrome.cover(false).unwrap();
        assert!(
            left.is_some_and(|l| l <= Duration::from_millis(motion::FAST_MS)),
            "{left:?}"
        );
        assert!(chrome.cover.borrow().is_some(), "held while it fades in");
        played(&chrome);
        assert_eq!(chrome.settle_cover().unwrap(), None);
        assert!(chrome.cover.borrow().is_none(), "let go once in whole");
        // With animations off, at once.
        chrome.look.set(ChromeLook {
            animate: false,
            ..look
        });
        chrome.cover(true).unwrap();
        assert_eq!(chrome.cover(false).unwrap(), None);
        assert!(chrome.cover.borrow().is_none());
    }

    /// The close button of a pin of `pin` at `scale_percent`, small as it would be from the
    /// start.
    fn button_at(pin: Size, scale_percent: u32) -> Option<Rect> {
        pin_close_button(pin, scale_percent, pin_small(pin, scale_percent, false))
    }

    /// The badge and button become small under 90 x 60 DIP and large again only 8 DIP past
    /// it, so a zoom at the threshold does not flip them.
    #[test]
    fn the_small_badge_and_button_hold_across_the_threshold() {
        let at = |w: u32, h: u32, was: bool| pin_small(Size { w, h }, 100, was);
        assert!(!at(90, 60, false));
        assert!(at(89, 300, false));
        assert!(at(300, 59, false));
        // Small: stays small until 98 x 68.
        assert!(at(90, 60, true));
        assert!(at(97, 300, true));
        assert!(at(300, 67, true));
        assert!(!at(98, 68, true));
        // At 150 %, in pixels.
        assert!(pin_small(Size { w: 140, h: 300 }, 150, true));
        assert!(!pin_small(Size { w: 147, h: 102 }, 150, true));
    }

    /// The badge is never under 60 %, see-through or click-through; a click-through pin's
    /// badge is dimmed by its colour, solid, its glyph at full strength.
    #[test]
    fn the_badge_never_shows_under_60_percent() {
        for opacity in [0.2, 0.4, 0.6, 0.8, 1.0] {
            for through in [false, true] {
                let o = badge_opacity(opacity, through);
                assert!(o >= 0.6 - 1e-6, "{opacity} {through}: {o}");
            }
        }
        assert_eq!(badge_opacity(1.0, true), 1.0);
        let accent = [0xd4, 0x78, 0x00, 0xff];
        let (fill, ink) = through_colours(accent);
        assert_eq!(fill[3], 0xff, "solid");
        let spread = |c: [u8; 4]| c[..3].iter().max().unwrap() - c[..3].iter().min().unwrap();
        let light = |c: [u8; 4]| c[..3].iter().map(|&v| u32::from(v)).sum::<u32>();
        assert!(spread(fill) < spread(accent), "less colour: {fill:?}");
        assert!(light(fill) < light(accent), "darker: {fill:?}");
        assert_eq!(ink[3], 0xff, "glyph at full strength");
        assert_eq!(ink, text_on_accent(fill));
    }

    #[test]
    fn the_close_button_sits_in_the_top_right_corner_smaller_on_a_small_pin() {
        let big = button_at(Size { w: 400, h: 300 }, 100).unwrap();
        assert_eq!(
            big,
            Rect {
                left: 366,
                top: 6,
                right: 394,
                bottom: 34
            }
        );
        let small = button_at(Size { w: 80, h: 300 }, 100).unwrap();
        assert_eq!(
            small,
            Rect {
                left: 55,
                top: 3,
                right: 77,
                bottom: 25
            }
        );
        let scaled = button_at(Size { w: 400, h: 300 }, 150).unwrap();
        assert_eq!((scaled.right, scaled.top, scaled.width()), (391, 9, 42));
        // A pin too small to hold it clear of the badge has none: 20 px, or too low.
        for (w, h, scale) in [(20, 20, 100), (30, 30, 100), (40, 26, 100), (50, 40, 150)] {
            assert_eq!(button_at(Size { w, h }, scale), None, "{w} x {h}");
        }
        let least = button_at(Size { w: 40, h: 30 }, 100).unwrap();
        assert!(least.left >= badge_clear(true, 100) + 2 && least.bottom + 3 <= 30);
        // The chrome's window has room for the label under the pin.
        assert!(pin_chrome_margin(100) >= 8 + 24);
    }

    /// A hint keeps its shadow inside the chrome's window: its room is the window less the
    /// shadow's reach, within the monitor; at the monitor's edge, the monitor's.
    #[test]
    fn a_hint_keeps_its_shadow_inside_the_chrome_window() {
        let window = Size { w: 270, h: 270 };
        let whole = Rect {
            left: 0,
            top: 0,
            right: 270,
            bottom: 270,
        };
        let room = hint_room(whole, window, 32);
        assert_eq!(
            room,
            Rect {
                left: 32,
                top: 32,
                right: 238,
                bottom: 238
            }
        );
        // A monitor's edge through the window: kept there.
        let monitor = Rect {
            left: -500,
            top: 0,
            right: 100,
            bottom: 900,
        };
        assert_eq!(hint_room(monitor, window, 32).right, 100);
        // Beside a 20 px pin at 100 %, the hint and its shadow fit in the window.
        let pin = Size { w: 20, h: 20 };
        let m = pin_chrome_margin(100);
        let window = Size {
            w: pin.w + 2 * m as u32,
            h: pin.h + 2 * m as u32,
        };
        let pad = dip_to_px(HINT_SHADOW_DIP, 100);
        let room = hint_room(whole_of(window), window, pad);
        let pointer = Point {
            x: m + 19,
            y: m + 19,
        };
        let t = hint_beside(PIN_HINT, 120.0, pointer, room, 100);
        assert!(
            t.rect.left - pad >= 0 && t.rect.right + pad <= window.w as i32,
            "{t:?}"
        );
        assert!(
            t.rect.top - pad >= 0 && t.rect.bottom + pad <= window.h as i32,
            "{t:?}"
        );
    }

    fn whole_of(size: Size) -> Rect {
        Rect {
            left: 0,
            top: 0,
            right: size.w as i32,
            bottom: size.h as i32,
        }
    }

    /// The label goes under the pin, inside its bottom edge near the monitor's bottom, above
    /// a pin too low for that, and never past the monitor's sides.
    #[test]
    fn the_label_stays_on_the_pins_monitor() {
        let m = pin_chrome_margin(100);
        let label = Size { w: 108, h: 30 };
        let pin = Size { w: 400, h: 300 };
        let far = Rect {
            left: -10_000,
            top: -10_000,
            right: 10_000,
            bottom: 10_000,
        };
        // Under the pin, centred: 8 px down, less the shadow's 3.
        let at = label_at(pin, Around::margin(pin, m), label, far, (100, false));
        assert_eq!(
            at,
            Point {
                x: m + 200 - 54,
                y: m + 300 + 8 - 3
            }
        );
        // The monitor ends 10 px under the pin: inside its bottom edge.
        let low = Rect {
            bottom: m + 310,
            ..far
        };
        let at = label_at(pin, Around::margin(pin, m), label, low, (100, false));
        assert_eq!(at.y, m + 300 - 8 - 24 - 3);
        // A 20 px pin there: above it and its badge.
        let tiny = Size { w: 20, h: 20 };
        let low = Rect {
            bottom: m + 30,
            ..far
        };
        let at = label_at(tiny, Around::margin(tiny, m), label, low, (100, true));
        let badge = pin_badge(100, true);
        assert!(
            at.y + 3 + 24 <= m + badge.top - 8,
            "{at:?} over the badge {badge:?}"
        );
        // At the monitor's left edge (the pin's left edge on it): not past it.
        let edge = Rect { left: m, ..far };
        assert_eq!(
            label_at(tiny, Around::margin(tiny, m), label, edge, (100, true)).x,
            m
        );
        let edge = Rect {
            right: m + 20,
            ..far
        };
        assert_eq!(
            label_at(tiny, Around::margin(tiny, m), label, edge, (100, true)).x,
            m + 20 - 108
        );
    }

    /// Round a pin larger than its monitor the chrome's window is only the monitor's part:
    /// the label is placed from the pin's real top-left pixel, far outside the window, and
    /// stays on the monitor: under the pin's middle where that is on it, the gap above the
    /// monitor's bottom.
    #[test]
    fn the_label_of_a_pin_larger_than_its_monitor_stays_on_it() {
        let label = Size { w: 108, h: 30 };
        // A 9520 x 5600 pin whose top-left pixel is at (-3571, -2357) on a 1920 x 1080
        // monitor, its chrome's window the monitor: (3571, 2357) .. in the pin's pixels.
        let pin = Size { w: 9520, h: 5600 };
        let window = Rect {
            left: 3571,
            top: 2357,
            right: 3571 + 1920,
            bottom: 2357 + 1080,
        };
        let around = Around::of(window);
        assert_eq!(around.origin, Point { x: -3571, y: -2357 });
        let monitor = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let at = label_at(pin, around, label, monitor, (100, false));
        // Across: centred under the pin's middle, which is on the monitor.
        assert_eq!(at.x, -3571 + 9520 / 2 - 108 / 2);
        // A pin whose middle is past the monitor's right side: held inside it.
        let right = Around::of(window.translate(-3000, 0));
        assert_eq!(
            label_at(pin, right, label, monitor, (100, false)).x,
            1920 - 108
        );
        // Down: the gap above the monitor's bottom, not inside the pin's far bottom edge.
        assert_eq!(at.y, 1080 - 8 - 24 - 3);
        // The usual window, the pin 40 px larger each side, is the margin's.
        let usual = Around::margin(Size { w: 400, h: 300 }, 40);
        assert_eq!(
            usual,
            Around::of(Rect {
                left: -40,
                top: -40,
                right: 440,
                bottom: 340
            })
        );
    }

    #[test]
    fn frame_placement_skips_repeats_and_retries_after_a_partial_update() {
        let placed = Cell::new(None);
        let layout = Placement {
            art: FrameArt::ring(PINNED_RING, 100),
            pin: Size { w: 400, h: 300 },
            clear: Some(12),
        };
        let apply = |layout: Placement| layout.apply(&placed, |_| Ok::<_, ()>(()));
        apply(layout).unwrap();
        assert!(layout.apply(&placed, |_| Err(())).is_ok());
        for changed in [
            Placement {
                pin: Size { w: 440, h: 330 },
                ..layout
            },
            Placement {
                clear: Some(9),
                ..layout
            },
            Placement {
                art: FrameArt::ring(PINNED_RING, 150),
                ..layout
            },
        ] {
            assert!(changed.apply(&placed, |_| Err(())).is_err());
            assert!(placed.get().is_none());
            apply(layout).unwrap();
        }
    }

    /// The frame's parts cover the frame round any pin once each: along each axis they
    /// meet end to end from `reach` before the pin to `reach` past it, the edge and shadow
    /// unstretched at the corners and the middle stretched only on a pin long enough.
    #[test]
    fn the_frame_slices_tile_round_pins_of_any_size() {
        for (scale, art) in [100, 150, 200].into_iter().flat_map(|scale| {
            [
                FrameArt::shadow(&REST_SHADOW, scale),
                FrameArt::shadow(&UP_SHADOW, scale),
                FrameArt::ring(PINNED_RING, scale),
                FrameArt::ring(LIFT_RING, scale),
                FrameArt::glow(scale),
            ]
            .map(|art| (scale, art))
        }) {
            assert!(
                art.reach <= pin_chrome_margin(scale),
                "the art fits its window"
            );
            for len in [1, 7, art.inner * 2, art.side(), art.side() + 1, 400] {
                let spans: Vec<(f32, f32)> = frame_axis(art, len, (art.down, art.keep))
                    .iter()
                    .map(|&(a, b, scale, offset)| (a * scale + offset, b * scale + offset))
                    .filter(|(a, b)| b > a)
                    .collect();
                assert_eq!(spans[0].0, -art.reach as f32, "{scale}% {len}");
                assert_eq!(spans.last().unwrap().1, (len + art.reach) as f32);
                for pair in spans.windows(2) {
                    assert_eq!(pair[0].1, pair[1].0, "{scale}% {len}: {spans:?}");
                }
                let [first, middle, last] = frame_axis(art, len, (art.down, art.keep));
                assert_eq!((first.2, last.2), (1.0, 1.0));
                assert_eq!(middle.1 > middle.0, len > 2 * art.inner);
            }
        }
        let parts = frame_slices(FrameArt::shadow(&REST_SHADOW, 100), Size { w: 400, h: 300 });
        assert_eq!(parts.iter().filter(|p| p.stretched).count(), 4);
        assert_eq!(parts[0].scale, (1.0, 1.0));
    }

    /// Beside a pin shorter than the shadow's square, its top and bottom halves meet where
    /// the art's offset shadow agrees: the shadow runs on down the pin's side without a step
    /// (before, a lighter band above the middle met a darker one below it).
    #[test]
    fn a_short_pins_shadow_has_no_seam_at_its_middle() {
        for scale in [100, 150] {
            for layers in [REST_SHADOW, UP_SHADOW] {
                let art = FrameArt::shadow(&layers, scale);
                let px = painted(art.size(), |p| paint_shadow_art(p, art, layers, scale));
                // Down to where the contact layer leaves room (shorter pins keep a smaller
                // step: their halves cannot agree for both layers).
                let short = if layers == REST_SHADOW { 60.0 } else { 100.0 };
                for h in [dip_to_px(short, scale), 2 * art.inner - 1] {
                    let pin = Size {
                        w: 400,
                        h: h as u32,
                    };
                    // Down the shadow just left of the pin.
                    let x = -dip_to_px(2.0, scale);
                    let alpha = |y: i32| -> i32 {
                        frame_slices(art, pin)
                            .iter()
                            .find_map(|s| {
                                let (ax, ay) = (
                                    (x as f32 - s.offset.0) / s.scale.0,
                                    (y as f32 - s.offset.1) / s.scale.1,
                                );
                                let inside = ax >= s.clip.left
                                    && ax < s.clip.right
                                    && ay >= s.clip.top
                                    && ay < s.clip.bottom;
                                inside.then(|| i32::from(px(ax as i32, ay as i32)[3]))
                            })
                            .unwrap_or(0)
                    };
                    let worst = (-art.reach..h + art.reach - 1)
                        .map(|y| (alpha(y + 1) - alpha(y)).abs())
                        .max()
                        .unwrap_or(0);
                    // The contact layer's own fall at the pin's corner is up to about 5.
                    assert!(worst <= 6, "{scale}% h {h}: a step of {worst}");
                }
            }
        }
    }

    #[test]
    fn fades_follow_the_motion_table() {
        let d = decelerate_curve(0.083);
        assert_eq!(d.at(0.0), 0.0);
        assert!(d.at(0.02) > 0.6, "decelerate is mostly there early");
        assert_eq!(d.at(0.083), 1.0);
        // The label: shown at once, held 800 ms, gone 167 ms later, evenly.
        let l = label_curve(true);
        assert_eq!((l.at(0.0), l.at(0.5), l.at(0.79)), (1.0, 1.0, 1.0));
        assert!((l.at(0.8 + 0.0835) - 0.5).abs() < 0.01);
        assert_eq!(l.at(2.0), 0.0);
        // Animations off: at once, gone at once after the hold.
        let off = label_curve(false);
        assert_eq!((off.at(0.0), off.at(0.79), off.at(0.81)), (1.0, 1.0, 0.0));
        // The entrance on the motion table's normal; the badge lands a beat later.
        assert_eq!(LIFT_MS, 250);
        let landing = delayed(open_curve(0.25).lerp(BADGE_FROM, 1.0), 0.083);
        assert_eq!(
            (landing.at(0.0), landing.at(0.08)),
            (BADGE_FROM, BADGE_FROM)
        );
        assert!(landing.at(0.2) < BADGE_FROM && landing.at(0.2) > 1.0);
        assert_eq!(landing.at(0.333), 1.0);
        // The hint fades evenly.
        assert!((linear_curve(0.167).at(0.0835) - 0.5).abs() < 0.01);
    }
    /// `side` pixels a side painted by `paint`, read back: a pixel by its coordinates.
    fn painted(side: i32, paint: impl FnOnce(&mut Painter<'_>)) -> impl Fn(i32, i32) -> [u8; 4] {
        let renderer = crate::Renderer::new(crate::Backend::Software).unwrap();
        let side = side as u32;
        let mut target = renderer.offscreen(Size { w: side, h: side }).unwrap();
        let mut p = target.begin().unwrap();
        p.clear([0, 0, 0, 0]);
        paint(&mut p);
        p.finish().unwrap();
        let picture = target.read_back().unwrap();
        move |x: i32, y: i32| {
            let i = ((y as u32 * side + x as u32) * 4) as usize;
            [
                picture.bgra[i],
                picture.bgra[i + 1],
                picture.bgra[i + 2],
                picture.bgra[i + 3],
            ]
        }
    }

    const ACCENT: [u8; 4] = [0xd4, 0x78, 0x00, 0xff];

    #[test]
    fn fresh_pins_reuse_shadows_after_an_idle_trim() {
        let renderer = Renderer::new(crate::Backend::Software).unwrap();
        let device = std::rc::Rc::downgrade(&renderer.dev());
        let paint = || {
            let mut work = 0;
            let mut pieces = Vec::new();
            let mut piece = |side: i32, draw: &dyn Fn(&mut Painter<'_>)| {
                let side = side as u32;
                let mut t = renderer.offscreen(Size { w: side, h: side }).unwrap();
                let mut p = t.begin().unwrap();
                p.clear([0; 4]);
                work += crate::allocations::during(|| draw(&mut p));
                p.finish().unwrap();
                pieces.push(t.read_back().unwrap());
            };
            for layers in [REST_SHADOW, UP_SHADOW] {
                let art = FrameArt::shadow(&layers, 125);
                piece(art.size(), &|p| paint_shadow_art(p, art, layers, 125));
            }
            let art = FrameArt::glow(125);
            piece(art.size(), &|p| paint_glow_art(p, art, ACCENT, 125));
            (pieces, work)
        };
        let (first, _) = paint();
        renderer.trim_idle(0, true);
        let (second, work) = paint();
        assert_eq!(second, first);
        assert_eq!(work, 0, "rebuilt the shadows for a new pin");
        drop(renderer);
        assert!(device.upgrade().is_none(), "shadow cache held the device");
    }

    /// The pinned ring's art: a crisp accent border just outside the picture with round
    /// outer corners, nothing over the picture, and no glow at rest; its glow (hover, focus,
    /// drag) is its own art, the accent's soft halo outside it.
    #[test]
    fn the_pinned_ring_is_a_crisp_accent_border_with_round_outer_corners() {
        for scale in [100, 150] {
            let art = FrameArt::ring(PINNED_RING, scale);
            let px = painted(art.size(), |p| {
                paint_ring_art(p, art, PINNED_RING, ACCENT, scale);
            });
            // Along the middle of the top edge (the column the pin's long edges stretch).
            let x = art.reach + art.inner;
            let t = border_px(PINNED_RING, scale);
            assert_eq!(t, dip_to_px(2.0, scale), "{scale}%");
            for y in art.reach - t..art.reach {
                assert_eq!(px(x, y), ACCENT, "{scale}% border at y {y}");
            }
            assert_eq!(px(x, art.reach)[3], 0, "{scale}%: nothing over the picture");
            assert_eq!(px(x, art.reach - t - 1)[3], 0, "{scale}%: no resting glow");
            // The outer corner is round; the inner one square, at the picture's corner.
            let corner = art.reach - t;
            assert!(
                px(corner, corner)[3] < 0x80,
                "{scale}% corner {:?}",
                px(corner, corner)
            );
            assert_eq!(
                px(art.reach, art.reach - 1),
                ACCENT,
                "{scale}% inner corner"
            );

            let art = FrameArt::glow(scale);
            let px = painted(art.size(), |p| paint_glow_art(p, art, ACCENT, scale));
            let x = art.reach + art.inner;
            let next = px(x, art.reach - t - 1);
            assert!((20..=110).contains(&next[3]), "{scale}% glow {next:?}");
            assert!(
                next[0] > next[1] && next[1] > next[2],
                "{scale}% hue {next:?}"
            );
            assert!(
                px(x, 0)[3] < 8,
                "{scale}% glow reaches too far: {:?}",
                px(x, 0)
            );
            assert_eq!(
                px(x, art.reach + 1)[3],
                0,
                "{scale}%: no glow over the picture"
            );
        }
        // The window has room for the ring's lift and the badge.
        for scale in [100, 150, 200] {
            assert!(FrameArt::ring(LIFT_RING, scale).reach <= pin_chrome_margin(scale));
            assert!(-badge_at(false, scale) <= pin_chrome_margin(scale));
        }
    }

    /// The pin badge: an accent circle 22 DIP across (16 on a small pin) with the glyph in
    /// the colour on the accent, a dark hairline and a soft shadow round it; in High
    /// Contrast the circle and glyph alone.
    #[test]
    fn the_pin_badge_is_an_accent_circle_with_the_pin_glyph() {
        // Windows' default blue, AccentDark1 (the light theme's accent): white on it.
        let accent = [0x9e, 0x5a, 0x00, 0xff];
        let ink = text_on_accent(accent);
        assert_eq!(ink, [0xff, 0xff, 0xff, 0xff], "white on a dark accent");
        assert_eq!(text_on_accent(ACCENT), [0x00, 0x00, 0x00, 0xff]);
        for (scale, small, depth) in [
            (100, false, true),
            (150, false, true),
            (100, true, true),
            (150, false, false),
        ] {
            let side = badge_side(small, scale);
            let px = painted(side, |p| {
                paint_badge_art(p, side, (small, false), (accent, ink), depth, scale);
            });
            let diameter = if small { 16.0 } else { 22.0 };
            let r = (diameter / 2.0 * scale as f32 / 100.0) as i32;
            let c = badge_centre_in_art(small, scale) as i32;
            let what = format!("{scale}% small {small} depth {depth}");
            // Inside the circle, clear of the glyph: the accent.
            assert_eq!(px(c, c - r + 2), accent, "{what}");
            assert_eq!(px(c - r + 2, c), accent, "{what}");
            // The glyph: pixels of the ink in the middle.
            let g = dip_to_px(4.0, scale);
            let inked = (c - g..c + g)
                .flat_map(|y| (c - g..c + g).map(move |x| (x, y)))
                .filter(|&(x, y)| px(x, y)[1] > 0xc0)
                .count();
            assert!(inked > 4, "{what}: glyph {inked}");
            // Just outside the circle (to its left, clear of the ring's arms): the hairline
            // and shadow, or nothing in High Contrast. The first pixel wholly outside it.
            let rim = (diameter / 2.0 * scale as f32 / 100.0).ceil() as i32;
            let out = px(c - rim - 1, c);
            if depth {
                assert!(out[3] >= 0x4d, "{what}: edge {out:?}");
            } else {
                assert_eq!(out[3], 0, "{what}: no edge");
            }
            assert_eq!(px(0, 0)[3], 0, "{what}: the art's corner");
        }
    }

    /// At 150 % (the user's 4K monitor), the badge is a solid pin centred in its circle,
    /// on the ring's middle line.
    #[test]
    fn the_badge_at_150_is_a_solid_centred_pin_on_the_rings_middle_line() {
        let scale = 150;
        let accent = [0x9e, 0x5a, 0x00, 0xff];
        let ink = text_on_accent(accent);
        let side = badge_side(false, scale);
        let px = painted(side, |p| {
            paint_badge_art(p, side, (false, false), (accent, ink), true, scale);
        });
        let c = badge_centre_in_art(false, scale);
        // The ink's middle within a pixel of the circle's centre.
        let (mut sx, mut sy, mut n) = (0.0, 0.0, 0.0);
        let mut solid = false;
        for y in 1..side - 1 {
            for x in 1..side - 1 {
                let w =
                    f32::from(px(x, y)[1].saturating_sub(accent[1])) / f32::from(0xff - accent[1]);
                sx += w * (x as f32 + 0.5);
                sy += w * (y as f32 + 0.5);
                n += w;
                // A 3 x 3 block of full ink: a filled head, not a pixel-thin outline.
                solid |= (-1..=1).all(|dy| (-1..=1).all(|dx| px(x + dx, y + dy) == ink));
            }
        }
        assert!(solid, "the pin's head is solid");
        assert!(
            (sx / n - c).abs() < 1.0 && (sy / n - c).abs() < 1.0,
            "glyph centred: ({}, {}) about {c}",
            sx / n,
            sy / n
        );
        // The circle's centre on the ring's middle line, a whole art placed on whole pixels.
        let border = border_px(PINNED_RING, scale);
        assert_eq!(badge_centre(scale), -(border as f32) / 2.0);
        assert_eq!(badge_at(false, scale) as f32 + c, badge_centre(scale));
    }

    /// The badge's depth (hairline, shadow) and face (circle, glyph) are two arts: the depth
    /// lies under the ring and has nothing inside the circle; the face nothing outside it.
    /// So a badge that is not opaque (landing, click-through, a see-through pin) shows
    /// neither a dark disc nor the ring through it, and the depth never needs clearing off
    /// the ring's arms (which scaled with the badge as it landed).
    #[test]
    fn the_badge_depth_lies_outside_its_circle_and_the_face_inside() {
        let accent = [0x9e, 0x5a, 0x00, 0xff];
        for (scale, small) in [(100, false), (150, false), (125, true), (175, false)] {
            let side = badge_side(small, scale);
            let depth = painted(side, |p| paint_badge_depth(p, side, small, scale));
            let face = painted(side, |p| {
                paint_badge_face(p, (small, false), (accent, [0xff; 4]), scale);
            });
            let (centre, r) = badge_circle(small, scale);
            let what = format!("{scale}% small {small}");
            let (cx, cy) = (centre.x as i32, centre.y as i32);
            let inside = (r - 2.0) as i32;
            for (x, y) in [
                (cx, cy),
                (cx - inside, cy),
                (cx, cy + inside),
                (cx + inside, cy),
            ] {
                assert_eq!(depth(x, y)[3], 0, "{what}: depth inside at {x}, {y}");
            }
            let rim = r.ceil() as i32 + 1;
            assert!(
                depth(cx, cy + rim)[3] > 0x20,
                "{what}: hairline and shadow below"
            );
            assert!(depth(cx - rim, cy)[3] > 0x20, "{what}: hairline beside");
            assert_eq!(face(cx - rim, cy)[3], 0, "{what}: face outside");
            assert_eq!(face(cx, cy + rim)[3], 0, "{what}: face outside");
        }
    }

    /// The click-through glyph (TouchPointer) sits centred in the badge's circle at every
    /// scale: its box within a pixel of the centre, and its ink (heavier low down, the
    /// hand) no more than a little under it. Centred as text, it sat 1 to 2 pixels low.
    #[test]
    fn the_click_through_glyph_is_centred_in_the_badge() {
        let accent = [0xb8, 0x5f, 0x00, 0xff];
        for scale in [100, 125, 150, 175, 200] {
            for small in [false, true] {
                let side = badge_side(small, scale);
                let px = painted(side, |p| {
                    paint_badge_face(p, (small, true), (accent, [0xff; 4]), scale);
                });
                let (c, _) = badge_circle(small, scale);
                let (mut y0, mut y1, mut sum, mut n) = (side, 0, 0.0, 0.0);
                for y in 0..side {
                    for x in 0..side {
                        let ink = (f32::from(px(x, y)[1]) - f32::from(accent[1]))
                            / f32::from(0xff - accent[1]);
                        if ink > 0.5 {
                            (y0, y1) = (y0.min(y), y1.max(y + 1));
                        }
                        sum += ink.max(0.0) * (y as f32 + 0.5);
                        n += ink.max(0.0);
                    }
                }
                let what = format!("{scale}% small {small}");
                let mid = (y0 + y1) as f32 / 2.0;
                assert!(
                    (mid - c.y).abs() <= 1.0,
                    "{what}: box about {mid}, circle {c:?}"
                );
                let ink = sum / n;
                assert!(
                    (-0.5..=1.25).contains(&(ink - c.y)),
                    "{what}: ink about {ink}, circle {c:?}"
                );
            }
        }
    }

    /// The ring is cleared under the badge: its top arm starts, and its left arm begins,
    /// where they leave the badge's circle; the rest of the ring is untouched.
    #[test]
    fn the_ring_is_cleared_under_the_badge() {
        for scale in [100, 125, 150, 175, 200] {
            for (pin, small) in [
                (Size { w: 400, h: 300 }, false),
                (Size { w: 60, h: 40 }, true),
                (Size { w: 20, h: 20 }, true),
            ] {
                let art = FrameArt::ring(PINNED_RING, scale);
                let px = painted(art.size(), |p| {
                    paint_ring_art(p, art, PINNED_RING, ACCENT, scale);
                });
                let clear = badge_clear(small, scale);
                let slices = clear_of_badge(frame_slices(art, pin), clear);
                let covered = |x: i32, y: i32| -> bool {
                    slices.iter().any(|s| {
                        let (ax, ay) = (
                            (x as f32 + 0.5 - s.offset.0) / s.scale.0,
                            (y as f32 + 0.5 - s.offset.1) / s.scale.1,
                        );
                        ax >= s.clip.left
                            && ax < s.clip.right
                            && ay >= s.clip.top
                            && ay < s.clip.bottom
                            && px(ax as i32, ay as i32)[3] > 0
                    })
                };
                let what = format!("{scale}% {pin:?}");
                let arm = -1;
                let (w, h) = (pin.w as i32, pin.h as i32);
                // Under the badge: no ring.
                for t in -border_px(PINNED_RING, scale)..clear {
                    assert!(!covered(t, arm), "{what}: top arm at {t}");
                    assert!(!covered(arm, t), "{what}: left arm at {t}");
                }
                // From where it leaves the circle, the ring as before, all round.
                for t in clear..w {
                    assert!(covered(t, arm), "{what}: top arm at {t}");
                    assert!(covered(t, h), "{what}: bottom arm at {t}");
                }
                for t in clear..h {
                    assert!(covered(arm, t), "{what}: left arm at {t}");
                    assert!(covered(w, t), "{what}: right arm at {t}");
                }
                assert!(
                    covered(-1, h) && covered(w, -1) && covered(w, h),
                    "{what}: corners"
                );
                // Where the arm leaves it, the circle still covers the pixel before.
                let (centre, r) = (badge_centre(scale), {
                    let (d, _) = if small { SMALL_BADGE_DIP } else { BADGE_DIP };
                    d / 2.0 * scale as f32 / 100.0
                });
                assert!(
                    clear as f32 <= centre + r && clear as f32 > centre + r - 1.5,
                    "{what}"
                );
            }
        }
    }
}
