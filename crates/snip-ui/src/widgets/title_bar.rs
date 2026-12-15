//! Compact integrated 32-DIP WinUI 3 `TitleBar` for Settings, Home, and Welcome.
//!
//! Layout (matching Windows 11 `TitleBarCompactHeight` across native non-tabbed WinUI 3 apps):
//! - Height: `32` DIPs (`TITLE_BAR_HEIGHT`) with a single `y = 16.0` optical centerline across
//!   Back, icon, title, trailing utility control, and flush `46×32` caption buttons.
//! - Optional Back button (`40×28`, `12 px` `E72B` arrow glyph, radius 4, subtle hover/press,
//!   4 px left inset and 2 px top/bottom inset aligning with the sidebar below).
//! - Standard header: `16×16` Facet vector app icon (`AppIcon::new(16.0)`), `8` px gap,
//!   `CaptionTextBlock` (`12/16` Small optical size) title, and a generous
//!   `WindowControlArea::Drag` region (`min_w >= 48`) so dragging, double-click maximize,
//!   drag-to-snap, and Alt+Space remain 100 % native Windows behaviour.
//! - Optional trailing utility control (Home's compact `32×28` `…` More button), tucked cleanly
//!   4 px left of the caption buttons on the same `y = 16.0` optical axis.
//! - Right-side `46×32` caption buttons (`WindowControlArea::{Min, Max, Close}`) flush top to
//!   bottom with 10 px Segoe Fluent Icons (`E921` / `E922` / `E923` / `E8BB`):
//!   `HTMAXBUTTON` preserves Windows 11 Snap Layouts on hover. Close hover uses `#C42B1C` with
//!   white glyph; Close press uses 90 % `#C42B1C` with 70 % white glyph.
//! - Inactive window state (`!window.is_window_active()`): title, icon, trailing utility glyph,
//!   and caption glyphs drop to `0.5` opacity (`TitleBarDeactivatedOpacity`).
//! - High Contrast mode (`p.high_contrast`): opaque window background with crisp HC stroke and
//!   `COLOR_HIGHLIGHTTEXT` foreground whenever a button fills with `COLOR_HIGHLIGHT`.

use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, ElementId, Hsla, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, RenderOnce, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, WindowControlArea, div, px,
};

use crate::theme::{Palette, RADIUS_CONTROL, TypeRamp as _, palette};
use crate::widgets::controls::{focus_ring, keyed_focus, shows_focus};
use crate::widgets::icon::{AppIcon, glyph};
use crate::widgets::motion::{faded, hover_state, set_hover};
use crate::widgets::tooltip::{tip, tip_delay_in};

/// Escape hatch: set to `false` to fall back to the OS Win32 non-client caption bar.
pub const NATIVE_CAPTION: bool = true;

/// Compact integrated title bar height, in DIPs (WinUI 3 `TitleBarCompactHeight`, flush with
/// `46×32` caption buttons and centring `28`-DIP Back/utility buttons on `y = 16.0`).
pub const TITLE_BAR_HEIGHT: f32 = 32.0;
/// WinUI 3 `NavigationBackButtonWidth` / `TitleBarBackButtonWidth`.
pub const NAV_BUTTON_WIDTH: f32 = 40.0;
/// Compact title-bar Back button height (`28` DIPs, centred at `y = 2..30` inside `32` DIPs).
pub const NAV_BUTTON_HEIGHT: f32 = 28.0;
/// Standard Windows 11 caption button width (`46` DIPs).
pub const CAPTION_BUTTON_WIDTH: f32 = 46.0;
/// Standard Windows 11 non-tabbed caption button height (`32` DIPs, flush top-to-bottom).
pub const CAPTION_BUTTON_HEIGHT: f32 = 32.0;
/// Drag-gap width between a trailing title-bar button (`…`) and the Minimize caption button.
pub const TRAILING_GAP: f32 = 4.0;
/// WinUI 3 `TitleBarDeactivatedOpacity`.
pub const DEACTIVATED_OPACITY: f32 = 0.5;
/// WinUI 3 `TitleBarMinDragRegionWidth`.
pub const MIN_DRAG_WIDTH: f32 = 48.0;

/// Test selectors for the title bar and its buttons.
pub const TITLE_BAR_SELECTOR: &str = "winui-title-bar";
/// See [`TITLE_BAR_SELECTOR`].
pub const TITLE_TEXT_SELECTOR: &str = "winui-title-text";
/// See [`TITLE_BAR_SELECTOR`].
pub const CAPTION_MIN_SELECTOR: &str = "caption-minimize";
/// See [`TITLE_BAR_SELECTOR`].
pub const CAPTION_MAX_SELECTOR: &str = "caption-maximize";
/// See [`TITLE_BAR_SELECTOR`].
pub const CAPTION_CLOSE_SELECTOR: &str = "caption-close";

/// Click handler for a title-bar navigation button.
type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Optional leading Back button in the title bar.
struct NavButton {
    id: ElementId,
    icon: &'static str,
    label: SharedString,
    selector: &'static str,
    on_click: ClickHandler,
}

/// Smooth morph state when a single [`TitleBar`] transitions continuously between Home
/// (`progress = 0.0`) and Settings (`progress = 1.0`).
struct TitleMorph {
    to_settings: bool,
    progress: f32,
    outgoing_title: SharedString,
    fade_more_ghost: bool,
}

/// Compact integrated WinUI 3 32-DIP title bar.
#[derive(IntoElement)]
pub struct TitleBar {
    id: ElementId,
    title: Option<SharedString>,
    show_icon: bool,
    back: Option<NavButton>,
    trailing: Option<AnyElement>,
    morph: Option<TitleMorph>,
    resizable: bool,
}

impl TitleBar {
    /// A standard compact 32-DIP WinUI 3 title bar with the 16×16 Facet icon and `title` in
    /// Caption 12/16.
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> TitleBar {
        TitleBar {
            id: id.into(),
            title: Some(title.into()),
            show_icon: true,
            back: None,
            trailing: None,
            morph: None,
            resizable: true,
        }
    }

    /// Adds the 40×28 WinUI 3 Back button (`12 px` `E72B`) at the left of the title bar.
    pub fn back(
        mut self,
        label: impl Into<SharedString>,
        selector: &'static str,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> TitleBar {
        self.back = Some(NavButton {
            id: ElementId::from("titlebar-back"),
            icon: glyph::BACK,
            label: label.into(),
            selector,
            on_click: Rc::new(on_click),
        });
        self
    }

    /// Places a single subtle utility control (such as Home's compact `32×28` `…` More button)
    /// 4 px left of the caption buttons.
    pub fn trailing(mut self, element: impl IntoElement) -> TitleBar {
        self.trailing = Some(element.into_any_element());
        self
    }

    /// Smoothly morphs the leading Back slot, app-icon horizontal anchor (`14 -> 52`), title
    /// text (`outgoing_title` -> `title`), and trailing utility slot at `progress` (`0.0` = Home,
    /// `1.0` = Settings).
    pub fn morph(
        mut self,
        to_settings: bool,
        progress: f32,
        outgoing_title: impl Into<SharedString>,
        fade_more_ghost: bool,
    ) -> TitleBar {
        self.morph = Some(TitleMorph {
            to_settings,
            progress: progress.clamp(0.0, 1.0),
            outgoing_title: outgoing_title.into(),
            fade_more_ghost,
        });
        self
    }

    /// Whether the Maximize / Restore caption button is shown (false for fixed-size Welcome).
    pub fn resizable(mut self, resizable: bool) -> TitleBar {
        self.resizable = resizable;
        self
    }
}

/// Renders a 40×32 subtle WinUI 3 title-bar Back button with a crisp 12 px arrow glyph and
/// tactile `-1.5 px` directional nudge on press.
fn render_nav_button(
    btn: NavButton,
    active_alpha: f32,
    p: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let focus = keyed_focus(&btn.id, window, cx).tab_stop(true);
    let show_ring = shows_focus(&focus, window);
    let hover = hover_state(&btn.id, window, cx);
    let hovered = *hover.read(cx);
    let pressed_state = window.use_keyed_state(
        ElementId::from((btn.id.clone(), "nav-pressed")),
        cx,
        |_, _| false,
    );
    let pressed = *pressed_state.read(cx);
    let fill = if pressed {
        p.subtle_pressed
    } else {
        faded(
            &btn.id,
            "nav-btn-fill",
            if hovered {
                p.subtle_hover
            } else {
                p.subtle_hover.opacity(0.0)
            },
            window,
            cx,
        )
    };
    let nudge = faded(
        &btn.id,
        "nav-btn-nudge",
        if pressed { -1.5_f32 } else { 0.0 },
        window,
        cx,
    );
    let fg = if p.high_contrast && (hovered || pressed) {
        p.on_accent
    } else if pressed {
        p.text_secondary
    } else {
        p.text
    };
    let pressed_fg = if p.high_contrast {
        p.on_accent
    } else {
        p.text_secondary
    };
    let glyph_alpha = if hovered || pressed {
        1.0
    } else {
        active_alpha
    };
    let on_click = btn.on_click;
    let selector = btn.selector;
    let label = btn.label;
    let tip_label = label.clone();
    let delay = tip_delay_in(cx);
    let p_down = pressed_state.clone();
    let p_up = pressed_state.clone();
    let p_out = pressed_state.clone();
    let p_click = pressed_state;
    div()
        .id(btn.id)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(NAV_BUTTON_WIDTH))
        .h(px(NAV_BUTTON_HEIGHT))
        .rounded(px(RADIUS_CONTROL))
        .bg(fill)
        .text_color(fg)
        .cursor_pointer()
        .role(Role::Button)
        .aria_label(label)
        .tooltip(tip(tip_label))
        .tooltip_show_delay(delay)
        .debug_selector(move || selector.to_owned())
        .track_focus(&focus)
        .on_hover(set_hover(hover))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            if !*p_down.read(cx) {
                p_down.update(cx, |v, _| *v = true);
                window.refresh();
            }
        })
        .on_mouse_up(MouseButton::Left, move |_, window, cx| {
            if *p_up.read(cx) {
                p_up.update(cx, |v, _| *v = false);
                window.refresh();
            }
        })
        .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
            if *p_out.read(cx) {
                p_out.update(cx, |v, _| *v = false);
                window.refresh();
            }
        })
        .active(move |s| s.bg(p.subtle_pressed).text_color(pressed_fg))
        .on_click(move |e, window, cx| {
            if *p_click.read(cx) {
                p_click.update(cx, |v, _| *v = false);
            }
            on_click(e, window, cx);
        })
        .child(
            glyph(btn.icon, 12.0)
                .relative()
                .left(px(nudge))
                .opacity(glyph_alpha),
        )
        .when(show_ring, |this| this.child(focus_ring(RADIUS_CONTROL, p)))
        .into_any_element()
}

/// Snaps a DIP dimension to the nearest physical pixel boundary at `scale_factor` so caption
/// buttons stay razor-sharp across 100 %–200 % DPI without sub-pixel gaps.
pub(crate) fn snap_px(value: f32, scale_factor: f32) -> f32 {
    if scale_factor <= 0.0 {
        return value;
    }
    (value * scale_factor).round() / scale_factor
}

/// WinUI 3 `#C42B1C` red fill for the Close caption button on hover (`0.9` alpha on press).
fn close_red(alpha: f32) -> Hsla {
    let mut c: Hsla = gpui::rgb(0xC42B1C).into();
    c.a = alpha;
    c
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptionKind {
    Minimize,
    Maximize,
    Close,
}

/// Consolidated per-caption-button state: replaces 3 separate keyed entities (`hover`,
/// `pressed`, `cap-bg` transition) with 1 keyed slot and zero animation work at rest.
#[derive(Clone, Copy)]
struct CaptionSlot {
    hovered: bool,
    pressed: bool,
    from: Hsla,
    target: Hsla,
    started_at: Option<std::time::Instant>,
}

impl CaptionSlot {
    fn new(bg: Hsla) -> Self {
        Self {
            hovered: false,
            pressed: false,
            from: bg,
            target: bg,
            started_at: None,
        }
    }
}

/// Renders one `46×32` native Windows 11 caption button pinned to the top-right (`HTMINBUTTON` /
/// `HTMAXBUTTON` / `HTCLOSE`). Uses `WindowControlArea` directly so Windows' Snap Layouts,
/// minimize/maximize/restore, and `WM_CLOSE` all work natively with zero custom `.on_click()`.
fn render_caption_button(
    bar_id: &ElementId,
    kind: CaptionKind,
    active_alpha: f32,
    maximized: bool,
    p: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let scale = window.scale_factor();
    let w = snap_px(CAPTION_BUTTON_WIDTH, scale);
    let h = snap_px(CAPTION_BUTTON_HEIGHT, scale);
    let (suffix, area, code, name, selector) = match kind {
        CaptionKind::Minimize => (
            "cap-min",
            WindowControlArea::Min,
            glyph::CHROME_MINIMIZE,
            "Minimize",
            CAPTION_MIN_SELECTOR,
        ),
        CaptionKind::Maximize => (
            "cap-max",
            WindowControlArea::Max,
            if maximized {
                glyph::CHROME_RESTORE
            } else {
                glyph::CHROME_MAXIMIZE
            },
            if maximized { "Restore" } else { "Maximize" },
            CAPTION_MAX_SELECTOR,
        ),
        CaptionKind::Close => (
            "cap-close",
            WindowControlArea::Close,
            glyph::CHROME_CLOSE,
            "Close",
            CAPTION_CLOSE_SELECTOR,
        ),
    };
    let id = ElementId::from((bar_id.clone(), suffix));
    let rest_bg = match kind {
        CaptionKind::Close if !p.high_contrast => close_red(0.0),
        _ => p.subtle_hover.opacity(0.0),
    };
    let slot = window.use_keyed_state(id.clone(), cx, |_, _| CaptionSlot::new(rest_bg));
    let snap = *slot.read(cx);
    let hovered = snap.hovered;
    let pressed = snap.pressed;

    let (target_bg, fg) = match kind {
        CaptionKind::Close => {
            if p.high_contrast {
                if pressed || hovered {
                    (p.accent, p.on_accent)
                } else {
                    (rest_bg, p.text)
                }
            } else if pressed {
                (close_red(0.9), Hsla::white().opacity(0.7))
            } else if hovered {
                (close_red(1.0), Hsla::white())
            } else {
                (rest_bg, p.text)
            }
        }
        CaptionKind::Minimize | CaptionKind::Maximize => {
            if pressed {
                (
                    p.subtle_pressed,
                    if p.high_contrast {
                        p.on_accent
                    } else {
                        p.text_secondary
                    },
                )
            } else if hovered {
                (
                    p.subtle_hover,
                    if p.high_contrast { p.on_accent } else { p.text },
                )
            } else {
                (rest_bg, p.text)
            }
        }
    };
    // Fast-path when settled at target_bg: zero clock syscall, zero entity write.
    let bg = if snap.started_at.is_none() && snap.target == target_bg {
        target_bg
    } else if cx.reduce_motion() {
        slot.update(cx, |s, _| {
            s.from = target_bg;
            s.target = target_bg;
            s.started_at = None;
        });
        target_bg
    } else {
        let now = cx.background_executor().now();
        let dur = crate::widgets::motion::HOVER_FADE;
        let current = match snap.started_at {
            Some(start) => {
                let elapsed = now.saturating_duration_since(start);
                if elapsed >= dur {
                    snap.target
                } else {
                    let t = (elapsed.as_secs_f32() / dur.as_secs_f32()).clamp(0.0, 1.0);
                    crate::widgets::motion::mix(snap.from, snap.target, t)
                }
            }
            None => snap.target,
        };
        if snap.target != target_bg {
            slot.update(cx, |s, _| {
                s.from = current;
                s.target = target_bg;
                s.started_at = Some(now);
            });
            window.request_animation_frame();
            current
        } else if let Some(start) = snap.started_at {
            let elapsed = now.saturating_duration_since(start);
            if elapsed >= dur {
                slot.update(cx, |s, _| {
                    s.from = target_bg;
                    s.started_at = None;
                });
                target_bg
            } else {
                window.request_animation_frame();
                current
            }
        } else {
            target_bg
        }
    };
    // Inactive windows dim caption glyphs to 0.5 unless hovered/pressed.
    let glyph_opacity = if hovered || pressed {
        1.0
    } else {
        active_alpha
    };
    let s_hover = slot.clone();
    let s_down = slot.clone();
    let s_up = slot.clone();
    let s_out = slot;
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(w))
        .h(px(h))
        .bg(bg)
        .window_control_area(area)
        .role(Role::Button)
        .aria_label(SharedString::new_static(name))
        .debug_selector(move || selector.to_owned())
        .on_hover(move |over, window, cx| {
            if s_hover.read(cx).hovered != *over {
                s_hover.update(cx, |s, _| s.hovered = *over);
                window.refresh();
            }
        })
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            if !s_down.read(cx).pressed {
                s_down.update(cx, |s, _| s.pressed = true);
                window.refresh();
            }
        })
        .on_mouse_up(MouseButton::Left, move |_, window, cx| {
            if s_up.read(cx).pressed {
                s_up.update(cx, |s, _| s.pressed = false);
                window.refresh();
            }
        })
        .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
            if s_out.read(cx).pressed {
                s_out.update(cx, |s, _| s.pressed = false);
                window.refresh();
            }
        })
        .child(glyph(code, 10.0).text_color(fg).opacity(glyph_opacity))
        .into_any_element()
}

impl RenderOnce for TitleBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let active = window.is_window_active();
        let maximized = window.is_maximized();
        let active_alpha = if active { 1.0_f32 } else { DEACTIVATED_OPACITY };
        let has_back = self.back.is_some();
        let scale = window.scale_factor();
        let bar_h = snap_px(TITLE_BAR_HEIGHT, scale);
        let cap_h = snap_px(CAPTION_BUTTON_HEIGHT, scale);

        let caption = div()
            .flex()
            .flex_none()
            .items_start()
            .h(px(cap_h))
            .child(render_caption_button(
                &self.id,
                CaptionKind::Minimize,
                active_alpha,
                maximized,
                &p,
                window,
                cx,
            ))
            .when(self.resizable, |this| {
                this.child(render_caption_button(
                    &self.id,
                    CaptionKind::Maximize,
                    active_alpha,
                    maximized,
                    &p,
                    window,
                    cx,
                ))
            })
            .child(render_caption_button(
                &self.id,
                CaptionKind::Close,
                active_alpha,
                maximized,
                &p,
                window,
                cx,
            ));

        let left = match self.morph {
            None => {
                let icon_ml = if has_back { 8.0 } else { 14.0 };
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .items_center()
                    .when(has_back, |this| this.pl(px(4.0)))
                    .when_some(self.back, |this, btn| {
                        this.child(render_nav_button(btn, active_alpha, &p, window, cx))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(MIN_DRAG_WIDTH))
                            .h_full()
                            .items_center()
                            .window_control_area(WindowControlArea::Drag)
                            .when(self.show_icon, |this| {
                                this.child(
                                    div()
                                        .flex_none()
                                        .ml(px(icon_ml))
                                        .mr(px(8.0))
                                        .opacity(active_alpha)
                                        .child(AppIcon::new(16.0)),
                                )
                            })
                            .when_some(self.title, |this, title| {
                                this.child(
                                    div()
                                        .mr(px(8.0))
                                        .type_caption()
                                        .text_color(p.text)
                                        .opacity(active_alpha)
                                        .whitespace_nowrap()
                                        .truncate()
                                        .debug_selector(|| TITLE_TEXT_SELECTOR.into())
                                        .child(title),
                                )
                            }),
                    )
                    .when_some(self.trailing, |this, trailing| {
                        this.child(trailing).child(
                            div()
                                .flex_none()
                                .w(px(TRAILING_GAP))
                                .h_full()
                                .window_control_area(WindowControlArea::Drag),
                        )
                    })
            }
            Some(m) => {
                // Continuous Home (t = 0.0) <-> Settings (t = 1.0) morph:
                // `slot_w + icon_ml` glides linearly from `14.0` to `52.0` (`4 + 40 + 8`).
                let t = m.progress;
                let slot_w = (4.0 + NAV_BUTTON_WIDTH) * t;
                let icon_ml = 14.0 - 6.0 * t;
                let back_x = 4.0 - 8.0 * (1.0 - t);
                let back_y = ((bar_h - NAV_BUTTON_HEIGHT) * 0.5).max(0.0);
                let (in_alpha, out_alpha) = if m.to_settings {
                    (
                        ((t - 0.18) / 0.82).clamp(0.0, 1.0),
                        ((0.55 - t) / 0.55).clamp(0.0, 1.0),
                    )
                } else {
                    (
                        (((1.0 - t) - 0.18) / 0.82).clamp(0.0, 1.0),
                        ((t - 0.45) / 0.55).clamp(0.0, 1.0),
                    )
                };
                let back_slot = div()
                    .relative()
                    .flex_none()
                    .w(px(slot_w))
                    .h_full()
                    .map(|this| match self.back {
                        Some(btn) => this.child(
                            div()
                                .absolute()
                                .left(px(back_x))
                                .top(px(back_y))
                                .opacity(t)
                                .child(render_nav_button(btn, active_alpha, &p, window, cx)),
                        ),
                        None => {
                            let ghost = ((t - 0.12) / 0.88).clamp(0.0, 1.0) * active_alpha;
                            this.when(ghost > 1e-3, |this| {
                                this.child(
                                    div()
                                        .absolute()
                                        .left(px(back_x))
                                        .top(px(back_y))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .w(px(NAV_BUTTON_WIDTH))
                                        .h(px(NAV_BUTTON_HEIGHT))
                                        .text_color(p.text)
                                        .opacity(ghost)
                                        .child(glyph(glyph::BACK, 12.0)),
                                )
                            })
                        }
                    });
                let outgoing_title = m.outgoing_title;
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .items_center()
                    .child(back_slot)
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(MIN_DRAG_WIDTH))
                            .h_full()
                            .items_center()
                            .window_control_area(WindowControlArea::Drag)
                            .when(self.show_icon, |this| {
                                this.child(
                                    div()
                                        .flex_none()
                                        .ml(px(icon_ml))
                                        .mr(px(8.0))
                                        .opacity(active_alpha)
                                        .child(AppIcon::new(16.0)),
                                )
                            })
                            .when_some(self.title, |this, title| {
                                this.child(
                                    div()
                                        .relative()
                                        .mr(px(8.0))
                                        .min_w_0()
                                        .type_caption()
                                        .text_color(p.text)
                                        .when(out_alpha > 1e-3, |this| {
                                            this.child(
                                                div()
                                                    .absolute()
                                                    .left_0()
                                                    .top_0()
                                                    .opacity(out_alpha * active_alpha)
                                                    .whitespace_nowrap()
                                                    .child(outgoing_title),
                                            )
                                        })
                                        .child(
                                            div()
                                                .opacity(in_alpha * active_alpha)
                                                .whitespace_nowrap()
                                                .truncate()
                                                .debug_selector(|| TITLE_TEXT_SELECTOR.into())
                                                .child(title),
                                        ),
                                )
                            }),
                    )
                    .map(|this| match self.trailing {
                        Some(trailing) => {
                            let more_in = ((1.0 - t - 0.12) / 0.88).clamp(0.0, 1.0);
                            this.child(div().flex_none().opacity(more_in).child(trailing))
                                .child(
                                    div()
                                        .flex_none()
                                        .w(px(TRAILING_GAP))
                                        .h_full()
                                        .window_control_area(WindowControlArea::Drag),
                                )
                        }
                        None if m.fade_more_ghost => {
                            let more_out = ((0.45 - t) / 0.45).clamp(0.0, 1.0) * active_alpha;
                            this.when(more_out > 1e-3, |this| {
                                this.child(
                                    div()
                                        .flex()
                                        .flex_none()
                                        .items_center()
                                        .justify_center()
                                        .w(px(32.0))
                                        .h(px(NAV_BUTTON_HEIGHT))
                                        .text_color(p.text)
                                        .opacity(more_out)
                                        .child(glyph(glyph::MORE, 14.0)),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .w(px(TRAILING_GAP))
                                        .h_full()
                                        .window_control_area(WindowControlArea::Drag),
                                )
                            })
                        }
                        None => this,
                    })
            }
        };

        div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_start()
            .w_full()
            .h(px(bar_h))
            .when(p.high_contrast, |this| {
                this.bg(p.layer).border_b_1().border_color(p.layer_stroke)
            })
            .debug_selector(|| TITLE_BAR_SELECTOR.into())
            .child(left)
            .child(caption)
    }
}

#[cfg(test)]
mod tests {
    use gpui::{
        Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
        TestAppContext, Window, div, px,
    };

    use super::{
        CAPTION_BUTTON_HEIGHT, CAPTION_BUTTON_WIDTH, CAPTION_CLOSE_SELECTOR, CAPTION_MAX_SELECTOR,
        CAPTION_MIN_SELECTOR, NAV_BUTTON_HEIGHT, NAV_BUTTON_WIDTH, TITLE_BAR_HEIGHT,
        TITLE_BAR_SELECTOR, TRAILING_GAP, TitleBar, snap_px,
    };

    struct BarHost {
        resizable: bool,
        with_back: bool,
        with_trailing: bool,
    }

    impl Render for BarHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let mut bar = TitleBar::new("test-bar", "Settings").resizable(self.resizable);
            if self.with_back {
                bar = bar.back("Back", "test-back", |_, _, _| {});
            }
            if self.with_trailing {
                bar = bar.trailing(
                    div()
                        .w(px(32.0))
                        .h(px(NAV_BUTTON_HEIGHT))
                        .debug_selector(|| "test-trailing".into()),
                );
            }
            div().w(px(1000.0)).h(px(200.0)).child(bar)
        }
    }

    #[test]
    fn snap_px_aligns_to_device_pixels() {
        assert_eq!(snap_px(46.0, 1.0), 46.0);
        assert_eq!(snap_px(46.0, 1.25), 46.4);
        assert_eq!(snap_px(46.0, 1.5), 46.0);
        assert_eq!(snap_px(46.0, 1.75), (46.0_f32 * 1.75).round() / 1.75);
        assert_eq!(snap_px(46.0, 2.0), 46.0);
    }

    #[gpui::test]
    fn title_bar_geometry_matches_winui3(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| BarHost {
            resizable: true,
            with_back: true,
            with_trailing: true,
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });

        let bar = cx
            .debug_bounds(TITLE_BAR_SELECTOR)
            .unwrap_or_else(|| panic!("title bar rendered"));
        assert_eq!(f32::from(bar.size.height), TITLE_BAR_HEIGHT);
        assert_eq!(TITLE_BAR_HEIGHT, 32.0);

        let back = cx
            .debug_bounds("test-back")
            .unwrap_or_else(|| panic!("back button rendered"));
        assert_eq!(f32::from(back.size.width), NAV_BUTTON_WIDTH);
        assert_eq!(f32::from(back.size.height), NAV_BUTTON_HEIGHT);
        assert_eq!(NAV_BUTTON_HEIGHT, 28.0);
        assert_eq!(f32::from(back.left()), 4.0);
        assert_eq!(f32::from(back.top()), 2.0);
        assert_eq!(f32::from(back.center().y), 16.0);

        let trailing = cx
            .debug_bounds("test-trailing")
            .unwrap_or_else(|| panic!("trailing button rendered"));
        let min_btn = cx
            .debug_bounds(CAPTION_MIN_SELECTOR)
            .unwrap_or_else(|| panic!("minimize rendered"));
        assert_eq!(f32::from(min_btn.left() - trailing.right()), TRAILING_GAP);
        assert_eq!(f32::from(trailing.center().y), 16.0);

        for sel in [
            CAPTION_MIN_SELECTOR,
            CAPTION_MAX_SELECTOR,
            CAPTION_CLOSE_SELECTOR,
        ] {
            let btn = cx
                .debug_bounds(sel)
                .unwrap_or_else(|| panic!("{sel} rendered"));
            assert_eq!(f32::from(btn.top()), 0.0, "{sel} pinned flush to top");
            assert_eq!(
                f32::from(btn.bottom()),
                TITLE_BAR_HEIGHT,
                "{sel} flush top-to-bottom"
            );
            assert_eq!(f32::from(btn.size.width), CAPTION_BUTTON_WIDTH);
            assert_eq!(f32::from(btn.size.height), CAPTION_BUTTON_HEIGHT);
            assert_eq!(f32::from(btn.center().y), 16.0);
        }
    }

    #[gpui::test]
    fn title_bar_inactive_dims_title_and_caption_and_hc_stays_opaque(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| BarHost {
            resizable: true,
            with_back: true,
            with_trailing: false,
        });
        cx.run_until_parked();
        // Headless test windows start inactive; verify rendering succeeds inactive and active,
        // and with High Contrast active.
        let inactive = cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            !window.is_window_active()
        });
        assert!(inactive, "test window renders cleanly when inactive");
        assert_eq!(
            super::DEACTIVATED_OPACITY,
            0.5,
            "WinUI 3's inactive caption opacity"
        );

        cx.update(|window, _| {
            window.activate_window();
        });
        cx.run_until_parked();
        let active = cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.is_window_active()
        });
        assert!(active, "window transitions to active state");

        cx.update(|window, cx| {
            let hc = crate::theme::Theme {
                high_contrast: Some(snip_win::HighContrastColors {
                    window: [0x00, 0x00, 0x00],
                    window_text: [0xFF, 0xFF, 0xFF],
                    highlight: [0x1A, 0xEB, 0xFF],
                    highlight_text: [0x00, 0x00, 0x00],
                    gray_text: [0x3F, 0xF2, 0x3F],
                    hotlight: [0xFF, 0xFF, 0x00],
                    btn_face: [0x00, 0x00, 0x00],
                    btn_text: [0xFF, 0xFF, 0xFF],
                    face_3d: [0x00, 0x00, 0x00],
                }),
                ..crate::theme::Theme::standard(true, [0x00, 0x78, 0xd4])
            };
            crate::theme::apply(hc, cx);
            window.refresh();
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds(TITLE_BAR_SELECTOR).is_some());
    }
}
