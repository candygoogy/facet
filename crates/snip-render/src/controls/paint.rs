//! Painting bars in the Windows 11 style.
//!
//! Colours are the WinUI 3 (Fluent) theme resources of the same role, noted beside each,
//! as `[b, g, r, a]`. Bars and the menu are acrylic over the frozen screen; with Windows'
//! "Transparency effects" off, or with nothing under them, they are the acrylic's tint,
//! opaque.

use snip_geometry::design::{keycap, menu};
use snip_geometry::{PointF, Rect, RectF, dip_to_px};

use super::capture_bar::{CHEVRON, RECORD_LABEL, START_LABEL};
use super::chip::paint_accent_button_from;
use super::flyout::Behind;
use super::layout::Metrics;
use super::magnifier::ColorFormat;
use super::motion::{
    DIP_DIP, Entrance, Morph, Motion, RecordMorph, StripMorph, TOOLBAR_SLIDE_DIP, menu_item_state,
    shown_state,
};
use super::record_bar::{
    STOP_LABEL, paint_instant_record_badge, paint_record_bar_insides, paint_start_to_record_morph,
    paint_zone_size,
};
use super::{Bar, Control, ControlId, ControlState, Menu, paint_copy_glyph};
use crate::contrast::Contrast;
use crate::painter::{
    Backdrop, ICON_FONT, Painter, Recipe, ShadowLayer, TextAlign, TextStyle, UI_FONT, Under,
};

/// Corner radius of the bar and the menu, in DIPs (OverlayCornerRadius).
pub(crate) const BAR_RADIUS_DIP: f32 = 8.0;
/// Corner radius of a button and a menu item, in DIPs (ControlCornerRadius).
const BUTTON_RADIUS_DIP: f32 = 4.0;
/// Corner radius of the switch's track, in DIPs.
const TRACK_RADIUS_DIP: f32 = 6.0;
/// Icon size in DIPs.
const ICON_DIP: f32 = 16.0;
/// Height of the divider between groups, in DIPs.
const DIVIDER_HEIGHT_DIP: f32 = 24.0;
/// Size of the chevron on the drop-down button, in DIPs.
const CHEVRON_DIP: f32 = 10.0;
/// The small chevron that tells a tool button has a flyout: its size,
/// and how far its box stands in from the button's right and bottom edges, in DIPs; its
/// colour is the icon's at [`FLYOUT_CHEVRON_ALPHA`]. TODO(F8 observe): snip's own.
const FLYOUT_CHEVRON_DIP: f32 = 8.0;
const FLYOUT_CHEVRON_INSET_DIP: f32 = 3.0;
const FLYOUT_CHEVRON_ALPHA: f32 = 0.6;
/// On the drop-down button, the icon and the chevron are centred between these distances
/// from its left edge, in DIPs: the two, 6 DIPs apart, centred on the button.
const DROPDOWN_ICON_DIP: (f32, f32) = (12.0, 28.0);
const DROPDOWN_CHEVRON_DIP: (f32, f32) = (34.0, 44.0);
/// The accent mark under a switched-on tool: width, height and distance from the button's
/// bottom edge, in DIPs.
const MARK_DIP: (f32, f32, f32) = (12.0, 3.0, 3.0);
/// How wide a mark that reaches all the way is ([`mark_rect`]), in DIPs: the microphone's
/// mark at full level while it records.
const MARK_REACH_DIP: f32 = 24.0;
/// Size of a menu item's label, in DIPs (BodyTextBlock).
const LABEL_DIP: f32 = 14.0;
/// Space between the Start button's glyph and its label, in DIPs.
const START_GAP_DIP: f32 = 8.0;
/// A menu item's icon is centred between these distances from its left edge, and its label
/// starts at the second number plus 12, in DIPs.
const ITEM_ICON_DIP: (f32, f32) = (12.0, 28.0);
const ITEM_LABEL_DIP: f32 = 40.0;
/// How far the label is raised from DirectWrite's vertical centre, in DIPs: DirectWrite
/// centres Segoe UI's line box a DIP lower than the design's 20-DIP line does.
const ITEM_LABEL_RAISE_DIP: f32 = 1.0;
/// The accent bar marking the current mode in the menu: distance from the item's top,
/// width and height, in DIPs.
const SELECTED_BAR_DIP: (f32, f32, f32) = (10.0, 3.0, 16.0);
/// How far a panel's shadow reaches past its edges, in DIPs: the part of the menu's shadow
/// shown while it is revealed.
pub(super) const SHADOW_REACH_DIP: f32 = 32.0;
/// Generous layer reach around a panel (shadow + focus ring + stroke), in DIPs, for
/// bounding [`Painter::opacity_within`] layers.
const PANEL_LAYER_REACH_DIP: f32 = 48.0;

/// One shadow layer in DIPs: down, blur standard deviation (half the CSS blur), colour.
pub(crate) type ShadowDip = (f32, f32, [u8; 4]);

/// Fluent's in-app acrylic as Snipping Tool's toolbar has it, dark theme:
/// AcrylicInAppFillColorBase (TintColor #202020, TintOpacity 0.5, TintLuminosityOpacity
/// 0.96; microsoft-ui-xaml, `controls/dev/Materials/Acrylic/AcrylicBrush_themeresources.xaml`).
/// The luminosity layer is the tint colour at TintLuminosityOpacity, the tint layer the
/// tint colour at TintOpacity, as WinUI's AcrylicBrush makes them. The corner card and the
/// toast paint the same two layers over Windows' backdrop ([`acrylic_layers`]).
pub(crate) const ACRYLIC_DARK: Recipe = Recipe {
    blur_dip: 30.0,
    saturation: 1.25,
    luminosity: [0x20, 0x20, 0x20, 0xf5],
    tint: [0x20, 0x20, 0x20, 0x80],
    noise: 0.03,
    blend: false,
};

/// The same, light theme: AcrylicInAppFillColorBase (TintColor #F3F3F3, TintOpacity 0,
/// TintLuminosityOpacity 0.9).
pub(crate) const ACRYLIC_LIGHT: Recipe = Recipe {
    blur_dip: 30.0,
    saturation: 1.25,
    luminosity: [0xf3, 0xf3, 0xf3, 0xe6],
    tint: [0xf3, 0xf3, 0xf3, 0x00],
    noise: 0.03,
    blend: false,
};

/// WinUI's in-app acrylic for the bars and flyouts, dark theme:
/// `AcrylicInAppFillColorDefaultBrush` (TintColor #2C2C2C, TintOpacity 0.15,
/// TintLuminosityOpacity 0.96; microsoft-ui-xaml,
/// `controls/dev/Materials/Acrylic/AcrylicBrush_themeresources.xaml`), made as WinUI's
/// `AcrylicBrush` makes it (`AcrylicBrush.cpp`): blur 30 (`sc_blurRadius`), no saturation
/// step, the luminosity colour (the tint colour at TintLuminosityOpacity) in a luminosity
/// blend, the tint (at TintOpacity) in a colour blend, noise at 0.02 (`sc_noiseOpacity`).
pub(crate) const IN_APP_DARK: Recipe = Recipe {
    blur_dip: 30.0,
    saturation: 1.0,
    luminosity: [0x2c, 0x2c, 0x2c, 0xf5],
    tint: [0x2c, 0x2c, 0x2c, 0x26],
    noise: 0.02,
    blend: true,
};

/// The same, light theme: `AcrylicInAppFillColorDefaultBrush` (TintColor #FCFCFC,
/// TintOpacity 0, TintLuminosityOpacity 0.85).
pub(crate) const IN_APP_LIGHT: Recipe = Recipe {
    blur_dip: 30.0,
    saturation: 1.0,
    luminosity: [0xfc, 0xfc, 0xfc, 0xd9],
    tint: [0xfc, 0xfc, 0xfc, 0x00],
    noise: 0.02,
    blend: true,
};

/// Paints the acrylic's luminosity and tint layers of theme `dark` over `r` (corners
/// rounded to `radius`), without the blurred backdrop: for windows whose backdrop Windows
/// draws behind them, so they are as opaque as the capture bar.
pub(crate) fn acrylic_layers(p: &mut Painter<'_>, r: RectF, radius: f32, dark: bool) {
    if let Some(c) = crate::contrast::current() {
        p.fill_round_rect(r, radius, c.window);
        return;
    }
    let recipe = if dark { &ACRYLIC_DARK } else { &ACRYLIC_LIGHT };
    for layer in [recipe.luminosity, recipe.tint] {
        if layer[3] > 0 {
            p.fill_round_rect(r, radius, layer);
        }
    }
}

/// The colours of one theme.
pub(crate) struct Theme {
    /// The acrylic recipe of bars and menus ([`ACRYLIC_DARK`], [`ACRYLIC_LIGHT`]).
    pub(crate) acrylic: Recipe,
    /// Its tint, opaque: bars and menus without transparency.
    pub(crate) solid: [u8; 4],
    /// SurfaceStrokeColorFlyout, the inner edge of bars and menus.
    pub(crate) stroke: [u8; 4],
    /// The flyout shadow of bars and menus.
    pub(crate) shadow: [ShadowDip; 2],
    /// DividerStrokeColorDefault.
    pub(crate) divider: [u8; 4],
    /// TextFillColorPrimary.
    pub(crate) icon: [u8; 4],
    /// TextFillColorSecondary: a pressed button, the chevron, the switch's other side.
    pub(crate) icon_secondary: [u8; 4],
    /// TextFillColorDisabled.
    pub(crate) icon_disabled: [u8; 4],
    /// SubtleFillColorSecondary: hover, a switched-on tool, the menu's current item.
    pub(crate) hover: [u8; 4],
    /// SubtleFillColorTertiary: pressed.
    pub(crate) pressed: [u8; 4],
    /// The switch's recessed track.
    pub(crate) track: [u8; 4],
    /// The switch's raised side (ControlFillColorDefault, raised).
    pub(crate) raised: [u8; 4],
    /// Its 1-DIP inner edge, if any (ControlStrokeColorDefault).
    pub(crate) raised_edge: Option<[u8; 4]>,
    /// A 1-DIP band inside its edge: down (top, a highlight) or up (bottom), and colour.
    pub(crate) raised_band: (f32, [u8; 4]),
    /// Its small drop shadow.
    pub(crate) raised_shadow: ShadowDip,
    /// FocusStrokeColorOuter and FocusStrokeColorInner.
    pub(crate) focus: ([u8; 4], [u8; 4]),
    /// The size label's panel: fill, edge and shadow per ring of four.
    pub(crate) label: ([u8; 4], [u8; 4], [u8; 4]),
    /// ControlStrokeColorDefault, stronger: the edge of a colour swatch and a thumb.
    pub(crate) divider_strong: [u8; 4],
    /// ControlStrongFillColorDefault: a slider's rail.
    pub(crate) slider_rail: [u8; 4],
    /// ControlSolidFillColorDefault: a slider's thumb.
    pub(crate) thumb: [u8; 4],
    /// SystemFillColorSuccess: the check of a copy confirmed in place, as the done toast's
    /// circle.
    pub(crate) success: [u8; 4],
    /// SystemFillColorCritical: the record bar's Stop and its recording dot.
    pub(crate) critical: [u8; 4],
    /// SystemFillColorCaution: the record bar's pause mark while paused.
    pub(crate) caution: [u8; 4],
    /// Whether this is the dark theme (a contrast theme's: whether its Window is dark).
    pub(crate) dark: bool,
    /// A contrast theme's system colours, when this is one ([`crate::contrast`]).
    pub(crate) contrast: Option<Contrast>,
}

impl Theme {
    /// The ink of a part over a [`Theme::hover`] or [`Theme::pressed`] fill whose ink is
    /// otherwise `ink`: HighlightText in a contrast theme, where those fills are Highlight.
    #[inline]
    pub(crate) fn on_fill(&self, ink: [u8; 4]) -> [u8; 4] {
        self.contrast.map_or(ink, |c| c.highlight_text)
    }
}

/// The colours of the dark or light theme; while a contrast theme is on, its colours
/// whatever `dark` is ([`crate::contrast`]).
#[inline]
pub(crate) fn theme(dark: bool) -> &'static Theme {
    if let Some(t) = crate::contrast::theme() {
        return t;
    }
    if dark { &DARK } else { &LIGHT }
}

/// The width of a panel's edge at `scale` in theme `t`: 1 DIP, 2 in a contrast theme
/// (Fluent's border for flyouts and other surfaces that come and go).
pub(crate) fn edge_px(t: &Theme, scale: u32) -> f32 {
    let dip = if t.contrast.is_some() { 2.0 } else { 1.0 };
    (dip_to_px(dip, scale) as f32).max(dip)
}

/// While a contrast theme is on, paints a surface in `r` (corners `radius`) as it has
/// them, Window with a 2-DIP WindowText edge, and returns true; else paints nothing and
/// returns false. For windows whose surface is Windows' material or their own tint.
pub(crate) fn contrast_surface(p: &mut Painter<'_>, r: RectF, radius: f32, scale: u32) -> bool {
    let Some(t) = crate::contrast::theme() else {
        return false;
    };
    let w = edge_px(t, scale);
    p.fill_round_rect(r, radius, t.solid);
    p.stroke_round_rect(r.grow(-w / 2.0), radius - w / 2.0, w, t.stroke);
    true
}

/// The theme painted while contrast theme `c` is on: surfaces in Window with a WindowText
/// edge, no acrylic tint and no shadow; text, icons and dividers in WindowText; hover,
/// press and checked fills in Highlight; disabled in GrayText; the switch's raised side and
/// the slider's thumb as a standard button (ButtonFace, a ButtonText edge); status colours
/// in WindowText, as the glyph carries the meaning.
pub(crate) fn contrast_theme(c: Contrast) -> Theme {
    const NONE: [u8; 4] = [0, 0, 0, 0];
    let solid = |[b, g, r, _]: [u8; 4], a: u8| [b, g, r, a];
    let recipe = Recipe {
        blur_dip: 30.0,
        saturation: 1.0,
        luminosity: c.window,
        tint: solid(c.window, 0),
        noise: 0.0,
        blend: false,
    };
    Theme {
        acrylic: recipe,
        solid: c.window,
        stroke: c.text,
        shadow: [(0.0, 1.0, NONE), (8.0, 8.0, NONE)],
        divider: c.text,
        icon: c.text,
        icon_secondary: c.text,
        icon_disabled: c.gray,
        hover: c.highlight,
        pressed: c.highlight,
        track: c.window,
        raised: c.button,
        raised_edge: Some(c.button_text),
        raised_band: (1.0, NONE),
        raised_shadow: (1.0, 1.0, NONE),
        focus: (c.text, c.window),
        label: (c.window, c.text, NONE),
        divider_strong: c.text,
        slider_rail: c.text,
        thumb: c.button,
        success: c.text,
        critical: c.text,
        caution: c.text,
        dark: c.dark(),
        contrast: Some(c),
    }
}

/// A panel with the bars' look: shadow, fill and inner edge, corners rounded to
/// `radius_dip`, its shadow kept in `backdrop` between frames; acrylic over `under` (its
/// blurred backdrop kept in `backdrop` too), opaque without.
pub(crate) fn panel(
    p: &mut Painter<'_>,
    rest: Rect,
    scale: u32,
    dark: bool,
    radius_dip: f32,
    backdrop: &Backdrop,
    under: Option<&Under<'_>>,
) {
    let t = theme(dark);
    let r = RectF::from(rest);
    let radius = dip_to_px(radius_dip, scale) as f32;
    p.soft_shadow(backdrop, r, radius, &shadow_layers(t.shadow, scale), 1.0);
    let sigma = t.acrylic.blur_dip * scale as f32 / 100.0;
    let acrylic = under.is_some_and(|u| p.acrylic(u, r, radius, rest, &t.acrylic, sigma));
    if !acrylic {
        p.fill_round_rect(r, radius, t.solid);
    }
    let w = edge_px(t, scale);
    p.stroke_round_rect(r.grow(-w / 2.0), radius - w / 2.0, w, t.stroke);
}

const DARK: Theme = Theme {
    acrylic: IN_APP_DARK,
    solid: [0x2c, 0x2c, 0x2c, 0xff],
    stroke: snip_geometry::design::menu::EDGE_DARK,
    shadow: [
        (0.0, 1.0, [0x00, 0x00, 0x00, 0x3d]),
        (8.0, 8.0, [0x00, 0x00, 0x00, 0x47]),
    ],
    divider: [0xff, 0xff, 0xff, 0x15],
    icon: [0xff, 0xff, 0xff, 0xff],
    icon_secondary: [0xff, 0xff, 0xff, 0xc8],
    icon_disabled: [0xff, 0xff, 0xff, 0x5d],
    hover: [0xff, 0xff, 0xff, 0x0f],
    pressed: [0xff, 0xff, 0xff, 0x0b],
    track: [0x00, 0x00, 0x00, 0x33],
    raised: [0xff, 0xff, 0xff, 0x1a],
    raised_edge: None,
    raised_band: (1.0, [0xff, 0xff, 0xff, 0x17]),
    raised_shadow: (1.0, 1.5, [0x00, 0x00, 0x00, 0x66]),
    focus: ([0xff, 0xff, 0xff, 0xff], [0x00, 0x00, 0x00, 0xb3]),
    label: (
        [0x2c, 0x2c, 0x2c, 0xff],
        [0xff, 0xff, 0xff, 0x17],
        [0x00, 0x00, 0x00, 0x14],
    ),
    divider_strong: [0xff, 0xff, 0xff, 0x30],
    slider_rail: [0xff, 0xff, 0xff, 0x8b],
    thumb: [0x45, 0x45, 0x45, 0xff],
    success: [0x5f, 0xcb, 0x6c, 0xff],
    critical: [0xa4, 0x99, 0xff, 0xff],
    caution: [0x00, 0xe1, 0xfc, 0xff],
    dark: true,
    contrast: None,
};

const LIGHT: Theme = Theme {
    acrylic: IN_APP_LIGHT,
    solid: [0xfc, 0xfc, 0xfc, 0xff],
    stroke: [0x00, 0x00, 0x00, 0x1a],
    shadow: [
        (0.0, 1.0, [0x00, 0x00, 0x00, 0x1f]),
        (8.0, 8.0, [0x00, 0x00, 0x00, 0x24]),
    ],
    divider: [0x00, 0x00, 0x00, 0x14],
    icon: [0x00, 0x00, 0x00, 0xe4],
    icon_secondary: [0x00, 0x00, 0x00, 0x9b],
    icon_disabled: [0x00, 0x00, 0x00, 0x5c],
    hover: [0x00, 0x00, 0x00, 0x0a],
    pressed: [0x00, 0x00, 0x00, 0x06],
    track: [0x00, 0x00, 0x00, 0x0e],
    raised: [0xff, 0xff, 0xff, 0xff],
    raised_edge: Some([0x00, 0x00, 0x00, 0x0f]),
    raised_band: (-1.0, [0x00, 0x00, 0x00, 0x29]),
    raised_shadow: (1.0, 1.0, [0x00, 0x00, 0x00, 0x24]),
    focus: ([0x00, 0x00, 0x00, 0xe4], [0xff, 0xff, 0xff, 0xb3]),
    label: (
        [0xfc, 0xfc, 0xfc, 0xff],
        [0x00, 0x00, 0x00, 0x0f],
        [0x00, 0x00, 0x00, 0x0c],
    ),
    divider_strong: [0x00, 0x00, 0x00, 0x30],
    slider_rail: [0x00, 0x00, 0x00, 0x72],
    thumb: [0xff, 0xff, 0xff, 0xff],
    success: [0x0f, 0x7b, 0x0f, 0xff],
    critical: [0x1c, 0x2b, 0xc4, 0xff],
    caution: [0x00, 0x5d, 0x9d, 0xff],
    dark: false,
    contrast: None,
};

/// `bgra` with its alpha multiplied by `amount` (0.0 to 1.0).
pub(crate) fn fade(bgra: [u8; 4], amount: f32) -> [u8; 4] {
    let [b, g, r, a] = bgra;
    [
        b,
        g,
        r,
        (f32::from(a) * amount.clamp(0.0, 1.0)).round() as u8,
    ]
}

/// Shadow layers in physical pixels at `scale` percent.
pub(crate) fn shadow_layers<const N: usize>(dips: [ShadowDip; N], scale: u32) -> [ShadowLayer; N] {
    let s = scale as f32 / 100.0;
    dips.map(|(dy, sigma, color)| ShadowLayer {
        dy: dy * s,
        sigma: sigma * s,
        color,
    })
}

/// Rings growing outwards from `r`, shifted down by `drop`: a soft shadow for the size
/// label, which has no [`Backdrop`] to keep a blurred one in.
fn ring_shadow(p: &mut Painter<'_>, r: RectF, radius: f32, rings: u8, drop: f32, color: [u8; 4]) {
    for ring in 1..=rings {
        let by = f32::from(ring);
        let mut s = r.grow(by);
        s.top += drop;
        s.bottom += drop;
        p.fill_round_rect(s, radius + by, color);
    }
}

pub(crate) fn glyph(p: &mut Painter<'_>, c: char, r: RectF, style: &TextStyle, color: [u8; 4]) {
    let mut buf = [0u8; 4];
    p.text(c.encode_utf8(&mut buf), r, style, color);
}

/// `a` turning into `b` at `t` (0.0 to 1.0), mixed with premultiplied alpha so a colour
/// fades in from transparent without a tint. Exactly `b` from 1.0.
pub(crate) fn mix(a: [u8; 4], b: [u8; 4], t: f32) -> [u8; 4] {
    if t >= 1.0 {
        return b;
    }
    if t <= 0.0 {
        return a;
    }
    let (fa, fb) = (a.map(f32::from), b.map(f32::from));
    let alpha = fa[3] + (fb[3] - fa[3]) * t;
    if alpha <= 0.0 {
        return [0, 0, 0, 0];
    }
    let channel = |i: usize| {
        let c = (fa[i] * fa[3] + (fb[i] * fb[3] - fa[i] * fa[3]) * t) / alpha;
        c.round().clamp(0.0, 255.0) as u8
    };
    [
        channel(0),
        channel(1),
        channel(2),
        alpha.round().clamp(0.0, 255.0) as u8,
    ]
}

const CLEAR: [u8; 4] = [0, 0, 0, 0];

/// The secondary ink beside a part whose own ink is `icon`: the theme's secondary, or in a
/// contrast theme `icon` itself, so it stays readable on a Highlight fill.
fn secondary_on(t: &Theme, icon: [u8; 4]) -> [u8; 4] {
    if t.contrast.is_some() {
        icon
    } else {
        t.icon_secondary
    }
}

/// How a button looks in one state.
#[derive(Clone, Copy)]
struct Look {
    /// Its background; transparent when it has none.
    fill: [u8; 4],
    /// Its icon's colour.
    icon: [u8; 4],
    /// The accent mark under a switched-on tool; transparent when there is none.
    mark: [u8; 4],
    /// How much of the switch's raised look it has, 0.0 to 1.0.
    raised: f32,
}

impl Look {
    fn mix(self, to: Look, t: f32) -> Look {
        Look {
            fill: mix(self.fill, to.fill, t),
            icon: mix(self.icon, to.icon, t),
            mark: mix(self.mark, to.mark, t),
            raised: self.raised + (to.raised - self.raised) * t.clamp(0.0, 1.0),
        }
    }
}

/// Whether `id`'s button carries a drop-down chevron, which dips while it is pressed
/// ([`super::motion::DIP_DIP`]).
pub(crate) fn has_chevron(id: ControlId) -> bool {
    has_flyout(id)
        || matches!(
            id,
            ControlId::ModeMenu
                | ControlId::MoreTools
                | ControlId::FrameOptions
                | ControlId::RedactOptions
                | ControlId::ColorFormat
                | ControlId::OutlineColor
                | ControlId::FillColor
        )
}

/// Whether the toolbar button `id` opens a flyout (a second click on the chosen tool):
/// it shows a small chevron at its bottom right, on both bars.
pub(crate) fn has_flyout(id: ControlId) -> bool {
    matches!(
        id,
        ControlId::Pen
            | ControlId::Highlighter
            | ControlId::Eraser
            | ControlId::Shapes
            | ControlId::AddText
            | ControlId::Blur
    )
}

fn is_switch(id: ControlId) -> bool {
    matches!(id, ControlId::Photo | ControlId::Video)
}

/// The look of button `id` in `state`. A checked side of the Snip and Record switch is
/// raised with an accent icon; a checked tool (Quick markup) gets the hover fill, an accent
/// icon and an accent mark under it.
fn look(t: &Theme, id: ControlId, state: ControlState, accent: [u8; 4]) -> Look {
    if let Some(c) = t.contrast {
        return contrast_look(&c, id, state);
    }
    let rest = if is_switch(id) {
        t.icon_secondary
    } else {
        t.icon
    };
    let plain = |fill, icon| Look {
        fill,
        icon,
        mark: CLEAR,
        raised: 0.0,
    };
    match state {
        ControlState::Normal => plain(CLEAR, rest),
        ControlState::Hovered => plain(t.hover, rest),
        ControlState::Pressed => plain(t.pressed, t.icon_secondary),
        ControlState::Checked if is_switch(id) => Look {
            raised: 1.0,
            ..plain(CLEAR, accent)
        },
        ControlState::Checked => Look {
            mark: accent,
            ..plain(t.hover, accent)
        },
        ControlState::Disabled => plain(CLEAR, t.icon_disabled),
    }
}

/// [`look`] in contrast theme `c`: WindowText at rest; hovered, pressed and checked in
/// Highlight with HighlightText (a checked tool keeps its mark, in HighlightText; the
/// switch's checked side is raised as a standard button); disabled in GrayText.
fn contrast_look(c: &Contrast, id: ControlId, state: ControlState) -> Look {
    let plain = |fill, icon| Look {
        fill,
        icon,
        mark: CLEAR,
        raised: 0.0,
    };
    match state {
        ControlState::Normal => plain(CLEAR, c.text),
        ControlState::Hovered | ControlState::Pressed => plain(c.highlight, c.highlight_text),
        ControlState::Checked if is_switch(id) => Look {
            raised: 1.0,
            ..plain(CLEAR, c.button_text)
        },
        ControlState::Checked => Look {
            mark: c.highlight_text,
            ..plain(c.highlight, c.highlight_text)
        },
        ControlState::Disabled => plain(CLEAR, c.gray),
    }
}

fn labelled(id: ControlId) -> bool {
    matches!(
        id,
        ControlId::RecStart | ControlId::RecStop | ControlId::RecordSelection
    )
}

/// The label of a labelled button: Start's, Stop's, or combined mode's Record button.
pub(crate) fn button_label(id: ControlId) -> &'static str {
    match id {
        ControlId::RecStop => STOP_LABEL,
        ControlId::RecordSelection => RECORD_LABEL,
        _ => START_LABEL,
    }
}

/// How far a labelled button's fill (Start, Stop) stands in from its cell on every side,
/// in DIPs: the 40-DIP cell less WinUI's 32-DIP button height, halved. So the fill has
/// 8 DIPs of air above, below and to the bar's right end, as much on each side.
const LABELLED_INSET_DIP: f32 = 4.0;

/// The fill of a labelled button (Start, Stop) whose cell is `cell`, at `scale`: the cell
/// less [`LABELLED_INSET_DIP`] on every side, in whole pixels. Its focus ring goes
/// around this too.
pub(crate) fn labelled_fill(cell: RectF, scale: u32) -> RectF {
    cell.grow(-(dip_to_px(LABELLED_INSET_DIP, scale) as f32))
}

/// A labelled button's insides in `r` (Start, Stop) at `scale`: `icon` and `label` centred
/// together, [`START_GAP_DIP`] apart, in `ink`.
pub(crate) fn paint_labelled_insides(
    p: &mut Painter<'_>,
    r: RectF,
    icon: char,
    label: &str,
    ink: [u8; 4],
    scale: u32,
) {
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let icon_style = TextStyle {
        family: ICON_FONT,
        size: px(ICON_DIP),
        weight: 400,
        align: TextAlign::Center,
    };
    let label_style = TextStyle {
        family: UI_FONT,
        size: px(LABEL_DIP),
        weight: 400,
        align: TextAlign::Start,
    };
    let (icon_w, gap) = (px(ICON_DIP), px(START_GAP_DIP));
    let label_w = p.text_width(label, &label_style).ceil();
    let left = (((r.left + r.right) - (icon_w + gap + label_w)) / 2.0).round();
    let icon_rect = RectF {
        left,
        right: left + icon_w,
        ..r
    };
    glyph(p, icon, icon_rect, &icon_style, ink);
    let raise = px(ITEM_LABEL_RAISE_DIP);
    let label_rect = RectF {
        left: icon_rect.right + gap,
        right: r.right,
        top: r.top - raise,
        bottom: r.bottom - raise,
    };
    p.text(label, label_rect, &label_style, ink);
}

/// Paints `bar` with the opaque look (Windows' "Transparency effects" off): the panel with
/// its shadow, dividers between groups, each button in its state, and the mode menu when it
/// is open. `accent` (`[b, g, r, a]`) marks what is switched on; `focus` gets the keyboard
/// focus rectangle.
pub fn paint_bar(
    p: &mut Painter<'_>,
    bar: &Bar,
    dark: bool,
    accent: [u8; 4],
    focus: Option<ControlId>,
) {
    let backdrop = Backdrop::new(0.0);
    paint_bar_moving(
        p,
        bar,
        dark,
        accent,
        focus,
        &Motion::SETTLED,
        &backdrop,
        None,
    );
}

/// [`paint_bar`] in a window's own content (the editor's colour picker bar) at a moment of
/// `motion`, keeping its shadows in `backdrop` between frames: the bar and its open menu
/// acrylic over `behind` (Windows' "Transparency effects" on), their blurred backdrops kept
/// in `backdrop` too, as [`crate::paint_flyout_with`] paints a flyout; opaque without.
#[allow(clippy::too_many_arguments, reason = "one bar's full description")]
pub fn paint_bar_with(
    p: &mut Painter<'_>,
    bar: &Bar,
    dark: bool,
    accent: [u8; 4],
    focus: Option<ControlId>,
    motion: &Motion,
    backdrop: &Backdrop,
    behind: Option<Behind<'_>>,
) {
    let under = behind.map(|b| Under {
        image: b.image,
        origin: b.origin,
        backdrop,
        dim: 0.0,
        hole: &[],
    });
    paint_main_bar(
        p,
        bar,
        dark,
        accent,
        focus,
        motion,
        backdrop,
        under.as_ref(),
    );
}

/// Paints with `paint` a bar entering or leaving at `e` (`None`: in place, as painted):
/// faded, and up by what is left of its slide, as the capture bar and the colour picker's
/// bar come from above and go back up ([`super::BAR`]).
pub fn bar_appearing(
    p: &mut Painter<'_>,
    scale_percent: u32,
    e: Option<Entrance>,
    paint: impl FnOnce(&mut Painter<'_>),
) {
    match e {
        None => paint(p),
        Some(e) if e.opacity <= 0.0 => {}
        Some(e) => {
            let slide = dip_to_px(TOOLBAR_SLIDE_DIP, scale_percent) as f32;
            let dy = -((1.0 - e.slide.clamp(0.0, 1.0)) * slide).round();
            // Opaque for most of its slide: no layer then.
            if e.opacity >= 1.0 {
                p.translate(0.0, dy, paint);
            } else {
                p.translate(0.0, dy, |p| {
                    let bounds = RectF::from(p.area_shown().unwrap_or_default());
                    p.opacity_within(bounds, e.opacity.clamp(0.0, 1.0), paint);
                });
            }
        }
    }
}

/// Like [`bar_appearing`], bounding the opacity layer to `bounds` (the bar's panel and
/// shadow/menu reach) so Direct2D allocates a panel-sized layer instead of a full-target one.
fn bar_appearing_within(
    p: &mut Painter<'_>,
    bounds: RectF,
    scale_percent: u32,
    e: Option<Entrance>,
    paint: impl FnOnce(&mut Painter<'_>),
) {
    match e {
        None => paint(p),
        Some(e) if e.opacity <= 0.0 => {}
        Some(e) => {
            let slide = dip_to_px(TOOLBAR_SLIDE_DIP, scale_percent) as f32;
            let dy = -((1.0 - e.slide.clamp(0.0, 1.0)) * slide).round();
            if e.opacity >= 1.0 {
                p.translate(0.0, dy, paint);
            } else {
                p.translate(0.0, dy, |p| {
                    p.opacity_within(bounds, e.opacity.clamp(0.0, 1.0), paint);
                });
            }
        }
    }
}

/// Conservative layer bounds for `bar` (panel, any active morph/menu/menu-ghost, and shadow).
fn bar_layer_bounds(bar: &Bar, motion: &Motion) -> RectF {
    let mut r = RectF::from(bar.rect);
    if let Some(morph) = motion.bar_morph.as_ref().filter(|mo| mo.of(bar)) {
        let p = morph.panel(bar);
        r = RectF {
            left: r.left.min(p.left),
            top: r.top.min(p.top),
            right: r.right.max(p.right),
            bottom: r.bottom.max(p.bottom),
        };
    }
    if bar.menu.open {
        let m = RectF::from(bar.menu.rect);
        r = RectF {
            left: r.left.min(m.left),
            top: r.top.min(m.top),
            right: r.right.max(m.right),
            bottom: r.bottom.max(m.bottom),
        };
    } else if let Some((ghost, _)) = &motion.menu_ghost {
        let m = RectF::from(ghost.rect);
        r = RectF {
            left: r.left.min(m.left),
            top: r.top.min(m.top),
            right: r.right.max(m.right),
            bottom: r.bottom.max(m.bottom),
        };
    }
    r.grow(dip_to_px(PANEL_LAYER_REACH_DIP, bar.scale_percent) as f32)
}

/// A window's own bar (the capture bar, the colour picker's) at a moment of `motion`: the
/// bar it replaced fading out under it ([`Motion::bar_ghost`]), then the bar entering
/// ([`Motion::bar_entrance`]), its menu and its buttons as [`paint_bar_moving`] paints them.
#[allow(clippy::too_many_arguments, reason = "one bar's full description")]
pub(crate) fn paint_main_bar(
    p: &mut Painter<'_>,
    bar: &Bar,
    dark: bool,
    accent: [u8; 4],
    focus: Option<ControlId>,
    motion: &Motion,
    backdrop: &Backdrop,
    under: Option<&Under<'_>>,
) {
    if let Some((ghost, e)) = &motion.bar_ghost {
        let bounds = bar_layer_bounds(ghost, &Motion::SETTLED);
        bar_appearing_within(p, bounds, ghost.scale_percent, Some(*e), |p| {
            paint_bar_moving(
                p,
                ghost,
                dark,
                accent,
                None,
                &Motion::SETTLED,
                backdrop,
                under,
            );
        });
    }
    if motion.bar_away {
        return;
    }
    let bounds = bar_layer_bounds(bar, motion);
    bar_appearing_within(p, bounds, bar.scale_percent, motion.bar_entrance, |p| {
        paint_bar_moving(p, bar, dark, accent, focus, motion, backdrop, under);
    });
}

/// [`paint_bar`] at a moment of `motion`: the menu revealed from its top while it opens,
/// buttons blending into their current look. Over `under`, the bar and its menu are
/// acrylic; `backdrop` keeps their shadows (and, with `under`, their blurred backdrops)
/// between frames.
#[allow(clippy::too_many_arguments, reason = "one bar's full description")]
pub(crate) fn paint_bar_moving(
    p: &mut Painter<'_>,
    bar: &Bar,
    dark: bool,
    accent: [u8; 4],
    focus: Option<ControlId>,
    motion: &Motion,
    backdrop: &Backdrop,
    under: Option<&Under<'_>>,
) {
    Painting {
        bar,
        t: theme(dark),
        dark,
        accent: crate::contrast::accent(accent),
        focus,
        motion,
        backdrop,
        under,
        with_panel: true,
        clusters_only: false,
        glyph_fade: None,
        mark_reach: None,
    }
    .paint(p);
}

/// Paints the editor's command row `bar` ([`crate::command_row`]) on the window's Mica:
/// no panel, a divider between the groups inside each cluster, each button in its state,
/// blending into it at a moment of `motion` ([`crate::BarLooks`]).
pub fn paint_command_row(
    p: &mut Painter<'_>,
    bar: &Bar,
    dark: bool,
    accent: [u8; 4],
    focus: Option<ControlId>,
    motion: &Motion,
) {
    let backdrop = Backdrop::new(0.0);
    Painting {
        bar,
        t: theme(dark),
        dark,
        accent: crate::contrast::accent(accent),
        focus,
        motion,
        backdrop: &backdrop,
        under: None,
        with_panel: false,
        clusters_only: true,
        glyph_fade: None,
        mark_reach: None,
    }
    .paint(p);
}

/// A button's glyph changing: the control, the glyph it had, and how far the change is
/// (0.0 to 1.0); the old glyph fades out as the new one fades in.
pub(crate) type GlyphFade = (ControlId, char, f32);

/// How a bar in a window of its own (the record bar) is painted over its surface
/// ([`paint_bar_insides`]).
#[derive(Clone, Copy)]
pub(crate) struct Insides<'a> {
    /// Windows' dark mode.
    pub(crate) dark: bool,
    /// The accent, `[b, g, r, a]`: what is switched on.
    pub(crate) accent: [u8; 4],
    /// The button with the keyboard focus.
    pub(crate) focus: Option<ControlId>,
    /// Hover and press blends of the buttons.
    pub(crate) motion: &'a Motion,
    /// A button whose glyph is changing.
    pub(crate) glyph_fade: Option<GlyphFade>,
    /// A switched-on button whose mark reaches wider, and how far ([`mark_rect`]).
    pub(crate) mark_reach: Option<(ControlId, f32)>,
}

impl<'a> Insides<'a> {
    fn painting<'v>(&self, bar: &'v Bar, backdrop: &'v Backdrop) -> Painting<'v>
    where
        'a: 'v,
    {
        Painting {
            bar,
            t: theme(self.dark),
            dark: self.dark,
            accent: crate::contrast::accent(self.accent),
            focus: self.focus,
            motion: self.motion,
            backdrop,
            under: None,
            with_panel: false,
            clusters_only: false,
            glyph_fade: self.glyph_fade,
            mark_reach: self.mark_reach,
        }
    }
}

/// `bar`'s dividers and buttons as `look` has them, without its panel: for a bar in a
/// window whose surface is painted apart (the record bar).
pub(crate) fn paint_bar_insides(p: &mut Painter<'_>, bar: &Bar, look: &Insides<'_>) {
    let backdrop = Backdrop::new(0.0);
    look.painting(bar, &backdrop).paint(p);
}

/// Only button `id` of `bar`, as [`paint_bar_insides`] paints it (its fill, glyph, mark
/// and focus ring): for repainting one button's rectangle alone.
pub(crate) fn paint_bar_button(p: &mut Painter<'_>, bar: &Bar, id: ControlId, look: &Insides<'_>) {
    let Some(c) = bar.controls.iter().find(|c| c.id == id) else {
        return;
    };
    let backdrop = Backdrop::new(0.0);
    let painting = look.painting(bar, &backdrop);
    painting.button(p, c, &painting.icon_style());
}

/// The mark under switched-on button `button` at `scale_percent`: [`MARK_DIP`]'s 12 by 3
/// DIPs, 3 DIPs from the bottom, centred; `reach` (0.0 to 1.0) widens it on both sides
/// towards [`MARK_REACH_DIP`].
pub(crate) fn mark_rect(button: RectF, reach: f32, scale_percent: u32) -> RectF {
    let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
    let (rest, h, from_bottom) = (px(MARK_DIP.0), px(MARK_DIP.1), px(MARK_DIP.2));
    let w = rest + reach.clamp(0.0, 1.0) * (px(MARK_REACH_DIP) - rest);
    let centre = ((button.left + button.right) / 2.0).round();
    RectF {
        left: centre - w / 2.0,
        top: button.bottom - from_bottom - h,
        right: centre + w / 2.0,
        bottom: button.bottom - from_bottom,
    }
}

/// The lines between `bar`'s groups of buttons, centred in the gaps wider than the space
/// between buttons. With `clusters_only` (a command row spread across a window), only gaps
/// of a divider's room count: the wide gaps between clusters get none.
pub(crate) fn dividers(bar: &Bar, clusters_only: bool) -> Vec<RectF> {
    dividers_iter(bar, clusters_only)
        .map(|(_, line)| line)
        .collect()
}

/// Zero-allocation iterator over `(left_button_id, divider_rect)` pairs for `bar`.
fn dividers_iter(bar: &Bar, clusters_only: bool) -> impl Iterator<Item = (ControlId, RectF)> + '_ {
    let m = Metrics::at(bar.scale_percent);
    let line_h = dip_to_px(DIVIDER_HEIGHT_DIP, bar.scale_percent) as f32;
    let outline = RectF::from(bar.rect);
    let mid_y = (outline.top + outline.bottom) / 2.0;
    let top = (mid_y - line_h / 2.0).round();
    let bottom = (mid_y + line_h / 2.0).round();
    let edge = move |c: &Control| {
        if is_switch(c.id) { m.track_padding } else { 0 }
    };
    bar.controls.windows(2).filter_map(move |pair| {
        let [a, b] = pair else { return None };
        let (after_a, before_b) = (a.rect.right + edge(a), b.rect.left - edge(b));
        let gap = before_b - after_a;
        if gap > m.gap && (!clusters_only || gap <= m.divider_room()) {
            let left = ((after_a + before_b - m.divider) / 2) as f32;
            let line = RectF {
                left,
                top,
                right: left + m.divider as f32,
                bottom,
            };
            Some((a.id, line))
        } else {
            None
        }
    })
}

/// First and last switch controls (`Photo` / `Video`) in `controls`, without allocating.
fn switch_span(controls: &[Control]) -> Option<(&Control, &Control)> {
    let mut it = controls.iter().filter(|c| is_switch(c.id));
    let first = it.next()?;
    let last = it.next_back().unwrap_or(first);
    Some((first, last))
}

#[allow(
    clippy::too_many_arguments,
    reason = "renders a shared morphing acrylic panel"
)]
fn paint_morph_panel(
    p: &mut Painter<'_>,
    from: &Bar,
    to: &Bar,
    panel: RectF,
    dark: bool,
    accent: [u8; 4],
    backdrop: &Backdrop,
    under: Option<&Under<'_>>,
) -> f32 {
    let wide = from.rect.union(&to.rect);
    let wide_bar = if from.rect.width() >= to.rect.width() {
        from.rect
    } else {
        to.rect
    };
    let painter = Painting {
        bar: to,
        t: theme(dark),
        dark,
        accent: crate::contrast::accent(accent),
        focus: None,
        motion: &Motion::SETTLED,
        backdrop,
        under,
        with_panel: true,
        clusters_only: false,
        glyph_fade: None,
        mark_reach: None,
    };
    painter.morphing_panel(p, panel, wide, (wide_bar.width(), wide_bar.height()));
    painter.px(SHADOW_REACH_DIP)
}

fn paint_faded_bar(
    p: &mut Painter<'_>,
    rect: Rect,
    shadow_reach: f32,
    dx: f32,
    dy: f32,
    alpha: f32,
    draw: impl FnOnce(&mut Painter<'_>),
) {
    if alpha <= 0.0 {
        return;
    }
    let reach = RectF::from(rect).grow(shadow_reach);
    p.translate(dx, dy, |p| {
        if alpha >= 1.0 {
            draw(p);
        } else {
            p.opacity_within(reach, alpha, draw);
        }
    });
}

fn morph_alphas(t: f32) -> (f32, f32) {
    let t = t.clamp(0.0, 1.0);
    (
        (1.0 - t * 2.1).clamp(0.0, 1.0),
        ((t - 0.28) / 0.72).clamp(0.0, 1.0),
    )
}

/// Paints a standing overlay toolbar (Quick mark-up toolbar in combined capture mode, or
/// the dedicated Start bar in standard mode) morphing smoothly into the counting record bar
/// (`morph.t`: 0.0 at `morph.from` to 1.0 at `morph.to`): the acrylic pill interpolates its
/// bounds using the wider cached shadow/blur. When morphing from a Start bar, shared right-
/// anchored controls and the accent fill stay at 100 % opacity while only the front slot,
/// `Close` -> `Discard`, and `Start` -> `Stop` glyph/label cross-fade.
#[allow(
    clippy::too_many_arguments,
    reason = "renders a bar morph frame with theme, backdrop and acrylic context"
)]
pub(crate) fn paint_record_morph(
    p: &mut Painter<'_>,
    morph: &RecordMorph,
    dark: bool,
    accent: [u8; 4],
    backdrop: &Backdrop,
    under: Option<&Under<'_>>,
) {
    let from = &*morph.from;
    let to = &*morph.to;
    let panel = morph.panel();
    let shadow_reach = paint_morph_panel(p, from, to, panel, dark, accent, backdrop, under);

    let t = morph.t.clamp(0.0, 1.0);
    let from_start_bar = from.controls.iter().any(|c| c.id == ControlId::RecStart);

    p.clip(panel, |p| {
        if from_start_bar
            && paint_start_to_record_morph(p, from, to, &morph.state, panel, t, dark, accent)
        {
            return;
        }
        // Outgoing mark-up controls fade cleanly over the first half; incoming record controls
        // emerge smoothly over the second half, reaching full opacity on landing.
        let (out_alpha, in_alpha) = morph_alphas(t);
        let from_dx = panel.right - from.rect.right as f32;
        let from_dy = panel.top - from.rect.top as f32;
        let to_dx = panel.right - to.rect.right as f32;
        let to_dy = panel.top - to.rect.top as f32;

        let from_look = Insides {
            dark,
            accent,
            focus: None,
            motion: &Motion::SETTLED,
            glyph_fade: None,
            mark_reach: None,
        };

        paint_faded_bar(
            p,
            from.rect,
            shadow_reach,
            from_dx,
            from_dy,
            out_alpha,
            |p| {
                paint_bar_insides(p, from, &from_look);
            },
        );
        paint_faded_bar(p, to.rect, shadow_reach, to_dx, to_dy, in_alpha, |p| {
            paint_record_bar_insides(p, to, &morph.state, dark, accent);
        });
    });
}

/// Paints a standing overlay toolbar morphing in place between Quick mark-up and the Start
/// bar (`morph.t`: 0.0 at `morph.from` to 1.0 at `to`) on [`crate::MORPH`] (250 ms `glide()`):
/// interpolates a single acrylic pill using `morphing_panel` (one cached blur and split-half
/// shadow over `from.rect.union(&to.rect)`), keeping both bars centred inside the morphing
/// pill while cross-fading outgoing and incoming controls cleanly.
#[allow(
    clippy::too_many_arguments,
    reason = "renders a standing-strip morph frame with theme, backdrop and acrylic context"
)]
pub(crate) fn paint_strip_morph(
    p: &mut Painter<'_>,
    morph: &StripMorph,
    to: &Bar,
    dark: bool,
    accent: [u8; 4],
    backdrop: &Backdrop,
    under: Option<&Under<'_>>,
) {
    let from = &*morph.from;
    let panel = morph.panel(to);
    let shadow_reach = paint_morph_panel(p, from, to, panel, dark, accent, backdrop, under);

    let (out_alpha, in_alpha) = morph_alphas(morph.t);
    let panel_cx = (panel.left + panel.right) / 2.0;
    let from_cx = (from.rect.left + from.rect.right) as f32 / 2.0;
    let to_cx = (to.rect.left + to.rect.right) as f32 / 2.0;
    let from_dx = (panel_cx - from_cx).round();
    let from_dy = panel.top - from.rect.top as f32;
    let to_dx = (panel_cx - to_cx).round();
    let to_dy = panel.top - to.rect.top as f32;

    let look = Insides {
        dark,
        accent,
        focus: None,
        motion: &Motion::SETTLED,
        glyph_fade: None,
        mark_reach: None,
    };

    p.clip(panel, |p| {
        paint_faded_bar(
            p,
            from.rect,
            shadow_reach,
            from_dx,
            from_dy,
            out_alpha,
            |p| {
                paint_bar_insides(p, from, &look);
            },
        );
        paint_faded_bar(p, to.rect, shadow_reach, to_dx, to_dy, in_alpha, |p| {
            paint_bar_insides(p, to, &look);
        });
    });
}

/// One bar being painted.
struct Painting<'v> {
    bar: &'v Bar,
    t: &'v Theme,
    dark: bool,
    accent: [u8; 4],
    focus: Option<ControlId>,
    motion: &'v Motion,
    backdrop: &'v Backdrop,
    under: Option<&'v Under<'v>>,
    /// The bar's own panel is painted (not on the editor's command row).
    with_panel: bool,
    /// Only the dividers inside clusters are drawn ([`dividers`]): the command row.
    clusters_only: bool,
    /// A button whose glyph is changing.
    glyph_fade: Option<GlyphFade>,
    /// A switched-on button whose mark reaches wider ([`mark_rect`]).
    mark_reach: Option<(ControlId, f32)>,
}

impl Painting<'_> {
    fn px(&self, dip: f32) -> f32 {
        dip_to_px(dip, self.bar.scale_percent) as f32
    }

    /// An acrylic panel (opaque without `under`): its shadow, its fill and its inner
    /// edge.
    fn panel(&self, p: &mut Painter<'_>, rest: Rect) {
        let t = self.t;
        let scale = self.bar.scale_percent;
        let r = RectF::from(rest);
        let radius = self.px(BAR_RADIUS_DIP);
        p.soft_shadow(
            self.backdrop,
            r,
            radius,
            &shadow_layers(t.shadow, scale),
            1.0,
        );
        let sigma = t.acrylic.blur_dip * scale as f32 / 100.0;
        let acrylic = self
            .under
            .is_some_and(|u| p.acrylic(u, r, radius, rest, &t.acrylic, sigma));
        if !acrylic {
            p.fill_round_rect(r, radius, t.solid);
        }
        let w = edge_px(t, scale);
        p.stroke_round_rect(r.grow(-w / 2.0), radius - w / 2.0, w, t.stroke);
    }

    fn paint(&self, p: &mut Painter<'_>) {
        let (bar, t) = (self.bar, self.t);
        let m = Metrics::at(bar.scale_percent);
        if let Some(morph) = self.motion.bar_morph.as_ref().filter(|mo| mo.of(bar)) {
            self.paint_morphing(p, morph);
            return;
        }
        if self.with_panel {
            self.panel(p, bar.rect);
        }

        // The switch's track, around its buttons.
        if let Some((first, last)) = switch_span(&bar.controls) {
            let track = RectF {
                left: first.rect.left as f32,
                top: first.rect.top as f32,
                right: last.rect.right as f32,
                bottom: first.rect.bottom as f32,
            }
            .grow(m.track_padding as f32);
            p.fill_round_rect(track, self.px(TRACK_RADIUS_DIP), t.track);
        }

        // Dividers, centred between groups.
        for (_, line) in dividers_iter(bar, self.clusters_only) {
            p.fill_rect(line, t.divider);
        }

        let icon_style = TextStyle {
            family: ICON_FONT,
            size: self.px(ICON_DIP),
            weight: 400,
            align: TextAlign::Center,
        };
        for c in &bar.controls {
            self.button(p, c, &icon_style);
        }
        self.bar_menu(p, &icon_style);
    }

    /// The bar's menu, open or fading out once closed.
    fn bar_menu(&self, p: &mut Painter<'_>, icon_style: &TextStyle) {
        let bar = self.bar;
        if bar.menu.open {
            let (reveal, fade) = (self.motion.menu_reveal, self.motion.menu_fade);
            self.menu_appearing(p, &bar.menu, reveal, fade, icon_style);
        } else if let Some((ghost, a)) = &self.motion.menu_ghost
            && bar.controls.iter().any(|c| c.id == ghost.button)
        {
            // A menu of this bar that closed: it fades out where it was ([`MENU`]).
            let reveal = (a.reveal < 1.0).then_some(a.reveal);
            self.menu_appearing(p, ghost, reveal, Some(a.opacity), icon_style);
        }
    }

    fn icon_style(&self) -> TextStyle {
        TextStyle {
            family: ICON_FONT,
            size: self.px(ICON_DIP),
            weight: 400,
            align: TextAlign::Center,
        }
    }

    /// The capture bar changing between its Photo and Video layouts ([`Motion::bar_morph`]):
    /// its panel closing up or widening, the buttons and dividers that stay gliding to their
    /// places, the switch's raised pill gliding to the side chosen, and the buttons and
    /// dividers that come or go blending in or out, all inside the panel.
    fn paint_morphing(&self, p: &mut Painter<'_>, morph: &Morph) {
        let (bar, t) = (self.bar, self.t);
        let from = &*morph.from;
        let m = Metrics::at(bar.scale_percent);
        let panel = morph.panel(bar);
        if self.with_panel {
            let wide = if from.rect.width() >= bar.rect.width() {
                from.rect
            } else {
                bar.rect
            };
            self.morphing_panel(p, panel, wide, (wide.width(), wide.height()));
        }
        let icon_style = self.icon_style();
        let has = |b: &Bar, id: ControlId| b.controls.iter().any(|c| c.id == id);
        p.clip(panel, |p| {
            let mut switches = bar
                .controls
                .iter()
                .filter(|c| is_switch(c.id))
                .filter_map(|c| morph.place(c));
            if let Some(first) = switches.next() {
                let last = switches.next_back().unwrap_or(first);
                let track = RectF {
                    left: first.left as f32,
                    top: first.top as f32,
                    right: last.right as f32,
                    bottom: first.bottom as f32,
                }
                .grow(m.track_padding as f32);
                p.fill_round_rect(track, self.px(TRACK_RADIUS_DIP), t.track);
            }
            for (id, line) in dividers_iter(bar, self.clusters_only) {
                match dividers_iter(from, self.clusters_only).find(|(old, _)| *old == id) {
                    Some((_, old)) => {
                        let left = (old.left + (line.left - old.left) * morph.t).round();
                        let moved = RectF {
                            left,
                            right: left + (line.right - line.left),
                            ..line
                        };
                        p.fill_rect(moved, t.divider);
                    }
                    None => p.fill_rect(line, fade(t.divider, morph.fade)),
                }
            }
            for (_, line) in dividers_iter(from, self.clusters_only)
                .filter(|(id, _)| !dividers_iter(bar, self.clusters_only).any(|(n, _)| n == *id))
            {
                p.fill_rect(line, fade(t.divider, 1.0 - morph.fade));
            }
            if let Some(pill) = morph.pill(bar) {
                self.raised(p, pill, 1.0);
            }
            for c in &bar.controls {
                if let Some(rect) = morph.place(c) {
                    let moved = Control { rect, ..c.clone() };
                    self.button_with(p, &moved, &icon_style, false);
                }
            }
            let reach = |c: &Control| RectF::from(c.rect).grow(self.px(SHADOW_REACH_DIP));
            for c in bar.controls.iter().filter(|c| !has(from, c.id)) {
                p.opacity_within(reach(c), morph.fade, |p| self.button(p, c, &icon_style));
            }
            for c in from.controls.iter().filter(|c| !has(bar, c.id)) {
                let gone = 1.0 - morph.fade;
                if gone > 0.0 {
                    p.opacity_within(reach(c), gone, |p| self.button(p, c, &icon_style));
                }
            }
        });
        self.bar_menu(p, &icon_style);
    }

    /// The panel of a bar closing up or widening, at `r` between its two widths, with
    /// acrylic cached over `backdrop_area` and its split-half shadow reused at `shadow_size`
    /// (the wider of the two bars, already cached in `backdrop`), so no morph frame rebuilds
    /// a shadow bitmap.
    fn morphing_panel(
        &self,
        p: &mut Painter<'_>,
        r: RectF,
        backdrop_area: Rect,
        shadow_size: (u32, u32),
    ) {
        let t = self.t;
        let scale = self.bar.scale_percent;
        let radius = self.px(BAR_RADIUS_DIP);
        let width = shadow_size.0 as f32;
        let reach = self.px(SHADOW_REACH_DIP);
        let mid = ((r.left + r.right) / 2.0).round();
        let band = |left: f32, right: f32| RectF {
            left,
            right,
            top: r.top - reach,
            bottom: r.bottom + reach,
        };
        let layers = shadow_layers(t.shadow, scale);
        p.clip(band(r.left - reach, mid), |p| {
            let whole = RectF {
                right: r.left + width,
                ..r
            };
            p.soft_shadow_sized(self.backdrop, whole, shadow_size, radius, &layers, 1.0);
        });
        p.clip(band(mid, r.right + reach), |p| {
            let whole = RectF {
                left: r.right - width,
                ..r
            };
            p.soft_shadow_sized(self.backdrop, whole, shadow_size, radius, &layers, 1.0);
        });
        let sigma = t.acrylic.blur_dip * scale as f32 / 100.0;
        let acrylic = self
            .under
            .is_some_and(|u| p.acrylic(u, r, radius, backdrop_area, &t.acrylic, sigma));
        if !acrylic {
            p.fill_round_rect(r, radius, t.solid);
        }
        let w = edge_px(t, scale);
        p.stroke_round_rect(r.grow(-w / 2.0), radius - w / 2.0, w, t.stroke);
    }

    /// The switch's raised look over `r`, `a` of it (0.0 to 1.0): its shadow, its fill,
    /// its edge and its band.
    fn raised(&self, p: &mut Painter<'_>, r: RectF, a: f32) {
        let t = self.t;
        let radius = self.px(BUTTON_RADIUS_DIP);
        let (dy, sigma, color) = t.raised_shadow;
        p.soft_shadow(
            self.backdrop,
            r,
            radius,
            &shadow_layers([(dy, sigma, color)], self.bar.scale_percent),
            a,
        );
        p.fill_round_rect(r, radius, fade(t.raised, a));
        let w = self.px(1.0).max(1.0);
        if let Some(edge) = t.raised_edge {
            p.stroke_round_rect(r.grow(-w / 2.0), radius - w / 2.0, w, fade(edge, a));
        }
        let (down, band) = t.raised_band;
        p.fill_round_band(r, radius, down * w, fade(band, a));
    }

    /// `menu` shown down to `reveal` of its height (its shadow with it, as Snipping Tool's
    /// menu unrolls; nothing moves) at opacity `fade`; `None`: all of it, opaque.
    fn menu_appearing(
        &self,
        p: &mut Painter<'_>,
        menu: &Menu,
        reveal: Option<f32>,
        fade: Option<f32>,
        icon_style: &TextStyle,
    ) {
        let opacity = fade.unwrap_or(1.0).clamp(0.0, 1.0);
        if opacity <= 0.0 {
            return;
        }
        let paint = |p: &mut Painter<'_>| match reveal {
            Some(share) => {
                let r = RectF::from(menu.rect);
                let reach = self.px(SHADOW_REACH_DIP);
                let shown = RectF {
                    left: r.left - reach,
                    top: r.top - reach,
                    right: r.right + reach,
                    bottom: (r.top + share.clamp(0.0, 1.0) * (r.bottom - r.top)).round(),
                };
                p.clip(shown, |p| self.menu(p, menu, icon_style));
            }
            None => self.menu(p, menu, icon_style),
        };
        if opacity < 1.0 {
            let bounds = RectF::from(menu.rect).grow(self.px(PANEL_LAYER_REACH_DIP));
            p.opacity_within(bounds, opacity, paint);
        } else {
            paint(p);
        }
    }

    fn button(&self, p: &mut Painter<'_>, c: &Control, icon_style: &TextStyle) {
        self.button_with(p, c, icon_style, true);
    }

    /// [`Painting::button`]; without `raised`, a side of the switch is painted without its
    /// raised look (the pill gliding apart, [`Motion::bar_morph`]).
    fn button_with(&self, p: &mut Painter<'_>, c: &Control, icon_style: &TextStyle, raised: bool) {
        let t = self.t;
        let r = RectF::from(c.rect);
        let radius = self.px(BUTTON_RADIUS_DIP);
        match c.id {
            // Not a button: `paint_record_bar` paints the time.
            ControlId::RecTime => return,
            // Not a button: the Start bar's zone size, in the time's place and style.
            ControlId::RecZoneSize(size) => {
                paint_zone_size(p, r, self.bar.scale_percent, size, t);
                return;
            }
            // Not a button: combined capture mode's instant-record indicator on the capture bar.
            ControlId::InstantRecordBadge => {
                paint_instant_record_badge(p, r, self.bar.scale_percent, t);
                return;
            }
            id if labelled(id) => {
                self.labelled_button(p, c);
                if self.focus == Some(c.id) {
                    let scale = self.bar.scale_percent;
                    let fill = labelled_fill(r, scale);
                    paint_focus_ring(p, fill, radius, scale, t);
                }
                return;
            }
            _ => {}
        }
        let mut shown = look(t, c.id, shown_state(self.bar, c), self.accent);
        if let Some(b) = self.motion.blend(c.id) {
            shown = look(t, c.id, b.from, self.accent).mix(shown, b.t);
        }
        if raised && shown.raised > 0.0 {
            self.raised(p, r, shown.raised);
        }
        if shown.fill[3] > 0 {
            // Clip an extended round end to a square join. Painting a
            // strip over the original fill doubles its translucent tint.
            match c.id {
                ControlId::Frame => p.clip(r, |p| {
                    p.fill_round_rect(
                        RectF {
                            right: r.right + radius,
                            ..r
                        },
                        radius,
                        shown.fill,
                    )
                }),
                ControlId::FrameOptions => p.clip(r, |p| {
                    p.fill_round_rect(
                        RectF {
                            left: r.left - radius,
                            ..r
                        },
                        radius,
                        shown.fill,
                    )
                }),
                _ => p.fill_round_rect(r, radius, shown.fill),
            }
        }
        if matches!(
            c.id,
            ControlId::HexValue | ControlId::RgbValue | ControlId::ColorFormat
        ) {
            self.picker_button(p, c, icon_style, shown.icon);
            self.focus_ring(p, c);
            return;
        }
        let ink = self
            .bar
            .ink
            .iter()
            .find(|(id, _)| *id == c.id)
            .map(|(_, color)| *color);
        if let Some(color) = ink {
            // TODO(F7 observe): the ink bar: 10 x 3 DIPs, 16 wide when selected. Its width
            // follows the button's blend into or out of its checked look, and a new ink
            // blends in over the same time.
            let checked = |s: ControlState| f32::from(u8::from(s == ControlState::Checked));
            let now = checked(shown_state(self.bar, c));
            let selected = self
                .motion
                .blend(c.id)
                .map_or(now, |b| checked(b.from) + (now - checked(b.from)) * b.t);
            let color = self
                .motion
                .ink_fade(c.id)
                .map_or(color, |(old, k)| mix(old, color, k));
            let (narrow, wide) = (self.px(10.0), self.px(16.0));
            let (w, h, from_bottom) = (
                narrow + (wide - narrow) * selected,
                self.px(MARK_DIP.1),
                self.px(MARK_DIP.2),
            );
            let centre = ((r.left + r.right) / 2.0).round();
            let mark = RectF {
                left: centre - w / 2.0,
                top: r.bottom - from_bottom - h,
                right: centre + w / 2.0,
                bottom: r.bottom - from_bottom,
            };
            p.fill_round_rect(mark, h / 2.0, color);
        } else if shown.mark[3] > 0 && c.id != ControlId::FrameOptions {
            let reach = self
                .mark_reach
                .filter(|(id, _)| *id == c.id)
                .map_or(0.0, |(_, k)| k);
            let mark = mark_rect(r, reach, self.bar.scale_percent);
            let h = mark.bottom - mark.top;
            p.fill_round_rect(mark, h / 2.0, shown.mark);
        }
        // The chevron dips while its button is pressed.
        let pressed = c.state == ControlState::Pressed;
        let dip = self.motion.dip(c.id, pressed) * self.px(DIP_DIP);
        let dipped = |r: RectF| RectF {
            top: r.top + dip,
            bottom: r.bottom + dip,
            ..r
        };
        if matches!(c.id, ControlId::ModeMenu | ControlId::MoreTools) {
            let column = |(from, to): (f32, f32)| RectF {
                left: r.left + self.px(from),
                right: r.left + self.px(to),
                ..r
            };
            let chevron_style = TextStyle {
                size: self.px(CHEVRON_DIP),
                ..*icon_style
            };
            glyph(p, c.icon, column(DROPDOWN_ICON_DIP), icon_style, shown.icon);
            glyph(
                p,
                CHEVRON,
                dipped(column(DROPDOWN_CHEVRON_DIP)),
                &chevron_style,
                secondary_on(t, shown.icon),
            );
        } else if c.id == ControlId::Spotlight {
            let cx = (r.left + r.right) * 0.5;
            let cy = (r.top + r.bottom) * 0.5;
            let u = (self.bar.scale_percent as f32 / 100.).min((r.right - r.left) / 20.);
            let area = |w: f32, h: f32| RectF {
                left: cx - w * u,
                top: cy - h * u,
                right: cx + w * u,
                bottom: cy + h * u,
            };
            p.stroke_rect_dashed(
                area(7.5, 7.5),
                1.3 * u,
                crate::Dashes {
                    dash: 2.2 * u,
                    gap: 2. * u,
                    offset: 0.,
                },
                shown.icon,
            );
            p.fill_round_rect(area(4., 3.), 1.2 * u, shown.icon);
        } else if c.id == ControlId::Frame {
            let cx = (r.left + r.right) * 0.5;
            let cy = (r.top + r.bottom) * 0.5;
            let u = (self.bar.scale_percent as f32 / 100.).min((r.right - r.left) / 20.);
            for (w, h, rad) in [(7.5, 7.5, 3.), (4., 3.5, 1.2)] {
                let box_rect = RectF {
                    left: cx - w * u,
                    top: cy - h * u,
                    right: cx + w * u,
                    bottom: cy + h * u,
                };
                p.stroke_round_rect(box_rect, rad * u, 1.3 * u, shown.icon);
            }
        } else if matches!(c.id, ControlId::RedactOptions | ControlId::FrameOptions) {
            // The chevron beside Quick redact, as on the drop-down buttons.
            let chevron_style = TextStyle {
                size: self.px(CHEVRON_DIP),
                ..*icon_style
            };
            glyph(
                p,
                c.icon,
                dipped(r),
                &chevron_style,
                secondary_on(t, shown.icon),
            );
        } else if c.id == ControlId::AddText {
            let style = TextStyle {
                family: UI_FONT,
                size: self.px(20.0),
                weight: 600,
                align: TextAlign::Center,
            };
            glyph(p, c.icon, r, &style, shown.icon);
        } else if c.id == ControlId::Shapes {
            // The font has no Shapes icon: a square overlapped by a circle, 16 DIPs.
            let (cx, cy, u) = (
                (r.left + r.right) / 2.0,
                (r.top + r.bottom) / 2.0,
                self.px(1.0),
            );
            let line = u.max(1.0);
            let square = RectF {
                left: cx - 6.5 * u,
                top: cy - 6.5 * u,
                right: cx + 2.0 * u,
                bottom: cy + 2.0 * u,
            };
            p.stroke_round_rect(square, 1.5 * u, line, shown.icon);
            let c2 = snip_geometry::PointF {
                x: cx + 1.6 * u,
                y: cy + 1.6 * u,
            };
            p.stroke_ellipse(c2, 4.4 * u, 4.4 * u, line, shown.icon);
        } else if let Some((_, old, k)) = self
            .glyph_fade
            .filter(|g| g.0 == c.id)
            .or_else(|| self.motion.glyph_fade(c.id))
        {
            let k = k.clamp(0.0, 1.0);
            glyph(p, old, r, icon_style, fade(shown.icon, 1.0 - k));
            glyph(p, c.icon, r, icon_style, fade(shown.icon, k));
        } else {
            glyph(p, c.icon, r, icon_style, shown.icon);
        }
        if has_flyout(c.id) {
            let inset = self.px(FLYOUT_CHEVRON_INSET_DIP);
            let side = self.px(FLYOUT_CHEVRON_DIP);
            let corner = RectF {
                left: r.right - inset - side,
                top: r.bottom - inset - side,
                right: r.right - inset,
                bottom: r.bottom - inset,
            };
            let chevron_style = TextStyle {
                size: side,
                ..*icon_style
            };
            let color = if t.contrast.is_some() {
                shown.icon
            } else {
                fade(shown.icon, FLYOUT_CHEVRON_ALPHA)
            };
            glyph(p, CHEVRON, dipped(corner), &chevron_style, color);
        }
        self.focus_ring(p, c);
    }

    /// The accent Start and Stop buttons: WinUI's AccentButton, 32 DIPs high inside its
    /// cell ([`labelled_fill`]), the glyph and the label ("Start", "Stop") centred
    /// together, 8 DIPs apart, in the button's foreground.
    fn labelled_button(&self, p: &mut Painter<'_>, c: &Control) {
        let r = labelled_fill(RectF::from(c.rect), self.bar.scale_percent);
        let state = shown_state(self.bar, c);
        // Hover and press blend in as every bar button's look does.
        let from = self.motion.blend(c.id).map(|b| (b.from, b.t));
        let ink = paint_accent_button_from(
            p,
            r,
            from,
            state,
            self.accent,
            self.t.dark,
            self.bar.scale_percent,
        );
        paint_labelled_insides(
            p,
            r,
            c.icon,
            button_label(c.id),
            ink,
            self.bar.scale_percent,
        );
    }

    /// Windows' focus visual around `c` when it has the keyboard focus: a 2-pixel outer
    /// line and a 1-pixel inner line.
    fn focus_ring(&self, p: &mut Painter<'_>, c: &Control) {
        if self.focus == Some(c.id) {
            let radius = self.px(BUTTON_RADIUS_DIP);
            paint_focus_ring(
                p,
                RectF::from(c.rect),
                radius,
                self.bar.scale_percent,
                self.t,
            );
        }
    }

    /// The colour picker bar's value (a swatch and the colour's text, from the bar's ink
    /// of the control; nothing without a colour) and its format drop-down (the checked
    /// format's name and a chevron). A disabled value with a colour is the live one, under
    /// the pointer before a colour is fixed: its text in the secondary ink, Copy's glyph
    /// disabled. Fixing it blends them into the enabled inks, as the button's own look.
    fn picker_button(
        &self,
        p: &mut Painter<'_>,
        c: &Control,
        icon_style: &TextStyle,
        icon: [u8; 4],
    ) {
        let t = self.t;
        let r = RectF::from(c.rect);
        let label_style = TextStyle {
            family: UI_FONT,
            size: self.px(LABEL_DIP),
            weight: 400,
            align: TextAlign::Start,
        };
        let raise = self.px(ITEM_LABEL_RAISE_DIP);
        // An ink of each look, blending from the old look's as the button does.
        let blend = self.motion.blend(c.id);
        let ink_of = |disabled: [u8; 4], enabled: [u8; 4]| {
            if t.contrast.is_some() && c.state != ControlState::Disabled {
                return icon;
            }
            let of = |s: ControlState| {
                if s == ControlState::Disabled {
                    disabled
                } else {
                    enabled
                }
            };
            match blend {
                Some(b) => mix(of(b.from), of(c.state), b.t),
                None => of(c.state),
            }
        };
        let color = ink_of(t.icon_disabled, t.icon);
        if c.id == ControlId::ColorFormat {
            let name = self
                .bar
                .menu
                .items
                .iter()
                .chain(self.bar.menu_aside.iter().flat_map(|m| &m.items))
                .find(|i| i.state == ControlState::Checked)
                .map_or("", |i| i.tooltip);
            let label = RectF {
                left: r.left + self.px(12.0),
                right: r.right - self.px(26.0),
                top: r.top - raise,
                bottom: r.bottom - raise,
            };
            p.text(name, label, &label_style, color);
            let pressed = c.state == ControlState::Pressed;
            let dip = self.motion.dip(c.id, pressed) * self.px(DIP_DIP);
            let chevron = RectF {
                left: r.right - self.px(26.0),
                right: r.right - self.px(8.0),
                top: r.top + dip,
                bottom: r.bottom + dip,
            };
            let chevron_style = TextStyle {
                size: self.px(CHEVRON_DIP),
                ..*icon_style
            };
            glyph(p, CHEVRON, chevron, &chevron_style, secondary_on(t, color));
            return;
        }
        let Some(ink) = self
            .bar
            .ink
            .iter()
            .find(|(id, _)| *id == c.id)
            .map(|(_, ink)| *ink)
            .filter(|ink| ink[3] > 0)
        else {
            return;
        };
        let side = self.px(20.0);
        let mid_y = ((r.top + r.bottom) / 2.0).round();
        let swatch = RectF {
            left: r.left + self.px(8.0),
            top: mid_y - side / 2.0,
            right: r.left + self.px(8.0) + side,
            bottom: mid_y + side / 2.0,
        };
        let w = self.px(1.0).max(1.0);
        let radius = self.px(BUTTON_RADIUS_DIP);
        p.fill_round_rect(swatch, radius, [ink[0], ink[1], ink[2], 0xff]);
        p.stroke_round_rect(swatch.grow(-w / 2.0), radius - w / 2.0, w, t.divider_strong);
        // It reads as a button: Copy's glyph at its right.
        let copy = RectF {
            left: r.right - self.px(28.0),
            right: r.right - self.px(4.0),
            ..r
        };
        let copy_style = TextStyle {
            size: self.px(14.0),
            ..*icon_style
        };
        let fades = &self.motion.copy_fades;
        let success = t.contrast.map_or(t.success, |_| color);
        paint_copy_glyph(p, c, '\u{E8C8}', copy, &copy_style, color, success, fades);
        let mut buf = [0; 24];
        let text = ColorFormat::of(c.id)
            .unwrap_or_default()
            .write(ink, &mut buf);
        let label = RectF {
            left: swatch.right + self.px(8.0),
            right: copy.left,
            top: r.top - raise,
            bottom: r.bottom - raise,
        };
        // Live (the colour under the pointer, nothing fixed yet: the value cannot be
        // clicked), in the secondary ink; fixed, in the primary.
        let text_color = ink_of(t.icon_secondary, t.icon);
        // Live, it changes with each pixel the pointer crosses: laid out among the passing
        // texts, so the values gone by do not push the bars' labels out of those kept.
        p.text_passing(text, label, &label_style, text_color);
    }

    /// The open mode menu: an acrylic flyout; the current mode's item filled and marked by
    /// an accent bar at its left; the highlighted item filled; each with its icon and label.
    fn menu(&self, p: &mut Painter<'_>, menu: &Menu, icon_style: &TextStyle) {
        let t = self.t;
        self.panel(p, menu.rect);
        let label_style = TextStyle {
            family: UI_FONT,
            size: self.px(LABEL_DIP),
            weight: 400,
            align: TextAlign::Start,
        };
        let radius = self.px(BUTTON_RADIUS_DIP);
        for item in &menu.items {
            let r = RectF::from(item.rect);
            let current = item.state == ControlState::Checked;
            let highlight = |state| {
                if current || state == ControlState::Hovered {
                    t.hover
                } else {
                    CLEAR
                }
            };
            let mut fill = highlight(menu_item_state(menu, item));
            if let Some(b) = self.motion.blend(item.id) {
                fill = mix(highlight(b.from), fill, b.t);
            }
            if fill[3] > 0 {
                p.fill_round_rect(r, radius, fill);
            }
            if current {
                let (top, w, h) = (
                    self.px(SELECTED_BAR_DIP.0),
                    self.px(SELECTED_BAR_DIP.1),
                    self.px(SELECTED_BAR_DIP.2),
                );
                let mark = RectF {
                    left: r.left,
                    top: r.top + top,
                    right: r.left + w,
                    bottom: r.top + top + h,
                };
                let mark_ink = t.contrast.map_or(self.accent, |c| c.highlight_text);
                p.fill_round_rect(mark, w / 2.0, mark_ink);
            }
            let color = if item.state == ControlState::Disabled {
                t.icon_disabled
            } else if let Some(c) = t.contrast.filter(|_| fill[3] > 0) {
                c.highlight_text
            } else {
                t.icon
            };
            let icon = RectF {
                left: r.left + self.px(ITEM_ICON_DIP.0),
                right: r.left + self.px(ITEM_ICON_DIP.1),
                ..r
            };
            // Items without an icon (the colour formats) start their label where the icon
            // would be.
            let label_left = if item.icon == '\u{0}' {
                ITEM_ICON_DIP.0
            } else {
                glyph(p, item.icon, icon, icon_style, color);
                ITEM_LABEL_DIP
            };
            let raise = self.px(ITEM_LABEL_RAISE_DIP);
            let label = RectF {
                left: r.left + self.px(label_left),
                top: r.top - raise,
                bottom: r.bottom - raise,
                ..r
            };
            p.text(item.tooltip, label, &label_style, color);
            let keys = menu.tool_keys.as_ref().map_or(&[][..], |k| k.of(item.id));
            if !keys.is_empty() {
                paint_keycaps(p, keys, r, self.dark, self.bar.scale_percent);
            }
        }
    }
}

/// Windows' focus visual around `r` (corners `radius`), all of it outside the control as
/// WinUI's `FocusVisualMargin` of -3 places it: a 2-DIP outer line (FocusStrokeColorOuter)
/// from 1 to 3 DIPs out and a 1-DIP inner line (FocusStrokeColorInner) just outside the
/// edge.
fn paint_focus_ring(p: &mut Painter<'_>, r: RectF, radius: f32, scale: u32, t: &Theme) {
    let w = (dip_to_px(1.0, scale) as f32).max(1.0);
    p.stroke_round_rect(r.grow(2.0 * w), radius + 2.0 * w, 2.0 * w, t.focus.0);
    p.stroke_round_rect(r.grow(w / 2.0), radius + w / 2.0, w, t.focus.1);
}

/// The switch's track, in DIPs: WinUI's ToggleSwitch, 40 x 20.
pub(crate) const SWITCH_TRACK_DIP: (f32, f32) = (40.0, 20.0);

/// How a switch looks at a moment, each 0.0 to 1.0: where its knob is (off to on), how far
/// its on look has come in, how far it has swelled under the pointer, how far it is
/// stretched by a press ([`crate::SwitchMotion`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwitchLook {
    /// Where its knob is.
    pub on: f32,
    /// How far its on look (the lit track, the knob's colour) shows.
    pub fill: f32,
    /// How far its knob has swelled (12 to 14 DIPs).
    pub hover: f32,
    /// How far its knob is stretched (3 DIPs wider).
    pub press: f32,
}

impl SwitchLook {
    /// At rest: `on` or off, swelled while `hovered` or `pressed`, stretched while
    /// `pressed`.
    pub fn rest(on: bool, hovered: bool, pressed: bool) -> SwitchLook {
        let w = |b: bool| if b { 1.0 } else { 0.0 };
        SwitchLook {
            on: w(on),
            fill: w(on),
            hover: w(hovered || pressed),
            press: w(pressed),
        }
    }
}

/// The knob of a switch in `track` looking `look`, at scale `scale`: the windows'
/// ToggleSwitch, 12 DIPs at rest off and on, 14 under the pointer, 17 x 14 pressed (kept
/// 1.5 DIPs further inside the track).
pub(crate) fn switch_knob(track: RectF, look: SwitchLook, scale: u32) -> RectF {
    let dip = |d: f32| d * scale as f32 / 100.0;
    let (on, hover, press) = (
        look.on.clamp(0.0, 1.0),
        look.hover.clamp(0.0, 1.0),
        look.press.clamp(0.0, 1.0),
    );
    let half = (track.bottom - track.top) / 2.0;
    let h = dip(12.0 + 2.0 * hover);
    let knob_w = h + dip(3.0 * press);
    let inset = dip(1.5 * press);
    let cx = track.left + half + inset + (track.right - track.left - 2.0 * half - 2.0 * inset) * on;
    let cy = (track.top + track.bottom) / 2.0;
    RectF {
        left: cx - knob_w / 2.0,
        top: cy - h / 2.0,
        right: cx + knob_w / 2.0,
        bottom: cy + h / 2.0,
    }
}

/// The Windows 11 switch in `track` (scale `scale`, [`SWITCH_TRACK_DIP`]), as the settings
/// windows draw theirs. Off: an outlined track and a knob in the secondary ink. On: a track
/// lit in `accent` (a vertical gradient with a faint shade inside its top) and a raised
/// knob with a gradient and a small shadow ([`switch_knob`]). The looks cross-fade with
/// `look.fill`; the knob's place follows `look.on`.
pub(crate) fn paint_switch(
    p: &mut Painter<'_>,
    track: RectF,
    look: SwitchLook,
    accent: [u8; 4],
    dark: bool,
    scale: u32,
) {
    let t = theme(dark);
    let dip = |d: f32| d * scale as f32 / 100.0;
    let w = (dip_to_px(1.0, scale) as f32).max(1.0);
    // The looks cross-fade with `fill`; the knob's place and size are [`switch_knob`]'s.
    let on = look.fill.clamp(0.0, 1.0);
    let half = (track.bottom - track.top) / 2.0;
    let knob = switch_knob(track, look, scale);
    let h = knob.bottom - knob.top;
    if let Some(c) = t.contrast {
        // Off: a Window track with a WindowText edge and knob; on: Highlight with a
        // HighlightText knob.
        p.fill_round_rect(track, half, mix(c.window, c.highlight, on));
        p.stroke_round_rect(
            track.grow(-w / 2.0),
            half - w / 2.0,
            w,
            mix(c.text, c.highlight, on),
        );
        p.fill_round_rect(knob, h / 2.0, mix(c.text, c.highlight_text, on));
        return;
    }
    if on < 1.0 {
        p.fill_round_rect(track, half, fade(t.track, 1.0 - on));
        let rail = fade(t.slider_rail, 1.0 - on);
        p.stroke_round_rect(track.grow(-w / 2.0), half - w / 2.0, w, rail);
    }
    if on > 0.0 {
        let [top, bottom] = lit_track(accent, dark);
        p.fill_round_rect_vertical(track, half, fade(top, on), fade(bottom, on));
        p.fill_round_band(track, half, w, fade(SWITCH_TRACK_SHADE, on));
    }
    // The shadow comes with the light: a soft edge a DIP under the knob.
    if on > 0.0 {
        let shadow = RectF {
            top: knob.top + dip(1.0),
            bottom: knob.bottom + dip(1.0),
            ..knob
        };
        for (grow, alpha) in SWITCH_KNOB_SHADOW {
            let r = shadow.grow(grow * w);
            let color = [0, 0, 0, (alpha * on * 255.0).round() as u8];
            p.fill_round_rect(r, (r.bottom - r.top) / 2.0, color);
        }
    }
    let [lit_top, lit_bottom] = lit_knob(accent, dark);
    p.fill_round_rect_vertical(
        knob,
        h / 2.0,
        mix(t.icon_secondary, lit_top, on),
        mix(t.icon_secondary, lit_bottom, on),
    );
}

/// The shade inside the top of a lit switch track.
const SWITCH_TRACK_SHADE: [u8; 4] = [0, 0, 0, 0x1d];
/// The lit knob's shadow, at full strength: rings grown from the knob (in pixels of one
/// DIP) and their alpha, together a 2-DIP blur at about 0.35.
const SWITCH_KNOB_SHADOW: [(f32, f32); 2] = [(1.0, 0.1), (0.5, 0.2)];

/// A lit switch track's gradient from `accent`, top and bottom.
fn lit_track(accent: [u8; 4], dark: bool) -> [[u8; 4]; 2] {
    let (white, black) = ([0xff, 0xff, 0xff, 0xff], [0, 0, 0, 0xff]);
    if dark {
        [mix(accent, white, 0.15), mix(accent, black, 0.06)]
    } else {
        [mix(accent, white, 0.08), mix(accent, black, 0.1)]
    }
}

/// A lit switch knob's gradient, top and bottom: near black tinted by `accent` in dark
/// mode, white in light mode.
fn lit_knob(accent: [u8; 4], dark: bool) -> [[u8; 4]; 2] {
    let black = [0, 0, 0, 0xff];
    if dark {
        [mix(accent, black, 0.84), mix(accent, black, 0.9)]
    } else {
        [[0xff, 0xff, 0xff, 0xff], [0xf5, 0xf2, 0xf1, 0xff]]
    }
}

/// The bars' focus visual around `r` (corners `radius`) in theme `dark`, for controls
/// painted outside a bar's own painting (the clip window's).
pub(crate) fn focus_ring_around(
    p: &mut Painter<'_>,
    r: RectF,
    radius: f32,
    scale: u32,
    dark: bool,
) {
    paint_focus_ring(p, r, radius, scale, theme(dark));
}

/// The fill and icon colour a bar button `c` of `bar` shows now at a moment of `motion`,
/// as the bars paint their buttons: hover and press fills, the disabled icon, blending
/// from its old look.
pub(crate) fn button_look(
    bar: &Bar,
    c: &Control,
    dark: bool,
    accent: [u8; 4],
    motion: &Motion,
) -> ([u8; 4], [u8; 4]) {
    let t = theme(dark);
    let mut shown = look(t, c.id, shown_state(bar, c), accent);
    if let Some(b) = motion.blend(c.id) {
        shown = look(t, c.id, b.from, accent).mix(shown, b.t);
    }
    (shown.fill, shown.icon)
}

/// Where a slider's parts are, in pixels: its track, the end of its filled part, its
/// thumb's centre and outer radius, and the radius of the thumb's accent centre.
pub(crate) struct SliderParts {
    pub(crate) track: RectF,
    pub(crate) x: f32,
    pub(crate) centre: PointF,
    pub(crate) outer: f32,
    pub(crate) inner: f32,
}

/// Paints a slider in theme `dark` at `scale` percent: the rail (ControlStrongFillColor
/// Default), the part up to `x` in `accent`, the thumb (ControlSolidFillColorDefault with
/// a 1-DIP edge) and its accent centre. The flyouts', the volume flyout's and the clip
/// window's timeline.
pub(crate) fn paint_slider(
    p: &mut Painter<'_>,
    s: &SliderParts,
    accent: [u8; 4],
    dark: bool,
    scale: u32,
) {
    let t = theme(dark);
    let track = s.track;
    let radius = (track.bottom - track.top) / 2.0;
    p.fill_round_rect(track, radius, t.slider_rail);
    p.fill_round_rect(
        RectF {
            right: s.x,
            ..track
        },
        radius,
        accent,
    );
    p.fill_ellipse(s.centre, s.outer, s.outer, t.thumb);
    let edge = (dip_to_px(1.0, scale) as f32).max(1.0);
    p.stroke_ellipse(
        s.centre,
        s.outer - edge / 2.0,
        s.outer - edge / 2.0,
        edge,
        t.divider_strong,
    );
    p.fill_ellipse(s.centre, s.inner, s.inner, accent);
}

/// The size label: text size, height and side padding, in DIPs.
const SIZE_TEXT_DIP: f32 = 12.0;
const SIZE_HEIGHT_DIP: f32 = 24.0;
const SIZE_PADDING_DIP: f32 = 8.0;

/// Where a small panel holding `text` goes ([`paint_passing_label`]): its left edge at `left`, its
/// top where `top_for` puts a label of the given height. The width is estimated from the
/// length, which fits digits and short words.
pub(crate) fn label_rect(text: &str, left: f32, top_for: impl Fn(f32) -> f32, scale: u32) -> RectF {
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let height = px(SIZE_HEIGHT_DIP);
    let width = (text.chars().count() as f32 * px(SIZE_TEXT_DIP) * 0.6
        + 2.0 * px(SIZE_PADDING_DIP))
    .round();
    let left = left.round();
    let top = top_for(height).round();
    RectF {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

/// How far a label's shadow reaches past its rectangle, in pixels: two rings, one pixel
/// down.
pub(crate) const LABEL_SHADOW_PX: i32 = 3;

/// The panel of a small label ([`paint_passing_label`]) in `r`, without its text: the label's tint,
/// its 1 px edge and its soft shadow, corners as a button's.
pub(crate) fn paint_label_panel(p: &mut Painter<'_>, r: RectF, dark: bool, scale: u32) {
    let t = theme(dark);
    let radius = dip_to_px(BUTTON_RADIUS_DIP, scale) as f32;
    let (fill, edge, shadow) = t.label;
    // Two rings, each as dark as four would be together.
    let [b, g, red, a] = shadow;
    if a > 0 {
        ring_shadow(p, r, radius, 2, 1.0, [b, g, red, a.saturating_mul(2)]);
    }
    p.fill_round_rect(r, radius, fill);
    p.stroke_round_rect(r.grow(-0.5), radius - 0.5, 1.0, edge);
}

/// A small label's text style at `scale`: 12 DIPs, regular, centred.
pub(crate) fn label_style(scale: u32) -> TextStyle {
    TextStyle {
        family: UI_FONT,
        size: dip_to_px(SIZE_TEXT_DIP, scale) as f32,
        weight: 400,
        align: TextAlign::Center,
    }
}

/// The text style of a keycap of size `k` at `scale`: semibold, centred.
pub(crate) fn keycap_style(k: &keycap::Cap, scale: u32) -> TextStyle {
    TextStyle {
        family: UI_FONT,
        size: dip_to_px(k.text, scale) as f32,
        weight: 600,
        align: TextAlign::Center,
    }
}

/// How wide a keycap of size `k` holding `key` is at `scale`, in pixels.
pub(crate) fn keycap_width(p: &mut Painter<'_>, key: &str, k: &keycap::Cap, scale: u32) -> f32 {
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    (p.text_width(key, &keycap_style(k, scale)).ceil() + 2.0 * px(k.pad)).max(px(k.min_width))
}

/// The small keycaps of `keys` ([`keycap::SMALL`]), right-aligned in the menu row `r` at
/// the row's right inset ([`menu::RIGHT`]): every menu's keys, the tray's as the editor's.
pub(crate) fn paint_keycaps<S: AsRef<str>>(
    p: &mut Painter<'_>,
    keys: &[S],
    r: RectF,
    dark: bool,
    scale: u32,
) {
    let k = keycap::SMALL;
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let widths: Vec<f32> = keys
        .iter()
        .map(|key| keycap_width(p, key.as_ref(), &k, scale))
        .collect();
    let total: f32 = widths.iter().sum::<f32>() + px(keycap::GAP) * (keys.len() as f32 - 1.0);
    let h = px(k.height);
    let top = ((r.top + r.bottom - h) / 2.0).round();
    let mut left = r.right - px(menu::RIGHT) - total;
    for (key, w) in keys.iter().zip(widths) {
        let cap = RectF {
            left,
            top,
            right: left + w,
            bottom: top + h,
        };
        paint_keycap(p, key.as_ref(), cap, &k, dark, scale);
        left += w + px(keycap::GAP);
    }
}

/// One keycap of size `k` holding `key` in `cap` ([`keycap_width`] wide, `k.height` high),
/// theme `dark`: a flat key with a lip, never a button (decision 8).
pub(crate) fn paint_keycap(
    p: &mut Painter<'_>,
    key: &str,
    cap: RectF,
    k: &keycap::Cap,
    dark: bool,
    scale: u32,
) {
    let c = match theme(dark).contrast {
        // A flat key in a contrast theme: Window with a WindowText edge and text.
        Some(hc) => keycap::Colours {
            fill: hc.window,
            lip: hc.window,
            edge: hc.text,
            text: hc.text,
        },
        None if dark => keycap::DARK,
        None => keycap::LIGHT,
    };
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let radius = px(k.radius);
    let line = px(1.0).max(1.0);
    let lip = px(k.lip).max(1.0);
    p.fill_round_rect(cap, radius, c.fill);
    // The lip: the cap's own shape, shown only along the inside of its bottom edge.
    let band = RectF {
        top: cap.bottom - lip,
        ..cap
    };
    p.clip(band, |p| p.fill_round_rect(cap, radius, c.lip));
    p.stroke_round_rect(cap.grow(-line / 2.0), radius - line / 2.0, line, c.edge);
    let face = RectF {
        bottom: cap.bottom - lip / 2.0,
        ..cap
    };
    p.text(key, face, &keycap_style(k, scale), c.text);
}

/// A small panel for text that changes from frame to frame (the size label, the lens's
/// "x, y"), laid out as [`Painter::text_passing`] does.
pub(crate) fn paint_passing_label(
    p: &mut Painter<'_>,
    text: &str,
    r: RectF,
    dark: bool,
    scale: u32,
) {
    let t = theme(dark);
    paint_label_panel(p, r, dark, scale);
    let style = label_style(scale);
    p.text_passing(text, r, &style, t.icon);
}

#[test]
#[allow(clippy::unwrap_used)]
fn accessibility_picker_uses_highlight_text_for_the_value_and_format() {
    use crate::contrast::{DESERT, NIGHT_SKY};
    use crate::{Backend, Renderer, color_picker_bar};
    use snip_geometry::{Monitor, MonitorId, Size};

    let m = Monitor {
        id: MonitorId(1),
        bounds: Rect {
            left: 0,
            top: 0,
            right: 600,
            bottom: 200,
        },
        hdr: false,
        scale_percent: 100,
    };
    let mut bar = color_picker_bar(&m, [30, 60, 90, 255], ColorFormat::Hex, false);
    for c in &mut bar.controls {
        if matches!(c.id, ControlId::HexValue | ControlId::ColorFormat) {
            c.state = ControlState::Hovered;
        }
    }
    let renderer = Renderer::new(Backend::Software).unwrap();
    let backdrop = Backdrop::new(0.0);
    let mut missing = Vec::new();
    for palette in [
        NIGHT_SKY,
        DESERT,
        // The installed Desert, Aquatic and Dusk highlight pairs.
        Contrast {
            highlight_text: [227, 245, 255, 255],
            ..DESERT
        },
        Contrast {
            highlight: [222, 191, 161, 255],
            highlight_text: [59, 45, 33, 255],
            ..NIGHT_SKY
        },
        Contrast {
            highlight: [240, 227, 142, 255],
            highlight_text: [80, 59, 38, 255],
            ..NIGHT_SKY
        },
    ] {
        let mut target = renderer.offscreen(Size { w: 600, h: 200 }).unwrap();
        let mut p = target.begin().unwrap();
        p.clear(palette.window);
        Painting {
            bar: &bar,
            t: &contrast_theme(palette),
            dark: false,
            accent: palette.highlight,
            focus: None,
            motion: &Motion::SETTLED,
            backdrop: &backdrop,
            under: None,
            with_panel: false,
            clusters_only: false,
            glyph_fade: None,
            mark_reach: None,
        }
        .paint(&mut p);
        p.finish().unwrap();
        let shown = target.read_back().unwrap();
        for c in bar
            .controls
            .iter()
            .filter(|c| c.state == ControlState::Hovered)
        {
            let r = c.rect;
            let left = if c.id == ControlId::HexValue { 36 } else { 12 };
            let ink = (r.top..r.bottom).any(|y| {
                (r.left + left..r.right - 28)
                    .any(|x| shown.pixel(x as u32, y as u32) == Some(palette.highlight_text))
            });
            if !ink {
                missing.push((c.id, palette.highlight));
            }
        }
    }
    assert!(missing.is_empty(), "Missing HighlightText on {missing:?}");
}
