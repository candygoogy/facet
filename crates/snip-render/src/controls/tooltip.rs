//! Tooltips under the bars' buttons: Snipping Tool's string of each
//! control, shown after Windows' hover time, hidden on press, on leaving or on any key.
//! Hit-testing ignores them. And the hints beside the pointer. All of them are WinUI's own
//! ToolTip, one geometry and one painter: the text's measured width inside the padding.

use std::borrow::Cow;

use snip_geometry::{Point, Rect, RectF, Size, dip_to_px};
use snip_win::WinError;

use super::paint::{shadow_layers, theme};
use super::{Bar, COPIED_TIP, Control, ControlId};
use crate::painter::{Backdrop, Painter, TextAlign, TextStyle, Under, measure_width};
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
    /// A run of `text` (byte offsets, start and end) drawn semibold in the primary text
    /// colour, the rest in the secondary one: the picked level of the zones' breadcrumb.
    /// `None` for plain text.
    pub bold: Option<(u16, u16)>,
}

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
        bold: None,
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

/// The runs of `text` with its semibold run `bold` ([`Tooltip::bold`]): before it, it, and
/// after it, each with whether it is the bold one. A range that does not fit `text` (or
/// does not fall on character boundaries) makes the whole text one plain run.
fn runs(text: &str, bold: Option<(u16, u16)>) -> [(&str, bool); 3] {
    let plain = [(text, false), ("", true), ("", false)];
    let Some((a, b)) = bold else {
        return plain;
    };
    let (a, b) = (usize::from(a), usize::from(b));
    match (text.get(..a), text.get(a..b), text.get(b..)) {
        (Some(before), Some(run), Some(after)) => [(before, false), (run, true), (after, false)],
        _ => plain,
    }
}

/// A run's text style: [`hint_text_style`] from its start, semibold when `bold`.
fn run_style(scale_percent: u32, bold: bool) -> TextStyle {
    TextStyle {
        weight: if bold { 600 } else { 400 },
        align: TextAlign::Start,
        ..hint_text_style(scale_percent)
    }
}

/// The width in pixels of a hint's `text` with its semibold run `bold`
/// ([`Tooltip::bold`]) at `scale_percent`, measured with `renderer`'s fonts, for
/// [`hint_beside`].
pub fn hint_runs_width(
    renderer: &Renderer,
    text: &str,
    bold: Option<(u16, u16)>,
    scale_percent: u32,
) -> Result<f32, WinError> {
    let mut target = renderer.offscreen(Size { w: 1, h: 1 })?;
    let mut p = target.begin()?;
    let width = runs(text, bold)
        .iter()
        .map(|&(run, b)| p.text_advance(run, &run_style(scale_percent, b)))
        .sum();
    p.finish()?;
    Ok(width)
}

/// The width in pixels of a hint's `text` at `scale_percent`, measured with `renderer`'s
/// fonts, for [`hint_beside`].
pub fn hint_text_width(
    renderer: &Renderer,
    text: &str,
    scale_percent: u32,
) -> Result<f32, WinError> {
    let mut target = renderer.offscreen(Size { w: 1, h: 1 })?;
    let mut p = target.begin()?;
    let width = p.text_width(text, &hint_text_style(scale_percent));
    p.finish()?;
    Ok(width)
}

/// Paints the tooltip or hint `t` at `opacity` (0.0 to 1.0) in WinUI's ToolTip look: the
/// in-app acrylic over `under` (its tint, opaque, without), a 1-DIP
/// `SurfaceStrokeColorFlyout` border, 4-DIP corners, the flyout shadow, and the text in
/// `TextFillColorPrimary`, centred across. Its shadow and blurred backdrop are kept in
/// `backdrop` between frames.
pub(crate) fn paint_hint_with(
    p: &mut Painter<'_>,
    t: &Tooltip,
    dark: bool,
    scale_percent: u32,
    opacity: f32,
    backdrop: &Backdrop,
    under: Option<&Under<'_>>,
) {
    paint_hint_in(p, t, dark, scale_percent, opacity, backdrop, under, false);
}

/// [`paint_hint_with`], its digits in tabular figures when `tabular`.
#[allow(clippy::too_many_arguments)]
fn paint_hint_in(
    p: &mut Painter<'_>,
    t: &Tooltip,
    dark: bool,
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
        let theme = theme(dark);
        let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
        let r = RectF::from(t.rect);
        let radius = px(HINT_RADIUS_DIP);
        p.soft_shadow(
            backdrop,
            r,
            radius,
            &shadow_layers(theme.shadow, scale_percent),
            1.0,
        );
        let sigma = theme.acrylic.blur_dip * scale_percent as f32 / 100.0;
        let acrylic = under.is_some_and(|u| p.acrylic(u, r, radius, t.rect, &theme.acrylic, sigma));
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
        if t.bold.is_none() {
            let style = hint_text_style(scale_percent);
            if tabular {
                p.text_tabular(&t.text, text, &style, theme.icon);
            } else {
                p.text(&t.text, text, &style, theme.icon);
            }
            return;
        }
        // Run by run from the left, centred across as one line.
        let parts = runs(&t.text, t.bold).map(|(run, b)| {
            let style = run_style(scale_percent, b);
            (run, b, p.text_advance(run, &style), style)
        });
        let total: f32 = parts.iter().map(|(_, _, w, _)| w).sum();
        let mut x = ((text.left + text.right - total) / 2.0).round();
        for (run, b, w, style) in &parts {
            if run.is_empty() {
                continue;
            }
            let colour = if *b { theme.icon } else { theme.icon_secondary };
            let r = RectF {
                left: x,
                right: x + w + px(1.0),
                ..text
            };
            p.text(run, r, style, colour);
            x += w;
        }
    };
    if opacity >= 1.0 {
        paint(p);
    } else {
        let bounds = RectF::from(t.rect).grow(dip_to_px(48.0, scale_percent) as f32);
        p.opacity_within(bounds, opacity, paint);
    }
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
        bold: None,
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
        bold: None,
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
    paint_hint_with(p, t, dark, scale_percent, opacity, backdrop, None);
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
    paint_hint_in(p, t, dark, scale_percent, opacity, backdrop, None, true);
}
