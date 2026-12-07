//! The main window: Home and Settings in one window, as Snipping Tool shows its settings.
//! Home's "…" menu (or the tray's Settings) turns the window to Settings; the back button
//! above Settings' navigation, Esc and Alt+Left turn it back to Home. Each view is made the
//! first time it shows and kept after, so Settings keeps its page and its state.
//!
//! A turn is Fluent's drill in (to Settings) or drill out (back to Home), as Windows 11
//! Settings moves between pages ([`crate::widgets::drill`]): Settings grows from 0.96 to its
//! own size as it fades in while Home grows on to 1.04 and fades out ([`VIEW_OUT`],
//! accelerate); coming back, Settings shrinks away and Home settles from 1.04. The view that
//! comes settles over [`VIEW_IN`] (decelerate), and on the way in Settings' navigation and
//! rows rise into place one after the other. The window glides meanwhile from one view's
//! size to the other's on the same span and curve ([`RESIZE`]), its top-left kept where it is
//! unless the window would leave its monitor's work area, so frame and content move as one.
//! Each view keeps the size the user gave it while the window lives; a maximised window
//! stays as it is. With Windows' animation effects off, the turn and the size change are
//! immediate.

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
use crate::settings::{BACK, BACK_SELECTOR, SettingsWindow, is_nav_minimal};
use crate::theme::palette;
use crate::widgets::drill::{self, Drill, Pose};
use crate::widgets::motion::decelerate_at;
use crate::widgets::title_bar::{NATIVE_CAPTION, TITLE_BAR_HEIGHT, TitleBar};
use crate::widgets::tooltip::tip_trail;
use crate::{Open, Page};

/// How long the view that comes takes to settle in.
pub const VIEW_IN: Duration = drill::ENTER;
/// How long the view left takes to go.
pub const VIEW_OUT: Duration = drill::LEAVE;
/// How long the window takes to change size: as long as the view that comes, on the same
/// curve.
pub const RESIZE: Duration = VIEW_IN;

/// The window's size glides frame by frame (`SetWindowPos` each frame). Were that to show
/// tearing or flicker, `false` changes the size in one step once the view left has faded
/// out ([`VIEW_OUT`]).
const GLIDE_SIZE: bool = true;

/// The window's title while it shows Settings (Narrator reads it).
pub const SETTINGS_TITLE: &str = "Facet Settings";
/// The window's title while it shows Home.
pub const HOME_TITLE: &str = "Facet";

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
            View::Home => size(px(660.0), px(450.0)),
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

/// A turn under way: the view left going, the one shown coming.
struct Turn {
    /// The view left.
    from: View,
    drill: Drill,
    since: Instant,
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
}

/// The window changing size.
struct Glide {
    from: Area,
    to: Area,
    since: Instant,
    /// The native window, moved with `SetWindowPos`; `None` on GPUI's test platform, where
    /// GPUI's own resize sets the size.
    hwnd: Option<isize>,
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

    /// Turns the window to `view`; nothing when it shows it already.
    pub fn show(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        if view == self.view {
            return;
        }
        let from = self.view;
        let now = cx.background_executor().now();
        let motion = !cx.reduce_motion();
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
        let target_width = f32::from(self.sizes[view.ix()].width);
        let resize_will_widen = !window.is_maximized() && !window.is_fullscreen();
        let settings_width = if resize_will_widen {
            target_width
        } else {
            f32::from(window.viewport_size().width)
        };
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
                settings.update(cx, |s, cx| {
                    if made {
                        s.entered(window, cx);
                    }
                    if !is_nav_minimal(settings_width) {
                        s.focus_nav(window, cx);
                    }
                    s.drill_in(motion.then_some(now), cx);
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
        });
        window.set_window_title(view.title());
        self.resize(from, view, now, window, cx);
        cx.notify();
    }

    /// Starts the window's change from `from`'s size to `to`'s: noted, the size the user
    /// left `from` at; then a glide (at once with reduced motion). Nothing while maximised.
    fn resize(&mut self, from: View, to: View, now: Instant, window: &mut Window, cx: &App) {
        if window.is_maximized() || window.is_fullscreen() {
            self.glide = None;
            return;
        }
        let bounds = window.bounds();
        // Mid-glide, the size is not one the user chose.
        if self.glide.is_none() {
            self.sizes[from.ix()] = bounds.size;
        }
        let target = self.sizes[to.ix()];
        let native =
            crate::app::hwnd(window).and_then(|h| snip_win::client_rect(h).map(|rect| (h, rect)));
        let glide = match native {
            Some((hwnd, rect)) => {
                let scale = window.scale_factor();
                let to = snip_win::fit_work_area(
                    hwnd,
                    snip_win::ClientRect {
                        width: (f32::from(target.width) * scale).round() as i32,
                        height: (f32::from(target.height) * scale).round() as i32,
                        ..rect
                    },
                );
                let area = |r: snip_win::ClientRect| Area {
                    x: r.left as f32,
                    y: r.top as f32,
                    w: r.width as f32,
                    h: r.height as f32,
                };
                Glide {
                    from: area(rect),
                    to: area(to),
                    since: now,
                    hwnd: Some(hwnd),
                }
            }
            None => {
                let area = |s: Size<Pixels>| Area {
                    x: 0.0,
                    y: 0.0,
                    w: f32::from(s.width),
                    h: f32::from(s.height),
                };
                Glide {
                    from: area(bounds.size),
                    to: area(target),
                    since: now,
                    hwnd: None,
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

    /// The window's size for this frame, while it changes.
    fn step_glide(&mut self, now: Instant, window: &mut Window, cx: &App) {
        let Some(glide) = &self.glide else {
            return;
        };
        if cx.reduce_motion() {
            apply(glide.to, glide.hwnd, window, cx);
            self.glide = None;
            return;
        }
        let since = now.saturating_duration_since(glide.since);
        let t = (since.as_secs_f32() / RESIZE.as_secs_f32()).min(1.0);
        let done = t >= 1.0 || (!GLIDE_SIZE && since >= VIEW_OUT);
        let eased = if done {
            1.0
        } else if GLIDE_SIZE {
            decelerate_at(t)
        } else {
            0.0
        };
        if eased > 0.0 {
            apply(glide.from.lerp(glide.to, eased), glide.hwnd, window, cx);
        }
        if done {
            self.glide = None;
        } else {
            window.request_animation_frame();
        }
    }

    /// Esc and Alt+Left in Settings: dismiss an open `LeftMinimal` overlay pane first;
    /// otherwise return to Home, unless something inside took the key first (an open menu closes
    /// on Esc and keeps it) or a shortcut is being recorded.
    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        let is_esc = k.key == "escape" && k.modifiers == Modifiers::none();
        let back = is_esc || (k.key == "left" && k.modifiers == Modifiers::alt());
        if !back || self.view != View::Settings {
            return;
        }
        if let Some(settings) = &self.settings {
            if settings.read(cx).recording(cx) {
                return;
            }
            if is_esc && settings.read(cx).is_pane_open() {
                cx.stop_propagation();
                settings.update(cx, |s, cx| s.close_pane(cx));
                return;
            }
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
}

/// Moves and sizes the window to `area` (off GPUI's frame: `SetWindowPos` makes Windows
/// call back into GPUI at once, so it runs as GPUI's own resize does, as a task).
fn apply(area: Area, hwnd: Option<isize>, window: &mut Window, cx: &App) {
    match hwnd {
        Some(hwnd) => {
            let rect = snip_win::ClientRect {
                left: area.x.round() as i32,
                top: area.y.round() as i32,
                width: area.w.round() as i32,
                height: area.h.round() as i32,
            };
            cx.foreground_executor()
                .spawn(async move {
                    snip_win::set_client_rect(hwnd, rect);
                })
                .detach();
        }
        None => window.resize(size(px(area.w), px(area.h))),
    }
}

/// Converts a window-resize glide's target width back to DIPs. Native Win32 glides store
/// `Area` in physical client pixels (`(dip * scale).round()`), whereas headless test glides
/// store DIPs directly.
fn glide_target_dip_width(glide: &Glide, scale_factor: f32) -> f32 {
    if glide.hwnd.is_some() {
        glide.to.w / scale_factor.max(1.0)
    } else {
        glide.to.w
    }
}

/// `el` laid out over the window (`width` x `height` DIPs) as `pose` draws it: its box grown
/// or shrunk about the window's centre for the scale, at the pose's opacity.
fn posed(el: Div, pose: Pose, width: f32, height: f32) -> Div {
    let (x, y) = pose.insets(width, height);
    el.absolute()
        .left(px(x))
        .right(px(x))
        .top(px(y))
        .bottom(px(y))
        .opacity(pose.opacity)
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = cx.background_executor().now();
        self.step_glide(now, window, cx);
        // Where the views are in the turn: the one that comes, and the one left while it goes.
        let poses = (!cx.reduce_motion())
            .then(|| {
                self.turn.as_ref().and_then(|turn| {
                    let since = now.saturating_duration_since(turn.since);
                    (since < VIEW_IN).then(|| {
                        let out = drill::leaving(turn.drill, since).map(|pose| (turn.from, pose));
                        (drill::entering(turn.drill, since), out)
                    })
                })
            })
            .flatten();
        if poses.is_some() {
            window.request_animation_frame();
        } else {
            self.turn = None;
        }
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let body_height = (f32::from(viewport.height) - TITLE_BAR_HEIGHT).max(0.0);
        // On real Windows windows `viewport_size()` is always the client DIP width (matching
        // `Settings`); on GPUI's headless `TestPlatform`, `window.resize()` updates `bounds()`
        // without firing a viewport resize event, so fall back to `bounds().size.width` there.
        let layout_w = if crate::app::hwnd(window).is_some() {
            width
        } else {
            f32::from(window.bounds().size.width)
        };
        // While a window-size glide is still growing the window up to Settings' width, judge
        // LeftMinimal against the final DIP width so Settings doesn't flash collapsed during
        // drill-in (nor falsely stay expanded at 125%–200% DPI when `g.to.w` is in physical px).
        let scale = window.scale_factor();
        let effective_width = self
            .glide
            .as_ref()
            .filter(|_| self.view == View::Settings)
            .map_or(layout_w, |g| layout_w.max(glide_target_dip_width(g, scale)));
        if let Some(settings) = &self.settings {
            let override_w = if self.view == View::Settings {
                Some(effective_width)
            } else {
                None
            };
            settings.update(cx, |s, _| s.set_min_width_override(override_w));
        }
        let p = palette(cx);

        // Fixed 48-DIP TitleBar outside the drill-in inset pose so chrome never shifts/scales.
        let title_bar = match self.view {
            View::Home => self.home.as_ref().map(|home| {
                let strip = home.update(cx, |h, cx| h.toolbar_strip(window, cx));
                if NATIVE_CAPTION {
                    TitleBar::custom("main-title-bar-home", strip).into_any_element()
                } else {
                    strip
                }
            }),
            View::Settings => NATIVE_CAPTION.then(|| {
                let me_back = cx.weak_entity();
                let mut bar = TitleBar::new("main-title-bar-settings", "Settings").back(
                    BACK,
                    BACK_SELECTOR,
                    move |_, window, cx| {
                        let _ = me_back.update(cx, |this, cx| this.show(View::Home, window, cx));
                    },
                );
                if is_nav_minimal(effective_width)
                    && let Some(settings) = self.settings.clone()
                {
                    bar = bar.hamburger(move |_, window, cx| {
                        settings.update(cx, |s, cx| s.toggle_pane(window, cx));
                    });
                }
                bar.into_any_element()
            }),
        };

        // The view left, deaf to the pointer, under the one that comes.
        let leaving = poses.and_then(|(_, out)| out).and_then(|(view, pose)| {
            self.content(view).map(|content| {
                posed(div(), pose, width, body_height)
                    .child(content)
                    .child(div().absolute().inset_0().occlude())
            })
        });
        let turns = self.turns;
        let current = match poses {
            Some((pose, _)) => posed(div(), pose, width, body_height),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glide_target_dip_width_converts_physical_pixels_at_high_dpi() {
        let now = Instant::now();
        let native_150 = Glide {
            from: Area {
                x: 0.0,
                y: 0.0,
                w: 990.0,
                h: 660.0,
            },
            to: Area {
                x: 0.0,
                y: 0.0,
                w: 1050.0, // 700 DIP at 150 % DPI
                h: 1050.0,
            },
            since: now,
            hwnd: Some(1),
        };
        assert_eq!(glide_target_dip_width(&native_150, 1.5), 700.0);
        assert!(is_nav_minimal(glide_target_dip_width(&native_150, 1.5)));

        let native_200 = Glide {
            to: Area {
                w: 1400.0, // 700 DIP at 200 % DPI
                ..native_150.to
            },
            ..native_150
        };
        assert_eq!(glide_target_dip_width(&native_200, 2.0), 700.0);
        assert!(is_nav_minimal(glide_target_dip_width(&native_200, 2.0)));

        let headless = Glide {
            to: Area {
                w: 1000.0, // DIPs directly when hwnd is None
                ..native_150.to
            },
            hwnd: None,
            ..native_150
        };
        assert_eq!(glide_target_dip_width(&headless, 2.0), 1000.0);
    }
}
