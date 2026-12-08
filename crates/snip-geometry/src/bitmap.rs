//! A plain pixel buffer.

use std::fmt;

use crate::{Rect, Size};

/// A picture in premultiplied BGRA8, row-major, with a stride of `size.w * 4` bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct Bitmap {
    /// Width and height in pixels.
    pub size: Size,
    /// The pixels, 4 bytes each: blue, green, red, alpha.
    pub bgra: Vec<u8>,
}

impl Bitmap {
    /// A bitmap of `size` with every byte zero (transparent black).
    pub fn new(size: Size) -> Bitmap {
        let len = (size.w as usize)
            .saturating_mul(size.h as usize)
            .saturating_mul(4);
        debug_assert_eq!(
            (size.w as usize)
                .checked_mul(size.h as usize)
                .and_then(|px| px.checked_mul(4)),
            Some(len),
            "Bitmap::new dimensions overflowed byte length"
        );
        let bgra = vec![0; len];
        debug_assert_eq!(bgra.len(), len);
        Bitmap { size, bgra }
    }

    /// The pixel at `x`, `y` as `[b, g, r, a]`, or `None` outside the bitmap.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.size.w || y >= self.size.h {
            return None;
        }
        let at = (y as usize * self.size.w as usize + x as usize) * 4;
        let px = self.bgra.get(at..at + 4)?;
        <[u8; 4]>::try_from(px).ok()
    }

    /// A copy of the part under `r`. `None` if `r` is empty or not wholly inside the bitmap.
    pub fn crop(&self, r: Rect) -> Option<Bitmap> {
        let x = u32::try_from(r.left).ok()?;
        let y = u32::try_from(r.top).ok()?;
        let right = u32::try_from(r.right).ok()?;
        let bottom = u32::try_from(r.bottom).ok()?;
        if r.is_empty() || right > self.size.w || bottom > self.size.h {
            return None;
        }
        let size = r.size();
        let stride = self.size.w as usize * 4;
        let row_len = size.w as usize * 4;
        debug_assert_eq!(
            self.bgra.len(),
            stride * self.size.h as usize,
            "source bitmap byte length must equal width * height * 4"
        );
        let mut bgra = Vec::with_capacity(row_len * size.h as usize);
        for row in y..bottom {
            let start = row as usize * stride + x as usize * 4;
            bgra.extend_from_slice(self.bgra.get(start..start + row_len)?);
        }
        debug_assert_eq!(
            bgra.len(),
            row_len * size.h as usize,
            "cropped bitmap byte length must equal width * height * 4"
        );
        Some(Bitmap { size, bgra })
    }
}

impl fmt::Debug for Bitmap {
    // The pixels are left out: a full-screen bitmap would print tens of megabytes.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Bitmap")
            .field("size", &self.size)
            .field("bgra_len", &self.bgra.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_outside_is_none() {
        assert!(
            Bitmap::new(Size { w: 4, h: 4 })
                .crop(Rect {
                    left: 2,
                    top: 2,
                    right: 5,
                    bottom: 4
                })
                .is_none()
        );
    }

    #[test]
    fn crop_copies_the_right_pixels() {
        let mut b = Bitmap::new(Size { w: 4, h: 3 });
        for (i, byte) in b.bgra.iter_mut().enumerate() {
            *byte = i as u8;
        }
        let c = b
            .crop(Rect {
                left: 1,
                top: 1,
                right: 3,
                bottom: 3,
            })
            .unwrap();
        assert_eq!(c.size, Size { w: 2, h: 2 });
        assert_eq!(c.pixel(0, 0), b.pixel(1, 1));
        assert_eq!(c.pixel(1, 1), b.pixel(2, 2));
        assert_eq!(c.pixel(2, 0), None);
    }
}
