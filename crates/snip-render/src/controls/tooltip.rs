//! Tooltips under the bars' buttons: Snipping Tool's string of each
//! control, shown after Windows' hover time, hidden on press, on leaving or on any key.
//! Hit-testing ignores them. And the hints beside the pointer. All of them are WinUI's own
//! ToolTip, one geometry and one painter: the text's measured width inside the padding.

use std::borrow::Cow;

use snip_geometry::{Point, Rect, RectF, dip_to_px};
use snip_win::WinError;

use super::paint::{Theme, shadow_layers, theme};
use super::{Bar, COPIED_TIP, Control, ControlId};
use crate::painter::{
    Backdrop, Painter, RunDivider, TextAlign, TextRun, TextStyle, Under, measure_width,
};
use crate::renderer::Renderer;

/// Segoe UI Variable at the Caption size's optical size.
const TOOLTIP_FONT: &str = "Segoe UI Variable Small";
/// Caption text size and a tooltip's distance from its control, in DIPs.
const TEXT_DIP: f32 = 12.0;
const BELOW_DIP: f32 = 6.0;

/// A tooltip: its text and panel, in physical pixels.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Tooltip {
    /// The text: the control's reference-sheet string, or a hint's.
    pub text: Cow<'static, str>,
    /// The panel.
    pub rect: Rect,
    /// The zones' breadcrumb's runs, `None` for plain text ([`Crumb`]).
    pub crumb: Option<Crumb>,
}

/// Where the runs of the zones' breadcrumb are in a hint's text (byte offsets): the picked
/// level, drawn bold in the primary text colour over a dimmer trail, and the size of what
/// the click takes, from `size_from` to the end, drawn semibold in the accent with tabular
/// digits behind a hairline. The one space before the size is not drawn: the hairline's
/// gap stands for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Crumb {
    /// The picked level's name, start and end.
    pub picked: (u16, u16),
    /// Where the size starts; the text's length for none.
    pub size_from: u16,
}

/// A run of a breadcrumb ([`Crumb`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Run {
    /// The levels around the picked one, the separators and "…".
    Trail,
    Picked,
    Size,
}

/// The hairline between a breadcrumb's trail and its size, and the room on each side of
/// it, in DIPs.
const CRUMB_LINE_DIP: f32 = 1.0;
const CRUMB_LINE_HIGH_DIP: f32 = 12.0;
const CRUMB_LINE_GAP_DIP: f32 = 8.0;
/// A dark breadcrumb's trail: white at 61 %, a step further back than
/// `TextFillColorSecondary` (78 %) so the bold picked name stands out at 12 DIP. Light's
/// secondary text is already at 61 %.
const CRUMB_TRAIL_DARK: [u8; 4] = [0xff, 0xff, 0xff, 0x9b];

/// The hint shown beside the pointer when a press outside a selection with a drawing on it
/// is held back. snip's own string: Snipping Tool has no
/// such hint.
pub const START_OVER_HINT: &str = "Right-click to start over";
/// The hint of a first right-click on a selection with a drawing on it, which starts nothing.
/// snip's own string.
pub const START_OVER_AGAIN_HINT: &str = "Right-click again to start over";

/// WinUI's `DefaultToolTipStyle` (microsoft-ui-xaml,
/// `controls/dev/CommonStyles/ToolTip_themeresources.xaml`), in DIPs: `ToolTipBorderPadding`
/// 9,6,9,8 inside a 1-DIP border (`ToolTipBorderThemeThickness`), one line of
/// `ToolTipContentThemeFontSize` 12 text 16 high, corners `ControlCornerRadius` 4.
const HINT_PAD_X_DIP: f32 = 9.0 + 1.0;
const HINT_PAD_TOP_DIP: f32 = 6.0 + 1.0;
const HINT_PAD_BOTTOM_DIP: f32 = 8.0 + 1.0;
const HINT_LINE_DIP: f32 = 16.0;
const HINT_RADIUS_DIP: f32 = 4.0;
/// `ToolTipBorderBrush`, `SurfaceStrokeColorFlyout`: #33000000 dark, #0F000000 light.
const HINT_STROKE_DARK: [u8; 4] = [0, 0, 0, 0x33];
const HINT_STROKE_LIGHT: [u8; 4] = [0, 0, 0, 0x0f];
/// Where a hint sits from the pointer's hot spot, in DIPs: its left edge 2 right of it, its top
/// below the arrow pointer the overlay shows there.
/// TODO(F8 observe): snip's own.
const HINT_RIGHT_DIP: f32 = 2.0;
const HINT_BELOW_DIP: f32 = 22.0;
/// The average advance of a Caption character, in DIPs, when the text could not be
/// measured: generous, so the text is never cut.
const HINT_CHAR_DIP: f32 = 6.6;

/// A hint saying `text` beside the pointer at `pointer`, in WinUI's ToolTip look: below
/// the pointer, its left edge just right of the hot spot; turned to the left or above it
/// where it would leave `bounds`, and kept inside them. `text_px` is the text's width in
/// pixels ([`hint_text_width`]); 0 when unknown, then it is estimated.
pub fn hint_beside(
    text: impl Into<Cow<'static, str>>,
    text_px: f32,
    pointer: Point,
    bounds: Rect,
    scale_percent: u32,
) -> Tooltip {
    let text = text.into();
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let (w, h) = if text_px > 0.0 {
        panel_size(text_px.ceil() as i32, scale_percent)
    } else {
        sized(&text, scale_percent)
    };
    let (right, below) = (px(HINT_RIGHT_DIP), px(HINT_BELOW_DIP));
    let x = if pointer.x + right + w <= bounds.right {
        pointer.x + right
    } else {
        pointer.x - right - w
    };
    let y = if pointer.y + below + h <= bounds.bottom {
        pointer.y + below
    } else {
        pointer.y - px(BELOW_DIP) - h
    };
    let x = x.clamp(bounds.left, (bounds.right - w).max(bounds.left));
    let y = y.clamp(bounds.top, (bounds.bottom - h).max(bounds.top));
    Tooltip {
        text,
        rect: Rect {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        },
        crumb: None,
    }
}

/// Places a panel of size `(width, height)` pinned to `anchor`'s top-left corner inside
/// `bounds` at `scale_percent`: uses the size label's rule
/// ([`crate::overlay::corner_label_top`]: `LABEL_GAP_DIP` above the corner, or inside it
/// when there is no room above) and clamps horizontally (and vertically if `anchor` lies
/// past `bounds`) so it stays on the monitor.
pub fn pin_rect_at_zone(
    anchor: Rect,
    width: i32,
    height: i32,
    bounds: Rect,
    scale_percent: u32,
) -> Rect {
    let x = anchor
        .left
        .clamp(bounds.left, (bounds.right - width).max(bounds.left));
    let y = crate::overlay::corner_label_top(anchor.top, height, bounds.top, scale_percent)
        .clamp(bounds.top, (bounds.bottom - height).max(bounds.top));
    Rect {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    }
}

/// A zones breadcrumb saying `text` (with runs `crumb`) pinned to `anchor`'s top-left corner
/// inside `bounds` at `scale_percent`, in WinUI's ToolTip look: sized like [`hint_beside`]
/// and placed with [`pin_rect_at_zone`] (the size label's rule, clamped to `bounds`).
pub fn hint_at_zone(
    text: impl Into<Cow<'static, str>>,
    text_px: f32,
    crumb: Option<Crumb>,
    anchor: Rect,
    bounds: Rect,
    scale_percent: u32,
) -> Tooltip {
    let text = text.into();
    let (w, h) = if text_px > 0.0 {
        panel_size(text_px.ceil() as i32, scale_percent)
    } else {
        sized(&text, scale_percent)
    };
    Tooltip {
        text,
        rect: pin_rect_at_zone(anchor, w, h, bounds, scale_percent),
        crumb,
    }
}

/// A tooltip's panel around text `text_px` pixels wide, at `scale_percent`: the text inside
/// WinUI's padding and border, one 16-DIP line high.
fn panel_size(text_px: i32, scale_percent: u32) -> (i32, i32) {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    (
        text_px + 2 * px(HINT_PAD_X_DIP),
        px(HINT_PAD_TOP_DIP + HINT_LINE_DIP + HINT_PAD_BOTTOM_DIP),
    )
}

/// The panel of a tooltip saying `text` at `scale_percent`, the text measured with
/// DirectWrite (estimated, generously, when it cannot be).
fn sized(text: &str, scale_percent: u32) -> (i32, i32) {
    let text_px = measure_width(text, &hint_text_style(scale_percent))
        .filter(|w| *w > 0.0)
        .map_or_else(
            || dip_to_px(text.chars().count() as f32 * HINT_CHAR_DIP, scale_percent),
            |w| w.ceil() as i32,
        );
    panel_size(text_px, scale_percent)
}

/// The hint's text style at `scale_percent`: Caption, Segoe UI Variable Small 12.
fn hint_text_style(scale_percent: u32) -> TextStyle {
    TextStyle {
        family: TOOLTIP_FONT,
        size: dip_to_px(TEXT_DIP, scale_percent) as f32,
        weight: 400,
        align: TextAlign::Center,
    }
}

/// The runs of breadcrumb `text` ([`Crumb`]): the trail before the picked level, the
/// picked level, the trail after it (without the space before the size) and the size. A
/// crumb that does not fit `text` (or does not fall on character boundaries) makes the
/// whole text one trail run.
fn runs(text: &str, crumb: Crumb) -> [(&str, Run); 4] {
    let plain = [
        (text, Run::Trail),
        ("", Run::Picked),
        ("", Run::Trail),
        ("", Run::Size),
    ];
    let (a, b) = (usize::from(crumb.picked.0), usize::from(crumb.picked.1));
    let c = usize::from(crumb.size_from);
    if !(a <= b && b <= c) {
        return plain;
    }
    match (text.get(..a), text.get(a..b), text.get(b..c), text.get(c..)) {
        (Some(before), Some(picked), Some(after), Some(size)) => [
            (before, Run::Trail),
            (picked, Run::Picked),
            (
                if size.is_empty() {
                    after
                } else {
                    after.trim_end()
                },
                Run::Trail,
            ),
            (size, Run::Size),
        ],
        _ => plain,
    }
}

/// A run's text style: [`hint_text_style`] from its start, bold for the picked level,
/// semibold for the size.
fn run_style(scale_percent: u32, run: Run) -> TextStyle {
    TextStyle {
        weight: match run {
            Run::Trail => 400,
            Run::Picked => 700,
            Run::Size => 600,
        },
        align: TextAlign::Start,
        ..hint_text_style(scale_percent)
    }
}

/// The advance of `run` of kind `kind` in `p`'s fonts at `scale_percent`, the size's digits
/// tabular.
#[cfg(test)]
fn run_advance(p: &mut Painter<'_>, run: &str, kind: Run, scale_percent: u32) -> f32 {
    let style = run_style(scale_percent, kind);
    if kind == Run::Size {
        p.text_advance_tabular(run, &style)
    } else {
        p.text_advance(run, &style)
    }
}

/// Height of the text box inside a tooltip panel at `scale_percent`, matching
/// `text.bottom - text.top` in [`paint_hint_body`] so [`hint_runs_width`] and painting share
/// the same cached DirectWrite layout.
fn hint_line_height(scale_percent: u32) -> f32 {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    (panel_size(0, scale_percent).1 - px(HINT_PAD_TOP_DIP) - px(HINT_PAD_BOTTOM_DIP)) as f32
}

/// The hairline and its gaps before a breadcrumb's size, in pixels at `scale_percent`.
fn crumb_line_room(scale_percent: u32) -> f32 {
    let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
    2.0 * px(CRUMB_LINE_GAP_DIP) + px(CRUMB_LINE_DIP).max(1.0)
}

/// The width in pixels of breadcrumb `text` with its runs `crumb` ([`Tooltip::crumb`]) at
/// `scale_percent`, measured with `renderer`'s fonts, for [`hint_beside`].
pub fn hint_runs_width(
    renderer: &Renderer,
    text: &str,
    crumb: Crumb,
    scale_percent: u32,
) -> Result<f32, WinError> {
    let parts = runs(text, crumb);
    let styled = parts.map(|(run, kind)| (run, run_style(scale_percent, kind), kind == Run::Size));
    let mut width = renderer.text_runs_advance(&styled, hint_line_height(scale_percent), true)?;
    if !parts[3].0.is_empty() {
        width += crumb_line_room(scale_percent);
    }
    Ok(width)
}

/// The width in pixels of a hint's `text` at `scale_percent`, measured with `renderer`'s
/// fonts, for [`hint_beside`].
pub fn hint_text_width(
    renderer: &Renderer,
    text: &str,
    scale_percent: u32,
) -> Result<f32, WinError> {
    renderer.text_width(text, &hint_text_style(scale_percent))
}

/// Paints the tooltip or hint `t` at `opacity` (0.0 to 1.0) in WinUI's ToolTip look: the
/// in-app acrylic over `under` (its tint, opaque, without), a 1-DIP
/// `SurfaceStrokeColorFlyout` border, 4-DIP corners, the flyout shadow, and the text in
/// `TextFillColorPrimary`, centred across. Its shadow and blurred backdrop are kept in
/// `backdrop` between frames.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_hint_with(
    p: &mut Painter<'_>,
    t: &Tooltip,
    dark: bool,
    accent: [u8; 4],
    scale_percent: u32,
    opacity: f32,
    backdrop: &Backdrop,
    under: Option<&Under<'_>>,
) {
    paint_hint_at(
        p,
        t,
        t.rect,
        dark,
        accent,
        scale_percent,
        opacity,
        backdrop,
        under,
    );
}

/// [`paint_hint_with`], painting `t`'s body, acrylic, and shadow at `rect` instead of
/// `t.rect` without cloning `t.text` (for gliding breadcrumbs whose surface is painted once
/// at the landing spot and moved by visual offset).
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_hint_at(
    p: &mut Painter<'_>,
    t: &Tooltip,
    rect: Rect,
    dark: bool,
    accent: [u8; 4],
    scale_percent: u32,
    opacity: f32,
    backdrop: &Backdrop,
    under: Option<&Under<'_>>,
) {
    paint_hint_in(
        p,
        t,
        rect,
        dark,
        accent,
        scale_percent,
        opacity,
        backdrop,
        under,
        false,
    );
}

/// [`paint_hint_at`], its digits in tabular figures when `tabular`.
#[allow(clippy::too_many_arguments)]
fn paint_hint_in(
    p: &mut Painter<'_>,
    t: &Tooltip,
    rect: Rect,
    dark: bool,
    accent: [u8; 4],
    scale_percent: u32,
    opacity: f32,
    backdrop: &Backdrop,
    under: Option<&Under<'_>>,
    tabular: bool,
) {
    if opacity <= 0.0 {
        return;
    }
    let paint = |p: &mut Painter<'_>| {
        paint_hint_body(
            p,
            t,
            rect,
            theme(dark),
            dark,
            accent,
            scale_percent,
            backdrop,
            under,
            tabular,
        );
    };
    if opacity >= 1.0 {
        paint(p);
    } else {
        let bounds = RectF::from(rect).grow(hint_shadow_reach_px(scale_percent) as f32);
        p.opacity_within(bounds, opacity, paint);
    }
}

/// Fixed horizontal acrylic strip width for zones breadcrumbs, in DIPs. One blurred
/// horizontal strip covers growing, shrinking, and right-edge-flipped wheel steps at the
/// same pointer row without rebuilding the Gaussian blur or evicting other panels' backdrops.
const CRUMB_STRIP_DIP: f32 = 520.0;

/// Backdrop area to cache for a zones breadcrumb at `panel`: a fixed-width horizontal strip
/// anchored to `panel.left` (or pinned to the monitor's right edge when near it) so wheel
/// steps of varying widths share one cached blurred surface and recycle one texture size.
fn crumb_backdrop_area(panel: Rect, under: &Under<'_>, scale_percent: u32) -> Rect {
    let size = under.image.size();
    let pic_left = under.origin.x;
    let pic_right = pic_left.saturating_add(i32::try_from(size.w).unwrap_or(i32::MAX));
    let pic_w = pic_right.saturating_sub(pic_left);
    let panel_w = panel.right.saturating_sub(panel.left);
    let strip_w = dip_to_px(CRUMB_STRIP_DIP, scale_percent)
        .max(panel_w)
        .min(pic_w);
    let left = if panel.left.saturating_add(strip_w) <= pic_right {
        panel.left.max(pic_left)
    } else {
        pic_right.saturating_sub(strip_w).max(pic_left)
    };
    Rect {
        left,
        top: panel.top,
        right: left.saturating_add(strip_w).min(pic_right),
        bottom: panel.bottom,
    }
}

/// Shadow reach of a hint/tooltip panel (`theme.shadow`: `dy = 8`, `sigma = 8` DIP ->
/// `3 * sigma + dy = 32` DIP, plus `1` px shadow bitmap pad and `1` px safety). Hints
/// never slide or show focus rings, so their painted pixels stay strictly within this reach.
pub(crate) fn hint_shadow_reach_px(scale_percent: u32) -> i32 {
    (32.0 * scale_percent as f32 / 100.0).ceil() as i32 + 2
}

/// Pre-warms the horizontal 3-slice soft-shadow template shared by all hints, breadcrumbs,
/// and tooltips at `scale_percent` and theme `dark` into `backdrop`. Call inside an empty
/// clip (as in [`crate::prepare_overlay_with`]) so nothing is drawn on the target.
pub fn prepare_hint(p: &mut Painter<'_>, scale_percent: u32, dark: bool, backdrop: &Backdrop) {
    let t = theme(dark);
    let radius = dip_to_px(HINT_RADIUS_DIP, scale_percent) as f32;
    let (_, h) = panel_size(0, scale_percent);
    // Wide enough to hit the horizontal 3-slice template (`2 * cap + 4`) at every scale.
    let w = dip_to_px(120.0, scale_percent).max(1) as f32;
    let r = RectF {
        left: 0.0,
        top: 0.0,
        right: w,
        bottom: h as f32,
    };
    p.soft_shadow(
        backdrop,
        r,
        radius,
        &shadow_layers(t.shadow, scale_percent),
        1.0,
    );
}

/// Inner body of [`paint_hint_in`] for a resolved `theme`.
#[allow(clippy::too_many_arguments)]
fn paint_hint_body(
    p: &mut Painter<'_>,
    t: &Tooltip,
    rect: Rect,
    theme: &Theme,
    dark: bool,
    accent: [u8; 4],
    scale_percent: u32,
    backdrop: &Backdrop,
    under: Option<&Under<'_>>,
    tabular: bool,
) {
    let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
    let r = RectF::from(rect);
    let radius = px(HINT_RADIUS_DIP);
    p.soft_shadow(
        backdrop,
        r,
        radius,
        &shadow_layers(theme.shadow, scale_percent),
        1.0,
    );
    let sigma = theme.acrylic.blur_dip * scale_percent as f32 / 100.0;
    let acrylic = under.is_some_and(|u| {
        let area = if t.crumb.is_some() {
            crumb_backdrop_area(rect, u, scale_percent)
        } else {
            rect
        };
        p.acrylic(u, r, radius, area, &theme.acrylic, sigma)
    });
    if !acrylic {
        p.fill_round_rect(r, radius, theme.solid);
    }
    let w = super::paint::edge_px(theme, scale_percent);
    let stroke = if theme.contrast.is_some() {
        theme.stroke
    } else if dark {
        HINT_STROKE_DARK
    } else {
        HINT_STROKE_LIGHT
    };
    p.stroke_round_rect(r.grow(-w / 2.0), radius - w / 2.0, w, stroke);
    // Centred across the whole panel, which is the padded box for a tooltip sized by
    // its text; a smaller panel (a key tip) keeps its letters centred.
    let text = RectF {
        left: r.left,
        top: r.top + px(HINT_PAD_TOP_DIP),
        right: r.right,
        bottom: r.bottom - px(HINT_PAD_BOTTOM_DIP),
    };
    let Some(crumb) = t.crumb else {
        let style = hint_text_style(scale_percent);
        if tabular {
            p.text_tabular(&t.text, text, &style, theme.icon);
        } else {
            p.text(&t.text, text, &style, theme.icon);
        }
        return;
    };
    // Run by run from the left, centred across as one line; a contrast theme keeps its
    // own text colour for all of them, the weights still telling them apart.
    let contrast = theme.contrast.is_some();
    let trail = match (contrast, dark) {
        (true, _) => theme.icon,
        (false, true) => CRUMB_TRAIL_DARK,
        (false, false) => theme.icon_secondary,
    };
    let size_colour = if contrast {
        theme.icon
    } else {
        crate::contrast::accent(accent)
    };
    let parts = runs(&t.text, crumb).map(|(run, kind)| {
        let bgra = match kind {
            Run::Trail => trail,
            Run::Picked => theme.icon,
            Run::Size => size_colour,
        };
        TextRun {
            text: run,
            style: run_style(scale_percent, kind),
            bgra,
            tabular: kind == Run::Size,
        }
    });
    let divider = RunDivider {
        before: 3,
        room: crumb_line_room(scale_percent),
        gap: px(CRUMB_LINE_GAP_DIP),
        width: px(CRUMB_LINE_DIP).max(1.0),
        height: px(CRUMB_LINE_HIGH_DIP),
        bgra: theme.divider_strong,
    };
    p.text_runs(parts, text, Some(divider));
}

/// The tooltip of `hovered` on `bar`, centred 6 DIPs below it (above it when it does not
/// fit below), kept inside `bounds`, as wide as its measured text and WinUI's padding.
/// `None` for a control without text.
pub fn tooltip_for(bar: &Bar, hovered: ControlId, bounds: Rect) -> Option<Tooltip> {
    let c = bar.controls.iter().find(|c| c.id == hovered)?;
    tooltip_below(c, bar.scale_percent, bounds)
}

/// The tooltip of control `c` at `scale` percent, placed as [`tooltip_for`] places a bar
/// button's. `None` when it has no text.
pub(crate) fn tooltip_below(c: &Control, scale: u32, bounds: Rect) -> Option<Tooltip> {
    let text = if c.copied { COPIED_TIP } else { c.tooltip };
    if text.is_empty() {
        return None;
    }
    let (w, h) = sized(text, scale);
    let gap = dip_to_px(BELOW_DIP, scale);
    let x = (c.rect.left + c.rect.right) / 2 - w / 2;
    let below = c.rect.bottom + gap;
    let y = if below + h <= bounds.bottom {
        below
    } else {
        c.rect.top - gap - h
    };
    let x = x.clamp(bounds.left, (bounds.right - w).max(bounds.left));
    let y = y.clamp(bounds.top, (bounds.bottom - h).max(bounds.top));
    Some(Tooltip {
        text: Cow::Borrowed(text),
        rect: Rect {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        },
        crumb: None,
    })
}

/// A tooltip saying `text`, sized as a button's ([`tooltip_for`]), centred across at `x`,
/// its bottom 6 DIP above `top` (below `bottom` when it does not fit above), kept inside
/// `bounds`: the clip window's time over its timeline. It is as wide as the widest text of
/// the same form (every digit a 0), so a time that changes under the pointer keeps its
/// panel still.
pub fn tooltip_above(
    text: impl Into<Cow<'static, str>>,
    x: i32,
    (top, bottom): (i32, i32),
    scale_percent: u32,
    bounds: Rect,
) -> Tooltip {
    let text = text.into();
    let widest: String = text
        .chars()
        .map(|c| if c.is_ascii_digit() { '0' } else { c })
        .collect();
    let (w, h) = sized(&widest, scale_percent);
    let gap = dip_to_px(BELOW_DIP, scale_percent);
    let above = top - gap - h;
    let y = if above >= bounds.top {
        above
    } else {
        bottom + gap
    };
    let x = (x - w / 2).clamp(bounds.left, (bounds.right - w).max(bounds.left));
    let y = y.clamp(bounds.top, (bounds.bottom - h).max(bounds.top));
    Tooltip {
        text,
        rect: Rect {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        },
        crumb: None,
    }
}

/// Paints `t` at `opacity` (0.0 to 1.0) in WinUI's ToolTip look ([`paint_hint_with`],
/// opaque). Its shadow is made again each time: windows that paint tooltips often use
/// [`paint_tooltip_with`].
pub fn paint_tooltip(
    p: &mut Painter<'_>,
    t: &Tooltip,
    dark: bool,
    scale_percent: u32,
    opacity: f32,
) {
    paint_tooltip_with(p, t, dark, scale_percent, opacity, &Backdrop::new(0.0));
}

/// [`paint_tooltip`], its shadow kept in `backdrop` (the window's) between frames.
pub fn paint_tooltip_with(
    p: &mut Painter<'_>,
    t: &Tooltip,
    dark: bool,
    scale_percent: u32,
    opacity: f32,
    backdrop: &Backdrop,
) {
    paint_hint_with(p, t, dark, [0; 4], scale_percent, opacity, backdrop, None);
}

/// [`paint_tooltip_with`] for a chip that shows a number that changes (the editor's zoom
/// percentage): its digits in tabular figures, all as wide as the "0"s it was sized with
/// ([`tooltip_above`]), so they do not shift sideways from one step to the next.
pub fn paint_tooltip_tabular(
    p: &mut Painter<'_>,
    t: &Tooltip,
    dark: bool,
    scale_percent: u32,
    opacity: f32,
    backdrop: &Backdrop,
) {
    paint_hint_in(
        p,
        t,
        t.rect,
        dark,
        [0; 4],
        scale_percent,
        opacity,
        backdrop,
        None,
        true,
    );
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use snip_geometry::Size;
    use windows::core::Interface;

    use super::*;
    use crate::contrast::NIGHT_SKY;
    use crate::controls::paint::contrast_theme;
    use crate::renderer::Backend;

    /// The breadcrumb's four runs: the trail around the picked level, the picked level,
    /// and the size, the space before the size left to the hairline's gap.
    #[test]
    fn a_breadcrumb_splits_into_trail_picked_trail_and_size() {
        let text = "Window \u{203a} Panel \u{203a} Image 350 \u{d7} 350";
        let picked_from = text.find("Panel").unwrap();
        let crumb = Crumb {
            picked: (picked_from as u16, (picked_from + "Panel".len()) as u16),
            size_from: text.find("350").unwrap() as u16,
        };
        assert_eq!(
            runs(text, crumb),
            [
                ("Window \u{203a} ", Run::Trail),
                ("Panel", Run::Picked),
                (" \u{203a} Image", Run::Trail),
                ("350 \u{d7} 350", Run::Size),
            ]
        );
        // A crumb that does not fit the text leaves it one plain run.
        let broken = Crumb {
            picked: (5, 2),
            size_from: 3,
        };
        assert_eq!(runs(text, broken)[0], (text, Run::Trail));
    }

    /// Verifies that direct DirectWrite measuring and [`Painter::text_runs`] produce exact
    /// float widths and bit-for-bit identical pixels to d0dd3ea's per-run `run_advance` +
    /// hairline + `text`/`text_tabular` drawing across light, dark, contrast, scales and
    /// plain hints.
    #[test]
    fn hint_runs_width_and_paint_match_reference_pixels() {
        let r = Renderer::new(Backend::Software).unwrap();
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 640,
            bottom: 120,
        };
        let accent = [0xd4, 0x78, 0x00, 0xff];
        let mk = |text: &'static str, pick: &str, sz: &str| {
            let p = text.find(pick).unwrap() as u16;
            let s = text.rfind(sz).unwrap() as u16;
            Crumb {
                picked: (p, p + pick.len() as u16),
                size_from: s,
            }
        };
        let t_mid = "Window \u{203a} Panel \u{203a} Image 350 \u{d7} 350";
        let t_start = "Microsoft Edge \u{203a} Page \u{203a} Section 1920 \u{d7} 1080";
        let t_long = "Google Chrome \u{203a} \u{2026} \u{203a} Section \u{203a} List \u{203a} Item \u{203a} \u{2026} \u{203a} Image 800 \u{d7} 500";
        let t_end = "Window \u{203a} Panel \u{203a} Image 120 \u{d7} 110";
        let cases = [
            (
                t_mid,
                Some(mk(t_mid, "Panel", "350 \u{d7}")),
                100,
                true,
                false,
            ),
            (
                t_start,
                Some(mk(t_start, "Microsoft Edge", "1920")),
                125,
                false,
                false,
            ),
            (t_long, Some(mk(t_long, "List", "800")), 150, true, false),
            (t_end, Some(mk(t_end, "Image", "120")), 100, false, false),
            (
                t_mid,
                Some(mk(t_mid, "Panel", "350 \u{d7}")),
                125,
                true,
                true,
            ),
            (
                "Scroll to pick a larger or smaller part",
                None,
                100,
                true,
                false,
            ),
            ("Copied", None, 125, false, false),
        ];
        let contrast_th = contrast_theme(NIGHT_SKY);
        let mut target = r.offscreen(Size { w: 640, h: 120 }).unwrap();
        for (i, &(text, crumb, scale, dark, is_contrast)) in cases.iter().enumerate() {
            let w = match crumb {
                Some(c) => hint_runs_width(&r, text, c, scale).unwrap(),
                None => hint_text_width(&r, text, scale).unwrap(),
            };
            let ref_w: f32 = {
                let mut p = target.begin().unwrap();
                let val = match crumb {
                    Some(c) => {
                        let parts = runs(text, c);
                        let mut sum: f32 = parts
                            .iter()
                            .map(|&(run, kind)| run_advance(&mut p, run, kind, scale))
                            .sum();
                        if !parts[3].0.is_empty() {
                            sum += crumb_line_room(scale);
                        }
                        sum
                    }
                    None => p.text_width(text, &hint_text_style(scale)),
                };
                p.finish().unwrap();
                val
            };
            assert_eq!(w.to_bits(), ref_w.to_bits(), "width mismatch in case {i}");

            let mut tip = hint_beside(
                Cow::Borrowed(text),
                w,
                Point { x: 20, y: 20 },
                bounds,
                scale,
            );
            tip.crumb = crumb;

            // Actual render.
            let backdrop = Backdrop::new(0.0);
            let mut p = target.begin().unwrap();
            p.clear([0, 0, 0, 0]);
            if is_contrast {
                paint_hint_body(
                    &mut p,
                    &tip,
                    tip.rect,
                    &contrast_th,
                    dark,
                    accent,
                    scale,
                    &backdrop,
                    None,
                    false,
                );
            } else {
                paint_hint_with(&mut p, &tip, dark, accent, scale, 1.0, &backdrop, None);
            }
            p.finish().unwrap();
            let actual = target.read_back().unwrap();

            // Reference render (d0dd3ea's per-run drawing over the identical panel).
            let th = if is_contrast {
                &contrast_th
            } else {
                theme(dark)
            };
            let backdrop_ref = Backdrop::new(0.0);
            let mut p = target.begin().unwrap();
            p.clear([0, 0, 0, 0]);
            let empty_tip = Tooltip {
                text: Cow::Borrowed(""),
                rect: tip.rect,
                crumb: None,
            };
            paint_hint_body(
                &mut p,
                &empty_tip,
                empty_tip.rect,
                th,
                dark,
                accent,
                scale,
                &backdrop_ref,
                None,
                false,
            );
            let px = |dip: f32| dip_to_px(dip, scale) as f32;
            let tr = RectF::from(tip.rect);
            let text_box = RectF {
                left: tr.left,
                top: tr.top + px(HINT_PAD_TOP_DIP),
                right: tr.right,
                bottom: tr.bottom - px(HINT_PAD_BOTTOM_DIP),
            };
            if let Some(c) = crumb {
                let contrast = th.contrast.is_some();
                let trail = match (contrast, dark) {
                    (true, _) => th.icon,
                    (false, true) => CRUMB_TRAIL_DARK,
                    (false, false) => th.icon_secondary,
                };
                let size_colour = if contrast {
                    th.icon
                } else {
                    crate::contrast::accent(accent)
                };
                let parts = runs(&tip.text, c)
                    .map(|(run, kind)| (run, kind, run_advance(&mut p, run, kind, scale)));
                let room = if parts[3].0.is_empty() {
                    0.0
                } else {
                    crumb_line_room(scale)
                };
                let total: f32 = parts.iter().map(|(_, _, rw)| rw).sum::<f32>() + room;
                let mut x = ((text_box.left + text_box.right - total) / 2.0).round();
                for &(run, kind, rw) in &parts {
                    if run.is_empty() {
                        continue;
                    }
                    if kind == Run::Size {
                        let gap = px(CRUMB_LINE_GAP_DIP);
                        let line_w = px(CRUMB_LINE_DIP).max(1.0);
                        let high = px(CRUMB_LINE_HIGH_DIP);
                        let mid = ((text_box.top + text_box.bottom) / 2.0).round();
                        let top = (mid - high / 2.0).round();
                        p.fill_rect(
                            RectF {
                                left: x + gap,
                                top,
                                right: x + gap + line_w,
                                bottom: top + high,
                            },
                            th.divider_strong,
                        );
                        x += room;
                    }
                    let style = run_style(scale, kind);
                    let rr = RectF {
                        left: x,
                        right: x + rw + px(1.0),
                        ..text_box
                    };
                    match kind {
                        Run::Trail => p.text(run, rr, &style, trail),
                        Run::Picked => p.text(run, rr, &style, th.icon),
                        Run::Size => p.text_tabular(run, rr, &style, size_colour),
                    }
                    x += rw;
                }
            } else {
                p.text(&tip.text, text_box, &hint_text_style(scale), th.icon);
            }
            p.finish().unwrap();
            let expected = target.read_back().unwrap();
            assert_eq!(actual.bgra, expected.bgra, "pixel mismatch in case {i}");
        }
    }

    /// Measuring a 4-run breadcrumb (including its tabular size run) and painting it reuse
    /// the exact same passing-cache layouts without touching steady `layouts`.
    #[test]
    fn hint_runs_reuse_measured_layouts_in_passing_cache() {
        let r = Renderer::new(Backend::Software).unwrap();
        let mut target = r.offscreen(Size { w: 480, h: 100 }).unwrap();
        let steady_w = r.text_width("Copy", &hint_text_style(100)).unwrap();
        assert!(steady_w > 0.0);
        assert_eq!(r.cached_layout_counts(), (1, 0));

        let text = "Window \u{203a} Panel \u{203a} Image 350 \u{d7} 350";
        let p = text.find("Panel").unwrap() as u16;
        let crumb = Crumb {
            picked: (p, p + "Panel".len() as u16),
            size_from: text.find("350").unwrap() as u16,
        };
        let w = hint_runs_width(&r, text, crumb, 100).unwrap();
        assert_eq!(
            r.cached_layout_counts(),
            (1, 4),
            "4 runs (including tabular size) cached in passing, steady layouts untouched"
        );
        let measured_ptrs: Vec<usize> = r
            .passing_layout_ptrs()
            .into_iter()
            .map(|l| l.as_raw() as usize)
            .collect();

        let bounds = Rect {
            left: 0,
            top: 0,
            right: 480,
            bottom: 100,
        };
        let mut tip = hint_beside(Cow::Borrowed(text), w, Point { x: 10, y: 10 }, bounds, 100);
        tip.crumb = Some(crumb);
        let backdrop = Backdrop::new(0.0);
        let mut p = target.begin().unwrap();
        paint_hint_with(
            &mut p,
            &tip,
            true,
            [0xd4, 0x78, 0x00, 0xff],
            100,
            1.0,
            &backdrop,
            None,
        );
        p.finish().unwrap();

        assert_eq!(
            r.cached_layout_counts(),
            (1, 4),
            "painting creates no extra layouts"
        );
        let painted_ptrs: Vec<usize> = r
            .passing_layout_ptrs()
            .into_iter()
            .map(|l| l.as_raw() as usize)
            .collect();
        assert_eq!(
            painted_ptrs, measured_ptrs,
            "paint reused the exact 4 layouts created during measurement"
        );
    }

    /// Headless WARP micro-bench of hint measurement and painting (release only):
    /// `cargo test --release -p snip-render --lib -- controls::tooltip::tests::tooltip_bench_hint_runs --ignored --nocapture`
    #[test]
    #[ignore = "micro-bench: run in release with --ignored"]
    fn tooltip_bench_hint_runs() {
        use std::time::Instant;

        let r = Renderer::new(Backend::Software).unwrap();
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 640,
            bottom: 120,
        };
        let (scale, accent, ptr, rounds) = (
            125u32,
            [0xd4, 0x78, 0x00, 0xff],
            Point { x: 20, y: 20 },
            21usize,
        );
        let crumbs: Vec<(String, Crumb)> = (0..32)
            .map(|i| {
                let s = format!(
                    "Microsoft Edge \u{203a} \u{2026} \u{203a} Section \u{203a} List \u{203a} Item \u{203a} \u{2026} \u{203a} Image {} \u{d7} {}",
                    800 + i * 7,
                    500 + i * 5
                );
                let p = s.find("List").unwrap() as u16;
                let sz = s.rfind("Image ").unwrap() as u16 + 6;
                (s, Crumb { picked: (p, p + 4), size_from: sz })
            })
            .collect();
        let plain: Vec<String> = (0..80)
            .map(|i| format!("Copied {i}x{} to clipboard", 100 + i))
            .collect();
        let mut target = r.offscreen(Size { w: 640, h: 120 }).unwrap();
        let backdrop = Backdrop::new(0.0);
        fn bench(rounds: usize, label: &str, reps: usize, mut f: impl FnMut()) {
            let mut v = Vec::with_capacity(rounds);
            for _ in 0..rounds {
                let t = Instant::now();
                f();
                v.push(t.elapsed().as_nanos() as f64 / reps as f64);
            }
            v.sort_by(f64::total_cmp);
            eprintln!(
                "tooltip, {label}: median {:.2} us (p10 {:.2}, p90 {:.2})",
                v[rounds / 2] / 1000.0,
                v[rounds / 10] / 1000.0,
                v[rounds - 1 - rounds / 10] / 1000.0
            );
        }
        bench(rounds, "hint_runs_width (cold)", crumbs.len(), || {
            for (text, crumb) in &crumbs {
                std::hint::black_box(hint_runs_width(&r, text, *crumb, scale).unwrap());
            }
        });
        let (warm_text, warm_crumb) = &crumbs[0];
        let warm_w = hint_runs_width(&r, warm_text, *warm_crumb, scale).unwrap();
        bench(rounds, "hint_runs_width (warm)", 500, || {
            for _ in 0..500 {
                std::hint::black_box(hint_runs_width(&r, warm_text, *warm_crumb, scale).unwrap());
            }
        });
        bench(
            rounds,
            "hint_text_width (cold, >LAYOUTS)",
            plain.len(),
            || {
                for text in &plain {
                    std::hint::black_box(hint_text_width(&r, text, scale).unwrap());
                }
            },
        );
        bench(
            rounds,
            "measure + paint frame 1 (cold)",
            crumbs.len(),
            || {
                for (text, crumb) in &crumbs {
                    let w = hint_runs_width(&r, text, *crumb, scale).unwrap();
                    let mut tip = hint_beside(Cow::Owned(text.clone()), w, ptr, bounds, scale);
                    tip.crumb = Some(*crumb);
                    let mut p = target.begin().unwrap();
                    paint_hint_with(&mut p, &tip, true, accent, scale, 1.0, &backdrop, None);
                    p.finish().unwrap();
                }
            },
        );
        let mut warm_tip = hint_beside(Cow::Owned(warm_text.clone()), warm_w, ptr, bounds, scale);
        warm_tip.crumb = Some(*warm_crumb);
        {
            let mut p = target.begin().unwrap();
            paint_hint_with(&mut p, &warm_tip, true, accent, scale, 1.0, &backdrop, None);
            p.finish().unwrap();
        }
        bench(rounds, "paint_hint_with (warm repaint)", 32, || {
            for _ in 0..32 {
                let mut p = target.begin().unwrap();
                paint_hint_with(&mut p, &warm_tip, true, accent, scale, 1.0, &backdrop, None);
                p.finish().unwrap();
            }
        });
    }

    /// Clipping a hint (opaque or fading) to `hint_shadow_reach_px` must match an unclipped
    /// full-canvas render bit-for-bit across scales.
    #[test]
    fn hint_shadow_reach_covers_all_hint_pixels_bit_for_bit() {
        let r = Renderer::new(Backend::Software).unwrap();
        let canvas = Size { w: 720, h: 260 };
        let mut t_full = r.offscreen(canvas).unwrap();
        let mut t_clipped = r.offscreen(canvas).unwrap();
        let accent = [0xd4, 0x78, 0x00, 0xff];
        let text = "Edge \u{203a} Panel \u{203a} Button 320 \u{d7} 48";
        let pick = text.find("Button").unwrap() as u16;
        let size_from = text.rfind("320").unwrap() as u16;
        let crumb = Crumb {
            picked: (pick, pick + "Button".len() as u16),
            size_from,
        };
        let bounds = Rect {
            left: 0,
            top: 0,
            right: canvas.w as i32,
            bottom: canvas.h as i32,
        };

        for scale in [100u32, 125, 150, 200] {
            let w = hint_runs_width(&r, text, crumb, scale).unwrap();
            let mut tip = hint_beside(
                Cow::Borrowed(text),
                w,
                Point { x: 100, y: 80 },
                bounds,
                scale,
            );
            tip.crumb = Some(crumb);
            let reach = hint_shadow_reach_px(scale);
            let clip_rect = RectF::from(Rect {
                left: tip.rect.left - reach,
                top: tip.rect.top - reach,
                right: tip.rect.right + reach,
                bottom: tip.rect.bottom + reach,
            });
            let backdrop = Backdrop::new(0.0);
            for opacity in [1.0f32, 0.5] {
                let mut p = t_full.begin().unwrap();
                p.clear([0, 0, 0, 0]);
                paint_hint_with(&mut p, &tip, true, accent, scale, opacity, &backdrop, None);
                p.finish().unwrap();
                let full = t_full.read_back().unwrap();

                let mut p = t_clipped.begin().unwrap();
                p.clear([0, 0, 0, 0]);
                p.clip(clip_rect, |p| {
                    paint_hint_with(p, &tip, true, accent, scale, opacity, &backdrop, None);
                });
                p.finish().unwrap();
                let clipped = t_clipped.read_back().unwrap();

                assert_eq!(
                    full.bgra, clipped.bgra,
                    "hint_shadow_reach_px clipped a visible pixel at scale={scale}% opacity={opacity}"
                );
            }
        }
    }

    /// Breadcrumb acrylic strip caching must match exact panel-rect acrylic across scales,
    /// themes, hole positions, and right-edge flips, while building only one backdrop across
    /// wheel steps and never evicting the capture bar.
    #[test]
    #[cfg(feature = "test-support")]
    fn crumb_acrylic_strip_matches_exact_rect_and_reuses_across_steps() {
        use snip_geometry::{Bitmap, PointF};

        use crate::backdrop::dim_for_theme;

        let r = Renderer::new(Backend::Software).unwrap();
        // 576 rows hold every panel: the lowest bottom is 290 + 33 + 48 = 371 px at 150 %,
        // plus at most 50 px of shadow, so nothing reaches the bottom edge or flips above.
        let (w_img, h_img) = (1920u32, 576u32);
        let mut bmp = Bitmap::new(Size { w: w_img, h: h_img });
        for (i, px) in bmp.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % w_img, i as u32 / w_img);
            *px = [
                ((x.wrapping_mul(3) ^ y) & 0xff) as u8,
                ((y.wrapping_mul(5) ^ x) & 0xff) as u8,
                (((x + y).wrapping_mul(7)) & 0xff) as u8,
                0xff,
            ];
        }
        let img = r.image(&bmp).unwrap();
        let bounds = Rect {
            left: 0,
            top: 0,
            right: w_img as i32,
            bottom: h_img as i32,
        };
        let accent = [0xd4, 0x78, 0x00, 0xff];
        let mut t_strip = r.offscreen(Size { w: w_img, h: h_img }).unwrap();
        let mut t_exact = r.offscreen(Size { w: w_img, h: h_img }).unwrap();

        let mk = |text: &'static str, pick: &str, sz: &str| {
            let p = text.find(pick).unwrap() as u16;
            let s = text.rfind(sz).unwrap() as u16;
            (
                text,
                Crumb {
                    picked: (p, p + pick.len() as u16),
                    size_from: s,
                },
            )
        };
        let steps = [
            mk("Edge \u{203a} Button 92 \u{d7} 32", "Button", "92"),
            mk(
                "Edge \u{203a} \u{2026} \u{203a} List \u{203a} Item \u{203a} Button 340 \u{d7} 64",
                "Item",
                "340",
            ),
            mk(
                "Microsoft Edge \u{203a} Page \u{203a} Section \u{203a} List \u{203a} \u{2026} \u{203a} Button 1280 \u{d7} 760",
                "Section",
                "1280",
            ),
        ];
        let poly = |h: Rect| {
            let f = RectF::from(h);
            [
                PointF {
                    x: f.left,
                    y: f.top,
                },
                PointF {
                    x: f.right,
                    y: f.top,
                },
                PointF {
                    x: f.right,
                    y: f.bottom,
                },
                PointF {
                    x: f.left,
                    y: f.bottom,
                },
            ]
        };

        for scale in [100u32, 125, 150] {
            for dark in [true, false] {
                let dim = dim_for_theme(dark);
                for ptr in [Point { x: 400, y: 290 }, Point { x: 1700, y: 290 }] {
                    let b_strip = Backdrop::new(dim);
                    // Pre-cache a capture bar backdrop and ensure wheel steps never evict it.
                    let bar_rect = Rect {
                        left: 760,
                        top: 12,
                        right: 1160,
                        bottom: 60,
                    };
                    let bar_theme = theme(dark);
                    let bar_sigma = bar_theme.acrylic.blur_dip * scale as f32 / 100.0;
                    {
                        let mut p = t_strip.begin().unwrap();
                        let u = Under {
                            image: &img,
                            origin: Point { x: 0, y: 0 },
                            backdrop: &b_strip,
                            dim,
                            hole: &[],
                        };
                        assert!(p.acrylic(
                            &u,
                            RectF::from(bar_rect),
                            8.0,
                            bar_rect,
                            &bar_theme.acrylic,
                            bar_sigma,
                        ));
                        p.finish().unwrap();
                    }
                    assert_eq!(b_strip.made(), 1);

                    let holes = [
                        // Outside hole (dimmed only)
                        poly(Rect {
                            left: 10,
                            top: 10,
                            right: 80,
                            bottom: 80,
                        }),
                        // Straddling hole (both plain and dimmed)
                        poly(Rect {
                            left: ptr.x - 100,
                            top: ptr.y,
                            right: ptr.x + 120,
                            bottom: ptr.y + 42,
                        }),
                        // Wholly inside hole (plain only)
                        poly(Rect {
                            left: 0,
                            top: 0,
                            right: w_img as i32,
                            bottom: h_img as i32,
                        }),
                    ];

                    for (i, &(text, crumb)) in steps.iter().enumerate() {
                        let w = hint_runs_width(&r, text, crumb, scale).unwrap();
                        let mut tip = hint_beside(Cow::Borrowed(text), w, ptr, bounds, scale);
                        tip.crumb = Some(crumb);

                        // Strip-cached render (with crumb set).
                        let mut p = t_strip.begin().unwrap();
                        p.clear([0, 0, 0, 0]);
                        let u_strip = Under {
                            image: &img,
                            origin: Point { x: 0, y: 0 },
                            backdrop: &b_strip,
                            dim,
                            hole: &holes[i],
                        };
                        paint_hint_with(
                            &mut p,
                            &tip,
                            dark,
                            accent,
                            scale,
                            1.0,
                            &b_strip,
                            Some(&u_strip),
                        );
                        p.finish().unwrap();
                        let actual = t_strip.read_back().unwrap();

                        // Exact-rect reference render (using `p.acrylic` with `area = tip.rect` directly).
                        let b_exact = Backdrop::new(dim);
                        let mut p = t_exact.begin().unwrap();
                        p.clear([0, 0, 0, 0]);
                        let u_exact = Under {
                            image: &img,
                            origin: Point { x: 0, y: 0 },
                            backdrop: &b_exact,
                            dim,
                            hole: &holes[i],
                        };
                        // Pre-populate exact `tip.rect` surface so `p.acrylic` uses exact rect,
                        // then paint via a fresh `Backdrop` with `crumb_backdrop_area` bypassed:
                        let exact_sigma = bar_theme.acrylic.blur_dip * scale as f32 / 100.0;
                        let exact_radius = dip_to_px(HINT_RADIUS_DIP, scale) as f32;
                        assert!(p.acrylic(
                            &u_exact,
                            RectF::from(tip.rect),
                            exact_radius,
                            tip.rect,
                            &bar_theme.acrylic,
                            exact_sigma,
                        ));
                        p.clear([0, 0, 0, 0]);
                        // Because `b_exact` already holds exact `tip.rect`, containment hit reuses it!
                        paint_hint_with(
                            &mut p,
                            &tip,
                            dark,
                            accent,
                            scale,
                            1.0,
                            &b_exact,
                            Some(&u_exact),
                        );
                        p.finish().unwrap();
                        let expected = t_exact.read_back().unwrap();

                        let max_diff = actual
                            .bgra
                            .iter()
                            .zip(&expected.bgra)
                            .map(|(&a, &e)| a.abs_diff(e))
                            .max()
                            .unwrap_or(0);
                        // Direct2D's `CLSID_D2D1GaussianBlur` (`OPTIMIZATION_BALANCED`) chooses
                        // an internal downscale grid based on the requested `from` rect, causing
                        // <= 1 LSB (<= 2 LSB after light-theme saturation + luminosity blend on
                        // high-frequency noise) rounding variation between rects of different widths.
                        assert!(
                            max_diff <= 2,
                            "strip acrylic max_diff={max_diff} > 2 at scale={scale}% dark={dark} ptr={ptr:?} step={i} tip={:?}",
                            tip.rect
                        );
                    }
                    // Capture bar (1) + single breadcrumb strip (1) at normal positions;
                    // a wide right-edge flip that spans >520 DIP left+right of the pointer
                    // builds at most one extra strip, and wheeling back reuses both.
                    let max_made = if ptr.x == 400 { 2 } else { 3 };
                    assert!(
                        b_strip.made() <= max_made,
                        "expected <= {max_made} backdrops (1 bar + crumb strip) at scale={scale}% dark={dark} ptr={ptr:?}, got {}",
                        b_strip.made()
                    );
                    let after_up = b_strip.made();
                    // Wheeling back down steps 1 -> 0 must build 0 new backdrops.
                    for i in [1usize, 0] {
                        let (text, crumb) = steps[i];
                        let w = hint_runs_width(&r, text, crumb, scale).unwrap();
                        let mut tip = hint_beside(Cow::Borrowed(text), w, ptr, bounds, scale);
                        tip.crumb = Some(crumb);
                        let mut p = t_strip.begin().unwrap();
                        let u_strip = Under {
                            image: &img,
                            origin: Point { x: 0, y: 0 },
                            backdrop: &b_strip,
                            dim,
                            hole: &holes[i],
                        };
                        paint_hint_with(
                            &mut p,
                            &tip,
                            dark,
                            accent,
                            scale,
                            1.0,
                            &b_strip,
                            Some(&u_strip),
                        );
                        p.finish().unwrap();
                    }
                    assert_eq!(
                        b_strip.made(),
                        after_up,
                        "wheeling back down must hit cache"
                    );
                    // Re-painting the capture bar must still hit its cached surface (never evicted).
                    {
                        let mut p = t_strip.begin().unwrap();
                        let u = Under {
                            image: &img,
                            origin: Point { x: 0, y: 0 },
                            backdrop: &b_strip,
                            dim,
                            hole: &[],
                        };
                        assert!(p.acrylic(
                            &u,
                            RectF::from(bar_rect),
                            8.0,
                            bar_rect,
                            &bar_theme.acrylic,
                            bar_sigma,
                        ));
                        p.finish().unwrap();
                    }
                    assert_eq!(
                        b_strip.made(),
                        after_up,
                        "capture bar backdrop must stay cached"
                    );
                }
            }
        }
    }

    #[test]
    #[cfg(feature = "test-support")]
    fn prepare_overlay_warms_hint_shadow_so_first_breadcrumb_builds_zero_shadows() {
        use snip_geometry::{Bitmap, Layout, Mode, Monitor, MonitorId, Selection};

        use crate::controls::capture_bar;
        use crate::controls::motion::Motion;
        use crate::overlay::{MarkupView, OverlayView, prepare_overlay};

        let r = Renderer::new(Backend::Software).unwrap();
        let size = Size { w: 800, h: 600 };
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        let mut bmp = Bitmap::new(size);
        bmp.bgra.fill(0x80);
        let img = r.image(&bmp).unwrap();
        let mut t = r.offscreen(size).unwrap();

        for scale in [100u32, 150] {
            let monitor = Monitor {
                id: MonitorId(1),
                bounds,
                scale_percent: scale,
                hdr: false,
            };
            let layout = Layout::new(vec![monitor.clone()]).unwrap();
            let selection = Selection::new(Mode::Rectangle, layout, Vec::new(), 8);
            let bar = capture_bar(&monitor, Mode::Rectangle, true, true, false, true);
            let backdrop = Backdrop::new(0.4);
            let view = OverlayView {
                selection: &selection,
                bar: &bar,
                strip: None,
                focus: None,
                monitor: bounds,
                dim: 0.4,
                size_label: None,
                dark: true,
                accent: [0xd4, 0x78, 0x00, 0xff],
                motion: &Motion::SETTLED,
                backdrop: &backdrop,
                transparency: true,
                exiting: false,
                markup: MarkupView::default(),
            };
            let mut p = t.begin().unwrap();
            prepare_overlay(&mut p, &img, &view);
            p.finish().unwrap();
            let after_prepare = backdrop.shadows_made();

            let text = "Edge \u{203a} Page \u{203a} Section 1280 \u{d7} 760";
            let crumb = Crumb {
                picked: (14, 21),
                size_from: 22,
            };
            let w = hint_runs_width(&r, text, crumb, scale).unwrap();
            let mut tip = hint_beside(
                Cow::Borrowed(text),
                w,
                Point { x: 200, y: 200 },
                bounds,
                scale,
            );
            tip.crumb = Some(crumb);

            let mut p = t.begin().unwrap();
            paint_hint_with(
                &mut p,
                &tip,
                true,
                [0xd4, 0x78, 0x00, 0xff],
                scale,
                1.0,
                &backdrop,
                None,
            );
            p.finish().unwrap();
            assert_eq!(
                backdrop.shadows_made(),
                after_prepare,
                "first breadcrumb at {scale}% must reuse the pre-warmed 3-slice shadow"
            );
        }
    }

    /// Verifies that painting a breadcrumb into a tight surface with `HintLayer`'s exact
    /// `(area, local, translate(-area.left, -area.top))` coordinates produces bit-for-bit
    /// identical pixels to painting into a full-monitor `marks` canvas with
    /// `translate(-monitor.left, -monitor.top)`, and that multiplying the premultiplied
    /// surface by `opacity` (as `DCOMPOSITION_OPACITY_MODE_MULTIPLY` does) matches D2D's
    /// `PushLayer(opacity)` within 1 LSB across themes, scales, and non-zero monitor origins.
    #[test]
    #[cfg(feature = "test-support")]
    fn hint_layer_transform_and_multiply_opacity_match_full_canvas_paint() {
        use snip_geometry::{Bitmap, PointF};

        use crate::backdrop::dim_for_theme;

        let r = Renderer::new(Backend::Software).unwrap();
        let monitor = Rect {
            left: 1920,
            top: -200,
            right: 1920 + 720,
            bottom: -200 + 260,
        };
        let mon_size = Size {
            w: monitor.width(),
            h: monitor.height(),
        };
        let mut bmp = Bitmap::new(mon_size);
        for y in 0..mon_size.h {
            for x in 0..mon_size.w {
                let i = ((y * mon_size.w + x) * 4) as usize;
                bmp.bgra[i] = ((x * 3 + y) % 256) as u8;
                bmp.bgra[i + 1] = ((x + y * 5) % 256) as u8;
                bmp.bgra[i + 2] = ((x * 7 + y * 2) % 256) as u8;
                bmp.bgra[i + 3] = 0xff;
            }
        }
        let img = r.image(&bmp).unwrap();
        let accent = [0xd4, 0x78, 0x00, 0xff];
        let text = "Edge \u{203a} Panel \u{203a} Button 320 \u{d7} 48";
        let pick = text.find("Button").unwrap() as u16;
        let size_from = text.rfind("320").unwrap() as u16;
        let crumb = Crumb {
            picked: (pick, pick + "Button".len() as u16),
            size_from,
        };
        let hole_rect = Rect {
            left: monitor.left + 120,
            top: monitor.top + 60,
            right: monitor.left + 320,
            bottom: monitor.top + 180,
        };
        let hf = RectF::from(hole_rect);
        let hole = [
            PointF {
                x: hf.left,
                y: hf.top,
            },
            PointF {
                x: hf.right,
                y: hf.top,
            },
            PointF {
                x: hf.right,
                y: hf.bottom,
            },
            PointF {
                x: hf.left,
                y: hf.bottom,
            },
        ];

        for dark in [true, false] {
            let dim = dim_for_theme(dark);
            for scale in [100u32, 150] {
                let w = hint_runs_width(&r, text, crumb, scale).unwrap();
                let mut tip = hint_beside(
                    Cow::Borrowed(text),
                    w,
                    Point {
                        x: monitor.left + 140,
                        y: monitor.top + 100,
                    },
                    monitor,
                    scale,
                );
                tip.crumb = Some(crumb);
                let reach = hint_shadow_reach_px(scale);
                let area = Rect {
                    left: tip.rect.left - reach,
                    top: tip.rect.top - reach,
                    right: tip.rect.right + reach,
                    bottom: tip.rect.bottom + reach,
                }
                .intersect(&monitor)
                .unwrap();
                let local = area.translate(-monitor.left, -monitor.top);

                let backdrop_full = Backdrop::new(dim);
                let backdrop_layer = Backdrop::new(dim);
                let mut t_full = r.offscreen(mon_size).unwrap();
                let mut t_layer = r
                    .offscreen(Size {
                        w: local.width(),
                        h: local.height(),
                    })
                    .unwrap();

                let mut p = t_full.begin().unwrap();
                p.clear([0, 0, 0, 0]);
                p.translate(-monitor.left as f32, -monitor.top as f32, |p| {
                    let under = Under {
                        image: &img,
                        origin: Point {
                            x: monitor.left,
                            y: monitor.top,
                        },
                        backdrop: &backdrop_full,
                        dim,
                        hole: &hole,
                    };
                    paint_hint_with(
                        p,
                        &tip,
                        dark,
                        accent,
                        scale,
                        1.0,
                        &backdrop_full,
                        Some(&under),
                    );
                });
                p.finish().unwrap();
                let full_opaque = t_full.read_back().unwrap();

                let mut p = t_layer.begin().unwrap();
                p.clear([0, 0, 0, 0]);
                p.translate(-area.left as f32, -area.top as f32, |p| {
                    let under = Under {
                        image: &img,
                        origin: Point {
                            x: monitor.left,
                            y: monitor.top,
                        },
                        backdrop: &backdrop_layer,
                        dim,
                        hole: &hole,
                    };
                    paint_hint_with(
                        p,
                        &tip,
                        dark,
                        accent,
                        scale,
                        1.0,
                        &backdrop_layer,
                        Some(&under),
                    );
                });
                p.finish().unwrap();
                let layer_opaque = t_layer.read_back().unwrap();

                // Every pixel outside `local` on the full monitor canvas must be transparent,
                // and every pixel inside `local` must match `HintLayer` bit-for-bit (0 LSB).
                for y in 0..mon_size.h {
                    for x in 0..mon_size.w {
                        let fi = ((y * mon_size.w + x) * 4) as usize;
                        let inside = x >= local.left as u32
                            && x < local.right as u32
                            && y >= local.top as u32
                            && y < local.bottom as u32;
                        if inside {
                            let lx = x - local.left as u32;
                            let ly = y - local.top as u32;
                            let li = ((ly * local.width() + lx) * 4) as usize;
                            assert_eq!(
                                &full_opaque.bgra[fi..fi + 4],
                                &layer_opaque.bgra[li..li + 4],
                                "pixel mismatch at ({x},{y}) dark={dark} scale={scale}%"
                            );
                        } else {
                            assert_eq!(
                                &full_opaque.bgra[fi..fi + 4],
                                &[0, 0, 0, 0],
                                "unexpected pixel outside HintLayer bounds at ({x},{y})"
                            );
                        }
                    }
                }

                // Compare premultiplied `opacity = 0.5` scaling (DirectComposition
                // `DCOMPOSITION_OPACITY_MODE_MULTIPLY`) against D2D `PushLayer(0.5)`.
                let mut p = t_full.begin().unwrap();
                p.clear([0, 0, 0, 0]);
                p.translate(-monitor.left as f32, -monitor.top as f32, |p| {
                    let under = Under {
                        image: &img,
                        origin: Point {
                            x: monitor.left,
                            y: monitor.top,
                        },
                        backdrop: &backdrop_full,
                        dim,
                        hole: &hole,
                    };
                    paint_hint_with(
                        p,
                        &tip,
                        dark,
                        accent,
                        scale,
                        0.5,
                        &backdrop_full,
                        Some(&under),
                    );
                });
                p.finish().unwrap();
                let full_half = t_full.read_back().unwrap();

                let mut max_diff = 0u8;
                for ly in 0..local.height() {
                    for lx in 0..local.width() {
                        let fi = (((ly + local.top as u32) * mon_size.w + lx + local.left as u32)
                            * 4) as usize;
                        let li = ((ly * local.width() + lx) * 4) as usize;
                        for c in 0..4 {
                            let expected = (f32::from(layer_opaque.bgra[li + c]) * 0.5)
                                .round()
                                .clamp(0.0, 255.0) as u8;
                            max_diff = max_diff.max(full_half.bgra[fi + c].abs_diff(expected));
                        }
                    }
                }
                assert!(
                    max_diff <= 1,
                    "DComp multiply opacity diverged from D2D PushLayer by {max_diff} LSB (dark={dark}, scale={scale}%)"
                );
            }
        }
    }

    #[test]
    fn pin_rect_at_zone_matches_size_label_rule_and_clamps_to_monitor() {
        for scale in [100u32, 150u32] {
            for bounds in [
                Rect {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                },
                Rect {
                    left: 1920,
                    top: -200,
                    right: 3840,
                    bottom: 880,
                },
            ] {
                let text = "Window \u{203a} Panel 350 \u{d7} 350";
                let crumb = Some(Crumb {
                    picked: (9, 14),
                    size_from: 15,
                });

                // Interior zone: above top-left corner at the exact size-label gap.
                let interior = Rect {
                    left: bounds.left + 300,
                    top: bounds.top + 200,
                    right: bounds.left + 700,
                    bottom: bounds.top + 550,
                };
                let tip = hint_at_zone(text, 160.0, crumb, interior, bounds, scale);
                let label = crate::size_label_at("400 x 350", interior, bounds.top, scale);
                assert_eq!(tip.rect.left, label.left as i32);
                assert_eq!(tip.rect.bottom, label.bottom as i32);
                assert_eq!(tip.crumb, crumb);

                // Near top edge (no room above): flips inside at the exact size-label gap.
                let near_top = Rect {
                    left: bounds.left + 300,
                    top: bounds.top + 10,
                    right: bounds.left + 900,
                    bottom: bounds.top + 400,
                };
                let tip_top = hint_at_zone(text, 160.0, crumb, near_top, bounds, scale);
                let label_top = crate::size_label_at("600 x 390", near_top, bounds.top, scale);
                assert_eq!(tip_top.rect.left, label_top.left as i32);
                assert_eq!(tip_top.rect.top, label_top.top as i32);
                assert!(tip_top.rect.top > near_top.top && tip_top.rect.top >= bounds.top);

                // Whole-monitor zone: sits inside the top-left corner on the monitor.
                let tip_full = hint_at_zone(text, 160.0, crumb, bounds, bounds, scale);
                let label_full = crate::size_label_at("1920 x 1080", bounds, bounds.top, scale);
                assert_eq!(tip_full.rect.left, label_full.left as i32);
                assert_eq!(tip_full.rect.top, label_full.top as i32);
                assert!(tip_full.rect.left >= bounds.left && tip_full.rect.right <= bounds.right);
                assert!(tip_full.rect.top >= bounds.top && tip_full.rect.bottom <= bounds.bottom);

                // Near right edge: clamped horizontally to the monitor's right edge while
                // keeping the vertical size-label gap.
                let near_right = Rect {
                    left: bounds.right - 60,
                    top: bounds.top + 200,
                    right: bounds.right,
                    bottom: bounds.top + 360,
                };
                let tip_right = hint_at_zone(text, 160.0, crumb, near_right, bounds, scale);
                let label_right = crate::size_label_at("60 x 160", near_right, bounds.top, scale);
                assert_eq!(tip_right.rect.right, bounds.right);
                assert!(tip_right.rect.left >= bounds.left);
                assert_eq!(tip_right.rect.bottom, label_right.bottom as i32);

                // Off the left edge: clamped horizontally to bounds.left.
                let off_left = Rect {
                    left: bounds.left - 40,
                    top: bounds.top + 200,
                    right: bounds.left + 300,
                    bottom: bounds.top + 400,
                };
                let tip_left = hint_at_zone(text, 160.0, crumb, off_left, bounds, scale);
                assert_eq!(tip_left.rect.left, bounds.left);
            }
        }
    }

    /// Headless WARP micro-bench of realistic wheel steps with acrylic (`under = Some`) and
    /// varying breadcrumb widths (release only):
    /// `cargo test --release --features test-support -p snip-render --lib -- controls::tooltip::tests::tooltip_bench_wheel_acrylic --ignored --nocapture`
    #[test]
    #[ignore = "micro-bench: run in release with --ignored"]
    #[cfg(feature = "test-support")]
    fn tooltip_bench_wheel_acrylic() {
        use std::time::Instant;

        use snip_geometry::{Bitmap, PointF};

        use crate::backdrop::dim_for_theme;

        let r = Renderer::new(Backend::Software).unwrap();
        let (w_img, h_img) = (1920u32, 1080u32);
        let mut bmp = Bitmap::new(Size { w: w_img, h: h_img });
        for (i, px) in bmp.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % w_img, i as u32 / w_img);
            *px = [
                ((x.wrapping_mul(3) ^ y) & 0xff) as u8,
                ((y.wrapping_mul(5) ^ x) & 0xff) as u8,
                (((x + y).wrapping_mul(7)) & 0xff) as u8,
                0xff,
            ];
        }
        let img = r.image(&bmp).unwrap();
        let mut target = r.offscreen(Size { w: w_img, h: h_img }).unwrap();
        let bounds = Rect {
            left: 0,
            top: 0,
            right: w_img as i32,
            bottom: h_img as i32,
        };
        let accent = [0xd4, 0x78, 0x00, 0xff];
        let dim = dim_for_theme(true);

        let mk = |text: &'static str, pick: &str, sz: &str| {
            let p = text.find(pick).unwrap() as u16;
            let s = text.rfind(sz).unwrap() as u16;
            (
                text,
                Crumb {
                    picked: (p, p + pick.len() as u16),
                    size_from: s,
                },
            )
        };
        // 5 consecutive wheel steps of a deep chain (varying lengths and widths).
        let steps = [
            mk(
                "Edge \u{203a} \u{2026} \u{203a} Item \u{203a} Button 92 \u{d7} 32",
                "Button",
                "92",
            ),
            mk(
                "Edge \u{203a} \u{2026} \u{203a} List \u{203a} Item \u{203a} Button 340 \u{d7} 64",
                "Item",
                "340",
            ),
            mk(
                "Edge \u{203a} \u{2026} \u{203a} Section \u{203a} List \u{203a} Item \u{203a} \u{2026} \u{203a} Button 520 \u{d7} 480",
                "List",
                "520",
            ),
            mk(
                "Edge \u{203a} Page \u{203a} Section \u{203a} List \u{203a} \u{2026} \u{203a} Button 1280 \u{d7} 760",
                "Section",
                "1280",
            ),
            mk(
                "Microsoft Edge \u{203a} Page \u{203a} Section \u{203a} \u{2026} \u{203a} Button 1920 \u{d7} 1040",
                "Microsoft Edge",
                "1920",
            ),
        ];
        // Holes corresponding to each zone level: steps 0..1 put the hint outside or straddling,
        // steps 2..4 put the hint wholly inside.
        let holes: [[PointF; 4]; 5] = [
            Rect {
                left: 360,
                top: 270,
                right: 452,
                bottom: 302,
            },
            Rect {
                left: 320,
                top: 260,
                right: 660,
                bottom: 324,
            },
            Rect {
                left: 260,
                top: 180,
                right: 780,
                bottom: 660,
            },
            Rect {
                left: 100,
                top: 80,
                right: 1380,
                bottom: 840,
            },
            Rect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            },
        ]
        .map(|h| {
            let f = RectF::from(h);
            [
                PointF {
                    x: f.left,
                    y: f.top,
                },
                PointF {
                    x: f.right,
                    y: f.top,
                },
                PointF {
                    x: f.right,
                    y: f.bottom,
                },
                PointF {
                    x: f.left,
                    y: f.bottom,
                },
            ]
        });

        for scale in [100u32, 150u32] {
            let ptr = Point { x: 400, y: 290 };
            let tips: Vec<Tooltip> = steps
                .iter()
                .map(|&(text, crumb)| {
                    let w = hint_runs_width(&r, text, crumb, scale).unwrap();
                    let mut tip = hint_beside(Cow::Borrowed(text), w, ptr, bounds, scale);
                    tip.crumb = Some(crumb);
                    tip
                })
                .collect();

            // Count backdrop blurs & shadow builds across the 5 wheel steps.
            let backdrop = Backdrop::new(dim);
            let mut step_us = [0.0f64; 5];
            let rounds = 9usize;
            let mut per_step: [Vec<f64>; 5] = Default::default();
            let mut last_made = 0;
            let mut last_shadows = 0;
            for _ in 0..rounds {
                backdrop.clear();
                // Fresh backdrop per round (shadows also reset for cold-session count).
                let b = Backdrop::new(dim);
                for (i, tip) in tips.iter().enumerate() {
                    let t0 = Instant::now();
                    let mut p = target.begin().unwrap();
                    let under = Under {
                        image: &img,
                        origin: Point { x: 0, y: 0 },
                        backdrop: &b,
                        dim,
                        hole: &holes[i],
                    };
                    paint_hint_with(&mut p, tip, true, accent, scale, 1.0, &b, Some(&under));
                    p.finish().unwrap();
                    per_step[i].push(t0.elapsed().as_secs_f64() * 1e6);
                }
                last_made = b.made();
                last_shadows = b.shadows_made();
            }
            for i in 0..5 {
                per_step[i].sort_by(f64::total_cmp);
                step_us[i] = per_step[i][rounds / 2];
            }
            let sum_2_to_5: f64 = step_us[1..].iter().sum();
            eprintln!(
                "wheel acrylic scale={scale}%: made={last_made}, shadows_made={last_shadows}, step1={:.1} us, steps2..5={:.1} us ({:.1}/{:.1}/{:.1}/{:.1} us)",
                step_us[0], sum_2_to_5, step_us[1], step_us[2], step_us[3], step_us[4]
            );

            // Prepared-session cold step 1: `prepare_hint` has already run during
            // `prepare_bars` (as in a real capture), so the D2D context, noise tile, and
            // 3-slice shadow are already warm and step 1 only builds the dimmed acrylic strip.
            let mut prep_step1 = Vec::with_capacity(rounds);
            let mut prep_shadows_added = 0usize;
            let nowhere = RectF {
                left: 0.0,
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
            };
            for _ in 0..rounds {
                let b = Backdrop::new(dim);
                {
                    let mut p = target.begin().unwrap();
                    p.clip(nowhere, |p| {
                        prepare_hint(p, scale, true, &b);
                    });
                    p.finish().unwrap();
                }
                let before_shadows = b.shadows_made();
                let t0 = Instant::now();
                let mut p = target.begin().unwrap();
                let under = Under {
                    image: &img,
                    origin: Point { x: 0, y: 0 },
                    backdrop: &b,
                    dim,
                    hole: &holes[0],
                };
                paint_hint_with(&mut p, &tips[0], true, accent, scale, 1.0, &b, Some(&under));
                p.finish().unwrap();
                prep_step1.push(t0.elapsed().as_secs_f64() * 1e6);
                prep_shadows_added = b.shadows_made() - before_shadows;
            }
            prep_step1.sort_by(f64::total_cmp);
            eprintln!(
                "prepared cold step1 scale={scale}%: shadows_added={prep_shadows_added}, step1={:.1} us",
                prep_step1[rounds / 2]
            );

            // Fade frame (opacity = 0.5) on a warm backdrop.
            let b_warm = Backdrop::new(dim);
            {
                let mut p = target.begin().unwrap();
                let under = Under {
                    image: &img,
                    origin: Point { x: 0, y: 0 },
                    backdrop: &b_warm,
                    dim,
                    hole: &holes[2],
                };
                paint_hint_with(
                    &mut p,
                    &tips[2],
                    true,
                    accent,
                    scale,
                    1.0,
                    &b_warm,
                    Some(&under),
                );
                p.finish().unwrap();
            }
            let mut fade_us = Vec::with_capacity(rounds);
            for _ in 0..rounds {
                let t0 = Instant::now();
                for _ in 0..20 {
                    let mut p = target.begin().unwrap();
                    let under = Under {
                        image: &img,
                        origin: Point { x: 0, y: 0 },
                        backdrop: &b_warm,
                        dim,
                        hole: &holes[2],
                    };
                    paint_hint_with(
                        &mut p,
                        &tips[2],
                        true,
                        accent,
                        scale,
                        0.5,
                        &b_warm,
                        Some(&under),
                    );
                    p.finish().unwrap();
                }
                fade_us.push(t0.elapsed().as_secs_f64() * 1e6 / 20.0);
            }
            fade_us.sort_by(f64::total_cmp);
            eprintln!(
                "fade frame (opacity=0.5) scale={scale}%: median {:.1} us",
                fade_us[rounds / 2]
            );
        }
    }
}
