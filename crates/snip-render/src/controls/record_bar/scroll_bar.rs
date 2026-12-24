//! The bar of a scrolling capture: the record bar's twin, in its place by the part, with its
//! row, its front slot and its accent button. The slot holds the picture's height so far
//! and who moves the page; the switch is Auto (on while Facet scrolls); then Cancel and the
//! accent Done where the record bar has Discard and Stop.

use snip_geometry::{Rect, RectF, dip_to_px};

use super::{
    HAIRLINE_OUTSIDE, LABELLED_DIP, MARK_DIP, PLAY_GLYPH, control, fitted_slot_px, recording_row,
    slot_mark_rect, slot_text_rect, slot_text_style,
};
use crate::controls::layout::BUTTON_DIP;
use crate::controls::paint::{
    BAR_RADIUS_DIP, Insides, acrylic_layers, contrast_surface, glyph, paint_bar_insides, theme,
};
use crate::controls::preview::Surface;
use crate::controls::{Bar, ControlId, ControlState, Motion};
use crate::painter::{ICON_FONT, Painter, TextAlign, TextStyle};

/// What Narrator calls the bar.
pub const SCROLL_BAR_NAME: &str = "Scrolling capture toolbar";
/// Done's label.
pub(crate) const DONE_LABEL: &str = "Done";
/// The mark in the slot: ScrollUpDown, the mode's icon.
const SCROLL_GLYPH: char = '\u{EC8F}';
/// Cancel's tooltip.
const CANCEL_SCROLLING: &str = "Cancel (Esc)";
/// Auto's tooltip while the user scrolls.
const LET_FACET_SCROLL: &str = "Let Facet scroll";

/// Who moves the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScrollWho {
    /// Facet scrolls.
    Facet,
    /// The user scrolls.
    Hand,
    /// By hand, and the next part did not line up: waiting for the user to scroll back.
    Waiting,
}

/// The scroll bar at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScrollBarState {
    /// The picture's height so far, physical pixels.
    pub height: u32,
    /// Who moves the page.
    pub who: ScrollWho,
    /// The tallest picture the run takes: the slot is fitted to it once, so the bar keeps
    /// its width for the whole run.
    pub max_height: u32,
}

/// `n` with a comma between its thousands: "12,480".
fn grouped(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// What the slot says: "12,480 px", then "by hand" or "waiting" after a middle dot.
pub fn scroll_slot_text(height: u32, who: ScrollWho) -> String {
    let px = grouped(height);
    match who {
        ScrollWho::Facet => format!("{px} px"),
        ScrollWho::Hand => format!("{px} px \u{B7} by hand"),
        ScrollWho::Waiting => format!("{px} px \u{B7} waiting"),
    }
}

/// The slot's width at `scale_percent`, in pixels: as wide as its widest text at the
/// tallest picture needs, so it never changes during a run.
pub fn scroll_slot_px(max_height: u32, scale_percent: u32) -> i32 {
    // Every digit measured as "0", as the record bar's time is.
    let digits: String = grouped(max_height)
        .chars()
        .map(|c| if c.is_ascii_digit() { '0' } else { c })
        .collect();
    let hand = format!("{digits} px \u{B7} by hand");
    let waiting = format!("{digits} px \u{B7} waiting");
    fitted_slot_px(&[&hand, &waiting], scale_percent)
}

/// The scroll bar for the part `zone`, kept inside `area` (the monitor's work area), at
/// `scale_percent`: the slot ([`ControlId::ScrollHeight`], never a button), the Auto switch
/// (checked while Facet scrolls; released, with the play glyph, while the user does),
/// Cancel, and Done with its label. Placed as the record bar is. Its menu is empty.
pub fn scroll_bar(zone: Rect, area: Rect, scale_percent: u32, state: &ScrollBarState) -> Bar {
    let slot = scroll_slot_px(state.max_height, scale_percent);
    let facet = state.who == ScrollWho::Facet;
    let mut auto = control(
        ControlId::ScrollAuto,
        if facet {
            ControlState::Checked
        } else {
            ControlState::Normal
        },
    );
    if !facet {
        auto.tooltip = LET_FACET_SCROLL;
        auto.icon = PLAY_GLYPH;
    }
    let mut cancel = control(ControlId::Close, ControlState::Normal);
    cancel.tooltip = CANCEL_SCROLLING;
    recording_row(
        (
            control(ControlId::ScrollHeight, ControlState::Disabled),
            slot,
        ),
        slot,
        vec![(auto, BUTTON_DIP)],
        vec![
            (cancel, BUTTON_DIP),
            (
                control(ControlId::ScrollDone, ControlState::Normal),
                LABELLED_DIP,
            ),
        ],
        (zone, area, scale_percent),
    )
}

/// What [`paint_scroll_bar`] paints.
#[derive(Debug, Clone, Copy)]
pub struct ScrollBarView<'a> {
    /// The bar, in the window's own coordinates.
    pub bar: &'a Bar,
    /// What it shows.
    pub state: &'a ScrollBarState,
    /// Windows' dark mode.
    pub dark: bool,
    /// The accent, `[b, g, r, a]`.
    pub accent: [u8; 4],
    /// What is behind the content.
    pub surface: Surface,
    /// The button with the keyboard focus.
    pub focus: Option<ControlId>,
    /// Hover and press blends of the buttons.
    pub motion: &'a Motion,
}

/// Paints the scroll bar in its own window: the surface as the record bar has it, the
/// buttons, and the slot's mark and text.
pub fn paint_scroll_bar(p: &mut Painter<'_>, view: &ScrollBarView<'_>) {
    let bar = view.bar;
    let scale = bar.scale_percent;
    let t = theme(view.dark);
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let r = RectF::from(bar.rect);
    let radius = px(BAR_RADIUS_DIP);
    if !contrast_surface(p, r, radius, scale) {
        match view.surface {
            Surface::System => acrylic_layers(p, r, radius, view.dark),
            Surface::SystemFlat => {}
            Surface::Solid => {
                p.fill_round_rect(r, radius, t.solid);
                let w = px(1.0).max(1.0);
                p.stroke_round_rect(r.grow(-w / 2.0), radius - w / 2.0, w, t.stroke);
            }
        }
    }
    paint_bar_insides(
        p,
        bar,
        &Insides {
            dark: view.dark,
            accent: view.accent,
            focus: view.focus,
            motion: view.motion,
            glyph_fade: None,
            mark_reach: None,
        },
    );
    let Some(slot) = bar
        .controls
        .iter()
        .find(|c| c.id == ControlId::ScrollHeight)
        .map(|c| RectF::from(c.rect))
    else {
        return;
    };
    let mark_style = TextStyle {
        family: ICON_FONT,
        size: px(MARK_DIP),
        weight: 400,
        align: TextAlign::Center,
    };
    glyph(
        p,
        SCROLL_GLYPH,
        slot_mark_rect(slot, scale),
        &mark_style,
        t.icon_secondary,
    );
    let text = scroll_slot_text(view.state.height, view.state.who);
    p.text(
        &text,
        slot_text_rect(slot, scale),
        &slot_text_style(scale),
        t.icon,
    );
}

/// The preview rail's width, in DIPs.
pub const SCROLL_RAIL_DIP: f32 = 4.0;
/// Its gap from the border, in DIPs.
pub const SCROLL_RAIL_GAP_DIP: f32 = 6.0;
/// The rail's track: a dark see-through line, which shows on light and on dark pages.
const RAIL_TRACK: [u8; 4] = [0x00, 0x00, 0x00, 0x73];
/// The frame round the stretch of the page in view.
const RAIL_VIEW: [u8; 4] = [0xff, 0xff, 0xff, 0xe6];
/// The shortest stretch drawn, in pixels.
const RAIL_MIN_PX: i32 = 3;

/// What the preview rail shows, in physical pixels of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScrollRail {
    /// The whole page's height.
    pub total: u32,
    /// Where on the page the picture begins.
    pub from: u32,
    /// The picture's height so far.
    pub joined: u32,
    /// The top of what the part shows now, on the page.
    pub view_top: u32,
    /// The part's height.
    pub view_height: u32,
    /// By hand, and the next part did not line up: the end of the joined part is marked,
    /// the place to scroll back to.
    pub waiting: bool,
}

/// Where the joined part and the view lie along a rail `length` pixels long: each as
/// `(start, end)` from the rail's top, at least [`RAIL_MIN_PX`] long and inside the rail.
pub fn scroll_rail_spans(rail: &ScrollRail, length: i32) -> ((i32, i32), (i32, i32)) {
    let total = f64::from(rail.total.max(1));
    let at = |px: u32| (f64::from(px) / total * f64::from(length)).round() as i32;
    let span = |start: u32, size: u32| {
        let a = at(start).clamp(0, (length - RAIL_MIN_PX).max(0));
        let b = at(start.saturating_add(size));
        (a, b.clamp(a + RAIL_MIN_PX, length.max(a + RAIL_MIN_PX)))
    };
    (
        span(rail.from, rail.joined),
        span(rail.view_top, rail.view_height),
    )
}

/// Paints the preview rail in `track` (a [`SCROLL_RAIL_DIP`] wide strip beside the part,
/// as tall as the part): the page as a dark line, the joined part of it in `accent`, a
/// light frame round the stretch in view and, while waiting, a tick across the rail at the
/// end of the joined part. The frame and the tick reach a rail's width past `track`.
pub fn paint_scroll_rail(
    p: &mut Painter<'_>,
    track: Rect,
    scale_percent: u32,
    accent: [u8; 4],
    rail: &ScrollRail,
) {
    let r = RectF::from(track);
    let width = r.right - r.left;
    let radius = width / 2.0;
    p.fill_round_rect(r, radius, RAIL_TRACK);
    let ((joined_top, joined_end), (view_top, view_end)) =
        scroll_rail_spans(rail, track.bottom - track.top);
    let stretch = |a: i32, b: i32| RectF {
        top: r.top + a as f32,
        bottom: r.top + b as f32,
        ..r
    };
    if rail.joined > 0 {
        p.fill_round_rect(stretch(joined_top, joined_end), radius, accent);
    }
    let view = stretch(view_top, view_end).grow(1.5);
    p.stroke_round_rect(view.grow(1.0), radius + 2.5, 1.0, HAIRLINE_OUTSIDE);
    p.stroke_round_rect(view, radius + 1.5, 1.0, RAIL_VIEW);
    if rail.waiting {
        let half = dip_to_px(2.0, scale_percent) as f32 / 2.0;
        let y = r.top + joined_end as f32;
        let tick = RectF {
            left: r.left - width,
            top: y - half,
            right: r.right + width,
            bottom: y + half,
        };
        p.fill_round_rect(tick, half, accent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rail is the page to scale: the joined part from where the picture began, the
    /// view where the part is now; a stretch too short to see is still drawn, inside the
    /// rail.
    #[test]
    fn the_rail_shows_the_joined_part_and_the_view_to_scale() {
        let rail = ScrollRail {
            total: 10_000,
            from: 1_000,
            joined: 3_000,
            view_top: 3_100,
            view_height: 900,
            waiting: false,
        };
        assert_eq!(scroll_rail_spans(&rail, 500), ((50, 200), (155, 200)));
        let tiny = ScrollRail {
            total: 1_000_000,
            from: 0,
            joined: 900,
            view_top: 999_100,
            view_height: 900,
            waiting: true,
        };
        assert_eq!(scroll_rail_spans(&tiny, 500), ((0, 3), (497, 500)));
    }

    #[test]
    fn the_slot_says_the_height_and_who_scrolls() {
        assert_eq!(scroll_slot_text(980, ScrollWho::Facet), "980 px");
        assert_eq!(scroll_slot_text(12_480, ScrollWho::Facet), "12,480 px");
        assert_eq!(
            scroll_slot_text(9_312, ScrollWho::Hand),
            "9,312 px \u{B7} by hand"
        );
        assert_eq!(
            scroll_slot_text(1_008_240, ScrollWho::Waiting),
            "1,008,240 px \u{B7} waiting"
        );
    }

    /// Slot, the Auto switch, Cancel, Done; Auto is checked only while Facet scrolls, and
    /// the bar keeps its rectangle whatever it shows.
    #[test]
    fn the_bar_has_auto_cancel_and_done_and_never_changes_width() {
        let zone = Rect {
            left: 400,
            top: 300,
            right: 1400,
            bottom: 900,
        };
        let area = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let state = |height, who| ScrollBarState {
            height,
            who,
            max_height: 30_000,
        };
        let auto = scroll_bar(zone, area, 100, &state(1200, ScrollWho::Facet));
        let ids: Vec<ControlId> = auto.controls.iter().map(|c| c.id).collect();
        assert_eq!(
            ids,
            [
                ControlId::ScrollHeight,
                ControlId::ScrollAuto,
                ControlId::Close,
                ControlId::ScrollDone
            ]
        );
        let switch = |bar: &Bar| {
            bar.controls
                .iter()
                .find(|c| c.id == ControlId::ScrollAuto)
                .map(|c| (c.state, c.tooltip))
        };
        assert_eq!(
            switch(&auto),
            Some((ControlState::Checked, "Pause scrolling"))
        );
        let hand = scroll_bar(zone, area, 100, &state(29_999, ScrollWho::Waiting));
        assert_eq!(
            switch(&hand),
            Some((ControlState::Normal, LET_FACET_SCROLL))
        );
        assert_eq!(auto.rect, hand.rect);
        assert!(area.intersect(&auto.rect) == Some(auto.rect));
    }
}
