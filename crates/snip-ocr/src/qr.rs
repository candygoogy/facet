//! QR code reading with `rqrr`.

use std::panic::AssertUnwindSafe;

use rqrr::{Point, PreparedImage};
use snip_geometry::{Bitmap, Rect};

use crate::QrHit;

/// The smallest code is 21 modules a side, so a shorter side holds none.
const SMALLEST_SIDE: u32 = 21;

/// The QR codes in `b`, with their rectangles in `b`'s pixels. Reads a grey copy of the
/// picture and, on a second thread at the same time, an inverted copy, for light codes on
/// a dark background; the inverted copy's codes count only when the grey copy has none. A
/// code that does not decode is left out. Blocks for a moment on a large picture, so the
/// app calls it through [`crate::submit`].
pub fn read_qr(b: &Bitmap) -> Vec<QrHit> {
    crate::thread::count_call();
    let Some(grey) = grey(b) else {
        return Vec::new();
    };
    let (w, h) = (b.size.w as usize, b.size.h as usize);
    let grey = grey.as_slice();
    std::thread::scope(|s| {
        let inverted = std::thread::Builder::new()
            .name("snip-ocr-qr-inverted".into())
            .spawn_scoped(s, || read_pass(grey, w, h, 255))
            .ok();
        let hits = read_pass(grey, w, h, 0);
        if !hits.is_empty() {
            return hits;
        }
        match inverted {
            Some(t) => t.join().unwrap_or_default(),
            // No second thread: read the inverted copy here instead.
            None => read_pass(grey, w, h, 255),
        }
    })
}

/// The luma of each pixel of `b`, row by row, transparent pixels white. `None` when `b` is
/// too small for a code or its pixels do not match its size.
fn grey(b: &Bitmap) -> Option<Vec<u8>> {
    if b.size.w < SMALLEST_SIDE || b.size.h < SMALLEST_SIDE {
        return None;
    }
    let pixels = (b.size.w as usize).checked_mul(b.size.h as usize)?;
    if pixels.checked_mul(4)? != b.bgra.len() {
        return None;
    }
    Some(b.bgra.as_chunks::<4>().0.iter().map(luma).collect())
}

/// The luma of a premultiplied BGRA pixel laid over white.
fn luma(&[b, g, r, a]: &[u8; 4]) -> u8 {
    let under = 255 - u32::from(a);
    let [b, g, r] = [b, g, r].map(|c| (u32::from(c) + under).min(255));
    // BT.601 weights in 256ths; they add up to 256, so the result fits a byte.
    ((r * 77 + g * 150 + b * 29 + 128) >> 8) as u8
}

/// The codes `rqrr` finds in `grey` (`w`×`h`), each value XORed with `flip` first.
fn read_pass(grey: &[u8], w: usize, h: usize, flip: u8) -> Vec<QrHit> {
    // `rqrr` reads pixels it did not make; should it panic on one, that pass finds nothing
    // instead of taking the recognition thread down. `catch_panic` also tells Core's crash
    // handler that this panic is handled, so Core is not restarted for it.
    snip_win::catch_panic(AssertUnwindSafe(|| {
        let mut img = PreparedImage::prepare_from_greyscale(w, h, |x, y| grey[y * w + x] ^ flip);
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
