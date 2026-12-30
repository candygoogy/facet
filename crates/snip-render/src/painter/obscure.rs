//! Blur and pixelate: what lies under a rectangle, hidden.
//!
//! What is under a blur is the picture and the objects before it; the drawing code
//! ([`crate::draw`]) paints those into a scratch bitmap and hands it here as an image.
//! Everything runs on the graphics card, only over the part of the rectangle that is shown
//! (and what that part reads), in picture pixels, so the look does not change with zoom.
//!
//! The input is copied into a bitmap of its own, with transparent pixels beyond, and the
//! result is divided by its own coverage (alpha) and made opaque, so nothing from past the
//! input (or past the picture's edge) comes in and the edges do not darken:
//!
//! - Blur: the picture is first averaged in blocks of [`blur_block`] pixels (Pixelate's own
//!   side at that strength) on a grid fixed to the picture, as Pixelate averages them; the
//!   block means are blurred (Direct2D's Gaussian, [`blur_block_sigma`] blocks) and blown up
//!   again smoothly (bicubic, the last step linear), so no block shows and what is saved
//!   never holds more than one value a block, whatever the strength. The blocks read the
//!   picture around the box too (the box grown by [`blur_reach`]). Moving the box moves no
//!   block, so the means are kept between frames ([`Means`]) and a box dragged averages only
//!   what it newly comes to. Inside the box it is fully blurred; in a band [`blur_feather`] wide outside it the blurred picture fades
//!   into the sharp one (an alpha ramp from 1 at the box to 0 at the band's outer edge, on
//!   smoothstep, round at the corners), so the edge melts into the picture. The band shows
//!   only blurred pixels over the sharp ones: it hides nothing less.
//! - Pixelate: each block of [`pixel_block`] pixels, aligned to the rectangle's top left,
//!   becomes the mean of its pixels inside the rectangle. Two box convolutions (across, then
//!   down) give every pixel the mean of the block-sized window around it; one pixel per
//!   block, the window that is the block, is copied out with nearest-neighbour sampling, and
//!   blown up again the same way.
//!
//! Intermediate results are 16-bit floating point, so a corner block cut down to one pixel
//! keeps its colour through the division.

use std::collections::VecDeque;

use snip_draw::{
    Blur, BlurLook, blur_block, blur_block_sigma, blur_feather, blur_margin_blocks, blur_reach,
    pixel_block,
};
use snip_geometry::{Point, Rect, RectF, Size};
use snip_win::WinError;
use windows::Win32::Foundation::E_UNEXPECTED;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_RECT_U, D2D_SIZE_U, D2D1_2DAFFINETRANSFORM_INTERPOLATION_MODE_CUBIC,
    D2D1_2DAFFINETRANSFORM_INTERPOLATION_MODE_LINEAR, D2D1_ALPHA_MODE_PREMULTIPLIED,
    D2D1_BORDER_MODE_SOFT, D2D1_COLOR_F, D2D1_COLORMATRIX_ALPHA_MODE_PREMULTIPLIED,
    D2D1_COMPOSITE_MODE, D2D1_COMPOSITE_MODE_BOUNDED_SOURCE_COPY, D2D1_COMPOSITE_MODE_SOURCE_COPY,
    D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE;
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1ColorMatrix, CLSID_D2D1ConvolveMatrix, CLSID_D2D1GaussianBlur,
    CLSID_D2D12DAffineTransform, D2D1_2DAFFINETRANSFORM_PROP_BORDER_MODE,
    D2D1_2DAFFINETRANSFORM_PROP_INTERPOLATION_MODE, D2D1_2DAFFINETRANSFORM_PROP_TRANSFORM_MATRIX,
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_BRUSH_PROPERTIES1,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_BRUSH_PROPERTIES, D2D1_BUFFER_PRECISION_16BPC_FLOAT, D2D1_COLORMATRIX_PROP_ALPHA_MODE,
    D2D1_COLORMATRIX_PROP_CLAMP_OUTPUT, D2D1_COLORMATRIX_PROP_COLOR_MATRIX,
    D2D1_CONVOLVEMATRIX_PROP_BORDER_MODE, D2D1_CONVOLVEMATRIX_PROP_DIVISOR,
    D2D1_CONVOLVEMATRIX_PROP_KERNEL_MATRIX, D2D1_CONVOLVEMATRIX_PROP_KERNEL_OFFSET,
    D2D1_CONVOLVEMATRIX_PROP_KERNEL_SIZE_X, D2D1_CONVOLVEMATRIX_PROP_KERNEL_SIZE_Y,
    D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_GAUSSIANBLUR_PROP_BORDER_MODE,
    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_INTERPOLATION_MODE,
    D2D1_INTERPOLATION_MODE_LINEAR, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_PROPERTY_PRECISION, D2D1_PROPERTY_TYPE,
    D2D1_PROPERTY_TYPE_BOOL, D2D1_PROPERTY_TYPE_ENUM, D2D1_PROPERTY_TYPE_FLOAT,
    D2D1_PROPERTY_TYPE_MATRIX_3X2, D2D1_PROPERTY_TYPE_MATRIX_5X4, D2D1_PROPERTY_TYPE_UINT32,
    D2D1_PROPERTY_TYPE_UNKNOWN, D2D1_PROPERTY_TYPE_VECTOR2, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
    D2D1_SPRITE_OPTIONS_CLAMP_TO_SOURCE_RECTANGLE, ID2D1Bitmap1, ID2D1BitmapBrush1, ID2D1Brush,
    ID2D1DeviceContext, ID2D1DeviceContext3, ID2D1Effect, ID2D1Image, ID2D1LinearGradientBrush,
    ID2D1RadialGradientBrush, ID2D1RectangleGeometry, ID2D1RenderTarget,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::core::{GUID, Interface};

use super::{Painter, rect};
use crate::renderer::tiles::{MAX_SIDE, within_one_bitmap};
use crate::renderer::win;

/// How many scratch bitmaps a target keeps for the next frame.
const KEEP: usize = 4;
/// How many blur results a target keeps for the next frames, at most: enough for a busy
/// drawing's blurs, so a frame that repaints much of it (a zoom, a scroll, an undo, a
/// stroke repainted whole) makes only the blurs that changed.
const KEEP_RESULTS: usize = 256;
/// The pixels of the kept results' bitmaps a target keeps at most (64 MB at four bytes a
/// pixel): the least recently used go past it. Kept only while the target lives, and
/// dropped by [`crate::Target::trim`].
const KEEP_RESULT_PIXELS: u64 = 16 * 1024 * 1024;
/// Scratch bitmaps are made in steps of this many pixels, so one serves sizes near it.
const STEP: u32 = 256;
/// A side larger than every kept bitmap's is made this much larger than the largest
/// (numerator, denominator): a blur dragged larger makes a few bitmaps, not one per
/// [`STEP`].
const GROW: (u32, u32) = (3, 2);
/// How many pictures' block means a target keeps ([`Means`]): the picture's own at a few
/// strengths, or the tiles of a tall one.
const KEEP_MEANS: usize = 4;
/// The side, in blocks, of the cells a picture's block means are worked out in: a box
/// dragged on works out the cells it comes to, once each.
const CELL: i32 = 8;
/// The picture pixels one sample of a blur's smooth enlargement stands for (it divides every
/// strength's block): bicubic to that size, linear the rest of the way, which looks the same
/// and costs a processor without a graphics card far less.
const FINE: i32 = 3;
/// How many stops approximate smoothstep in the feather band's gradients.
const FEATHER_STOPS: u16 = 9;

/// Cached per-band tight rectangle geometries for one `(box, width, shown)` tuple so
/// stationary/cached blur repaints allocate zero COM objects per frame.
struct FeatherGeos {
    key: (Rect, i32, Rect),
    sides: [Option<ID2D1RectangleGeometry>; 4],
    corners: [Option<ID2D1RectangleGeometry>; 4],
}

/// Reusable COM brushes and cached band geometries for [`Painter::feather_band`]: zero brush
/// COM allocations per blur per frame, and zero geometry allocations when the blur stays put,
/// while keeping exact tight per-band bounds (no giant fill rect or clip-stack flushes).
struct FeatherRes {
    bitmap: ID2D1BitmapBrush1,
    bitmap_brush: ID2D1Brush,
    linear: ID2D1LinearGradientBrush,
    radial: ID2D1RadialGradientBrush,
    geos: Option<FeatherGeos>,
}

/// The scratch bitmaps and effects a target keeps for blurs.
#[derive(Default)]
pub(crate) struct Scratch {
    free: Vec<ID2D1Bitmap1>,
    /// Reusable 16-bit float intermediate for [`pixelated`]'s horizontally decimated column means.
    horiz_f16: Option<ID2D1Bitmap1>,
    effects: Option<Effects>,
    /// Reusable brushes and fill geometry for [`Painter::feather_band`].
    feather: Option<FeatherRes>,
    /// Blur results kept between frames, most recently used last ([`Painter::keep_blur`]).
    results: VecDeque<Kept>,
    /// Allocated pixels of the result bitmaps, including any unused space.
    result_pixels: u64,
    /// Block means of the pictures blurs lie on, most recently used last.
    means: Vec<Means>,
    /// How many blur results were made: for tests that check they are kept.
    made: usize,
    /// How many scratch bitmaps were made: for tests.
    created: usize,
    /// How many drawings blew pixelations up: for tests.
    blown_up: usize,
    /// Whether pixelations are blown up by way of a strip, whatever is cheaper.
    #[cfg(test)]
    pub(crate) by_strip: Option<bool>,
}

/// A blur's result kept between frames: `key` names the blur and everything under it
/// (stamps, [`crate::draw`]), `under` is the picture under them, held so that no other
/// picture can take its place (and address) while the result is kept.
struct Kept {
    key: u64,
    under: Option<ID2D1Bitmap1>,
    result: Obscured,
}

/// The block means of a picture, one pixel a block, kept between frames: the blocks are
/// fixed to the picture, so a blur dragged, resized or shown again over the plain picture
/// reads the same ones. Worked out in cells of [`CELL`] blocks as blurs come to them.
struct Means {
    of: Averaged,
    /// The side of a block, and all the blocks there may be, in picture pixels.
    n: i32,
    blocks: Rect,
    bitmap: ID2D1Bitmap1,
    /// Which cells hold their blocks, row by row, `cols` a row.
    cols: i32,
    have: Vec<bool>,
}

/// What block means are kept of: the plain picture, or it with finished marks on it.
#[derive(Clone, PartialEq)]
pub(crate) struct Averaged {
    /// The picture (or its tile), held so that no other picture can take its place (and
    /// address) while its means are kept, and where its first pixel lies.
    pub picture: ID2D1Bitmap1,
    pub at: Point,
    /// The picture pixels there may be anything in.
    pub covers: Rect,
    /// The marks over it, as a hash of their stamps; `None` for the plain picture.
    pub marks: Option<u64>,
}

impl Averaged {
    /// The plain picture `picture`, its first pixel at `at`.
    pub(crate) fn plain(picture: &ID2D1Bitmap1, at: Point) -> Averaged {
        // SAFETY: a plain query on a live bitmap.
        let size = unsafe { picture.GetPixelSize() };
        Averaged {
            picture: picture.clone(),
            at,
            covers: Rect {
                left: at.x,
                top: at.y,
                right: at.x + size.width as i32,
                bottom: at.y + size.height as i32,
            },
            marks: None,
        }
    }
}

impl Means {
    /// The cells `input` touches that do not hold their blocks yet, a row of cells at a
    /// time, cut across so that each strip and the pixel round it ([`taken`]) fit one bitmap:
    /// `(row, first column, last column)`.
    fn missing(&self, input: Rect) -> Vec<(i32, i32, i32)> {
        let Some(wanted) = input.intersect(&self.blocks) else {
            return Vec::new();
        };
        let side = self.n * CELL;
        let cells = |a: i32, b: i32, from: i32| (a - from) / side..(b - from + side - 1) / side;
        let across = cells(wanted.left, wanted.right, self.blocks.left);
        let most = ((MAX_SIDE as i32 - 2) / side).max(1);
        cells(wanted.top, wanted.bottom, self.blocks.top)
            .filter_map(|row| {
                let mut gaps = across
                    .clone()
                    .filter(|col| !self.have[(row * self.cols + col) as usize]);
                let first = gaps.next()?;
                Some((row, first, gaps.next_back().unwrap_or(first)))
            })
            .flat_map(|(row, first, last)| {
                (first..=last)
                    .step_by(most as usize)
                    .map(move |from| (row, from, last.min(from + most - 1)))
            })
            .collect()
    }

    /// The picture pixels of the cells `first` to `last` of `row`.
    fn cells(&self, (row, first, last): (i32, i32, i32)) -> Option<Rect> {
        let side = self.n * CELL;
        let (left, top) = (self.blocks.left, self.blocks.top);
        Rect {
            left: left + first * side,
            top: top + row * side,
            right: left + (last + 1) * side,
            bottom: top + (row + 1) * side,
        }
        .intersect(&self.blocks)
    }
}

impl Scratch {
    /// Drops the free bitmaps; the effects stay.
    pub(crate) fn trim(&mut self) {
        self.free.clear();
        self.horiz_f16 = None;
        self.results.clear();
        self.result_pixels = 0;
        self.means.clear();
    }

    /// How many blur results were made.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn made(&self) -> usize {
        self.made
    }

    /// How many scratch bitmaps were made.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn created(&self) -> usize {
        self.created
    }

    /// How many pictures' block means are kept.
    #[cfg(test)]
    pub(crate) fn means_kept(&self) -> usize {
        self.means.len()
    }

    /// How many drawings blew pixelations up.
    #[cfg(test)]
    pub(crate) fn blown_up(&self) -> usize {
        self.blown_up
    }

    /// How many scratch bitmaps (free pool + cached blur results and block means + pixelate
    /// intermediate) are kept.
    #[cfg(feature = "test-support")]
    pub(crate) fn free_count(&self) -> usize {
        self.free.len()
            + self.results.len()
            + self.means.len()
            + usize::from(self.horiz_f16.is_some())
    }
}

#[derive(Clone)]
struct Effects {
    blur: ID2D1Effect,
    /// Blow a blur's block means up to the blocks' size: to a sample every [`FINE`] pixels,
    /// then to every pixel.
    enlarge: ID2D1Effect,
    finish: ID2D1Effect,
    across: ID2D1Effect,
    down: ID2D1Effect,
    opaque: ID2D1Effect,
}

/// A blur's result, ready for [`Painter::draw_obscured`]: `used` pixels of `bitmap` laid
/// over `dest` (picture pixels), showing only `shown`.
#[derive(Clone)]
pub(crate) struct Obscured {
    bitmap: ID2D1Bitmap1,
    used: Size,
    dest: Rect,
    shown: Rect,
    /// One bitmap pixel per block: always blown up pixel for pixel.
    blocks: bool,
    /// A blur's box and feather band width: outside the box, within the band, the result
    /// fades out.
    feather: Option<(Rect, f32)>,
    /// For one piece of a blur too long for one bitmap ([`pieces`]): what this piece draws.
    /// It holds more past each cut, and is drawn clipped (aliased) to this, so each target
    /// pixel comes from exactly one piece at any zoom.
    cut: Option<Rect>,
}

/// The side of the pieces a blur too long for one bitmap is worked out in, in picture
/// pixels, on a grid fixed to the picture: every painting that shows a piece works out all
/// of it, so neighbouring bands of a flattening get the same pixels.
const PIECE: i32 = 4096;
/// Picture pixels a piece holds past each cut: more than a target pixel reaches at 10 %, the
/// editor's least zoom.
const PIECE_OVERLAP: i32 = 64;

/// Whether bitmaps for the pixels `input` ([`input_area`]) stay within one bitmap's largest
/// side: its whole blocks reach up to a block further each way, and one pixel round them.
pub(crate) fn fits_one_bitmap(input: Rect) -> bool {
    const ROOM: u32 = 128;
    input.width() + ROOM <= MAX_SIDE && input.height() + ROOM <= MAX_SIDE
}

/// The pieces of a blur painting `paints` that `need` shows, each as the part it draws and
/// the part it works out (whatever of it shows).
pub(crate) fn pieces(paints: Rect, need: Rect) -> Vec<(Rect, Rect)> {
    let Some(seen) = paints.intersect(&need) else {
        return Vec::new();
    };
    let cells = |a: i32, b: i32| a.div_euclid(PIECE)..=(b - 1).div_euclid(PIECE);
    let mut out = Vec::new();
    for row in cells(seen.top, seen.bottom) {
        for col in cells(seen.left, seen.right) {
            let cell = Rect {
                left: col * PIECE,
                top: row * PIECE,
                right: (col + 1) * PIECE,
                bottom: (row + 1) * PIECE,
            };
            if let (Some(core), Some(held)) = (
                cell.intersect(&paints),
                grow(cell, PIECE_OVERLAP).intersect(&paints),
            ) {
                out.push((core, held));
            }
        }
    }
    out
}

impl Obscured {
    fn bitmap_pixels(&self) -> u64 {
        // SAFETY: a plain query on a live bitmap.
        let s = unsafe { self.bitmap.GetPixelSize() };
        u64::from(s.width) * u64::from(s.height)
    }

    /// This result as the piece drawing `cut` ([`pieces`]).
    pub(crate) fn cut_to(mut self, cut: Option<Rect>) -> Obscured {
        self.cut = cut;
        self
    }

    /// Gives the bitmap back to the target, for the next blur.
    pub(crate) fn release(self, p: &mut Painter<'_>) {
        p.give_back(self.bitmap);
    }
}

/// The most picture pixels one drawing blows a row or column of blocks up to. Direct2D's
/// software renderer steps through a bitmap in fixed point: some 2,000 pixels on, the
/// rounding of a step adds up to half a pixel and a block ends a row late.
const STRETCH: i32 = 1024;

/// The most target pixels of one drawing where the pixels' centres are not all half a pixel
/// from the blocks' edges (at a zoom, or moved by part of a pixel), for the same reason.
const STRETCH_ZOOMED: f32 = 512.0;

/// How near a pixel's centre may come to a block's edge, in blocks, before the renderer can
/// take the block past it: a graphics card finds its place in a bitmap to 1/256 of a pixel,
/// and the software renderer strays as far over [`STRETCH_ZOOMED`].
const NEAR_EDGE: f64 = 1.0 / 256.0;

/// Part of a row or column of blocks blown up by one drawing: what it shows and where it
/// goes, in picture pixels, and the blocks it takes, each from and to.
type Span = [(f32, f32); 3];

/// At 1:1 an ordinary pixelation needs just one drawing along each axis.
enum Spans {
    One(Span),
    Many(Vec<Span>),
}

impl Spans {
    fn as_slice(&self) -> &[Span] {
        match self {
            Self::One(span) => std::slice::from_ref(span),
            Self::Many(spans) => spans,
        }
    }
}

/// The drawings that blow the `count` blocks of side `n` from `start` on up along one axis,
/// for the part `inner`, the target at `scale` and `offset`. Each reaches a block past what
/// it shows, so that no edge is drawn softened at a zoom, and is moved by [`NEAR_EDGE`] when
/// that keeps all pixels' centres clear of its edges. When it does not, those pixels come
/// after it, each from its own block alone, as do the ones along the outer edges, which
/// nothing past them keeps from being drawn softened.
fn spans(
    (start, n, count): (i32, i32, i32),
    inner: (i32, i32),
    (scale, offset): (f32, f32),
) -> Spans {
    // Then no edge can be drawn softened either.
    let on_pixels = scale == 1.0 && offset.fract() == 0.0;
    let long = if on_pixels {
        STRETCH
    } else {
        STRETCH.min((STRETCH_ZOOMED / scale) as i32)
    };
    let step = (long / n).max(1);
    let (scale, offset) = (f64::from(scale), f64::from(offset));
    let near = NEAR_EDGE * f64::from(n) * scale;
    let place = |block: i32| (start + block * n) as f32;
    let picture = |target: i32| ((f64::from(target) - offset) / scale) as f32;
    // Where an edge is, counted from the centre of the target's first pixel; and the pixels
    // whose centres are within `reach` of a place.
    let at = |edge: i32| f64::from(start + edge * n) * scale + offset - 0.5;
    let close = |at: f64, reach: f64| (at - reach).ceil() as i32..=(at + reach).floor() as i32;
    let mut out = Vec::new();
    for first in (0..count).step_by(step as usize) {
        let end = (first + step).min(count);
        let shown = |from: f32, to: f32| {
            let from = from.max(place(first)).max(inner.0 as f32);
            let to = to.min(place(end)).min(inner.1 as f32);
            (from < to).then_some((from, to))
        };
        let Some(all) = shown(f32::MIN, f32::MAX) else {
            continue;
        };
        let clear = [0.0, -1.001 * near, 1.001 * near].into_iter().find(|by| {
            (first.max(1)..=end.min(count - 1)).all(|e| close(at(e) + by, near).is_empty())
        });
        let by = (clear.unwrap_or(0.0) / scale) as f32;
        let (a, b) = ((first - 1).max(0), (end + 1).min(count));
        let span = [all, (place(a) + by, place(b) + by), (a as f32, b as f32)];
        // All the blocks fit and no edge needs a separate drawing below.
        if first == 0 && end == count && on_pixels && clear.is_some() {
            return Spans::One(span);
        }
        out.push(span);
        for edge in first..=end {
            let reach = match (edge == 0 || edge == count, clear) {
                (true, _) if !on_pixels => 0.5 + near,
                (_, None) => near,
                (_, Some(_)) => continue,
            };
            for px in close(at(edge), reach) {
                let block = (edge - i32::from(f64::from(px) < at(edge))).clamp(0, count - 1);
                if let Some(shown) = shown(picture(px), picture(px + 1)) {
                    let dest = (picture(px - 1), picture(px + 2));
                    out.push([shown, dest, (block as f32, (block + 1) as f32)]);
                }
            }
        }
    }
    Spans::Many(out)
}

/// The picture pixels `b` covers: its rectangle rounded outwards. `None` when empty.
pub(crate) fn pixel_rect(b: &Blur) -> Option<Rect> {
    let out = b.rect.whole_pixels();
    (!out.is_empty()).then_some(out)
}

/// The picture pixels `b` paints: its [`pixel_rect`] and, for a blur, its feather band
/// around it. `None` when empty.
pub(crate) fn paint_rect(b: &Blur) -> Option<Rect> {
    let r = pixel_rect(b)?;
    Some(match b.look {
        BlurLook::Blur => grow(r, blur_feather(b.strength) as i32),
        BlurLook::Pixelate => r,
    })
}

/// The picture pixels `b` may read: a blur's box grown by its reach (clamped to the
/// picture by what holds it: transparent past it), a pixelation's box.
fn read_rect(b: &Blur, rect: Rect) -> Rect {
    match b.look {
        BlurLook::Blur => grow(rect, blur_reach(b.strength) as i32),
        BlurLook::Pixelate => rect,
    }
}

fn grow(r: Rect, by: i32) -> Rect {
    Rect {
        left: r.left - by,
        top: r.top - by,
        right: r.right + by,
        bottom: r.bottom + by,
    }
}

/// The pixels of what is under `b` that its pixels in `out` (inside its [`paint_rect`];
/// `rect` is its [`pixel_rect`]) are made from.
pub(crate) fn input_area(b: &Blur, rect: Rect, out: Rect) -> Option<Rect> {
    let out = out.intersect(&paint_rect(b)?)?;
    let wanted = match b.look {
        BlurLook::Blur => {
            let n = blur_block_side(b);
            let margin = n * blur_margin_blocks(b.strength) as i32;
            grid(PICTURE_GRID, grow(out, margin), n)
        }
        BlurLook::Pixelate => grid(rect, out, block(b)),
    };
    wanted.intersect(&read_rect(b, rect))
}

fn block(b: &Blur) -> i32 {
    i32::try_from(pixel_block(b.strength)).unwrap_or(1).max(1)
}

/// The side of the blocks blur `b` averages first ([`blur_block`]).
fn blur_block_side(b: &Blur) -> i32 {
    i32::try_from(blur_block(b.strength)).unwrap_or(1).max(1)
}

/// What a blur's blocks are aligned to: the picture's top left, so moving a box moves no
/// block and two boxes over one place average the same blocks.
const PICTURE_GRID: Rect = Rect {
    left: 0,
    top: 0,
    right: 0,
    bottom: 0,
};

/// The whole blocks of side `n` (aligned to `rect`'s top left) that `out` touches.
fn grid(rect: Rect, out: Rect, n: i32) -> Rect {
    let down = |v: i32, from: i32| from + (v - from).div_euclid(n) * n;
    let up = |v: i32, from: i32| from + (v - from + n - 1).div_euclid(n) * n;
    Rect {
        left: down(out.left, rect.left),
        top: down(out.top, rect.top),
        right: up(out.right, rect.left),
        bottom: up(out.bottom, rect.top),
    }
}

/// Hides what `under` holds (its pixel 0, 0 at picture pixel `at`) inside `b`, for the
/// pixels `out` (picture pixels): the result, to draw with [`Painter::draw_obscured`].
/// `under` must hold the pixels [`input_area`] names, or with `keep`, what the block means
/// kept from frame to frame are of, those [`Painter::means_missing`] names (`None` when it
/// names none). With `out`: whether the result is kept ([`Painter::keep_blur`]). `None` when
/// there is nothing to show, or on an error (reported by [`Painter::finish`]).
pub(crate) fn paint_obscured(
    p: &mut Painter<'_>,
    under: Option<&ID2D1Image>,
    at: Point,
    b: &Blur,
    (out, kept): (Rect, bool),
    keep: Option<&Averaged>,
) -> Option<Obscured> {
    let rect = pixel_rect(b)?;
    let out = out.intersect(&paint_rect(b)?)?;
    let input = input_area(b, rect, out)?;
    let fx = p.effects()?;
    p.settle_filtered()?;
    let made = match b.look {
        BlurLook::Blur => blurred(p, &fx, under, at, b, input, (out, kept), keep).map(|o| {
            o.map(|mut o| {
                o.feather = Some((rect, blur_feather(b.strength)));
                o
            })
        }),
        BlurLook::Pixelate => match under {
            Some(under) => pixelated(p, &fx, under, at, block(b), rect, input, (out, kept)),
            None => Err(E_UNEXPECTED.into()),
        },
    };
    p.target.res.scratch.made += 1;
    match made {
        Ok(o) => o,
        Err(e) => {
            p.fail(win("render: blur")(e));
            None
        }
    }
}

/// The pixels `input` of `under` (its pixel 0, 0 at `at`) for `fx.across` to read, in a
/// bitmap with nothing else in it, which holds the whole blocks `g` and a pixel round them;
/// and the picture pixel it starts at. To give back after ([`Painter::give_back`]). `None`
/// when it could not be made (reported by [`Painter::finish`]).
///
/// A bitmap and not the crop effect: where a block reaches past a crop, Direct2D's software
/// renderer now and then read memory left from an earlier drawing instead of nothing, and
/// the whole block came out black.
fn taken(
    p: &mut Painter<'_>,
    fx: &Effects,
    under: &ID2D1Image,
    at: Point,
    input: Rect,
    g: Rect,
) -> Option<(ID2D1Bitmap1, Point)> {
    let around = grow(g, 1);
    let own = p.scratch(around.size())?;
    let origin = out_origin(around);
    let src = rect(RectF::from(input.translate(-at.x, -at.y)));
    let to = (
        (input.left - origin.x) as f32,
        (input.top - origin.y) as f32,
    );
    let drawn = p.paint_bitmap(&own, Point { x: 0, y: 0 }, |ctx| {
        draw_part(ctx, under, src, D2D1_COMPOSITE_MODE_SOURCE_OVER, to);
    });
    if !drawn {
        p.give_back(own);
        return None;
    }
    // SAFETY: plain call on a live effect with a bitmap of its device; [`put_back`] detaches
    // it.
    unsafe { fx.across.SetInput(0, &own, false) };
    Some((own, origin))
}

/// Gives the bitmap of [`taken`] back, which the effects then hold no more.
fn put_back(p: &mut Painter<'_>, fx: &Effects, own: ID2D1Bitmap1) {
    // SAFETY: plain call on a live effect.
    unsafe { fx.across.SetInput(0, None::<&ID2D1Image>, false) };
    p.give_back(own);
}

/// The part of `fx.blur`'s output that `fx.enlarge` reads for the pixels `part` (counted
/// from the first mean's block of side `n`), as `fx.enlarge`'s input from a cleared bitmap;
/// and `part` counted from that bitmap's first block. `None` when it could not be made
/// (reported by [`Painter::finish`]).
///
/// Read straight from the blur, a sample past what Direct2D works out of it comes from the
/// rest of Direct2D's own temporary bitmap. Its software renderer does not clear that: now
/// and then it held values that are not numbers, and the blur came out black there.
fn blur_alone(
    p: &mut Painter<'_>,
    fx: &Effects,
    n: i32,
    part: Rect,
) -> windows::core::Result<Option<Rect>> {
    /// Blocks more each way than `part` lies on: `fx.enlarge` reads up to three of them, and
    /// the blur's own last one may be wrong for the same reason.
    const ROUND: i32 = 6;
    let read = Rect {
        left: part.left.div_euclid(n) - ROUND,
        top: part.top.div_euclid(n) - ROUND,
        right: (part.right - 1).div_euclid(n) + 1 + ROUND,
        bottom: (part.bottom - 1).div_euclid(n) + 1 + ROUND,
    };
    let Some(own) = p.scratch_f16(read.size()) else {
        return Ok(None);
    };
    // SAFETY: a plain call on a live effect.
    let blur = unsafe { fx.blur.GetOutput()? };
    // Not as [`draw_part`]: a part that begins outside the image is put down moved.
    let drawn = p.offscreen(&own, out_origin(read), |p| {
        p.clip(RectF::from(read), |p| {
            let ctx = &p.target.res.ctx;
            draw_image(ctx, &blur, Point { x: 0, y: 0 }, out_origin(read));
        });
    });
    // Without the flush `fx.enlarge` reads the bitmap before the blur is in it.
    // SAFETY: plain calls on a context that is drawing and on a live effect with a bitmap of
    // its device, detached after the drawing.
    unsafe {
        p.target.res.ctx.Flush(None, None)?;
        fx.enlarge.SetInput(0, &own, false);
    }
    Ok(drawn.then(|| part.translate(-read.left * n, -read.top * n)))
}

/// Blur `b` for the pixels `out`: the blocks of `input` (whole blocks of the picture's grid)
/// averaged, those means blurred, then blown up smoothly to the blocks' size into `out`. Only the block means reach the result. With `keep` they are kept.
#[allow(clippy::too_many_arguments, reason = "one blur's full description")]
fn blurred(
    p: &mut Painter<'_>,
    fx: &Effects,
    under: Option<&ID2D1Image>,
    at: Point,
    b: &Blur,
    input: Rect,
    (out, kept): (Rect, bool),
    keep: Option<&Averaged>,
) -> windows::core::Result<Option<Obscured>> {
    let n = blur_block_side(b);
    // The means, one pixel a block, and the picture pixel their first block starts at.
    let (means, from) = if let Some(of) = keep {
        let Some(found) = kept_means(p, fx, under, at, of, n, input)? else {
            return Ok(None);
        };
        found
    } else {
        let under = under.ok_or(E_UNEXPECTED)?;
        let Some(small) = p.scratch(blocks_in(input, n)) else {
            return Ok(None);
        };
        set_windows(fx, n)?;
        if !strip_means(p, fx, (under, at), n, input, input, true, &small, None)? {
            p.give_back(small);
            return Ok(None);
        }
        (small, out_origin(input))
    };
    set_float(
        &fx.blur,
        D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0,
        blur_block_sigma(b.strength),
    )?;
    set(
        &fx.enlarge,
        D2D1_2DAFFINETRANSFORM_PROP_TRANSFORM_MATRIX.0,
        D2D1_PROPERTY_TYPE_MATRIX_3X2,
        &floats6(&[(n / FINE) as f32, 0.0, 0.0, (n / FINE) as f32, 0.0, 0.0]),
    )?;
    // Each mean is weighted by how much of the block there is: past the picture there is
    // nothing, and the division by coverage, last, takes that out.
    // SAFETY: plain calls on live effects of one device; the means bitmap is detached below.
    let image = unsafe {
        fx.blur.SetInput(0, &means, false);
        fx.enlarge.SetInput(0, &fx.blur.GetOutput()?, false);
        fx.finish.SetInput(0, &fx.enlarge.GetOutput()?, false);
        fx.opaque.SetInput(0, &fx.finish.GetOutput()?, false);
        fx.opaque.GetOutput()?
    };
    let used = out.size();
    let part = out.translate(-from.x, -from.y);
    let part = if p.target.dev.software {
        blur_alone(p, fx, n, part)
    } else {
        Ok(Some(part))
    };
    let bitmap = p.scratch_for_result(used, kept);
    let read = part.as_ref().ok().copied().flatten();
    let drawn = bitmap.as_ref().zip(read).is_some_and(|(bitmap, part)| {
        p.paint_bitmap(bitmap, Point { x: 0, y: 0 }, |ctx| {
            draw_part(
                ctx,
                &image,
                rect(RectF::from(part)),
                D2D1_COMPOSITE_MODE_SOURCE_OVER,
                (0.0, 0.0),
            );
        })
    });
    // SAFETY: detach the bitmaps so the effect graph does not keep them.
    unsafe {
        fx.blur.SetInput(0, None::<&ID2D1Image>, false);
        fx.enlarge.SetInput(0, None::<&ID2D1Image>, false);
    }
    if keep.is_none() {
        p.give_back(means);
    }
    let Some(bitmap) = bitmap else {
        return part.and(Ok(None));
    };
    if !drawn {
        p.give_back(bitmap);
        return part.and(Ok(None));
    }
    Ok(Some(Obscured {
        bitmap,
        used,
        dest: out,
        shown: out,
        blocks: false,
        feather: None,
        cut: None,
    }))
}

/// The whole cells of block means of `of` that blur `b` reads for the pixels `input`: what
/// is averaged when none are kept. `None` when it reads none.
pub(crate) fn cells_around(of: &Averaged, b: &Blur, input: Rect) -> Option<Rect> {
    let n = blur_block_side(b);
    let blocks = grid(PICTURE_GRID, of.covers, n);
    grid(blocks, input.intersect(&blocks)?, n * CELL).intersect(&blocks)
}

/// How many blocks of side `n` the whole blocks `area` are, across and down.
fn blocks_in(area: Rect, n: i32) -> Size {
    Size {
        w: area.width() / n as u32,
        h: area.height() / n as u32,
    }
}

/// The kept block means of `of`, those of `input` worked out from `under` (its pixel 0, 0
/// at `at`), and the picture pixel the first block starts at. `None` when a bitmap could not
/// be made (reported by [`Painter::finish`]).
fn kept_means(
    p: &mut Painter<'_>,
    fx: &Effects,
    under: Option<&ID2D1Image>,
    at: Point,
    of: &Averaged,
    n: i32,
    input: Rect,
) -> windows::core::Result<Option<(ID2D1Bitmap1, Point)>> {
    let kept = &mut p.target.res.scratch.means;
    let found = kept
        .iter()
        .position(|m| m.n == n && m.of == *of)
        .map(|i| kept.remove(i));
    let mut means = if let Some(m) = found {
        m
    } else {
        let blocks = grid(PICTURE_GRID, of.covers, n);
        let held = blocks_in(blocks, n);
        let Some(bitmap) = p.scratch(held) else {
            return Ok(None);
        };
        // Cleared: the bitmap may be larger than the blocks, and holds none yet.
        if !p.paint_bitmap(&bitmap, Point { x: 0, y: 0 }, |_| {}) {
            p.give_back(bitmap);
            return Ok(None);
        }
        let cells = |blocks: u32| blocks.div_ceil(CELL as u32);
        Means {
            of: of.clone(),
            n,
            blocks,
            bitmap,
            cols: cells(held.w) as i32,
            have: vec![false; cells(held.w) as usize * cells(held.h) as usize],
        }
    };
    match fill_means(p, fx, under, at, &mut means, input) {
        Ok(true) => {}
        other => {
            p.give_back(means.bitmap);
            return other.map(|_| None);
        }
    }
    let found = (means.bitmap.clone(), out_origin(means.blocks));
    let kept = &mut p.target.res.scratch.means;
    kept.push(means);
    if kept.len() > KEEP_MEANS {
        let old = kept.remove(0);
        p.give_back(old.bitmap);
    }
    Ok(Some(found))
}

/// Works out the cells of `means` that `input` touches and that it does not hold yet, from
/// `under` (its pixel 0, 0 at `at`). False when it could not.
fn fill_means(
    p: &mut Painter<'_>,
    fx: &Effects,
    under: Option<&ID2D1Image>,
    at: Point,
    means: &mut Means,
    input: Rect,
) -> windows::core::Result<bool> {
    let n = means.n;
    // A row of cells at a time: whatever the box, no pass needs a large bitmap.
    for gap in means.missing(input) {
        let Some(part) = means.cells(gap) else {
            continue;
        };
        let under = under.ok_or(E_UNEXPECTED)?;
        set_windows(fx, n)?;
        let (row, first, last) = gap;
        let to = (first * CELL, row * CELL);
        if !strip_means(
            p,
            fx,
            (under, at),
            n,
            part,
            part,
            true,
            &means.bitmap,
            Some(to),
        )? {
            return Ok(false);
        }
        for col in first..=last {
            means.have[(row * means.cols + col) as usize] = true;
        }
    }
    Ok(true)
}

/// The mean of each block of side `n` (aligned to `rect`'s top left) that `out` touches, one
/// pixel a block: of the block's pixels in `input`, opaque.
#[allow(clippy::too_many_arguments, reason = "one blur's full description")]
fn pixelated(
    p: &mut Painter<'_>,
    fx: &Effects,
    under: &ID2D1Image,
    at: Point,
    n: i32,
    rect: Rect,
    input: Rect,
    (out, kept): (Rect, bool),
) -> windows::core::Result<Option<Obscured>> {
    set_windows(fx, n)?;
    let g = grid(rect, out, n);
    /// Minimum full pixelate rectangle area (in pixels) to use the two-pass strip-decimated
    /// pipeline instead of shading a full-resolution `means` scratch bitmap. Chosen by the
    /// object's own `rect` (never the dirty tile `out`) so partial repaints and full flattens
    /// always take the same pipeline (cropped intermediate sampling can still differ by at most
    /// one channel level on half-integer ties, matching the pre-existing `means` path).
    const DECIMATE_PIXELS: u64 = 16_384;

    let (bw, bh) = (g.width() / n as u32, g.height() / n as u32);
    let area = u64::from(rect.width()) * u64::from(rect.height());
    if area <= DECIMATE_PIXELS || n <= 1 {
        // Small boxes have few pixels and favour one effect-graph draw over `bw + bh` strips.
        let Some((own, own_at)) = taken(p, fx, under, at, input, g) else {
            return Ok(None);
        };
        // SAFETY: plain calls on live effects of one device.
        let image = unsafe {
            fx.down.SetInput(0, &fx.across.GetOutput()?, false);
            block_means(fx, false)?
        };
        let means_at = Point {
            x: g.left - 1,
            y: g.top - 1,
        };
        let means_size = Size {
            w: g.width() + 2,
            h: g.height() + 2,
        };
        let means = p.scratch(means_size);
        let drawn = means.as_ref().is_some_and(|means| {
            p.paint_bitmap(means, means_at, |ctx| {
                draw_image(ctx, &image, own_at, means_at);
            })
        });
        put_back(p, fx, own);
        let Some(means) = means else {
            return Ok(None);
        };
        let small = if drawn {
            p.scratch_for_result(Size { w: bw, h: bh }, kept)
        } else {
            None
        };
        let Some(small) = small else {
            p.give_back(means);
            return Ok(None);
        };
        let first = ((n - 1) / 2 + 1) as f32 + 0.5 - n as f32 / 2.0;
        let src = D2D_RECT_F {
            left: first,
            top: first,
            right: first + (bw as i32 * n) as f32,
            bottom: first + (bh as i32 * n) as f32,
        };
        let dest = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: bw as f32,
            bottom: bh as f32,
        };
        let drawn = p.paint_bitmap(&small, Point { x: 0, y: 0 }, |ctx| {
            // SAFETY: drawing a bitmap of this device, not the target, between BeginDraw and
            // EndDraw.
            unsafe {
                ctx.DrawBitmap(
                    &means,
                    Some(&dest),
                    1.0,
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    Some(&src),
                    None,
                )
            };
        });
        p.give_back(means);
        if !drawn {
            p.give_back(small);
            return Ok(None);
        }
        return Ok(Some(Obscured {
            bitmap: small,
            used: Size { w: bw, h: bh },
            dest: g,
            shown: out,
            blocks: true,
            feather: None,
            cut: None,
        }));
    }

    let Some(small) = p.scratch_for_result(Size { w: bw, h: bh }, kept) else {
        return Ok(None);
    };
    if !strip_means(p, fx, (under, at), n, input, g, false, &small, None)? {
        p.give_back(small);
        return Ok(None);
    }
    Ok(Some(Obscured {
        bitmap: small,
        used: Size { w: bw, h: bh },
        dest: g,
        shown: out,
        blocks: true,
        feather: None,
        cut: None,
    }))
}

/// Sets `fx.across` and `fx.down` to the mean of the `n` pixels around each, one way.
fn set_windows(fx: &Effects, n: i32) -> windows::core::Result<()> {
    let mut ones_stack = [0u8; 64 * 4];
    let ones_heap: Vec<u8>;
    let ones_bytes: &[u8] = if (n as usize) <= 64 {
        let one = 1.0f32.to_ne_bytes();
        for chunk in ones_stack[..(n as usize) * 4].as_chunks_mut::<4>().0 {
            *chunk = one;
        }
        &ones_stack[..(n as usize) * 4]
    } else {
        let one = 1.0f32.to_ne_bytes();
        let mut v = Vec::with_capacity((n as usize) * 4);
        for _ in 0..n as usize {
            v.extend_from_slice(&one);
        }
        ones_heap = v;
        &ones_heap
    };
    // With an even side the window centred on a pixel falls between pixels: half a pixel
    // on, it lands on pixels again, `(n - 1) / 2` before the pixel and `n / 2` after.
    let shift = if n % 2 == 0 { 0.5 } else { 0.0 };
    for (e, size, offset) in [
        (&fx.across, (n, 1), [shift, 0.0]),
        (&fx.down, (1, n), [0.0, shift]),
    ] {
        set(
            e,
            D2D1_CONVOLVEMATRIX_PROP_KERNEL_SIZE_X.0,
            D2D1_PROPERTY_TYPE_UINT32,
            &(size.0 as u32).to_ne_bytes(),
        )?;
        set(
            e,
            D2D1_CONVOLVEMATRIX_PROP_KERNEL_SIZE_Y.0,
            D2D1_PROPERTY_TYPE_UINT32,
            &(size.1 as u32).to_ne_bytes(),
        )?;
        set(
            e,
            D2D1_CONVOLVEMATRIX_PROP_KERNEL_MATRIX.0,
            D2D1_PROPERTY_TYPE_UNKNOWN,
            ones_bytes,
        )?;
        set_float(e, D2D1_CONVOLVEMATRIX_PROP_DIVISOR.0, n as f32)?;
        set(
            e,
            D2D1_CONVOLVEMATRIX_PROP_KERNEL_OFFSET.0,
            D2D1_PROPERTY_TYPE_VECTOR2,
            &floats2(&offset),
        )?;
    }
    Ok(())
}

/// The means of the blocks of side `n` that make up `g`, of the pixels `input` of `under`
/// (its pixel 0, 0 at `at`), into `small`, a pixel a block: opaque, or `weighted`, scaled by
/// how much of the block there is (premultiplied by that coverage). Into a cleared bitmap from its first
/// pixel, or with `keep` from that pixel, leaving the rest as it is. False when it could not.
#[allow(
    clippy::too_many_arguments,
    reason = "one averaging's full description"
)]
fn strip_means(
    p: &mut Painter<'_>,
    fx: &Effects,
    (under, at): (&ID2D1Image, Point),
    n: i32,
    input: Rect,
    g: Rect,
    weighted: bool,
    small: &ID2D1Bitmap1,
    keep: Option<(i32, i32)>,
) -> windows::core::Result<bool> {
    let Size { w: bw, h: bh } = blocks_in(g, n);
    // A column and a row more than are used, with nothing in them: the effect reads one pixel
    // past its last.
    let Some(horiz) = p.scratch_f16(Size {
        w: bw + 1,
        h: g.height() + 1,
    }) else {
        return Ok(false);
    };
    // Pass 1: evaluate `across` ONLY on the `bw` block-centre columns (1 pixel wide each),
    // packing them contiguously into the `bw x g.height()` 16-bit float intermediate `horiz`.
    // `paint_bitmap` clears `horiz` to transparent zero first, so disjoint `SOURCE_OVER`
    // writes each column verbatim without allocating a full-resolution intermediate target.
    let Some((own, at)) = taken(p, fx, under, at, input, g) else {
        return Ok(false);
    };
    // SAFETY: a plain call on a live effect.
    let across_out = unsafe { fx.across.GetOutput()? };
    let half = (n - 1) / 2;
    let y_top = (g.top - at.y) as f32;
    let y_bot = (g.bottom - at.y) as f32;
    let drawn_h = p.paint_bitmap(&horiz, Point { x: 0, y: 0 }, |ctx| {
        for i in 0..bw {
            let xi = ((g.left - at.x) + i as i32 * n + half) as f32;
            let src = D2D_RECT_F {
                left: xi,
                top: y_top,
                right: xi + 1.0,
                bottom: y_bot,
            };
            let to = (i as f32, 0.0);
            draw_part(ctx, &across_out, src, D2D1_COMPOSITE_MODE_SOURCE_OVER, to);
        }
    });
    put_back(p, fx, own);
    if !drawn_h {
        return Ok(false);
    }

    // Pass 2: evaluate `down` + `opaque` on the `bw`-wide `horiz` bitmap ONLY on the `bh`
    // block-centre rows (1 pixel tall each), writing directly into `small` (`bw x bh`).
    // SAFETY: plain calls on live effects of one device; `horiz` is detached right after.
    let means_out = unsafe {
        fx.down.SetInput(0, &horiz, false);
        block_means(fx, weighted)?
    };
    let (x, y) = keep.unwrap_or((0, 0));
    let rows = |ctx: &ID2D1DeviceContext| {
        for j in 0..bh {
            let yj = (j as i32 * n + half) as f32;
            let src = D2D_RECT_F {
                left: 0.0,
                top: yj,
                right: bw as f32,
                bottom: yj + 1.0,
            };
            // A copy: what the bitmap keeps of the same blocks is replaced, not added to.
            let mode = D2D1_COMPOSITE_MODE_BOUNDED_SOURCE_COPY;
            let to = (x as f32, (y + j as i32) as f32);
            draw_part(ctx, &means_out, src, mode, to);
        }
    };
    let drawn = match keep {
        None => p.paint_bitmap(small, Point { x: 0, y: 0 }, rows),
        Some(_) => p.paint_more(small, rows),
    };
    // SAFETY: detach `horiz` so the effect graph does not retain the scratch target.
    unsafe { fx.down.SetInput(0, None::<&ID2D1Image>, false) };
    Ok(drawn)
}

/// The output of `fx.down`, divided by its coverage unless `weighted` ([`pixelated`]).
fn block_means(fx: &Effects, weighted: bool) -> windows::core::Result<ID2D1Image> {
    // SAFETY: plain calls on live effects of one device.
    unsafe {
        if weighted {
            return fx.down.GetOutput();
        }
        fx.opaque.SetInput(0, &fx.down.GetOutput()?, false);
        fx.opaque.GetOutput()
    }
}

fn out_origin(r: Rect) -> Point {
    Point {
        x: r.left,
        y: r.top,
    }
}

/// Draws the part `src` of `image` at `to`, pixel for pixel.
fn draw_part(
    ctx: &ID2D1DeviceContext,
    image: &ID2D1Image,
    src: D2D_RECT_F,
    mode: D2D1_COMPOSITE_MODE,
    to: (f32, f32),
) {
    let mut identity = D2D1_BRUSH_PROPERTIES::default().transform;
    identity.M11 = 1.0;
    identity.M22 = 1.0;
    let to = vec2!(to.0, to.1);
    // SAFETY: plain values; drawing an image of this device between BeginDraw and EndDraw.
    unsafe {
        ctx.SetTransform(&identity);
        ctx.DrawImage(
            image,
            Some(&to),
            Some(&src),
            D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            mode,
        );
    }
}

/// Draws `image` (its pixel 0, 0 at picture pixel `at`) into a bitmap whose pixel 0, 0 is
/// picture pixel `origin`, replacing what is there.
fn draw_image(ctx: &ID2D1DeviceContext, image: &ID2D1Image, at: Point, origin: Point) {
    let mut m = D2D1_BRUSH_PROPERTIES::default().transform;
    m.M11 = 1.0;
    m.M22 = 1.0;
    m.M31 = (at.x - origin.x) as f32;
    m.M32 = (at.y - origin.y) as f32;
    // SAFETY: plain values; drawing an image of this device between BeginDraw and EndDraw.
    unsafe {
        ctx.SetTransform(&m);
        ctx.DrawImage(
            image,
            None,
            None,
            D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            D2D1_COMPOSITE_MODE_SOURCE_COPY,
        );
    }
}

/// The side of a scratch bitmap that holds `v` pixels: whole [`STEP`]s.
fn in_steps(v: u32) -> u32 {
    v.max(1).div_ceil(STEP).saturating_mul(STEP)
}

impl Painter<'_> {
    /// Magnification or a clip between device pixels can put a sample
    /// within half a picture pixel of the edge. Give the feather brush
    /// its neighbour and keep the rest of the same blocks for small pans.
    pub(crate) fn blur_output(&self, b: &Blur, paints: Rect, need: Rect) -> Option<Rect> {
        let visible = paints.intersect(&need)?;
        if b.look == BlurLook::Pixelate {
            return Some(visible);
        }
        if self.transform[0] <= 1. && self.transform[3] <= 1. {
            let clip = self.seen();
            if clip == RectF::from(clip.whole_pixels()) {
                return Some(visible);
            }
        }
        grid(PICTURE_GRID, grow(visible, 1), blur_block_side(b)).intersect(&paints)
    }

    /// Draws a blur's result, clipped to what it shows.
    pub(crate) fn draw_obscured(&mut self, o: &Obscured) {
        match o.cut {
            Some(cut) => self.clip(RectF::from(cut), |p| p.draw_whole(o)),
            None => self.draw_whole(o),
        }
    }

    /// [`Painter::draw_obscured`], a piece without its cuts.
    fn draw_whole(&mut self, o: &Obscured) {
        if o.blocks {
            return self.draw_blocks(o);
        }
        let m = self.transform;
        let one_to_one = (m[0] - 1.0).abs() < 1e-6 && (m[3] - 1.0).abs() < 1e-6;
        let mode: D2D1_INTERPOLATION_MODE = if one_to_one {
            D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR
        } else {
            D2D1_INTERPOLATION_MODE_LINEAR
        };
        let src = RectF {
            left: 0.0,
            top: 0.0,
            right: o.used.w as f32,
            bottom: o.used.h as f32,
        };
        let bitmap = o.bitmap.clone();
        let inner = match o.feather {
            Some((b, _)) => o.shown.intersect(&b),
            None => Some(o.shown),
        };
        if let Some(inner) = inner
            && (one_to_one || !self.draw_to_the_edge(o, inner))
        {
            self.draw_part_of(&bitmap, [inner.into(), o.dest.into(), src], mode);
        }
        if let Some((b, width)) = o.feather {
            let drawn = self.feather_band(o, b, width, mode);
            if let Err(e) = drawn {
                self.fail(win("render: blur feather")(e));
            }
        }
    }

    /// Draws a scaled blur's result in `inner`, its outermost pixels as strong as the rest. An
    /// ordinary bitmap drawing mixes them with the nothing past the bitmap's edge, and what
    /// the blur hides shows through there: where the picture or the view cuts the blur off,
    /// that is the last line seen. False when Windows could not.
    fn draw_to_the_edge(&mut self, o: &Obscured, inner: Rect) -> bool {
        let dest = rect(o.dest.into());
        let src = D2D_RECT_U {
            left: 0,
            top: 0,
            right: o.used.w,
            bottom: o.used.h,
        };
        // SAFETY: one sprite, its rectangles read during the call.
        let made = self
            .target
            .res
            .ctx
            .cast::<ID2D1DeviceContext3>()
            .and_then(|ctx| unsafe {
                let sprite = ctx.CreateSpriteBatch()?;
                let sizes = (
                    size_of::<D2D_RECT_F>() as u32,
                    size_of::<D2D_RECT_U>() as u32,
                );
                sprite.AddSprites(1, &dest, Some(&src), None, None, sizes.0, sizes.1, 0, 0)?;
                Ok((ctx, sprite))
            });
        let Ok((ctx, sprite)) = made else {
            return false;
        };
        self.clip(inner.into(), |_| {
            // SAFETY: drawing a bitmap of this device, not the target, between BeginDraw and
            // EndDraw; sprites are only drawn aliased.
            unsafe {
                let smooth = ctx.GetAntialiasMode();
                ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
                ctx.DrawSpriteBatch(
                    &sprite,
                    0,
                    1,
                    &o.bitmap,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    D2D1_SPRITE_OPTIONS_CLAMP_TO_SOURCE_RECTANGLE,
                );
                ctx.SetAntialiasMode(smooth);
            }
        });
        true
    }

    /// Draws the part `src` of `bitmap` into `dest`, clipped (aliased) to `shown`.
    fn draw_part_of(
        &mut self,
        bitmap: &ID2D1Bitmap1,
        [shown, dest, src]: [RectF; 3],
        mode: D2D1_INTERPOLATION_MODE,
    ) {
        let (dest, src) = (rect(dest), rect(src));
        self.clip(shown, |p| {
            let ctx = &p.target.res.ctx;
            // SAFETY: drawing a bitmap of this device, not the target, between BeginDraw and
            // EndDraw.
            unsafe { ctx.DrawBitmap(bitmap, Some(&dest), 1.0, mode, Some(&src), None) };
        });
    }

    /// Draws a pixelation's result, one bitmap pixel a block, blown up to the blocks' size by
    /// the drawings of [`spans`] each way. Where one drawing for each two of them would be
    /// many, the rows of blocks are first blown up across, into a strip a pixel a block high
    /// whose columns are the target's, and the strip is then blown up down: each target pixel
    /// comes from the same block, with as many drawings as there are spans.
    fn draw_blocks(&mut self, o: &Obscured) {
        /// About how many drawings the strip costs.
        const STRIP: usize = 16;
        let (m, (w, h)) = (self.transform, (o.used.w as f32, o.used.h as f32));
        let n = (o.dest.width() / o.used.w.max(1)).max(1) as i32;
        let (dest, shown) = (o.dest, o.shown);
        let across = (dest.left, n, w as i32);
        let across = spans(across, (shown.left, shown.right), (m[0], m[4]));
        let down = (dest.top, n, h as i32);
        let down = spans(down, (shown.top, shown.bottom), (m[3], m[5]));
        let (across, down) = (across.as_slice(), down.as_slice());
        let both = |x: (f32, f32), y: (f32, f32)| RectF {
            left: x.0,
            top: y.0,
            right: x.1,
            bottom: y.1,
        };
        // The target's columns that show, and the shown part's edges counted from them.
        let seen = self.seen();
        let [from, to] = [shown.left, shown.right].map(|x| x as f32 * m[0] + m[4]);
        let left = from.max(seen.left).floor();
        let wide = to.min(seen.right).ceil() - left;
        if wide < 1.0 {
            return;
        }
        let strip = Size {
            w: wide as u32,
            h: o.used.h,
        };
        let few = across.len() * down.len() <= across.len() + down.len() + STRIP
            || self.layers > 0
            || strip.w > MAX_SIDE;
        #[cfg(test)]
        let few = self.target.res.scratch.by_strip.map_or(few, |strip| !strip);
        self.target.res.scratch.blown_up += if few {
            across.len() * down.len()
        } else {
            across.len() + down.len()
        };
        let mode = D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR;
        if few {
            for y in down {
                for x in across {
                    self.draw_part_of(&o.bitmap, [0, 1, 2].map(|i| both(x[i], y[i])), mode);
                }
            }
            return;
        }
        let Some(bitmap) = self.scratch(strip) else {
            return;
        };
        let drawn = self.offscreen(&bitmap, Point { x: 0, y: 0 }, |p| {
            p.set_transform([m[0], 0.0, 0.0, 1.0, m[4] - left, 0.0]);
            // A pixel further than what shows: which pixel is the outermost is decided once,
            // when the strip is drawn. The sums round otherwise here than there.
            let (first, last, px) = (shown.left as f32, shown.right as f32, 1.0 / m[0]);
            for &[(a, b), dest, src] in across {
                let a = if a == first { a - px } else { a };
                let b = if b == last { b + px } else { b };
                p.draw_part_of(
                    &o.bitmap,
                    [(a, b), dest, src].map(|x| both(x, (0.0, h))),
                    mode,
                );
            }
        });
        if drawn {
            self.set_transform([1.0, 0.0, 0.0, m[3], left, m[5]]);
            let whole = (0.0, wide);
            for &[shown, dest, src] in down {
                let shown = both((from - left, to - left), shown);
                self.draw_part_of(&bitmap, [shown, both(whole, dest), both(whole, src)], mode);
            }
            self.set_transform(m);
        }
        self.give_back(bitmap);
    }

    /// The feather band of `o` around its box `b`, `width` wide: the blurred result laid
    /// over what is painted there, its opacity falling from 1 at the box to 0 at the band's
    /// outer edge on smoothstep: four sides with linear gradients, four corners with radial
    /// ones (so the band is round at the corners). Only within `o.shown`.
    fn feather_band(
        &mut self,
        o: &Obscured,
        b: Rect,
        width: f32,
        mode: D2D1_INTERPOLATION_MODE,
    ) -> windows::core::Result<()> {
        let w = width as i32;
        if w <= 0 {
            return Ok(());
        }
        let res = &mut self.target.res;
        if res.scratch.feather.is_none() {
            let stops = feather_stops();
            let brush_props = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
            };
            let rt: &ID2D1RenderTarget = &res.ctx;
            // SAFETY: plain calls on live device context; `stops` outlives the call.
            let made = unsafe {
                let collection = rt.CreateGradientStopCollection(
                    &stops,
                    D2D1_GAMMA_2_2,
                    D2D1_EXTEND_MODE_CLAMP,
                )?;
                let bitmap = res.ctx.CreateBitmapBrush(None, Some(&brush_props), None)?;
                let bitmap_brush: ID2D1Brush = bitmap.clone().into();
                let linear = rt.CreateLinearGradientBrush(
                    &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                        startPoint: vec2!(0.0, 0.0),
                        endPoint: vec2!(1.0, 0.0),
                    },
                    None,
                    &collection,
                )?;
                let radial = rt.CreateRadialGradientBrush(
                    &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                        center: vec2!(0.0, 0.0),
                        gradientOriginOffset: vec2!(0.0, 0.0),
                        radiusX: 1.0,
                        radiusY: 1.0,
                    },
                    None,
                    &collection,
                )?;
                FeatherRes {
                    bitmap,
                    bitmap_brush,
                    linear,
                    radial,
                    geos: None,
                }
            };
            res.scratch.feather = Some(made);
        }
        let Some(feather) = &mut res.scratch.feather else {
            return Ok(());
        };
        let ctx = &res.ctx;
        let factory = &res.factory;
        // SAFETY: plain calls on live objects of this device between BeginDraw and EndDraw.
        // The bitmap is detached from the cached brush immediately after drawing so old
        // blur bitmaps are never retained.
        unsafe {
            let mut transform = D2D1_BRUSH_PROPERTIES {
                opacity: 1.0,
                ..Default::default()
            };
            transform.transform.M11 = o.dest.width() as f32 / o.used.w.max(1) as f32;
            transform.transform.M22 = o.dest.height() as f32 / o.used.h.max(1) as f32;
            transform.transform.M31 = o.dest.left as f32;
            transform.transform.M32 = o.dest.top as f32;
            feather.bitmap.SetBitmap(&o.bitmap);
            feather.bitmap.SetInterpolationMode1(mode);
            feather.bitmap.SetTransform(&transform.transform);
            let blurred = &feather.bitmap_brush;
            let (l, t, r, bo) = (b.left, b.top, b.right, b.bottom);
            let (lf, tf, rf, bf, wf) = (l as f32, t as f32, r as f32, bo as f32, width);
            let point = |x: f32, y: f32| vec2!(x, y);
            let geo_key = (b, w, o.shown);
            let rebuild_geos = feather.geos.as_ref().is_none_or(|g| g.key != geo_key);
            let draw = (|| -> windows::core::Result<()> {
                if rebuild_geos {
                    let side_rects = [
                        Rect {
                            left: l,
                            top: t - w,
                            right: r,
                            bottom: t,
                        },
                        Rect {
                            left: l,
                            top: bo,
                            right: r,
                            bottom: bo + w,
                        },
                        Rect {
                            left: l - w,
                            top: t,
                            right: l,
                            bottom: bo,
                        },
                        Rect {
                            left: r,
                            top: t,
                            right: r + w,
                            bottom: bo,
                        },
                    ];
                    let corner_rects = [
                        Rect {
                            left: l - w,
                            top: t - w,
                            right: l,
                            bottom: t,
                        },
                        Rect {
                            left: r,
                            top: t - w,
                            right: r + w,
                            bottom: t,
                        },
                        Rect {
                            left: l - w,
                            top: bo,
                            right: l,
                            bottom: bo + w,
                        },
                        Rect {
                            left: r,
                            top: bo,
                            right: r + w,
                            bottom: bo + w,
                        },
                    ];
                    let make_geo =
                        |rc: Rect| -> windows::core::Result<Option<ID2D1RectangleGeometry>> {
                            match rc.intersect(&o.shown) {
                                Some(hit) => Ok(Some(
                                    factory.CreateRectangleGeometry(&rect(RectF::from(hit)))?,
                                )),
                                None => Ok(None),
                            }
                        };
                    let sides = [
                        make_geo(side_rects[0])?,
                        make_geo(side_rects[1])?,
                        make_geo(side_rects[2])?,
                        make_geo(side_rects[3])?,
                    ];
                    let corners = [
                        make_geo(corner_rects[0])?,
                        make_geo(corner_rects[1])?,
                        make_geo(corner_rects[2])?,
                        make_geo(corner_rects[3])?,
                    ];
                    feather.geos = Some(FeatherGeos {
                        key: geo_key,
                        sides,
                        corners,
                    });
                }
                let Some(geos) = &feather.geos else {
                    return Ok(());
                };
                // Each side: gradient start (at the box) and end.
                let side_grads = [
                    (point(lf, tf), point(lf, tf - wf)),
                    (point(lf, bf), point(lf, bf + wf)),
                    (point(lf, tf), point(lf - wf, tf)),
                    (point(rf, tf), point(rf + wf, tf)),
                ];
                for (geo, (start, end)) in geos.sides.iter().zip(side_grads) {
                    let Some(geo) = geo else {
                        continue;
                    };
                    feather.linear.SetStartPoint(start);
                    feather.linear.SetEndPoint(end);
                    ctx.FillGeometry(geo, blurred, &feather.linear);
                }
                // Each corner: the corner of the box, the gradient's centre.
                let corner_centres = [point(lf, tf), point(rf, tf), point(lf, bf), point(rf, bf)];
                feather.radial.SetRadiusX(wf);
                feather.radial.SetRadiusY(wf);
                for (geo, centre) in geos.corners.iter().zip(corner_centres) {
                    let Some(geo) = geo else {
                        continue;
                    };
                    feather.radial.SetCenter(centre);
                    ctx.FillGeometry(geo, blurred, &feather.radial);
                }
                Ok(())
            })();
            feather.bitmap.SetBitmap(None);
            draw?;
        }
        Ok(())
    }

    /// Paints with `paint` into `bitmap` (a scratch bitmap of this target), its pixel 0, 0
    /// at `origin` in the painter's coordinates (scale 1), cleared first; then painting
    /// goes on where it was, clips and all. False when it could not (a layer is pushed;
    /// reported by [`Painter::finish`]).
    pub(crate) fn paint_bitmap(
        &mut self,
        bitmap: &ID2D1Bitmap1,
        origin: Point,
        paint: impl FnOnce(&ID2D1DeviceContext),
    ) -> bool {
        self.offscreen(bitmap, origin, |p| paint(&p.target.res.ctx.clone()))
    }

    /// As [`Painter::paint_bitmap`] from the bitmap's own first pixel, over what it holds.
    fn paint_more(
        &mut self,
        bitmap: &ID2D1Bitmap1,
        paint: impl FnOnce(&ID2D1DeviceContext),
    ) -> bool {
        self.onto(bitmap, Point { x: 0, y: 0 }, false, |p| {
            paint(&p.target.res.ctx.clone());
        })
    }

    /// As [`Painter::paint_bitmap`], painting with the painter itself.
    pub(crate) fn offscreen(
        &mut self,
        bitmap: &ID2D1Bitmap1,
        origin: Point,
        paint: impl FnOnce(&mut Self),
    ) -> bool {
        self.onto(bitmap, origin, true, paint)
    }

    /// As [`Painter::offscreen`], the bitmap cleared first only with `clear`.
    fn onto(
        &mut self,
        bitmap: &ID2D1Bitmap1,
        origin: Point,
        clear: bool,
        paint: impl FnOnce(&mut Self),
    ) -> bool {
        if self.layers > 0 {
            self.fail(WinError::new("render: blur inside a layer", E_UNEXPECTED.0));
            return false;
        }
        let ctx = self.target.res.ctx.clone();
        // SAFETY: the context is drawing; the target it had is put back below.
        let before = match unsafe { ctx.GetTarget() } {
            Ok(t) => t,
            Err(e) => {
                self.fail(win("render: GetTarget")(e));
                return false;
            }
        };
        let old = self.transform;
        let clips = std::mem::take(&mut self.clips);
        // SAFETY: the clips pushed by `Painter::clip` are popped (and pushed again after),
        // as a context changing targets must not carry them; `bitmap` is a target bitmap
        // of this device that nothing else draws into.
        unsafe {
            for _ in clips.iter() {
                ctx.PopAxisAlignedClip();
            }
            ctx.SetTarget(bitmap);
        }
        self.set_transform([1.0, 0.0, 0.0, 1.0, -origin.x as f32, -origin.y as f32]);
        // SAFETY: a plain query on a live bitmap.
        let size = unsafe { bitmap.GetPixelSize() };
        let outer = self.offscreen_size.replace(Size {
            w: size.width,
            h: size.height,
        });
        if clear {
            // SAFETY: `bitmap` is the active target between BeginDraw and EndDraw.
            unsafe { ctx.Clear(None) };
        }
        paint(self);
        self.offscreen_size = outer;
        // SAFETY: as above: the old target, clips and transform come back.
        unsafe { ctx.SetTarget(&before) };
        self.set_transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        // SAFETY: re-pushing the saved clips in target coordinates.
        unsafe {
            for c in clips.iter() {
                ctx.PushAxisAlignedClip(
                    &rect(c),
                    windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED,
                );
            }
        }
        self.set_transform(old);
        self.clips = clips;
        true
    }

    /// Reusable 16-bit float scratch bitmap of at least `size` for [`pixelated`]'s horizontally
    /// decimated pass, grown geometrically and dropped on [`Scratch::trim`].
    fn scratch_f16(&mut self, size: Size) -> Option<ID2D1Bitmap1> {
        let (w, h) = (size.w.max(1), size.h.max(1));
        if let Some(existing) = &self.target.res.scratch.horiz_f16 {
            // SAFETY: a plain query on a live bitmap.
            let s = unsafe { existing.GetPixelSize() };
            if s.width >= w && s.height >= h {
                return Some(existing.clone());
            }
        }
        let prev = self
            .target
            .res
            .scratch
            .horiz_f16
            .as_ref()
            .map_or((0, 0), |b| {
                // SAFETY: a plain query on a live bitmap.
                let s = unsafe { b.GetPixelSize() };
                (s.width, s.height)
            });
        let side = |v: u32, have: u32| {
            let at_least = if v > have {
                v.max(have.saturating_mul(GROW.0) / GROW.1)
            } else {
                have
            };
            at_least.min(MAX_SIDE).max(v)
        };
        let up = |v: u32, step: u32| v.div_ceil(step).saturating_mul(step);
        let alloc = D2D_SIZE_U {
            width: up(side(w, prev.0), 64),
            height: up(side(h, prev.1), STEP),
        };
        match create_target_bitmap(&self.target.res.ctx, alloc, DXGI_FORMAT_R16G16B16A16_FLOAT) {
            Ok(b) => {
                self.target.res.scratch.created += 1;
                self.target.res.scratch.horiz_f16 = Some(b.clone());
                Some(b)
            }
            Err(e) => {
                self.fail(win("render: pixelate bitmap")(e));
                None
            }
        }
    }

    /// A scratch bitmap of at least `size`. `None` on an error (reported by
    /// [`Painter::finish`]).
    pub(crate) fn scratch(&mut self, size: Size) -> Option<ID2D1Bitmap1> {
        let (w, h) = (size.w.max(1), size.h.max(1));
        let free = &mut self.target.res.scratch.free;
        let fits = |b: &ID2D1Bitmap1| {
            // SAFETY: a plain query on a live bitmap.
            let s = unsafe { b.GetPixelSize() };
            (s.width >= w && s.height >= h).then_some(u64::from(s.width) * u64::from(s.height))
        };
        let best = free
            .iter()
            .enumerate()
            .filter_map(|(i, b)| fits(b).map(|a| (a, i)))
            .min();
        if let Some((_, i)) = best {
            return Some(free.swap_remove(i));
        }
        let largest = free.iter().fold((0, 0), |(lw, lh), b| {
            // SAFETY: a plain query on a live bitmap.
            let s = unsafe { b.GetPixelSize() };
            (lw.max(s.width), lh.max(s.height))
        });
        let side = |v: u32, have: u32| {
            let at_least = if v > have {
                v.max(have.saturating_mul(GROW.0) / GROW.1)
            } else {
                v
            };
            at_least.min(MAX_SIDE).max(v)
        };
        let (w, h) = (side(w, largest.0), side(h, largest.1));
        self.new_scratch(Size { w, h })
    }

    /// [`Painter::scratch`] for a blur's result. One that is `kept` holds its bitmap for as
    /// long as the drawing stays as it is, so it takes none much larger than itself: a few
    /// small results in bitmaps left from dragging a large blur would fill
    /// [`KEEP_RESULT_PIXELS`], and every frame would make all blurs again.
    fn scratch_for_result(&mut self, size: Size, kept: bool) -> Option<ID2D1Bitmap1> {
        if !kept {
            return self.scratch(size);
        }
        let most = 2 * in_steps(size.w) * in_steps(size.h);
        let free = &mut self.target.res.scratch.free;
        let near = free.iter().position(|b| {
            // SAFETY: a plain query on a live bitmap.
            let s = unsafe { b.GetPixelSize() };
            s.width >= size.w && s.height >= size.h && s.width * s.height <= most
        });
        match near {
            Some(i) => Some(free.swap_remove(i)),
            None => self.new_scratch(size),
        }
    }

    /// A new scratch bitmap of at least `size`.
    fn new_scratch(&mut self, size: Size) -> Option<ID2D1Bitmap1> {
        let size = D2D_SIZE_U {
            width: in_steps(size.w),
            height: in_steps(size.h),
        };
        match create_target_bitmap(&self.target.res.ctx, size, DXGI_FORMAT_B8G8R8A8_UNORM) {
            Ok(b) => {
                self.target.res.scratch.created += 1;
                Some(b)
            }
            Err(e) => {
                self.fail(win("render: blur bitmap")(e));
                None
            }
        }
    }

    /// Lets go of the block means kept, and of the pictures they are of.
    pub(crate) fn drop_means(&mut self) {
        self.target.res.scratch.means.clear();
    }

    /// The kept result of the blur `key` over `under`, if it shows at least `out` (picture
    /// pixels): to draw showing `out`. A result's pixels do not depend on the part asked
    /// for (inputs are aligned, [`input_area`]), so a kept one serves any part inside it.
    pub(crate) fn kept_blur(
        &mut self,
        key: u64,
        under: Option<&ID2D1Bitmap1>,
        out: Rect,
    ) -> Option<Obscured> {
        let results = &mut self.target.res.scratch.results;
        let i = results.iter().position(|k| {
            k.key == key && k.under.as_ref() == under && k.result.shown.intersect(&out) == Some(out)
        })?;
        // Repainting in the same order usually finds the oldest result. Move it
        // to the back without shifting every other bitmap on each hit.
        let kept = results.remove(i)?;
        let mut found = kept.result.clone();
        found.shown = out;
        results.push_back(kept);
        Some(found)
    }

    /// Keeps `result`, the blur `key` over `under`, for the next frames, in place of an
    /// older result of the same key; the least recently used go past [`KEEP_RESULTS`] or
    /// [`KEEP_RESULT_PIXELS`] (their bitmaps back to the scratch bitmaps).
    pub(crate) fn keep_blur(&mut self, key: u64, under: Option<ID2D1Bitmap1>, result: Obscured) {
        let scratch = &mut self.target.res.scratch;
        if let Some(i) = scratch.results.iter().position(|k| k.key == key)
            && let Some(old) = scratch.results.remove(i)
        {
            // With just one blur, a larger view replaces the entire cache.
            if scratch.results.is_empty() {
                scratch.result_pixels = 0;
            } else {
                scratch.result_pixels -= old.result.bitmap_pixels();
            }
            old.result.release(self);
        }
        let scratch = &mut self.target.res.scratch;
        scratch.result_pixels += result.bitmap_pixels();
        scratch.results.push_back(Kept { key, under, result });
        loop {
            let scratch = &mut self.target.res.scratch;
            if scratch.results.len() <= 1
                || (scratch.results.len() <= KEEP_RESULTS
                    && scratch.result_pixels <= KEEP_RESULT_PIXELS)
            {
                break;
            }
            let Some(old) = scratch.results.pop_front() else {
                break;
            };
            scratch.result_pixels -= old.result.bitmap_pixels();
            old.result.release(self);
        }
    }

    /// What `under` must hold for blur `b` made from the block means kept of `of`: whole
    /// cells of them, those that are not kept yet around the pixels `input`
    /// ([`input_area`]). `None` when all are kept.
    pub(crate) fn means_missing(&self, of: &Averaged, b: &Blur, input: Rect) -> Option<Rect> {
        let n = blur_block_side(b);
        let mut kept = self.target.res.scratch.means.iter();
        let Some(means) = kept.find(|m| m.n == n && m.of == *of) else {
            return cells_around(of, b, input);
        };
        let gaps = means.missing(input);
        gaps.into_iter()
            .filter_map(|gap| means.cells(gap))
            .reduce(|a, b| a.union(&b))
    }

    /// Keeps `bitmap` for the next [`Painter::scratch`], the largest few only.
    pub(crate) fn give_back(&mut self, bitmap: ID2D1Bitmap1) {
        let free = &mut self.target.res.scratch.free;
        free.push(bitmap);
        if free.len() > KEEP {
            let area = |b: &ID2D1Bitmap1| {
                // SAFETY: a plain query on a live bitmap.
                let s = unsafe { b.GetPixelSize() };
                u64::from(s.width) * u64::from(s.height)
            };
            if let Some(i) = (0..free.len()).min_by_key(|&i| area(&free[i])) {
                free.swap_remove(i);
            }
        }
    }

    /// Has Direct2D draw what waits in its batch if a picture scaled by the high-quality
    /// filter may be among it: before a blur is worked out, once a painting and not for each
    /// blur. `None` when it could not (reported by [`Painter::finish`]).
    ///
    /// With a small picture scaled down so still waiting, the first pixelation worked out
    /// after it came out black, on graphics cards and on the software renderer. It never did
    /// with the picture scaled another way, or once that was drawn. What goes wrong inside
    /// Direct2D isn't known; both drawings need temporary bitmaps of its own.
    fn settle_filtered(&mut self) -> Option<()> {
        if !std::mem::take(&mut self.filtered) {
            return Some(());
        }
        // SAFETY: a plain call on a context that is drawing.
        match unsafe { self.target.res.ctx.Flush(None, None) } {
            Ok(()) => Some(()),
            Err(e) => {
                self.fail(win("render: Flush")(e));
                None
            }
        }
    }

    /// The target's blur effects, made the first time.
    fn effects(&mut self) -> Option<Effects> {
        if let Some(fx) = &self.target.res.scratch.effects {
            return Some(fx.clone());
        }
        let ctx = self.target.res.ctx.clone();
        match make_effects(&ctx) {
            Ok(fx) => {
                self.target.res.scratch.effects = Some(fx.clone());
                Some(fx)
            }
            Err(e) => {
                self.fail(win("render: blur effects")(e));
                None
            }
        }
    }
}

/// The feather band's opacity from the box (0.0) to the band's outer edge (1.0): one less
/// smoothstep.
pub(crate) fn feather_alpha(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - t * t * (3.0 - 2.0 * t)
}

/// [`feather_alpha`] as gradient stops, white with that opacity.
fn feather_stops() -> [D2D1_GRADIENT_STOP; FEATHER_STOPS as usize] {
    let last = f32::from(FEATHER_STOPS - 1);
    std::array::from_fn(|i| {
        let t = i as f32 / last;
        D2D1_GRADIENT_STOP {
            position: t,
            color: D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: feather_alpha(t),
            },
        }
    })
}

fn create_target_bitmap(
    ctx: &ID2D1DeviceContext,
    size: D2D_SIZE_U,
    format: DXGI_FORMAT,
) -> windows::core::Result<ID2D1Bitmap1> {
    within_one_bitmap(size.width, size.height)?;
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
        ..Default::default()
    };
    // SAFETY: no initial data; `props` outlives the call.
    unsafe { ctx.CreateBitmap(size, None, 0, &props) }
}

fn make_effects(ctx: &ID2D1DeviceContext) -> windows::core::Result<Effects> {
    let fx = Effects {
        blur: effect(ctx, &CLSID_D2D1GaussianBlur)?,
        enlarge: effect(ctx, &CLSID_D2D12DAffineTransform)?,
        finish: effect(ctx, &CLSID_D2D12DAffineTransform)?,
        across: effect(ctx, &CLSID_D2D1ConvolveMatrix)?,
        down: effect(ctx, &CLSID_D2D1ConvolveMatrix)?,
        opaque: effect(ctx, &CLSID_D2D1ColorMatrix)?,
    };
    for e in [
        &fx.blur,
        &fx.enlarge,
        &fx.finish,
        &fx.across,
        &fx.down,
        &fx.opaque,
    ] {
        set_enum(
            e,
            D2D1_PROPERTY_PRECISION.0,
            D2D1_BUFFER_PRECISION_16BPC_FLOAT.0,
        )?;
    }
    // Soft: transparent beyond the picture, which the division by coverage takes out.
    set_enum(
        &fx.blur,
        D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0,
        D2D1_BORDER_MODE_SOFT.0,
    )?;
    for (e, how) in [
        (&fx.enlarge, D2D1_2DAFFINETRANSFORM_INTERPOLATION_MODE_CUBIC),
        (&fx.finish, D2D1_2DAFFINETRANSFORM_INTERPOLATION_MODE_LINEAR),
    ] {
        set_enum(
            e,
            D2D1_2DAFFINETRANSFORM_PROP_BORDER_MODE.0,
            D2D1_BORDER_MODE_SOFT.0,
        )?;
        set_enum(e, D2D1_2DAFFINETRANSFORM_PROP_INTERPOLATION_MODE.0, how.0)?;
    }
    set(
        &fx.finish,
        D2D1_2DAFFINETRANSFORM_PROP_TRANSFORM_MATRIX.0,
        D2D1_PROPERTY_TYPE_MATRIX_3X2,
        &floats6(&[FINE as f32, 0.0, 0.0, FINE as f32, 0.0, 0.0]),
    )?;
    for e in [&fx.across, &fx.down] {
        set_enum(
            e,
            D2D1_CONVOLVEMATRIX_PROP_BORDER_MODE.0,
            D2D1_BORDER_MODE_SOFT.0,
        )?;
    }
    // "Premultiplied": the effect divides each colour by its coverage (alpha) before the
    // matrix, whose last row makes the result opaque, and multiplies by that alpha (1) after.
    set_enum(
        &fx.opaque,
        D2D1_COLORMATRIX_PROP_ALPHA_MODE.0,
        D2D1_COLORMATRIX_ALPHA_MODE_PREMULTIPLIED.0,
    )?;
    set(
        &fx.opaque,
        D2D1_COLORMATRIX_PROP_CLAMP_OUTPUT.0,
        D2D1_PROPERTY_TYPE_BOOL,
        &1i32.to_ne_bytes(),
    )?;
    #[rustfmt::skip]
    let opaque: [f32; 20] = [
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
    ];
    set(
        &fx.opaque,
        D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0,
        D2D1_PROPERTY_TYPE_MATRIX_5X4,
        &floats20(&opaque),
    )?;
    Ok(fx)
}

fn floats2(values: &[f32; 2]) -> [u8; 8] {
    let mut out = [0u8; 8];
    for (dst, v) in out.as_chunks_mut::<4>().0.iter_mut().zip(values) {
        *dst = v.to_ne_bytes();
    }
    out
}

fn floats6(values: &[f32; 6]) -> [u8; 24] {
    let mut out = [0u8; 24];
    for (dst, v) in out.as_chunks_mut::<4>().0.iter_mut().zip(values) {
        *dst = v.to_ne_bytes();
    }
    out
}

fn floats20(values: &[f32; 20]) -> [u8; 80] {
    let mut out = [0u8; 80];
    for (dst, v) in out.as_chunks_mut::<4>().0.iter_mut().zip(values) {
        *dst = v.to_ne_bytes();
    }
    out
}

/// Sets property `index` (an effect's own, or a system property such as
/// `D2D1_PROPERTY_PRECISION`, whose index has the top bit set).
fn set(
    e: &ID2D1Effect,
    index: i32,
    kind: D2D1_PROPERTY_TYPE,
    data: &[u8],
) -> windows::core::Result<()> {
    let index = u32::from_ne_bytes(index.to_ne_bytes());
    // SAFETY: `data` holds a value of `kind`, as the property expects.
    unsafe { e.SetValue(index, kind, data) }
}

fn set_enum(e: &ID2D1Effect, index: i32, value: i32) -> windows::core::Result<()> {
    set(e, index, D2D1_PROPERTY_TYPE_ENUM, &value.to_ne_bytes())
}

fn set_float(e: &ID2D1Effect, index: i32, value: f32) -> windows::core::Result<()> {
    set(e, index, D2D1_PROPERTY_TYPE_FLOAT, &value.to_ne_bytes())
}

fn effect(ctx: &ID2D1DeviceContext, id: &GUID) -> windows::core::Result<ID2D1Effect> {
    // SAFETY: a built-in effect's class id.
    unsafe { ctx.CreateEffect(id) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_draw::BlurLook;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn blur_hits_replacements_and_trim_keep_the_pixel_budget() {
        let renderer = crate::Renderer::new(crate::Backend::Software).unwrap();
        let mut target = renderer.offscreen(Size { w: 8, h: 8 }).unwrap();
        let mut p = target.begin().unwrap();
        let out = r(0, 0, 1, 1);
        let small = Obscured {
            bitmap: p.new_scratch(out.size()).unwrap(),
            used: out.size(),
            dest: out,
            shown: out,
            blocks: false,
            feather: None,
            cut: None,
        };
        let wide = Obscured {
            bitmap: p.new_scratch(Size { w: STEP + 1, h: 1 }).unwrap(),
            ..small.clone()
        };
        // No drawing into these bitmaps, so they can stand for many allocations.
        p.keep_blur(0, None, small.clone());
        p.keep_blur(0, None, wide.clone());
        assert_eq!(p.target.res.scratch.result_pixels, wide.bitmap_pixels());
        let n = (KEEP_RESULT_PIXELS / small.bitmap_pixels()).min(KEEP_RESULTS as u64);
        for key in 0..n {
            p.keep_blur(key, None, small.clone());
        }
        assert!(p.kept_blur(0, None, out).is_some());
        p.keep_blur(n, None, small);
        assert!(p.kept_blur(1, None, out).is_none());
        assert!(p.kept_blur(0, None, out).is_some());
        p.keep_blur(0, None, wide);
        let scratch = &mut p.target.res.scratch;
        assert_eq!(scratch.results.iter().filter(|k| k.key == 0).count(), 1);
        let pixels: u64 = scratch
            .results
            .iter()
            .map(|k| k.result.bitmap_pixels())
            .sum();
        assert_eq!(scratch.result_pixels, pixels);
        assert!(pixels <= KEEP_RESULT_PIXELS && scratch.results.len() <= KEEP_RESULTS);
        scratch.trim();
        assert!(scratch.results.is_empty());
        assert_eq!(scratch.result_pixels, 0);
        p.finish().unwrap();
    }

    fn b(look: BlurLook, strength: u8) -> Blur {
        Blur {
            rect: RectF {
                left: 10.5,
                top: 20.0,
                right: 99.2,
                bottom: 60.0,
            },
            look,
            strength,
        }
    }

    #[test]
    fn pieces_cover_a_long_blur_once_and_fit_one_bitmap() {
        let paints = r(3, -120, 9000, 20_050);
        let all = pieces(paints, r(-50, -500, 9999, 30_000));
        // Every pixel in one piece's cut, and each works out more past it.
        let area = |r: &Rect| u64::from(r.width()) * u64::from(r.height());
        assert_eq!(all.iter().map(|(c, _)| area(c)).sum::<u64>(), area(&paints));
        for (i, (cut, held)) in all.iter().enumerate() {
            assert_eq!(cut.intersect(held), Some(*cut));
            assert!(fits_one_bitmap(grow(*held, 400)));
            assert!(all[..i].iter().all(|(c, _)| c.intersect(cut).is_none()));
        }
        // Another part shown gives the same pieces, whole.
        let part = pieces(paints, r(10, 5000, 20, 5010));
        assert_eq!(part.len(), 1);
        assert!(all.contains(&part[0]));
        assert!(!fits_one_bitmap(paints));
    }

    #[test]
    fn the_rect_rounds_outwards() {
        assert_eq!(pixel_rect(&b(BlurLook::Blur, 1)), Some(r(10, 20, 100, 60)));
        let mut thin = b(BlurLook::Blur, 1);
        thin.rect.bottom = thin.rect.top;
        assert_eq!(pixel_rect(&thin), None);
    }

    #[test]
    fn pixelate_reads_whole_blocks_inside_the_rect() {
        // Blocks of 24 from 10, 20; the last ones cut at 100 and 60.
        let p = b(BlurLook::Pixelate, 1);
        let rect = r(10, 20, 100, 60);
        assert_eq!(
            input_area(&p, rect, r(30, 30, 31, 31)),
            Some(r(10, 20, 34, 44))
        );
        assert_eq!(
            input_area(&p, rect, r(95, 55, 200, 200)),
            Some(r(82, 44, 100, 60))
        );
        assert_eq!(input_area(&p, rect, r(0, 0, 5, 5)), None);
    }

    #[test]
    fn blur_reads_whole_blocks_of_the_picture_round_each_pixel() {
        let s = Blur {
            rect: RectF {
                left: -500.0,
                top: -500.0,
                right: 500.0,
                bottom: 500.0,
            },
            ..b(BlurLook::Blur, 1)
        };
        let rect = r(-500, -500, 500, 500);
        // Strength 1: blocks of 24 on the picture's grid, four blocks round each pixel.
        let a = input_area(&s, rect, r(0, 0, 10, 10)).unwrap_or_default();
        assert_eq!(a, r(-96, -96, 120, 120));
        // Moved, the box reads the same blocks: they belong to the picture.
        let moved = Blur {
            rect: RectF {
                left: -497.0,
                top: -499.0,
                right: 503.0,
                bottom: 501.0,
            },
            ..s
        };
        let a2 = input_area(&moved, r(-497, -499, 503, 501), r(0, 0, 10, 10));
        assert_eq!(a2, Some(a));
    }

    #[test]
    fn a_blur_paints_its_band_and_reads_round_its_box() {
        // Strength 4: a band of 7, a reach of 142.
        let s = b(BlurLook::Blur, 4);
        let rect = r(10, 20, 100, 60);
        assert_eq!(paint_rect(&s), Some(r(3, 13, 107, 67)));
        // The whole of it reads no further than the reach round the box.
        let a = input_area(&s, rect, r(-1000, -1000, 1000, 1000)).unwrap_or_default();
        assert_eq!(a, r(-108, -108, 216, 189));
        // A pixelation paints and reads its box only.
        let px = b(BlurLook::Pixelate, 4);
        assert_eq!(paint_rect(&px), Some(rect));
    }

    #[test]
    fn the_feather_falls_from_one_to_nothing_smoothly() {
        assert_eq!(feather_alpha(0.0), 1.0);
        assert_eq!(feather_alpha(1.0), 0.0);
        assert!((feather_alpha(0.5) - 0.5).abs() < 1e-6);
        let mut last = 1.0;
        for i in 1..=20 {
            let a = feather_alpha(i as f32 / 20.0);
            assert!(a <= last, "{i}");
            last = a;
        }
    }
}

mod spotlight;
pub use spotlight::SpotlightLayer;
