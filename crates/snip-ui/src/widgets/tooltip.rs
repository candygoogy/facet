//! The name of an icon-only button, shown after the pointer rests on it for Windows' hover
//! time, in the renderer's tooltip look: WinUI's `DefaultToolTipStyle`, one line of 12/16
//! Caption text (Segoe UI Variable at its Small optical size) in 9 / 6 / 9 / 8 of padding
//! inside a 1-DIP edge, corners of 4, on the menus' surface. It fades in and out as
//! the renderer's tooltips do (167 ms, linear).
//!
//! GPUI shows the tooltip (its delay, its place by the pointer, when it goes) and removes it
//! at once. So each tooltip notes where it was drawn and how strongly, every frame it is
//! drawn, and the window's [`TipTrail`] (a child of each window that shows tooltips) draws a
//! copy there on the frames after GPUI drops it, fading out over the same 167 ms. With
//! Windows' "Animation effects" off it goes at once.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt as _, AnyElement, AnyView, App, AppContext as _, AvailableSpace,
    Bounds, BoxShadow, Context, Div, Element, ElementId, Global, GlobalElementId, Hsla,
    InspectorElementId, IntoElement, LayoutId, ParentElement as _, Pixels, Point, Position, Render,
    SharedString, Style, Styled as _, Task, Window, WindowId, deferred, div, px,
};

use crate::theme::{RADIUS_INNER, TypeRamp as _, palette};
use crate::widgets::motion::FAST;

/// Cached `SPI_GETMOUSEHOVERTIME` in milliseconds (`0` = not read yet).
static TIP_DELAY_MS: AtomicU64 = AtomicU64::new(0);

/// Reads Windows' mouse hover time (`SPI_GETMOUSEHOVERTIME`) and updates the cached delay.
/// Called lazily on first read and whenever a window is activated or system settings change.
pub(crate) fn refresh_tip_delay() -> Duration {
    let delay = snip_win::mouse_hover_time();
    let ms = u64::try_from(delay.as_millis()).unwrap_or(400).max(1);
    TIP_DELAY_MS.store(ms, Ordering::Relaxed);
    Duration::from_millis(ms)
}

/// How long the pointer rests before the name shows: Windows' mouse hover time, as the
/// renderer's windows wait. Cached to avoid a Win32 syscall on every render frame.
pub fn tip_delay() -> Duration {
    let cached = TIP_DELAY_MS.load(Ordering::Relaxed);
    if cached != 0 {
        Duration::from_millis(cached)
    } else {
        refresh_tip_delay()
    }
}

/// How long a tooltip takes to come and to go: the renderer's 167 ms (`TIP`), linear.
pub const TIP_FADE: Duration = FAST;

/// Warm handoff window after a tooltip is shown: moving onto an adjacent control within this
/// span opens the next tooltip right away with no fade-in lag, then cools back to [`tip_delay`].
pub const TIP_WARM_WINDOW: Duration = Duration::from_millis(320);

/// Near-instant show delay while another tooltip in the same window is warm.
pub const TIP_WARM_DELAY: Duration = Duration::from_millis(16);

/// Context-aware tooltip show delay: [`TIP_WARM_DELAY`] while a tooltip in `window` is
/// currently open or just dismissed within [`TIP_WARM_WINDOW`], otherwise [`tip_delay`].
pub(crate) fn tip_delay_in(window: &Window, cx: &App) -> Duration {
    if is_warm_in(window, cx) {
        TIP_WARM_DELAY
    } else {
        tip_delay()
    }
}

/// Above every other deferred layer of a window (menus, pop-ups), as GPUI's own tooltip.
const TRAIL_PRIORITY: usize = 1 << 16;

/// Maximum width of a tooltip (`ToolTipMaxWidth` in WinUI 3).
const TIP_MAX_WIDTH: f32 = 320.0;

/// The tooltip's look, saying `text`.
fn body(text: SharedString, cx: &App) -> Div {
    let p = palette(cx);
    let shadow_alpha = if p.dark { 0.26 } else { 0.14 };
    div()
        .max_w(px(TIP_MAX_WIDTH))
        .pl(px(9.0))
        .pr(px(9.0))
        .pt(px(6.0))
        .pb(px(8.0))
        .rounded(px(RADIUS_INNER))
        .bg(p.fly)
        .border_1()
        .border_color(p.flyout_stroke)
        .when(!p.high_contrast, |this| {
            this.shadow(vec![
                BoxShadow::new(px(0.0), px(4.0), Hsla::black().opacity(shadow_alpha))
                    .blur_radius(px(8.0)),
            ])
        })
        .type_caption()
        .text_color(p.text)
        .child(text)
}

/// A tooltip saying one line.
pub struct Tip {
    text: SharedString,
    /// How far its fade-in has got, from 0 to 1.
    shown: Rc<Cell<f32>>,
    /// Flipped to `false` in [`Drop`] the moment GPUI removes this tooltip view, letting
    /// [`TipTrail::prepaint`] skip speculative duplicate layout on every open frame.
    alive: Rc<Cell<bool>>,
    /// True when opened during a warm handoff from an adjacent tooltip: skips fade-in.
    instant: bool,
}

impl Drop for Tip {
    fn drop(&mut self) {
        self.alive.set(false);
    }
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = Rc::clone(&self.shown);
        let noted = Rc::clone(&self.shown);
        let alive = Rc::clone(&self.alive);
        let text = self.text.clone();
        let tip_body = if self.instant {
            shown.set(1.0);
            body(self.text.clone(), cx).into_any_element()
        } else {
            body(self.text.clone(), cx)
                .with_animation("tip-in", Animation::new(TIP_FADE), move |this, t| {
                    shown.set(t);
                    this.opacity(t)
                })
                .into_any_element()
        };
        // GPUI prepaints a tooltip only on the frames it draws it: that is when it is noted.
        div()
            .child(tip_body)
            .on_children_prepainted(move |bounds, window, cx| {
                if let Some(b) = bounds.first() {
                    note_drawn(
                        text.clone(),
                        b.origin,
                        noted.get(),
                        Rc::clone(&alive),
                        window,
                        cx,
                    );
                }
            })
    }
}

fn is_warm_in(window: &Window, cx: &App) -> bool {
    let id = window.window_handle().window_id();
    let now = cx.background_executor().now();
    cx.try_global::<Trail>()
        .is_some_and(|t| t.is_warm_in(id, now))
}

/// What builds the tooltip saying `text`, for an element's `tooltip`.
pub(crate) fn tip(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |window, cx| {
        let instant = is_warm_in(window, cx);
        cx.new(|_| Tip {
            text: text.clone(),
            shown: Rc::new(Cell::new(if instant { 1.0 } else { 0.0 })),
            alive: Rc::new(Cell::new(true)),
            instant,
        })
        .into()
    }
}

/// The last tooltip drawn, in one window (only one shows at a time, under the pointer).
struct Last {
    window: WindowId,
    text: SharedString,
    origin: Point<Pixels>,
    /// How strongly it was drawn (its fade-in may not have ended).
    opacity: f32,
    /// True while GPUI still holds the live [`Tip`] entity; flipped to `false` on [`Tip::drop`].
    alive: Rc<Cell<bool>>,
    /// GPUI drew it in the frame being drawn.
    drawn: bool,
    /// When GPUI stopped drawing it.
    gone_at: Option<Instant>,
}

impl Last {
    /// How strongly its copy shows at `now`, `None` once it has faded away.
    fn fading(&self, now: Instant) -> Option<f32> {
        let Some(gone_at) = self.gone_at else {
            return Some(self.opacity);
        };
        let left = (1.0
            - now.saturating_duration_since(gone_at).as_secs_f32() / TIP_FADE.as_secs_f32())
        .clamp(0.0, 1.0);
        (left > 0.0).then_some((self.opacity * left).clamp(0.0, 1.0))
    }
}

/// The app's last tooltip, how strongly a tooltip was last drawn in which window, and the
/// warm-handoff deadline for consecutive adjacent hovers.
#[derive(Default)]
struct Trail {
    last: Option<Last>,
    painted: Option<(WindowId, f32)>,
    warm_until: Option<(WindowId, Instant)>,
    cool_task: Option<Task<()>>,
}

impl Trail {
    fn is_warm_in(&self, window: WindowId, now: Instant) -> bool {
        self.last
            .as_ref()
            .is_some_and(|l| l.window == window && l.gone_at.is_none() && l.alive.get())
            || self
                .warm_until
                .is_some_and(|(w, until)| w == window && now < until)
    }
}

impl Global for Trail {}

fn note_drawn(
    text: SharedString,
    origin: Point<Pixels>,
    opacity: f32,
    alive: Rc<Cell<bool>>,
    window: &mut Window,
    cx: &mut App,
) {
    let id = window.window_handle().window_id();
    let now = cx.background_executor().now();
    let trail = cx.default_global::<Trail>();
    trail.last = Some(Last {
        window: id,
        text,
        origin,
        opacity,
        alive,
        drawn: true,
        gone_at: None,
    });
    trail.warm_until = Some((id, now + TIP_WARM_WINDOW));
    trail.cool_task = None;
}

/// How strongly a tooltip shows in `window`, as last drawn (GPUI's own, or its copy fading
/// out): `None` when none shows.
pub fn tip_opacity(window: &Window, cx: &App) -> Option<f32> {
    let id = window.window_handle().window_id();
    cx.try_global::<Trail>()
        .and_then(|t| t.painted)
        .filter(|(w, _)| *w == id)
        .map(|(_, o)| o)
}

/// Where a window's tooltips fade out: a child of the window's outer element, drawn above
/// everything else in the window, taking no room.
pub(crate) fn tip_trail() -> impl IntoElement {
    deferred(TipTrail).with_priority(TRAIL_PRIORITY)
}

/// Draws the copy of a tooltip GPUI has just dropped, fading out (see the module's note).
struct TipTrail;

impl Element for TipTrail {
    type RequestLayoutState = ();
    /// The copy, laid out and placed, with how strongly it shows; the window; and whether a
    /// live tooltip was open in this window entering the frame.
    type PrepaintState = (Option<(AnyElement, f32)>, WindowId, bool);

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            position: Position::Absolute,
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    /// Runs before GPUI's own tooltip is placed: skips duplicate layout/prepaint while the live
    /// [`Tip`] entity is still alive (`gone_at.is_none() && alive`), and builds the fading copy
    /// as soon as GPUI drops the tooltip (`!alive` or `gone_at.is_some()`).
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let id = window.window_handle().window_id();
        let now = cx.background_executor().now();
        let reduced = cx.reduce_motion();
        let trail = cx.default_global::<Trail>();
        let Some(last) = trail.last.as_mut().filter(|l| l.window == id) else {
            return (None, id, false);
        };
        let was_open = last.gone_at.is_none();
        last.drawn = false;
        let still_alive = was_open && last.alive.get();
        if still_alive {
            // Live tooltip is still mounted: skip speculative duplicate layout and text shaping.
            return (None, id, true);
        }
        let shown = last.fading(now).filter(|_| !reduced);
        let Some(opacity) = shown else {
            trail.last = None;
            return (None, id, was_open);
        };
        let (text, origin) = (last.text.clone(), last.origin);
        let mut copy = body(text, cx).opacity(opacity).into_any_element();
        copy.layout_as_root(AvailableSpace::min_size(), window, cx);
        copy.prepaint_at(origin, window, cx);
        (Some((copy, opacity)), id, was_open)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        (copy, id, was_open): &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let now = cx.background_executor().now();
        let reduced = cx.reduce_motion();
        let trail = cx.default_global::<Trail>();
        let last = trail.last.as_ref().filter(|l| l.window == *id);
        let (drawn, opacity) = (last.map(|l| l.drawn), last.map_or(0.0, |l| l.opacity));
        if *was_open && drawn != Some(true) {
            let window_id = *id;
            trail.warm_until = Some((window_id, now + TIP_WARM_WINDOW));
            let task = window.spawn(cx, async move |cx| {
                cx.background_executor().timer(TIP_WARM_WINDOW).await;
                let _ = cx.update(|window, cx| {
                    let now = cx.background_executor().now();
                    let trail = cx.default_global::<Trail>();
                    if trail
                        .warm_until
                        .is_some_and(|(w, until)| w == window_id && now >= until)
                    {
                        trail.warm_until = None;
                        window.refresh();
                    }
                });
            });
            cx.default_global::<Trail>().cool_task = Some(task);
        }
        let trail = cx.default_global::<Trail>();
        let painted = match (drawn, copy.take()) {
            (Some(true), _) => Some(opacity),
            (Some(false), copy) if !reduced => {
                if let Some(last) = trail.last.as_mut() {
                    last.gone_at.get_or_insert(now);
                }
                let opacity = if let Some((mut copy, fade)) = copy {
                    copy.paint(window, cx);
                    fade
                } else {
                    opacity
                };
                window.request_animation_frame();
                Some(opacity)
            }
            (Some(false), _) => {
                trail.last = None;
                None
            }
            (None, _) => None,
        };
        let trail = cx.default_global::<Trail>();
        if painted.is_some() || trail.painted.is_some_and(|(w, _)| w == *id) {
            trail.painted = painted.map(|o| (*id, o));
        }
    }
}
