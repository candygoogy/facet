//! A frozen wallpaper and its placement. Keep the decoded image once, not
//! another full-size copy for every monitor, undo step or output size.

use super::byte_len;
use crate::{Bitmap, Rect, Size};

/// Desktop wallpaper position, in Windows order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    /// Actual pixels in the middle.
    Center,
    /// Repeat at native resolution across monitors.
    Tile,
    /// Fill the monitor, stretching both axes independently.
    Stretch,
    /// Show the whole image with bars in the desktop colour.
    Fit,
    /// Crop to cover the monitor.
    Fill,
    /// Cover the virtual desktop, showing the selected monitor's part.
    Span,
}

/// Pixel-only snapshot. An empty successful wallpaper uses the desktop colour.
#[derive(Debug, PartialEq, Eq)]
pub struct Wallpaper {
    monitor: Rect,
    area: Rect,
    position: Position,
    bgra: [u8; 4],
    image: Option<Bitmap>,
}

impl Wallpaper {
    /// Build a snapshot from physical monitor rectangles and the desktop RGB colour.
    pub fn new(
        monitor: Rect,
        desktop: Rect,
        position: Position,
        rgb: [u8; 3],
        image: Option<Bitmap>,
    ) -> Option<Self> {
        byte_len(monitor.size())?;
        if desktop.intersect(&monitor) != Some(monitor) {
            return None;
        }
        if let Some(b) = &image
            && byte_len(b.size)? != b.bgra.len()
        {
            return None;
        }
        let area = if position == Position::Span {
            desktop
        } else {
            monitor
        };
        let [r, g, b] = rgb;
        Some(Self {
            monitor,
            area,
            position,
            bgra: [b, g, r, 255],
            image,
        })
    }

    /// The aspect to retain when covering the frame.
    pub fn size(&self) -> Size {
        self.monitor.size()
    }

    /// Sample at a monitor pixel centre (first pixel at 0.5, 0.5). Never pull
    /// a neighbouring monitor into the blur at an edge.
    pub fn sample(&self, x: f32, y: f32) -> [u8; 4] {
        let Some(bitmap) = &self.image else {
            return self.bgra;
        };
        let Size { w, h } = self.monitor.size();
        let x = x.clamp(0.5, w as f32 - 0.5);
        let y = y.clamp(0.5, h as f32 - 0.5);
        let (iw, ih) = (bitmap.size.w as f32, bitmap.size.h as f32);
        let (aw, ah) = (self.area.width() as f32, self.area.height() as f32);
        let (u, v) = match self.position {
            Position::Tile => (
                (x + self.monitor.left as f32).rem_euclid(iw),
                (y + self.monitor.top as f32).rem_euclid(ih),
            ),
            Position::Center => (x - ((aw - iw) * 0.5).floor(), y - ((ah - ih) * 0.5).floor()),
            Position::Stretch => (x * iw / aw, y * ih / ah),
            Position::Fit | Position::Fill | Position::Span => {
                let scale = if self.position == Position::Fit {
                    (aw / iw).min(ah / ih)
                } else {
                    (aw / iw).max(ah / ih)
                };
                let dx = (i64::from(self.monitor.left) - i64::from(self.area.left)) as f32;
                let dy = (i64::from(self.monitor.top) - i64::from(self.area.top)) as f32;
                (
                    (x + dx - aw * 0.5) / scale + iw * 0.5,
                    (y + dy - ah * 0.5) / scale + ih * 0.5,
                )
            }
        };
        if u < 0. || v < 0. || u >= iw || v >= ih {
            return self.bgra;
        }
        let fg = bilinear(bitmap, u, v);
        let mut out = self.bgra;
        for c in 0..3 {
            out[c] = fg[c]
                .saturating_add(((u16::from(out[c]) * u16::from(255 - fg[3]) + 127) / 255) as u8);
        }
        out
    }
}

/// Bilinear BGRA sampling with clamped edges, in pixel-centre coordinates.
/// Validate borrowed buffers once and use the view for every output tile.
#[derive(Clone, Copy)]
pub struct Sampler<'a>(&'a Bitmap);

impl<'a> Sampler<'a> {
    /// Reject malformed or empty images.
    pub fn new(bitmap: &'a Bitmap) -> Option<Self> {
        (byte_len(bitmap.size)? == bitmap.bgra.len()).then_some(Self(bitmap))
    }

    /// First pixel centre is at (0.5, 0.5).
    pub fn at(self, x: f32, y: f32) -> [u8; 4] {
        bilinear(self.0, x, y)
    }
}

fn bilinear(bitmap: &Bitmap, x: f32, y: f32) -> [u8; 4] {
    let w = bitmap.size.w as usize;
    let h = bitmap.size.h as usize;
    let x = (x - 0.5).clamp(0., (w - 1) as f32);
    let y = (y - 0.5).clamp(0., (h - 1) as f32);
    let (left, top) = (x as usize, y as usize);
    let (right, bottom) = ((left + 1).min(w - 1), (top + 1).min(h - 1));
    let fx = ((x - left as f32) * 256. + 0.5) as u32;
    let fy = ((y - top as f32) * 256. + 0.5) as u32;
    let pixels = bitmap.bgra.as_chunks::<4>().0;
    let row = |y: usize, c: usize| {
        u32::from(pixels[y * w + left][c]) * (256 - fx) + u32::from(pixels[y * w + right][c]) * fx
    };
    std::array::from_fn(|c| ((row(top, c) * (256 - fy) + row(bottom, c) * fy + 32768) >> 16) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::rect;

    #[test]
    fn all_positions_use_the_chosen_monitor_and_colour() {
        let monitor = rect(-5, 0, 0, 4);
        let desktop = rect(-5, 0, 5, 4);
        let sample = |position, x, y| {
            let b = Bitmap {
                size: Size { w: 2, h: 1 },
                bgra: vec![0, 0, 255, 255, 255, 0, 0, 255],
            };
            Wallpaper::new(monitor, desktop, position, [11, 22, 33], Some(b))
                .unwrap()
                .sample(x, y)
        };
        let red = [0, 0, 255, 255];
        let blue = [255, 0, 0, 255];
        let bar = [33, 22, 11, 255];
        assert_eq!(sample(Position::Center, 0.5, 0.5), bar);
        assert_eq!(sample(Position::Center, 1.5, 1.5), red);
        assert_eq!(sample(Position::Tile, 0.5, 0.5), blue);
        assert_eq!(sample(Position::Tile, 1.5, 3.5), red);
        assert_eq!(sample(Position::Stretch, 0.5, 0.5), red);
        assert_eq!(sample(Position::Stretch, 4.5, 3.5), blue);
        assert_eq!(sample(Position::Fit, 1.5, 0.5), bar);
        assert_eq!(sample(Position::Fit, 4.5, 1.5), blue);
        assert_eq!(sample(Position::Fill, 2.5, 0.5), [128, 0, 128, 255]);
        assert_eq!(sample(Position::Span, 0.5, 0.5), red);
        assert!(sample(Position::Span, 4.5, 2.5)[2] > 128);
        let solid = Wallpaper::new(monitor, desktop, Position::Fill, [11, 22, 33], None).unwrap();
        assert_eq!(solid.sample(0., 0.), bar);
    }
}
