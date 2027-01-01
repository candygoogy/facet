//! Placing bars and buttons. Pure.

use snip_geometry::{Monitor, Point, Rect, Size, dip_to_px};

use super::{Control, ControlId, Menu};

/// Bar height in DIPs.
pub(crate) const BAR_HEIGHT_DIP: f32 = 48.0;
/// Button width and height in DIPs.
pub(crate) const BUTTON_DIP: f32 = 40.0;
/// Space between buttons in DIPs.
pub(crate) const GAP_DIP: f32 = 2.0;
/// Width of the line between groups of buttons, in DIPs.
pub(crate) const DIVIDER_DIP: f32 = 1.0;
/// Extra space on each side of the line between groups, beyond the gap, in DIPs.
const DIVIDER_MARGIN_DIP: f32 = 3.0;
/// Padding of the track around the buttons of a switch group, in DIPs. Its buttons are
/// shorter by twice this.
pub(crate) const TRACK_PADDING_DIP: f32 = 2.0;

/// The sizes of a bar in physical pixels at one scale.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Metrics {
    pub(crate) height: i32,
    pub(crate) button: i32,
    pub(crate) gap: i32,
    pub(crate) divider: i32,
    pub(crate) divider_margin: i32,
    pub(crate) track_padding: i32,
}

impl Metrics {
    pub(crate) fn at(scale_percent: u32) -> Metrics {
        Metrics {
            height: dip_to_px(BAR_HEIGHT_DIP, scale_percent),
            button: dip_to_px(BUTTON_DIP, scale_percent),
            gap: dip_to_px(GAP_DIP, scale_percent),
            divider: dip_to_px(DIVIDER_DIP, scale_percent).max(1),
            divider_margin: dip_to_px(DIVIDER_MARGIN_DIP, scale_percent),
            track_padding: dip_to_px(TRACK_PADDING_DIP, scale_percent),
        }
    }

    /// The room a divider takes between two groups: a gap, a margin, the line, a margin
    /// and a gap.
    pub(crate) fn divider_room(&self) -> i32 {
        2 * (self.gap + self.divider_margin) + self.divider
    }

    /// Padding between the bar's edge and its buttons, the same on every side.
    fn padding(&self) -> i32 {
        (self.height - self.button) / 2
    }
}

/// A group of controls in a bar, each with its width in DIPs. A `track` group is a switch:
/// its buttons sit in a recessed track, [`TRACK_PADDING_DIP`] inside it on every side.
pub(crate) struct Group {
    pub(crate) controls: Vec<(Control, f32)>,
    pub(crate) track: bool,
}

pub(super) fn group(controls: Vec<(Control, f32)>) -> Group {
    Group {
        controls,
        track: false,
    }
}

pub(super) fn one_button(button: Control) -> Group {
    group(vec![(button, BUTTON_DIP)])
}

pub(super) fn top_row(groups: Vec<Group>, monitor: &Monitor) -> (Rect, Vec<Control>) {
    const TOP_DIP: f32 = 16.0;
    let b = monitor.bounds;
    let scale = monitor.scale_percent;
    let centre_x = b.left + (b.right - b.left) / 2;
    let top = b.top + dip_to_px(TOP_DIP, scale);
    row(groups, scale, centre_x, top)
}

/// Lays out `groups` of controls in a bar centred horizontally on `centre_x` with its top
/// at `top`. Sets each control's `rect` and returns the bar's rectangle. Groups are split
/// by a divider with a gap and a margin on each side; empty groups are left out.
pub(crate) fn row(
    groups: Vec<Group>,
    scale_percent: u32,
    centre_x: i32,
    top: i32,
) -> (Rect, Vec<Control>) {
    let m = Metrics::at(scale_percent);
    let groups: Vec<(Vec<(Control, i32)>, i32)> = groups
        .into_iter()
        .filter(|g| !g.controls.is_empty())
        .map(|g| {
            let inset = if g.track { m.track_padding } else { 0 };
            let controls = g
                .controls
                .into_iter()
                .map(|(c, w)| (c, dip_to_px(w, scale_percent)))
                .collect();
            (controls, inset)
        })
        .collect();
    let mut count = 0;
    let mut content = 0;
    for (group, inset) in &groups {
        count += group.len();
        let widths: i32 = group.iter().map(|(_, w)| w).sum();
        let gaps = group.len() as i32 - 1;
        content += widths + gaps * m.gap + 2 * inset;
    }
    let dividers = (groups.len() as i32 - 1).max(0);
    let width = 2 * m.padding() + content + dividers * m.divider_room();
    let left = centre_x - width / 2;
    let mut x = left + m.padding();
    let mut controls = Vec::with_capacity(count);
    for (g, (group, inset)) in groups.into_iter().enumerate() {
        if g > 0 {
            x += m.divider_room();
        }
        x += inset;
        let y = top + m.padding() + inset;
        for (i, (mut c, w)) in group.into_iter().enumerate() {
            if i > 0 {
                x += m.gap;
            }
            c.rect = Rect {
                left: x,
                top: y,
                right: x + w,
                bottom: y + m.button - 2 * inset,
            };
            x += w;
            controls.push(c);
        }
        x += inset;
    }
    let rect = Rect {
        left,
        top,
        right: left + width,
        bottom: top + m.height,
    };
    (rect, controls)
}

/// Space between the bar and the menu under it, in DIPs.
const MENU_OFFSET_DIP: f32 = 4.0;
/// Padding inside the menu around its items, in DIPs.
pub(crate) const MENU_PADDING_DIP: f32 = 4.0;
/// Height of a menu item, in DIPs.
const ITEM_HEIGHT_DIP: f32 = 36.0;
/// Space between menu items, in DIPs.
const ITEM_GAP_DIP: f32 = 2.0;
/// Width of the menu, in DIPs.
pub(crate) const MENU_WIDTH_DIP: f32 = 200.0;

/// The closed mode menu of `items` (their `rect`s are set here), its left edge lined up
/// with `bar`'s, its top just below it.
pub(crate) fn menu(items: Vec<Control>, bar: Rect, scale_percent: u32) -> Menu {
    menu_at(
        items,
        ControlId::ModeMenu,
        bar.left,
        bar.bottom,
        MENU_WIDTH_DIP,
        scale_percent,
    )
}

/// A closed menu of `items` for drop-down `button`, `width_dip` wide, its left edge at
/// `left`, its top just below `bar_bottom` (the items' `rect`s are set here).
pub(crate) fn menu_at(
    items: Vec<Control>,
    button: ControlId,
    left: i32,
    bar_bottom: i32,
    width_dip: f32,
    scale_percent: u32,
) -> Menu {
    let px = |dip| dip_to_px(dip, scale_percent);
    let pad = px(MENU_PADDING_DIP);
    let item_h = px(ITEM_HEIGHT_DIP);
    let item_gap = px(ITEM_GAP_DIP);
    let top = bar_bottom + px(MENU_OFFSET_DIP);
    let right = left + px(width_dip);
    let mut y = top + pad;
    let items: Vec<Control> = items
        .into_iter()
        .enumerate()
        .map(|(i, mut c)| {
            if i > 0 {
                y += item_gap;
            }
            c.rect = Rect {
                left: left + pad,
                top: y,
                right: right - pad,
                bottom: y + item_h,
            };
            y += item_h;
            c
        })
        .collect();
    Menu {
        rect: Rect {
            left,
            top,
            right,
            bottom: y + pad,
        },
        items,
        open: false,
        highlight: None,
        button,
        tool_keys: None,
    }
}

/// The top-left corner of a toolbar of `toolbar` size for `selection`, with `gap_px`
/// between them. Tries, in order: below the selection with right edges aligned; above it;
/// inside it at the bottom centre, `gap_px` above its bottom. The
/// toolbar always ends up wholly inside `monitor` when it fits there at all.
pub fn place_toolbar(selection: Rect, toolbar: Size, monitor: Rect, gap_px: i32) -> Point {
    let w = i32::try_from(toolbar.w).unwrap_or(i32::MAX);
    let h = i32::try_from(toolbar.h).unwrap_or(i32::MAX);
    let below = selection.bottom.saturating_add(gap_px);
    let above = selection.top.saturating_sub(gap_px).saturating_sub(h);
    let (x, y) = if below.saturating_add(h) <= monitor.bottom {
        (selection.right.saturating_sub(w), below)
    } else if above >= monitor.top {
        (selection.right.saturating_sub(w), above)
    } else {
        // The midpoint without overflow: it lies between two `i32`s.
        let centre = ((i64::from(selection.left) + i64::from(selection.right)) / 2) as i32;
        (
            centre.saturating_sub(w / 2),
            selection.bottom.saturating_sub(gap_px).saturating_sub(h),
        )
    };
    // Clamp into the monitor; `max` last, so the top-left stays inside if it is too big.
    Point {
        x: x.min(monitor.right.saturating_sub(w)).max(monitor.left),
        y: y.min(monitor.bottom.saturating_sub(h)).max(monitor.top),
    }
}

#[test]
fn laying_out_a_bar_allocates_only_the_final_control_list() {
    use super::{ControlState, capture_bar::control};
    use ControlId::*;

    let group = |ids: &[ControlId]| Group {
        controls: ids
            .iter()
            .map(|&id| (control(id, ControlState::Normal), BUTTON_DIP))
            .collect(),
        track: false,
    };
    let groups = vec![
        group(&[Select, Pen, Highlighter, Eraser, Shapes, AddText, Blur]),
        group(&[]),
        group(&[Undo, Redo]),
        group(&[Pin, Copy, Save, Discard]),
    ];
    let made = crate::allocations::during(|| {
        let (_, controls) = row(groups, 150, 500, 20);
        assert_eq!(controls.len(), 13);
    });
    assert_eq!(made, 1);
}
