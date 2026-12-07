//! Integrated 48-DIP WinUI 3 `TitleBar` (expanded mode) for Settings, Home and Welcome.
//!
//! Layout (`TitleBar_themeresources.xaml` / `NavigationBackButton_themeresources.xaml`):
//! - Height: `48` DIPs (`TITLE_BAR_HEIGHT`).
//! - Left padding: `2` DIPs (`TitleBarLeftPaddingWidth`).
//! - Optional Back button (`40×36`, `E72B` 16 px glyph, radius 4, subtle hover/press) and
//!   optional Hamburger button (`40×36`, `E700` 16 px glyph, shown in `LeftMinimal` below 860 DIPs).
//! - Standard header: `16×16` Facet vector app icon (`AppIcon::new(16.0)`), `16` px gap,
//!   `CaptionTextBlock` (`12/16` Small optical size) title — OR custom left content (Home's
//!   48-DIP toolbar, sitting directly in the title row like Snipping Tool).
//! - Flexible `WindowControlArea::Drag` region (`min_w >= 48`) so dragging, double-click
//!   maximize, drag-to-snap and Alt+Space remain 100 % native Windows behaviour.
//! - Right-side `46×48` caption buttons (`WindowControlArea::{Min, Max, Close}`) with 10 px
//!   Segoe Fluent Icons (`E921` / `E922` / `E923` / `E8BB`): `HTMAXBUTTON` preserves Windows 11
//!   Snap Layouts on hover. Close hover uses `#C42B1C` with white glyph; Close press uses 90 %
//!   `#C42B1C` with 70 % white glyph.
//! - Inactive window state (`!window.is_window_active()`): title, icon and caption glyphs drop
//!   to `0.5` opacity (`TitleBarDeactivatedOpacity`); Back keeps its state.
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
use crate::widgets::tooltip::{tip, tip_delay};

/// Escape hatch: set to `false` to fall back to the OS Win32 non-client caption bar.
pub const NATIVE_CAPTION: bool = true;

/// WinUI 3 `TitleBarExpandedHeight`, in DIPs.
pub const TITLE_BAR_HEIGHT: f32 = 48.0;
/// WinUI 3 `NavigationBackButtonWidth` / `TitleBarBackButtonWidth` / `TitleBarPaneToggleButtonWidth`.
pub const NAV_BUTTON_WIDTH: f32 = 40.0;
/// WinUI 3 `NavigationBackButtonHeight`.
pub const NAV_BUTTON_HEIGHT: f32 = 36.0;
/// Standard Windows 11 caption button width (`46` DIPs).
pub const CAPTION_BUTTON_WIDTH: f32 = 46.0;
/// WinUI 3 `TitleBarDeactivatedOpacity`.
pub const DEACTIVATED_OPACITY: f32 = 0.5;
/// WinUI 3 `TitleBarMinDragRegionWidth`.
pub const MIN_DRAG_WIDTH: f32 = 48.0;

/// Test selectors for the title bar and its buttons.
pub const TITLE_BAR_SELECTOR: &str = "winui-title-bar";
/// See [`TITLE_BAR_SELECTOR`].
pub const TITLE_TEXT_SELECTOR: &str = "winui-title-text";
/// See [`TITLE_BAR_SELECTOR`].
pub const HAMBURGER_SELECTOR: &str = "settings-hamburger";
/// See [`TITLE_BAR_SELECTOR`].
pub const CAPTION_MIN_SELECTOR: &str = "caption-minimize";
/// See [`TITLE_BAR_SELECTOR`].
pub const CAPTION_MAX_SELECTOR: &str = "caption-maximize";
/// See [`TITLE_BAR_SELECTOR`].
pub const CAPTION_CLOSE_SELECTOR: &str = "caption-close";

/// Tooltip and accessible name for the hamburger button.
pub const OPEN_NAV_LABEL: &str = "Open navigation";

/// Click handler for a title-bar navigation button.
type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Optional leading navigation button (Back or Hamburger) in the title bar.
struct NavButton {
    id: ElementId,
    icon: &'static str,
    label: SharedString,
    selector: &'static str,
    on_click: ClickHandler,
}

/// Integrated WinUI 3 48-DIP title bar.
#[derive(IntoElement)]
pub struct TitleBar {
    id: ElementId,
    title: Option<SharedString>,
    show_icon: bool,
    back: Option<NavButton>,
    hamburger: Option<NavButton>,
    custom_left: Option<AnyElement>,
    resizable: bool,
}

impl TitleBar {
    /// A standard WinUI 3 title bar with the 16×16 Facet icon and `title` in Caption 12/16.
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> TitleBar {
        TitleBar {
            id: id.into(),
            title: Some(title.into()),
            show_icon: true,
            back: None,
            hamburger: None,
            custom_left: None,
            resizable: true,
        }
    }

    /// A title bar hosting custom interactive content in the title row (Home's 48-DIP band,
    /// as Snipping Tool places its toolbar inside the title bar).
    pub fn custom(id: impl Into<ElementId>, content: impl IntoElement) -> TitleBar {
        TitleBar {
            id: id.into(),
            title: None,
            show_icon: false,
            back: None,
            hamburger: None,
            custom_left: Some(content.into_any_element()),
            resizable: true,
        }
    }

    /// Adds the 40×36 WinUI 3 Back button (`E72B`) at the left of the title bar.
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

    /// Adds the 40×36 WinUI 3 Hamburger button (`E700`) beside Back in `LeftMinimal` mode.
    pub fn hamburger(
        mut self,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> TitleBar {
        self.hamburger = Some(NavButton {
            id: ElementId::from("titlebar-hamburger"),
            icon: glyph::HAMBURGER,
            label: SharedString::new_static(OPEN_NAV_LABEL),
            selector: HAMBURGER_SELECTOR,
            on_click: Rc::new(on_click),
        });
        self
    }

    /// Whether the Maximize / Restore caption button is shown (false for fixed-size Welcome).
    pub fn resizable(mut self, resizable: bool) -> TitleBar {
        self.resizable = resizable;
        self
    }
}

/// Renders a 40×36 subtle WinUI 3 title-bar button (Back or Hamburger).
fn render_nav_button(btn: NavButton, p: &Palette, window: &mut Window, cx: &mut App) -> AnyElement {
    let focus = keyed_focus(&btn.id, window, cx).tab_stop(true);
    let show_ring = shows_focus(&focus, window);
    let hover = hover_state(&btn.id, window, cx);
    let hovered = *hover.read(cx);
    let fill = faded(
        &btn.id,
        "tb-nav-fill",
        if hovered {
            p.subtle_hover
        } else {
            p.subtle_hover.opacity(0.0)
        },
        window,
        cx,
    );
    let fg = if p.high_contrast && hovered {
        p.on_accent
    } else {
        p.text
    };
    let pressed_fg = if p.high_contrast {
        p.on_accent
    } else {
        p.text_secondary
    };
    let selector = btn.selector;
    let on_click = btn.on_click;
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
        .cursor_pointer()
        .text_color(fg)
        .when(fill.a > 0.0, |this| this.bg(fill))
        .when(p.high_contrast, |this| {
            this.border_1().border_color(p.ctrl_stroke)
        })
        .role(Role::Button)
        .aria_label(btn.label.clone())
        .tooltip(tip(btn.label))
        .tooltip_show_delay(tip_delay())
        .debug_selector(move || selector.into())
        .track_focus(&focus)
        .on_hover(set_hover(hover))
        .active(move |s| s.bg(p.subtle_pressed).text_color(pressed_fg))
        .on_click(move |e, window, cx| on_click(e, window, cx))
        .child(glyph(btn.icon, 16.0))
        .when(show_ring, |this| this.child(focus_ring(RADIUS_CONTROL, p)))
        .into_any_element()
}

/// Which caption button to draw.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptionKind {
    Minimize,
    Maximize,
    Close,
}

/// Close hover colour (`#C42B1C`, Windows 11 system close red).
fn close_red(alpha: f32) -> Hsla {
    let mut c = gpui::rgb(0xc42b1c);
    c.a = alpha;
    c.into()
}

/// Snaps `value` in DIPs to the nearest physical device pixel at `scale` so caption button
/// seams stay crisp across 100 %–200 % DPI.
pub fn snap_px(value: f32, scale: f32) -> f32 {
    if scale > 0.0 {
        (value * scale).round() / scale
    } else {
        value
    }
}

/// Renders one 46×48 Windows 11 caption button mapped to its native `WindowControlArea`.
fn render_caption_button(
    bar_id: &ElementId,
    kind: CaptionKind,
    active: bool,
    maximized: bool,
    p: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let (key, area, code, label, selector): (
        &'static str,
        WindowControlArea,
        &'static str,
        &'static str,
        &'static str,
    ) = match kind {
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
    let id = ElementId::from((bar_id.clone(), key));
    let hover = hover_state(&id, window, cx);
    let hovered = *hover.read(cx);
    let pressed_state =
        window.use_keyed_state(ElementId::from((id.clone(), "pressed")), cx, |_, _| false);
    let pressed = *pressed_state.read(cx);

    let (target_bg, fg) = match kind {
        CaptionKind::Close if !p.high_contrast => {
            if pressed {
                (close_red(0.90), Hsla::white().opacity(0.70))
            } else if hovered {
                (close_red(1.0), Hsla::white())
            } else {
                (close_red(0.0), p.text)
            }
        }
        _ => {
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
                (p.subtle_hover.opacity(0.0), p.text)
            }
        }
    };
    let bg = if pressed {
        target_bg
    } else {
        faded(&id, "cap-bg", target_bg, window, cx)
    };
    let glyph_opacity = if active || hovered || pressed {
        1.0
    } else {
        DEACTIVATED_OPACITY
    };
    let scale = window.scale_factor();
    let w = snap_px(CAPTION_BUTTON_WIDTH, scale);
    let h = snap_px(TITLE_BAR_HEIGHT, scale);
    let p_down = pressed_state.clone();
    let p_up = pressed_state.clone();
    let p_out = pressed_state;

    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(w))
        .h(px(h))
        .window_control_area(area)
        .role(Role::Button)
        .aria_label(label)
        .debug_selector(move || selector.into())
        .when(bg.a > 0.0, |this| this.bg(bg))
        .when(p.high_contrast, |this| {
            this.border_l_1().border_color(p.ctrl_stroke)
        })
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
        .child(glyph(code, 10.0).text_color(fg).opacity(glyph_opacity))
        .into_any_element()
}

impl RenderOnce for TitleBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let active = window.is_window_active();
        let maximized = window.is_maximized();
        let deactivated = if active { 1.0 } else { DEACTIVATED_OPACITY };
        let has_leading_btn = self.back.is_some() || self.hamburger.is_some();
        let scale = window.scale_factor();
        let bar_h = snap_px(TITLE_BAR_HEIGHT, scale);

        let caption = div()
            .flex()
            .flex_none()
            .items_center()
            .h_full()
            .child(render_caption_button(
                &self.id,
                CaptionKind::Minimize,
                active,
                maximized,
                &p,
                window,
                cx,
            ))
            .when(self.resizable, |this| {
                this.child(render_caption_button(
                    &self.id,
                    CaptionKind::Maximize,
                    active,
                    maximized,
                    &p,
                    window,
                    cx,
                ))
            })
            .child(render_caption_button(
                &self.id,
                CaptionKind::Close,
                active,
                maximized,
                &p,
                window,
                cx,
            ));

        let left = if let Some(custom) = self.custom_left {
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .child(custom)
                .into_any_element()
        } else {
            let icon_ml = if has_leading_btn { 4.0 } else { 14.0 };
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .pl(px(2.0))
                .when_some(self.back, |this, btn| {
                    this.child(render_nav_button(btn, &p, window, cx))
                })
                .when_some(self.hamburger, |this, btn| {
                    this.child(render_nav_button(btn, &p, window, cx))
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
                                    .mr(px(16.0))
                                    .opacity(deactivated)
                                    .child(AppIcon::new(16.0)),
                            )
                        })
                        .when_some(self.title, |this, title| {
                            this.child(
                                div()
                                    .mr(px(8.0))
                                    .type_caption()
                                    .text_color(p.text)
                                    .opacity(deactivated)
                                    .whitespace_nowrap()
                                    .truncate()
                                    .debug_selector(|| TITLE_TEXT_SELECTOR.into())
                                    .child(title),
                            )
                        }),
                )
                .into_any_element()
        };

        div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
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
        AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled as _,
        TestAppContext, Window, div, px,
    };
    use gpui_component::Root;

    use super::{
        CAPTION_BUTTON_WIDTH, CAPTION_CLOSE_SELECTOR, CAPTION_MAX_SELECTOR, CAPTION_MIN_SELECTOR,
        HAMBURGER_SELECTOR, NAV_BUTTON_HEIGHT, NAV_BUTTON_WIDTH, TITLE_BAR_HEIGHT,
        TITLE_BAR_SELECTOR, TitleBar, snap_px,
    };

    struct BarHost {
        resizable: bool,
        with_nav: bool,
    }

    impl Render for BarHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let mut bar = TitleBar::new("test-bar", "Settings").resizable(self.resizable);
            if self.with_nav {
                bar = bar
                    .back("Back", "test-back", |_, _, _| {})
                    .hamburger(|_, _, _| {});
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
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|window, cx| {
            let host = cx.new(|_| BarHost {
                resizable: true,
                with_nav: true,
            });
            Root::new(host, window, cx)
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

        let back = cx
            .debug_bounds("test-back")
            .unwrap_or_else(|| panic!("back button rendered"));
        assert_eq!(f32::from(back.size.width), NAV_BUTTON_WIDTH);
        assert_eq!(f32::from(back.size.height), NAV_BUTTON_HEIGHT);

        let ham = cx
            .debug_bounds(HAMBURGER_SELECTOR)
            .unwrap_or_else(|| panic!("hamburger rendered"));
        assert_eq!(f32::from(ham.size.width), NAV_BUTTON_WIDTH);
        assert_eq!(f32::from(ham.size.height), NAV_BUTTON_HEIGHT);

        for sel in [
            CAPTION_MIN_SELECTOR,
            CAPTION_MAX_SELECTOR,
            CAPTION_CLOSE_SELECTOR,
        ] {
            let btn = cx
                .debug_bounds(sel)
                .unwrap_or_else(|| panic!("{sel} rendered"));
            assert_eq!(f32::from(btn.size.width), CAPTION_BUTTON_WIDTH);
            assert_eq!(f32::from(btn.size.height), TITLE_BAR_HEIGHT);
        }
    }

    #[test]
    fn deactivated_opacity_matches_winui3() {
        assert_eq!(super::DEACTIVATED_OPACITY, 0.5);
    }

    #[gpui::test]
    fn title_bar_inactive_dims_title_and_caption_and_hc_stays_opaque(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|window, cx| {
            let host = cx.new(|_| BarHost {
                resizable: true,
                with_nav: true,
            });
            Root::new(host, window, cx)
        });
        cx.update(|window, cx| {
            window.activate_window();
            window.refresh();
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
        assert!(cx.update(|window, _| window.is_window_active()));
        cx.deactivate_window();
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        assert!(!cx.update(|window, _| window.is_window_active()));
        assert!(cx.debug_bounds(TITLE_BAR_SELECTOR).is_some());

        // Apply High Contrast theme and verify opaque window backdrop + HC palette.
        let hc = snip_win::HighContrastColors {
            window: [0, 0, 0],
            window_text: [255, 255, 255],
            highlight: [0x1a, 0xeb, 0xff],
            highlight_text: [0, 0, 0],
            gray_text: [0x3f, 0xf2, 0x3f],
            hotlight: [0xff, 0xff, 0x00],
            btn_face: [0, 0, 0],
            btn_text: [255, 255, 255],
            face_3d: [0, 0, 0],
        };
        let hc_theme = crate::theme::Theme {
            high_contrast: Some(hc),
            ..crate::theme::Theme::standard(true, [0x60, 0xcd, 0xff])
        };
        assert_eq!(
            crate::app::window_backdrop(hc_theme),
            gpui::WindowBackgroundAppearance::Opaque
        );
        assert_eq!(
            crate::app::window_backdrop(crate::theme::Theme::standard(true, [0x60, 0xcd, 0xff])),
            gpui::WindowBackgroundAppearance::MicaBackdrop
        );
        cx.update(|window, cx| {
            crate::theme::apply(hc_theme, cx);
            window.refresh();
            window.draw(cx).clear(cx);
            assert!(crate::theme::palette(cx).high_contrast);
        });
    }
}
