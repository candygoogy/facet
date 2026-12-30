//! Frame choices and redaction-aware Match sampling. A document without a
//! frame needs no samples, background image or render resources.

use crate::{BlurLook, Document, Object, blur_feather};
use snip_geometry::frame::wallpaper::Wallpaper;
use snip_geometry::frame::{Layout, Shape};
use snip_geometry::{Point, Rect};
use std::sync::Arc;

/// Swatches in the Colour row. The sixth button uses the remembered custom RGB.
pub const COLOURS: [[u8; 3]; 5] = [
    [255, 255, 255],
    [232, 230, 225],
    [31, 31, 31],
    [242, 193, 78],
    [58, 125, 107],
];

/// Store as an option alongside the crop. None is off, even if a style was remembered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Dimensions and effects around the picture.
    pub shape: Shape,
    /// What to paint under the picture and its shadow.
    pub background: Background,
}

/// A snapshot never has to reopen the wallpaper or remember its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Background {
    /// One of three palettes inferred from the current visible picture.
    Match(u8),
    /// One of six fixed gradients.
    Gradient(u8),
    /// An RGB swatch or a custom colour.
    Colour([u8; 3]),
    /// A frozen view of one monitor, with the blur slider at 0 to 100.
    Wallpaper {
        /// The unblurred monitor image, shared through undo, redo and output.
        image: Arc<Wallpaper>,
        /// Zero keeps the image sharp.
        blur: u8,
    },
    /// Transparent. The preview's chequerboard is outside this layer.
    None,
}

/// Dominant hue in degrees, or no hue for a neutral, transparent or hidden
/// picture. The callback reads a *finished* pixel in document coordinates.
/// Don't even ask for colours in a blur (including its feather) or black box.
/// A blurred average can otherwise reveal a colour from under a redaction.
pub fn accent(
    layout: Layout,
    doc: &Document,
    mut pixel: impl FnMut(Point) -> [u8; 4],
) -> Option<f32> {
    accent_samples(layout, doc, |_, point| pixel(point))
}

/// As [`accent`], with the same grid index that [`samples`] supplied.
/// Read a cached grid directly, without rounding picture positions twice.
pub fn accent_samples(
    layout: Layout,
    doc: &Document,
    mut pixel: impl FnMut(usize, Point) -> [u8; 4],
) -> Option<f32> {
    let mut buckets = [(0f32, 0f32); 36];
    // Bin by 10 degrees. Strong colours on small controls should beat the
    // near-white background without letting a single bright pixel decide.
    visit(layout.source(), doc, layout.radius(), |i, p| {
        let [b, g, r, a] = pixel(i, p);
        if a == 0 {
            return;
        }
        let hi = r.max(g).max(b);
        let chroma = hi - r.min(g).min(b);
        if chroma <= 8 {
            return;
        }
        let delta = |a, b| (f32::from(a) - f32::from(b)) / f32::from(chroma);
        let sector = if hi == r {
            delta(g, b)
        } else if hi == g {
            2. + delta(b, r)
        } else {
            4. + delta(r, g)
        };
        let hue = (sector * 60.).rem_euclid(360.);
        let weight = f32::from(chroma - 8).powi(2);
        let bucket = &mut buckets[(hue as usize / 10).min(35)];
        bucket.0 += weight;
        bucket.1 += hue * weight;
    });
    let (weight, total) = buckets.into_iter().max_by(|a, b| a.0.total_cmp(&b.0))?;
    (weight > 0.).then(|| total / weight)
}

/// The exact Match grid before rounding the picture corners. Only
/// unprotected positions are offered to the sampler.
pub fn samples(crop: Rect, doc: &Document, take: impl FnMut(usize, Point)) {
    visit(crop, doc, 0., take);
}

fn visit(crop: Rect, doc: &Document, r: f32, mut take: impl FnMut(usize, Point)) {
    let (nx, ny) = (crop.width().min(128), crop.height().min(128));
    for j in 0..ny {
        let y = sample(j, ny, crop.height());
        let mut hidden = [false; 128];
        for (_, obj) in doc.objects() {
            let Some(protected) = protected(obj) else {
                continue;
            };
            let row = crop.top + y;
            if row >= protected.top && row < protected.bottom {
                for (i, skip) in hidden[..nx as usize].iter_mut().enumerate() {
                    let x = crop.left + sample(i as u32, nx, crop.width());
                    *skip |= x >= protected.left && x < protected.right;
                }
            }
        }
        let dy = (r - (y.min(crop.height() as i32 - 1 - y) as f32 + 0.5)).max(0.);
        for (i, skip) in hidden[..nx as usize].iter().enumerate() {
            if *skip {
                continue;
            }
            let x = sample(i as u32, nx, crop.width());
            let dx = (r - (x.min(crop.width() as i32 - 1 - x) as f32 + 0.5)).max(0.);
            if dx * dx + dy * dy > r * r {
                continue;
            }
            take(
                j as usize * nx as usize + i,
                Point {
                    x: crop.left + x,
                    y: crop.top + y,
                },
            );
        }
    }
}

/// Pixels excluded from source sampling by Match and Spotlight.
pub fn protected(obj: &Object) -> Option<Rect> {
    Some(match obj {
        Object::Redaction(boxed) => boxed.rect.whole_pixels(),
        Object::Blur(b) => {
            let r = b.rect.whole_pixels();
            if b.look == BlurLook::Blur {
                let amount = blur_feather(b.strength) as i32;
                Rect {
                    left: r.left.saturating_sub(amount),
                    top: r.top.saturating_sub(amount),
                    right: r.right.saturating_add(amount),
                    bottom: r.bottom.saturating_add(amount),
                }
            } else {
                r
            }
        }
        _ => return None,
    })
}

fn sample(i: u32, count: u32, side: u32) -> i32 {
    ((2 * i + 1) * side / (2 * count)) as i32
}

#[cfg(test)]
mod tests;
