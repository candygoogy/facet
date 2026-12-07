//! The main window: Home and Settings in one window, as Snipping Tool shows its settings.
//! Home's "…" menu (or the tray's Settings) turns the window to Settings; the back button
//! above Settings' navigation, Esc and Alt+Left turn it back to Home. Each view is made the
//! first time it shows and kept after, so Settings keeps its page and its state.
//!
//! A turn is a crisp, zero-reflow WinUI 3 drill-in (to Settings) or drill-out (back to Home)
//! ([`crate::widgets::drill`]):
//! - Neither view ever fakes scale by squeezing layout insets: Settings locks to its settled
//!   target width throughout the window resize glide so cards and descriptions never re-wrap
//!   or jump mid-flight, while Home keeps its Plane-2 stage flush edge-to-edge.
//! - The outgoing view dissolves over [`VIEW_OUT`] (`90 ms`, accelerate) while the incoming
//!   view settles over [`VIEW_IN`] (`250 ms`, [`open_at`]) alongside Settings' tight row
//!   cascade and a unified, continuous 38-DIP [`TitleBar`] morph (gliding the Facet icon as
//!   Back enters/exits and cross-fading `"Facet"` <-> `"Settings"`).
//! - Mid-flight interruptions (pressing Back, Esc or Alt+Left before a turn finishes) reverse
//!   smoothly from the live opacity, title-bar progress, and window bounds without snapping.
//! - Each view keeps the size the user gave it while the window lives; a maximised window
//!   stays as it is. With Windows' animation effects off, the turn and resize are immediate.

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Div, Entity, InteractiveElement as _, IntoElement,
    KeyDownEvent, Modifiers, ParentElement as _, Pixels, Render, Size, Styled as _, Subscription,
    Window, div, px, size,
};

use crate::client::{CoreLink, SettingsStore};
use crate::home::Home;
use crate::settings::{BACK, BACK_SELECTOR, SettingsWindow};
use crate::theme::palette;
use crate::widgets::drill::{self, Drill, Pose};
use crate::widgets::motion::open_at;
use crate::widgets::title_bar::{NATIVE_CAPTION, TITLE_BAR_HEIGHT, TitleBar};
use crate::widgets::tooltip::tip_trail;
use crate::{Open, Page};

/// How long the view that comes takes to settle in (`250 ms`).
pub const VIEW_IN: Duration = drill::ENTER;
/// How long the view left takes to dissolve (`90 ms`).
pub const VIEW_OUT: Duration = drill::LEAVE;
/// How long the window takes to change size: synchronized with [`VIEW_IN`] on [`open_at`].
pub const RESIZE: Duration = VIEW_IN;

/// The window's size glides frame by frame (`SetWindowPos` each changed pixel step). Were that
/// to show tearing or flicker, `false` changes the size in one step once the view left has
/// faded out ([`VIEW_OUT`]).
const GLIDE_SIZE: bool = true;

/// The window's title while it shows Settings (Narrator reads it).
pub const SETTINGS_TITLE: &str = "Facet Settings";
/// The window's title while it shows Home.
pub const HOME_TITLE: &str = "Facet";

/// Minimum fraction of [`RESIZE`] used when reversing a window glide mid-flight.
const MIN_GLIDE_SHARE: f32 = 0.45;

/// What the main window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// Home.
    Home,
    /// Settings.
    Settings,
}

impl View {
    /// The window's title while it shows this view.
    pub fn title(self) -> &'static str {
        match self {
            View::Home => HOME_TITLE,
            View::Settings => SETTINGS_TITLE,
        }
    }

    /// The window's size for this view until the user gives it another, in DIPs: Home's
    /// own size, Settings' Windows 11 proportions (1000 x 700).
    pub fn design_size(self) -> Size<Pixels> {
        match self {
            View::Home => size(px(660.0), px(crate::home::HOME_HEIGHT)),
            View::Settings => size(px(1000.0), px(700.0)),
        }
    }

    /// The view `open` asks for (Home for anything else).
    pub fn of(open: Open) -> View {
        match open {
            Open::Settings(_) => View::Settings,
            _ => View::Home,
        }
    }

    fn ix(self) -> usize {
        match self {
            View::Home => 0,
            View::Settings => 1,
        }
    }
}

/// The smallest the window can be made: Home's own size (Settings' navigation and a page
/// still fit).
pub fn min_size() -> Size<Pixels> {
    View::Home.design_size()
}

/// Sampled frame state of an active turn: `(entering_pose, leaving_view_and_pose, title_progress, fade_more_ghost)`.
type TurnSample = (Pose, Option<(View, Pose)>, f32, bool);

/// A turn under way: the view left dissolving, the one shown settling in, and the title bar
/// morphing between them.
struct Turn {
    /// The view left.
    from: View,
    drill: Drill,
    since: Instant,
    enter_from: f32,
    leave_from: f32,
    title_from: f32,
    had_home_more: bool,
}

impl Turn {
    fn sample(&self, now: Instant) -> Option<TurnSample> {
        let elapsed = now.saturating_duration_since(self.since);
        let span =
            drill::enter_span(self.enter_from).max(drill::title_span(self.drill, self.title_from));
        if elapsed >= span {
            return None;
        }
        let enter = drill::entering_from(self.drill, self.enter_from, elapsed);
        let leave =
            drill::leaving_from(self.drill, self.leave_from, elapsed).map(|p| (self.from, p));
        let title_t = drill::title_progress(self.drill, self.title_from, elapsed);
        Some((enter, leave, title_t, self.had_home_more))
    }
}

/// A client area: physical pixels on the screen, or (without a native window, on GPUI's
/// test platform) only a size in DIPs.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Area {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Area {
    fn lerp(self, to: Area, t: f32) -> Area {
        let l = |a: f32, b: f32| a + (b - a) * t;
        Area {
            x: l(self.x, to.x),
            y: l(self.y, to.y),
            w: l(self.w, to.w),
            h: l(self.h, to.h),
        }
    }

    fn distance(self, other: Area) -> f32 {
        (self.w - other.w)
            .hypot(self.h - other.h)
            .max((self.x - other.x).hypot(self.y - other.y))
    }

    fn to_client_rect(self) -> snip_win::ClientRect {
        snip_win::ClientRect {
            left: self.x.round() as i32,
            top: self.y.round() as i32,
            width: self.w.round() as i32,
            height: self.h.round() as i32,
        }
    }
}

/// The window changing size smoothly on [`open_at`].
struct Glide {
    from: Area,
    to: Area,
    span: Duration,
    since: Instant,
    /// The native window, moved with `SetWindowPos`; `None` on GPUI's test platform, where
    /// GPUI's own resize sets the size.
    hwnd: Option<isize>,
    /// Last rounded physical-pixel rect sent to `SetWindowPos` so high-refresh frames skip
    /// no-op Win32 syscalls during the landing tail.
    last_rect: Option<snip_win::ClientRect>,
}

impl Glide {
    fn at(&self, now: Instant) -> (Area, bool) {
        let elapsed = now.saturating_duration_since(self.since);
        let t = if self.span.is_zero() {
            1.0
        } else {
            (elapsed.as_secs_f32() / self.span.as_secs_f32()).min(1.0)
        };
        let done = t >= 1.0 || (!GLIDE_SIZE && elapsed >= VIEW_OUT);
        let eased = if done {
            1.0
        } else if GLIDE_SIZE {
            open_at(t)
        } else {
            0.0
        };
        (self.from.lerp(self.to, eased), done)
    }
}

/// Reads the settings file for a view made later.
type LoadStore = Rc<dyn Fn() -> SettingsStore>;

/// The main window's content.
pub struct MainWindow {
    core: Arc<dyn CoreLink>,
    /// The settings read for the window's first view, taken by it.
    first_store: Option<SettingsStore>,
    load: LoadStore,
    home: Option<Entity<Home>>,
    settings: Option<Entity<SettingsWindow>>,
    view: View,
    /// How many turns there have been: each one's entrance is its own animation.
    turns: usize,
    turn: Option<Turn>,
    /// Each view's size, as the user left it (DIPs).
    sizes: [Size<Pixels>; 2],
    glide: Option<Glide>,
    _activation: Subscription,
    _home_obs: Option<Subscription>,
    _settings_obs: Option<Subscription>,
}

impl MainWindow {
    /// The window's content at the view `open` asks for, with the settings in `store`;
    /// a view made later reads them through `load`. Sets the window's title.
    pub fn new(
        core: Arc<dyn CoreLink>,
        store: SettingsStore,
        load: impl Fn() -> SettingsStore + 'static,
        open: Open,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> MainWindow {
        let view = View::of(open);
        let activation = cx.observe_window_activation(window, |_, _, cx| {
            cx.notify();
        });
        let mut this = MainWindow {
            core,
            first_store: Some(store),
            load: Rc::new(load),
            home: None,
            settings: None,
            view,
            turns: 0,
            turn: None,
            sizes: [View::Home.design_size(), View::Settings.design_size()],
            glide: None,
            _activation: activation,
            _home_obs: None,
            _settings_obs: None,
        };
        match view {
            View::Home => {
                this.home(window, cx);
            }
            View::Settings => {
                let settings = this.settings(window, cx);
                settings.update(cx, |s, cx| {
                    if let Open::Settings(Some(page)) = open {
                        s.show_page(page, cx);
                    }
                    s.focus_nav(window, cx);
                });
            }
        }
        window.set_window_title(view.title());
        this
    }

    /// The view shown.
    pub fn view(&self) -> View {
        self.view
    }

    /// Settings' content, once it has been shown.
    pub fn settings_view(&self) -> Option<Entity<SettingsWindow>> {
        self.settings.clone()
    }

    /// A turn is under way: the views still move, or the window still changes size.
    pub fn turning(&self) -> bool {
        self.turn.is_some() || self.glide.is_some()
    }

    /// The size the window takes for `view` (the user's, else the view's own).
    pub fn size_for(&self, view: View) -> Size<Pixels> {
        self.sizes[view.ix()]
    }

    /// Live morph progress (`0.0` = Home, `1.0` = Settings) of the unified title bar at `now`.
    pub fn title_morph_at(&self, now: Instant, reduce_motion: bool) -> f32 {
        let rest = match self.view {
            View::Home => 0.0,
            View::Settings => 1.0,
        };
        if reduce_motion {
            return rest;
        }
        self.turn
            .as_ref()
            .and_then(|t| t.sample(now))
            .map_or(rest, |(_, _, title_t, _)| title_t)
    }

    /// Home, made the first time it is asked for.
    fn home(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<Home> {
        if let Some(home) = &self.home {
            return home.clone();
        }
        let store = self.first_store.take().unwrap_or_else(|| (self.load)());
        let core = Arc::clone(&self.core);
        let me = cx.weak_entity();
        let home = cx.new(|cx| {
            let mut h = Home::new(
                core,
                store,
                move |window, cx| {
                    let me = me.clone();
                    // Once the menu's click has been handled.
                    window.defer(cx, move |window, cx| {
                        let _ = me.update(cx, |this, cx| this.show(View::Settings, window, cx));
                    });
                },
                window,
                cx,
            );
            h.set_own_title_bar(false);
            h
        });
        self._home_obs = Some(cx.observe(&home, |_, _, cx| cx.notify()));
        self.home = Some(home.clone());
        home
    }

    /// Settings, made the first time it is asked for.
    fn settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<SettingsWindow> {
        if let Some(settings) = &self.settings {
            return settings.clone();
        }
        let store = self.first_store.take().unwrap_or_else(|| (self.load)());
        let core = Arc::clone(&self.core);
        let me = cx.weak_entity();
        let settings = cx.new(|cx| {
            let mut s = SettingsWindow::new(core, store, None, window, cx);
            s.set_own_title_bar(false);
            s.on_back(move |window, cx| {
                let _ = me.update(cx, |this, cx| this.show(View::Home, window, cx));
            });
            s
        });
        self._settings_obs = Some(cx.observe(&settings, |_, _, cx| cx.notify()));
        self.settings = Some(settings.clone());
        settings
    }

    /// What a launch's `open` asks of this window: Home, or Settings (at its page, if
    /// given).
    pub fn go(&mut self, open: Open, window: &mut Window, cx: &mut Context<Self>) {
        let view = View::of(open);
        if let Open::Settings(Some(page)) = open {
            self.show_page(page, window, cx);
        }
        self.show(view, window, cx);
    }

    /// Settings' `page`, Settings made first if need be.
    fn show_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.settings(window, cx);
        settings.update(cx, |s, cx| s.show_page(page, cx));
    }

    /// Turns the window to `view`; nothing when it shows it already. Reversing mid-turn
    /// retargets smoothly from the live opacities, title-bar progress, and window glide.
    pub fn show(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        if view == self.view {
            return;
        }
        let from = self.view;
        let now = cx.background_executor().now();
        let motion = !cx.reduce_motion();
        let had_home_more = self.home.is_some();
        let (enter_from, leave_from, title_from) = match self
            .turn
            .as_ref()
            .filter(|_| motion)
            .and_then(|t| t.sample(now))
        {
            Some((prev_enter, prev_leave, prev_title, _)) => (
                prev_leave.map_or(0.0, |(_, p)| p.opacity),
                prev_enter.opacity,
                prev_title,
            ),
            None => (
                0.0,
                1.0,
                match from {
                    View::Home => 0.0,
                    View::Settings => 1.0,
                },
            ),
        };
        match from {
            View::Home => {
                if let Some(home) = &self.home {
                    home.update(cx, |h, _| h.set_shown(false));
                }
            }
            View::Settings => {
                if let Some(settings) = &self.settings {
                    settings.update(cx, |s, cx| s.left(cx));
                }
            }
        }
        match view {
            View::Home => {
                let made = self.home.is_some();
                let home = self.home(window, cx);
                home.update(cx, |h, cx| {
                    h.set_shown(true);
                    if made {
                        h.refresh(cx);
                    }
                    h.focus_more(window, cx);
                });
            }
            View::Settings => {
                let made = self.settings.is_some();
                let settings = self.settings(window, cx);
                let stagger_start = motion.then(|| {
                    if enter_from > 0.05 {
                        now.checked_sub(drill::ENTER.mul_f32(enter_from * 0.6))
                            .unwrap_or(now)
                    } else {
                        now
                    }
                });
                settings.update(cx, |s, cx| {
                    if made {
                        s.entered(window, cx);
                    }
                    s.focus_nav(window, cx);
                    s.drill_in(stagger_start, cx);
                });
            }
        }
        self.view = view;
        self.turns += 1;
        self.turn = motion.then_some(Turn {
            from,
            drill: match view {
                View::Settings => Drill::In,
                View::Home => Drill::Out,
            },
            since: now,
            enter_from,
            leave_from,
            title_from,
            had_home_more,
        });
        window.set_window_title(view.title());
        self.resize(from, view, now, window, cx);
        cx.notify();
    }

    /// Starts the window's change from `from`'s size to `to`'s: notes the size the user
    /// left `from` at when starting from rest, or retargets smoothly from the current
    /// interpolated area when interrupted mid-glide. Nothing while maximised.
    fn resize(&mut self, from: View, to: View, now: Instant, window: &mut Window, cx: &App) {
        if window.is_maximized() || window.is_fullscreen() {
            self.glide = None;
            return;
        }
        let bounds = window.bounds();
        let interrupted = self.glide.as_ref().map(|g| (g.at(now).0, g.last_rect));
        // Mid-glide, the live window bounds are not a user-chosen view size.
        if interrupted.is_none() {
            self.sizes[from.ix()] = bounds.size;
        }
        let target = self.sizes[to.ix()];
        let full_dip_dist = {
            let a = self.sizes[0];
            let b = self.sizes[1];
            (f32::from(a.width) - f32::from(b.width))
                .hypot(f32::from(a.height) - f32::from(b.height))
                .max(1.0)
        };
        let native =
            crate::app::hwnd(window).and_then(|h| snip_win::client_rect(h).map(|rect| (h, rect)));
        let glide = match native {
            Some((hwnd, rect)) => {
                let scale = window.scale_factor();
                let area = |r: snip_win::ClientRect| Area {
                    x: r.left as f32,
                    y: r.top as f32,
                    w: r.width as f32,
                    h: r.height as f32,
                };
                let (from_area, base_rect, last_rect) = match interrupted {
                    Some((cur, prev_last)) => (cur, cur.to_client_rect(), prev_last),
                    None => (area(rect), rect, Some(rect)),
                };
                let to_rect = snip_win::fit_work_area(
                    hwnd,
                    snip_win::ClientRect {
                        width: (f32::from(target.width) * scale).round() as i32,
                        height: (f32::from(target.height) * scale).round() as i32,
                        ..base_rect
                    },
                );
                let to_area = area(to_rect);
                let full_px = (full_dip_dist * scale.max(1.0)).max(1.0);
                let share = if interrupted.is_some() {
                    (from_area.distance(to_area) / full_px).clamp(MIN_GLIDE_SHARE, 1.0)
                } else {
                    1.0
                };
                Glide {
                    from: from_area,
                    to: to_area,
                    span: RESIZE.mul_f32(share),
                    since: now,
                    hwnd: Some(hwnd),
                    last_rect,
                }
            }
            None => {
                let area = |s: Size<Pixels>| Area {
                    x: 0.0,
                    y: 0.0,
                    w: f32::from(s.width),
                    h: f32::from(s.height),
                };
                let from_area = interrupted.map_or_else(|| area(bounds.size), |(cur, _)| cur);
                let to_area = area(target);
                let share = if interrupted.is_some() {
                    (from_area.distance(to_area) / full_dip_dist).clamp(MIN_GLIDE_SHARE, 1.0)
                } else {
                    1.0
                };
                Glide {
                    from: from_area,
                    to: to_area,
                    span: RESIZE.mul_f32(share),
                    since: now,
                    hwnd: None,
                    last_rect: None,
                }
            }
        };
        if glide.from == glide.to {
            self.glide = None;
        } else if cx.reduce_motion() {
            apply(glide.to, glide.hwnd, window, cx);
            self.glide = None;
        } else {
            self.glide = Some(glide);
        }
    }

    /// Steps the window's resize glide for this frame; returns `true` when a glide was active on
    /// this frame (including its landing frame while `SetWindowPos` is still queued).
    fn step_glide(&mut self, now: Instant, window: &mut Window, cx: &App) -> bool {
        let Some(glide) = &mut self.glide else {
            return false;
        };
        if cx.reduce_motion() {
            let (to, hwnd) = (glide.to, glide.hwnd);
            self.glide = None;
            apply(to, hwnd, window, cx);
            return false;
        }
        let (area, done) = glide.at(now);
        let moved = done || GLIDE_SIZE;
        if moved {
            match glide.hwnd {
                Some(hwnd) => {
                    let rect = area.to_client_rect();
                    if glide.last_rect != Some(rect) {
                        glide.last_rect = Some(rect);
                        cx.foreground_executor()
                            .spawn(async move {
                                snip_win::set_client_rect(hwnd, rect);
                            })
                            .detach();
                    }
                }
                None => window.resize(size(px(area.w), px(area.h))),
            }
        }
        if done {
            self.glide = None;
        } else {
            window.request_animation_frame();
        }
        true
    }

    /// Esc and Alt+Left in Settings return to Home, unless something inside took the key first
    /// (an open menu closes on Esc and keeps it) or a shortcut is being recorded.
    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        let back = (k.key == "escape" && k.modifiers == Modifiers::none())
            || (k.key == "left" && k.modifiers == Modifiers::alt());
        if !back || self.view != View::Settings {
            return;
        }
        if self
            .settings
            .as_ref()
            .is_some_and(|s| s.read(cx).recording(cx))
        {
            return;
        }
        cx.stop_propagation();
        self.show(View::Home, window, cx);
    }

    /// The content of `view`, if it has been made.
    fn content(&self, view: View) -> Option<AnyElement> {
        match view {
            View::Home => self.home.clone().map(IntoElement::into_any_element),
            View::Settings => self.settings.clone().map(IntoElement::into_any_element),
        }
    }

    /// Lays out `view` at `pose` without inset scale squeezing: Settings holds its settled
    /// target dimensions while the window glides so cards and descriptions never re-wrap.
    fn view_box(
        &self,
        view: View,
        pose: Pose,
        viewport_w: f32,
        body_h: f32,
        gliding: bool,
        maximized: bool,
    ) -> Div {
        let (w, h) = match view {
            View::Home => (viewport_w, body_h),
            View::Settings if !maximized && gliding => {
                let target = self.sizes[View::Settings.ix()];
                let tw = f32::from(target.width).max(viewport_w);
                let th = (f32::from(target.height) - TITLE_BAR_HEIGHT).max(body_h);
                (tw, th)
            }
            View::Settings => (viewport_w, body_h),
        };
        div()
            .absolute()
            .left_0()
            .top(px(pose.offset_y))
            .w(px(w))
            .h(px(h))
            .opacity(pose.opacity)
    }
}

/// Moves and sizes the window to `area` (off GPUI's frame: `SetWindowPos` makes Windows
/// call back into GPUI at once, so it runs as GPUI's own resize does, as a task).
fn apply(area: Area, hwnd: Option<isize>, window: &mut Window, cx: &App) {
    match hwnd {
        Some(hwnd) => {
            let rect = area.to_client_rect();
            cx.foreground_executor()
                .spawn(async move {
                    snip_win::set_client_rect(hwnd, rect);
                })
                .detach();
        }
        None => window.resize(size(px(area.w), px(area.h))),
    }
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = cx.background_executor().now();
        let gliding = self.step_glide(now, window, cx);
        let sample = (!cx.reduce_motion())
            .then(|| self.turn.as_ref().and_then(|turn| turn.sample(now)))
            .flatten();
        if sample.is_some() {
            window.request_animation_frame();
        } else {
            self.turn = None;
        }
        let maximized = window.is_maximized() || window.is_fullscreen();
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let body_height = (f32::from(viewport.height) - TITLE_BAR_HEIGHT).max(0.0);
        let p = palette(cx);

        // Unified 38-DIP TitleBar across Home and Settings: stable element ID preserves caption
        // button states while Back, app icon, title text, and `…` morph smoothly in sync.
        let title_bar = NATIVE_CAPTION
            .then(|| match self.view {
                View::Home => self.home.as_ref().map(|home| {
                    let more = home.update(cx, |h, cx| h.title_more(cx));
                    let mut bar = TitleBar::new("main-title-bar", "Facet").trailing(more);
                    if let Some((_, _, title_t, _)) = sample {
                        bar = bar.morph(false, title_t, "Settings", false);
                    }
                    bar.into_any_element()
                }),
                View::Settings => {
                    let me_back = cx.weak_entity();
                    let mut bar = TitleBar::new("main-title-bar", "Settings").back(
                        BACK,
                        BACK_SELECTOR,
                        move |_, window, cx| {
                            let _ =
                                me_back.update(cx, |this, cx| this.show(View::Home, window, cx));
                        },
                    );
                    if let Some((_, _, title_t, had_home_more)) = sample {
                        bar = bar.morph(true, title_t, "Facet", had_home_more);
                    }
                    Some(bar.into_any_element())
                }
            })
            .flatten();

        // The view left, deaf to the pointer, dissolving cleanly under the incoming view.
        let leaving = sample
            .and_then(|(_, out, _, _)| out)
            .and_then(|(view, pose)| {
                self.content(view).map(|content| {
                    self.view_box(view, pose, width, body_height, gliding, maximized)
                        .child(content)
                        .child(div().absolute().inset_0().occlude())
                })
            });
        let turns = self.turns;
        let current = match sample {
            Some((pose, _, _, _)) => {
                self.view_box(self.view, pose, width, body_height, gliding, maximized)
            }
            None if self.view == View::Settings && !maximized && gliding => self.view_box(
                View::Settings,
                Pose::REST,
                width,
                body_height,
                gliding,
                maximized,
            ),
            None => div().relative().size_full(),
        }
        .children(self.content(self.view));
        // Each turn's view is an element of its own (fresh hover and entrance states).
        let current = if turns == 0 {
            current.into_any_element()
        } else {
            current.id(("main-view-in", turns)).into_any_element()
        };
        div()
            .id("main-window")
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .when(p.high_contrast, |this| this.bg(p.layer))
            .on_key_down(cx.listener(Self::on_key))
            .when_some(title_bar, |this, bar| this.child(bar))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .when_some(leaving, |this, leaving| this.child(leaving))
                    .child(current),
            )
            .child(tip_trail())
    }
}
