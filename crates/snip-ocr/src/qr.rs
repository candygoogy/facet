//! QR code reading with `rqrr`.

use std::panic::AssertUnwindSafe;

use rqrr::{Point, PreparedImage};
use snip_geometry::{Bitmap, Rect};

use crate::QrHit;

/// The smallest code is 21 modules a side, so a shorter side holds none.
const SMALLEST_SIDE: u32 = 21;

/// The QR codes in `b`, with their rectangles in `b`'s pixels. Reads luma directly from
/// `b` without allocating a full-frame greyscale buffer, and runs an inverted pass (for
/// light codes on a dark background) only when the normal pass found no codes. A code that
/// does not decode is left out. Blocks for a moment on a large picture, so the app calls it
/// through [`crate::submit`].
pub fn read_qr(b: &Bitmap) -> Vec<QrHit> {
    crate::thread::count_call();
    let Some((w, h, opaque)) = check_bitmap(b) else {
        return Vec::new();
    };
    let hits = read_pass(&b.bgra, w, h, opaque, 0);
    if !hits.is_empty() {
        return hits;
    }
    read_pass(&b.bgra, w, h, opaque, 255)
}

/// Validates `b`'s dimensions and buffer length for QR scanning, returning `(w, h, opaque)`.
fn check_bitmap(b: &Bitmap) -> Option<(usize, usize, bool)> {
    if b.size.w < SMALLEST_SIDE || b.size.h < SMALLEST_SIDE {
        return None;
    }
    let (w, h) = (b.size.w as usize, b.size.h as usize);
    let pixels = w.checked_mul(h)?;
    if pixels.checked_mul(4)? != b.bgra.len() {
        return None;
    }
    const ALPHA_MASK: u64 = 0xFF00_0000_FF00_0000;
    let opaque = b.bgra.chunks(2048).all(|chunk| {
        let (pairs, rem) = chunk.as_chunks::<8>();
        let mut acc = ALPHA_MASK;
        for pair in pairs {
            acc &= u64::from_le_bytes(*pair);
        }
        acc == ALPHA_MASK && rem.as_chunks::<4>().0.iter().all(|px| px[3] == 255)
    });
    Some((w, h, opaque))
}

/// The luma of an opaque BGRA pixel (BT.601 weights in 256ths).
#[inline]
fn luma_opaque(&[b, g, r, _]: &[u8; 4]) -> u8 {
    ((u32::from(r) * 77 + u32::from(g) * 150 + u32::from(b) * 29 + 128) >> 8) as u8
}

/// The luma of a premultiplied BGRA pixel laid over white.
#[inline]
fn luma(&[b, g, r, a]: &[u8; 4]) -> u8 {
    let under = 255 - u32::from(a);
    let [b, g, r] = [b, g, r].map(|c| (u32::from(c) + under).min(255));
    // BT.601 weights in 256ths; they add up to 256, so the result fits a byte.
    ((r * 77 + g * 150 + b * 29 + 128) >> 8) as u8
}

/// Inline pixel luma at `(x, y)` in `bgra` (`w` pixels per row), XORed with `flip`.
#[cfg(test)]
#[inline]
fn pixel_luma(bgra: &[u8], w: usize, x: usize, y: usize, opaque: bool, flip: u8) -> u8 {
    let i = (y * w + x) * 4;
    let px = [bgra[i], bgra[i + 1], bgra[i + 2], bgra[i + 3]];
    let v = if opaque { luma_opaque(&px) } else { luma(&px) };
    v ^ flip
}

/// The codes `rqrr` finds in `bgra` (`w`×`h`), each luma value XORed with `flip` first.
fn read_pass(bgra: &[u8], w: usize, h: usize, opaque: bool, flip: u8) -> Vec<QrHit> {
    // `rqrr` reads pixels it did not make; should it panic on one, that pass finds nothing
    // instead of taking the recognition thread down. `catch_panic` also tells Core's crash
    // handler that this panic is handled, so Core is not restarted for it.
    snip_win::catch_panic(AssertUnwindSafe(|| {
        let mut img = if opaque {
            PreparedImage::prepare_from_greyscale(w, h, |x, y| {
                let i = (y * w + x) * 4;
                luma_opaque(&[bgra[i], bgra[i + 1], bgra[i + 2], bgra[i + 3]]) ^ flip
            })
        } else {
            PreparedImage::prepare_from_greyscale(w, h, |x, y| {
                let i = (y * w + x) * 4;
                luma(&[bgra[i], bgra[i + 1], bgra[i + 2], bgra[i + 3]]) ^ flip
            })
        };
        img.detect_grids()
            .into_iter()
            .filter_map(|grid| {
                let (_, text) = grid.decode().ok()?;
                Some(QrHit {
                    text,
                    rect: bounds(&grid.bounds, w, h),
                })
            })
            .collect()
    }))
    .unwrap_or_default()
}

/// The rectangle around a code's four corners, kept inside the `w`×`h` picture.
fn bounds(corners: &[Point; 4], w: usize, h: usize) -> Rect {
    let (w, h) = (
        i32::try_from(w).unwrap_or(i32::MAX),
        i32::try_from(h).unwrap_or(i32::MAX),
    );
    let xs = corners.map(|p| p.x.clamp(0, w));
    let ys = corners.map(|p| p.y.clamp(0, h));
    Rect {
        left: xs.into_iter().min().unwrap_or(0),
        top: ys.into_iter().min().unwrap_or(0),
        right: xs.into_iter().max().unwrap_or(0),
        bottom: ys.into_iter().max().unwrap_or(0),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use snip_geometry::Size;

    #[test]
    fn opaque_and_translucent_inline_luma_match_general_luma() {
        let size = Size { w: 32, h: 32 };
        let mut b = Bitmap::new(size);
        for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = [(i * 7) as u8, (i * 13) as u8, (i * 29) as u8, 255];
        }
        let (w, h, opaque) = check_bitmap(&b).unwrap();
        assert!(opaque);
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let px = [b.bgra[i], b.bgra[i + 1], b.bgra[i + 2], b.bgra[i + 3]];
                assert_eq!(pixel_luma(&b.bgra, w, x, y, true, 0), luma(&px));
                assert_eq!(pixel_luma(&b.bgra, w, x, y, true, 255), luma(&px) ^ 255);
            }
        }
        b.bgra[3] = 128;
        b.bgra[0] = b.bgra[0].min(128);
        b.bgra[1] = b.bgra[1].min(128);
        b.bgra[2] = b.bgra[2].min(128);
        let (_, _, opaque2) = check_bitmap(&b).unwrap();
        assert!(!opaque2);
        let px0 = [b.bgra[0], b.bgra[1], b.bgra[2], b.bgra[3]];
        assert_eq!(pixel_luma(&b.bgra, w, 0, 0, false, 0), luma(&px0));
    }
}
