//! The colour picker's magnifier and colour values: the 11 × 11 pixels around the pointer,
//! each a 12 DIP cell with a grid, the centre pixel outlined in black and white, and the
//! value under it.
//!
//! Layout is pure; [`paint_magnifier`] paints it.

use snip_geometry::{Bitmap, Point, Rect, RectF, Size, dip_to_px};

use super::ControlId;
use super::lens::paint_shadow;
use super::paint::theme;
use crate::painter::{Backdrop, Painter, TextAlign, TextStyle, UI_FONT};

/// How many pixels the magnifier shows across and down.
pub const MAGNIFIER_CELLS: u32 = 11;
/// One pixel's cell, in DIPs.
const ZOOM_DIP: f32 = 12.0;
/// The value's row under the cells, in DIPs.
const VALUE_ROW_DIP: f32 = 32.0;
/// Distance from the pointer to the magnifier's corner, across and down, in DIPs.
const OFFSET_DIP: f32 = 24.0;
/// Corner radius (OverlayCornerRadius), in DIPs.
const RADIUS_DIP: f32 = 8.0;
/// How far the magnifier's shadow reaches past it, in DIPs (8 down, blurred by 8), with
/// room.
pub(crate) const MAGNIFIER_REACH_DIP: f32 = 32.0;

/// How a colour's value is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorFormat {
    /// `#RRGGBB` ([`format_hex`]).
    #[default]
    Hex,
    /// `rgb(R, G, B)`.
    Rgb,
}

impl ColorFormat {
    /// `c` (`[b, g, r, a]`) written in this format.
    pub fn text(self, c: [u8; 4]) -> String {
        self.write(c, &mut [0; 24]).to_owned()
    }

    /// [`ColorFormat::text`] written into `buf`, with no allocation: the picker's bar
    /// writes its value at every frame while it follows the pointer. 24 bytes hold the
    /// longest, `rgb(255, 255, 255)`.
    pub fn write(self, c: [u8; 4], buf: &mut [u8; 24]) -> &str {
        use std::io::Write as _;
        let [b, g, r, _] = c;
        let mut rest = &mut buf[..];
        let _ = match self {
            ColorFormat::Hex => write!(rest, "#{r:02X}{g:02X}{b:02X}"),
            ColorFormat::Rgb => write!(rest, "rgb({r}, {g}, {b})"),
        };
        let len = 24 - rest.len();
        std::str::from_utf8(&buf[..len]).unwrap_or_default()
    }

    /// The control showing a value in this format.
    pub fn value_id(self) -> ControlId {
        match self {
            ColorFormat::Hex => ControlId::HexValue,
            ColorFormat::Rgb => ControlId::RgbValue,
        }
    }

    /// The format a format menu item or a value control stands for.
    pub fn of(id: ControlId) -> Option<ColorFormat> {
        match id {
            ControlId::FormatHex | ControlId::HexValue => Some(ColorFormat::Hex),
            ControlId::FormatRgb | ControlId::RgbValue => Some(ColorFormat::Rgb),
            _ => None,
        }
    }
}

/// `c` (`[b, g, r, a]`) as `#RRGGBB`, upper case (`ColorFormat/HEX/Preview`).
pub fn format_hex(c: [u8; 4]) -> String {
    ColorFormat::Hex.text(c)
}

/// A magnifier placed beside the pointer, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Magnifier {
    /// The whole panel: the cells, then the value's row.
    pub rect: Rect,
    /// Pixels shown across and down ([`MAGNIFIER_CELLS`]).
    pub cells: u32,
    /// The side of one pixel's cell, in physical pixels (12 DIPs).
    pub zoom: u32,
    /// The value's row at the bottom.
    pub value: Rect,
    /// The scale it was laid out at, in percent.
    pub scale_percent: u32,
}

impl Magnifier {
    /// The cells' square at the top.
    pub fn grid(&self) -> Rect {
        Rect {
            bottom: self.value.top,
            ..self.rect
        }
    }

    /// Where it paints, its shadow included.
    pub fn area(&self) -> Rect {
        let reach = dip_to_px(MAGNIFIER_REACH_DIP, self.scale_percent);
        let r = self.rect;
        r.grow(reach)
    }
}

/// The magnifier for the pointer at `at` on a monitor of `bounds` at `scale_percent`: its
/// corner 24 DIPs right of and below the pointer, flipped to the left or above where it
/// would not fit, and kept inside `bounds`. It never covers the pointer while `bounds`
/// has room for it on some side.
pub fn magnifier(at: Point, bounds: Rect, scale_percent: u32) -> Magnifier {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let zoom = px(ZOOM_DIP).max(1);
    let side = zoom * MAGNIFIER_CELLS as i32;
    let (w, h) = (side, side + px(VALUE_ROW_DIP));
    let off = px(OFFSET_DIP);
    let mut x = at.x + off;
    if x + w > bounds.right {
        x = at.x - off - w;
    }
    let mut y = at.y + off;
    if y + h > bounds.bottom {
        y = at.y - off - h;
    }
    let x = x.min(bounds.right - w).max(bounds.left);
    let y = y.min(bounds.bottom - h).max(bounds.top);
    Magnifier {
        rect: Rect {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        },
        cells: MAGNIFIER_CELLS,
        zoom: zoom as u32,
        value: Rect {
            left: x,
            top: y + side,
            right: x + w,
            bottom: y + h,
        },
        scale_percent,
    }
}

/// A magnifier with its cells, as the overlay shows it.
#[derive(Debug, Clone, Copy)]
pub struct MagnifierView<'a> {
    /// Where it is.
    pub magnifier: Magnifier,
    /// The pixels it shows.
    pub cells: &'a Bitmap,
    /// Its opacity while it fades in or out, 0.0 to 1.0.
    pub opacity: f32,
}

impl MagnifierView<'_> {
    /// Feeds what decides its pixels to `h`: where it is, what it shows, its opacity.
    pub fn hash_into(&self, h: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        self.magnifier.hash(h);
        self.cells.bgra.hash(h);
        self.opacity.to_bits().hash(h);
    }

    /// Paints the picker magnifier at its current opacity.
    pub fn paint(&self, p: &mut Painter<'_>, dark: bool, backdrop: &Backdrop) {
        let paint = |p: &mut Painter<'_>| {
            paint_magnifier(p, &self.magnifier, self.cells, dark, backdrop);
        };
        if self.opacity >= 1.0 {
            paint(p);
        } else if self.opacity > 0.0 {
            let area = RectF::from(self.magnifier.area());
            p.opacity_within(area, self.opacity, paint);
        }
    }
}

/// The [`MAGNIFIER_CELLS`]² pixels of `source` around `at`, `at` in the middle, as a
/// bitmap; `origin` is where `source`'s top-left pixel is (both in the same coordinates,
/// such as the virtual desktop's). Pixels outside `source` are transparent.
pub fn cells_around(source: &Bitmap, origin: Point, at: Point) -> Bitmap {
    let n = MAGNIFIER_CELLS;
    let mut out = Bitmap::new(Size { w: n, h: n });
    refresh_cells(source, origin, at, &mut out);
    out
}

/// Fills a magnifier bitmap as in [`cells_around`], returning whether its pixels changed.
pub fn refresh_cells(source: &Bitmap, origin: Point, at: Point, cells: &mut Bitmap) -> bool {
    const N: usize = MAGNIFIER_CELLS as usize;
    if cells.bgra.len() != N * N * 4 {
        return false;
    }
    let mut next = [0; N * N * 4];
    let (width, height) = (i64::from(source.size.w), i64::from(source.size.h));
    let n = i64::from(MAGNIFIER_CELLS);
    let x = i64::from(at.x) - i64::from(origin.x) - n / 2;
    let y = i64::from(at.y) - i64::from(origin.y) - n / 2;
    let left = x.max(0);
    let right = (x + n).min(width);
    if left < right {
        let bytes = ((right - left) * 4) as usize;
        for row in y.max(0)..(y + n).min(height) {
            let from = ((row * width + left) * 4) as usize;
            let to = (((row - y) * n + left - x) * 4) as usize;
            if let Some(row) = source.bgra.get(from..) {
                let count = bytes.min(row.len() & !3);
                next[to..to + count].copy_from_slice(&row[..count]);
            }
        }
    }
    if cells.bgra == next {
        return false;
    }
    cells.bgra.copy_from_slice(&next);
    true
}

/// Makes the magnifier's shadow at `scale_percent` in the `dark` or light theme and keeps
/// it in `backdrop` so the first picker frame makes none. Call it with the painter clipped to nothing.
pub(crate) fn prepare_magnifier(
    p: &mut Painter<'_>,
    scale_percent: u32,
    dark: bool,
    backdrop: &Backdrop,
) {
    let room = Rect {
        left: 0,
        top: 0,
        right: 1 << 16,
        bottom: 1 << 16,
    };
    let m = magnifier(Point { x: 0, y: 0 }, room, scale_percent);
    paint_shadow(p, m.rect, m.scale_percent, dark, backdrop);
}

/// Paints `m` with the pixels of `source` (an 11 × 11 bitmap from [`cells_around`]; its
/// centre pixel's value is shown as HEX): an opaque panel with the bars' shadow (kept in
/// `backdrop` between frames), each pixel a cell with a faint grid line at its right and
/// bottom, the centre cell outlined in black then white, and under the cells the colour as
/// a swatch and its value. A transparent pixel (off the screen) shows the panel.
pub fn paint_magnifier(
    p: &mut Painter<'_>,
    m: &Magnifier,
    source: &Bitmap,
    dark: bool,
    backdrop: &Backdrop,
) {
    let t = theme(dark);
    let scale = m.scale_percent;
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let r = RectF::from(m.rect);
    let radius = px(RADIUS_DIP);
    paint_shadow(p, m.rect, m.scale_percent, dark, backdrop);
    let line = px(1.0).max(1.0);
    let grid = RectF::from(m.grid());
    let zoom = m.zoom as f32;
    let centre = source.pixel(m.cells / 2, m.cells / 2).unwrap_or_default();
    p.clip_round_rect(r, radius, |p| {
        p.fill_rect(r, t.solid);
        for y in 0..m.cells {
            for x in 0..m.cells {
                let Some(c) = source.pixel(x, y).filter(|c| c[3] > 0) else {
                    continue;
                };
                let cell = RectF {
                    left: grid.left + x as f32 * zoom,
                    top: grid.top + y as f32 * zoom,
                    right: grid.left + (x + 1) as f32 * zoom,
                    bottom: grid.top + (y + 1) as f32 * zoom,
                };
                p.fill_rect(cell, [c[0], c[1], c[2], 0xff]);
            }
        }
        // Each cell has a faint inset line (14% black) along its right and bottom edges.
        let grid_line = [0, 0, 0, 0x24];
        for i in 1..=m.cells {
            let at = i as f32 * zoom;
            p.fill_rect(
                RectF {
                    left: grid.left + at - line,
                    right: grid.left + at,
                    ..grid
                },
                grid_line,
            );
            p.fill_rect(
                RectF {
                    top: grid.top + at - line,
                    bottom: grid.top + at,
                    ..grid
                },
                grid_line,
            );
        }
        // The centre pixel: 1 DIP of black at its edge, 2 DIPs of white inside it.
        let mid = (m.cells / 2) as f32;
        let cell = RectF {
            left: grid.left + mid * zoom,
            top: grid.top + mid * zoom,
            right: grid.left + (mid + 1.0) * zoom,
            bottom: grid.top + (mid + 1.0) * zoom,
        };
        p.stroke_rect(cell.grow(-line / 2.0), line, [0, 0, 0, 0xff]);
        p.stroke_rect(cell.grow(-2.0 * line), 2.0 * line, [0xff, 0xff, 0xff, 0xff]);
    });
    let value = RectF::from(m.value);
    // The value: a swatch and the centre pixel's HEX.
    let mid_y = ((value.top + value.bottom) / 2.0).round();
    let swatch_side = px(14.0);
    let swatch = RectF {
        left: value.left + px(10.0),
        top: mid_y - swatch_side / 2.0,
        right: value.left + px(10.0) + swatch_side,
        bottom: mid_y + swatch_side / 2.0,
    };
    if centre[3] > 0 {
        p.fill_round_rect(swatch, px(3.0), [centre[0], centre[1], centre[2], 0xff]);
        p.stroke_round_rect(
            swatch.grow(-line / 2.0),
            px(3.0) - line / 2.0,
            line,
            t.divider_strong,
        );
        let style = TextStyle {
            family: UI_FONT,
            size: px(12.0),
            weight: 400,
            align: TextAlign::Start,
        };
        let text = RectF {
            left: swatch.right + px(8.0),
            right: value.right - px(8.0),
            ..value
        };
        // A new value with each pixel the pointer crosses: laid out among the passing
        // texts, so the values gone by do not push the bars' labels out of those kept.
        p.text_passing(&format_hex(centre), text, &style, t.icon);
    }
    p.stroke_round_rect(r.grow(-line / 2.0), radius - line / 2.0, line, t.stroke);
}
