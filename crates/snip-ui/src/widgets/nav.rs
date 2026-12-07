//! The navigation of a window with pages, as Windows 11 Settings (WinUI 3 NavigationView)
//! draws it on the Mica: a Segoe Fluent glyph and the page's name per item, each item
//! cross-fading its own subtle fill over 83 ms, with Windows' 3×16 vertical accent indicator
//! pill ([`NavPill`]) travelling in WinUI 3's 600 ms two-phase stretch-and-snap motion.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, ClickEvent, ElementId, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, RenderOnce, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};
use gpui_base::motion::Easing;

use crate::theme::{TypeRamp as _, palette};
use crate::widgets::DebugSelector;
use crate::widgets::controls::{focus_ring, shows_focus};
use crate::widgets::icon::{Tile, glyph};
use crate::widgets::motion::{faded, hover_state, set_hover};

/// An item's height (`NavigationViewItem` min height).
pub const NAV_ITEM_HEIGHT: f32 = 36.0;
/// The space between items (WinUI `4,2` item margins give a 40-DIP pitch).
pub const NAV_ITEM_GAP: f32 = 4.0;
/// The accent pill's width.
pub const PILL_WIDTH: f32 = 3.0;
/// The accent pill's resting height, centred on its item.
pub const PILL_HEIGHT: f32 = 16.0;
/// The accent pill's corner radius.
pub const PILL_RADIUS: f32 = 2.0;

/// Total duration of WinUI 3's two-phase NavigationView selection indicator animation.
pub const PILL_DURATION: Duration = Duration::from_millis(600);
/// Phase 1 (`0–200 ms`): leading edge accelerates to the destination while trailing holds.
pub const PILL_PHASE_1: Duration = Duration::from_millis(200);
/// Phase 2 (`200–600 ms`): trailing edge decelerates to the destination while leading holds.
pub const PILL_PHASE_2: Duration = Duration::from_millis(400);

/// WinUI 3 `NavigationView.cpp` phase 1 spline (`c_frame1point1/2`): `cubic-bezier(0.9, 0.1, 1.0, 0.2)`.
fn pill_phase_1_ease(u: f32) -> f32 {
    Easing::CubicBezier {
        x1: 0.9,
        y1: 0.1,
        x2: 1.0,
        y2: 0.2,
    }
    .sample(u.clamp(0.0, 1.0))
}

/// WinUI 3 `NavigationView.cpp` phase 2 spline (`c_frame2point1/2`): `cubic-bezier(0.1, 0.9, 0.2, 1.0)`.
fn pill_phase_2_ease(u: f32) -> f32 {
    Easing::CubicBezier {
        x1: 0.1,
        y1: 0.9,
        x2: 0.2,
        y2: 1.0,
    }
    .sample(u.clamp(0.0, 1.0))
}

/// Vertical offset of item `index` (from 0) inside the navigation list.
pub fn item_top(index: usize) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    {
        index as f32 * (NAV_ITEM_HEIGHT + NAV_ITEM_GAP)
    }
}

/// Resting `(top, bottom)` edges of the accent pill beside item `index`.
pub fn pill_rest_edges(index: usize) -> (f32, f32) {
    let top = item_top(index) + (NAV_ITEM_HEIGHT - PILL_HEIGHT) / 2.0;
    (top, top + PILL_HEIGHT)
}

/// Evaluates WinUI 3's exact 600 ms two-phase selection pill edges `(top, bottom)` at elapsed
/// time `t` travelling from item `from` to item `to` (`NavigationView.cpp:2410-2469`).
///
/// - `0–200 ms`: leading edge moves on `cubic-bezier(0.9, 0.1, 1.0, 0.2)` while the trailing
///   edge holds still.
/// - `200–600 ms`: leading edge holds at the destination while the trailing edge moves on
///   `cubic-bezier(0.1, 0.9, 0.2, 1.0)`.
pub fn pill_edges(t: Duration, from: usize, to: usize) -> (f32, f32) {
    pill_edges_between(t, pill_rest_edges(from), pill_rest_edges(to))
}

/// Evaluates the two-phase selection pill edges `(top, bottom)` at elapsed time `t` from
/// arbitrary starting edges `from` (including a stretched mid-flight reversal) to `to`.
pub fn pill_edges_between(t: Duration, from: (f32, f32), to: (f32, f32)) -> (f32, f32) {
    if (from.0 - to.0).abs() < 1e-4 && (from.1 - to.1).abs() < 1e-4 {
        return to;
    }
    if t.is_zero() {
        return from;
    }
    if t >= PILL_DURATION {
        return to;
    }

    let phase1_secs = PILL_PHASE_1.as_secs_f32();
    let phase2_secs = PILL_PHASE_2.as_secs_f32();
    let elapsed = t.as_secs_f32();

    let (lead_u, trail_u) = if elapsed <= phase1_secs {
        (pill_phase_1_ease(elapsed / phase1_secs), 0.0)
    } else {
        (
            1.0,
            pill_phase_2_ease((elapsed - phase1_secs) / phase2_secs),
        )
    };

    let from_mid = from.0 + from.1;
    let to_mid = to.0 + to.1;
    if to_mid > from_mid {
        // Moving down: bottom leads, top trails.
        let top = from.0 + (to.0 - from.0) * trail_u;
        let bot = from.1 + (to.1 - from.1) * lead_u;
        (top.min(bot), top.max(bot))
    } else if to_mid < from_mid {
        // Moving up: top leads, bottom trails.
        let top = from.0 + (to.0 - from.0) * lead_u;
        let bot = from.1 + (to.1 - from.1) * trail_u;
        (top.min(bot), top.max(bot))
    } else {
        // Symmetric contraction when a stretched pill reverses onto its exact midpoint.
        let u = pill_phase_2_ease(elapsed / PILL_DURATION.as_secs_f32());
        let top = from.0 + (to.0 - from.0) * u;
        let bot = from.1 + (to.1 - from.1) * u;
        (top.min(bot), top.max(bot))
    }
}

/// State of [`NavPill`]'s two-phase animation, kept across frames and supporting mid-flight
/// reversals and instant reduced-motion jumps.
#[derive(Clone, Copy, Debug)]
struct PillAnimState {
    target: usize,
    from: (f32, f32),
    to: (f32, f32),
    started: Option<Instant>,
}

impl PillAnimState {
    fn at(index: usize) -> Self {
        let edges = pill_rest_edges(index);
        Self {
            target: index,
            from: edges,
            to: edges,
            started: None,
        }
    }

    fn current_edges(&self, now: Instant) -> (f32, f32) {
        match self.started {
            Some(started) => {
                pill_edges_between(now.saturating_duration_since(started), self.from, self.to)
            }
            None => self.to,
        }
    }

    /// Updates the target item and returns `((top, bottom), animating)`.
    fn step(&mut self, index: usize, now: Instant, reduce_motion: bool) -> ((f32, f32), bool) {
        if self.target != index {
            let dest = pill_rest_edges(index);
            if reduce_motion {
                self.target = index;
                self.from = dest;
                self.to = dest;
                self.started = None;
                return (dest, false);
            }
            let current = self.current_edges(now);
            self.target = index;
            self.from = current;
            self.to = dest;
            self.started = Some(now);
        }

        if let Some(started) = self.started {
            if reduce_motion {
                self.from = self.to;
                self.started = None;
                return (self.to, false);
            }
            let elapsed = now.saturating_duration_since(started);
            if elapsed >= PILL_DURATION {
                self.from = self.to;
                self.started = None;
                return (self.to, false);
            }
            return (pill_edges_between(elapsed, self.from, self.to), true);
        }

        (self.to, false)
    }
}

/// What choosing an item does.
type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// One page in the navigation.
#[derive(IntoElement)]
pub struct NavItem {
    id: ElementId,
    tile: Tile,
    label: SharedString,
    selected: bool,
    focus: FocusHandle,
    selector: Option<DebugSelector>,
    on_click: Option<ClickHandler>,
}

impl NavItem {
    /// The item for `label`, its tile `tile`, focused through `focus` (kept by the window, so
    /// the arrow keys can move between items).
    pub fn new(
        id: impl Into<ElementId>,
        tile: Tile,
        label: impl Into<SharedString>,
        focus: &FocusHandle,
    ) -> NavItem {
        NavItem {
            id: id.into(),
            tile,
            label: label.into(),
            selected: false,
            focus: focus.clone(),
            selector: None,
            on_click: None,
        }
    }

    /// The page shown.
    pub fn selected(mut self, selected: bool) -> NavItem {
        self.selected = selected;
        self
    }

    /// Found by tests under `selector`.
    pub fn test_selector(mut self, selector: impl Into<SharedString>) -> NavItem {
        self.selector = Some(DebugSelector::Text(selector.into()));
        self
    }

    /// Prefixed test selector (`<prefix><body>`), formatted lazily inside `debug_selector`.
    pub(crate) fn prefixed_selector(mut self, prefix: &'static str, body: &'static str) -> NavItem {
        self.selector = Some(DebugSelector::Prefixed(prefix, body));
        self
    }

    /// What a click (or Space or Enter) does.
    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> NavItem {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for NavItem {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let focus = self.focus.tab_stop(true);
        let show_ring = shows_focus(&focus, window);
        let selected = self.selected;
        let hover = hover_state(&self.id, window, cx);
        let hovered = *hover.read(cx);
        // WinUI 3 NavigationViewItem per-item fills (83 ms brush fade):
        // rest transparent · hover Secondary · pressed Tertiary ·
        // selected Secondary · selected+hover Tertiary · selected+pressed Secondary.
        let rest_or_hover = match (selected, hovered) {
            (false, false) => p.subtle_hover.opacity(0.0),
            (false, true) | (true, false) => p.subtle_hover,
            (true, true) => p.subtle_pressed,
        };
        let fill = faded(&self.id, "nav-fill", rest_or_hover, window, cx);
        let pressed_fill = if selected {
            p.subtle_hover
        } else {
            p.subtle_pressed
        };
        // In Windows High Contrast, selected/hovered/pressed items carry `COLOR_HIGHLIGHT`,
        // so foreground text and icon must switch to `COLOR_HIGHLIGHTTEXT` (`p.on_accent`).
        let highlighted = p.high_contrast && (selected || hovered);
        let fg = if highlighted { p.on_accent } else { p.text };
        let pressed_fg = if p.high_contrast {
            p.on_accent
        } else {
            p.text_secondary
        };
        let label_selector = self.selector.clone();
        let icon_selector = self.selector.clone();
        div()
            .id(self.id)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(16.0))
            .h(px(NAV_ITEM_HEIGHT))
            .pl(px(12.0))
            .pr(px(12.0))
            .rounded(px(crate::theme::RADIUS_CONTROL))
            .cursor_pointer()
            .role(Role::Tab)
            .aria_label(self.label.clone())
            .text_color(fg)
            .bg(fill)
            .on_hover(set_hover(hover))
            .active(move |s| s.bg(pressed_fill).text_color(pressed_fg))
            .track_focus(&focus)
            .when_some(self.selector, |this, s| {
                this.debug_selector(move || s.format())
            })
            .when_some(self.on_click, |this, f| {
                this.on_click(move |e, window, cx| f(e, window, cx))
            })
            .child(
                glyph(self.tile.glyph(), 16.0).when_some(icon_selector, |this, s| {
                    this.debug_selector(move || s.format_with(".icon"))
                }),
            )
            .child(
                div()
                    .type_body()
                    .truncate()
                    .when_some(label_selector, |this, s| {
                        this.debug_selector(move || s.format_with(".label"))
                    })
                    .child(self.label),
            )
            .when(show_ring, |this| {
                this.child(focus_ring(crate::theme::RADIUS_CONTROL, &p))
            })
    }
}

/// The accent's pill beside the chosen item: stretches over 0–200 ms as its leading edge
/// accelerates to the destination, then snaps over 200–600 ms as its trailing edge catches
/// up (WinUI 3 `NavigationView::PlayIndicatorAnimations`).
#[derive(IntoElement)]
pub struct NavPill {
    index: usize,
    selector: Option<DebugSelector>,
}

impl NavPill {
    /// The pill beside item `index` (from 0). Put it in the list's `relative` container,
    /// whose items start at its top.
    pub fn new(index: usize) -> NavPill {
        NavPill {
            index,
            selector: None,
        }
    }

    /// Found by tests under `selector`.
    pub fn test_selector(mut self, selector: impl Into<SharedString>) -> NavPill {
        self.selector = Some(DebugSelector::Text(selector.into()));
        self
    }
}

impl RenderOnce for NavPill {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let state = window.use_keyed_state(ElementId::from("nav-pill-state"), cx, |_, _| {
            PillAnimState::at(self.index)
        });
        let now = cx.background_executor().now();
        let reduced = cx.reduce_motion();
        let ((top, bot), animating) =
            state.update(cx, |anim, _| anim.step(self.index, now, reduced));
        if animating {
            window.request_animation_frame();
        }
        let height = (bot - top).max(PILL_HEIGHT);
        div().absolute().left(px(0.0)).top(px(top)).child(
            accent_pill(height, &p).when_some(self.selector, |this, s| {
                this.debug_selector(move || s.format())
            }),
        )
    }
}

/// WinUI 3's 3-DIP vertical selection indicator pill in Windows' accent colour.
fn accent_pill(height: f32, p: &crate::theme::Palette) -> gpui::Div {
    div()
        .w(px(PILL_WIDTH))
        .h(px(height))
        .rounded(px(PILL_RADIUS))
        .bg(p.accent)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use gpui::{
        AppContext as _, Context, FocusHandle, IntoElement, Modifiers, Render, TestAppContext,
        VisualTestContext, Window, div, prelude::*, px,
    };
    use gpui_component::Root;

    use super::{
        NAV_ITEM_GAP, NAV_ITEM_HEIGHT, NavItem, NavPill, PILL_DURATION, PILL_HEIGHT, PILL_RADIUS,
        PILL_WIDTH, PillAnimState, item_top, pill_edges, pill_rest_edges,
    };
    use crate::widgets::icon::Tile;

    #[test]
    fn nav_metrics_match_winui_3_spec() {
        assert_eq!(NAV_ITEM_HEIGHT, 36.0);
        assert_eq!(NAV_ITEM_GAP, 4.0);
        assert_eq!(item_top(0), 0.0);
        assert_eq!(item_top(1), 40.0);
        assert_eq!(item_top(2), 80.0);
        assert_eq!(PILL_WIDTH, 3.0);
        assert_eq!(PILL_HEIGHT, 16.0);
        assert_eq!(PILL_RADIUS, 2.0);
        assert_eq!(pill_rest_edges(0), (10.0, 26.0));
        assert_eq!(pill_rest_edges(2), (90.0, 106.0));
    }

    #[test]
    fn pill_edges_follows_winui_600ms_two_phase_down_and_up() {
        // Moving down from item 0 (10..26) to item 2 (90..106).
        assert_eq!(pill_edges(Duration::ZERO, 0, 2), (10.0, 26.0));

        // At 100 ms (mid phase 1): trailing edge (top) holds at 10, leading edge (bottom) accelerates.
        let (t100, b100) = pill_edges(Duration::from_millis(100), 0, 2);
        assert_eq!(t100, 10.0, "trailing edge holds during 0..200 ms");
        assert!(
            b100 > 26.0 && b100 < 106.0,
            "leading edge moving at 100 ms: {b100}"
        );
        // Phase 1 spline (0.9, 0.1, 1.0, 0.2) is slow-start accelerate, so < midpoint at 50%.
        assert!(b100 < 66.0, "phase 1 accelerates slowly first: {b100}");

        // At 200 ms (end of phase 1): stretched to span both items (10..106).
        let (t200, b200) = pill_edges(Duration::from_millis(200), 0, 2);
        assert!((t200 - 10.0).abs() < 1e-4, "top still at start: {t200}");
        assert!(
            (b200 - 106.0).abs() < 1e-4,
            "bottom reached destination: {b200}"
        );

        // At 400 ms (mid phase 2): leading edge holds at 106, trailing edge strongly decelerates.
        let (t400, b400) = pill_edges(Duration::from_millis(400), 0, 2);
        assert_eq!(b400, 106.0, "leading edge holds during 200..600 ms");
        assert!(
            t400 > 50.0 && t400 < 90.0,
            "phase 2 decelerates fast past midpoint: {t400}"
        );

        // At 600 ms (done): settled at destination (90..106).
        assert_eq!(pill_edges(Duration::from_millis(600), 0, 2), (90.0, 106.0));

        // Moving up from item 2 (90..106) to item 0 (10..26): top leads, bottom trails.
        assert_eq!(pill_edges(Duration::ZERO, 2, 0), (90.0, 106.0));
        let (ut100, ub100) = pill_edges(Duration::from_millis(100), 2, 0);
        assert_eq!(ub100, 106.0, "trailing bottom holds during 0..200 ms");
        assert!(ut100 < 90.0 && ut100 > 10.0, "leading top moving: {ut100}");
        let (ut200, ub200) = pill_edges(Duration::from_millis(200), 2, 0);
        assert!((ut200 - 10.0).abs() < 1e-4);
        assert!((ub200 - 106.0).abs() < 1e-4);
        let (ut400, ub400) = pill_edges(Duration::from_millis(400), 2, 0);
        assert_eq!(ut400, 10.0);
        assert!(
            ub400 > 26.0 && ub400 < 66.0,
            "trailing bottom snapped: {ub400}"
        );
        assert_eq!(pill_edges(Duration::from_millis(600), 2, 0), (10.0, 26.0));
    }

    #[test]
    fn pill_mid_flight_reversal_and_reduce_motion() {
        let t0 = Instant::now();
        let mut anim = PillAnimState::at(0);

        // Cold start: resting, not animating.
        let (e0, active0) = anim.step(0, t0, false);
        assert_eq!(e0, (10.0, 26.0));
        assert!(!active0);

        // Start moving 0 -> 3 (10..26 -> 130..146).
        let (e_start, active) = anim.step(3, t0, false);
        assert_eq!(e_start, (10.0, 26.0));
        assert!(active);

        // At 200 ms, pill spans 10..146.
        let t200 = t0 + Duration::from_millis(200);
        let (e200, active) = anim.step(3, t200, false);
        assert!((e200.0 - 10.0).abs() < 1e-3 && (e200.1 - 146.0).abs() < 1e-3);
        assert!(active);

        // Reverse mid-flight to item 1 (50..66): restarts cleanly from current edges without jumping.
        let (e_rev0, active) = anim.step(1, t200, false);
        assert!((e_rev0.0 - e200.0).abs() < 1e-3 && (e_rev0.1 - e200.1).abs() < 1e-3);
        assert!(active);

        // Settles at item 1 after 600 ms and stops animating.
        let (e_done, active_done) = anim.step(1, t200 + PILL_DURATION, false);
        assert_eq!(e_done, pill_rest_edges(1));
        assert!(!active_done);

        // Reduce motion jumps instantaneously without requesting frames.
        let (e_rm, active_rm) = anim.step(3, t200 + PILL_DURATION, true);
        assert_eq!(e_rm, pill_rest_edges(3));
        assert!(!active_rm);
    }

    struct NavHost {
        selected: usize,
        focus: Vec<FocusHandle>,
    }

    impl Render for NavHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let tiles = [Tile::General, Tile::Shortcuts, Tile::Screenshots];
            let labels = ["General", "Shortcuts", "Screenshots"];
            let selectors = ["nav-0", "nav-1", "nav-2"];
            div().w(px(280.0)).px(px(4.0)).child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(NAV_ITEM_GAP))
                    .children((0..3).map(|ix| {
                        NavItem::new(("item", ix), tiles[ix], labels[ix], &self.focus[ix])
                            .selected(ix == self.selected)
                            .test_selector(selectors[ix])
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected = ix;
                                cx.notify();
                            }))
                    }))
                    .child(NavPill::new(self.selected).test_selector("nav-pill")),
            )
        }
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    #[gpui::test]
    fn nav_item_geometry_pill_and_two_phase_switch(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(|cx| cx.set_reduce_motion(false));
        let mut host_entity = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let host = cx.new(|cx| NavHost {
                selected: 0,
                focus: (0..3).map(|_| cx.focus_handle()).collect(),
            });
            host_entity = Some(host.clone());
            Root::new(host, window, cx)
        });
        draw(cx);

        // Verify item height = 36, pitch = 40, icon x = 12, label x = 44, pill 3×16.
        let b0 = cx.debug_bounds("nav-0").unwrap_or_else(|| panic!("nav-0"));
        let b1 = cx.debug_bounds("nav-1").unwrap_or_else(|| panic!("nav-1"));
        let b2 = cx.debug_bounds("nav-2").unwrap_or_else(|| panic!("nav-2"));
        assert_eq!(f32::from(b0.size.height), 36.0);
        assert_eq!(f32::from(b1.top() - b0.top()), 40.0);
        assert_eq!(f32::from(b2.top() - b1.top()), 40.0);

        let icon0 = cx
            .debug_bounds("nav-0.icon")
            .unwrap_or_else(|| panic!("nav-0.icon"));
        let label0 = cx
            .debug_bounds("nav-0.label")
            .unwrap_or_else(|| panic!("nav-0.label"));
        assert_eq!(f32::from(icon0.left() - b0.left()), 12.0);
        assert_eq!(f32::from(label0.left() - b0.left()), 44.0);

        let pill0 = cx
            .debug_bounds("nav-pill")
            .unwrap_or_else(|| panic!("nav-pill"));
        assert_eq!(f32::from(pill0.size.width), 3.0);
        assert_eq!(f32::from(pill0.size.height), 16.0);
        assert_eq!(f32::from(pill0.top() - b0.top()), 10.0);

        // Click item 2: at 200 ms pill stretches to span items 0..2; at 600 ms settles on 2.
        cx.simulate_click(b2.center(), Modifiers::default());
        draw(cx);
        if let Some(host) = &host_entity {
            assert_eq!(cx.read(|cx| host.read(cx).selected), 2);
        }
        cx.executor().advance_clock(Duration::from_millis(200));
        draw(cx);
        let pill_stretched = cx
            .debug_bounds("nav-pill")
            .unwrap_or_else(|| panic!("stretched pill"));
        assert!(
            f32::from(pill_stretched.size.height) > 90.0,
            "pill stretched at 200 ms: {:?}",
            pill_stretched.size.height
        );

        // Rapid mid-flight reversal to item 1, then settle over 600 ms.
        cx.simulate_click(b1.center(), Modifiers::default());
        draw(cx);
        cx.executor().advance_clock(Duration::from_millis(650));
        draw(cx);
        if let Some(host) = &host_entity {
            assert_eq!(cx.read(|cx| host.read(cx).selected), 1);
        }
        let pill1 = cx
            .debug_bounds("nav-pill")
            .unwrap_or_else(|| panic!("settled pill on 1"));
        assert_eq!(f32::from(pill1.size.height), 16.0);
        assert_eq!(f32::from(pill1.top() - b1.top()), 10.0);
    }
}
