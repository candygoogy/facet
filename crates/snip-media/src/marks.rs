//! The test pattern's marks, shared by `pattern.exe --video` and the verifier. Pure.
//!
//! Top left: a frame counter in `COUNTER_BITS` cells. Below it a full-width stripe that is
//! white on each second's first frame(s). Below that a white bar moving `BAR_STEP` pixels a
//! frame, which shows repeated frames.

#![forbid(unsafe_code)]

use snip_geometry::Size;

/// Side of a counter cell.
pub(crate) const CELL_PX: u32 = 32;
/// Number of counter cells; cell i is at x = 16 + i * CELL_PX, y = 16; white is 1, bit 0 first.
pub(crate) const COUNTER_BITS: usize = 20;
/// Top of the stripe.
pub(crate) const STRIPE_TOP: u32 = 64;
/// Height of the stripe.
pub(crate) const STRIPE_HEIGHT: u32 = 32;
/// Width of the moving bar, drawn below the stripe.
pub(crate) const BAR_WIDTH: u32 = 64;
/// Pixels the bar moves each frame.
pub(crate) const BAR_STEP: u32 = 8;
/// Pitch of the tone played when a stripe shows.
pub const TONE_HZ: u32 = 1000;
/// Length of that tone.
pub const TONE_MS: u32 = 50;
/// The smallest area that holds all marks.
pub const MARKS_MIN: Size = Size {
    w: 16 + 20 * 32 + 16,
    h: 160,
};

const COUNTER_TOP: u32 = 16;
const BAR_TOP: u32 = STRIPE_TOP + STRIPE_HEIGHT;
const BAR_HEIGHT: u32 = 32;

fn fits(len: usize, stride: usize, w: u32, h: u32) -> bool {
    stride >= w as usize * 4 && len >= stride * (h as usize - 1) + w as usize * 4
}

fn fill(bgra: &mut [u8], stride: usize, x: u32, y: u32, w: u32, h: u32, white: bool) {
    debug_assert!(
        stride >= (x as usize + w as usize) * 4,
        "mark fill row exceeds stride"
    );
    debug_assert!(
        h == 0
            || bgra.len() >= (y as usize + h as usize - 1) * stride + (x as usize + w as usize) * 4,
        "mark fill exceeds buffer length"
    );
    let v = if white { 255 } else { 0 };
    for row in y..y + h {
        let o = row as usize * stride + x as usize * 4;
        for px in bgra[o..o + w as usize * 4]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
        {
            *px = [v, v, v, 255];
        }
    }
}

/// Draws the marks into the top `MARKS_MIN.h` rows of a BGRA bitmap. Does nothing when the
/// bitmap is smaller than `MARKS_MIN`.
pub fn draw_marks(bgra: &mut [u8], stride: usize, size: Size, frame: u64, stripe: bool) {
    if size.w < MARKS_MIN.w
        || size.h < MARKS_MIN.h
        || !fits(bgra.len(), stride, size.w, MARKS_MIN.h)
    {
        return;
    }
    fill(bgra, stride, 0, 0, size.w, MARKS_MIN.h, false);
    for i in 0..COUNTER_BITS {
        if (frame >> i) & 1 == 1 {
            fill(
                bgra,
                stride,
                16 + i as u32 * CELL_PX,
                COUNTER_TOP,
                CELL_PX,
                CELL_PX,
                true,
            );
        }
    }
    if stripe {
        fill(bgra, stride, 0, STRIPE_TOP, size.w, STRIPE_HEIGHT, true);
    }
    let span = u64::from(size.w - BAR_WIDTH);
    let x = (frame * u64::from(BAR_STEP) % span) as u32;
    debug_assert!(x + BAR_WIDTH <= size.w);
    fill(bgra, stride, x, BAR_TOP, BAR_WIDTH, BAR_HEIGHT, true);
}

/// Mean brightness of the 8x8 square around (cx, cy), or `None` if out of the buffer.
fn mean8(bgra: &[u8], stride: usize, cx: u32, cy: u32) -> Option<u32> {
    debug_assert!(cx >= 4 && cy >= 4, "mean8 center must allow 4px radius");
    let mut sum = 0u32;
    for y in cy - 4..cy + 4 {
        for x in cx - 4..cx + 4 {
            let o = y as usize * stride + x as usize * 4;
            let p = bgra.get(o..o + 3)?;
            sum += (u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2])) / 3;
        }
    }
    Some(sum / 64)
}

/// The frame number in the counter cells; `None` if a cell is mid-grey (64..192) or unreadable.
pub fn read_counter(bgra: &[u8], stride: usize) -> Option<u64> {
    let mut n = 0u64;
    for i in 0..COUNTER_BITS {
        let cx = 16 + i as u32 * CELL_PX + CELL_PX / 2;
        let m = mean8(bgra, stride, cx, COUNTER_TOP + CELL_PX / 2)?;
        match m {
            192.. => n |= 1 << i,
            64..192 => return None,
            _ => {}
        }
    }
    Some(n)
}

/// Whether the stripe is showing (white at its centre).
pub fn read_stripe(bgra: &[u8], stride: usize, width: u32) -> bool {
    mean8(
        bgra,
        stride,
        (width / 2).max(4),
        STRIPE_TOP + STRIPE_HEIGHT / 2,
    )
    .is_some_and(|m| m >= 128)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grey_cell_is_unreadable() {
        let stride = MARKS_MIN.w as usize * 4;
        let b = vec![128; stride * MARKS_MIN.h as usize];
        assert_eq!(read_counter(&b, stride), None);
    }
}
