//! The clip window's GIF panel and its too-long dialog: Snipping Tool's panel with its labels
//! Quality High or Low as radio cards, Facet's Width (480, 640, 800 px), the size
//! info, Copy and Export; while it works, "Exporting GIF" or "Copying GIF" with a progress
//! bar in their place. The panel is the flyouts' panel; its buttons are WinUI buttons as
//! the corner card's; the width chooser is the blur flyout's track of looks.
//!
//! Layout is pure; painting takes a [`ClipLook`].

use snip_geometry::{PointF, Rect, RectF, Size, dip_to_px};

use super::clip_bar::{
    ClipLook, OPEN_GAP_DIP, clip_control, clip_label, opening_above, paint_panel,
    paint_text_button, plain_bar,
};
use super::content_dialog::{DialogContent, content_dialog, paint_content_dialog};
use super::paint::{fade, focus_ring_around, glyph, theme};
use super::preview::{accent_disabled, mix_color};
use super::{Bar, ControlId, ControlState};
use crate::painter::{ICON_FONT, Painter, TextAlign, TextStyle, UI_FONT};

/// The widths the panel offers, in pixels (Facet's).
pub const GIF_WIDTHS: [u32; 3] = [480, 640, 800];

/// What the GIF panel shows.
#[derive(Debug, Clone, PartialEq)]
pub struct GifPanelState {
    /// Frames a second: 24 (High) or 12 (Low).
    pub quality: u8,
    /// The chosen width, in pixels: one of [`GIF_WIDTHS`].
    pub width: u32,
    /// How long the GIF runs, in seconds.
    pub seconds: u32,
    /// The GIF's size, in pixels.
    pub size: Size,
    /// The estimated file size; `None` while it is estimated ("…").
    pub bytes: Option<u64>,
    /// The estimate failed: "Size unknown" in the size's place (with `bytes` `None`).
    pub size_unknown: bool,
    /// Work going on: copying (`true`) or exporting, and how far, in percent.
    pub progress: Option<(bool, u8)>,
    /// How far "…" has turned into the size, 0.0 to 1.0 (a cross-fade; 1.0 once settled).
    pub size_fade: f32,
    /// How far Copy and Export have turned into the progress row while there is
    /// `progress`, 0.0 to 1.0 (a cross-fade both ways; 1.0 once settled).
    pub work_fade: f32,
}

/// What the size info shows when the size could not be estimated.
pub const SIZE_UNKNOWN: &str = "Size unknown";

/// A file size as the panel's size info shows it: "{0} KB" while the rounded KB stay
/// under 1024, else "{0} MB" with one decimal (1 KB is 1024 bytes).
pub fn format_size(bytes: u64) -> String {
    let kb = (bytes as f64 / 1024.0).round() as u64;
    if kb < 1024 {
        format!("{kb} KB")
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// The panel's width, padding and corners, in DIPs.
const PANEL_DIP: f32 = 330.0;
const PAD_DIP: f32 = 16.0;
/// Row heights and the space above them, in DIPs.
const HEADER_DIP: f32 = 20.0;
const SECTION_GAP_DIP: f32 = 14.0;
const SECTION_LABEL_DIP: f32 = 16.0;
const SECTION_LABEL_GAP_DIP: f32 = 6.0;
const CARD_DIP: f32 = 64.0;
const CARD_GAP_DIP: f32 = 4.0;
const SEGMENT_DIP: f32 = 32.0;
const SEGMENT_PAD_DIP: f32 = 2.0;
const INFO_LINE_DIP: f32 = 18.0;
const INFO_LINES: u8 = 2;
const ACTIONS_GAP_DIP: f32 = 16.0;
const BUTTON_DIP: (f32, f32) = (96.0, 32.0);
const BUTTON_GAP_DIP: f32 = 8.0;
/// Inside a radio card: side padding, the radio's size and the space after it, the title
/// and description lines, in DIPs.
const CARD_PAD_DIP: f32 = 10.0;
const RADIO_DIP: f32 = 20.0;
const RADIO_GAP_DIP: f32 = 10.0;
const CARD_TITLE_DIP: f32 = 20.0;
const CARD_LINE_DIP: f32 = 16.0;
/// The radio's centre when checked, at rest, under the pointer and pressed (WinUI's).
const RADIO_DOT_DIP: (f32, f32, f32) = (6.0, 7.0, 5.0);
/// The progress bar: its indicator and its track's thickness, the space above it, in DIPs.
const PROGRESS_DIP: f32 = 3.0;
const PROGRESS_TRACK_DIP: f32 = 1.0;
const PROGRESS_GAP_DIP: f32 = 9.0;
/// The info items' gap across, in DIPs.
const INFO_GAP_DIP: f32 = 12.0;
/// Corners of a control, in DIPs (ControlCornerRadius).
const RADIUS_DIP: f32 = 4.0;

/// The top of each row of the panel, from the panel's top, in pixels.
struct Rows {
    header: i32,
    quality_label: i32,
    high: i32,
    low: i32,
    width_label: i32,
    widths: i32,
    info_label: i32,
    info: i32,
    actions: i32,
    height: i32,
}

fn rows(scale: u32) -> Rows {
    let px = |dip: f32| dip_to_px(dip, scale);
    let header = px(PAD_DIP);
    let section = |after: i32| after + px(SECTION_GAP_DIP);
    let content = |label: i32| label + px(SECTION_LABEL_DIP + SECTION_LABEL_GAP_DIP);
    let quality_label = section(header + px(HEADER_DIP));
    let high = content(quality_label);
    let low = high + px(CARD_DIP + CARD_GAP_DIP);
    let width_label = section(low + px(CARD_DIP));
    let widths = content(width_label);
    let info_label = section(widths + px(SEGMENT_DIP));
    let info = content(info_label);
    let actions = info + px(INFO_LINE_DIP) * i32::from(INFO_LINES) + px(ACTIONS_GAP_DIP);
    let height = actions + px(BUTTON_DIP.1 + PAD_DIP);
    Rows {
        header,
        quality_label,
        high,
        low,
        width_label,
        widths,
        info_label,
        info,
        actions,
        height,
    }
}

/// The GIF panel at `scale_percent` for `state`, above `anchor` (the Create GIF button or
/// the clip bar): its right edge at the anchor's, its bottom 4 DIPs over it. While it
/// works, the choices are disabled and Copy and Export are gone.
pub fn gif_panel(anchor: Rect, scale_percent: u32, state: &GifPanelState) -> Bar {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let r = rows(scale_percent);
    let w = px(PANEL_DIP);
    let bottom = anchor.top - px(OPEN_GAP_DIP);
    let rect = Rect {
        left: anchor.right - w,
        top: bottom - r.height,
        right: anchor.right,
        bottom,
    };
    let pad = px(PAD_DIP);
    let (inner_left, inner_right) = (rect.left + pad, rect.right - pad);
    let working = state.progress.is_some();
    // While it works the chosen quality and width still show, dimmed; the others are
    // disabled.
    let choice = |on: bool| match (working, on) {
        (_, true) => ControlState::Checked,
        (true, false) => ControlState::Disabled,
        (false, false) => ControlState::Normal,
    };
    let mut controls = Vec::new();
    for (id, top, on) in [
        (ControlId::GifHigh, r.high, state.quality != 12),
        (ControlId::GifLow, r.low, state.quality == 12),
    ] {
        let mut c = clip_control(id, choice(on));
        c.rect = Rect {
            left: inner_left,
            top: rect.top + top,
            right: inner_right,
            bottom: rect.top + top + px(CARD_DIP),
        };
        controls.push(c);
    }
    // Three chips on a track, padded by 2 DIPs, 2 DIPs apart.
    let seg = px(SEGMENT_PAD_DIP);
    let (top, bottom) = (
        rect.top + r.widths + seg,
        rect.top + r.widths + px(SEGMENT_DIP) - seg,
    );
    let room = inner_right - inner_left - 2 * seg - 2 * seg;
    for (i, width) in GIF_WIDTHS.into_iter().enumerate() {
        let i = i as i32;
        let left = inner_left + seg + i * seg + room * i / 3;
        let right = inner_left + seg + i * seg + room * (i + 1) / 3;
        let mut c = clip_control(ControlId::GifWidth(width), choice(state.width == width));
        c.rect = Rect {
            left,
            top,
            right,
            bottom,
        };
        controls.push(c);
    }
    if !working {
        controls.extend(action_buttons(rect, scale_percent));
    }
    plain_bar(rect, controls, scale_percent)
}

/// Copy and Export at the bottom right of the panel `rect`.
fn action_buttons(rect: Rect, scale: u32) -> [super::Control; 2] {
    let px = |dip: f32| dip_to_px(dip, scale);
    let (bw, bh) = (px(BUTTON_DIP.0), px(BUTTON_DIP.1));
    let top = rect.top + rows(scale).actions;
    let export_left = rect.right - px(PAD_DIP) - bw;
    let copy_left = export_left - px(BUTTON_GAP_DIP) - bw;
    [
        (ControlId::GifCopy, copy_left),
        (ControlId::GifExport, export_left),
    ]
    .map(|(id, left)| {
        let mut c = clip_control(id, ControlState::Normal);
        c.rect = Rect {
            left,
            top,
            right: left + bw,
            bottom: top + bh,
        };
        c
    })
}

fn text(size: f32, weight: u16, align: TextAlign, scale: u32) -> TextStyle {
    TextStyle {
        family: UI_FONT,
        size: dip_to_px(size, scale) as f32,
        weight,
        align,
    }
}

/// Paints the GIF panel `bar` ([`gif_panel`]) for `state`.
pub fn paint_gif_panel(p: &mut Painter<'_>, bar: &Bar, state: &GifPanelState, look: &ClipLook<'_>) {
    let pill_pos = GIF_WIDTHS
        .iter()
        .position(|&w| w == state.width)
        .unwrap_or(0) as f32;
    let progress_fill = state
        .progress
        .map_or(0.0, |(_, pct)| f32::from(pct.min(100)) / 100.0);
    state.paint_smooth(p, bar, look, [RADIO_DOT_DIP.0; 2], pill_pos, progress_fill);
}

impl GifPanelState {
    /// Paints the GIF panel with eased radio-dot radii (`[High, Low]` in DIPs), sliding
    /// width-chip pill position (`0.0..=2.0`), and smoothed progress bar fill (`0.0..=1.0`).
    pub fn paint_smooth(
        &self,
        p: &mut Painter<'_>,
        bar: &Bar,
        look: &ClipLook<'_>,
        radio_dots: [f32; 2],
        pill_pos: f32,
        progress_fill: f32,
    ) {
        let scale = bar.scale_percent;
        opening_above(p, look.motion, scale, |p| {
            paint_gif_panel_now(p, bar, self, look, radio_dots, pill_pos, progress_fill);
        });
    }
}

fn paint_gif_panel_now(
    p: &mut Painter<'_>,
    bar: &Bar,
    state: &GifPanelState,
    look: &ClipLook<'_>,
    radio_dots: [f32; 2],
    pill_pos: f32,
    progress_fill: f32,
) {
    let scale = bar.scale_percent;
    let t = theme(look.dark);
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let r = rows(scale);
    let working = state.progress.is_some();
    paint_panel(p, bar.rect, scale, look);
    let panel = RectF::from(bar.rect);
    let inner = RectF {
        left: panel.left + px(PAD_DIP),
        right: panel.right - px(PAD_DIP),
        ..panel
    };
    let row = |top: i32, h: f32| RectF {
        top: panel.top + top as f32,
        bottom: panel.top + top as f32 + px(h),
        ..inner
    };
    let icon = TextStyle {
        family: ICON_FONT,
        size: px(16.0),
        weight: 400,
        align: TextAlign::Center,
    };

    // "Create GIF" with the GIF glyph.
    let header = row(r.header, HEADER_DIP);
    glyph(
        p,
        '\u{F4A9}',
        RectF {
            right: header.left + px(16.0),
            ..header
        },
        &icon,
        t.icon,
    );
    p.text(
        "Create GIF",
        RectF {
            left: header.left + px(24.0),
            ..header
        },
        &text(14.0, 600, TextAlign::Start, scale),
        t.icon,
    );

    let label = text(12.0, 600, TextAlign::Start, scale);
    for (top, name) in [
        (r.quality_label, "Quality"),
        (r.width_label, "Width"),
        (r.info_label, "Size info"),
    ] {
        p.text(name, row(top, SECTION_LABEL_DIP), &label, t.icon_secondary);
    }

    for c in &bar.controls {
        match c.id {
            ControlId::GifHigh => radio_card(p, c, scale, working, radio_dots[0], look),
            ControlId::GifLow => radio_card(p, c, scale, working, radio_dots[1], look),
            ControlId::GifCopy => paint_text_button(p, c, scale, false, look),
            ControlId::GifExport => paint_text_button(p, c, scale, true, look),
            _ => {}
        }
    }
    width_chips(p, bar, working, pill_pos, look);
    size_info(
        p,
        row(r.info, INFO_LINE_DIP * f32::from(INFO_LINES)),
        state,
        look,
        scale,
    );

    // While work starts or stops, Copy and Export cross-fade with the progress row.
    let work = state.work_fade.clamp(0.0, 1.0);
    let actions = row(r.actions, BUTTON_DIP.1);
    // The buttons' focus rings reach a little outside them.
    let around = actions.grow(px(4.0));
    if state.progress.is_some() && work < 1.0 {
        p.opacity_within(around, 1.0 - work, |p| {
            for c in action_buttons(bar.rect, scale) {
                paint_text_button(p, &c, scale, c.id == ControlId::GifExport, look);
            }
        });
    }
    if let Some((copying, percent)) = state.progress
        && work > 0.0
    {
        if work < 1.0 {
            p.opacity_within(around, work, |p| {
                progress_row(p, actions, copying, percent, progress_fill, look, scale);
            });
        } else {
            progress_row(p, actions, copying, percent, progress_fill, look, scale);
        }
    }
}

/// "Exporting GIF" or "Copying GIF" (`copying`) with the percent, over a progress bar, in
/// `actions` (the buttons' row).
fn progress_row(
    p: &mut Painter<'_>,
    actions: RectF,
    copying: bool,
    percent: u8,
    done_fill: f32,
    look: &ClipLook<'_>,
    scale: u32,
) {
    let t = theme(look.dark);
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let line = RectF {
        bottom: actions.top + px(20.0),
        ..actions
    };
    let name = if copying {
        "Copying GIF"
    } else {
        "Exporting GIF"
    };
    p.text(
        name,
        line,
        &text(14.0, 400, TextAlign::Start, scale),
        t.icon,
    );
    p.text(
        &format!("{percent}%"),
        line,
        &text(14.0, 400, TextAlign::End, scale),
        t.icon_secondary,
    );
    let mid = (line.bottom + px(PROGRESS_GAP_DIP) + px(PROGRESS_DIP) / 2.0).round();
    let track_h = px(PROGRESS_TRACK_DIP).max(1.0);
    let track = RectF {
        top: (mid - track_h / 2.0).round(),
        bottom: (mid - track_h / 2.0).round() + track_h,
        ..actions
    };
    p.fill_round_rect(track, track_h / 2.0, t.slider_rail);
    let bar_h = px(PROGRESS_DIP);
    let target = f32::from(percent.min(100)) / 100.0;
    let done = done_fill.clamp(0.0, 1.0);
    if done > 0.0 {
        let top = (mid - bar_h / 2.0).round();
        let raw_right = actions.left + (actions.right - actions.left) * done;
        let right = if (done - target).abs() < 1e-4 {
            raw_right.round()
        } else {
            raw_right
        };
        let indicator = RectF {
            top,
            bottom: top + bar_h,
            right,
            ..actions
        };
        p.fill_round_rect(indicator, bar_h / 2.0, look.accent);
    }
}

/// A quality row: a WinUI radio button, the quality's name and what it means, its frame
/// rate at the right; filled and edged in the accent when chosen; dimmed while the panel
/// `working`.
fn radio_card(
    p: &mut Painter<'_>,
    c: &super::Control,
    scale: u32,
    working: bool,
    dot_dip: f32,
    look: &ClipLook<'_>,
) {
    let t = theme(look.dark);
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let r = RectF::from(c.rect);
    let radius = px(RADIUS_DIP);
    let w = px(1.0).max(1.0);
    let blend = look.motion.blend(c.id);
    let disabled = working || c.state == ControlState::Disabled;
    let card_fill = |state: ControlState| match state {
        ControlState::Checked | ControlState::Hovered => t.hover,
        ControlState::Pressed => t.pressed,
        _ => [0, 0, 0, 0],
    };
    let mut fill = card_fill(c.state);
    if let Some(b) = blend {
        fill = mix_color(card_fill(b.from), fill, b.t);
    }
    if fill[3] > 0 {
        p.fill_round_rect(r, radius, fill);
    }
    let card_edge = |state: ControlState| {
        if state == ControlState::Checked && !disabled {
            fade(look.accent, 0.45)
        } else {
            t.divider
        }
    };
    let mut edge = card_edge(c.state);
    if let Some(b) = blend {
        edge = mix_color(card_edge(b.from), edge, b.t);
    }
    p.stroke_round_rect(r.grow(-w / 2.0), radius - w / 2.0, w, edge);

    let (title, message, rate) = match c.id {
        ControlId::GifLow => (
            "Low",
            "Smaller file size that\u{2019}s faster to export and copy",
            "12 frames/second",
        ),
        _ => (
            "High",
            "Larger file size with a clearer image",
            "24 frames/second",
        ),
    };
    let (primary, secondary) = if disabled {
        (t.icon_disabled, t.icon_disabled)
    } else {
        (t.icon, t.icon_secondary)
    };

    // The radio: an outlined circle, or the accent with a dot of the text-on-accent colour.
    let rad = px(RADIO_DIP) / 2.0;
    let centre = PointF {
        x: r.left + px(CARD_PAD_DIP) + rad,
        y: ((r.top + r.bottom) / 2.0).round(),
    };
    let checked_share = |state: ControlState| {
        if state == ControlState::Checked {
            1.0
        } else {
            0.0
        }
    };
    let checked = match blend {
        Some(b) => {
            let from = checked_share(b.from);
            let to = checked_share(c.state);
            from + (to - from) * b.t.clamp(0.0, 1.0)
        }
        None => checked_share(c.state),
    };
    let settled_dot = [RADIO_DOT_DIP.0, RADIO_DOT_DIP.1, RADIO_DOT_DIP.2]
        .iter()
        .any(|&d| (dot_dip - d).abs() < 1e-4);
    let dot_px = if settled_dot {
        px(dot_dip)
    } else {
        dot_dip * scale as f32 / 100.0
    };
    if checked < 1.0 {
        let off_a = 1.0 - checked;
        p.fill_ellipse(centre, rad, rad, fade(t.track, off_a));
        let ring = if disabled {
            t.icon_disabled
        } else {
            t.slider_rail
        };
        p.stroke_ellipse(centre, rad - w / 2.0, rad - w / 2.0, w, fade(ring, off_a));
    }
    if checked > 0.0 {
        // Disabled: AccentFillColorDisabled with TextOnAccentFillColorDisabled, as WinUI.
        let (disabled_fill, disabled_dot) = accent_disabled(look.dark);
        let ring = if disabled { disabled_fill } else { look.accent };
        p.fill_ellipse(centre, rad, rad, fade(ring, checked));
        // TextOnAccentFillColorPrimary.
        let on_accent = match (disabled, look.dark) {
            (true, _) => disabled_dot,
            (false, true) => [0x00, 0x00, 0x00, 0xff],
            (false, false) => [0xff, 0xff, 0xff, 0xff],
        };
        let dot = dot_px * checked;
        if dot > 0.0 {
            p.fill_ellipse(centre, dot, dot, fade(on_accent, checked));
        }
    }

    let small = text(12.0, 400, TextAlign::End, scale);
    let rate_w = p.text_width(rate, &small).ceil();
    let right = r.right - px(CARD_PAD_DIP);
    p.text(
        rate,
        RectF {
            left: right - rate_w,
            right,
            ..r
        },
        &small,
        secondary,
    );
    let left = centre.x + rad + px(RADIO_GAP_DIP);
    let text_right = right - rate_w - px(12.0);
    let block = px(CARD_TITLE_DIP + 2.0 * CARD_LINE_DIP);
    let top = ((r.top + r.bottom) / 2.0 - block / 2.0).round();
    p.text(
        title,
        RectF {
            left,
            top,
            right: text_right,
            bottom: top + px(CARD_TITLE_DIP),
        },
        &text(14.0, 600, TextAlign::Start, scale),
        primary,
    );
    p.text_lines(
        message,
        RectF {
            left,
            top: top + px(CARD_TITLE_DIP),
            right: text_right,
            bottom: top + block,
        },
        &text(12.0, 400, TextAlign::Start, scale),
        secondary,
        2,
    );
    if look.focus == Some(c.id) {
        focus_ring_around(p, r, radius, scale, look.dark);
    }
}

/// The raised pill's rectangle across `rects` at continuous chip index `pos` (`0.0..=len-1`).
fn chip_pill_rect(rects: &[Rect], pos: f32) -> Option<RectF> {
    let last = rects.len().checked_sub(1)?;
    let p = pos.clamp(0.0, last as f32);
    let lo = (p.floor() as usize).min(last);
    let hi = (lo + 1).min(last);
    let frac = p - lo as f32;
    let a = RectF::from(rects[lo]);
    if lo == hi || frac <= 0.0 {
        return Some(a);
    }
    let b = RectF::from(rects[hi]);
    Some(RectF {
        left: a.left + (b.left - a.left) * frac,
        top: a.top + (b.top - a.top) * frac,
        right: a.right + (b.right - a.right) * frac,
        bottom: a.bottom + (b.bottom - a.bottom) * frac,
    })
}

/// The width chooser: the three widths on a recessed track, the chosen one raised (the
/// blur flyout's looks) with its pill sliding between chips; dimmed while the panel is
/// `working`.
fn width_chips(p: &mut Painter<'_>, bar: &Bar, working: bool, pill_pos: f32, look: &ClipLook<'_>) {
    let scale = bar.scale_percent;
    let t = theme(look.dark);
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let chips: Vec<&super::Control> = bar
        .controls
        .iter()
        .filter(|c| matches!(c.id, ControlId::GifWidth(_)))
        .collect();
    let (Some(first), Some(last)) = (chips.first(), chips.last()) else {
        return;
    };
    let pad = px(SEGMENT_PAD_DIP);
    let radius = px(RADIUS_DIP);
    let track = RectF {
        left: first.rect.left as f32,
        top: first.rect.top as f32,
        right: last.rect.right as f32,
        bottom: first.rect.bottom as f32,
    }
    .grow(pad);
    p.fill_round_rect(track, radius + pad, t.track);
    let w = px(1.0).max(1.0);
    // Hover/press fills under the sliding pill.
    let chip_hover_fill = |state: ControlState| match state {
        ControlState::Hovered => t.hover,
        ControlState::Pressed => t.pressed,
        _ => [0, 0, 0, 0],
    };
    for c in &chips {
        let r = RectF::from(c.rect);
        let mut fill = chip_hover_fill(c.state);
        if let Some(b) = look.motion.blend(c.id) {
            fill = mix_color(chip_hover_fill(b.from), fill, b.t);
        }
        if fill[3] > 0 {
            p.fill_round_rect(r, radius, fill);
        }
    }
    // Single raised pill gliding across the track.
    let rects: Vec<Rect> = chips.iter().map(|c| c.rect).collect();
    if let Some(pill) = chip_pill_rect(&rects, pill_pos) {
        p.fill_round_rect(pill, radius, t.raised);
        if let Some(edge) = t.raised_edge {
            p.stroke_round_rect(pill.grow(-w / 2.0), radius - w / 2.0, w, edge);
        }
    }
    let chip_color = |state: ControlState| match state {
        _ if working => t.icon_disabled,
        ControlState::Disabled => t.icon_disabled,
        ControlState::Checked => t.icon,
        _ => t.icon_secondary,
    };
    for c in chips {
        let r = RectF::from(c.rect);
        let on = c.state == ControlState::Checked;
        let mut color = chip_color(c.state);
        if let Some(b) = look.motion.blend(c.id) {
            color = mix_color(chip_color(b.from), color, b.t);
        }
        let weight = if on { 600 } else { 400 };
        p.text(
            clip_label(c.id),
            r,
            &text(14.0, weight, TextAlign::Center, scale),
            color,
        );
        if look.focus == Some(c.id) {
            focus_ring_around(p, r, radius, scale, look.dark);
        }
    }
}

/// The size info: "{0} seconds", "{0} x {1} px", the frame rate and the file size (or
/// "Size unknown", or
/// "…"), the numbers strong, flowing onto a second line.
fn size_info(
    p: &mut Painter<'_>,
    area: RectF,
    state: &GifPanelState,
    look: &ClipLook<'_>,
    scale: u32,
) {
    let t = theme(look.dark);
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let strong = text(12.0, 600, TextAlign::Start, scale);
    let plain = text(12.0, 400, TextAlign::Start, scale);
    let rate = if state.quality == 12 { 12 } else { 24 };
    // The size, or "…" while it is estimated, or "Size unknown" when that failed; "…"
    // cross-fades into the others.
    let fade = state.size_fade.clamp(0.0, 1.0);
    let size = state
        .bytes
        .map(format_size)
        .or_else(|| state.size_unknown.then(|| SIZE_UNKNOWN.to_owned()))
        .filter(|_| fade > 0.0);
    let pending = (size.is_none() || fade < 1.0).then_some("…");
    let items = [
        (state.seconds.to_string(), " seconds"),
        (format!("{} x {}", state.size.w, state.size.h), " px"),
        (rate.to_string(), " frames/second"),
        (size.clone().unwrap_or_else(|| "…".to_string()), ""),
    ];
    // "Size unknown" is words, not a number: plain, as the units.
    let unknown = state.bytes.is_none() && state.size_unknown;
    let (last_style, last_color) = if unknown {
        (&plain, t.icon_secondary)
    } else {
        (&strong, t.icon)
    };
    let line_h = px(INFO_LINE_DIP);
    let gap = px(INFO_GAP_DIP);
    let (mut x, mut line) = (area.left, 0u8);
    for (number, unit) in &items {
        let style = if unit.is_empty() { last_style } else { &strong };
        let nw = p.text_width(number, style).ceil();
        let uw = if unit.is_empty() {
            0.0
        } else {
            p.text_width(unit, &plain).ceil()
        };
        if x > area.left && x + nw + uw > area.right && line + 1 < INFO_LINES {
            x = area.left;
            line += 1;
        }
        let top = area.top + f32::from(line) * line_h;
        let r = RectF {
            left: x,
            top,
            right: area.right,
            bottom: top + line_h,
        };
        if unit.is_empty() && size.is_some() {
            // The last item, the size: over "…" while that fades out.
            if let Some(dots) = pending {
                p.opacity_within(r, 1.0 - fade, |p| p.text(dots, r, &strong, t.icon));
                p.opacity_within(r, fade, |p| p.text(number, r, style, last_color));
            } else {
                p.text(number, r, style, last_color);
            }
        } else {
            p.text(number, r, &strong, t.icon);
        }
        if !unit.is_empty() {
            p.text(unit, RectF { left: x + nw, ..r }, &plain, t.icon_secondary);
        }
        x += nw + uw + gap;
    }
}

/// The dialog's title, as Snipping Tool's.
pub const GIF_TOO_LONG_TITLE: &str = "Export the first 30 seconds to GIF";
/// The dialog's message, as Snipping Tool's.
pub const GIF_TOO_LONG_MESSAGE: &str =
    "Your GIF must be 30 seconds or less. Create a GIF using the first 30 seconds of your video.";

/// The too-long dialog: its title and message, then Continue (the accent) and Cancel.
const GIF_TOO_LONG: DialogContent = DialogContent {
    title: GIF_TOO_LONG_TITLE,
    message: GIF_TOO_LONG_MESSAGE,
    lines: 2,
    buttons: &[
        (ControlId::GifContinue, "Continue"),
        (ControlId::GifCancel, "Cancel"),
    ],
};

/// The too-long dialog centred in the clip window's client area `window` at
/// `scale_percent` ([`content_dialog`]).
pub fn gif_too_long_dialog(window: Rect, scale_percent: u32) -> Bar {
    content_dialog(window, scale_percent, &GIF_TOO_LONG)
}

/// Paints the too-long dialog `bar` ([`gif_too_long_dialog`]) over the window's client
/// area `window`, which it darkens ([`paint_content_dialog`]).
pub fn paint_gif_too_long_dialog(
    p: &mut Painter<'_>,
    bar: &Bar,
    window: Rect,
    look: &ClipLook<'_>,
) {
    paint_content_dialog(p, bar, window, &GIF_TOO_LONG, look);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_size_reads_kb_under_a_megabyte_else_mb() {
        assert_eq!(format_size(999_999), "977 KB");
        assert_eq!(format_size(1_572_864), "1.5 MB");
        assert_eq!(format_size(1_048_575), "1.0 MB");
    }

    #[test]
    fn width_chip_pill_position_interpolates_across_chips() {
        let r = |left, right| Rect {
            left,
            top: 10,
            right,
            bottom: 38,
        };
        let chips = [r(0, 100), r(102, 202), r(204, 304)];
        assert_eq!(chip_pill_rect(&chips, 0.0), Some(RectF::from(chips[0])));
        assert_eq!(chip_pill_rect(&chips, 1.0), Some(RectF::from(chips[1])));
        assert_eq!(chip_pill_rect(&chips, 2.0), Some(RectF::from(chips[2])));
        let mid = chip_pill_rect(&chips, 0.5);
        assert_eq!(
            mid,
            Some(RectF {
                left: 51.0,
                top: 10.0,
                right: 151.0,
                bottom: 38.0,
            })
        );
        let q = chip_pill_rect(&chips, 1.25);
        assert_eq!(
            q,
            Some(RectF {
                left: 127.5,
                top: 10.0,
                right: 227.5,
                bottom: 38.0,
            })
        );
    }
}
