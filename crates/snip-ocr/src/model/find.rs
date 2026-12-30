//! Turn the finder's probability map into straight or sloping text strips.

use rten::Model;
use rten_tensor::{NdTensor, Tensor, prelude::*};
use snip_geometry::Bitmap;

use super::{Strip, sample_grid};

const TILE_PIXELS: usize = 600_000;
const CONTEXT: usize = 32;

/// One scale and sampling origin across the entire probability map. Only
/// the finder sees the smaller image. The reader samples original pixels.
struct Grid {
    w: usize,
    h: usize,
    dx: f32,
    dy: f32,
    pad: f32,
}

impl Grid {
    fn new(width: usize, height: usize) -> Self {
        // Without a border the finder can miss a tightly cropped single button.
        let margin = if width.min(height) < 48 { 16 } else { 0 };
        let longest = width.max(height);
        let scale = if longest < 200 {
            2.
        } else {
            // Retain at least half resolution for small type until the
            // two-tile limit. A 1080p selection fits in a single tile.
            let area = (width * height) as f32;
            let target = (area / 4.).clamp(super::NATIVE_PIXELS as f32, 800_000.);
            (target / area)
                .sqrt()
                .min(2048. / (longest + 2 * margin) as f32)
                .min(1.)
        };
        let stride = |n: usize| (((n as f32 * scale) as usize + 16) / 32).max(1) * 32;
        let (width, height) = (width + 2 * margin, height + 2 * margin);
        let (w, h) = (stride(width), stride(height));
        Self {
            w,
            h,
            dx: width as f32 / w as f32,
            dy: height as f32 / h as f32,
            pad: margin as f32,
        }
    }
}

pub(super) fn find(model: &Model, b: &Bitmap) -> Option<(Vec<Strip>, usize)> {
    let grid = Grid::new(b.size.w as usize, b.size.h as usize);
    let Grid { w, h, dx, dy, pad } = grid;
    if w * h <= TILE_PIXELS {
        let mut map = tile(model, b, &grid, 0, h)?;
        return Some((regions(map.data_mut()?, w, h, dx, dy, pad)?, w * h));
    }
    // Keep only the interior rows from each tile. Joining probabilities
    // before finding components lets a sloping line cross the seam once.
    // Run one tile at a time: each already occupies the inference pool.
    let split = h / 64 * 32;
    let mut map = Vec::with_capacity(w * h);
    let upper = tile(model, b, &grid, 0, split + CONTEXT)?;
    map.extend_from_slice(&upper.data()?[..split * w]);
    drop(upper);
    let lower = tile(model, b, &grid, split - CONTEXT, h - split + CONTEXT)?;
    map.extend_from_slice(&lower.data()?[CONTEXT * w..]);
    Some((regions(&mut map, w, h, dx, dy, pad)?, w * (h + 2 * CONTEXT)))
}

fn tile(model: &Model, b: &Bitmap, grid: &Grid, top: usize, h: usize) -> Option<Tensor<f32>> {
    probabilities(model, tile_input(b, grid, top, h)?)
}

fn tile_input(b: &Bitmap, grid: &Grid, top: usize, h: usize) -> Option<NdTensor<f32, 4>> {
    let Grid { w, dx, dy, pad, .. } = *grid;
    let cells = w.checked_mul(h)?;
    if !(1..=TILE_PIXELS).contains(&cells) {
        return None;
    }
    let mut input = vec![0.; 3 * cells];
    let (blue, rest) = input.split_at_mut(cells);
    let (green, red) = rest.split_at_mut(cells);
    let parallel = cells >= super::PARALLEL_SAMPLES;
    let rows = if parallel { h.div_ceil(4) } else { h };
    let stripes = blue
        .chunks_mut(w * rows)
        .zip(green.chunks_mut(w * rows))
        .zip(red.chunks_mut(w * rows))
        .enumerate();
    super::sample_parts(stripes, parallel, |(stripe, ((blue, green), red))| {
        let y0 = top + stripe * rows;
        let y1 = y0 + blue.len() / w;
        sample_grid(
            b,
            (0..w).map(|x| (x as f32 + 0.5) * dx - 0.5 - pad),
            (y0..y1).map(|y| (y as f32 + 0.5) * dy - 0.5 - pad),
            w,
            |i, [b, g, r]| {
                blue[i] = (b / 255. - 0.485) / 0.229;
                green[i] = (g / 255. - 0.456) / 0.224;
                red[i] = (r / 255. - 0.406) / 0.225;
            },
        );
    })?;
    Some(NdTensor::from_data([1, 3, h, w], input))
}

/// The tile is no longer needed. Let RTen reuse its storage during inference.
fn probabilities(model: &Model, input: NdTensor<f32, 4>) -> Option<Tensor<f32>> {
    let [_, _, h, w] = input.shape();
    let out: Tensor<f32> = model.run_one(input.into(), None).ok()?.try_into().ok()?;
    (out.shape() == [1, 1, h, w]).then_some(out)
}

/// Eight-connected pixels above the model's DB threshold. Visit each once,
/// irrespective of the number of holes or the shape of the component.
/// This pass consumes the map. Add each probability and clear it at
/// enqueue time, preserving the summation order of the breadth-first walk.
fn regions(map: &mut [f32], w: usize, h: usize, dx: f32, dy: f32, pad: f32) -> Option<Vec<Strip>> {
    // Grid bounds both coordinates, even with padding and two tiles.
    debug_assert!(w <= 2048 && h <= 2048);
    let ink = |p: f32| p > 0.2;
    let mut queue = Vec::new();
    let mut lines = Vec::new();
    for start in 0..map.len() {
        if !ink(map[start]) {
            continue;
        }
        queue.clear();
        queue.push(((start % w) as u16, (start / w) as u16));
        let mut sum = std::mem::take(&mut map[start]);
        let mut next = 0;
        while next < queue.len() {
            let (x, y) = queue[next];
            next += 1;
            let (x, y) = (usize::from(x), usize::from(y));
            let lo = x.saturating_sub(1);
            let hi = (x + 2).min(w);
            for v in y.saturating_sub(1)..(y + 2).min(h) {
                for (offset, p) in map[v * w + lo..v * w + hi].iter_mut().enumerate() {
                    if ink(*p) {
                        sum += std::mem::take(p);
                        queue.push(((lo + offset) as u16, v as u16));
                    }
                }
            }
        }
        if queue.len() < 12 || sum < 0.4 * queue.len() as f32 {
            continue;
        }
        if let Some(strip) = fit(&queue, dx, dy, pad) {
            if lines.len() == super::MAX_LINES {
                return None;
            }
            lines.push(strip);
        }
    }
    Some(lines)
}

/// Fit the baseline in picture coordinates. Project onto its two axes to recover
/// the tight rectangle, then undo the shrink used in training (1.4 × area/perimeter).
fn fit(pixels: &[(u16, u16)], dx: f32, dy: f32, pad: f32) -> Option<Strip> {
    let points = || {
        pixels
            .iter()
            .map(|&(x, y)| (f32::from(x) * dx - pad, f32::from(y) * dy - pad))
    };
    let (mut sx, mut sy, mut xx, mut xy, mut yy) = (0., 0., 0., 0., 0.);
    for (x, y) in points() {
        let (x, y) = (x as f64, y as f64);
        sx += x;
        sy += y;
        xx += x * x;
        xy += x * y;
        yy += y * y;
    }
    let n = pixels.len() as f64;
    let (xx, xy, yy) = (xx - sx * sx / n, xy - sx * sy / n, yy - sy * sy / n);
    // Short, asymmetric words can look tilted even when level.
    let slope = if xx > 6. * yy && xy.abs() > 0.012 * xx {
        (xy / xx) as f32
    } else {
        0.
    };
    let (sin, cos) = slope.atan().sin_cos();
    let (mut l, mut r, mut t, mut b) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
    for (x, y) in points() {
        let (u, v) = (x * cos + y * sin, y * cos - x * sin);
        l = l.min(u);
        r = r.max(u);
        t = t.min(v);
        b = b.max(v);
    }
    let (w, h) = (r - l, b - t);
    if w < 3. || h < 2.5 {
        return None;
    }
    let extra = 1.4 * w * h / (2. * (w + h));
    let (u, v) = ((l + r) * 0.5, (t + b) * 0.5);
    Some(Strip {
        x: u * cos - v * sin,
        y: u * sin + v * cos,
        width: w + 2. * extra,
        height: h + 2. * extra,
        sin,
        cos,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_stripe_uses_the_same_rows_as_a_single_grid() {
        let mut b = Bitmap::new(snip_geometry::Size { w: 81, h: 79 });
        for (i, byte) in b.bgra.iter_mut().enumerate() {
            *byte = (i % 251) as u8;
        }
        let grid = Grid {
            w: 384,
            h: 320,
            dx: 0.25,
            dy: 0.3,
            pad: 6.,
        };
        let (top, h) = (21, 259);
        assert!(tile_input(&b, &grid, top, 0).is_none());
        assert!(grid.w * h >= super::super::PARALLEL_SAMPLES);
        let input = tile_input(&b, &grid, top, h).unwrap();
        let data = input.data().unwrap();
        for row in 0..h {
            for x in 0..grid.w {
                let px = (x as f32 + 0.5) * grid.dx - 0.5 - grid.pad;
                let py = ((top + row) as f32 + 0.5) * grid.dy - 0.5 - grid.pad;
                let [b, g, r] = super::super::sample(&b, px, py);
                let i = row * grid.w + x;
                assert_eq!(data[i], (b / 255. - 0.485) / 0.229);
                assert_eq!(data[grid.w * h + i], (g / 255. - 0.456) / 0.224);
                assert_eq!(data[2 * grid.w * h + i], (r / 255. - 0.406) / 0.225);
            }
        }
    }

    #[test]
    fn reusing_a_tile_preserves_every_finder_probability() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("models");
        let finder = crate::model::Engine::load(&folder).unwrap().finder;
        let data: Vec<_> = (0..3 * 64 * 96)
            .map(|i| (i % 251) as f32 / 50. - 2.5)
            .collect();
        let input = NdTensor::from_data([1, 3, 64, 96], data);
        let borrowed: Tensor<f32> = finder
            .run_one(input.view().into(), None)
            .unwrap()
            .try_into()
            .unwrap();
        let owned = probabilities(&finder, input).unwrap();
        assert_eq!(owned.shape(), borrowed.shape());
        assert!(
            owned
                .iter()
                .zip(borrowed.iter())
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }

    #[test]
    fn a_diagonal_region_survives_the_tile_seam_and_stops_at_the_row_edge() {
        let w = 2048;
        let mut map = vec![0.; w * 64];
        // Two blocks touch diagonally between rows 31 and 32. The stray
        // pixels at the other edge of the image are a separate component.
        for y in 29..35 {
            let left = if y < 32 { w - 10 } else { w - 5 };
            map[y * w + left..y * w + left + 5].fill(0.8);
        }
        map[33 * w..33 * w + 3].fill(0.9);
        map[31 * w + w - 5] = 0.2;
        map[32 * w + w - 6] = f32::NAN;
        let lines = regions(&mut map, w, 64, 1., 1., 0.).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!((lines[0].x, lines[0].y), (2042.5, 31.5));
        assert_eq!(lines[0].sin, 0.);
    }

    #[test]
    fn excessive_or_faint_regions_do_not_reach_the_reader() {
        let mut mask = vec![0.; 128 * 128];
        for y in 0..128 {
            for x in 0..128 {
                if y % 8 < 5 && x % 8 < 5 {
                    mask[128 * y + x] = 0.35;
                }
            }
        }
        assert!(
            regions(&mut mask.clone(), 128, 128, 1., 1., 0.)
                .unwrap()
                .is_empty()
        );
        for v in &mut mask {
            *v *= 2.;
        }
        assert!(regions(&mut mask, 128, 128, 1., 1., 0.).is_none());
    }
}
