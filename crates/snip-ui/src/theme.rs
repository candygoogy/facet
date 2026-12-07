//! The look of snip-ui's windows: Windows' dark or light mode and its accent colour,
//! applied to gpui-component's theme, and applied again whenever Windows changes them.
//!
//! Beside gpui-component's theme, [`Palette`] holds snip's own design tokens:
//! Windows 11's two planes (the navigation on Mica, the content on a lighter layer), cards,
//! controls, text, the lit accent, and High Contrast system colours. The widgets in
//! [`crate::widgets`] draw with it; read it with [`palette`]. [`TypeRamp`] is Windows' type
//! ramp in Segoe UI Variable with optical sizes.

use std::sync::{Arc, LazyLock};

use gpui::{
    App, FontFeatures, FontWeight, Global, Hsla, Rgba, SharedString, Styled, px, transparent_black,
};
use gpui_component::{Theme as KitTheme, ThemeMode};
use snip_geometry::design::keycap;
use snip_win::{AccentTextColors, HighContrastColors};

/// Windows' look as snip-ui uses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// Windows' app mode is dark.
    pub dark: bool,
    /// The accent fill for this mode, as WinUI picks it (`AccentFillColorDefault`: the accent's
    /// Light 2 shade in dark mode, its Dark 1 shade in light mode), as `[r, g, b]`.
    pub accent: [u8; 3],
    /// WinUI's accent text shades (`AccentTextFillColorPrimary`, `Secondary`, `Tertiary`).
    pub accent_text: AccentTextColors,
    /// Active Windows High Contrast system colours, or `None` in standard Dark / Light mode.
    pub high_contrast: Option<HighContrastColors>,
}

impl Theme {
    /// A standard (non-High-Contrast) theme for `dark` mode with `accent` and fallback accent
    /// text shades.
    pub const fn standard(dark: bool, accent: [u8; 3]) -> Theme {
        Theme {
            dark,
            accent,
            accent_text: AccentTextColors::fallback(dark),
            high_contrast: None,
        }
    }
}

/// Windows' current mode, accent shades and High Contrast state.
pub fn theme_from_system() -> Theme {
    let dark = snip_win::is_dark_mode();
    let [b, g, r, _] = snip_win::accent_color_for_theme(dark);
    let accent_text = snip_win::accent_text_colors_for_theme(dark);
    let high_contrast = snip_win::high_contrast_colors();
    Theme {
        dark,
        accent: [r, g, b],
        accent_text,
        high_contrast,
    }
}

/// The body text's family: Windows 11's own (Segoe UI Variable at its text size). A
/// missing family falls back to the system's UI font.
pub const FONT_TEXT: &str = "Segoe UI Variable Text";
/// The family of captions and tooltips (Segoe UI Variable at its Small optical size).
pub const FONT_SMALL: &str = "Segoe UI Variable Small";
/// The family of display titles (Segoe UI Variable at its Display optical size).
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

/// Shared OpenType `tnum` (tabular numerals) feature list so digits align in versions,
/// frame rates, delays and counts without per-frame allocations.
pub fn tabular_numerals() -> FontFeatures {
    static TNUM: LazyLock<FontFeatures> =
        LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".to_owned(), 1)])));
    TNUM.clone()
}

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
    /// TitleTextBlock: a page's title, 28 on 36, semibold, Display optical size.
    fn type_title(self) -> Self {
        self.font_family(FONT_DISPLAY)
            .text_size(px(28.0))
            .line_height(px(36.0))
            .font_weight(FontWeight::SEMIBOLD)
    }

    /// SubtitleTextBlock: 20 on 28, semibold, Display optical size.
    fn type_subtitle(self) -> Self {
        self.font_family(FONT_DISPLAY)
            .text_size(px(20.0))
            .line_height(px(28.0))
            .font_weight(FontWeight::SEMIBOLD)
    }

    /// The title of a summary card: 16 on 22, semibold, Text optical size.
    fn type_card_title(self) -> Self {
        self.font_family(FONT_TEXT)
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

    /// CaptionTextBlock: a description or titlebar caption, 12 on 16, Small optical size.
    fn type_caption(self) -> Self {
        self.font_family(FONT_SMALL)
            .text_size(px(12.0))
            .line_height(px(16.0))
            .font_weight(FontWeight::NORMAL)
    }

    /// Tabular numerals (`tnum`), so digits align in versions, durations and counts.
    fn tnum(self) -> Self {
        self.font_features(tabular_numerals())
    }
}

impl<T: Styled> TypeRamp for T {}

/// snip's design tokens for the current mode, accent and High Contrast state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    /// Dark mode (or a dark High Contrast theme).
    pub dark: bool,
    /// Active Windows High Contrast mode (opaque system colours, flat borders).
    pub high_contrast: bool,
    /// The content plane over the window's Mica (`LayerFillColorDefault`).
    pub layer: Hsla,
    /// Its hairline edge, top and left (`CardStrokeColorDefault`).
    pub layer_stroke: Hsla,
    /// A card's fill (`CardBackgroundFillColorDefault`).
    pub card: Hsla,
    /// A card's fill under the pointer (`ControlFillColorSecondary`).
    pub card_hover: Hsla,
    /// A card's fill while pressed (`ControlFillColorTertiary`).
    pub card_pressed: Hsla,
    /// A dependent row hanging from its card (`CardBackgroundFillColorSecondary`).
    pub card_child: Hsla,
    /// A card's edge (`CardStrokeColorDefault`).
    pub card_stroke: Hsla,
    /// A floating menu or drop-down surface: acrylic's resting colour, so it reads as the
    /// same material as the overlay's and the tray's real acrylic beside it.
    pub fly: Hsla,
    /// A floating command menu's hairline edge (`SurfaceStrokeColorDefault` in dark mode so
    /// dark menus stand apart from the dark stage).
    pub fly_stroke: Hsla,
    /// WinUI 3 `SurfaceStrokeColorFlyout` (`#33000000` dark / `#0F000000` light) for
    /// ComboBox popups and tooltips.
    pub flyout_stroke: Hsla,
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
    /// A control's fill (`ControlFillColorDefault`).
    pub ctrl: Hsla,
    /// A control's fill under the pointer (`ControlFillColorSecondary`).
    pub ctrl_hover: Hsla,
    /// A control's fill while pressed (`ControlFillColorTertiary`).
    pub ctrl_pressed: Hsla,
    /// A disabled control's fill (`ControlFillColorDisabled`).
    pub ctrl_disabled: Hsla,
    /// A control's edge (`ControlStrokeColorDefault`).
    pub ctrl_stroke: Hsla,
    /// A control's elevation stroke (`ControlStrokeColorSecondary`: top in dark, bottom in light).
    pub ctrl_stroke_2: Hsla,
    /// Compensated 1 px overlay colour stacked over [`Palette::ctrl_stroke`] to reproduce
    /// `ControlElevationBorderBrush` (`border_t_1` in dark, `border_b_1` in light) without
    /// doubling border thickness: `(a2 - a1) / (1 - a1)` = white `0.0252` dark, black `0.1085` light.
    pub ctrl_elevation_overlay: Hsla,
    /// A control's secondary bottom stroke (superseded on buttons/selects by
    /// [`Palette::ctrl_elevation_overlay`]; still used by dashed empty keycaps).
    pub ctrl_stroke_bottom: Hsla,
    /// Legacy top-edge highlight (superseded on buttons/selects by
    /// [`Palette::ctrl_elevation_overlay`]).
    pub edge: Hsla,
    /// Focused text/input field fill (`ControlFillColorInputActive`).
    pub input_active: Hsla,
    /// Strong fill for scrollbar thumbs and arrows (`ControlStrongFillColorDefault`).
    pub strong_fill: Hsla,
    /// The fill of a selected navigation item (`SubtleFillColorSecondary`).
    pub subtle: Hsla,
    /// The fill of a navigation item or subtle button under the pointer (`SubtleFillColorSecondary`).
    pub subtle_hover: Hsla,
    /// The fill of a navigation item or subtle button while pressed (`SubtleFillColorTertiary`).
    pub subtle_pressed: Hsla,
    /// A divider between sections or rows (`DividerStrokeColorDefault`).
    pub divider: Hsla,
    /// Primary text (`TextFillColorPrimary`).
    pub text: Hsla,
    /// Secondary text (`TextFillColorSecondary`).
    pub text_secondary: Hsla,
    /// Tertiary text (captions, folder paths). Intentionally slightly stronger than WinUI's
    /// `#87FFFFFF` / `#72000000` so tertiary text meets WCAG AA 4.5:1 over the page layer.
    pub text_tertiary: Hsla,
    /// Disabled text (`TextFillColorDisabled`).
    pub text_disabled: Hsla,
    /// The accent fill (`AccentFillColorDefault`).
    pub accent: Hsla,
    /// The 1 px edge of an accent button (`ControlStrokeColorOnAccentDefault`).
    pub on_accent_edge: Hsla,
    /// The 1 px darker line along an accent button's bottom (`ControlStrokeColorOnAccentSecondary`).
    pub on_accent_bottom: Hsla,
    /// Overlay colour for the bottom 1 px of `AccentControlElevationBorderBrush` (`border_b_1`).
    pub on_accent_elevation_overlay: Hsla,
    /// The edge of a field the accent marks (an armed delay).
    pub accent_edge: Hsla,
    /// The accent fill under the pointer (`AccentFillColorSecondary`).
    pub accent_hover: Hsla,
    /// The accent fill while pressed (`AccentFillColorTertiary`).
    pub accent_pressed: Hsla,
    /// Text on the accent fill (`TextOnAccentFillColorPrimary`).
    pub on_accent: Hsla,
    /// Text on a pressed accent button (`TextOnAccentFillColorSecondary`).
    pub on_accent_pressed: Hsla,
    /// Accent-coloured text (`AccentTextFillColorPrimary`: `AccentLight3` dark / `AccentDark2` light).
    pub accent_text: Hsla,
    /// Hovered accent link text (`AccentTextFillColorSecondary`: `AccentLight3` dark / `AccentDark3` light).
    pub accent_text_hover: Hsla,
    /// Pressed accent link text (`AccentTextFillColorTertiary`: `AccentLight2` dark / `AccentDark1` light).
    pub accent_text_pressed: Hsla,
    /// A faint wash of the accent.
    pub accent_soft: Hsla,
    /// An off switch's track outline (`ControlStrongStrokeColorDefault`).
    pub toggle_stroke: Hsla,
    /// An off switch's knob fill (`TextFillColorSecondary`).
    pub toggle_knob_off: Hsla,
    /// An off switch's resting track fill (`ControlAltFillColorSecondary`).
    pub toggle_off_fill: Hsla,
    /// An off switch's hovered track fill (`ControlAltFillColorTertiary`).
    pub toggle_off_hover: Hsla,
    /// An off switch's pressed track fill (`ControlAltFillColorQuarternary`).
    pub toggle_off_pressed: Hsla,
    /// A disabled off switch's track outline (`ControlStrongStrokeColorDisabled`).
    pub toggle_stroke_disabled: Hsla,
    /// A disabled off switch's knob fill (`TextFillColorDisabled`).
    pub toggle_knob_disabled: Hsla,
    /// A disabled on switch's track fill (`AccentFillColorDisabled`).
    pub toggle_on_disabled: Hsla,
    /// Keyboard focus: the outer ring (`FocusStrokeColorOuter`).
    pub focus_outer: Hsla,
    /// Keyboard focus: the inner ring (`FocusStrokeColorInner`).
    pub focus_inner: Hsla,
    /// All is well (`SystemFillColorSuccess`).
    pub ok: Hsla,
    /// The ring around [`Palette::ok`]'s dot.
    pub ok_soft: Hsla,
    /// Something needs a look (`SystemFillColorCaution`).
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

/// A WinUI `#AARRGGBB` colour literal.
fn argb(hex: u32) -> Hsla {
    rgba_u8([
        ((hex >> 16) & 0xff) as u8,
        ((hex >> 8) & 0xff) as u8,
        (hex & 0xff) as u8,
        ((hex >> 24) & 0xff) as u8,
    ])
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

/// Relative luminance approximation in `[0, 1]` for deciding whether a High Contrast window
/// background is dark.
fn is_dark_rgb([r, g, b]: [u8; 3]) -> bool {
    let l = 0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b);
    l < 128.0
}

impl Palette {
    /// The tokens for `theme` (dispatches to [`Palette::high_contrast`] when Windows High
    /// Contrast is active).
    pub fn new(theme: Theme) -> Palette {
        if let Some(hc) = theme.high_contrast {
            return Palette::high_contrast(&hc);
        }
        let accent_hsla: Hsla = rgba_of(theme.accent).into();
        let accent_text: Hsla = rgba_of(theme.accent_text.primary).into();
        let accent_text_hover: Hsla = rgba_of(theme.accent_text.secondary).into();
        let accent_text_pressed: Hsla = rgba_of(theme.accent_text.tertiary).into();
        if theme.dark {
            Palette {
                dark: true,
                high_contrast: false,
                layer: argb(0x4C3A_3A3A),
                layer_stroke: argb(0x1900_0000),
                card: argb(0x0DFF_FFFF),
                card_hover: argb(0x15FF_FFFF),
                card_pressed: argb(0x08FF_FFFF),
                card_child: argb(0x08FF_FFFF),
                card_stroke: argb(0x1900_0000),
                fly: argb(0xFF2C_2C2C),
                fly_stroke: rgba_u8(snip_geometry::design::menu::EDGE_DARK),
                flyout_stroke: argb(0x3300_0000),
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
                ctrl: argb(0x0FFF_FFFF),
                ctrl_hover: argb(0x15FF_FFFF),
                ctrl_pressed: argb(0x08FF_FFFF),
                ctrl_disabled: argb(0x0BFF_FFFF),
                ctrl_stroke: argb(0x12FF_FFFF),
                ctrl_stroke_2: argb(0x18FF_FFFF),
                ctrl_elevation_overlay: white(0.0252),
                ctrl_stroke_bottom: white(0.045),
                edge: white(0.10),
                input_active: argb(0xB31E_1E1E),
                strong_fill: argb(0x8BFF_FFFF),
                subtle: argb(0x0FFF_FFFF),
                subtle_hover: argb(0x0FFF_FFFF),
                subtle_pressed: argb(0x0AFF_FFFF),
                divider: argb(0x15FF_FFFF),
                text: argb(0xFFFF_FFFF),
                text_secondary: argb(0xC5FF_FFFF),
                // Deliberately slightly stronger than WinUI's #87FFFFFF so tertiary text
                // (e.g. folder paths) meets WCAG AA 4.5:1 on the dark layer (#2b2b2b).
                text_tertiary: white(0.56),
                text_disabled: argb(0x5DFF_FFFF),
                accent: accent_hsla,
                on_accent_edge: argb(0x14FF_FFFF),
                on_accent_bottom: argb(0x2300_0000),
                on_accent_elevation_overlay: argb(0x2300_0000),
                accent_edge: accent_hsla.opacity(0.34),
                accent_hover: accent_hsla.opacity(0.9),
                accent_pressed: accent_hsla.opacity(0.8),
                on_accent: argb(0xFF00_0000),
                on_accent_pressed: argb(0x8000_0000),
                accent_text,
                accent_text_hover,
                accent_text_pressed,
                accent_soft: accent_hsla.opacity(0.14),
                toggle_stroke: argb(0x8BFF_FFFF),
                toggle_knob_off: argb(0xC5FF_FFFF),
                toggle_off_fill: argb(0x1900_0000),
                toggle_off_hover: argb(0x0BFF_FFFF),
                toggle_off_pressed: argb(0x12FF_FFFF),
                toggle_stroke_disabled: argb(0x28FF_FFFF),
                toggle_knob_disabled: argb(0x5DFF_FFFF),
                toggle_on_disabled: argb(0x28FF_FFFF),
                focus_outer: argb(0xFFFF_FFFF),
                focus_inner: argb(0xB300_0000),
                ok: argb(0xFF6C_CB5F),
                ok_soft: rgb_a(0x6ccb5f, 0.10),
                warn: argb(0xFFFC_E100),
            }
        } else {
            Palette {
                dark: false,
                high_contrast: false,
                layer: argb(0x80FF_FFFF),
                layer_stroke: argb(0x0F00_0000),
                card: argb(0xB3FF_FFFF),
                card_hover: argb(0x80F9_F9F9),
                card_pressed: argb(0x4DF9_F9F9),
                card_child: argb(0x80F6_F6F6),
                card_stroke: argb(0x0F00_0000),
                fly: argb(0xFFF9_F9F9),
                fly_stroke: black(0.08),
                flyout_stroke: argb(0x0F00_0000),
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
                ctrl: argb(0xB3FF_FFFF),
                ctrl_hover: argb(0x80F9_F9F9),
                ctrl_pressed: argb(0x4DF9_F9F9),
                ctrl_disabled: argb(0x4DF9_F9F9),
                ctrl_stroke: argb(0x0F00_0000),
                ctrl_stroke_2: argb(0x2900_0000),
                ctrl_elevation_overlay: black(0.1085),
                ctrl_stroke_bottom: argb(0x2900_0000),
                edge: white(0.95),
                input_active: argb(0xFFFF_FFFF),
                strong_fill: argb(0x7200_0000),
                subtle: argb(0x0900_0000),
                subtle_hover: argb(0x0900_0000),
                subtle_pressed: argb(0x0600_0000),
                divider: argb(0x0F00_0000),
                text: argb(0xE400_0000),
                text_secondary: argb(0x9E00_0000),
                // Deliberately slightly stronger than WinUI's #72000000 so tertiary text
                // (e.g. folder paths) meets WCAG AA 4.5:1 on the light layer (#fafafa).
                text_tertiary: black(0.55),
                text_disabled: argb(0x5C00_0000),
                accent: accent_hsla,
                on_accent_edge: argb(0x14FF_FFFF),
                on_accent_bottom: argb(0x6600_0000),
                on_accent_elevation_overlay: argb(0x6600_0000),
                accent_edge: accent_hsla.opacity(0.34),
                accent_hover: accent_hsla.opacity(0.9),
                accent_pressed: accent_hsla.opacity(0.8),
                on_accent: argb(0xFFFF_FFFF),
                on_accent_pressed: argb(0xB3FF_FFFF),
                accent_text,
                accent_text_hover,
                accent_text_pressed,
                accent_soft: accent_hsla.opacity(0.11),
                toggle_stroke: argb(0x7200_0000),
                toggle_knob_off: argb(0x9E00_0000),
                toggle_off_fill: argb(0x0600_0000),
                toggle_off_hover: argb(0x0F00_0000),
                toggle_off_pressed: argb(0x1800_0000),
                toggle_stroke_disabled: argb(0x3700_0000),
                toggle_knob_disabled: argb(0x5C00_0000),
                toggle_on_disabled: argb(0x3700_0000),
                focus_outer: argb(0xE400_0000),
                focus_inner: argb(0xB3FF_FFFF),
                ok: argb(0xFF0F_7B0F),
                ok_soft: rgb_a(0x0f7b0f, 0.09),
                warn: argb(0xFF9D_5D00),
            }
        }
    }

    /// Maps Windows High Contrast system colours onto [`Palette`] following WinUI 3's
    /// `HighContrast` theme dictionary (opaque surfaces, crisp system strokes, no elevation
    /// overlays).
    pub fn high_contrast(hc: &HighContrastColors) -> Palette {
        let dark = is_dark_rgb(hc.window);
        let window: Hsla = rgba_of(hc.window).into();
        let window_text: Hsla = rgba_of(hc.window_text).into();
        let highlight: Hsla = rgba_of(hc.highlight).into();
        let highlight_text: Hsla = rgba_of(hc.highlight_text).into();
        let gray_text: Hsla = rgba_of(hc.gray_text).into();
        let hotlight: Hsla = rgba_of(hc.hotlight).into();
        let btn_face: Hsla = rgba_of(hc.btn_face).into();
        let btn_text: Hsla = rgba_of(hc.btn_text).into();
        let none = transparent_black();
        Palette {
            dark,
            high_contrast: true,
            layer: window,
            layer_stroke: window_text,
            card: window,
            card_hover: highlight,
            card_pressed: highlight,
            card_child: window,
            card_stroke: window_text,
            fly: window,
            fly_stroke: window_text,
            flyout_stroke: window_text,
            fly_shadow: [0.0, 0.0],
            row_hover: highlight,
            row_line: none,
            row_press: highlight,
            quiet: btn_face,
            quiet_hover: highlight,
            quiet_pressed: highlight,
            chip: highlight,
            chip_shadow: 0.0,
            cap: btn_face,
            cap_stroke: btn_text,
            cap_lip: btn_text,
            cap_text: btn_text,
            ctrl: btn_face,
            ctrl_hover: highlight,
            ctrl_pressed: highlight,
            ctrl_disabled: btn_face,
            ctrl_stroke: btn_text,
            ctrl_stroke_2: btn_text,
            ctrl_elevation_overlay: none,
            ctrl_stroke_bottom: btn_text,
            edge: none,
            input_active: window,
            strong_fill: btn_text,
            subtle: highlight,
            subtle_hover: highlight,
            subtle_pressed: highlight,
            divider: window_text,
            text: window_text,
            text_secondary: window_text,
            text_tertiary: window_text,
            text_disabled: gray_text,
            accent: highlight,
            on_accent_edge: btn_text,
            on_accent_bottom: btn_text,
            on_accent_elevation_overlay: none,
            accent_edge: highlight,
            accent_hover: highlight,
            accent_pressed: highlight,
            on_accent: highlight_text,
            on_accent_pressed: highlight_text,
            accent_text: hotlight,
            accent_text_hover: hotlight,
            accent_text_pressed: hotlight,
            accent_soft: window,
            toggle_stroke: btn_text,
            toggle_knob_off: btn_text,
            toggle_off_fill: window,
            toggle_off_hover: highlight,
            toggle_off_pressed: highlight,
            toggle_stroke_disabled: gray_text,
            toggle_knob_disabled: gray_text,
            toggle_on_disabled: gray_text,
            focus_outer: window_text,
            focus_inner: window,
            ok: window_text,
            ok_soft: window,
            warn: window_text,
        }
    }
}

/// The design tokens of the current theme (the light ones before [`apply`] has run).
pub fn palette(cx: &App) -> Palette {
    cx.try_global::<Palette>()
        .copied()
        .unwrap_or_else(|| Palette::new(Theme::standard(false, [0x00, 0x5f, 0xb8])))
}

/// Makes `theme` gpui-component's theme, for every window: the mode's colours, the accent
/// on everything that marks a choice or the focus, and a clear background so that the
/// windows' Mica shows through; and makes [`palette`] its tokens.
pub fn apply(theme: Theme, cx: &mut App) {
    let p = Palette::new(theme);
    let mode = if p.dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    // Loading a mode replaces the colours, so the edits below come in a second step.
    if !cx.has_global::<KitTheme>() || KitTheme::global(cx).mode != mode {
        KitTheme::change(mode, None, cx);
    }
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
        c.link_hover = p.accent_text_hover;
        c.link_active = p.accent_text_pressed;
        c.slider_bar = accent;
        c.progress_bar = accent;
        c.scrollbar = transparent_black();
        c.scrollbar_thumb = p.strong_fill;
        c.scrollbar_thumb_hover = p.strong_fill;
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

    /// Encodes an [`Hsla`] back to `#AARRGGBB` bytes for Gate T1 verification against WinUI XAML.
    fn to_argb(c: Hsla) -> u32 {
        let rgba = Rgba::from(c);
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
        (byte(rgba.a) << 24) | (byte(rgba.r) << 16) | (byte(rgba.g) << 8) | byte(rgba.b)
    }

    /// Gate T1: every WinUI 3 Dark and Light token matches `Common_themeresources_any.xaml`.
    #[test]
    fn winui_tokens_match_xaml_in_dark_and_light() {
        let dark = Palette::new(Theme::standard(true, [0x4c, 0xc2, 0xff]));
        assert!(dark.dark);
        assert!(!dark.high_contrast);
        assert_eq!(to_argb(dark.layer), 0x4C3A_3A3A);
        assert_eq!(to_argb(dark.layer_stroke), 0x1900_0000);
        assert_eq!(to_argb(dark.card), 0x0DFF_FFFF);
        assert_eq!(to_argb(dark.card_hover), 0x15FF_FFFF);
        assert_eq!(to_argb(dark.card_pressed), 0x08FF_FFFF);
        assert_eq!(to_argb(dark.card_child), 0x08FF_FFFF);
        assert_eq!(to_argb(dark.card_stroke), 0x1900_0000);
        assert_eq!(to_argb(dark.ctrl), 0x0FFF_FFFF);
        assert_eq!(to_argb(dark.ctrl_hover), 0x15FF_FFFF);
        assert_eq!(to_argb(dark.ctrl_pressed), 0x08FF_FFFF);
        assert_eq!(to_argb(dark.ctrl_disabled), 0x0BFF_FFFF);
        assert_eq!(to_argb(dark.ctrl_stroke), 0x12FF_FFFF);
        assert_eq!(to_argb(dark.ctrl_stroke_2), 0x18FF_FFFF);
        assert_eq!(to_argb(dark.input_active), 0xB31E_1E1E);
        assert_eq!(to_argb(dark.strong_fill), 0x8BFF_FFFF);
        assert_eq!(to_argb(dark.flyout_stroke), 0x3300_0000);
        assert_eq!(to_argb(dark.subtle), 0x0FFF_FFFF);
        assert_eq!(to_argb(dark.subtle_hover), 0x0FFF_FFFF);
        assert_eq!(to_argb(dark.subtle_pressed), 0x0AFF_FFFF);
        assert_eq!(to_argb(dark.divider), 0x15FF_FFFF);
        assert_eq!(to_argb(dark.text), 0xFFFF_FFFF);
        assert_eq!(to_argb(dark.text_secondary), 0xC5FF_FFFF);
        assert_eq!(to_argb(dark.text_disabled), 0x5DFF_FFFF);
        assert_eq!(to_argb(dark.on_accent_edge), 0x14FF_FFFF);
        assert_eq!(to_argb(dark.on_accent_bottom), 0x2300_0000);
        assert_eq!(to_argb(dark.on_accent_elevation_overlay), 0x2300_0000);
        assert_eq!(to_argb(dark.on_accent), 0xFF00_0000);
        assert_eq!(to_argb(dark.on_accent_pressed), 0x8000_0000);
        assert_eq!(to_argb(dark.accent_text), 0xFF99_EBFF);
        assert_eq!(to_argb(dark.accent_text_hover), 0xFF99_EBFF);
        assert_eq!(to_argb(dark.accent_text_pressed), 0xFF4C_C2FF);
        assert_eq!(to_argb(dark.toggle_stroke), 0x8BFF_FFFF);
        assert_eq!(to_argb(dark.toggle_knob_off), 0xC5FF_FFFF);
        assert_eq!(to_argb(dark.toggle_off_fill), 0x1900_0000);
        assert_eq!(to_argb(dark.toggle_off_hover), 0x0BFF_FFFF);
        assert_eq!(to_argb(dark.toggle_off_pressed), 0x12FF_FFFF);
        assert_eq!(to_argb(dark.toggle_stroke_disabled), 0x28FF_FFFF);
        assert_eq!(to_argb(dark.toggle_knob_disabled), 0x5DFF_FFFF);
        assert_eq!(to_argb(dark.toggle_on_disabled), 0x28FF_FFFF);
        assert_eq!(to_argb(dark.focus_outer), 0xFFFF_FFFF);
        assert_eq!(to_argb(dark.focus_inner), 0xB300_0000);
        assert_eq!(to_argb(dark.ok), 0xFF6C_CB5F);
        assert_eq!(to_argb(dark.warn), 0xFFFC_E100);
        // Stacked top overlay reproduces ControlStrokeColorSecondary (#18FFFFFF).
        let dark_stacked =
            dark.ctrl_stroke.a + dark.ctrl_elevation_overlay.a * (1.0 - dark.ctrl_stroke.a);
        assert!((dark_stacked - (0x18 as f32 / 255.0)).abs() < 0.002);

        let light = Palette::new(Theme::standard(false, [0x00, 0x5f, 0xb8]));
        assert!(!light.dark);
        assert!(!light.high_contrast);
        assert_eq!(to_argb(light.layer), 0x80FF_FFFF);
        assert_eq!(to_argb(light.layer_stroke), 0x0F00_0000);
        assert_eq!(to_argb(light.card), 0xB3FF_FFFF);
        assert_eq!(to_argb(light.card_hover), 0x80F9_F9F9);
        assert_eq!(to_argb(light.card_pressed), 0x4DF9_F9F9);
        assert_eq!(to_argb(light.card_child), 0x80F6_F6F6);
        assert_eq!(to_argb(light.card_stroke), 0x0F00_0000);
        assert_eq!(to_argb(light.ctrl), 0xB3FF_FFFF);
        assert_eq!(to_argb(light.ctrl_hover), 0x80F9_F9F9);
        assert_eq!(to_argb(light.ctrl_pressed), 0x4DF9_F9F9);
        assert_eq!(to_argb(light.ctrl_disabled), 0x4DF9_F9F9);
        assert_eq!(to_argb(light.ctrl_stroke), 0x0F00_0000);
        assert_eq!(to_argb(light.ctrl_stroke_2), 0x2900_0000);
        assert_eq!(to_argb(light.input_active), 0xFFFF_FFFF);
        assert_eq!(to_argb(light.strong_fill), 0x7200_0000);
        assert_eq!(to_argb(light.flyout_stroke), 0x0F00_0000);
        assert_eq!(to_argb(light.subtle), 0x0900_0000);
        assert_eq!(to_argb(light.subtle_hover), 0x0900_0000);
        assert_eq!(to_argb(light.subtle_pressed), 0x0600_0000);
        assert_eq!(to_argb(light.divider), 0x0F00_0000);
        assert_eq!(to_argb(light.text), 0xE400_0000);
        assert_eq!(to_argb(light.text_secondary), 0x9E00_0000);
        assert_eq!(to_argb(light.text_disabled), 0x5C00_0000);
        assert_eq!(to_argb(light.on_accent_edge), 0x14FF_FFFF);
        assert_eq!(to_argb(light.on_accent_bottom), 0x6600_0000);
        assert_eq!(to_argb(light.on_accent_elevation_overlay), 0x6600_0000);
        assert_eq!(to_argb(light.on_accent), 0xFFFF_FFFF);
        assert_eq!(to_argb(light.on_accent_pressed), 0xB3FF_FFFF);
        assert_eq!(to_argb(light.accent_text), 0xFF00_3E92);
        assert_eq!(to_argb(light.accent_text_hover), 0xFF00_1A68);
        assert_eq!(to_argb(light.accent_text_pressed), 0xFF00_5FB8);
        assert_eq!(to_argb(light.toggle_stroke), 0x7200_0000);
        assert_eq!(to_argb(light.toggle_knob_off), 0x9E00_0000);
        assert_eq!(to_argb(light.toggle_off_fill), 0x0600_0000);
        assert_eq!(to_argb(light.toggle_off_hover), 0x0F00_0000);
        assert_eq!(to_argb(light.toggle_off_pressed), 0x1800_0000);
        assert_eq!(to_argb(light.toggle_stroke_disabled), 0x3700_0000);
        assert_eq!(to_argb(light.toggle_knob_disabled), 0x5C00_0000);
        assert_eq!(to_argb(light.toggle_on_disabled), 0x3700_0000);
        assert_eq!(to_argb(light.focus_outer), 0xE400_0000);
        assert_eq!(to_argb(light.focus_inner), 0xB3FF_FFFF);
        assert_eq!(to_argb(light.ok), 0xFF0F_7B0F);
        assert_eq!(to_argb(light.warn), 0xFF9D_5D00);
        // Stacked bottom overlay reproduces ControlStrokeColorSecondary (#29000000).
        let light_stacked =
            light.ctrl_stroke.a + light.ctrl_elevation_overlay.a * (1.0 - light.ctrl_stroke.a);
        assert!((light_stacked - (0x29 as f32 / 255.0)).abs() < 0.002);
    }

    #[test]
    fn high_contrast_palette_maps_system_colours() {
        let hc_dark = HighContrastColors {
            window: [0x00, 0x00, 0x00],
            window_text: [0xFF, 0xFF, 0xFF],
            highlight: [0x1A, 0xEB, 0xFF],
            highlight_text: [0x00, 0x00, 0x00],
            gray_text: [0x3F, 0xF2, 0x3F],
            hotlight: [0xFF, 0xFF, 0x00],
            btn_face: [0x00, 0x00, 0x00],
            btn_text: [0xFF, 0xFF, 0xFF],
            face_3d: [0x00, 0x00, 0x00],
        };
        let p = Palette::high_contrast(&hc_dark);
        assert!(p.dark);
        assert!(p.high_contrast);
        assert_eq!(to_argb(p.layer), 0xFF00_0000);
        assert_eq!(to_argb(p.text), 0xFFFF_FFFF);
        assert_eq!(to_argb(p.accent), 0xFF1A_EBFF);
        assert_eq!(to_argb(p.on_accent), 0xFF00_0000);
        assert_eq!(to_argb(p.text_disabled), 0xFF3F_F23F);
        assert_eq!(to_argb(p.accent_text), 0xFFFF_FF00);
        assert_eq!(to_argb(p.ctrl_elevation_overlay), 0x0000_0000);

        let hc_light = HighContrastColors {
            window: [0xFF, 0xFF, 0xFF],
            window_text: [0x00, 0x00, 0x00],
            ..hc_dark
        };
        let p_light = Palette::high_contrast(&hc_light);
        assert!(!p_light.dark);
        assert!(p_light.high_contrast);
        assert_eq!(to_argb(p_light.layer), 0xFFFF_FFFF);
        assert_eq!(to_argb(p_light.text), 0xFF00_0000);
    }

    #[test]
    fn tabular_numerals_sets_tnum_feature() {
        let features = tabular_numerals();
        assert_eq!(features.tag_value_list(), &[("tnum".to_owned(), 1)]);
    }

    /// Tertiary text (the folder path) reads at WCAG AA's 4.5:1 on the light layer
    /// (about #fafafa) and on the dark one (about #2b2b2b).
    #[test]
    fn tertiary_text_passes_contrast_in_both_modes() {
        let accent = [0x00, 0x5f, 0xb8];
        let light = Palette::new(Theme::standard(false, accent));
        let dark = Palette::new(Theme::standard(true, accent));
        let c = contrast(light.text_tertiary, gpui::rgb(0xfafafa));
        assert!(c >= 4.5, "light: {c}");
        let c = contrast(dark.text_tertiary, gpui::rgb(0x2b2b2b));
        assert!(c >= 4.5, "dark: {c}");
    }

    /// A dark menu's edge stands apart from Home's dark
    /// stage (the layer over Mica, about #28292c), not only by its shadow.
    #[test]
    fn a_dark_menus_edge_stands_apart_from_the_dark_stage() {
        let dark = Palette::new(Theme::standard(true, [0x00, 0x5f, 0xb8]));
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
