//! The home window's stage scene, drawn as the overlay really looks: a small desktop (a
//! wallpaper in the prism's hues, two windows with title bars, a taskbar strip), dimmed
//! outside the selection as the overlay dims the screen, the selection clear, its 1 px white
//! dashes marching (the one animation on the page), four corner brackets and the size chip
//! above it.
//!
//! The march is cheap by design: the dashes step one DIP at a time, about 15 times a second,
//! painted as plain quads, and the steps stop while the window is
//! hidden, minimised or covered, and start again when it shows. Only the Rectangle and
//! Freeform modes draw dashes: in Window and Full screen no steps run. After [`IDLE`] without the
//! pointer moving over the window they come to rest (kind to OLED screens), slowing over their
//! last few whole steps, and march again when it moves. At rest nothing asks for a frame.
//! With Windows' "Animation effects" off the dashes hold still (no steps run), and march
//! again once they are on.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui::{
    Bounds, BoxShadow, Context, DispatchPhase, Div, ElementId, FillOptions, FillRule, Hsla,
    InteractiveElement as _, IntoElement, MouseMoveEvent, ParentElement as _, Path, PathBuilder,
    PathStyle, Pixels, Render, Styled as _, Subscription, Task, Window, WindowVisibility, canvas,
    div, fill, linear_color_stop, linear_gradient, point, px, size,
};
use snip_settings::ModeName;

use gpui::prelude::FluentBuilder as _;

use crate::theme::{FONT_TEXT, Palette, RADIUS_SCENE, palette};
use crate::widgets::motion::{HOVER_FADE, NORMAL, Transition, decelerate, transition};

/// The scene's size.
pub const SCENE_W: f32 = 392.0;
/// See [`SCENE_W`].
pub const SCENE_H: f32 = 220.0;

/// The selection, in the scene.
const SEL_X: f32 = 132.0;
const SEL_Y: f32 = 48.0;
const SEL_W: f32 = 176.0;
/// With the width, a perimeter of 72 whole dash periods, so the march has no seam.
const SEL_H: f32 = 112.0;

/// The two windows of the small desktop: x, y, width, height.
const WINDOW_A: (f32, f32, f32, f32) = (26.0, 26.0, 176.0, 118.0);
const WINDOW_B: (f32, f32, f32, f32) = (178.0, 72.0, 186.0, 118.0);
/// The taskbar strip's height.
const TASKBAR: f32 = 15.0;

/// The dash pattern: 4 on, 4 off.
const DASH: f32 = 4.0;
const PERIOD: u8 = 8;
/// How often the dashes step one DIP.
const STEP: Duration = Duration::from_millis(64);
/// How long the dashes march without the pointer moving over the window before they come to
/// rest, so an OLED screen is not left showing a pattern that never stops.
pub const IDLE: Duration = Duration::from_secs(4);
/// The waits before the last steps once the pointer is idle, each longer: the march eases
/// out over about half a second on whole steps instead of stopping dead.
const SETTLE: [Duration; 3] = [
    Duration::from_millis(96),
    Duration::from_millis(144),
    Duration::from_millis(216),
];

/// Minimum interval between pointer-move `stir` timestamp refreshes while already ticking,
/// preventing 1-8 kHz mice from spamming entity updates on every move event.
const STIR_THROTTLE: Duration = Duration::from_millis(500);

/// The scene, with the phase of its dashes and the active capture mode.
pub struct SelectionScene {
    phase: u8,
    mode: ModeName,
    /// Whether the scene's host view (`Home`) is currently active in the window.
    shown: bool,
    /// The steps' loop while it runs.
    ticking: Option<Task<()>>,
    /// When the pointer last moved over the window (or the window last showed).
    stirred: Instant,
    /// Shared throttle gate checked inside the `MouseMoveEvent` listener before touching the
    /// entity: `Some(last_stir)` while ticking at full pace, `None` when resting/settling/hidden.
    stir_gate: Rc<Cell<Option<Instant>>>,
    /// How many of the [`SETTLE`] steps have been taken since the pointer went idle.
    settling: usize,
    /// The dashes came to rest for want of pointer activity: only a move starts them again.
    resting: bool,
    /// A file is being dragged over Home: the selection marks and badge fade out while the
    /// accent drop frame takes over.
    dragging: bool,
    _visibility: Subscription,
}

impl SelectionScene {
    /// The scene, its dashes marching while `window` shows.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> SelectionScene {
        let visibility = cx.observe_window_visibility(window, |scene, visibility, window, cx| {
            if visibility == WindowVisibility::Visible && scene.shown {
                scene.stir(window, cx);
            }
        });
        let now = cx.background_executor().now();
        let mut scene = SelectionScene {
            phase: 0,
            mode: ModeName::Rectangle,
            shown: true,
            ticking: None,
            stirred: now,
            stir_gate: Rc::new(Cell::new(None)),
            settling: 0,
            resting: false,
            dragging: false,
            _visibility: visibility,
        };
        scene.start(window, cx);
        scene
    }

    /// Updates the previewed capture mode.
    pub fn set_mode(&mut self, mode: ModeName, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            cx.notify();
        }
    }

    /// Marks whether a file is being dragged over Home (fades out the selection marks and
    /// size badge over 83 ms linear while the drop frame opens).
    pub fn set_dragging(&mut self, dragging: bool, cx: &mut Context<Self>) {
        if self.dragging != dragging {
            self.dragging = dragging;
            cx.notify();
        }
    }

    /// Marks whether the scene's host view is active in the window; hiding cancels the 64 ms
    /// march timer immediately so background views (Settings) receive zero scene wakeups.
    pub fn set_shown(&mut self, shown: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        if shown {
            self.stir(window, cx);
        } else {
            self.ticking = None;
            self.settling = 0;
            self.stir_gate.set(None);
        }
    }

    /// Whether the 64 ms march timer loop is currently running.
    pub fn is_ticking(&self) -> bool {
        self.ticking.is_some()
    }

    /// The pointer moved over the window, or the window showed: the dashes march (again)
    /// at full pace.
    fn stir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.shown {
            return;
        }
        let now = cx.background_executor().now();
        self.stirred = now;
        self.settling = 0;
        self.start(window, cx);
        if self.ticking.is_some() {
            self.stir_gate.set(Some(now));
        }
    }

    /// Whether the mode shown draws marching dashes (Window and Full screen draw a still
    /// frame, so a step there would only repaint the window for nothing).
    fn marches(&self) -> bool {
        matches!(self.mode, ModeName::Rectangle | ModeName::Freeform)
    }

    /// Starts the steps unless they run, animations are off or the mode has no dashes; they
    /// stop by themselves once the window is hidden, animations are turned off, the mode
    /// changes to one without dashes or the pointer is idle. Back in a mode with dashes after
    /// [`IDLE`] without the pointer moving, they stay at rest, as they would have come to
    /// rest meanwhile.
    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.shown || self.ticking.is_some() || cx.reduce_motion() || !self.marches() {
            return;
        }
        let idle = cx
            .background_executor()
            .now()
            .saturating_duration_since(self.stirred);
        if idle >= IDLE {
            self.resting = true;
            return;
        }
        self.resting = false;
        self.stir_gate.set(Some(self.stirred));
        self.ticking = Some(cx.spawn_in(window, async move |scene, cx| {
            let mut wait = STEP;
            loop {
                cx.background_executor().timer(wait).await;
                match scene.update_in(cx, |scene, window, cx| scene.step(window, cx)) {
                    Ok(Some(next)) => wait = next,
                    _ => break,
                }
            }
        }));
    }

    /// One step of the march; the wait before the next, or `None` once the steps stop.
    fn step(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<Duration> {
        if !self.shown || !window.is_visible() || cx.reduce_motion() || !self.marches() {
            self.ticking = None;
            self.stir_gate.set(None);
            return None;
        }
        self.phase = (self.phase + 1) % PERIOD;
        cx.notify();
        let idle = cx
            .background_executor()
            .now()
            .saturating_duration_since(self.stirred);
        if idle < IDLE {
            self.settling = 0;
            return Some(STEP);
        }
        // Once settling begins, clear the throttle gate so the next pointer move immediately
        // restores full-pace marching without waiting for `STIR_THROTTLE`.
        self.stir_gate.set(None);
        let next = SETTLE.get(self.settling).copied();
        self.settling += 1;
        if next.is_none() {
            self.ticking = None;
            self.resting = true;
            self.settling = 0;
        }
        next
    }
}

/// A soft glow of `colour` centred at (`x`, `y`), `r` across: a blurred shadow (GPUI draws
/// no radial gradients). The welcome window's page light uses it too.
pub fn glow(x: f32, y: f32, r: f32, colour: Hsla) -> Div {
    let core = r * 0.4;
    div()
        .absolute()
        .left(px(x - core / 2.0))
        .top(px(y - core / 2.0))
        .size(px(core))
        .rounded_full()
        .shadow(vec![
            BoxShadow::new(px(0.0), px(0.0), colour)
                .blur_radius(px(r * 0.35))
                .spread_radius(px(core * 0.25)),
        ])
}

/// The wallpaper: calm cool-slate studio gradient with soft teal and slate-blue ambient glows.
fn wallpaper(dark: bool) -> Div {
    let c = |hex: u32| -> Hsla { gpui::rgb(hex).into() };
    let (from, to, glow_a, glow_b) = if dark {
        (c(0x203144), c(0x0E1621), c(0x2B7A96), c(0x2C5282))
    } else {
        (c(0x2A3F57), c(0x162332), c(0x3289A3), c(0x3B6EA8))
    };
    div()
        .absolute()
        .inset_0()
        // Its own corners are the scene's: GPUI clips children to a rectangle only.
        .rounded(px(RADIUS_SCENE))
        .overflow_hidden()
        .bg(linear_gradient(
            145.0,
            linear_color_stop(from, 0.0),
            linear_color_stop(to, 1.0),
        ))
        .child(glow(
            SCENE_W * 0.22,
            SCENE_H * 0.20,
            190.0,
            glow_a.opacity(if dark { 0.34 } else { 0.42 }),
        ))
        .child(glow(
            SCENE_W * 0.80,
            SCENE_H * 0.82,
            210.0,
            glow_b.opacity(if dark { 0.30 } else { 0.38 }),
        ))
}

/// A window of the small desktop: a 13-DIP title bar with two dots, lines of text.
fn app_window(
    (x, y, w, h): (f32, f32, f32, f32),
    widths: [f32; 4],
    accent_first: bool,
    dark: bool,
) -> Div {
    let c = |hex: u32| -> Hsla { gpui::rgb(hex).into() };
    let (face, bar, line, accent) = if dark {
        (c(0x262A33), c(0x303542), c(0x464C5C), c(0x4EA1D3))
    } else {
        (c(0xF8FAFC), c(0xE8EDF3), c(0xCFD7E2), c(0x357CA5))
    };
    let dot = |right: f32| {
        div()
            .absolute()
            .top(px(4.5))
            .right(px(right))
            .size(px(4.0))
            .rounded(px(2.0))
            .bg(line)
    };
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w))
        .h(px(h))
        .rounded(px(6.0))
        .overflow_hidden()
        .bg(face)
        .shadow(vec![
            BoxShadow::new(px(0.0), px(6.0), Hsla::black().opacity(0.26)).blur_radius(px(16.0)),
            BoxShadow::new(px(0.0), px(0.0), Hsla::black().opacity(0.22)).spread_radius(px(0.5)),
        ])
        .child(div().h(px(13.0)).bg(bar).child(dot(8.0)).child(dot(16.0)))
        .children(widths.into_iter().enumerate().map(|(ix, share)| {
            div()
                .mt(px(9.0))
                .mx(px(12.0))
                .w(px((w - 24.0) * share))
                .h(px(5.0))
                .rounded(px(2.5))
                .bg(if accent_first && ix == 0 {
                    accent.opacity(if dark { 0.82 } else { 0.72 })
                } else {
                    line
                })
        }))
}

/// The taskbar strip along the bottom, five small icons in its middle.
fn taskbar(dark: bool) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(px(TASKBAR))
        .rounded_b(px(RADIUS_SCENE))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(5.0))
        .bg(if dark {
            Hsla::from(gpui::rgba(0x14141a99))
        } else {
            Hsla::white().opacity(0.28)
        })
        .children((0..5).map(|_| {
            div()
                .size(px(7.0))
                .rounded(px(2.0))
                .bg(Hsla::white().opacity(0.75))
        }))
}

/// The overlay's Studio Vignette scrim (`#07090C`), matching Facet's capture backdrop.
fn dim_colour(dark: bool) -> Hsla {
    gpui::rgba(if dark { 0x07090C85 } else { 0x07090C75 }).into()
}

/// The overlay's dim around `(rx, ry, rw, rh)`, as four bands, so the selection stays clear.
fn dim_rect(rx: f32, ry: f32, rw: f32, rh: f32, dark: bool) -> Div {
    let shade = dim_colour(dark);
    let band = |x: f32, y: f32, w: f32, h: f32| {
        div()
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(w.max(0.0)))
            .h(px(h.max(0.0)))
            .bg(shade)
    };
    div()
        .absolute()
        .inset_0()
        .child(band(0.0, 0.0, SCENE_W, ry).rounded_t(px(RADIUS_SCENE)))
        .child(band(0.0, ry + rh, SCENE_W, SCENE_H - ry - rh).rounded_b(px(RADIUS_SCENE)))
        .child(band(0.0, ry, rx, rh))
        .child(band(rx + rw, ry, SCENE_W - rx - rw, rh))
}

/// The selection's four corner brackets: 9 DIPs a side, 2 thick, white.
fn brackets(x: f32, y: f32, w: f32, h: f32) -> Div {
    let (arm, t) = (9.0, 2.0);
    let piece = |l: f32, top: f32, pw: f32, ph: f32| {
        div()
            .absolute()
            .left(px(l))
            .top(px(top))
            .w(px(pw))
            .h(px(ph))
            .bg(Hsla::white())
    };
    let (x0, y0, x1, y1) = (x - 1.0, y - 1.0, x + w + 1.0, y + h + 1.0);
    div()
        .absolute()
        .inset_0()
        .child(piece(x0, y0, arm, t))
        .child(piece(x0, y0, t, arm))
        .child(piece(x1 - arm, y0, arm, t))
        .child(piece(x1 - t, y0, t, arm))
        .child(piece(x0, y1 - t, arm, t))
        .child(piece(x0, y1 - arm, t, arm))
        .child(piece(x1 - arm, y1 - t, arm, t))
        .child(piece(x1 - t, y1 - arm, t, arm))
}

/// Samples a smooth closed organic freeform lasso around the scene's foreground content.
/// Cached once since the scene geometry is constant.
fn freeform_loop() -> &'static [(f32, f32)] {
    static LOOP: OnceLock<Vec<(f32, f32)>> = OnceLock::new();
    LOOP.get_or_init(|| {
        type Pt = (f32, f32);
        type Cubic = (Pt, Pt, Pt, Pt);
        // 4 smooth cubic Bézier segments forming a natural hand-drawn lasso.
        const SEGS: [Cubic; 4] = [
            ((118.0, 96.0), (104.0, 60.0), (132.0, 34.0), (174.0, 36.0)),
            ((174.0, 36.0), (216.0, 38.0), (246.0, 58.0), (236.0, 88.0)),
            (
                (236.0, 88.0),
                (228.0, 114.0),
                (196.0, 108.0),
                (178.0, 122.0),
            ),
            (
                (178.0, 122.0),
                (160.0, 134.0),
                (130.0, 126.0),
                (118.0, 96.0),
            ),
        ];
        let per_seg = 16usize;
        let mut out = Vec::with_capacity(SEGS.len() * per_seg);
        for (p0, c1, c2, p3) in SEGS {
            for i in 0..per_seg {
                #[allow(clippy::cast_precision_loss)]
                let t = i as f32 / per_seg as f32;
                let u = 1.0 - t;
                let x = u * u * u * p0.0
                    + 3.0 * u * u * t * c1.0
                    + 3.0 * u * t * t * c2.0
                    + t * t * t * p3.0;
                let y = u * u * u * p0.1
                    + 3.0 * u * u * t * c1.1
                    + 3.0 * u * t * t * c2.1
                    + t * t * t * p3.1;
                out.push((x * SCENE_W / 300.0, y * SCENE_H / 168.0));
            }
        }
        out
    })
}

/// The scene's outline with its 12-DIP corners, clockwise from the top left.
/// Cached once since the scene geometry is constant.
fn rounded_outline() -> &'static [(f32, f32)] {
    static OUTLINE: OnceLock<Vec<(f32, f32)>> = OnceLock::new();
    OUTLINE.get_or_init(|| {
        let r = RADIUS_SCENE;
        let corners = [
            (r, r, std::f32::consts::PI),
            (SCENE_W - r, r, -std::f32::consts::FRAC_PI_2),
            (SCENE_W - r, SCENE_H - r, 0.0),
            (r, SCENE_H - r, std::f32::consts::FRAC_PI_2),
        ];
        let mut out = Vec::with_capacity(4 * 7);
        for (cx, cy, start) in corners {
            for i in 0..=6 {
                #[allow(clippy::cast_precision_loss)]
                let a = start + std::f32::consts::FRAC_PI_2 * (i as f32 / 6.0);
                out.push((cx + r * a.cos(), cy + r * a.sin()));
            }
        }
        out
    })
}

/// Cached tessellated [`Path`]s (`Arc<[PathCurve]>`) for the Freeform preview at one scene
/// `origin`, avoiding per-frame `lyon` / `tiny-skia` stroke and fill tessellation on the UI thread.
struct FreeformCache {
    origin: gpui::Point<Pixels>,
    dim: Option<Path>,
    casing: Option<Path>,
    dashes: [Option<Path>; PERIOD as usize],
    builds: usize,
}

thread_local! {
    static FREEFORM_CACHE: RefCell<Option<FreeformCache>> = const { RefCell::new(None) };
}

fn build_freeform_dim(origin: gpui::Point<Pixels>, pts: &[(f32, f32)]) -> Option<Path> {
    let mut dim = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions {
        fill_rule: FillRule::EvenOdd,
    }));
    for (i, &(x, y)) in rounded_outline().iter().enumerate() {
        let pt = origin + point(px(x), px(y));
        if i == 0 {
            dim.move_to(pt);
        } else {
            dim.line_to(pt);
        }
    }
    dim.close();
    for (i, &(x, y)) in pts.iter().enumerate() {
        let pt = origin + point(px(x), px(y));
        if i == 0 {
            dim.move_to(pt);
        } else {
            dim.line_to(pt);
        }
    }
    dim.close();
    dim.build().ok()
}

fn build_freeform_casing(origin: gpui::Point<Pixels>, pts: &[(f32, f32)]) -> Option<Path> {
    let mut casing = PathBuilder::stroke(px(2.6));
    for (i, &(x, y)) in pts.iter().enumerate() {
        let pt = origin + point(px(x), px(y));
        if i == 0 {
            casing.move_to(pt);
        } else {
            casing.line_to(pt);
        }
    }
    casing.close();
    casing.build().ok()
}

fn build_freeform_dashes(
    origin: gpui::Point<Pixels>,
    pts: &[(f32, f32)],
    phase: u8,
) -> Option<Path> {
    let mut dashes = PathBuilder::stroke(px(1.6)).dash_array(&[px(4.5), px(3.0)]);
    let shift = (phase as usize) % pts.len();
    for step in 0..=pts.len() {
        let (x, y) = pts[(step + shift) % pts.len()];
        let pt = origin + point(px(x), px(y));
        if step == 0 {
            dashes.move_to(pt);
        } else {
            dashes.line_to(pt);
        }
    }
    dashes.build().ok()
}

/// Returns cached `(dim, casing, dashes)` [`Path`]s for `(origin, phase)`, building each curve
/// at most once while `origin` stays unchanged.
fn cached_freeform_paths(
    origin: gpui::Point<Pixels>,
    phase: u8,
) -> (Option<Path>, Option<Path>, Option<Path>) {
    let slot = usize::from(phase % PERIOD);
    let pts = freeform_loop();
    FREEFORM_CACHE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let entry = match guard.as_mut() {
            Some(c) if c.origin == origin => c,
            Some(c) => {
                c.origin = origin;
                c.dim = None;
                c.casing = None;
                c.dashes = std::array::from_fn(|_| None);
                c
            }
            None => guard.insert(FreeformCache {
                origin,
                dim: None,
                casing: None,
                dashes: std::array::from_fn(|_| None),
                builds: 0,
            }),
        };
        if entry.dim.is_none() {
            entry.dim = build_freeform_dim(origin, pts);
            entry.builds += 1;
        }
        if entry.casing.is_none() {
            entry.casing = build_freeform_casing(origin, pts);
            entry.builds += 1;
        }
        if entry.dashes[slot].is_none() {
            entry.dashes[slot] = build_freeform_dashes(origin, pts, phase);
            entry.builds += 1;
        }
        (
            entry.dim.clone(),
            entry.casing.clone(),
            entry.dashes[slot].clone(),
        )
    })
}

#[cfg(test)]
fn freeform_cache_builds() -> usize {
    FREEFORM_CACHE.with(|cell| cell.borrow().as_ref().map_or(0, |c| c.builds))
}

/// Paints the freeform preview: an even-odd dim covering everything outside the smooth lasso,
/// a dark contrast casing stroke, and crisp marching white dashes along the curve.
fn paint_freeform(origin: gpui::Point<Pixels>, phase: u8, dark: bool, window: &mut Window) {
    let shade = dim_colour(dark);
    let (dim, casing, dashes) = cached_freeform_paths(origin, phase);
    if let Some(path) = dim {
        window.paint_path(path, shade);
    }
    if let Some(path) = casing {
        window.paint_path(path, Hsla::black().opacity(if dark { 0.55 } else { 0.42 }));
    }
    if let Some(path) = dashes {
        window.paint_path(path, Hsla::white());
    }
}

/// The overlay's size chip: 19 high, 11 px, white on a dark Studio Vignette plate, naming the
/// selection's size or mode.
fn scene_badge(text: &'static str, x: f32, y: f32) -> Div {
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .h(px(19.0))
        .px(px(7.0))
        .rounded(px(4.0))
        .bg(gpui::rgba(0x14181FEB))
        .border_1()
        .border_color(Hsla::white().opacity(0.14))
        .font_family(FONT_TEXT)
        .font_features(crate::theme::tabular_numerals())
        .text_size(px(11.0))
        .line_height(px(17.0))
        .text_color(Hsla::white())
        .whitespace_nowrap()
        .child(text)
}

/// Paints the selection's dashes, `phase` DIPs along, clockwise from the top left corner.
fn paint_dashes(origin: gpui::Point<Pixels>, phase: u8, colour: Hsla, window: &mut Window) {
    let (w, h) = (SEL_W, SEL_H);
    let perimeter = 2.0 * (w + h);
    let t = 1.0;
    // A piece of a dash from `from` to `to` along the perimeter, on one side.
    let piece = |from: f32, to: f32| -> Bounds<Pixels> {
        let (x, y, pw, ph) = if from < w {
            (from, 0.0, to - from, t)
        } else if from < w + h {
            (w - t, from - w, t, to - from)
        } else if from < 2.0 * w + h {
            (2.0 * w + h - to, h - t, to - from, t)
        } else {
            (0.0, perimeter - to, t, to - from)
        };
        Bounds::new(
            origin + point(px(SEL_X + x), px(SEL_Y + y)),
            size(px(pw), px(ph)),
        )
    };
    let corners = [w, w + h, 2.0 * w + h, perimeter];
    // Starting one period back: the dash that wraps round the top left corner.
    let mut start = f32::from(phase) - f32::from(PERIOD);
    while start < perimeter {
        let (mut a, b) = (start.max(0.0), (start + DASH).min(perimeter));
        // Split the dash where it turns a corner.
        while a < b {
            let corner = corners
                .iter()
                .copied()
                .find(|c| *c > a)
                .unwrap_or(perimeter);
            let end = b.min(corner);
            window.paint_quad(fill(piece(a, end), colour));
            a = end;
        }
        start += f32::from(PERIOD);
    }
}

/// The crosshair the pointer shows while it draws a selection, at the corner being dragged.
fn crosshair(x: f32, y: f32, p: &Palette) -> Div {
    let arm = 7.0;
    let ink = Hsla::white();
    let edge = Hsla::black().opacity(if p.dark { 0.6 } else { 0.45 });
    let bar = |w: f32, h: f32, dx: f32, dy: f32| {
        div()
            .absolute()
            .left(px(dx))
            .top(px(dy))
            .w(px(w))
            .h(px(h))
            .bg(ink)
            .shadow(vec![
                BoxShadow::new(px(0.0), px(0.0), edge).spread_radius(px(1.0)),
            ])
    };
    div()
        .absolute()
        .left(px(x - arm))
        .top(px(y - arm))
        .size(px(arm * 2.0 + 1.0))
        .child(bar(arm * 2.0 + 1.0, 1.0, 0.0, arm))
        .child(bar(1.0, arm * 2.0 + 1.0, arm, 0.0))
}

/// The overlay over the small desktop in `mode`, its dashes `phase` along: the dim, the
/// selection or frame, the chip and the pointer. `marks_alpha` fades the white marks and
/// badge while a file is dragged over Home.
fn overlay(mode: ModeName, phase: u8, marks_alpha: f32, p: &Palette) -> Div {
    let dark = p.dark;
    let ant = Hsla::white();
    let show_marks = marks_alpha > 0.001;
    // A white frame around what is taken whole (a window, the screen).
    let frame = |x: f32, y: f32, w: f32, h: f32, r: f32| {
        div()
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(w))
            .h(px(h))
            .rounded(px(r))
            .border_2()
            .border_color(Hsla::white())
    };
    let window = |offset: f32, label: &'static str| {
        let (x, y, w, h) = WINDOW_B;
        let (y, h) = (y + offset, h - offset);
        div()
            .absolute()
            .inset_0()
            .child(dim_rect(x, y, w, h, dark))
            .when(show_marks, |this| {
                this.child(
                    div()
                        .absolute()
                        .inset_0()
                        .when(marks_alpha < 1.0, |d| d.opacity(marks_alpha))
                        .child(frame(x - 2.0, y - 2.0, w + 4.0, h + 4.0, 7.0))
                        .child(scene_badge(label, x - 2.0, y - 26.0)),
                )
            })
    };
    let drawn = match mode {
        ModeName::Rectangle => div()
            .absolute()
            .inset_0()
            .child(dim_rect(SEL_X, SEL_Y, SEL_W, SEL_H, dark))
            .child(
                div()
                    .absolute()
                    .left(px(SEL_X))
                    .top(px(SEL_Y))
                    .w(px(SEL_W))
                    .h(px(SEL_H))
                    .shadow(vec![
                        BoxShadow::new(px(0.0), px(4.0), Hsla::black().opacity(0.28))
                            .blur_radius(px(14.0)),
                    ]),
            )
            .when(show_marks, |this| {
                this.child(
                    div()
                        .absolute()
                        .inset_0()
                        .when(marks_alpha < 1.0, |d| d.opacity(marks_alpha))
                        .child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, (), window, _| {
                                    paint_dashes(bounds.origin, phase, ant, window);
                                },
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .child(brackets(SEL_X, SEL_Y, SEL_W, SEL_H))
                        .child(scene_badge("420 \u{00d7} 280", SEL_X - 1.0, SEL_Y - 25.0))
                        .child(crosshair(SEL_X + SEL_W, SEL_Y + SEL_H, p)),
                )
            }),
        ModeName::Window => window(0.0, "Window"),
        #[cfg(feature = "scrolling")]
        ModeName::Scrolling => window(22.0, "Scrolling"),
        ModeName::FullScreen => div().absolute().inset_0().when(show_marks, |this| {
            this.child(
                div()
                    .absolute()
                    .inset_0()
                    .when(marks_alpha < 1.0, |d| d.opacity(marks_alpha))
                    .child(frame(0.0, 0.0, SCENE_W, SCENE_H, RADIUS_SCENE))
                    .child(full_screen_chip()),
            )
        }),
        ModeName::Freeform => div()
            .absolute()
            .inset_0()
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, _| {
                        paint_freeform(bounds.origin, phase, dark, window);
                    },
                )
                .absolute()
                .inset_0(),
            )
            .when(show_marks, |this| {
                this.child(
                    div()
                        .absolute()
                        .inset_0()
                        .when(marks_alpha < 1.0, |d| d.opacity(marks_alpha))
                        .child(scene_badge("Freeform", 150.0, 18.0))
                        .child(crosshair(308.0, 115.0, p)),
                )
            }),
    };
    drawn.debug_selector(move || overlay_selector(mode).into())
}

/// The Full screen chip: at the scene's top right, 10 in, where no window's title bar is.
fn full_screen_chip() -> Div {
    div()
        .absolute()
        .top(px(10.0))
        .right(px(10.0))
        .debug_selector(|| FULL_SCREEN_CHIP_SELECTOR.into())
        .child(scene_badge("3840 \u{00d7} 2160", 0.0, 0.0).relative())
}

/// Test lookups: the Full screen chip, and the two windows of the small desktop.
pub const FULL_SCREEN_CHIP_SELECTOR: &str = "scene-full-screen-chip";
/// See [`FULL_SCREEN_CHIP_SELECTOR`].
pub const WINDOW_SELECTORS: [&str; 2] = ["scene-window-a", "scene-window-b"];

/// The modes, each with an overlay of its own.
const SCENE_MODES: [ModeName; 4 + cfg!(feature = "scrolling") as usize] = [
    ModeName::Rectangle,
    ModeName::Window,
    ModeName::FullScreen,
    #[cfg(feature = "scrolling")]
    ModeName::Scrolling,
    ModeName::Freeform,
];

/// Test lookup of the overlay drawn for `mode` (`VisualTestContext::debug_bounds`).
pub fn overlay_selector(mode: ModeName) -> &'static str {
    match mode {
        ModeName::Rectangle => "scene-overlay-rectangle",
        ModeName::Window => "scene-overlay-window",
        ModeName::FullScreen => "scene-overlay-full-screen",
        #[cfg(feature = "scrolling")]
        ModeName::Scrolling => "scene-overlay-scrolling",
        ModeName::Freeform => "scene-overlay-freeform",
    }
}

impl Render for SelectionScene {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Animations turned back on redraw every window: the march picks up again, unless
        // it came to rest for want of pointer activity or Home is hidden behind Settings.
        if self.shown && self.ticking.is_none() && !self.resting && window.is_visible() {
            self.start(window, cx);
        }
        // Any pointer move over the active window stirs the dashes while Home is shown;
        // throttled to `STIR_THROTTLE` while already ticking so high-polling mice don't spam
        // entity updates, and gated on `is_window_active()` so unfocused hovers never wake GPU.
        let watch = self.shown.then(|| {
            let me = cx.entity().downgrade();
            let gate = Rc::clone(&self.stir_gate);
            canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    let gate = Rc::clone(&gate);
                    window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble || !window.is_window_active() {
                            return;
                        }
                        if let Some(last) = gate.get()
                            && cx
                                .background_executor()
                                .now()
                                .saturating_duration_since(last)
                                < STIR_THROTTLE
                        {
                            return;
                        }
                        let _ = me.update(cx, |scene, cx| scene.stir(window, cx));
                    });
                },
            )
            .absolute()
            .size_0()
        });
        let p = palette(cx);
        let dark = p.dark;
        let phase = self.phase;
        let marks_alpha: f32 = transition(
            "scene-drag-marks",
            if self.dragging { 0.0_f32 } else { 1.0 },
            Transition::new(HOVER_FADE),
            window,
            cx,
        );
        // Each mode's overlay fades to its own strength over 250 ms, so the scene
        // morphs to the mode: the chosen one in, the others out, each from wherever it is,
        // so a second change during a fade continues smoothly. The chosen one is on top.
        let mut layers: Vec<Div> = Vec::with_capacity(2);
        let mut chosen = None;
        for (ix, mode) in SCENE_MODES.into_iter().enumerate() {
            let target = if mode == self.mode { 1.0_f32 } else { 0.0 };
            let strength: f32 = transition(
                ElementId::from(("scene-mode", ix)),
                target,
                Transition::new(NORMAL).easing(decelerate()),
                window,
                cx,
            );
            // The chosen mode is drawn from its first frame, even while it is still clear.
            if strength <= 0.001 && mode != self.mode {
                continue;
            }
            let layer = overlay(mode, phase, marks_alpha, &p)
                .when(strength < 1.0, |this| this.opacity(strength));
            if mode == self.mode {
                chosen = Some(layer);
            } else {
                layers.push(layer);
            }
        }
        layers.extend(chosen);
        // A hairline and two short neutral shadows; no cloud.
        let shadows = if dark {
            vec![
                BoxShadow::new(px(0.0), px(0.0), Hsla::white().opacity(0.09))
                    .spread_radius(px(1.0)),
                BoxShadow::new(px(0.0), px(1.0), Hsla::black().opacity(0.4)).blur_radius(px(2.0)),
                BoxShadow::new(px(0.0), px(16.0), Hsla::black().opacity(0.6))
                    .blur_radius(px(34.0))
                    .spread_radius(px(-8.0)),
            ]
        } else {
            vec![
                BoxShadow::new(px(0.0), px(0.0), Hsla::black().opacity(0.10))
                    .spread_radius(px(1.0)),
                BoxShadow::new(px(0.0), px(1.0), Hsla::black().opacity(0.10)).blur_radius(px(2.0)),
                BoxShadow::new(px(0.0), px(14.0), Hsla::black().opacity(0.22))
                    .blur_radius(px(28.0))
                    .spread_radius(px(-8.0)),
            ]
        };
        div()
            .relative()
            .flex_none()
            .w(px(SCENE_W))
            .h(px(SCENE_H))
            .rounded(px(RADIUS_SCENE))
            .shadow(shadows)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(RADIUS_SCENE))
                    .overflow_hidden()
                    .child(wallpaper(dark))
                    .child(
                        app_window(WINDOW_A, [0.5, 0.72, 0.6, 0.38], false, dark)
                            .debug_selector(|| WINDOW_SELECTORS[0].into()),
                    )
                    .child(
                        app_window(WINDOW_B, [0.58, 0.8, 0.66, 0.44], true, dark)
                            .debug_selector(|| WINDOW_SELECTORS[1].into()),
                    )
                    .child(taskbar(dark))
                    .children(layers),
            )
            .when_some(watch, |this, watch| this.child(watch))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::{Modifiers, TestAppContext, point, px};
    use snip_settings::ModeName;

    use super::{IDLE, PERIOD, STEP, SelectionScene, cached_freeform_paths, freeform_cache_builds};
    use crate::widgets::draw;

    /// A scene shown for one second: the dashes march with Windows' "Animation effects" on,
    /// and hold still with them off.
    #[gpui::test]
    fn the_dashes_march_only_while_animations_are_on(cx: &mut TestAppContext) {
        for (reduce, marches) in [(false, true), (true, false)] {
            cx.update(|cx| cx.set_reduce_motion(reduce));
            let (scene, cx) = cx.add_window_view(SelectionScene::new);
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(1000));
            cx.run_until_parked();
            let phase = scene.read_with(cx, |scene, _| scene.phase);
            assert_eq!(phase != 0, marches, "reduce motion {reduce}: phase {phase}");
        }
    }

    /// After [`IDLE`] without the pointer moving over the window the dashes come to rest and
    /// stop asking for frames; a move over the window sets them marching again.
    #[gpui::test]
    fn the_dashes_rest_when_the_pointer_is_idle(cx: &mut TestAppContext) {
        let (scene, cx) = cx.add_window_view(SelectionScene::new);
        cx.update(|window, _| window.activate_window());
        draw(cx);
        cx.executor().advance_clock(IDLE + Duration::from_secs(1));
        draw(cx);
        let rest = scene.read_with(cx, |scene, _| {
            assert!(scene.ticking.is_none(), "no steps run at rest");
            scene.phase
        });
        cx.executor().advance_clock(Duration::from_secs(2));
        draw(cx);
        assert_eq!(scene.read_with(cx, |scene, _| scene.phase), rest);
        assert!(scene.read_with(cx, |scene, _| scene.ticking.is_none()));

        cx.simulate_mouse_move(point(px(20.0), px(20.0)), None, Modifiers::none());
        cx.executor().advance_clock(STEP);
        draw(cx);
        assert_ne!(scene.read_with(cx, |scene, _| scene.phase), rest);
    }

    /// Window and Full screen draw no dashes: no steps run there (each would repaint the
    /// window for nothing), and back in Rectangle the march goes on.
    #[gpui::test]
    fn no_steps_run_in_modes_without_dashes(cx: &mut TestAppContext) {
        let (scene, cx) = cx.add_window_view(SelectionScene::new);
        draw(cx);
        for mode in [ModeName::Window, ModeName::FullScreen] {
            scene.update(cx, |scene, cx| scene.set_mode(mode, cx));
            draw(cx);
            let still = scene.read_with(cx, |scene, _| scene.phase);
            cx.executor().advance_clock(STEP * 4);
            draw(cx);
            scene.read_with(cx, |scene, _| {
                assert!(scene.ticking.is_none(), "no steps run in {mode:?}");
                assert_eq!(scene.phase, still, "the dashes held in {mode:?}");
            });
        }
        scene.update(cx, |scene, cx| scene.set_mode(ModeName::Rectangle, cx));
        draw(cx);
        let before = scene.read_with(cx, |scene, _| scene.phase);
        cx.executor().advance_clock(STEP);
        draw(cx);
        assert_ne!(scene.read_with(cx, |scene, _| scene.phase), before);
    }

    /// Hiding the scene's host view cancels the 64 ms march timer immediately, ignores pointer
    /// moves while hidden, and resumes cleanly when shown again.
    #[gpui::test]
    fn hidden_scene_stops_ticking_and_resumes_when_shown(cx: &mut TestAppContext) {
        let (scene, cx) = cx.add_window_view(SelectionScene::new);
        draw(cx);
        assert!(scene.read_with(cx, |s, _| s.is_ticking()));

        cx.update(|window, cx| scene.update(cx, |s, cx| s.set_shown(false, window, cx)));
        draw(cx);
        let paused_phase = scene.read_with(cx, |s, _| {
            assert!(!s.is_ticking(), "hidden scene stops ticking immediately");
            s.phase
        });
        cx.simulate_mouse_move(point(px(30.0), px(30.0)), None, Modifiers::none());
        cx.executor().advance_clock(STEP * 4);
        draw(cx);
        scene.read_with(cx, |s, _| {
            assert!(
                !s.is_ticking(),
                "pointer moves while hidden do not restart ticking"
            );
            assert_eq!(s.phase, paused_phase, "phase stays frozen while hidden");
        });

        cx.update(|window, cx| scene.update(cx, |s, cx| s.set_shown(true, window, cx)));
        cx.executor().advance_clock(STEP);
        draw(cx);
        assert!(scene.read_with(cx, |s, _| s.is_ticking()));
        assert_ne!(scene.read_with(cx, |s, _| s.phase), paused_phase);
    }

    /// Freeform dim, casing, and per-phase dash [`Path`]s build once per origin and hit the
    /// cache with zero extra tessellations on repeated frames; moving the origin invalidates.
    #[test]
    fn freeform_paths_cache_hits_on_same_origin_and_rebuilds_on_move() {
        let a = point(px(10.0), px(20.0));
        let b0 = freeform_cache_builds();
        let (d0, c0, p0) = cached_freeform_paths(a, 0);
        assert!(d0.is_some() && c0.is_some() && p0.is_some());
        let after_first = freeform_cache_builds();
        assert_eq!(after_first - b0, 3, "initial dim + casing + phase 0");

        // Same origin & same phase (e.g. 240 Hz mode cross-fade frames): zero builds.
        let _ = cached_freeform_paths(a, 0);
        assert_eq!(freeform_cache_builds(), after_first);

        // Next phase at same origin: only the new dash phase builds (dim + casing hit cache).
        let _ = cached_freeform_paths(a, 1);
        assert_eq!(freeform_cache_builds(), after_first + 1);

        // Completing one full PERIOD cycle caches all 8 phases; second cycle does zero builds.
        for phase in 0..PERIOD {
            let _ = cached_freeform_paths(a, phase);
        }
        let after_cycle = freeform_cache_builds();
        for phase in 0..PERIOD {
            let _ = cached_freeform_paths(a, phase);
        }
        assert_eq!(
            freeform_cache_builds(),
            after_cycle,
            "second cycle hits cache 100%"
        );

        // Moving to a new origin invalidates and rebuilds cleanly.
        let b = point(px(40.0), px(60.0));
        let _ = cached_freeform_paths(b, 0);
        assert_eq!(freeform_cache_builds(), after_cycle + 3);
    }

    /// High-frequency pointer moves while already ticking are throttled to `STIR_THROTTLE`
    /// without advancing `stirred` on every move, and pointer moves over a deactivated window
    /// never restart a resting scene.
    #[gpui::test]
    fn pointer_stir_is_throttled_and_ignores_inactive_window(cx: &mut TestAppContext) {
        let (scene, cx) = cx.add_window_view(SelectionScene::new);
        cx.update(|window, _| window.activate_window());
        draw(cx);
        let initial_stir = scene.read_with(cx, |s, _| s.stirred);
        // Move within STIR_THROTTLE while already ticking: timestamp stays throttled.
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.simulate_mouse_move(point(px(25.0), px(25.0)), None, Modifiers::none());
        assert_eq!(
            scene.read_with(cx, |s, _| s.stirred),
            initial_stir,
            "pointer moves within STIR_THROTTLE do not update entity"
        );
        // Move past STIR_THROTTLE while active: refreshes stirred timestamp.
        cx.executor().advance_clock(super::STIR_THROTTLE);
        cx.simulate_mouse_move(point(px(30.0), px(30.0)), None, Modifiers::none());
        assert!(
            scene.read_with(cx, |s, _| s.stirred) > initial_stir,
            "pointer move past STIR_THROTTLE refreshes stirred"
        );

        // Let the scene settle to rest, deactivate the window, and move over it.
        cx.executor().advance_clock(IDLE + Duration::from_secs(1));
        draw(cx);
        assert!(!scene.read_with(cx, |s, _| s.is_ticking()));
        cx.deactivate_window();
        cx.simulate_mouse_move(point(px(40.0), px(40.0)), None, Modifiers::none());
        draw(cx);
        assert!(
            !scene.read_with(cx, |s, _| s.is_ticking()),
            "inactive window hover must not wake resting SelectionScene"
        );
    }
}
