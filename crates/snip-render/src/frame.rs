//! Full resolution Frame composition for the editor and every export. The
//! foreground is the existing cropped, painted document, never a new capture.
//! All coordinates, including kernel origins, are independent of tile size.

mod effects;
mod gradient;
pub mod preview;

use crate::ViewTransform;
use effects::{Shadow, Wall, coverage};
use gradient::Gradient;
use snip_draw::frame::{Background, Frame, accent};
use snip_draw::{Document, Object};
use snip_geometry::frame::{Layout, byte_len};
use snip_geometry::{Bitmap, PointF, Rect, Size};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// The existing invertible drawing transform with the outer sheet fitted at
/// `pan`. Use the same transform for tool input, text and zone rectangles.
pub fn view(layout: Layout, pan: PointF, scale: f32) -> ViewTransform {
    let p = layout.picture();
    let src = layout.source();
    ViewTransform {
        scale,
        offset: PointF {
            x: pan.x + (p.left as f32 - src.left as f32) * scale,
            y: pan.y + (p.top as f32 - src.top as f32) * scale,
        },
    }
}

/// Finish a full flattening. The disabled path just returns the owned buffer.
/// A failed composition must never trigger a copy of the original.
pub fn compose(flat: Bitmap, doc: &Document, crop: Rect, frame: Option<&Frame>) -> Option<Bitmap> {
    let Some(frame) = frame else {
        return Some(flat);
    };
    Prepared::new(frame, doc, crop, Picture::Finished(&flat))?.render()
}

/// Either a completed cropped flattening or the result of [`crate::painted_rows`].
/// Use only strips from this document revision, never an empty substitute for
/// a failed read-back. With no marks an empty slice gives a direct crop.
#[derive(Clone, Copy)]
pub enum Picture<'a> {
    /// Finished crop, exactly the size of the source rectangle.
    Finished(&'a Bitmap),
    /// The original source plus sorted, non-overlapping, full-crop-width strips.
    Rows {
        /// Whole immutable picture, with origin (0,0).
        base: &'a Bitmap,
        /// Each painted strip and its rectangle in source coordinates.
        strips: &'a [(Rect, Bitmap)],
    },
}

impl<'a> Picture<'a> {
    fn valid(self, crop: Rect, doc: &Document) -> bool {
        let valid = |b: &Bitmap| byte_len(b.size) == Some(b.bgra.len());
        let Self::Rows { base, strips } = self else {
            return matches!(self,Self::Finished(b) if b.size==crop.size() && valid(b));
        };
        if doc.spotlight().is_some()
            || !valid(base)
            || base.size != doc.canvas()
            || bounds(base.size).intersect(&crop) != Some(crop)
        {
            return false;
        }
        let mut next = crop.top;
        for (r, b) in strips {
            if r.left != crop.left
                || r.right != crop.right
                || r.top < next
                || r.bottom > crop.bottom
                || r.size() != b.size
                || !valid(b)
            {
                return false;
            }
            next = r.bottom;
        }
        // Never expose a row of the original through a missing redaction strip.
        for (_, obj) in doc.objects() {
            let protected = match obj {
                Object::Blur(b) => b.rect,
                Object::Redaction(b) => b.rect,
                _ => continue,
            };
            let Some(r) = protected.whole_pixels().intersect(&crop) else {
                continue;
            };
            let mut y = r.top;
            for (strip, _) in strips {
                if strip.top > y || y >= r.bottom {
                    break;
                }
                y = y.max(strip.bottom);
            }
            if y < r.bottom {
                return false;
            }
        }
        true
    }

    fn row(self, crop: Rect, y: i32) -> &'a [[u8; 4]] {
        let (bitmap, start) = match self {
            Self::Finished(b) => (b, (y - crop.top) as usize * crop.width() as usize),
            Self::Rows { base, strips } => {
                let i = strips.partition_point(|(r, _)| r.bottom <= y);
                if let Some((r, b)) = strips.get(i)
                    && r.top <= y
                {
                    (b, (y - r.top) as usize * b.size.w as usize)
                } else {
                    (base, y as usize * base.size.w as usize + crop.left as usize)
                }
            }
        };
        &bitmap.bgra.as_chunks::<4>().0[start..start + crop.width() as usize]
    }
}

/// Bytes from which work on pixels is shared between threads.
const SPLIT_BYTES: usize = 1 << 20;
/// Pieces of shared work. More than the threads, so a slow one holds up little.
const SHARES: usize = 16;
/// The calling thread and its helpers.
const PAINTERS: usize = 4;

/// Runs `task` for every index on this thread and the background helpers.
/// None if any of them failed.
fn split_all(count: usize, task: impl Fn(usize) -> Option<()> + Sync) -> Option<()> {
    let failed = AtomicBool::new(false);
    let ran = snip_win::split_background(count, &|i| {
        if !failed.load(Ordering::Relaxed) && task(i).is_none() {
            failed.store(true, Ordering::Relaxed);
        }
    });
    (ran && !failed.into_inner()).then_some(())
}

/// Hands out whole rows of `w` pixels with the number of the first one.
fn split_rows<T: Send>(
    pixels: &mut [T],
    w: usize,
    task: impl Fn(usize, &mut [T]) -> Option<()> + Sync,
) -> Option<()> {
    if w == 0 || std::mem::size_of_val(pixels) < SPLIT_BYTES {
        return task(0, pixels);
    }
    let share = (pixels.len() / w).div_ceil(SHARES);
    let parts: Vec<_> = pixels.chunks_mut(share * w).map(Mutex::new).collect();
    split_all(parts.len(), |i| {
        let mut part = parts[i].lock().unwrap_or_else(PoisonError::into_inner);
        task(i * share, &mut part)
    })
}

enum Paint<'a> {
    None,
    Solid([u8; 4]),
    Gradient(Gradient),
    Wallpaper(Wall<'a>),
}

/// A checked, immutable frame. Reuse it for every preview, row or tile
/// of the same revision. No second full-size picture is needed for tiling.
pub struct Prepared<'a> {
    layout: Layout,
    picture: Picture<'a>,
    paint: Paint<'a>,
    shadow: Option<Arc<Shadow>>,
}

impl<'a> Prepared<'a> {
    /// Prepare off the input thread. A refused size, bad source or failed
    /// allocation leaves the caller's previous frame intact.
    pub fn new(frame: &'a Frame, doc: &Document, crop: Rect, picture: Picture<'a>) -> Option<Self> {
        let layout = Layout::new(crop, frame.shape)?;
        if !picture.valid(crop, doc) {
            return None;
        }
        let size = layout.size();
        let paint = match &frame.background {
            Background::None => Paint::None,
            Background::Colour([r, g, b]) => Paint::Solid([*b, *g, *r, 255]),
            Background::Gradient(i) => Paint::Gradient(Gradient::preset(size, *i)?),
            Background::Match(i) => {
                let hue = accent(layout, doc, |p| {
                    picture.row(crop, p.y)[(p.x - crop.left) as usize]
                });
                Paint::Gradient(Gradient::matched(size, *i, hue)?)
            }
            Background::Wallpaper { image, blur } => {
                Paint::Wallpaper(Wall::new(image, size, *blur)?)
            }
        };
        let shadow = if layout.shadow() > 0. {
            Some(Arc::new(Shadow::new(layout)?))
        } else {
            None
        };
        Some(Self {
            layout,
            picture,
            paint,
            shadow,
        })
    }

    /// The checked mapping for display and input.
    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// Whole native output for copy or encoding.
    pub fn render(&self) -> Option<Bitmap> {
        self.tile(bounds(self.layout.size()))
    }

    /// A native tile, including any strength of blur or shadow across its edges.
    pub fn tile(&self, area: Rect) -> Option<Bitmap> {
        if bounds(self.layout.size()).intersect(&area) != Some(area) {
            return None;
        }
        let width = area.width() as usize * 4;
        let size = area.size();
        let len = byte_len(size)?;
        let mut bgra = Vec::<u8>::new();
        bgra.try_reserve_exact(len).ok()?;
        // Every thread touches its own rows first: on a tall page getting the
        // memory from Windows takes longer than drawing.
        if len >= SPLIT_BYTES
            && let Some(painters) = (0..PAINTERS)
                .map(|_| self.share())
                .collect::<Option<Vec<_>>>()
        {
            let painters = Mutex::new(painters);
            let done = split_rows(
                &mut bgra.spare_capacity_mut()[..len],
                width,
                |first, rows| {
                    let lock = || painters.lock().unwrap_or_else(PoisonError::into_inner);
                    let painter = lock().pop()?;
                    let drawn = (area.top + first as i32..)
                        .zip(rows.chunks_exact_mut(width))
                        .try_for_each(|(y, row)| {
                            for byte in row.iter_mut() {
                                byte.write(0);
                            }
                            // SAFETY: every byte of the row was just written.
                            painter.row(y, area.left, unsafe { row.assume_init_mut() })
                        });
                    lock().push(painter);
                    drawn
                },
            );
            if done.is_some() {
                // SAFETY: the shares cover all `len` bytes and each wrote every row.
                unsafe { bgra.set_len(len) };
                return Some(Bitmap { size, bgra });
            }
        }
        // Small, or a helper failed: all of it on this thread.
        bgra.resize(len, 0);
        for (y, row) in (area.top..area.bottom).zip(bgra.chunks_exact_mut(width)) {
            self.row(y, area.left, row)?;
        }
        Some(Bitmap { size, bgra })
    }

    /// The same frame for another thread.
    fn share(&self) -> Option<Self> {
        Some(Self {
            layout: self.layout,
            picture: self.picture,
            paint: match &self.paint {
                Paint::None => Paint::None,
                Paint::Solid(colour) => Paint::Solid(*colour),
                Paint::Gradient(g) => Paint::Gradient(*g),
                Paint::Wallpaper(w) => Paint::Wallpaper(w.share()?),
            },
            shadow: self.shadow.clone(),
        })
    }

    /// Paint a contiguous run of pixels into a caller-owned BGRA row.
    pub fn row(&self, y: i32, left: i32, out: &mut [u8]) -> Option<()> {
        let (pixels, tail) = out.as_chunks_mut::<4>();
        let size = self.layout.size();
        if !tail.is_empty()
            || y < 0
            || y >= size.h as i32
            || left < 0
            || left as usize + pixels.len() > size.w as usize
        {
            return None;
        }
        let source = self.source_row(y);
        let p = self.layout.picture();
        let right = left + pixels.len() as i32;
        // The large majority of a screenshot is the original, opaque picture.
        // Pull the middle of those rows through unchanged, without calculating
        // coverage, sampling a background or evaluating shadows per pixel.
        let inset = self.layout.radius().ceil() as i32;
        let begin = left.max(p.left + inset);
        let end = right.min(p.right - inset);
        let paint = |dest: &mut [[u8; 4]], start: i32| {
            for (i, pixel) in dest.iter_mut().enumerate() {
                *pixel = self.pixel(start + i as i32, y, source);
            }
        };
        if !source.is_empty() && begin < end {
            let src = &source[(begin - p.left) as usize..(end - p.left) as usize];
            if matches!(self.paint, Paint::None) || src.iter().all(|p| p[3] == 255) {
                let (before, rest) = pixels.split_at_mut((begin - left) as usize);
                let (centre, after) = rest.split_at_mut(src.len());
                paint(before, left);
                centre.copy_from_slice(src);
                paint(after, end);
                return Some(());
            }
        }
        paint(pixels, left);
        Some(())
    }

    /// Fit a completed picture in bounded space. Integrate every covered
    /// source pixel in premultiplied space, including fractional edge pixels.
    /// The editor itself uses the same cubic sampling as its unframed view.
    pub fn preview(&self, limit: Size) -> Option<Bitmap> {
        if limit.w == 0 || limit.h == 0 {
            return None;
        }
        let s = self.layout.size();
        if limit.w >= s.w && limit.h >= s.h {
            return self.render();
        }
        let scale = (limit.w as f64 / s.w as f64).min(limit.h as f64 / s.h as f64);
        let reduced = Size {
            w: (s.w as f64 * scale).round().max(1.) as u32,
            h: (s.h as f64 * scale).round().max(1.) as u32,
        };
        let mut out = blank(reduced)?;
        let mut row = vec![0; s.w as usize * 4];
        let mut sums = vec![[0u64; 4]; reduced.w as usize];
        let mut dst = out.bgra.as_chunks_mut::<4>().0.iter_mut();
        let area = u64::from(s.w) * u64::from(s.h);
        let mut remaining = s.h;
        for y in 0..s.h {
            self.row(y as i32, 0, &mut row)?;
            let mut input = row.as_chunks::<4>().0.iter();
            let mut left = 0;
            let mut pixel = [0; 4];
            let dy = remaining.min(reduced.h);
            for sum in &mut sums {
                let mut horizontal = [0u32; 4];
                let mut span = s.w;
                while span != 0 {
                    if left == 0 {
                        pixel = *input.next()?;
                        left = reduced.w;
                    }
                    let dx = left.min(span);
                    for (n, v) in horizontal.iter_mut().zip(pixel) {
                        *n += dx * u32::from(v);
                    }
                    span -= dx;
                    left -= dx;
                }
                for (n, v) in sum.iter_mut().zip(horizontal) {
                    *n += u64::from(dy) * u64::from(v);
                }
                if remaining == dy {
                    *dst.next()? = sum.map(|n| ((n + area / 2) / area) as u8);
                    *sum = horizontal.map(|v| u64::from(v) * u64::from(reduced.h - dy));
                }
            }
            if remaining == dy {
                remaining += s.h;
            }
            remaining -= reduced.h;
        }
        Some(out)
    }

    fn source_row(&self, y: i32) -> &[[u8; 4]] {
        let p = self.layout.picture();
        if y < p.top || y >= p.bottom {
            return &[];
        }
        let crop = self.layout.source();
        self.picture.row(crop, crop.top + (y - p.top))
    }

    fn pixel(&self, x: i32, y: i32, row: &[[u8; 4]]) -> [u8; 4] {
        let p = self.layout.picture();
        let mask = coverage(p, self.layout.radius(), x, y);
        let fg = if mask == 0 {
            [0; 4]
        } else {
            row[(x - p.left) as usize]
        };
        if mask == 255 && fg[3] == 255 {
            return fg;
        }
        let (u, v) = (x as f32 + 0.5, y as f32 + 0.5);
        let bg = match &self.paint {
            Paint::None if mask == 255 => return fg,
            Paint::None => [0; 4],
            Paint::Solid(colour) => *colour,
            Paint::Gradient(g) => g.at(u, v),
            Paint::Wallpaper(w) => w.at(u, v),
        };
        // Box shadows are clipped out of the picture, even through transparent
        // source pixels. At the antialiased edge mix the two complete layers.
        let shade = if mask == 255 {
            0
        } else {
            self.shadow.as_ref().map_or(0, |s| s.at(x, y))
        };
        let mul = |a: u8, b: u8| ((u16::from(a) * u16::from(b) + 127) / 255) as u8;
        std::array::from_fn(|c| {
            let inside = fg[c].saturating_add(mul(bg[c], 255 - fg[3]));
            let outside = mul(bg[c], 255 - shade) + if c == 3 { shade } else { 0 };
            mul(inside, mask).saturating_add(mul(outside, 255 - mask))
        })
    }
}

pub(crate) fn swatch(matched: bool, index: u8, hue: Option<u16>) -> Option<[(f32, [u8; 4]); 5]> {
    let size = Size { w: 100, h: 100 };
    let g = if matched {
        Gradient::matched(size, index, hue.map(|h| f32::from(h) * 0.1))?
    } else {
        Gradient::preset(size, index)?
    };
    Some([0., 0.25, 0.5, 0.75, 1.].map(|t| {
        let x = if matched && index == 1 { 1. - t } else { t };
        (t, g.at(100. * x, 100. * t))
    }))
}

fn bounds(s: Size) -> Rect {
    Rect {
        left: 0,
        top: 0,
        right: s.w as i32,
        bottom: s.h as i32,
    }
}

fn blank(size: Size) -> Option<Bitmap> {
    let n = byte_len(size)?;
    let mut bgra = Vec::new();
    bgra.try_reserve_exact(n).ok()?;
    bgra.resize(n, 0);
    Some(Bitmap { size, bgra })
}

#[cfg(test)]
mod tests;
