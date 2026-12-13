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
    paint_hint_in(
        p,
        t,
        dark,
        accent,
        scale_percent,
        opacity,
        backdrop,
        under,
        false,
    );
}

/// [`paint_hint_with`], its digits in tabular figures when `tabular`.
#[allow(clippy::too_many_arguments)]
fn paint_hint_in(
    p: &mut Painter<'_>,
    t: &Tooltip,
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
        let bounds = RectF::from(t.rect).grow(dip_to_px(48.0, scale_percent) as f32);
        p.opacity_within(bounds, opacity, paint);
    }
}

/// Inner body of [`paint_hint_in`] for a resolved `theme`.
#[allow(clippy::too_many_arguments)]
fn paint_hint_body(
    p: &mut Painter<'_>,
    t: &Tooltip,
    theme: &Theme,
    dark: bool,
    accent: [u8; 4],
    scale_percent: u32,
    backdrop: &Backdrop,
    under: Option<&Under<'_>>,
    tabular: bool,
) {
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
}
