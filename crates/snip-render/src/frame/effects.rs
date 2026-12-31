//! Soft shadows use only the corners and one repeatable row/column between
//! them. Wallpaper blur is prepared once in sheet coordinates, with three
//! standard deviations of overscan. Neither kernel ever ends at a tile edge.

use snip_geometry::frame::{
    Layout,
    wallpaper::{Sampler, Wallpaper},
};
use snip_geometry::{Bitmap, Rect, Size};

use super::{PAINTERS, SCRATCH_BYTES, SHARES, SPLIT_BYTES, blank, split_all, split_rows};

/// Antialiased rounded rectangle in native pixel coordinates.
pub(super) fn coverage(rect: Rect, r: f32, x: i32, y: i32) -> u8 {
    let dx = (x - rect.left).min(rect.right - 1 - x);
    let dy = (y - rect.top).min(rect.bottom - 1 - y);
    if dx.min(dy) < 0 {
        return 0;
    }
    let dx = r - dx as f32 - 0.5;
    let dy = r - dy as f32 - 0.5;
    if dx <= 0. || dy <= 0. {
        return 255;
    }
    ((r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0., 1.) * 255. + 0.5) as u8
}

pub(super) struct Shadow {
    layers: [Layer; 2],
}

impl Shadow {
    pub(super) fn new(layout: Layout) -> Option<Self> {
        let s = layout.shadow();
        Some(Self {
            layers: [
                Layer::new(layout, 2. * s, 3. * s, 0.25 * s)?,
                Layer::new(layout, 26. * s, 30. * s, 0.60 * s)?,
            ],
        })
    }

    pub(super) fn at(&self, x: i32, y: i32) -> u8 {
        let a = u16::from(self.layers[0].at(x, y));
        let b = u16::from(self.layers[1].at(x, y));
        (a + ((255 - a) * b + 127) / 255) as u8
    }
}

struct Layer {
    x: Axis,
    y: Axis,
    mask: Vec<[u8; 1]>,
}

struct Axis {
    first: i32,
    last: i32,
    len: usize,
}

impl Axis {
    fn new(start: i32, end: i32, margin: i32, r: i32) -> Self {
        let first = start - margin;
        let last = end + margin - 1;
        // Beyond r + margin the blurred edge is constant up to the far corner.
        let len = (last - first + 1).min(2 * (2 * margin + r) + 1) as usize;
        Self { first, last, len }
    }

    fn index(&self, p: i32) -> Option<usize> {
        if p < self.first || p > self.last {
            return None;
        }
        let near = (p - self.first) as usize;
        let far = (self.last - p) as usize;
        let mid = self.len / 2;
        Some(if near <= far {
            near.min(mid)
        } else {
            self.len - 1 - far.min(mid)
        })
    }
}

impl Layer {
    fn new(layout: Layout, dy: f32, sigma: f32, opacity: f32) -> Option<Self> {
        let p = layout.picture();
        let r = layout.radius();
        let margin = 3 * sigma.ceil() as i32 + 1;
        let x = Axis::new(p.left, p.right, margin, r.ceil() as i32);
        let y = Axis::new(
            p.top + dy.round() as i32,
            p.bottom + dy.round() as i32,
            margin,
            r.ceil() as i32,
        );
        let rect = Rect {
            left: margin,
            top: margin,
            right: x.len as i32 - margin,
            bottom: y.len as i32 - margin,
        };
        let mut mask = Vec::new();
        mask.try_reserve_exact(x.len * y.len).ok()?;
        mask.resize(x.len * y.len, [0]);
        fill_and_soften(&mut mask, x.len, sigma, |first, rows| {
            for (j, row) in (first..).zip(rows.chunks_exact_mut(x.len)) {
                for (i, v) in row.iter_mut().enumerate() {
                    *v = [coverage(rect, r, i as i32, j as i32)];
                }
            }
        })?;
        for v in &mut mask {
            v[0] = (f32::from(v[0]) * opacity + 0.5) as u8;
        }
        Some(Self { x, y, mask })
    }

    fn at(&self, x: i32, y: i32) -> u8 {
        match (self.x.index(x), self.y.index(y)) {
            (Some(i), Some(j)) => self.mask[j * self.x.len + i][0],
            _ => 0,
        }
    }
}

/// Fills `pixels` with `fill`, given the first row of each part, and blurs
/// them. After any failure both start over on this thread with one line of
/// scratch each way, because a half-blurred buffer must not be blurred again.
fn fill_and_soften<const N: usize>(
    pixels: &mut [[u8; N]],
    w: usize,
    sigma: f32,
    fill: impl Fn(usize, &mut [[u8; N]]) + Sync,
) -> Option<()> {
    let task = |first, rows: &mut [[u8; N]]| {
        fill(first, rows);
        Some(())
    };
    split_rows(pixels, w, |end| end, task)
        .and_then(|()| soften(pixels, w, sigma))
        .or_else(|| {
            fill(0, pixels);
            let (mut across, mut down) = (Lines::default(), Lines::<N>::default());
            soften_with(pixels, w, &Kernel::new(sigma), &mut across, &mut down)
        })
}

/// Three separable box passes. Split the two outer samples fractionally so
/// narrow blurs change smoothly. Each pass has variance sigma²/3.
/// On failure the pixels are left partly blurred.
fn soften<const N: usize>(pixels: &mut [[u8; N]], w: usize, sigma: f32) -> Option<()> {
    let kernel = Kernel::new(sigma);
    split_rows(
        pixels,
        w,
        |end| end,
        |_, rows| {
            let mut lines = Lines::default();
            rows.chunks_exact_mut(w)
                .try_for_each(|row| kernel.across(row, &mut lines))
        },
    )?;
    let bytes = pixels.as_flattened_mut();
    let stride = w * N;
    let blocks = stride.div_ceil(LANES);
    // Every thread holds two lines of LANES bytes a row, which adds up on a
    // very tall picture.
    let scratch = PAINTERS * 2 * LANES * (bytes.len() / stride);
    let alone = bytes.len() < SPLIT_BYTES || scratch > SCRATCH_BYTES;
    let share = blocks.div_ceil(if alone { 1 } else { SHARES });
    let columns = Columns::new(bytes, stride);
    split_all(blocks.div_ceil(share), |i| {
        let mut lines = Lines::<LANES>::default();
        (i * share..((i + 1) * share).min(blocks))
            // SAFETY: every share has its own blocks, so no byte has two writers.
            .try_for_each(|b| unsafe { kernel.down(&columns, b, &mut lines) })
    })
}

/// The same on this thread alone, `L` bytes of the columns at a time.
fn soften_with<const N: usize, const L: usize>(
    pixels: &mut [[u8; N]],
    w: usize,
    kernel: &Kernel,
    across: &mut Lines<N>,
    down: &mut Lines<L>,
) -> Option<()> {
    for row in pixels.chunks_exact_mut(w) {
        kernel.across(row, across)?;
    }
    let columns = Columns::new(pixels.as_flattened_mut(), w * N);
    // SAFETY: one block at a time, on this thread.
    (0..(w * N).div_ceil(L)).try_for_each(|b| unsafe { kernel.down(&columns, b, down) })
}

/// Bytes of neighbouring columns blurred together. The channels are
/// independent, so one loop serves masks and colours.
const LANES: usize = 64;

/// The line before a pass and after it.
struct Lines<const L: usize>(Vec<[u8; L]>, Vec<[u8; L]>);

impl<const L: usize> Default for Lines<L> {
    fn default() -> Self {
        Self(Vec::new(), Vec::new())
    }
}

impl<const L: usize> Lines<L> {
    fn fit(&mut self, len: usize) -> Option<()> {
        for line in [&mut self.0, &mut self.1] {
            if line.len() != len {
                line.clear();
                line.try_reserve_exact(len).ok()?;
                line.resize(len, [0; L]);
            }
        }
        Some(())
    }
}

/// The rows of one buffer, for writers that each keep to their own columns.
struct Columns<'a> {
    start: *mut u8,
    stride: usize,
    height: usize,
    borrow: std::marker::PhantomData<&'a mut [u8]>,
}

// SAFETY: `Kernel::down` is the only access, and its callers never give the
// same block of columns to two threads.
unsafe impl Sync for Columns<'_> {}

impl<'a> Columns<'a> {
    fn new(bytes: &'a mut [u8], stride: usize) -> Self {
        Self {
            start: bytes.as_mut_ptr(),
            stride,
            height: bytes.len() / stride,
            borrow: std::marker::PhantomData,
        }
    }
}

struct Kernel {
    radius: usize,
    side: u32,
    half: u32,
    /// 2^40 over the divisor, rounded up. The largest sum is below 2^23 and
    /// the divisor below 2^15, so the product gives the exact quotient.
    inverse: u64,
}

impl Kernel {
    fn new(sigma: f32) -> Self {
        let s2 = sigma * sigma;
        let r = ((s2 + 0.25).sqrt() - 0.5).floor();
        let fraction = (2. * r + 1.) * (s2 - r * (r + 1.)) / (2. * (3. * (r + 1.).powi(2) - s2));
        let side = (fraction * 256.).round() as u32;
        let radius = r as usize;
        let divisor = (2 * radius as u32 + 1) * 256 + side * 2;
        Self {
            radius,
            side,
            half: divisor / 2,
            inverse: (1u64 << 40).div_ceil(u64::from(divisor)),
        }
    }

    fn across<const N: usize>(&self, row: &mut [[u8; N]], lines: &mut Lines<N>) -> Option<()> {
        lines.fit(row.len())?;
        self.pass(row, &mut lines.0);
        self.pass(&lines.0, &mut lines.1);
        self.pass(&lines.1, row);
        Some(())
    }

    /// Blur block `b` of the columns, each `L` bytes wide.
    ///
    /// # Safety
    /// No other thread may use the same block of `columns` meanwhile.
    unsafe fn down<const L: usize>(
        &self,
        columns: &Columns<'_>,
        b: usize,
        lines: &mut Lines<L>,
    ) -> Option<()> {
        lines.fit(columns.height)?;
        let left = b * L;
        let n = L.min(columns.stride - left);
        for (y, line) in lines.0.iter_mut().enumerate() {
            // SAFETY: row `y` and `left..left + n` lie inside the borrowed buffer.
            let row = unsafe {
                std::slice::from_raw_parts(columns.start.add(y * columns.stride + left), n)
            };
            line[..n].copy_from_slice(row);
        }
        self.pass(&lines.0, &mut lines.1);
        self.pass(&lines.1, &mut lines.0);
        self.pass(&lines.0, &mut lines.1);
        for (y, line) in lines.1.iter().enumerate() {
            // SAFETY: as above, and this block has no other user.
            let row = unsafe {
                std::slice::from_raw_parts_mut(columns.start.add(y * columns.stride + left), n)
            };
            row.copy_from_slice(&line[..n]);
        }
        Some(())
    }

    fn pass<const L: usize>(&self, line: &[[u8; L]], out: &mut [[u8; L]]) {
        let (len, radius) = (line.len(), self.radius);
        let mut sum = line[0].map(|v| u32::from(v) * (radius as u32 + 1));
        for k in 1..=radius {
            for (n, v) in sum.iter_mut().zip(line[k.min(len - 1)]) {
                *n += u32::from(v);
            }
        }
        for (i, out) in out[..len].iter_mut().enumerate() {
            let before = &line[i.saturating_sub(radius + 1)];
            let after = &line[(i + radius + 1).min(len - 1)];
            let leave = &line[i.saturating_sub(radius)];
            for c in 0..L {
                let value = sum[c] * 256 + (u32::from(before[c]) + u32::from(after[c])) * self.side;
                sum[c] = sum[c] + u32::from(after[c]) - u32::from(leave[c]);
                out[c] = ((u64::from(value + self.half) * self.inverse) >> 40) as u8;
            }
        }
    }
}

/// Narrow, so a tile beside the picture reaches little behind it.
const TILE_W: usize = 128;
const TILE_H: usize = 64;

/// A nearly sharp wallpaper must not be sampled on a coarser grid just to
/// fit working storage, and most of it lies behind the picture. Each thread
/// blurs the overlapping tiles it draws, one at a time.
pub(super) struct Tiles<'a> {
    cover: Cover<'a>,
    size: Size,
    /// End the blur at the edge of the grid, as a blur of all of it does.
    /// Beyond 16 million samples it reads on past that edge.
    whole: bool,
    step: f32,
    margin: f32,
    kernel: Kernel,
    apron: usize,
}

/// The one tile a thread works on. It takes no memory until a pixel of a
/// tiled wallpaper is drawn.
pub(super) struct Brush {
    /// There was no memory for a tile, so pixels drawn with it are wrong.
    /// Look once after many pixels: a result for each one costs more.
    pub(super) failed: bool,
    cell: Option<(usize, usize)>,
    left: f32,
    top: f32,
    tile: Bitmap,
    across: Lines<4>,
    down: Lines<LANES>,
}

impl Default for Brush {
    fn default() -> Self {
        Self {
            failed: false,
            cell: None,
            left: 0.,
            top: 0.,
            tile: Bitmap {
                size: Size::default(),
                bgra: Vec::new(),
            },
            across: Lines::default(),
            down: Lines::default(),
        }
    }
}

impl Tiles<'_> {
    fn grid(&self, p: f32) -> f32 {
        (p + self.margin) / self.step
    }

    /// The first pixel after `p` that lies in another tile, `end` at most.
    fn next(&self, p: i32, end: i32, side: usize) -> i32 {
        let cell = |p: i32| self.grid(p as f32 + 0.5) as usize / side;
        let here = cell(p);
        (p + 1..end).find(|&q| cell(q) != here).unwrap_or(end)
    }

    // Apart from the plain wallpaper, whose loop it would slow by a third.
    #[inline(never)]
    fn at(&self, brush: &mut Brush, x: f32, y: f32) -> [u8; 4] {
        let (u, v) = (self.grid(x), self.grid(y));
        let cell = (u as usize / TILE_W, v as usize / TILE_H);
        if brush.failed || (brush.cell != Some(cell) && self.load(brush, cell).is_none()) {
            brush.failed = true;
            return [0; 4];
        }
        Sampler::new(&brush.tile).map_or([0; 4], |s| s.at(u - brush.left, v - brush.top))
    }

    fn load(&self, brush: &mut Brush, cell: (usize, usize)) -> Option<()> {
        let span = |start: usize, side: usize, end: u32| {
            let (from, to) = (start as i32 - self.apron as i32, start + side + self.apron);
            if self.whole {
                (from.max(0), to.min(end as usize) as i32)
            } else {
                (from, to as i32)
            }
        };
        let (left, right) = span(cell.0 * TILE_W, TILE_W, self.size.w);
        let (top, bottom) = span(cell.1 * TILE_H, TILE_H, self.size.h);
        let (w, h) = ((right - left) as usize, (bottom - top) as usize);
        brush.cell = None;
        (brush.left, brush.top) = (left as f32, top as f32);
        brush.tile.size = Size {
            w: w as u32,
            h: h as u32,
        };
        let bgra = &mut brush.tile.bgra;
        let len = w * h * 4;
        bgra.try_reserve_exact(len.saturating_sub(bgra.len()))
            .ok()?;
        bgra.resize(len, 0);
        let pixels = bgra.as_chunks_mut::<4>().0;
        for (j, scan) in pixels.chunks_exact_mut(w).enumerate() {
            let y = (brush.top + j as f32 + 0.5) * self.step - self.margin;
            for (i, p) in scan.iter_mut().enumerate() {
                let x = (brush.left + i as f32 + 0.5) * self.step - self.margin;
                *p = self.cover.at(x, y);
            }
        }
        soften_with(pixels, w, &self.kernel, &mut brush.across, &mut brush.down)?;
        brush.cell = Some(cell);
        Some(())
    }
}

pub(super) enum Wall<'a> {
    Sharp(Cover<'a>),
    Tiled(Tiles<'a>),
    Soft {
        bitmap: Bitmap,
        step: f32,
        margin: f32,
    },
}

#[derive(Clone, Copy)]
pub(super) struct Cover<'a> {
    wallpaper: &'a Wallpaper,
    scale: f32,
    left: f32,
    top: f32,
}

impl Cover<'_> {
    fn at(&self, x: f32, y: f32) -> [u8; 4] {
        self.wallpaper
            .sample(self.left + x * self.scale, self.top + y * self.scale)
    }
}

impl<'a> Wall<'a> {
    pub(super) fn new(wallpaper: &'a Wallpaper, size: Size, blur: u8) -> Option<Self> {
        Self::prepare(wallpaper, size, blur, 1., true)
    }

    /// For a picture of the wallpaper alone, where every pixel is needed.
    pub(super) fn scaled(
        wallpaper: &'a Wallpaper,
        size: Size,
        blur: u8,
        factor: f32,
    ) -> Option<Self> {
        Self::prepare(wallpaper, size, blur, factor, false)
    }

    fn prepare(
        wallpaper: &'a Wallpaper,
        size: Size,
        blur: u8,
        factor: f32,
        lazy: bool,
    ) -> Option<Self> {
        if blur > 100 {
            return None;
        }
        let sigma = 0.3 * f32::from(blur) * factor;
        let margin = 3. * sigma;
        let (w, h) = (size.w as f32, size.h as f32);
        let src = wallpaper.size();
        let scale = (src.w as f32 / (w + 2. * margin)).min(src.h as f32 / (h + 2. * margin));
        let cover = Cover {
            wallpaper,
            scale,
            left: (src.w as f32 - w * scale) * 0.5,
            top: (src.h as f32 - h * scale) * 0.5,
        };
        if blur == 0 {
            return Some(Self::Sharp(cover));
        }
        // Retain about two samples per sigma. Keep working storage bounded
        // even at the decoder limit, especially on nearly sharp tall pages.
        let step = (sigma * 0.5).floor().max(1.);
        let reduced = Size {
            w: ((w + 2. * margin) / step).ceil() as u32,
            h: ((h + 2. * margin) / step).ceil() as u32,
        };
        let whole = u64::from(reduced.w) * u64::from(reduced.h) <= 16_000_000
            && reduced.w.max(reduced.h) <= 65536;
        if !whole || (lazy && step == 1.) {
            let sigma = sigma / step;
            return Some(Self::Tiled(Tiles {
                cover,
                size: reduced,
                whole,
                step,
                margin,
                kernel: Kernel::new(sigma),
                // Full support of three box passes plus bilinear reconstruction.
                apron: 3 * sigma.ceil() as usize + 2,
            }));
        }
        let mut bitmap = blank(reduced)?;
        let row = reduced.w as usize;
        let pixels = bitmap.bgra.as_chunks_mut::<4>().0;
        fill_and_soften(pixels, row, sigma / step, |first, rows| {
            for (j, line) in (first..).zip(rows.chunks_exact_mut(row)) {
                let y = (j as f32 + 0.5) * step - margin;
                for (i, p) in line.iter_mut().enumerate() {
                    *p = cover.at((i as f32 + 0.5) * step - margin, y);
                }
            }
        })?;
        Some(Self::Soft {
            bitmap,
            step,
            margin,
        })
    }

    /// The end of the tiles that row `y` crosses, or the row after it when
    /// there are none. Shares of rows end here, so no tile is made twice.
    pub(super) fn rows_end(&self, y: i32, bottom: i32) -> i32 {
        match self {
            Self::Tiled(tiles) => tiles.next(y, bottom, TILE_H),
            _ => y + 1,
        }
    }

    /// Hands out `area` in parts that each need one tile at most. Any other
    /// order gives the same pixels but makes tiles again.
    pub(super) fn parts(&self, area: Rect, mut draw: impl FnMut(Rect) -> Option<()>) -> Option<()> {
        let Self::Tiled(tiles) = self else {
            return draw(area);
        };
        let mut top = area.top;
        while top < area.bottom {
            let bottom = tiles.next(top, area.bottom, TILE_H);
            let mut left = area.left;
            while left < area.right {
                let right = tiles.next(left, area.right, TILE_W);
                draw(Rect {
                    left,
                    top,
                    right,
                    bottom,
                })?;
                left = right;
            }
            top = bottom;
        }
        Some(())
    }

    /// Check [`Brush::failed`] once the pixels are drawn.
    #[inline(always)]
    pub(super) fn at(&self, brush: &mut Brush, x: f32, y: f32) -> [u8; 4] {
        match self {
            Self::Sharp(cover) => cover.at(x, y),
            Self::Tiled(tiles) => tiles.at(brush, x, y),
            Self::Soft {
                bitmap,
                step,
                margin,
            } => Sampler::new(bitmap)
                .map_or([0; 4], |s| s.at((x + margin) / step, (y + margin) / step)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three passes as one plain division per channel.
    fn divided<const N: usize>(pixels: &mut [[u8; N]], w: usize, sigma: f32) {
        let h = pixels.len() / w;
        let Kernel { radius, side, .. } = Kernel::new(sigma);
        let divisor = (2 * radius as u32 + 1) * 256 + side * 2;
        for (count, len, step, stride) in [(h, w, 1, w), (w, h, w, 1)] {
            for j in 0..count {
                for _ in 0..3 {
                    let line: Vec<_> = (0..len).map(|i| pixels[j * stride + i * step]).collect();
                    for i in 0..len {
                        let at = |d: i64| line[(i as i64 + d).clamp(0, len as i64 - 1) as usize];
                        let reach = radius as i64;
                        pixels[j * stride + i * step] = std::array::from_fn(|c| {
                            let sum: u32 = (-reach..=reach).map(|d| u32::from(at(d)[c])).sum();
                            let ends = u32::from(at(-reach - 1)[c]) + u32::from(at(reach + 1)[c]);
                            ((sum * 256 + ends * side + divisor / 2) / divisor) as u8
                        });
                    }
                }
            }
        }
    }

    fn noise<const N: usize>(count: usize) -> Vec<[u8; N]> {
        let mut seed = 0x9e37_79b9u32;
        (0..count)
            .map(|i| {
                std::array::from_fn(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    // Whole areas at both ends of the range, and noise.
                    [0, 255, seed as u8][i / 97 % 3]
                })
            })
            .collect()
    }

    #[test]
    fn every_blur_and_shadow_strength_rounds_like_a_division() {
        for strength in 1..=100u8 {
            let sigma = 0.3 * f32::from(strength);
            let native = sigma / (sigma * 0.5).floor().max(1.);
            // Widths on both sides of a block of columns, and one pixel.
            for (w, h) in [(37, 21), (16, 40), (1, 33), (66, 1)] {
                for sigma in [sigma, native] {
                    let mut fast = noise::<4>(w * h);
                    let mut plain = fast.clone();
                    soften(&mut fast, w, sigma).unwrap();
                    divided(&mut plain, w, sigma);
                    assert_eq!(fast, plain, "strength {strength} at {w} x {h}");
                }
            }
            let mut fast = noise::<1>(71 * 35);
            let mut plain = fast.clone();
            soften(&mut fast, 71, sigma).unwrap();
            divided(&mut plain, 71, sigma);
            assert_eq!(fast, plain, "mask {strength}");
        }
    }

    #[test]
    fn a_blur_shared_between_threads_is_the_same_picture() {
        let (w, h) = (613, 467);
        assert!(w * h * 4 > SPLIT_BYTES);
        for sigma in [0.3, 1.5, 3.9] {
            let mut fast = noise::<4>(w * h);
            let mut plain = fast.clone();
            soften(&mut fast, w, sigma).unwrap();
            divided(&mut plain, w, sigma);
            assert!(fast == plain, "sigma {sigma}");
        }
    }

    #[test]
    fn a_wallpaper_blurred_in_tiles_matches_one_blurred_whole() {
        let monitor = Rect {
            left: 0,
            top: 0,
            right: 90,
            bottom: 60,
        };
        let image = Bitmap {
            size: monitor.size(),
            bgra: noise::<4>(90 * 60).into_flattened(),
        };
        let fill = snip_geometry::frame::wallpaper::Position::Fill;
        let wallpaper = Wallpaper::new(monitor, monitor, fill, [0; 3], Some(image)).unwrap();
        for size in [Size { w: 301, h: 150 }, Size { w: 5, h: 3 }] {
            for blur in [1, 5, 13] {
                let tiles = Wall::new(&wallpaper, size, blur).unwrap();
                let whole = Wall::scaled(&wallpaper, size, blur, 1.).unwrap();
                assert!(matches!(tiles, Wall::Tiled(_)) && matches!(whole, Wall::Soft { .. }));
                let mut brush = Brush::default();
                for y in 0..size.h {
                    for x in 0..size.w {
                        let mut at =
                            |w: &Wall<'_>| w.at(&mut brush, x as f32 + 0.5, y as f32 + 0.5);
                        assert_eq!(at(&tiles), at(&whole), "blur {blur} at {x}, {y}");
                    }
                }
            }
        }
    }
}
