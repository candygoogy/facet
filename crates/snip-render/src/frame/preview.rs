//! Only the paper and the edge of the shadow need new textures. Leave the
//! original image and the drawing on the normal editor path, including its
//! high-quality cubic filter, tile cache and incremental ink rendering.

use super::*;

mod samples;
use crate::{Image, Painter};
pub use samples::Samples;
use snip_geometry::RectF;
use snip_geometry::frame::{Ratio, Shape};

/// Hue from the same masked, finished input used by native output.
pub fn hue(doc: &Document, layout: Layout, picture: Picture<'_>) -> Option<f32> {
    let crop = layout.source();
    if !picture.valid(crop, doc) {
        return None;
    }
    accent(layout, doc, |p| {
        picture.row(crop, p.y)[(p.x - crop.left) as usize]
    })
}

/// Input for a scalable shadow. The soft part is independent of the
/// background and the distance between the four corners.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Edge {
    source: Size,
    radius: u8,
    strength: u8,
}

impl Edge {
    /// Clamp long straight edges to the smallest repeatable centre.
    pub fn new(layout: Layout, shape: Shape) -> Self {
        let reach = Self::reach(shape.shadow, shape.corners);
        let s = layout.source().size();
        Self {
            source: Size {
                w: s.w.min(2 * reach + 1),
                h: s.h.min(2 * reach + 1),
            },
            radius: shape.corners,
            strength: shape.shadow,
        }
    }

    fn reach(strength: u8, corners: u8) -> u32 {
        u32::from(corners) + 6 * (0.30 * f32::from(strength)).ceil() as u32 + 3
    }

    fn margin(self) -> u32 {
        3 * (0.30 * f32::from(self.strength)).ceil() as u32
            + (0.26 * f32::from(self.strength)).ceil() as u32
            + 2
    }

    /// Build the native shadow once on a worker. There is no shadow behind
    /// transparent pixels inside the picture.
    pub fn bitmap(self) -> Option<Bitmap> {
        let layout = Layout::new(
            bounds(self.source),
            Shape {
                space: 0,
                corners: self.radius,
                shadow: self.strength,
                ratio: Ratio::Auto,
            },
        )?;
        let shadow = Shadow::new(layout)?;
        let m = self.margin();
        let size = Size {
            w: self.source.w + 2 * m,
            h: self.source.h + 2 * m,
        };
        let mut bitmap = blank(size)?;
        for (j, row) in bitmap
            .bgra
            .chunks_exact_mut(size.w as usize * 4)
            .enumerate()
        {
            let y = j as i32 - m as i32;
            for (i, p) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let x = i as i32 - m as i32;
                let visible = 255 - coverage(layout.picture(), layout.radius(), x, y);
                if visible > 0 {
                    p[3] = ((u16::from(shadow.at(x, y)) * u16::from(visible) + 127) / 255) as u8;
                }
            }
        }
        Some(bitmap)
    }

    /// Nine slices with the centre stretched only between two constant
    /// samples. Shared boundaries are computed once even at fractional zoom.
    pub fn paint(self, p: &mut Painter<'_>, image: &Image, picture: RectF, scale: f32) {
        let m = self.margin() as i32;
        let axis = |n: u32, first: f32, last: f32| {
            let half = n as i32 / 2;
            let source = [0, m + half, m + n as i32 - half, 2 * m + n as i32];
            let u = scale.min((last - first) / n as f32);
            let dest = [
                first - m as f32 * u,
                first + half as f32 * u,
                last - half as f32 * u,
                last + m as f32 * u,
            ];
            (source, dest)
        };
        let (sx, dx) = axis(self.source.w, picture.left, picture.right);
        let (sy, dy) = axis(self.source.h, picture.top, picture.bottom);
        for j in 0..3 {
            for i in 0..3 {
                let part = Rect {
                    left: sx[i],
                    right: sx[i + 1],
                    top: sy[j],
                    bottom: sy[j + 1],
                };
                if !part.is_empty() && dx[i + 1] > dx[i] && dy[j + 1] > dy[j] {
                    p.bitmap_quick(
                        image,
                        part,
                        RectF {
                            left: dx[i],
                            right: dx[i + 1],
                            top: dy[j],
                            bottom: dy[j + 1],
                        },
                    );
                }
            }
        }
    }
}

/// A backdrop independent of the foreground, ready to upload on the editor
/// thread. Gradient samples are in sheet coordinates, irrespective of zoom.
pub fn paper(background: &Background, size: Size, hue: Option<f32>, limit: Size) -> Option<Bitmap> {
    let g = match background {
        Background::Gradient(i) => Gradient::preset(size, *i)?,
        Background::Match(i) => Gradient::matched(size, *i, hue)?,
        Background::Wallpaper { image, blur } => {
            let factor = (limit.w as f32 / size.w as f32)
                .min(limit.h as f32 / size.h as f32)
                .min(1.);
            let reduced = Size {
                w: (size.w as f32 * factor).round().max(1.) as u32,
                h: (size.h as f32 * factor).round().max(1.) as u32,
            };
            let wall = Wall::scaled(image, reduced, *blur, factor)?;
            let mut out = blank(reduced)?;
            let row = reduced.w as usize;
            let paint = |wall: &Wall<'_>, first: usize, rows: &mut [[u8; 4]]| {
                for (j, line) in rows.chunks_exact_mut(row).enumerate() {
                    for (i, p) in line.iter_mut().enumerate() {
                        *p = wall.at(i as f32 + 0.5, (first + j) as f32 + 0.5);
                    }
                }
            };
            let pixels = out.bgra.as_chunks_mut::<4>().0;
            let walls = (0..PAINTERS).map(|_| wall.share()).collect();
            let shared = Option::<Vec<_>>::and_then(walls, |walls| {
                let walls = Mutex::new(walls);
                split_rows(pixels, row, |first, rows| {
                    let lock = || walls.lock().unwrap_or_else(PoisonError::into_inner);
                    let wall = lock().pop()?;
                    paint(&wall, first, rows);
                    lock().push(wall);
                    Some(())
                })
            });
            if shared.is_none() {
                paint(&wall, 0, out.bgra.as_chunks_mut::<4>().0);
            }
            return Some(out);
        }
        _ => return None,
    };
    let reduced = Size {
        w: size.w.min(128),
        h: size.h.min(128),
    };
    let dx = size.w as f32 / reduced.w as f32;
    let dy = size.h as f32 / reduced.h as f32;
    let mut out = blank(reduced)?;
    for (j, row) in out
        .bgra
        .chunks_exact_mut(reduced.w as usize * 4)
        .enumerate()
    {
        for (i, p) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = g.at((i as f32 + 0.5) * dx, (j as f32 + 0.5) * dy);
        }
    }
    Some(out)
}

/// A preview-only transparency grid, in window pixels.
pub fn checker(p: &mut Painter<'_>, sheet: RectF, canvas: Rect, dark: bool, step: i32) {
    let Some(area) = sheet.whole_pixels().intersect(&canvas) else {
        return;
    };
    let (a, b) = if dark {
        ([73, 69, 67, 255], [55, 51, 50, 255])
    } else {
        ([229, 229, 229, 255], [255; 4])
    };
    p.fill_rect(sheet, a);
    let step = step.max(1);
    let start = |x: i32, base: i32| base + (x - base).div_euclid(step) * step;
    let x0 = start(area.left, sheet.left as i32);
    let y0 = start(area.top, sheet.top as i32);
    p.clip(sheet, |p| {
        for y in (y0..area.bottom).step_by(step as usize) {
            let odd = ((y - sheet.top as i32) / step + (x0 - sheet.left as i32) / step) & 1;
            for x in (x0 + odd * step..area.right).step_by(2 * step as usize) {
                p.fill_rect(
                    Rect {
                        left: x,
                        top: y,
                        right: x + step,
                        bottom: y + step,
                    }
                    .into(),
                    b,
                );
            }
        }
    });
}
