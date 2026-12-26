//! The main window: Home and Settings in one window, as Snipping Tool shows its settings.
//! Home's "…" menu (or the tray's Settings) turns the window to Settings; the back button
//! above Settings' navigation, Esc and Alt+Left turn it back to Home. Each view is made the
//! first time it shows and kept after, so Settings keeps its page and its state.
//!
//! A turn follows the one rule of a view giving way to another ([`crate::widgets::drill`]),
//! the same as a page change in Settings:
//! - The Win32 frame resizes in a single `SWP_NOCOPYBITS` step at the start of the turn so the
//!   entire 250 ms drill choreography runs at a locked 240 fps on a stable swap chain and Mica
//!   Alt backdrop (zero per-frame `SetWindowPos`, `ResizeBuffers`, or double-render churn).
//! - Neither view ever fakes scale by squeezing layout insets: during a turn each view holds its
//!   settled target dimensions so Settings cards never re-wrap and Home's stage never shifts
//!   while dissolving.
//! - The two views start together and cross-fade over [`VIEW_FADE`] (83 ms, linear and
//!   complementary) while the view that comes rises 8 DIPs into place over 200 ms (Home as a
//!   whole; Settings' navigation and page, so its layer stays flush with the title bar),
//!   alongside a unified, continuous 32-DIP [`TitleBar`] morph (gliding the Facet icon as
//!   Back enters/exits and cross-fading `"Facet"` <-> `"Settings"`). The view that comes takes
//!   the pointer and the keys at once.
//! - Mid-flight interruptions (pressing Back, Esc or Alt+Left before a turn finishes) go on
//!   from the strengths, places and title-bar progress on the screen, without snapping or
//!   losing user sizes.
//! - Each view keeps the size the user gave it while the window lives; a maximised window
//!   stays as it is. With Windows' animation effects off, the turn and resize are immediate.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Div, Entity, InteractiveElement as _, IntoElement,
    KeyDownEvent, Modifiers, ParentElement as _, Pixels, Render, Size, Styled as _, Subscription,
    Task, Window, div, px, size,
};

use crate::client::{CoreLink, SettingsStore};
use crate::home::Home;
use crate::settings::{BACK, BACK_SELECTOR, SettingsWindow};
use crate::theme::palette;
use crate::widgets::drill::{self, Drill, Pose, Turn as ViewTurn};
use crate::widgets::title_bar::{NATIVE_CAPTION, TITLE_BAR_HEIGHT, TitleBar};
use crate::widgets::tooltip::tip_trail;
use crate::{Open, Page};

/// How long the two views cross-fade (`83 ms`).
pub const VIEW_FADE: Duration = drill::CROSS_FADE;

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

/// A turn under way: the view left fading under the one shown, which rises into place, and
/// the title bar morphing between them.
struct Turn {
    views: ViewTurn<View>,
    drill: Drill,
    since: Instant,
    title_from: f32,
    had_home_more: bool,
}

/// The pose a view takes in the window for `pose`: Settings rises inside itself (its
/// navigation and page), so its layer stays flush with the title bar.
fn window_pose(view: View, pose: Pose) -> Pose {
    match view {
        View::Home => pose,
        View::Settings => Pose {
            offset_y: 0.0,
            ..pose
        },
    }
}

impl Turn {
    fn sample(&self, now: Instant) -> Option<TurnSample> {
        let elapsed = now.saturating_duration_since(self.since);
        let views = self.views.sample(now);
        if views.is_none() && elapsed >= drill::title_span(self.drill, self.title_from) {
            return None;
        }
        let (enter, leave) = views.map_or((Pose::REST, None), |v| (v.coming, v.going));
        let enter = window_pose(self.views.to, enter);
        let leave = leave.map(|(view, pose)| (view, window_pose(view, pose)));
        let title_t = drill::title_progress(self.drill, self.title_from, elapsed);
        Some((enter, leave, title_t, self.had_home_more))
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
    /// Pending single-shot native `SetWindowPos` task (replaced cleanly on rapid reversal).
    resize_task: Option<Task<()>>,
    /// True while a native `set_client_rect` task is queued and has not yet fired `WM_SIZE`.
    resize_pending: Rc<Cell<bool>>,
    /// Number of window resize steps issued across view turns (1 per size-changing turn).
    resizes: usize,
    _activation: Subscription,
    _home_obs: Option<Subscription>,
    last_home_paused: Option<Option<bool>>,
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
            resize_task: None,
            resize_pending: Rc::new(Cell::new(false)),
            resizes: 0,
            _activation: activation,
            _home_obs: None,
            last_home_paused: None,
        };
        match view {
            View::Home => {
                this.home(window, cx);
                Self::settings_ahead(window, cx);
            }
            View::Settings => {
                let settings = this.settings(true, window, cx);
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

    /// Home's content, once it has been shown.
    pub fn home_view(&self) -> Option<Entity<Home>> {
        self.home.clone()
    }

    /// Settings' content, once it has been shown.
    pub fn settings_view(&self) -> Option<Entity<SettingsWindow>> {
        self.settings.clone()
    }

    /// A turn is under way: the views and title bar are still settling.
    pub fn turning(&self) -> bool {
        self.turn.is_some()
    }

    /// The strengths of the turn's views at `now`: the view coming and the view going (`1`
    /// and `0` at rest).
    pub fn view_strengths(&self, now: Instant) -> (f32, f32) {
        match self.turn.as_ref().and_then(|t| t.sample(now)) {
            Some((enter, leave, _, _)) => (enter.opacity, leave.map_or(0.0, |(_, p)| p.opacity)),
            None => (1.0, 0.0),
        }
    }

    /// Number of window resize steps issued across view turns so far.
    pub fn resize_count(&self) -> usize {
        self.resizes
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
        let store = self
            .first_store
            .take()
            .or_else(|| {
                self.settings
                    .as_ref()
                    .map(|s| s.read(cx).store_snapshot(cx))
            })
            .unwrap_or_else(|| (self.load)());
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
        // Only notify `MainWindow` when Home's `paused` state actually changes (which the
        // title bar's `…` menu reflects if open), avoiding spurious TitleBar/MainWindow
        // rebuilds on unrelated Home notifications (mode/delay changes, scene march, scroll).
        self.last_home_paused = Some(home.read(cx).paused());
        self._home_obs = Some(cx.observe(&home, |this, home, cx| {
            let paused = home.read(cx).paused();
            if this.last_home_paused != Some(paused) {
                this.last_home_paused = Some(paused);
                cx.notify();
            }
        }));
        self.home = Some(home.clone());
        home
    }

    /// Settings, made the first time it is asked for (`shown` = `false` when pre-built
    /// hidden behind Home so Core status and registry/PowerToys checks wait for `entered`).
    fn settings(
        &mut self,
        shown: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SettingsWindow> {
        if let Some(settings) = &self.settings {
            return settings.clone();
        }
        let store = self
            .first_store
            .take()
            .or_else(|| self.home.as_ref().map(|h| h.read(cx).store_snapshot()))
            .unwrap_or_else(|| (self.load)());
        let core = Arc::clone(&self.core);
        let me = cx.weak_entity();
        let settings = cx.new(|cx| {
            let mut s = if shown {
                SettingsWindow::new(core, store, None, window, cx)
            } else {
                SettingsWindow::new_hidden(core, store, None, window, cx)
            };
            s.set_own_title_bar(false);
            s.on_back(move |window, cx| {
                let _ = me.update(cx, |this, cx| this.show(View::Home, window, cx));
            });
            s
        });
        // Nothing in `MainWindow::render` reads synchronous `SettingsWindow` state, so avoid
        // observing `settings` and triggering redundant `MainWindow` + `TitleBar` rebuilds on
        // every toggle, scroll, or status notification.
        self.settings = Some(settings.clone());
        settings
    }

    /// Makes Settings in a turn of its own once Home's first frame is on the screen (the
    /// second frame has begun), so the first turn to Settings only animates: no settings
    /// read, no model or view made inside the turn's first frame. Nothing if Settings was
    /// made meanwhile.
    fn settings_ahead(window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.weak_entity();
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, cx| {
                window
                    .spawn(cx, async move |cx| {
                        let _ = me.update_in(cx, |this, window, cx| {
                            this.settings(false, window, cx);
                        });
                    })
                    .detach();
            });
        });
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
        let shown = self.view == View::Settings;
        let settings = self.settings(shown, window, cx);
        settings.update(cx, |s, cx| s.show_page(page, cx));
    }

    /// Turns the window to `view`; nothing when it shows it already. Reversing mid-turn
    /// retargets smoothly from the live opacities and title-bar progress while resizing the
    /// window in a single step.
    pub fn show(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        if view == self.view {
            return;
        }
        let from = self.view;
        let now = cx.background_executor().now();
        let motion = !cx.reduce_motion();
        let had_home_more = self.home.is_some();
        let prev = self.turn.as_ref().filter(|_| motion);
        let active_turn = prev.and_then(|t| t.sample(now));
        let was_turning = active_turn.is_some();
        let title_from = match active_turn {
            Some((_, _, prev_title, _)) => prev_title,
            None => match from {
                View::Home => 0.0,
                View::Settings => 1.0,
            },
        };
        let views = ViewTurn::start(prev.map(|t| &t.views), from, view, 0.0, now);
        match from {
            View::Home => {
                if let Some(home) = &self.home {
                    home.update(cx, |h, cx| h.set_shown(false, window, cx));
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
                    h.set_shown(true, window, cx);
                    if made {
                        h.refresh(cx);
                    }
                    h.focus_settings(window, cx);
                });
            }
            View::Settings => {
                let made = self.settings.is_some();
                let settings = self.settings(true, window, cx);
                let rise = motion.then(|| views.rise_start());
                settings.update(cx, |s, cx| {
                    if made {
                        s.entered(window, cx);
                    }
                    s.focus_nav(window, cx);
                    s.drill_in(rise, cx);
                });
            }
        }
        self.view = view;
        self.turns += 1;
        self.turn = motion.then_some(Turn {
            views,
            drill: match view {
                View::Settings => Drill::In,
                View::Home => Drill::Out,
            },
            since: now,
            title_from,
            had_home_more,
        });
        window.set_window_title(view.title());
        self.resize(from, view, was_turning, window, cx);
        cx.notify();
    }

    /// Resizes the window to `to`'s remembered size in a single clean step, recording the size
    /// the user left `from` at when starting from rest (`!was_turning`). Nothing while maximised.
    fn resize(&mut self, from: View, to: View, was_turning: bool, window: &mut Window, cx: &App) {
        if window.is_maximized() || window.is_fullscreen() {
            self.resize_task = None;
            self.resize_pending.set(false);
            return;
        }
        let current_size = window.bounds().size;
        if !was_turning && !self.resize_pending.get() {
            self.sizes[from.ix()] = current_size;
        }
        let target = self.sizes[to.ix()];
        let native =
            crate::app::hwnd(window).and_then(|h| snip_win::client_rect(h).map(|rect| (h, rect)));
        match native {
            Some((hwnd, rect)) => {
                let scale = window.scale_factor();
                let to_rect = snip_win::fit_work_area(
                    hwnd,
                    snip_win::ClientRect {
                        width: (f32::from(target.width) * scale).round() as i32,
                        height: (f32::from(target.height) * scale).round() as i32,
                        ..rect
                    },
                );
                if to_rect == rect {
                    self.resize_task = None;
                    self.resize_pending.set(false);
                } else {
                    self.resizes += 1;
                    let pending = Rc::clone(&self.resize_pending);
                    pending.set(true);
                    self.resize_task = Some(cx.foreground_executor().spawn(async move {
                        snip_win::set_client_rect(hwnd, to_rect);
                        pending.set(false);
                    }));
                }
            }
            None => {
                self.resize_task = None;
                self.resize_pending.set(false);
                if current_size != target {
                    self.resizes += 1;
                    window.resize(target);
                }
            }
        }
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

    /// Lays out `view` at `pose` without inset scale squeezing: during a turn or queued resize
    /// each view holds its settled target dimensions so Settings cards never re-wrap and the
    /// dissolving view never jumps while fading out.
    fn view_box(
        &self,
        view: View,
        pose: Pose,
        viewport_w: f32,
        body_h: f32,
        locked: bool,
        maximized: bool,
    ) -> Div {
        let (w, h) = if !maximized && locked {
            let target = self.sizes[view.ix()];
            (
                f32::from(target.width),
                (f32::from(target.height) - TITLE_BAR_HEIGHT).max(0.0),
            )
        } else {
            (viewport_w, body_h)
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

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = cx.background_executor().now();
        let sample = (!cx.reduce_motion())
            .then(|| self.turn.as_ref().and_then(|turn| turn.sample(now)))
            .flatten();
        if sample.is_some() {
            window.request_animation_frame();
        } else {
            self.turn = None;
        }
        let maximized = window.is_maximized() || window.is_fullscreen();
        let pending_resize = self.resize_pending.get();
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let body_height = (f32::from(viewport.height) - TITLE_BAR_HEIGHT).max(0.0);
        let p = palette(cx);

        // Unified 32-DIP TitleBar across Home and Settings: stable element ID preserves caption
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
                    self.view_box(view, pose, width, body_height, true, maximized)
                        .child(content)
                        .child(div().absolute().inset_0().occlude())
                })
            });
        let turns = self.turns;
        let current = match sample {
            Some((pose, _, _, _)) => {
                self.view_box(self.view, pose, width, body_height, true, maximized)
            }
            None if !maximized && pending_resize => {
                self.view_box(self.view, Pose::REST, width, body_height, true, maximized)
            }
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
