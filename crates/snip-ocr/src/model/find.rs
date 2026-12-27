//! Turn the finder's probability map into straight or sloping text strips.

use rten::Model;
use rten_tensor::{NdTensor, Tensor, prelude::*};
use snip_geometry::Bitmap;

use super::{Strip, sample};

pub(super) fn find(model: &Model, b: &Bitmap) -> Option<Vec<Strip>> {
    let (width, height) = (b.size.w as usize, b.size.h as usize);
    // Without a border the finder can miss a tightly cropped single button.
    let margin = if width.min(height) < 48 { 16 } else { 0 };
    let scale = if width.max(height) < 200 { 2 } else { 1 };
    let stride = |n: usize| (((n + 2 * margin) * scale + 16) / 32).max(1) * 32;
    let (w, h) = (stride(width), stride(height));
    let dx = (width + 2 * margin) as f32 / w as f32;
    let dy = (height + 2 * margin) as f32 / h as f32;
    let pad = margin as f32;
    let mut input = vec![0.; 3 * w * h];
    let (blue, rest) = input.split_at_mut(w * h);
    let (green, red) = rest.split_at_mut(w * h);
    for y in 0..h {
        let v = (y as f32 + 0.5) * dy - 0.5 - pad;
        for x in 0..w {
            let [b, g, r] = sample(b, (x as f32 + 0.5) * dx - 0.5 - pad, v);
            let i = y * w + x;
            blue[i] = (b / 255. - 0.485) / 0.229;
            green[i] = (g / 255. - 0.456) / 0.224;
            red[i] = (r / 255. - 0.406) / 0.225;
        }
    }
    let input = NdTensor::from_data([1, 3, h, w], input);
    let out: Tensor<f32> = model
        .run_one(input.view().into(), None)
        .ok()?
        .try_into()
        .ok()?;
    if out.shape() != [1, 1, h, w] {
        return None;
    }
    regions(out.data()?, w, h, dx, dy, pad)
}

/// Eight-connected pixels above the model's DB threshold. Visit each once,
/// irrespective of the number of holes or the shape of the component.
fn regions(map: &[f32], w: usize, h: usize, dx: f32, dy: f32, pad: f32) -> Option<Vec<Strip>> {
    let mut ink: Vec<bool> = map.iter().map(|&v| v > 0.2).collect();
    let mut queue = Vec::new();
    let mut lines = Vec::new();
    for start in 0..ink.len() {
        if !ink[start] {
            continue;
        }
        queue.clear();
        queue.push(start);
        ink[start] = false;
        let mut sum = 0.;
        let mut next = 0;
        while next < queue.len() {
            let at = queue[next];
            next += 1;
            let (x, y) = (at % w, at / w);
            sum += map[at];
            for v in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for u in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    let i = v * w + u;
                    if std::mem::take(&mut ink[i]) {
                        queue.push(i);
                    }
                }
            }
        }
        if queue.len() < 12 || sum < 0.4 * queue.len() as f32 {
            continue;
        }
        if let Some(strip) = fit(&queue, w, dx, dy, pad) {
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
fn fit(pixels: &[usize], stride: usize, dx: f32, dy: f32, pad: f32) -> Option<Strip> {
    let points = || {
        pixels.iter().map(|i| {
            (
                (i % stride) as f32 * dx - pad,
                (i / stride) as f32 * dy - pad,
            )
        })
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
    fn excessive_or_faint_regions_do_not_reach_the_reader() {
        let mut mask = vec![0.; 128 * 128];
        for y in 0..128 {
            for x in 0..128 {
                if y % 8 < 5 && x % 8 < 5 {
                    mask[128 * y + x] = 0.35;
                }
            }
        }
        assert!(regions(&mask, 128, 128, 1., 1., 0.).unwrap().is_empty());
        for v in &mut mask {
            *v *= 2.;
        }
        assert!(regions(&mask, 128, 128, 1., 1., 0.).is_none());
    }
}
