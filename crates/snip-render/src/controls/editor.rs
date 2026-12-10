//! The editor window's client area: the command row
//! spread across the window under Windows' own title bar, and the canvas with the picture.
//!
//! The command row is [`crate::markup_toolbar`]'s editor bar (or the crop bar), its
//! clusters moved apart: Undo and Redo at the left edge, the tools centred, Zoom, Save as,
//! Copy and More at the right edge. It has no panel: the window's Mica shows through.

use snip_draw::{BlurToolLook, ShapeKind, default_style};
use snip_geometry::{Monitor, MonitorId, Rect, RectF, dip_to_px};

use super::capture_bar::color_picker_bar;
use super::flyout::{Across, EDGE_MARGIN, FlyoutKind, flyout, place};
use super::layout::Metrics;
use super::magnifier::ColorFormat;
use super::paint::dividers;
use super::toast::{BAR_TOAST_GAP_DIP, HEIGHT_DIP as TOAST_HEIGHT_DIP};
use super::{Bar, Control, ControlId};
use crate::Painter;

/// Height of the command row, in DIPs.
pub const COMMAND_ROW_DIP: f32 = 48.0;
/// Space between the window's edges and the row's first and last buttons, in DIPs.
const EDGE_DIP: f32 = 8.0;
/// Space between the command row and what comes from it over the canvas (the colour
/// picker's bar, the toast), in DIPs.
const UNDER_ROW_DIP: f32 = 8.0;

/// LayerFillColorDefault, dark and light (`[b, g, r, a]`): the canvas over the Mica.
const LAYER_DARK: [u8; 4] = [0x3a, 0x3a, 0x3a, 0x4c];
const LAYER_LIGHT: [u8; 4] = [0xff, 0xff, 0xff, 0x80];
/// CardStrokeColorDefault, dark and light: the canvas's top edge.
const LAYER_STROKE_DARK: [u8; 4] = [0x00, 0x00, 0x00, 0x19];
const LAYER_STROKE_LIGHT: [u8; 4] = [0x00, 0x00, 0x00, 0x0f];
/// SurfaceStrokeColorDefault: the picture's edge.
const PICTURE_STROKE: [u8; 4] = [0x75, 0x75, 0x75, 0x66];
/// The picture's soft shadow: this many DIPs of rings, each this dark, moved down by
/// [`SHADOW_DROP_DIP`].
const SHADOW_DIP: f32 = 6.0;
const SHADOW_DARK: [u8; 4] = [0x00, 0x00, 0x00, 0x10];
const SHADOW_LIGHT: [u8; 4] = [0x00, 0x00, 0x00, 0x07];
const SHADOW_DROP_DIP: f32 = 2.0;
/// Outside the crop rectangle the picture is darkened by 50 %.
const CROP_DIM: [u8; 4] = [0x00, 0x00, 0x00, 0x80];

/// Which end of the row a button goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cluster {
    Left,
    Centre,
    Right,
}

fn cluster_of(id: ControlId) -> Cluster {
    match id {
        ControlId::Undo | ControlId::Redo => Cluster::Left,
        ControlId::Zoom
        | ControlId::SaveAs
        | ControlId::Copy
        | ControlId::More
        | ControlId::CropApply
        | ControlId::CropCancel => Cluster::Right,
        _ => Cluster::Centre,
    }
}

/// The left and right ends of `controls`' buttons, `(0, 0)` for none.
fn extent(controls: &[Control]) -> (i32, i32) {
    match (controls.first(), controls.last()) {
        (Some(a), Some(b)) => (a.rect.left, b.rect.right),
        _ => (0, 0),
    }
}

fn split(bar: &Bar) -> [Vec<Control>; 3] {
    let mut out: [Vec<Control>; 3] = Default::default();
    for c in &bar.controls {
        let i = match cluster_of(c.id) {
            Cluster::Left => 0,
            Cluster::Centre => 1,
            Cluster::Right => 2,
        };
        out[i].push(c.clone());
    }
    out
}

fn width_of(controls: &[Control]) -> i32 {
    let (a, b) = extent(controls);
    b - a
}

/// The narrowest window the command row of `bar` fits in: its three clusters a divider's
/// room apart, [`EDGE_DIP`] from the edges.
pub fn command_row_min_width(bar: &Bar) -> i32 {
    let m = Metrics::at(bar.scale_percent);
    let edge = dip_to_px(EDGE_DIP, bar.scale_percent);
    let parts = split(bar);
    let widths: i32 = parts.iter().map(|c| width_of(c)).sum();
    2 * edge + widths + 2 * m.divider_room()
}

/// The lowest client area the command row of `bar` (laid out by [`command_row`]) needs so
/// that each of its flyouts opens under its button with [`EDGE_MARGIN`] to spare, and the
/// colour picker's bar ([`editor_picker_bar`]) with its format menu, or with its toast under
/// it, fits under the row: in a window that low or lower, the shared placement never has to
/// move a flyout over its button or cut it off. The tallest is the pen's flyout (280 DIPs).
pub fn command_row_min_height(bar: &Bar) -> i32 {
    let scale = bar.scale_percent;
    let px = |dip: f32| dip_to_px(dip, scale);
    let bottom = bar
        .controls
        .iter()
        .map(|c| c.rect.bottom - bar.rect.top)
        .max()
        .unwrap_or_else(|| px(COMMAND_ROW_DIP));
    let anchor = Rect {
        left: 0,
        top: 0,
        right: px(40.0),
        bottom,
    };
    // Room enough below for any of them: where each goes then is its own height.
    let room = Rect {
        left: -10_000,
        top: 0,
        right: 10_000,
        bottom: 10_000,
    };
    let mut style = default_style();
    // The blur flyout is tallest with a slider.
    style.blur.look = BlurToolLook::Blur;
    let toast = px(BAR_TOAST_GAP_DIP) + px(TOAST_HEIGHT_DIP);
    [
        FlyoutKind::Pen,
        FlyoutKind::Highlighter,
        FlyoutKind::Eraser,
        FlyoutKind::Shapes(ShapeKind::Rectangle),
        FlyoutKind::Blur,
        FlyoutKind::OutlineColors,
        FlyoutKind::FillColors,
        FlyoutKind::Zoom,
        FlyoutKind::More {
            save: true,
            pin: true,
        },
        FlyoutKind::Redact {
            emails: true,
            phones: true,
        },
    ]
    .into_iter()
    .map(|kind| flyout(kind, anchor, room, scale, &style).rect.bottom)
    .chain({
        let picker = editor_picker_bar(room, scale, [0; 4], ColorFormat::Rgb, true);
        [picker.rect.bottom + toast, picker.menu.rect.bottom]
    })
    .map(|b| b + px(EDGE_MARGIN))
    .max()
    .unwrap_or(bottom)
}

/// The colour picker's bar in the editor's client area `client` at `scale` percent: the
/// overlay's bar ([`color_picker_bar`], the same controls, sizes, menu and look) for
/// `color`, `format` and `copy_on_click`, centred under the command row [`UNDER_ROW_DIP`]
/// below it, over the canvas, kept inside the window by the flyouts' rule
/// ([`EDGE_MARGIN`] from its edges).
pub fn editor_picker_bar(
    client: Rect,
    scale: u32,
    color: [u8; 4],
    format: ColorFormat,
    copy_on_click: bool,
) -> Bar {
    let px = |dip: f32| dip_to_px(dip, scale);
    let monitor = Monitor {
        id: MonitorId(0),
        bounds: client,
        scale_percent: scale,
        hdr: false,
    };
    let bar = color_picker_bar(&monitor, color, format, copy_on_click);
    let row = Rect {
        bottom: client.top + px(COMMAND_ROW_DIP),
        ..client
    };
    let size = (
        bar.rect.right - bar.rect.left,
        bar.rect.bottom - bar.rect.top,
    );
    let at = place(
        size,
        row,
        client,
        px(UNDER_ROW_DIP),
        px(EDGE_MARGIN),
        Across::Centred,
    );
    bar.translate(at.x - bar.rect.left, at.y - bar.rect.top)
}

/// `bar` (the compact editor or crop bar of [`crate::markup_toolbar`] or
/// [`crate::crop_toolbar`]) laid out as the command row of a window `width` pixels wide,
/// its top at 0: Undo and Redo [`EDGE_DIP`] from the left edge, the last cluster as far
/// from the right edge, the tools centred on the window, but never closer to either than a
/// divider's room. Each cluster keeps its own spacing and dividers; the row's rectangle is
/// the whole width, [`COMMAND_ROW_DIP`] high. Buttons' looks are kept.
pub fn command_row(bar: &Bar, width: i32) -> Bar {
    let scale = bar.scale_percent;
    let m = Metrics::at(scale);
    let edge = dip_to_px(EDGE_DIP, scale);
    let [left, centre, right] = split(bar);
    let (lw, cw, rw) = (width_of(&left), width_of(&centre), width_of(&right));
    let left_at = edge;
    let right_at = width - edge - rw;
    let lowest = left_at + lw + m.divider_room();
    let highest = right_at - m.divider_room() - cw;
    let centre_at = ((width - cw) / 2).min(highest).max(lowest);
    let height = dip_to_px(COMMAND_ROW_DIP, scale);
    let mut controls = Vec::with_capacity(bar.controls.len());
    for (part, at) in [(left, left_at), (centre, centre_at), (right, right_at)] {
        let (from, _) = extent(&part);
        for mut c in part {
            c.rect = c.rect.translate(at - from, -bar.rect.top);
            controls.push(c);
        }
    }
    Bar {
        rect: Rect {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        },
        controls,
        scale_percent: scale,
        mode: bar.mode,
        menu: bar.menu.clone(),
        menu_aside: bar.menu_aside.clone(),
        ink: bar.ink.clone(),
    }
}

/// The divider lines of a command row: between the groups inside each cluster only.
pub fn command_row_dividers(bar: &Bar) -> Vec<Rect> {
    dividers(bar, true)
        .into_iter()
        .map(|r| Rect {
            left: r.left.round() as i32,
            top: r.top.round() as i32,
            right: r.right.round() as i32,
            bottom: r.bottom.round() as i32,
        })
        .collect()
}

/// Paints the canvas `canvas` (the client area below the command row) in theme `dark` at
/// `scale` percent: the layer over the Mica with its 1-DIP top edge, and the soft shadow
/// of the picture shown at `picture`. The picture itself is painted after this.
pub fn paint_canvas(p: &mut Painter<'_>, canvas: Rect, picture: Rect, dark: bool, scale: u32) {
    let (layer, stroke, shadow) = if let Some(c) = crate::contrast::current() {
        // Window with a WindowText top edge, no shadow.
        (c.window, c.text, [0, 0, 0, 0])
    } else if dark {
        (LAYER_DARK, LAYER_STROKE_DARK, SHADOW_DARK)
    } else {
        (LAYER_LIGHT, LAYER_STROKE_LIGHT, SHADOW_LIGHT)
    };
    let c = RectF::from(canvas);
    p.fill_rect(c, layer);
    let line = (dip_to_px(1.0, scale) as f32).max(1.0);
    p.fill_rect(
        RectF {
            bottom: c.top + line,
            ..c
        },
        stroke,
    );
    let rings = if shadow[3] == 0 {
        0
    } else {
        dip_to_px(SHADOW_DIP, scale).max(1)
    };
    let drop = dip_to_px(SHADOW_DROP_DIP, scale) as f32;
    let r = RectF::from(picture);
    p.clip(c, |p| {
        for ring in 1..=rings {
            let by = ring as f32;
            let mut s = r.grow(by);
            s.top += drop;
            s.bottom += drop;
            p.fill_around(s, r, shadow);
        }
    });
}

/// Paints the picture's 1-DIP edge just outside `picture`.
pub fn paint_picture_edge(p: &mut Painter<'_>, picture: Rect, dark: bool, scale: u32) {
    let _ = dark;
    let w = (dip_to_px(1.0, scale) as f32).max(1.0);
    let r = RectF::from(picture);
    let edge = crate::contrast::current().map_or(PICTURE_STROKE, |c| c.text);
    p.fill_around(r.grow(w), r, edge);
}

/// Paints the crop tool over the picture shown at `picture`: the parts outside `crop`
/// darkened by half, and around `crop` the selection's look (white dashes, corner brackets,
/// side handles) at `scale` percent.
pub fn paint_crop(p: &mut Painter<'_>, picture: Rect, crop: Rect, scale: u32) {
    p.fill_around(RectF::from(picture), RectF::from(crop), CROP_DIM);
    crate::overlay::paint_selection_marks(p, crop, scale);
}

/// How far the crop's marks reach outside its rectangle, in pixels: what to repaint
/// around it when it changes.
pub fn crop_marks_reach(scale: u32) -> i32 {
    crate::overlay::selection_marks_reach(scale)
}
