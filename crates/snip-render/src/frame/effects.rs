//! Soft shadows use only the corners and one repeatable row/column between
//! them. Wallpaper blur is prepared once in sheet coordinates, with three
//! standard deviations of overscan. Neither kernel ever ends at a tile edge.

use snip_geometry::frame::{
    Layout,
    wallpaper::{Sampler, Wallpaper},
};
use snip_geometry::{Bitmap, Rect, Size};

use super::blank;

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
        for j in 0..y.len {
            for i in 0..x.len {
                mask.push([coverage(rect, r, i as i32, j as i32)]);
            }
        }
        soften(&mut mask, x.len, sigma)?;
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

/// Three separable box passes. Split the two outer samples fractionally so
/// narrow blurs change smoothly. Each pass has variance sigma²/3.
fn soften<const N: usize>(pixels: &mut [[u8; N]], w: usize, sigma: f32) -> Option<()> {
    let h = pixels.len() / w;
    let mut line = Vec::new();
    line.try_reserve_exact(w.max(h)).ok()?;
    soften_with(pixels, w, sigma, &mut line);
    Some(())
}

fn soften_with<const N: usize>(
    pixels: &mut [[u8; N]],
    w: usize,
    sigma: f32,
    line: &mut Vec<[u8; N]>,
) {
    let h = pixels.len() / w;
    let s2 = sigma * sigma;
    let r = ((s2 + 0.25).sqrt() - 0.5).floor();
    let fraction = (2. * r + 1.) * (s2 - r * (r + 1.)) / (2. * (3. * (r + 1.).powi(2) - s2));
    let side = (fraction * 256.).round() as u32;
    let radius = r as usize;
    let divisor = (2 * radius as u32 + 1) * 256 + side * 2;
    for (count, len, step, stride) in [(h, w, 1, w), (w, h, w, 1)] {
        for j in 0..count {
            let at = j * stride;
            for _ in 0..3 {
                line.clear();
                line.extend((0..len).map(|i| pixels[at + i * step]));
                let mut sum = line[0].map(|v| u32::from(v) * (radius as u32 + 1));
                for k in 1..=radius {
                    for (n, v) in sum.iter_mut().zip(line[k.min(len - 1)]) {
                        *n += u32::from(v);
                    }
                }
                for i in 0..len {
                    let before = line[i.saturating_sub(radius + 1)];
                    let after = line[(i + radius + 1).min(len - 1)];
                    let leave = line[i.saturating_sub(radius)];
                    pixels[at + i * step] = std::array::from_fn(|c| {
                        let value =
                            sum[c] * 256 + (u32::from(before[c]) + u32::from(after[c])) * side;
                        sum[c] = sum[c] + u32::from(after[c]) - u32::from(leave[c]);
                        ((value + divisor / 2) / divisor) as u8
                    });
                }
            }
        }
    }
}

const TILE_W: usize = 512;
const TILE_H: usize = 64;

/// A large, nearly sharp wallpaper must not be sampled on a coarser
/// grid just to fit working storage. Retain one row of overlapping tiles.
/// An opaque picture usually leaves only the first and last tile to draw.
pub(super) struct Tiles<'a> {
    cover: Cover<'a>,
    step: f32,
    margin: f32,
    sigma: f32,
    apron: usize,
    cache: std::cell::RefCell<Band>,
}

struct Band {
    columns: Vec<(usize, Bitmap)>,
    line: Vec<[u8; 4]>,
}

impl<'a> Tiles<'a> {
    fn new(cover: Cover<'a>, size: Size, step: f32, margin: f32, sigma: f32) -> Option<Self> {
        let sigma = sigma / step;
        // Full support of three box passes plus bilinear reconstruction.
        let apron = 3 * sigma.ceil() as usize + 2;
        let tile = Size {
            w: (TILE_W + 2 * apron) as u32,
            h: (TILE_H + 2 * apron) as u32,
        };
        let mut line = Vec::new();
        line.try_reserve_exact(tile.w as usize).ok()?;
        let mut columns = Vec::new();
        for _ in 0..(size.w as usize).div_ceil(TILE_W) {
            columns.push((usize::MAX, blank(tile)?));
        }
        Some(Self {
            cover,
            step,
            margin,
            sigma,
            apron,
            cache: std::cell::RefCell::new(Band { columns, line }),
        })
    }

    fn at(&self, x: f32, y: f32) -> [u8; 4] {
        let (u, v) = ((x + self.margin) / self.step, (y + self.margin) / self.step);
        let (col, row) = (u as usize / TILE_W, v as usize / TILE_H);
        let left = (col * TILE_W) as f32 - self.apron as f32;
        let top = (row * TILE_H) as f32 - self.apron as f32;
        let mut band = self.cache.borrow_mut();
        let Band { columns, line } = &mut *band;
        let (tag, tile) = &mut columns[col];
        if *tag != row {
            let w = tile.size.w as usize;
            let pixels = tile.bgra.as_chunks_mut::<4>().0;
            for (j, scan) in pixels.chunks_exact_mut(w).enumerate() {
                let py = (top + j as f32 + 0.5) * self.step - self.margin;
                for (i, p) in scan.iter_mut().enumerate() {
                    *p = self
                        .cover
                        .at((left + i as f32 + 0.5) * self.step - self.margin, py);
                }
            }
            soften_with(pixels, w, self.sigma, line);
            *tag = row;
        }
        Sampler::new(tile).map_or([0; 4], |s| s.at(u - left, v - top))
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
        Self::scaled(wallpaper, size, blur, 1.)
    }
    pub(super) fn scaled(
        wallpaper: &'a Wallpaper,
        size: Size,
        blur: u8,
        factor: f32,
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
        if u64::from(reduced.w) * u64::from(reduced.h) > 16_000_000
            || reduced.w.max(reduced.h) > 65536
        {
            return Some(Self::Tiled(Tiles::new(
                cover, reduced, step, margin, sigma,
            )?));
        }
        let mut bitmap = blank(reduced)?;
        for (j, row) in bitmap
            .bgra
            .chunks_exact_mut(reduced.w as usize * 4)
            .enumerate()
        {
            let y = (j as f32 + 0.5) * step - margin;
            for (i, p) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                *p = cover.at((i as f32 + 0.5) * step - margin, y);
            }
        }
        soften(
            bitmap.bgra.as_chunks_mut::<4>().0,
            reduced.w as usize,
            sigma / step,
        )?;
        Some(Self::Soft {
            bitmap,
            step,
            margin,
        })
    }

    pub(super) fn at(&self, x: f32, y: f32) -> [u8; 4] {
        match self {
            Self::Sharp(cover) => cover.at(x, y),
            Self::Tiled(tiles) => tiles.at(x, y),
            Self::Soft {
                bitmap,
                step,
                margin,
            } => Sampler::new(bitmap)
                .map_or([0; 4], |s| s.at((x + margin) / step, (y + margin) / step)),
        }
    }
}
