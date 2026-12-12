//! The colour picker's magnifier and colour values: the 11 × 11 pixels around the pointer,
//! each a 12 DIP cell with a grid, the centre pixel outlined in black and white, and the
//! value under it.
//!
//! Layout is pure; [`paint_magnifier`] paints it.

use std::time::{Duration, Instant};

use snip_geometry::{Bitmap, Point, Rect, RectF, Size, dip_to_px};

use super::ControlId;
use super::paint::{shadow_layers, theme};
use crate::easing::decelerate;
use crate::painter::{Backdrop, Painter, TextAlign, TextStyle, UI_FONT};
use crate::renderer::Image;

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
    /// `rgb(R, G, B)` ([`format_rgb`]).
    Rgb,
}

impl ColorFormat {
    /// `c` (`[b, g, r, a]`) written in this format.
    pub fn text(self, c: [u8; 4]) -> String {
        match self {
            ColorFormat::Hex => format_hex(c),
            ColorFormat::Rgb => format_rgb(c),
        }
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
    let [b, g, r, _] = c;
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// `c` (`[b, g, r, a]`) as `rgb(R, G, B)` (`ColorFormat/RGB/Preview`).
pub fn format_rgb(c: [u8; 4]) -> String {
    let [b, g, r, _] = c;
    format!("rgb({r}, {g}, {b})")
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
        Rect {
            left: r.left - reach,
            top: r.top - reach,
            right: r.right + reach,
            bottom: r.bottom + reach,
        }
    }

    /// The same magnifier with its top-left corner at `left`, `top`.
    fn moved_to(&self, left: i32, top: i32) -> Magnifier {
        let (dx, dy) = (left - self.rect.left, top - self.rect.top);
        Magnifier {
            rect: self.rect.translate(dx, dy),
            value: self.value.translate(dx, dy),
            ..*self
        }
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

/// How long the magnifier takes to glide to the other side of the pointer when it flips
/// near a monitor's edge, on [`decelerate`] (167 ms).
pub const MAGNIFIER_FLIP: Duration = Duration::from_millis(snip_geometry::design::motion::FAST_MS);

/// The magnifier while selecting, placed as [`magnifier`] places it, but gliding over
/// [`MAGNIFIER_FLIP`] when it flips to the other side of the pointer instead of jumping.
/// Between flips it follows the pointer exactly, with no easing.
#[derive(Debug, Clone, Copy)]
pub struct MagnifierGlide {
    /// Windows' "Animation effects": without them a flip jumps.
    enabled: bool,
    /// Its offset from the pointer at the last placing, and its side then (right of the
    /// pointer, below it).
    last: Option<(Point, (bool, bool))>,
    /// A glide under way: the offset it started from, and when.
    glide: Option<(Point, Instant)>,
}

impl MagnifierGlide {
    /// No magnifier placed yet. `enabled` is Windows' "Animation effects" setting.
    pub const fn new(enabled: bool) -> MagnifierGlide {
        MagnifierGlide {
            enabled,
            last: None,
            glide: None,
        }
    }

    /// The magnifier went: the next one appears where [`magnifier`] puts it, with no glide.
    pub fn reset(&mut self) {
        self.last = None;
        self.glide = None;
    }

    /// The magnifier for the pointer at `at` at `now`: [`magnifier`]'s, but while it glides
    /// to a new side, on its way there (kept inside `bounds`).
    pub fn place(
        &mut self,
        at: Point,
        bounds: Rect,
        scale_percent: u32,
        now: Instant,
    ) -> Magnifier {
        let target = magnifier(at, bounds, scale_percent);
        let offset = Point {
            x: target.rect.left - at.x,
            y: target.rect.top - at.y,
        };
        let side = (offset.x >= 0, offset.y >= 0);
        if let Some((last, last_side)) = self.last
            && last_side != side
            && self.enabled
        {
            // From where it shows now: the glide's point if one runs (turning back halfway
            // starts from there), else where it was.
            let from = self.shown_offset(last, now).unwrap_or(last);
            self.glide = Some((from, now));
        }
        self.last = Some((offset, side));
        match self.shown_offset(offset, now) {
            None => target,
            Some(o) => {
                let (w, h) = (target.rect.width() as i32, target.rect.height() as i32);
                let x = (at.x + o.x).min(bounds.right - w).max(bounds.left);
                let y = (at.y + o.y).min(bounds.bottom - h).max(bounds.top);
                target.moved_to(x, y)
            }
        }
    }

    /// The offset shown at `now` while a glide to `offset` runs; `None` once over (or with
    /// none).
    fn shown_offset(&mut self, offset: Point, now: Instant) -> Option<Point> {
        let (from, since) = self.glide?;
        let t = now.saturating_duration_since(since).as_secs_f32() / MAGNIFIER_FLIP.as_secs_f32();
        if t >= 1.0 {
            self.glide = None;
            return None;
        }
        let k = decelerate(t);
        let lerp = |a: i32, b: i32| a + ((b - a) as f32 * k).round() as i32;
        Some(Point {
            x: lerp(from.x, offset.x),
            y: lerp(from.y, offset.y),
        })
    }

    /// Whether a glide still runs at `now`: frames are needed until it is over.
    pub fn running(&self, now: Instant) -> bool {
        self.glide
            .is_some_and(|(_, since)| now.saturating_duration_since(since) < MAGNIFIER_FLIP)
    }
}

/// Where a magnifier's cells come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cells<'a> {
    /// The 11 × 11 pixels in memory ([`cells_around`]): the colour picker's.
    Pixels(&'a Bitmap),
    /// The pixels around this point (virtual-desktop pixels) of the frozen picture the
    /// overlay paints over, copied by the graphics card as it paints: the magnifier while
    /// selecting, which reads nothing back.
    Picture(Point),
}

/// What the row under the cells reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Readout {
    /// The centre pixel's colour: a swatch and its HEX (the colour picker's).
    Colour,
    /// A pixel's place, "x, y" (the magnifier while selecting's: the pointer's).
    Position(Point),
}

/// The text of [`Readout::Position`]: "x, y".
pub fn position_text(at: Point) -> String {
    format!("{}, {}", at.x, at.y)
}

/// A magnifier with its cells, as the overlay shows it.
#[derive(Debug, Clone, Copy)]
pub struct MagnifierView<'a> {
    /// Where it is.
    pub magnifier: Magnifier,
    /// The pixels it shows.
    pub cells: Cells<'a>,
    /// What its row under the cells reads.
    pub readout: Readout,
    /// Its opacity while it fades in or out, 0.0 to 1.0.
    pub opacity: f32,
}

impl MagnifierView<'_> {
    /// Feeds what decides its pixels to `h`: where it is, what it shows, its opacity.
    pub fn hash_into(&self, h: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        self.magnifier.hash(h);
        match self.cells {
            Cells::Pixels(b) => b.bgra.hash(h),
            Cells::Picture(at) => at.hash(h),
        }
        self.readout.hash(h);
        self.opacity.to_bits().hash(h);
    }

    /// Paints it; `picture` is the frozen picture the overlay paints over and where its
    /// top-left pixel lies, for [`Cells::Picture`].
    pub fn paint(
        &self,
        p: &mut Painter<'_>,
        picture: Option<(&Image, Point)>,
        dark: bool,
        backdrop: &Backdrop,
    ) {
        let (m, cells, readout) = (&self.magnifier, self.cells, self.readout);
        let paint = |p: &mut Painter<'_>| {
            paint_loupe(p, m, cells, readout, picture, dark, backdrop);
        };
        if self.opacity >= 1.0 {
            paint(p);
        } else if self.opacity > 0.0 {
            let area = RectF::from(m.area());
            p.opacity_within(area, self.opacity, paint);
        }
    }
}

/// The [`MAGNIFIER_CELLS`]² pixels of `source` around `at`, `at` in the middle, as a
/// bitmap; `origin` is where `source`'s top-left pixel is (both in the same coordinates,
/// such as the virtual desktop's). Pixels outside `source` are transparent.
pub fn cells_around(source: &Bitmap, origin: Point, at: Point) -> Bitmap {
    let n = MAGNIFIER_CELLS;
    let half = (n / 2) as i32;
    let mut out = Bitmap::new(Size { w: n, h: n });
    let (sw, sh) = (source.size.w as i64, source.size.h as i64);
    for row in 0..n {
        let sy = i64::from(at.y) - i64::from(origin.y) + i64::from(row as i32 - half);
        if sy < 0 || sy >= sh {
            continue;
        }
        for col in 0..n {
            let sx = i64::from(at.x) - i64::from(origin.x) + i64::from(col as i32 - half);
            if sx < 0 || sx >= sw {
                continue;
            }
            let from = ((sy * sw + sx) * 4) as usize;
            let to = ((row * n + col) * 4) as usize;
            if let (Some(src), Some(dst)) = (
                source.bgra.get(from..from + 4),
                out.bgra.get_mut(to..to + 4),
            ) {
                dst.copy_from_slice(src);
            }
        }
    }
    out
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
    let cells = Cells::Pixels(source);
    paint_loupe(p, m, cells, Readout::Colour, None, dark, backdrop);
}

/// The magnifier's soft shadow, kept in `backdrop` (one picture per size and theme).
fn paint_shadow(p: &mut Painter<'_>, m: &Magnifier, dark: bool, backdrop: &Backdrop) {
    let scale = m.scale_percent;
    let radius = dip_to_px(RADIUS_DIP, scale) as f32;
    let layers = shadow_layers(theme(dark).shadow, scale);
    p.soft_shadow(backdrop, RectF::from(m.rect), radius, &layers, 1.0);
}

/// Makes the magnifier's shadow at `scale_percent` in the `dark` or light theme and keeps
/// it in `backdrop`, so the first frame that shows a magnifier (from the overlay's opening,
/// while selecting) makes none. Call it with the painter clipped to nothing.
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
    paint_shadow(p, &m, dark, backdrop);
}

/// [`paint_magnifier`] with its cells from `cells` (from `picture` for
/// [`Cells::Picture`]) and its row reading `readout`.
fn paint_loupe(
    p: &mut Painter<'_>,
    m: &Magnifier,
    cells: Cells<'_>,
    readout: Readout,
    picture: Option<(&Image, Point)>,
    dark: bool,
    backdrop: &Backdrop,
) {
    let t = theme(dark);
    let scale = m.scale_percent;
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let r = RectF::from(m.rect);
    let radius = px(RADIUS_DIP);
    paint_shadow(p, m, dark, backdrop);
    let line = px(1.0).max(1.0);
    let grid = RectF::from(m.grid());
    let zoom = m.zoom as f32;
    let centre = match cells {
        Cells::Pixels(source) => source.pixel(m.cells / 2, m.cells / 2).unwrap_or_default(),
        Cells::Picture(_) => [0; 4],
    };
    p.clip_round_rect(r, radius, |p| {
        p.fill_rect(r, t.solid);
        match (cells, picture) {
            (Cells::Pixels(source), _) => {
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
            }
            (Cells::Picture(at), Some((image, origin))) => {
                picture_cells(p, m, image, origin, at);
            }
            (Cells::Picture(_), None) => {}
        }
        // The grid: a faint dark line at each cell's right and bottom (CSS
        // `inset -1px -1px 0 rgb(0 0 0 / .14)`).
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
    if let Readout::Position(at) = readout {
        // Where the picker shows its colour: the pixel's place, centred.
        let style = TextStyle {
            family: UI_FONT,
            size: px(12.0),
            weight: 400,
            align: TextAlign::Center,
        };
        let text = RectF {
            left: value.left + px(8.0),
            right: value.right - px(8.0),
            ..value
        };
        p.text_passing(&position_text(at), text, &style, t.icon);
        p.stroke_round_rect(r.grow(-line / 2.0), radius - line / 2.0, line, t.stroke);
        return;
    }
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

/// Paints `m`'s cells from `image`, the frozen picture whose top-left pixel lies at
/// `origin`: the [`MAGNIFIER_CELLS`]² pixels around `at` (virtual-desktop pixels), each a
/// solid cell, in one scaled copy on the graphics card. Cells off the picture show the
/// panel.
fn picture_cells(p: &mut Painter<'_>, m: &Magnifier, image: &Image, origin: Point, at: Point) {
    let half = (m.cells / 2) as i32;
    let (n, zoom) = (m.cells as i32, m.zoom as i32);
    let size = image.size();
    // The cells' pixels in the picture, then the part of them the picture has.
    let want = Rect {
        left: at.x - origin.x - half,
        top: at.y - origin.y - half,
        right: at.x - origin.x - half + n,
        bottom: at.y - origin.y - half + n,
    };
    let whole = Rect {
        left: 0,
        top: 0,
        right: size.w as i32,
        bottom: size.h as i32,
    };
    let Some(src) = want.intersect(&whole) else {
        return;
    };
    let grid = m.grid();
    let dest = Rect {
        left: grid.left + (src.left - want.left) * zoom,
        top: grid.top + (src.top - want.top) * zoom,
        right: grid.left + (src.right - want.left) * zoom,
        bottom: grid.top + (src.bottom - want.top) * zoom,
    };
    p.bitmap_nearest(image, src, RectF::from(dest));
}
