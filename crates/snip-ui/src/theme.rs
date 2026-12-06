//! The look of snip-ui's windows: Windows' dark or light mode and its accent colour,
//! applied to gpui-component's theme, and applied again whenever Windows changes them.
//!
//! Beside gpui-component's theme, [`Palette`] holds snip's own design tokens:
//! Windows 11's two planes (the
//! navigation on Mica, the content on a lighter layer), cards, controls, text, the lit
//! accent and the "facet edge". The widgets in [`crate::widgets`] draw with it; read it with
//! [`palette`]. [`TypeRamp`] is Windows' type ramp in Segoe UI Variable.

use gpui::{App, FontWeight, Global, Hsla, Rgba, SharedString, Styled, px, transparent_black};
use gpui_component::{Theme as KitTheme, ThemeMode};
use snip_geometry::design::keycap;

/// Windows' look as snip-ui uses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// Windows' app mode is dark.
    pub dark: bool,
    /// The accent fill for this mode, as WinUI picks it (AccentFillColorDefault: the accent's
    /// Light 2 shade in dark mode, its Dark 1 shade in light mode), as `[r, g, b]`.
    pub accent: [u8; 3],
}

/// Windows' current mode and accent colour.
pub fn theme_from_system() -> Theme {
    let dark = snip_win::is_dark_mode();
    let [b, g, r, _] = snip_win::accent_color_for_theme(dark);
    Theme {
        dark,
        accent: [r, g, b],
    }
}

/// The body text's family: Windows 11's own (Segoe UI Variable at its text size). A
/// missing family falls back to the system's UI font.
pub const FONT_TEXT: &str = "Segoe UI Variable Text";
/// The family of tooltips (Segoe UI Variable at its Caption optical size), as the
/// renderer's.
pub const FONT_SMALL: &str = "Segoe UI Variable Small";
/// The family of titles (Segoe UI Variable at its display size).
pub const FONT_DISPLAY: &str = "Segoe UI Variable Display";
/// Windows 11's icon font; [`crate::widgets::icon`] names its glyphs.
pub const FONT_ICONS: &str = "Segoe Fluent Icons";

/// Corners, in three steps: inside a control (a thumb,
/// a menu row, a small keycap).
pub const RADIUS_INNER: f32 = 4.0;
/// A control's corners: buttons, fields, navigation items (WinUI's `ControlCornerRadius`,
/// as the renderer's buttons).
pub const RADIUS_CONTROL: f32 = 4.0;
/// A surface's corners: cards, menus, the page layer.
pub const RADIUS_SURFACE: f32 = 8.0;
/// The one exception: Home's scene.
pub const RADIUS_SCENE: f32 = 12.0;

/// The width of one line of `text` in Segoe UI Variable Text at `size`, in `weight`, as the
/// window lays it out, rounded up (a field that hugs its label, a segment's name).
pub fn text_width(text: &str, size: f32, weight: FontWeight, window: &gpui::Window) -> f32 {
    let mut font = gpui::font(FONT_TEXT);
    font.weight = weight;
    let run = gpui::TextRun {
        len: text.len(),
        font,
        color: Hsla::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(
        window
            .text_system()
            .layout_line(text, px(size), &[run], None)
            .width,
    )
    .ceil()
}

/// Windows' type ramp (WinUI's text styles), for any element that holds text.
pub trait TypeRamp: Styled + Sized {
    /// TitleTextBlock: a page's title, 28 on 36, semibold.
    fn type_title(self) -> Self {
        self.font_family(FONT_DISPLAY)
            .text_size(px(28.0))
            .line_height(px(36.0))
            .font_weight(FontWeight::SEMIBOLD)
    }

    /// SubtitleTextBlock: 20 on 28, semibold.
    fn type_subtitle(self) -> Self {
        self.font_family(FONT_DISPLAY)
            .text_size(px(20.0))
            .line_height(px(28.0))
            .font_weight(FontWeight::SEMIBOLD)
    }

    /// The title of a summary card: 16 on 22, semibold.
    fn type_card_title(self) -> Self {
        self.font_family(FONT_DISPLAY)
            .text_size(px(16.0))
            .line_height(px(22.0))
            .font_weight(FontWeight::SEMIBOLD)
    }

    /// BodyStrongTextBlock: a group's header, 14 on 20, semibold.
    fn type_body_strong(self) -> Self {
        self.font_family(FONT_TEXT)
            .text_size(px(14.0))
            .line_height(px(20.0))
            .font_weight(FontWeight::SEMIBOLD)
    }

    /// BodyTextBlock: 14 on 20.
    fn type_body(self) -> Self {
        self.font_family(FONT_TEXT)
            .text_size(px(14.0))
            .line_height(px(20.0))
            .font_weight(FontWeight::NORMAL)
    }

    /// CaptionTextBlock: a description, 12 on 16.
    fn type_caption(self) -> Self {
        self.font_family(FONT_TEXT)
            .text_size(px(12.0))
            .line_height(px(16.0))
            .font_weight(FontWeight::NORMAL)
    }
}

impl<T: Styled> TypeRamp for T {}

/// snip's design tokens for the current mode and accent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    /// Dark mode.
    pub dark: bool,
    /// The content plane over the window's Mica (WinUI's LayerFillColorDefault).
    pub layer: Hsla,
    /// Its hairline edge, top and left.
    pub layer_stroke: Hsla,
    /// A card's fill.
    pub card: Hsla,
    /// A card's fill under the pointer.
    pub card_hover: Hsla,
    /// A card's fill while pressed.
    pub card_pressed: Hsla,
    /// A dependent row hanging from its card: a step back towards the layer.
    pub card_child: Hsla,
    /// A card's edge.
    pub card_stroke: Hsla,
    /// The 1 px light edge along a card's top.
    pub card_hi: Hsla,
    /// The vertical prism gradient (blue, violet, rose) marking the current page or row.
    pub prism: [Hsla; 3],
    /// A raised selected item in the sidebar navigation.
    pub nav_on: Hsla,
    /// A floating menu or drop-down surface: acrylic's resting colour, so it reads as the
    /// same material as the overlay's and the tray's real acrylic beside it.
    pub fly: Hsla,
    /// A floating menu's hairline edge.
    pub fly_stroke: Hsla,
    /// A floating menu's two shadows, near and far: their strength.
    pub fly_shadow: [f32; 2],
    /// A menu row under the pointer.
    pub row_hover: Hsla,
    /// The hairline inside a menu row under the pointer.
    pub row_line: Hsla,
    /// A menu row while pressed.
    pub row_press: Hsla,
    /// A bar's quiet control (the modes' tray, the delay field, "…" while its menu is
    /// open): no edge, a faint fill.
    pub quiet: Hsla,
    /// [`Palette::quiet`] under the pointer.
    pub quiet_hover: Hsla,
    /// [`Palette::quiet`] while pressed.
    pub quiet_pressed: Hsla,
    /// The raised thumb on a quiet tray (the chosen mode).
    pub chip: Hsla,
    /// The thumb's shadow strength (`0 1px 2px`).
    pub chip_shadow: f32,
    /// A keycap's fill.
    pub cap: Hsla,
    /// A keycap's 1 px edge.
    pub cap_stroke: Hsla,
    /// The lip under a keycap.
    pub cap_lip: Hsla,
    /// A keycap's text.
    pub cap_text: Hsla,
    /// A control's fill (buttons).
    pub ctrl: Hsla,
    /// A control's fill under the pointer.
    pub ctrl_hover: Hsla,
    /// A control's fill while pressed.
    pub ctrl_pressed: Hsla,
    /// A control's edge.
    pub ctrl_stroke: Hsla,
    /// A control's bottom edge, a little stronger in light mode (WinUI's elevation border).
    pub ctrl_stroke_bottom: Hsla,
    /// The 1 px light edge along a control's top.
    pub edge: Hsla,
    /// The fill of a selected navigation item.
    pub subtle: Hsla,
    /// The fill of a navigation item or subtle button under the pointer.
    pub subtle_hover: Hsla,
    /// ... while pressed.
    pub subtle_pressed: Hsla,
    /// A divider between joined rows.
    pub divider: Hsla,
    /// Primary text.
    pub text: Hsla,
    /// Secondary text (descriptions).
    pub text_secondary: Hsla,
    /// Tertiary text (captions, the version under the navigation).
    pub text_tertiary: Hsla,
    /// Text and controls that are disabled.
    pub text_disabled: Hsla,
    /// The accent fill (Windows' accent, as WinUI shades it for the mode).
    pub accent: Hsla,
    /// The 1 px edge of an accent button (`ControlStrokeColorOnAccentDefault`).
    pub on_accent_edge: Hsla,
    /// The 1 px darker line along an accent button's bottom
    /// (`ControlStrokeColorOnAccentSecondary`).
    pub on_accent_bottom: Hsla,
    /// The edge of a field the accent marks (an armed delay).
    pub accent_edge: Hsla,
    /// The accent fill under the pointer.
    pub accent_hover: Hsla,
    /// The accent fill while pressed.
    pub accent_pressed: Hsla,
    /// Text on the accent fill.
    pub on_accent: Hsla,
    /// Text on a pressed accent button (`TextOnAccentFillColorSecondary`).
    pub on_accent_pressed: Hsla,
    /// Accent-coloured text (links).
    pub accent_text: Hsla,
    /// A faint wash of the accent.
    pub accent_soft: Hsla,
    /// A switch that is off: its outline and knob.
    pub toggle_off: Hsla,
    /// The fill of a switch that is off.
    pub toggle_off_fill: Hsla,
    /// A switch that is on: its track, top and bottom.
    pub track_on: [Hsla; 2],
    /// The raised knob of a switch that is on, top and bottom.
    pub knob: [Hsla; 2],
    /// Keyboard focus: the outer ring.
    pub focus_outer: Hsla,
    /// Keyboard focus: the inner ring.
    pub focus_inner: Hsla,
    /// All is well (a dot, a word).
    pub ok: Hsla,
    /// The ring around [`Palette::ok`]'s dot.
    pub ok_soft: Hsla,
    /// Something needs a look.
    pub warn: Hsla,
}

impl Global for Palette {}

/// An RGBA colour of the shared design numbers.
fn rgba_u8([r, g, b, a]: [u8; 4]) -> Hsla {
    Rgba {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: f32::from(a) / 255.0,
    }
    .into()
}

/// `0xRRGGBB` and an alpha.
fn rgb_a(hex: u32, alpha: f32) -> Hsla {
    let mut c = gpui::rgb(hex);
    c.a = alpha;
    c.into()
}

fn black(alpha: f32) -> Hsla {
    Hsla::black().opacity(alpha)
}

fn white(alpha: f32) -> Hsla {
    Hsla::white().opacity(alpha)
}

fn rgba_of([r, g, b]: [u8; 3]) -> Rgba {
    Rgba {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: 1.0,
    }
}

/// `c` moved `t` of the way towards `to` (both opaque).
fn mix(c: Rgba, to: Rgba, t: f32) -> Hsla {
    Rgba {
        r: c.r + (to.r - c.r) * t,
        g: c.g + (to.g - c.g) * t,
        b: c.b + (to.b - c.b) * t,
        a: 1.0,
    }
    .into()
}

impl Palette {
    /// The tokens for `theme`.
    pub fn new(theme: Theme) -> Palette {
        let accent = rgba_of(theme.accent);
        let w = gpui::rgb(0xffffff);
        let k = gpui::rgb(0x000000);
        let accent_hsla: Hsla = accent.into();
        let prism = [
            rgb_a(0x4f86f7, 1.0),
            rgb_a(0x8f6bf5, 1.0),
            rgb_a(0xe86ca8, 1.0),
        ];
        if theme.dark {
            Palette {
                dark: true,
                layer: rgb_a(0x3a3a3a, 0.30),
                layer_stroke: black(0.10),
                card: white(0.0512),
                card_hover: white(0.0837),
                card_pressed: white(0.0326),
                card_child: white(0.0326),
                card_stroke: black(0.10),
                card_hi: white(0.065),
                prism,
                nav_on: white(0.0605),
                fly: rgb_a(0x2c2c2c, 1.0),
                fly_stroke: rgba_u8(snip_geometry::design::menu::EDGE_DARK),
                fly_shadow: [0.30, 0.22],
                row_hover: white(0.06),
                row_line: white(0.07),
                row_press: white(0.04),
                quiet: white(0.06),
                quiet_hover: white(0.09),
                quiet_pressed: white(0.03),
                chip: white(0.115),
                chip_shadow: 0.3,
                cap: rgba_u8(keycap::DARK.fill),
                cap_stroke: rgba_u8(keycap::DARK.edge),
                cap_lip: rgba_u8(keycap::DARK.lip),
                cap_text: rgba_u8(keycap::DARK.text),
                ctrl: white(0.065),
                ctrl_hover: white(0.085),
                ctrl_pressed: white(0.035),
                ctrl_stroke: white(0.075),
                ctrl_stroke_bottom: white(0.045),
                edge: white(0.10),
                subtle: white(0.0605),
                subtle_hover: white(0.0605),
                subtle_pressed: white(0.0419),
                divider: white(0.0837),
                text: Hsla::white(),
                text_secondary: white(0.76),
                text_tertiary: white(0.56),
                text_disabled: white(0.36),
                accent: accent_hsla,
                on_accent_edge: white(20.0 / 255.0),
                on_accent_bottom: black(35.0 / 255.0),
                accent_edge: accent_hsla.opacity(0.34),
                accent_hover: accent_hsla.opacity(0.9),
                accent_pressed: accent_hsla.opacity(0.8),
                on_accent: Hsla::black(),
                on_accent_pressed: black(0.5),
                accent_text: mix(accent, w, 0.3),
                accent_soft: accent_hsla.opacity(0.14),
                toggle_off: white(0.76),
                toggle_off_fill: black(0.18),
                track_on: [mix(accent, w, 0.15), mix(accent, k, 0.06)],
                knob: [mix(accent, k, 0.84), mix(accent, k, 0.9)],
                focus_outer: Hsla::white(),
                focus_inner: Hsla::black(),
                ok: rgb_a(0x6ccb5f, 1.0),
                ok_soft: rgb_a(0x6ccb5f, 0.10),
                warn: rgb_a(0xffd335, 1.0),
            }
        } else {
            Palette {
                dark: false,
                layer: white(0.50),
                layer_stroke: black(0.0578),
                card: white(0.70),
                card_hover: rgb_a(0xf9f9f9, 0.50),
                card_pressed: rgb_a(0xf9f9f9, 0.30),
                card_child: white(0.45),
                card_stroke: black(0.0578),
                card_hi: white(0.85),
                prism,
                nav_on: black(0.0373),
                fly: rgb_a(0xf9f9f9, 1.0),
                fly_stroke: black(0.08),
                fly_shadow: [0.14, 0.06],
                row_hover: black(0.045),
                row_line: black(0.055),
                row_press: black(0.028),
                quiet: black(0.05),
                quiet_hover: black(0.08),
                quiet_pressed: black(0.03),
                chip: Hsla::white(),
                chip_shadow: 0.12,
                cap: rgba_u8(keycap::LIGHT.fill),
                cap_stroke: rgba_u8(keycap::LIGHT.edge),
                cap_lip: rgba_u8(keycap::LIGHT.lip),
                cap_text: rgba_u8(keycap::LIGHT.text),
                ctrl: white(0.75),
                ctrl_hover: rgb_a(0xf9f9f9, 0.6),
                ctrl_pressed: rgb_a(0xf9f9f9, 0.3),
                ctrl_stroke: black(0.06),
                ctrl_stroke_bottom: black(0.16),
                edge: white(0.95),
                subtle: black(0.0373),
                subtle_hover: black(0.0373),
                subtle_pressed: black(0.0241),
                divider: black(0.0578),
                text: black(0.9),
                text_secondary: black(0.6),
                text_tertiary: black(0.55),
                text_disabled: black(0.36),
                accent: accent_hsla,
                on_accent_edge: white(20.0 / 255.0),
                on_accent_bottom: black(102.0 / 255.0),
                accent_edge: accent_hsla.opacity(0.34),
                accent_hover: accent_hsla.opacity(0.9),
                accent_pressed: accent_hsla.opacity(0.8),
                on_accent: Hsla::white(),
                on_accent_pressed: white(0.7),
                accent_text: mix(accent, k, 0.04),
                accent_soft: accent_hsla.opacity(0.11),
                toggle_off: black(0.58),
                toggle_off_fill: black(0.02),
                track_on: [mix(accent, w, 0.08), mix(accent, k, 0.1)],
                knob: [Hsla::white(), rgb_a(0xf1f2f5, 1.0)],
                focus_outer: black(0.9),
                focus_inner: Hsla::white(),
                ok: rgb_a(0x0f7b0f, 1.0),
                ok_soft: rgb_a(0x0f7b0f, 0.09),
                warn: rgb_a(0x9d5d00, 1.0),
            }
        }
    }
}

/// The design tokens of the current theme (the light ones before [`apply`] has run).
pub fn palette(cx: &App) -> Palette {
    cx.try_global::<Palette>().copied().unwrap_or_else(|| {
        Palette::new(Theme {
            dark: false,
            accent: [0x00, 0x5f, 0xb8],
        })
    })
}

/// Makes `theme` gpui-component's theme, for every window: the mode's colours, the accent
/// on everything that marks a choice or the focus, and a clear background so that the
/// windows' Mica shows through; and makes [`palette`] its tokens.
pub fn apply(theme: Theme, cx: &mut App) {
    let mode = if theme.dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    // Loading a mode replaces the colours, so the edits below come in a second step.
    if !cx.has_global::<KitTheme>() || KitTheme::global(cx).mode != mode {
        KitTheme::change(mode, None, cx);
    }
    let p = Palette::new(theme);
    cx.set_global(p);
    let accent = p.accent;
    let hover = p.accent_hover;
    let pressed = p.accent_pressed;
    let text = p.on_accent;
    KitTheme::update(cx, |t| {
        t.font_family = SharedString::new_static(FONT_TEXT);
        let c = &mut t.colors;
        c.background = transparent_black();
        c.primary = accent;
        c.primary_hover = hover;
        c.primary_active = pressed;
        c.primary_foreground = text;
        c.button_primary = accent;
        c.button_primary_hover = hover;
        c.button_primary_active = pressed;
        c.button_primary_foreground = text;
        c.ring = accent;
        c.link = p.accent_text;
        c.link_hover = hover;
        c.link_active = pressed;
        c.slider_bar = accent;
        c.progress_bar = accent;
        // gpui-component's own groups and buttons, where a page still uses them, in the
        // same card and control fills as snip's widgets.
        c.group_box = p.card;
        c.secondary = p.ctrl;
        c.secondary_hover = p.ctrl_hover;
        c.secondary_active = p.ctrl_pressed;
        c.muted_foreground = p.text_secondary;
    });
}

/// WCAG's contrast ratio of `fg` laid over the opaque `bg`.
#[cfg(test)]
fn contrast(fg: Hsla, bg: Rgba) -> f32 {
    let fg = Rgba::from(fg);
    let over = |f: f32, b: f32| f * fg.a + b * (1.0 - fg.a);
    let lum = |r: f32, g: f32, b: f32| {
        let lin = |c: f32| {
            if c <= 0.039_28 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    };
    let l1 = lum(over(fg.r, bg.r), over(fg.g, bg.g), over(fg.b, bg.b));
    let l2 = lum(bg.r, bg.g, bg.b);
    (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tertiary text (the folder path) reads at WCAG AA's 4.5:1 on the light layer
    /// (about #fafafa) and on the dark one (about #2b2b2b).
    #[test]
    fn tertiary_text_passes_contrast_in_both_modes() {
        let accent = [0x00, 0x5f, 0xb8];
        let light = Palette::new(Theme {
            dark: false,
            accent,
        });
        let dark = Palette::new(Theme { dark: true, accent });
        let c = contrast(light.text_tertiary, gpui::rgb(0xfafafa));
        assert!(c >= 4.5, "light: {c}");
        let c = contrast(dark.text_tertiary, gpui::rgb(0x2b2b2b));
        assert!(c >= 4.5, "dark: {c}");
    }

    /// A dark menu's edge stands apart from Home's dark
    /// stage (the layer over Mica, about #28292c), not only by its shadow.
    #[test]
    fn a_dark_menus_edge_stands_apart_from_the_dark_stage() {
        let dark = Palette::new(Theme {
            dark: true,
            accent: [0x00, 0x5f, 0xb8],
        });
        let edge = Rgba::from(dark.fly_stroke);
        let fly = Rgba::from(dark.fly);
        let over = |e: f32, f: f32| e * edge.a + f * (1.0 - edge.a);
        let seen = Rgba {
            r: over(edge.r, fly.r),
            g: over(edge.g, fly.g),
            b: over(edge.b, fly.b),
            a: 1.0,
        };
        let c = contrast(seen.into(), gpui::rgb(0x28292c));
        assert!(c >= 1.5, "edge against the stage: {c}");
    }
}
