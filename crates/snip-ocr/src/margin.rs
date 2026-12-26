//! The margin put around each tile before it is recognised: Windows' recogniser drops text
//! that touches the picture's edge.

use snip_geometry::{Bitmap, Rect, RectF};
use snip_text::{Line, Recognised, Word};

/// The margin wanted on each side of a tile, in the recognised bitmap's pixels.
pub(crate) const MARGIN: u32 = 40;

/// The margin that fits around a bitmap of `w` × `h`: [`MARGIN`], or less when the bitmap
/// would grow past `max_side` on either side.
pub(crate) fn margin_for(w: u32, h: u32, max_side: u32) -> u32 {
    MARGIN.min(max_side.saturating_sub(w.max(h)) / 2)
}

/// The edge colour of the part `src` of `b`: per channel, the median of the
/// part's outermost ring of pixels. White when `src` holds no pixel of `b`.
pub(crate) fn edge_colour(b: &Bitmap, src: Rect) -> [u8; 4] {
    let (Ok(left), Ok(top), Ok(right), Ok(bottom)) = (
        u32::try_from(src.left),
        u32::try_from(src.top),
        u32::try_from(src.right),
        u32::try_from(src.bottom),
    ) else {
        return [255; 4];
    };
    let (right, bottom) = (right.min(b.size.w), bottom.min(b.size.h));
    if left >= right || top >= bottom {
        return [255; 4];
    }
    let mut counts = [[0u32; 256]; 4];
    let mut total = 0u32;
    let mut add = |x: u32, y: u32| {
        if let Some(px) = b.pixel(x, y) {
            for (c, v) in counts.iter_mut().zip(px) {
                c[v as usize] += 1;
            }
            total += 1;
        }
    };
    let last_row = bottom - 1;
    for x in left..right {
        add(x, top);
        if last_row > top {
            add(x, last_row);
        }
    }
    let last_column = right - 1;
    for y in top + 1..last_row {
        add(left, y);
        if last_column > left {
            add(last_column, y);
        }
    }
    let mut out = [255; 4];
    for (o, c) in out.iter_mut().zip(&counts) {
        *o = median(c, total);
    }
    out
}

/// The colour of the margin around a picture whose edge is `edge`: white when the edge is
/// light, the edge itself when it is dark.
///
/// Measured on 630 made-up pictures (light and dark, 12 to 20 px text near the bottom
/// edge), white and the edge colour did equally well around light pictures, and white
/// also recovered a word on a light screenshot that its own edge colour missed. Around
/// dark pictures the edge colour did best: white or black there missed more words than
/// no margin at all.
pub(crate) fn margin_colour(edge: [u8; 4]) -> [u8; 4] {
    let [b, g, r, _] = edge.map(u32::from);
    // Rec. 601 luma, in thousandths.
    if r * 299 + g * 587 + b * 114 >= 128_000 {
        [255; 4]
    } else {
        edge
    }
}

/// The median value of a histogram of `total` samples.
fn median(counts: &[u32; 256], total: u32) -> u8 {
    let half = total.div_ceil(2);
    let mut seen = 0;
    for (v, &n) in counts.iter().enumerate() {
        seen += n;
        if seen >= half && n > 0 {
            return u8::try_from(v).unwrap_or(u8::MAX);
        }
    }
    u8::MAX
}

/// `found`, read from a bitmap of `w` × `h` with `margin` pixels added on each side, moved
/// back into the bitmap's own pixels. Rectangles reaching into the margin are cut at the
/// bitmap's edge.
pub(crate) fn remove_margin(found: Recognised, margin: u32, w: u32, h: u32) -> Recognised {
    if margin == 0 {
        return found;
    }
    let m = margin as f32;
    let (w, h) = (w as f32, h as f32);
    let lines = found
        .lines
        .into_iter()
        .map(|line| Line {
            words: line
                .words
                .into_iter()
                .map(|word| Word {
                    rect: RectF {
                        left: (word.rect.left - m).clamp(0.0, w),
                        top: (word.rect.top - m).clamp(0.0, h),
                        right: (word.rect.right - m).clamp(0.0, w),
                        bottom: (word.rect.bottom - m).clamp(0.0, h),
                    },
                    ..word
                })
                .collect(),
        })
        .collect();
    Recognised { lines }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_geometry::Size;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn edge_colour_is_the_outer_ring() {
        // White inside, a dark grey ring of one pixel around it.
        let size = Size { w: 30, h: 20 };
        let mut b = Bitmap {
            size,
            bgra: vec![255; 30 * 20 * 4],
        };
        let ring = [32, 33, 36, 255];
        for y in 0..size.h {
            for x in 0..size.w {
                if x == 0 || y == 0 || x == size.w - 1 || y == size.h - 1 {
                    let at = ((y * size.w + x) * 4) as usize;
                    b.bgra[at..at + 4].copy_from_slice(&ring);
                }
            }
        }
        assert_eq!(edge_colour(&b, rect(0, 0, 30, 20)), ring);
        // The ring of a part inside the picture is that part's own edge: white here.
        assert_eq!(edge_colour(&b, rect(5, 5, 25, 15)), [255; 4]);
    }

    #[test]
    fn light_edges_get_white_and_dark_edges_keep_their_colour() {
        // A light lavender chat background.
        assert_eq!(margin_colour([244, 235, 235, 255]), [255; 4]);
        assert_eq!(margin_colour([255; 4]), [255; 4]);
        // Dark mode.
        let dark = [32, 33, 36, 255];
        assert_eq!(margin_colour(dark), dark);
    }

    #[test]
    fn margin_shrinks_to_fit_the_largest_side() {
        assert_eq!(margin_for(1920, 1080, 10000), 40);
        assert_eq!(margin_for(1000, 9950, 10000), 25);
        assert_eq!(margin_for(10000, 50, 10000), 0);
    }

    #[test]
    fn rects_are_moved_back_by_the_margin() {
        let found = Recognised {
            lines: vec![Line {
                words: vec![
                    Word {
                        text: "Why?".to_string(),
                        height: None,
                        rect: RectF {
                            left: 50.0,
                            top: 140.0,
                            right: 90.0,
                            bottom: 160.0,
                        },
                    },
                    // Reaches into the margin on the left and below: cut at the edge.
                    Word {
                        text: "edge".to_string(),
                        height: None,
                        rect: RectF {
                            left: 38.0,
                            top: 150.0,
                            right: 70.0,
                            bottom: 185.0,
                        },
                    },
                ],
            }],
        };
        let back = remove_margin(found, 40, 200, 142);
        let rects: Vec<(f32, f32, f32, f32)> = back.lines[0]
            .words
            .iter()
            .map(|w| (w.rect.left, w.rect.top, w.rect.right, w.rect.bottom))
            .collect();
        assert_eq!(
            rects,
            [(10.0, 100.0, 50.0, 120.0), (0.0, 110.0, 30.0, 142.0)]
        );
        assert_eq!(back.lines[0].words[0].text, "Why?");
    }
}
