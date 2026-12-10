//! A pin's chrome (pin to screen, look A "Quiet"): always, the frame the editor's picture
//! has (a 1 DIP edge and a soft shadow) and round it the pinned ring, a 2 DIP border in
//! Windows' accent with a soft accent glow outside it (80 % at rest, full while the pin is
//! hovered or has the keyboard focus; High Contrast's highlight colour, without a glow,
//! there); on hover, a small close button in its top-right corner; while the wheel zooms or
//! fades it, a label under it ("150%", "Opacity 60%"). A new pin's ring starts wider and
//! brighter and settles over [`LIFT_MS`] ([`PinChrome::pinned`]).
//!
//! The chrome lives in a window of its own, left out of captures, that follows the pin
//! `margin` pixels larger each side ([`pin_chrome_margin`]). Its visuals are on the pin's
//! own DirectComposition device ([`PinLayer`]), so a zoom and the ring that follows it
//! show in the same commit. Every fade is played by the compositor: the ring brightens and
//! settles, the button comes and goes, its hover and press blend, the label holds and goes,
//! with no frame painted and no timer. Only the label's text is painted again when it
//! changes.
//!
//! The frame, the ring and the ring's lift are nine-slices: the art round a small square
//! painted once per scale (and accent), shown by eight visuals that clip and stretch it
//! round the pin ([`frame_slices`]), so a zoom only moves them. The button's three looks
//! (rest, hover, pressed) are small surfaces painted once per scale. The pin's layer gives
//! the frame, ring and lift their close and entrance, and their opacity: the frame's the
//! picture's, the ring's never under [`crate::pin_layer::RING_FLOOR`], so a see-through pin
//! still shows it is pinned ([`PinLayer::set_frame`]).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::time::Instant;

use snip_geometry::design::motion;
use snip_geometry::{Rect, RectF, Size, dip_to_px};
use snip_win::WinError;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::D2D1_BRUSH_PROPERTIES;
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, IDCompositionDevice,
    IDCompositionEffectGroup, IDCompositionSurface, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};

use crate::controls::paint::{
    ShadowDip, glyph, label_rect, paint_label, paint_label_panel, shadow_layers,
};
use crate::controls::paint_picture_edge;
use crate::easing::{CubicCurve, CubicPiece, accelerate_curve, decelerate};
use crate::painter::{Backdrop, ICON_FONT, Painter, TextAlign, TextStyle};
use crate::pin_layer::{PinLayer, compositor_animation};
use crate::renderer::{Renderer, SurfaceLayer, win};

/// The close button's side and its inset from the picture's top-right corner, in DIPs; on a
/// small pin ([`SMALL_DIP`]) the smaller pair.
const BUTTON_DIP: (f32, f32) = (28.0, 6.0);
const SMALL_BUTTON_DIP: (f32, f32) = (22.0, 3.0);
/// A pin narrower or lower than this (DIPs) takes the small button.
const SMALL_DIP: (f32, f32) = (90.0, 60.0);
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

/// The pin's shadow at rest, the board's `box-shadow: 0 8px 16px rgb(0 0 0 / 0.34)`: down,
/// blur standard deviation (half the CSS blur), colour.
const FRAME_SHADOW: ShadowDip = (8.0, 8.0, [0x00, 0x00, 0x00, 0x57]);

/// An accent ring round the pin, outside the picture: its border's width and its glow's
/// blur (standard deviation, half the CSS blur) in DIPs, and the glow's alpha. The glow is
/// the border's soft shadow, unmoved, only outside it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Ring {
    pub(crate) border_dip: f32,
    pub(crate) glow_dip: f32,
    pub(crate) glow_alpha: f32,
}

/// The pinned ring, always shown: 2 DIP and a glow of about 6 DIP. Shown at
/// [`RING_REST`] (border 80 %, glow about 25 %), and whole (glow about 30 %) while the pin
/// is hovered or focused.
pub(crate) const PINNED_RING: Ring = Ring {
    border_dip: 2.0,
    glow_dip: 3.0,
    glow_alpha: 0.6,
};

/// The ring's lift as a pin appears, over the pinned ring and fading out over [`LIFT_MS`]
/// on decelerate: a wider border and a glow of about 12 DIP at 50 %.
pub(crate) const LIFT_RING: Ring = Ring {
    border_dip: 4.0,
    glow_dip: 6.0,
    glow_alpha: 1.0,
};

/// The pinned ring's opacity at rest (hovered or focused: 1).
const RING_REST: f32 = 0.8;

/// How long a new pin's ring takes to settle from its lift.
pub const LIFT_MS: u64 = 400;

/// How far the chrome's window reaches past the pin each side, in pixels at
/// `scale_percent`: room for the ring and its lift, the label under the pin and the shadow.
pub fn pin_chrome_margin(scale_percent: u32) -> i32 {
    let label = dip_to_px(LABEL_GAP_DIP + LABEL_HEIGHT_DIP + 2.0, scale_percent) + LABEL_SHADOW_PX;
    label
        .max(FrameArt::at(scale_percent).reach)
        .max(FrameArt::ring(PINNED_RING, scale_percent).reach)
        .max(FrameArt::ring(LIFT_RING, scale_percent).reach)
}

/// A ring's border width in pixels at `scale_percent`, at least one.
fn border_px(ring: Ring, scale_percent: u32) -> i32 {
    dip_to_px(ring.border_dip, scale_percent).max(1)
}

/// The frame's picture, painted once per scale: a square `2 * inner + 1` pixels a side, its
/// top-left `reach` pixels in, with its edge and shadow round it. Within `inner` pixels of
/// an edge the shadow along that edge is as it is along a long one: the middle row and
/// column can be stretched to any length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameArt {
    /// Room past the square each side: the shadow's reach, down included.
    pub(crate) reach: i32,
    /// Half the square, less its middle pixel.
    pub(crate) inner: i32,
}

impl FrameArt {
    /// The frame's (edge and shadow) at `scale_percent`.
    pub(crate) fn at(scale_percent: u32) -> FrameArt {
        let (dy, sigma, _) = FRAME_SHADOW;
        FrameArt::of(0, sigma, dy, scale_percent)
    }

    /// `ring`'s at `scale_percent`: its border, then its glow.
    pub(crate) fn ring(ring: Ring, scale_percent: u32) -> FrameArt {
        FrameArt::of(
            border_px(ring, scale_percent),
            ring.glow_dip,
            0.0,
            scale_percent,
        )
    }

    /// For what reaches `out` pixels past the square, then a blur of `sigma` DIPs moved
    /// `dy` DIPs down.
    fn of(out: i32, sigma: f32, dy: f32, scale_percent: u32) -> FrameArt {
        let s = scale_percent as f32 / 100.0;
        let inner = (3.0 * sigma * s).ceil().max(1.0) as i32;
        FrameArt {
            reach: out + inner + (dy * s).ceil() as i32 + 1,
            inner,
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
/// (`[from, to)`, scale, offset). The first ends and the last starts at the pin's middle when
/// the pin is shorter than the square, so they never overlap; the middle one is empty then.
fn frame_axis(art: FrameArt, len: i32) -> [(f32, f32, f32, f32); 3] {
    let (reach, inner) = (art.reach, art.inner);
    let square_end = reach + art.side();
    let mid = reach + inner;
    let half = len / 2;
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
    let xs = frame_axis(art, pin.w as i32);
    let ys = frame_axis(art, pin.h as i32);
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
/// `accent` (premultiplied BGRA) round the square and, with `glow`, its glow in the same
/// colour outside the border, only there, as CSS draws a box shadow. Inside the square,
/// where the picture shows, nothing.
pub(crate) fn paint_ring_art(
    p: &mut Painter<'_>,
    art: FrameArt,
    ring: Ring,
    accent: [u8; 4],
    glow: bool,
    scale_percent: u32,
) {
    let square = art.square();
    let outer = square.grow(border_px(ring, scale_percent) as f32);
    if glow && ring.glow_alpha > 0.0 {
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
            (ring.glow_alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
        ];
        let layers = shadow_layers([(0.0, ring.glow_dip, colour)], scale_percent);
        // Kept only while painting: the glow is made once per scale and accent.
        let backdrop = Backdrop::new(0.0);
        for band in bands_outside(outer, art.size() as f32) {
            p.clip(band, |p| {
                p.soft_shadow(&backdrop, outer, 0.0, &layers, 1.0);
            });
        }
    }
    p.fill_around(outer, square, accent);
}

/// Where the close button of a pin `pin` pixels in size is, in the pin window's pixels, at
/// `scale_percent`: its top-right corner, smaller on a small pin.
pub fn pin_close_button(pin: Size, scale_percent: u32) -> Rect {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let (side, inset) = button_dip(pin, scale_percent);
    let (side, inset) = (px(side), px(inset));
    let right = pin.w as i32 - inset;
    Rect {
        left: right - side,
        top: inset,
        right,
        bottom: inset + side,
    }
}

fn is_small(pin: Size, scale_percent: u32) -> bool {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    (pin.w as i32) < px(SMALL_DIP.0) || (pin.h as i32) < px(SMALL_DIP.1)
}

fn button_dip(pin: Size, scale_percent: u32) -> (f32, f32) {
    if is_small(pin, scale_percent) {
        SMALL_BUTTON_DIP
    } else {
        BUTTON_DIP
    }
}

/// How a fade eases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ease {
    /// Fluent's decelerate: what enters.
    In,
    /// Fluent's accelerate: what leaves.
    Out,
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
        if !animate || (from - to).abs() < 1e-3 {
            return self.set_now(to);
        }
        let seconds = ms as f64 / 1000.0 * f64::from((to - from).abs());
        let unit = match ease {
            Ease::In => decelerate_curve(seconds),
            Ease::Out => accelerate_curve(seconds),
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

/// The label's life from `from` (its opacity now): up to 1 evenly over its share of
/// [`motion::FAST_MS`], held [`LABEL_HOLD_MS`], then down to 0 evenly over
/// [`motion::FAST_MS`]; with `animate` off, shown at once and gone at once after the hold.
fn label_curve(from: f32, animate: bool) -> CubicCurve {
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
    let rise = fast * f64::from(1.0 - from.clamp(0.0, 1.0));
    let mut pieces = Vec::new();
    if rise > 0.0 {
        pieces.push(piece(0.0, from, ((1.0 - from) as f64 / rise) as f32));
    }
    pieces.push(piece(rise, 1.0, 0.0));
    pieces.push(piece(rise + hold, 1.0, (-1.0 / fast) as f32));
    CubicCurve {
        pieces,
        duration: rise + hold + fast,
        end: 0.0,
    }
}

/// The looks the chrome paints with: Windows' theme and accent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChromeLook {
    /// Windows' dark mode.
    pub dark: bool,
    /// The accent, for the ring (premultiplied BGRA, as the painter takes it): in High
    /// Contrast, its highlight colour.
    pub accent: [u8; 4],
    /// Windows' High Contrast is on: the ring is its border alone, always whole.
    pub high_contrast: bool,
    /// Windows' "Animation effects": off, everything happens at once.
    pub animate: bool,
}

impl ChromeLook {
    /// The pinned ring's opacity at rest.
    fn ring_rest(self) -> f32 {
        if self.high_contrast { 1.0 } else { RING_REST }
    }

    /// What the ring's art is painted for, with the scale.
    fn ring_key(self) -> RingKey {
        (self.accent, self.high_contrast)
    }
}

/// What the ring's and lift's art is painted for, besides the scale: the accent and
/// whether High Contrast is on.
type RingKey = ([u8; 4], bool);

/// A nine-slice: eight visuals that show one small picture round the pin, clipped and
/// stretched ([`frame_slices`]), and the art the picture was painted for.
struct Nine {
    parts: [IDCompositionVisual; 8],
    art: Cell<Option<FrameArt>>,
}

impl Nine {
    /// Eight new visuals, children of `parent`.
    fn new(
        device: &IDCompositionDevice,
        parent: &IDCompositionVisual,
    ) -> windows::core::Result<Nine> {
        let one = || -> windows::core::Result<IDCompositionVisual> {
            // SAFETY: plain calls on live objects of one device, on this thread.
            unsafe {
                let v = device.CreateVisual()?;
                parent.AddVisual(&v, true, None::<&IDCompositionVisual>)?;
                Ok(v)
            }
        };
        Ok(Nine {
            parts: [
                one()?,
                one()?,
                one()?,
                one()?,
                one()?,
                one()?,
                one()?,
                one()?,
            ],
            art: Cell::new(None),
        })
    }
}

/// The chrome of one pin. Changes show from the pin layer's next commit
/// ([`PinLayer::commit`]).
pub struct PinChrome {
    device: IDCompositionDevice,
    _target: IDCompositionTarget,
    /// The frame: a visual at the pin's top-left pixel, over the one the pin's layer fades,
    /// closes and grows ([`PinLayer::set_frame`]), over the edge and shadow, then the ring,
    /// then its lift.
    frame_origin: IDCompositionVisual,
    frame: Nine,
    /// The pinned ring under its opacity (rest, or whole when hovered or focused).
    ring_fade: Fade,
    ring: Nine,
    /// A new pin's lift over the ring, fading out as it settles.
    lift_fade: Fade,
    lift: Nine,
    /// The scale, accent and High Contrast the ring and lift were painted for.
    ring_painted: Cell<Option<(u32, RingKey)>>,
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
    /// The pin's size, the margin and the scale the chrome is laid out for, and whether the
    /// button is the small one.
    pin: Cell<Size>,
    margin: Cell<i32>,
    scale: Cell<u32>,
    small: Cell<bool>,
    /// The scale, look and button size the button was painted for.
    painted: Cell<Option<(u32, ChromeLook, bool)>>,
    /// The ring is whole (the pin is hovered or focused).
    lit: Cell<bool>,
    look: Cell<ChromeLook>,
}

impl Renderer {
    /// The chrome of `layer`'s pin in window `hwnd` (with `WS_EX_NOREDIRECTIONBITMAP`, left
    /// out of captures, following the pin [`pin_chrome_margin`] larger each side), on the
    /// pin's device, its button hidden: made with the pin's window, ahead of the pin. Its
    /// frame and ring show, and fade with the pin, from now on.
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
        let made = || -> windows::core::Result<_> {
            // SAFETY: plain calls on live objects of one device, on this thread.
            unsafe {
                let target = device.CreateTargetForHwnd(hwnd, true)?;
                let root = device.CreateVisual()?;
                let frame_origin = device.CreateVisual()?;
                let frame_root = device.CreateVisual()?;
                // Back to front in the frame: the edge and shadow, then the ring and its
                // lift, each group under the opacity the pin's layer gives it.
                let shadow_group = device.CreateVisual()?;
                let ring_group = device.CreateVisual()?;
                frame_root.AddVisual(&shadow_group, true, None::<&IDCompositionVisual>)?;
                frame_root.AddVisual(&ring_group, true, None::<&IDCompositionVisual>)?;
                let frame = Nine::new(&device, &shadow_group)?;
                let ring_root = device.CreateVisual()?;
                let lift_root = device.CreateVisual()?;
                ring_group.AddVisual(&ring_root, true, None::<&IDCompositionVisual>)?;
                ring_group.AddVisual(&lift_root, true, None::<&IDCompositionVisual>)?;
                let ring = Nine::new(&device, &ring_root)?;
                let lift = Nine::new(&device, &lift_root)?;
                frame_origin.AddVisual(&frame_root, true, None::<&IDCompositionVisual>)?;
                let button_root = device.CreateVisual()?;
                let looks = [
                    device.CreateVisual()?,
                    device.CreateVisual()?,
                    device.CreateVisual()?,
                ];
                let hot_root = device.CreateVisual()?;
                let pressed_root = device.CreateVisual()?;
                button_root.AddVisual(&looks[0], true, None::<&IDCompositionVisual>)?;
                hot_root.AddVisual(&looks[1], true, None::<&IDCompositionVisual>)?;
                pressed_root.AddVisual(&looks[2], true, None::<&IDCompositionVisual>)?;
                button_root.AddVisual(&hot_root, true, None::<&IDCompositionVisual>)?;
                button_root.AddVisual(&pressed_root, true, None::<&IDCompositionVisual>)?;
                let label = device.CreateVisual()?;
                // Back to front: the frame and ring, the button, the label.
                root.AddVisual(&frame_origin, true, None::<&IDCompositionVisual>)?;
                root.AddVisual(&button_root, true, None::<&IDCompositionVisual>)?;
                root.AddVisual(&label, true, None::<&IDCompositionVisual>)?;
                target.SetRoot(&root)?;
                Ok((
                    target,
                    frame_origin,
                    (frame_root, shadow_group, ring_group),
                    frame,
                    ring_root,
                    ring,
                    lift_root,
                    lift,
                    button_root,
                    hot_root,
                    pressed_root,
                    looks,
                    label,
                ))
            }
        };
        let (
            target,
            frame_origin,
            (frame_root, shadow_group, ring_group),
            frame,
            ring_root,
            ring,
            lift_root,
            lift,
            button_root,
            hot_root,
            pressed_root,
            looks,
            label,
        ) = made().map_err(win("render: pin chrome setup"))?;
        let chrome = PinChrome {
            ring_fade: Fade::new(&device, ring_root)?,
            lift_fade: Fade::new(&device, lift_root)?,
            button: Fade::new(&device, button_root)?,
            hot: Fade::new(&device, hot_root)?,
            pressed: Fade::new(&device, pressed_root)?,
            label: Fade::new(&device, label)?,
            device,
            _target: target,
            frame_origin,
            frame,
            ring,
            lift,
            ring_painted: Cell::new(None),
            looks,
            label_text: RefCell::new(String::new()),
            label_size: Cell::new(Size::default()),
            label_surface: RefCell::new(None),
            pin: Cell::new(Size::default()),
            margin: Cell::new(pin_chrome_margin(scale_percent)),
            scale: Cell::new(scale_percent),
            small: Cell::new(false),
            painted: Cell::new(None),
            lit: Cell::new(false),
            look: Cell::new(look),
        };
        chrome.paint_button(self)?;
        chrome
            .painted
            .set(Some((scale_percent, look, chrome.small.get())));
        chrome.paint_frame(self)?;
        chrome.paint_rings(self)?;
        chrome.ring_fade.set_now(look.ring_rest())?;
        chrome.place()?;
        layer.set_frame(&frame_root, &shadow_group, &ring_group)?;
        Ok(chrome)
    }
}

impl PinChrome {
    /// The margin its window takes each side of the pin, in pixels.
    pub fn margin(&self) -> i32 {
        self.margin.get()
    }

    /// Lays the chrome out for a pin of `pin` pixels; for its window at `scale_percent`
    /// and in `look`, painting again what they change. Call it as the pin is zoomed, before
    /// the pin layer's commit, so both show together.
    pub fn layout(
        &self,
        renderer: Option<&Renderer>,
        pin: Size,
        scale_percent: u32,
        look: ChromeLook,
    ) -> Result<(), WinError> {
        self.lay_out(renderer, pin, scale_percent, look, true)
    }

    /// As [`PinChrome::layout`], but paints only the frame and ring again: for a pin being
    /// made, whose button waits for its first hover.
    pub fn layout_frame(
        &self,
        renderer: &Renderer,
        pin: Size,
        scale_percent: u32,
        look: ChromeLook,
    ) -> Result<(), WinError> {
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
        if let Some(r) = renderer {
            if self.frame.art.get() != Some(FrameArt::at(scale_percent)) {
                self.paint_frame(r)?;
            }
            if self.ring_painted.get() != Some((scale_percent, look.ring_key())) {
                self.paint_rings(r)?;
            }
        }
        // The theme may have changed the ring's rest (High Contrast).
        if !self.lit.get() && (self.ring_fade.target.get() - look.ring_rest()).abs() > 1e-3 {
            self.ring_fade.set_now(look.ring_rest())?;
        }
        let key = (scale_percent, look, is_small(pin, scale_percent));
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
        self.place()
    }

    /// Shows the ring whole (`lit`: while the pin is hovered or has the focus) or at rest,
    /// and the close button (`button`: while the pin is hovered) or not, fading between.
    pub fn show(&self, lit: bool, button: bool) -> Result<(), WinError> {
        let look = self.look.get();
        let animate = look.animate;
        self.lit.set(lit);
        let (ring, ease, ms) = if lit {
            (1.0, Ease::In, motion::FASTER_MS)
        } else {
            (look.ring_rest(), Ease::Out, motion::FAST_MS)
        };
        // A fade's time is for a whole one (0 to 1): the ring's way from rest to whole takes
        // the full time.
        let span = (1.0 - look.ring_rest()).max(0.05);
        let ms = (ms as f32 / span).round() as u64;
        self.ring_fade.to(&self.device, ring, ms, ease, animate)?;
        let fade = |f: &Fade, on: bool| {
            if on {
                f.to(&self.device, 1.0, motion::FASTER_MS, Ease::In, animate)
            } else {
                f.to(&self.device, 0.0, motion::FAST_MS, Ease::Out, animate)
            }
        };
        fade(&self.button, button)?;
        if !button {
            self.hot.set_now(0.0)?;
            self.pressed.set_now(0.0)?;
        }
        Ok(())
    }

    /// The pin has just appeared: its ring at rest, and over it the lift (a wider, brighter
    /// border and glow) that settles into it over [`LIFT_MS`] on decelerate, played by the
    /// compositor from the next commit; with animations off, or without `lift` (a pin made
    /// again after a device loss), the ring at rest at once.
    pub fn pinned(&self, lift: bool) -> Result<(), WinError> {
        let look = self.look.get();
        self.lit.set(false);
        self.ring_fade.set_now(look.ring_rest())?;
        if !lift || !look.animate {
            return self.lift_fade.set_now(0.0);
        }
        let curve = decelerate_curve(LIFT_MS as f64 / 1000.0).lerp(1.0, 0.0);
        self.lift_fade.play(&self.device, curve)
    }

    /// The close button is under the pointer (`hot`) and held (`pressed`): its looks blend
    /// over [`motion::FASTER_MS`].
    pub fn button_state(&self, hot: bool, pressed: bool) -> Result<(), WinError> {
        let animate = self.look.get().animate;
        let target = |on: bool| if on { 1.0 } else { 0.0 };
        self.hot.to(
            &self.device,
            target(hot && !pressed),
            motion::FASTER_MS,
            Ease::In,
            animate,
        )?;
        self.pressed.to(
            &self.device,
            target(pressed),
            motion::FASTER_MS,
            Ease::In,
            animate,
        )
    }

    /// The button and label gone at once: the pin closes or is put away. The frame and
    /// ring stay, to fade with the pin ([`PinLayer::fade_out`]).
    pub fn hide_now(&self) -> Result<(), WinError> {
        for f in [&self.button, &self.hot, &self.pressed, &self.label] {
            f.set_now(0.0)?;
        }
        Ok(())
    }

    /// Shows `text` in the label under the pin (inside its bottom edge with `inside`, where
    /// there is no room under it), held a moment after the last call and then faded.
    pub fn label(&self, renderer: &Renderer, text: &str, inside: bool) -> Result<(), WinError> {
        if *self.label_text.borrow() != text {
            self.paint_label(renderer, text)?;
            self.label_text.replace(text.to_string());
        }
        self.place_label(inside)?;
        let curve = label_curve(self.label.now(), self.look.get().animate);
        self.label.play(&self.device, curve)
    }

    fn px(&self, dip: f32) -> i32 {
        dip_to_px(dip, self.scale.get())
    }

    /// Places the frame, the ring, its lift and the button for the pin's size now.
    fn place(&self) -> Result<(), WinError> {
        let pin = self.pin.get();
        let m = self.margin.get() as f32;
        let button = pin_close_button(pin, self.scale.get());
        let run = || -> windows::core::Result<()> {
            // SAFETY: plain values into a live visual of one device.
            unsafe {
                self.frame_origin.SetOffsetX2(m)?;
                self.frame_origin.SetOffsetY2(m)?;
            }
            for nine in [&self.frame, &self.ring, &self.lift] {
                let Some(art) = nine.art.get() else { continue };
                for (visual, part) in nine.parts.iter().zip(frame_slices(art, pin)) {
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
                    // SAFETY: plain values into a live visual of one device. The clip is in
                    // the visual's own pixels: its transform moves it with the content.
                    unsafe {
                        visual.SetClip2(&clip)?;
                        visual.SetTransform2(&matrix)?;
                    }
                }
            }
            for v in &self.looks {
                // SAFETY: plain values into a live visual of one device.
                unsafe {
                    v.SetOffsetX2(m + button.left as f32)?;
                    v.SetOffsetY2(m + button.top as f32)?;
                }
            }
            Ok(())
        };
        run().map_err(win("render: pin chrome layout"))
    }

    fn place_label(&self, inside: bool) -> Result<(), WinError> {
        let pin = self.pin.get();
        let m = self.margin.get();
        let size = self.label_size.get();
        let window_w = pin.w as i32 + 2 * m;
        let x =
            (m + pin.w as i32 / 2 - size.w as i32 / 2).clamp(0, (window_w - size.w as i32).max(0));
        let gap = self.px(LABEL_GAP_DIP);
        let label_h = size.h as i32 - 2 * LABEL_SHADOW_PX;
        let y = if inside {
            m + pin.h as i32 - gap - label_h - LABEL_SHADOW_PX
        } else {
            m + pin.h as i32 + gap - LABEL_SHADOW_PX
        };
        // SAFETY: plain values into a live visual.
        unsafe {
            self.label
                .visual
                .SetOffsetX2(x as f32)
                .and_then(|()| self.label.visual.SetOffsetY2(y as f32))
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
        // SAFETY: plain calls on live objects of one device, on this thread.
        let surface = unsafe {
            let surface = self
                .device
                .CreateSurface(
                    size.w,
                    size.h,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )
                .map_err(win("render: pin chrome CreateSurface"))?;
            visual
                .SetContent(&surface)
                .map_err(win("render: pin chrome SetContent"))?;
            surface
        };
        self.paint_into(renderer, visual, &surface, size, paint)?;
        Ok(surface)
    }

    fn paint_into(
        &self,
        renderer: &Renderer,
        visual: &IDCompositionVisual,
        surface: &IDCompositionSurface,
        size: Size,
        paint: impl FnOnce(&mut Painter<'_>),
    ) -> Result<(), WinError> {
        let ctx = renderer.context()?;
        let mut target = renderer.surface_target(
            ctx,
            size,
            SurfaceLayer {
                device: self.device.clone(),
                visual: visual.clone(),
                surface: surface.clone(),
                drawing: None,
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

    /// The frame's picture at the scale now, for its eight parts: the square's 1 DIP edge
    /// (the editor picture's), and over it the shadow, only outside the square as CSS
    /// draws a box shadow.
    fn paint_frame(&self, renderer: &Renderer) -> Result<(), WinError> {
        let scale = self.scale.get();
        let art = FrameArt::at(scale);
        let square = art.square();
        let (a, b) = (art.reach, art.reach + art.side());
        let edge = Rect {
            left: a,
            top: a,
            right: b,
            bottom: b,
        };
        let layers = shadow_layers([FRAME_SHADOW], scale);
        // Kept only while painting: the shadow is made once per scale.
        let backdrop = Backdrop::new(0.0);
        self.paint_nine(renderer, &self.frame, art, |p| {
            paint_picture_edge(p, edge, false, scale);
            for band in bands_outside(square, art.size() as f32) {
                p.clip(band, |p| {
                    p.soft_shadow(&backdrop, square, 0.0, &layers, 1.0);
                });
            }
        })
    }

    /// The ring's and the lift's pictures at the scale and in the look now.
    fn paint_rings(&self, renderer: &Renderer) -> Result<(), WinError> {
        let scale = self.scale.get();
        let look = self.look.get();
        let glow = !look.high_contrast;
        for (nine, ring) in [(&self.ring, PINNED_RING), (&self.lift, LIFT_RING)] {
            let art = FrameArt::ring(ring, scale);
            self.paint_nine(renderer, nine, art, |p| {
                paint_ring_art(p, art, ring, look.accent, glow, scale);
            })?;
        }
        self.ring_painted.set(Some((scale, look.ring_key())));
        Ok(())
    }

    /// The button's three looks at the scale and size now.
    fn paint_button(&self, renderer: &Renderer) -> Result<(), WinError> {
        let scale = self.scale.get();
        let pin = self.pin.get();
        let small = is_small(pin, scale);
        self.small.set(small);
        let (side, _) = button_dip(pin, scale);
        let side_px = dip_to_px(side, scale);
        let glyph_dip = if small { GLYPH_DIP.1 } else { GLYPH_DIP.0 };
        let dark = self.look.get().dark;
        let size = Size {
            w: side_px as u32,
            h: side_px as u32,
        };
        let r = RectF {
            left: 0.0,
            top: 0.0,
            right: side_px as f32,
            bottom: side_px as f32,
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
        let paint = |p: &mut Painter<'_>| paint_label(p, text, r, dark, scale);
        let reuse = self.label_size.get() == size;
        let surface = self.label_surface.borrow().clone();
        if let Some(surface) = surface.filter(|_| reuse) {
            return self.paint_into(renderer, &self.label.visual, &surface, size, paint);
        }
        self.label_size.set(size);
        self.label_surface.replace(None);
        let surface = self.paint_surface(renderer, &self.label.visual, size, paint)?;
        self.label_surface.replace(Some(surface));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_close_button_sits_in_the_top_right_corner_smaller_on_a_small_pin() {
        let big = pin_close_button(Size { w: 400, h: 300 }, 100);
        assert_eq!(
            big,
            Rect {
                left: 366,
                top: 6,
                right: 394,
                bottom: 34
            }
        );
        let small = pin_close_button(Size { w: 80, h: 300 }, 100);
        assert_eq!(
            small,
            Rect {
                left: 55,
                top: 3,
                right: 77,
                bottom: 25
            }
        );
        let scaled = pin_close_button(Size { w: 400, h: 300 }, 150);
        assert_eq!((scaled.right, scaled.top, scaled.width()), (391, 9, 42));
        // The chrome's window has room for the label under the pin.
        assert!(pin_chrome_margin(100) >= 8 + 24);
    }

    /// The frame's parts cover the frame round any pin once each: along each axis they
    /// meet end to end from `reach` before the pin to `reach` past it, the edge and shadow
    /// unstretched at the corners and the middle stretched only on a pin long enough.
    #[test]
    fn the_frame_slices_tile_round_pins_of_any_size() {
        for scale in [100, 150, 200] {
            let art = FrameArt::at(scale);
            assert!(
                art.reach <= pin_chrome_margin(scale),
                "the shadow fits its window"
            );
            for len in [1, 7, art.inner * 2, art.side(), art.side() + 1, 400] {
                let spans: Vec<(f32, f32)> = frame_axis(art, len)
                    .iter()
                    .map(|&(a, b, scale, offset)| (a * scale + offset, b * scale + offset))
                    .filter(|(a, b)| b > a)
                    .collect();
                assert_eq!(spans[0].0, -art.reach as f32, "{scale}% {len}");
                assert_eq!(spans.last().unwrap().1, (len + art.reach) as f32);
                for pair in spans.windows(2) {
                    assert_eq!(pair[0].1, pair[1].0, "{scale}% {len}: {spans:?}");
                }
                let [first, middle, last] = frame_axis(art, len);
                assert_eq!((first.2, last.2), (1.0, 1.0));
                assert_eq!(middle.1 > middle.0, len > 2 * art.inner);
            }
        }
        let parts = frame_slices(FrameArt::at(100), Size { w: 400, h: 300 });
        assert_eq!(parts.iter().filter(|p| p.stretched).count(), 4);
        assert_eq!(parts[0].scale, (1.0, 1.0));
    }

    #[test]
    fn fades_follow_the_motion_table() {
        let d = decelerate_curve(0.083);
        assert_eq!(d.at(0.0), 0.0);
        assert!(d.at(0.02) > 0.6, "decelerate is mostly there early");
        assert_eq!(d.at(0.083), 1.0);
        // The label: up over 167 ms, held 800 ms, gone 167 ms later.
        let l = label_curve(0.0, true);
        assert!((l.at(0.0835) - 0.5).abs() < 0.01);
        assert_eq!(l.at(0.5), 1.0);
        assert!((l.at(0.167 + 0.8 + 0.0835) - 0.5).abs() < 0.01);
        assert_eq!(l.at(2.0), 0.0);
        // Shown again halfway in: the rise takes only what is left.
        assert!((label_curve(0.5, true).duration - (0.0835 + 0.8 + 0.167)).abs() < 1e-3);
        // Animations off: at once, gone at once after the hold.
        let off = label_curve(0.0, false);
        assert_eq!((off.at(0.0), off.at(0.79), off.at(0.81)), (1.0, 1.0, 0.0));
    }
    /// The pinned ring's art at rest: the accent border just outside the picture, a faint
    /// glow of the accent outside it fading out, nothing where the picture shows; in High
    /// Contrast the border alone.
    #[test]
    fn the_pinned_ring_is_an_accent_border_with_a_glow_outside_it() {
        let renderer = crate::Renderer::new(crate::Backend::Software).unwrap();
        let accent = [0xd4, 0x78, 0x00, 0xff];
        for (scale, glow) in [(100, true), (150, true), (100, false)] {
            let art = FrameArt::ring(PINNED_RING, scale);
            let side = art.size() as u32;
            let mut target = renderer.offscreen(Size { w: side, h: side }).unwrap();
            let mut p = target.begin().unwrap();
            p.clear([0, 0, 0, 0]);
            paint_ring_art(&mut p, art, PINNED_RING, accent, glow, scale);
            p.finish().unwrap();
            let picture = target.read_back().unwrap();
            let px = |x: i32, y: i32| {
                let i = ((y as u32 * side + x as u32) * 4) as usize;
                [
                    picture.bgra[i],
                    picture.bgra[i + 1],
                    picture.bgra[i + 2],
                    picture.bgra[i + 3],
                ]
            };
            // Along the middle of the top edge (the column the pin's long edges stretch).
            let x = art.reach + art.inner;
            let t = border_px(PINNED_RING, scale);
            assert_eq!(t, dip_to_px(2.0, scale), "{scale}%");
            for y in art.reach - t..art.reach {
                assert_eq!(px(x, y), accent, "{scale}% border at y {y}");
            }
            assert_eq!(px(x, art.reach)[3], 0, "{scale}%: nothing over the picture");
            let next = px(x, art.reach - t - 1);
            let far = px(x, 0);
            if glow {
                // About 30 % of the accent just past the border, painted (the ring shows at
                // 80 % at rest), the accent's hue, and almost gone at the art's edge.
                assert!((40..=110).contains(&next[3]), "{scale}% glow {next:?}");
                assert!(
                    next[0] > next[1] && next[1] > next[2],
                    "{scale}% hue {next:?}"
                );
                assert!(far[3] < 8, "{scale}% glow reaches too far: {far:?}");
            } else {
                assert_eq!((next[3], far[3]), (0, 0), "High Contrast: no glow");
            }
        }
        // The window has room for the ring's lift, the widest of the arts.
        for scale in [100, 150, 200] {
            assert!(FrameArt::ring(LIFT_RING, scale).reach <= pin_chrome_margin(scale));
        }
    }
}
