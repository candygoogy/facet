//! A pin's chrome (pin to screen, look A "Quiet"): on hover, a 1 DIP accent outline round
//! the picture (2 DIP while the pin has the keyboard focus) and a small close button in its
//! top-right corner; while the wheel zooms or fades it, a label under it ("150%",
//! "Opacity 60%"). Nothing shows at rest.
//!
//! The chrome lives in a window of its own, left out of captures, that follows the pin
//! `margin` pixels larger each side ([`pin_chrome_margin`]). Its visuals are on the pin's
//! own DirectComposition device ([`PinLayer`]), so a zoom and the outline that follows it
//! show in the same commit. Every fade is played by the compositor: the outline and the
//! button come and go, the button's hover and press blend, the label holds and goes, with
//! no frame painted and no timer. Only the label's text is painted again when it changes.
//!
//! The outline is four thin visuals over one tiny accent surface, scaled with
//! nearest-neighbour sampling, so it costs no memory for its length; the button's three
//! looks (rest, hover, pressed) are small surfaces painted once per scale.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::time::Instant;

use snip_geometry::design::motion;
use snip_geometry::{Rect, RectF, Size, dip_to_px};
use snip_win::WinError;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::D2D1_BRUSH_PROPERTIES;
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, IDCompositionDevice,
    IDCompositionEffectGroup, IDCompositionSurface, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};

use crate::controls::paint::{glyph, label_rect, paint_label, paint_label_panel};
use crate::easing::{CubicCurve, CubicPiece, accelerate_curve, decelerate};
use crate::painter::{ICON_FONT, Painter, TextAlign, TextStyle};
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

/// How far the chrome's window reaches past the pin each side, in pixels at
/// `scale_percent`: room for the focus outline and the label under the pin.
pub fn pin_chrome_margin(scale_percent: u32) -> i32 {
    dip_to_px(LABEL_GAP_DIP + LABEL_HEIGHT_DIP + 2.0, scale_percent) + LABEL_SHADOW_PX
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
    /// The accent, for the outline (premultiplied BGRA, as the painter takes it).
    pub accent: [u8; 4],
    /// Windows' "Animation effects": off, everything happens at once.
    pub animate: bool,
}

/// The chrome of one pin. Changes show from the pin layer's next commit
/// ([`PinLayer::commit`]).
pub struct PinChrome {
    device: IDCompositionDevice,
    _target: IDCompositionTarget,
    /// The outline's four sides under one fade.
    ring: Fade,
    sides: [IDCompositionVisual; 4],
    _ring_surface: IDCompositionSurface,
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
    /// The pin's size, the margin and the scale the chrome is laid out for, and whether the
    /// button is the small one.
    pin: Cell<Size>,
    margin: Cell<i32>,
    scale: Cell<u32>,
    small: Cell<bool>,
    focused: Cell<bool>,
    look: Cell<ChromeLook>,
}

impl Renderer {
    /// The chrome of `layer`'s pin in window `hwnd` (with `WS_EX_NOREDIRECTIONBITMAP`, left
    /// out of captures, following the pin [`pin_chrome_margin`] larger each side), on the
    /// pin's device, hidden: made on the pin's first hover, never on the pin's path.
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
                let ring_root = device.CreateVisual()?;
                let sides = [
                    device.CreateVisual()?,
                    device.CreateVisual()?,
                    device.CreateVisual()?,
                    device.CreateVisual()?,
                ];
                let ring_surface = device.CreateSurface(
                    1,
                    1,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )?;
                for side in &sides {
                    side.SetContent(&ring_surface)?;
                    side.SetBitmapInterpolationMode(
                        DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    )?;
                    ring_root.AddVisual(side, true, None::<&IDCompositionVisual>)?;
                }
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
                root.AddVisual(&ring_root, true, None::<&IDCompositionVisual>)?;
                root.AddVisual(&button_root, true, None::<&IDCompositionVisual>)?;
                root.AddVisual(&label, true, None::<&IDCompositionVisual>)?;
                target.SetRoot(&root)?;
                Ok((
                    target,
                    ring_root,
                    sides,
                    ring_surface,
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
            ring_root,
            sides,
            ring_surface,
            button_root,
            hot_root,
            pressed_root,
            looks,
            label,
        ) = made().map_err(win("render: pin chrome setup"))?;
        let chrome = PinChrome {
            ring: Fade::new(&device, ring_root)?,
            button: Fade::new(&device, button_root)?,
            hot: Fade::new(&device, hot_root)?,
            pressed: Fade::new(&device, pressed_root)?,
            label: Fade::new(&device, label)?,
            device,
            _target: target,
            sides,
            _ring_surface: ring_surface.clone(),
            looks,
            label_text: RefCell::new(String::new()),
            label_size: Cell::new(Size::default()),
            pin: Cell::new(Size::default()),
            margin: Cell::new(pin_chrome_margin(scale_percent)),
            scale: Cell::new(scale_percent),
            small: Cell::new(false),
            focused: Cell::new(false),
            look: Cell::new(look),
        };
        chrome.paint_ring(self, &ring_surface)?;
        chrome.paint_button(self)?;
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
        let repaint = scale_percent != self.scale.get()
            || look != self.look.get()
            || is_small(pin, scale_percent) != self.small.get();
        self.scale.set(scale_percent);
        self.look.set(look);
        self.margin.set(pin_chrome_margin(scale_percent));
        self.pin.set(pin);
        if repaint && let Some(r) = renderer {
            self.paint_ring(r, &self._ring_surface)?;
            self.paint_button(r)?;
            let text = self.label_text.borrow().clone();
            if !text.is_empty() {
                self.paint_label(r, &text)?;
            }
        }
        self.place()
    }

    /// Shows the outline (`ring`) and the close button (`button`), fading them in or out:
    /// the outline while the pin is hovered or has the focus, the button while it is
    /// hovered.
    pub fn show(&self, ring: bool, button: bool) -> Result<(), WinError> {
        let animate = self.look.get().animate;
        let fade = |f: &Fade, on: bool| {
            if on {
                f.to(&self.device, 1.0, motion::FASTER_MS, Ease::In, animate)
            } else {
                f.to(&self.device, 0.0, motion::FAST_MS, Ease::Out, animate)
            }
        };
        fade(&self.ring, ring)?;
        fade(&self.button, button)?;
        if !button {
            self.hot.set_now(0.0)?;
            self.pressed.set_now(0.0)?;
        }
        Ok(())
    }

    /// The outline is the focus outline (2 DIP) or the hover one (1 DIP).
    pub fn set_focused(&self, focused: bool) -> Result<(), WinError> {
        if self.focused.replace(focused) != focused {
            self.place()?;
        }
        Ok(())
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

    /// Everything gone at once: the pin closes or is put away.
    pub fn hide_now(&self) -> Result<(), WinError> {
        for f in [
            &self.ring,
            &self.button,
            &self.hot,
            &self.pressed,
            &self.label,
        ] {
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

    /// Places the outline's sides and the button for the pin's size now.
    fn place(&self) -> Result<(), WinError> {
        let pin = self.pin.get();
        let m = self.margin.get() as f32;
        let t = self.px(if self.focused.get() { 2.0 } else { 1.0 }).max(1) as f32;
        let (w, h) = (pin.w as f32, pin.h as f32);
        // Outside the picture, never over it: top and bottom span the corners.
        let sides = [
            (m - t, m - t, w + 2.0 * t, t),
            (m - t, m + h, w + 2.0 * t, t),
            (m - t, m, t, h),
            (m + w, m, t, h),
        ];
        let button = pin_close_button(pin, self.scale.get());
        let run = || -> windows::core::Result<()> {
            for (visual, (x, y, sw, sh)) in self.sides.iter().zip(sides) {
                let mut matrix = D2D1_BRUSH_PROPERTIES::default().transform;
                matrix.M11 = sw;
                matrix.M22 = sh;
                matrix.M31 = x;
                matrix.M32 = y;
                // SAFETY: plain values into a live visual of one device.
                unsafe { visual.SetTransform2(&matrix)? };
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

    fn paint_ring(
        &self,
        renderer: &Renderer,
        surface: &IDCompositionSurface,
    ) -> Result<(), WinError> {
        let accent = self.look.get().accent;
        self.paint_into(
            renderer,
            &self.sides[0],
            surface,
            Size { w: 1, h: 1 },
            |p| p.clear(accent),
        )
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
        self.label_size.set(size);
        self.paint_surface(renderer, &self.label.visual, size, |p| {
            paint_label(p, text, r, dark, scale);
        })?;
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
}
