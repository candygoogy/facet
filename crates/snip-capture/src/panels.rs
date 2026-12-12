//! Straight panel boundaries in a window with no useful native parts.

use crate::LumaGrid;
use snip_geometry::{Rect, Zone, ZoneKind};

/// Sample across a cut at full resolution so even a one-pixel divider survives.
const SAMPLES: usize = 32;
const SUPPORT: usize = 23;
const MAX_DEPTH: u16 = 5;

struct Picture<'a> {
    pixels: &'a [u8],
    bounds: Rect,
    above: &'a [Rect],
    scale: u32,
}

/// Look for full-length dividers, then look again inside each side. This finds
/// a split editor below a title bar even if its own divider stops at the bar.
pub(super) fn panels(
    grid: &LumaGrid,
    bounds: Rect,
    window: Rect,
    scale: u32,
    above: &[Rect],
) -> Vec<Zone> {
    let mut out = Vec::new();
    if let Some(region) = bounds.intersect(&window)
        && grid.size == bounds.size()
        && u64::from(grid.size.w) * u64::from(grid.size.h) == grid.luma.len() as u64
    {
        let picture = Picture {
            pixels: &grid.luma,
            bounds,
            above,
            scale: scale.clamp(100, 500),
        };
        picture.split(region, 1, &mut out);
    }
    out
}

impl Picture<'_> {
    fn split(&self, r: Rect, depth: u16, out: &mut Vec<Zone>) {
        if depth > MAX_DEPTH {
            return;
        }
        let (horizontal, y) = self.best_cut(r, false);
        let (vertical, x) = self.best_cut(r, true);
        let halves = if vertical > horizontal {
            [Rect { right: x, ..r }, Rect { left: x, ..r }]
        } else if horizontal > 0 {
            [Rect { bottom: y, ..r }, Rect { top: y, ..r }]
        } else {
            return;
        };
        for rect in halves {
            out.push(Zone {
                rect,
                kind: ZoneKind::Part,
                depth,
                control: 50_033,
            });
            self.split(rect, depth + 1, out);
        }
    }

    /// Score and desktop coordinate. Leave enough room on each side for a
    /// sidebar or a horizontal toolbar. Ignore densely ruled lists and grids.
    fn best_cut(&self, r: Rect, vertical: bool) -> (usize, i32) {
        let stride = self.bounds.width() as usize;
        let (start, length, span, step, along, margin) = if vertical {
            (r.left, r.width(), r.height(), 1, stride, 48)
        } else {
            (r.top, r.height(), r.width(), stride, 1, 20)
        };
        let margin = margin * self.scale / 100;
        if length < 2 * margin || span < 80 * self.scale / 100 {
            return (0, 0);
        }
        let origin = r.top.abs_diff(self.bounds.top) as usize * stride
            + r.left.abs_diff(self.bounds.left) as usize;
        let offsets: [usize; SAMPLES] =
            std::array::from_fn(|i| ((2 * i + 1) * span as usize / (2 * SAMPLES)) * along);
        // Keep only the strongest edge of each narrow divider.
        let mut cuts: Vec<(u32, usize, bool)> = Vec::new();
        let mut last = 0;
        for d in margin..=length - margin {
            let base = origin + d as usize * step;
            let mut up = 0;
            let mut down = 0;
            for (i, offset) in offsets.iter().enumerate() {
                let at = base + offset;
                let a = self.pixels[at - step];
                let b = self.pixels[at];
                if a.abs_diff(b) >= 3
                    && (self.pixels[at - 2 * step] == a || self.pixels[at + step] == b)
                {
                    if a < b {
                        up += 1;
                    } else {
                        down += 1;
                    }
                }
                if up.max(down) + SAMPLES - i - 1 < SUPPORT {
                    break;
                }
            }
            let score = up.max(down);
            if score < SUPPORT {
                continue;
            }
            let at = start.saturating_add_unsigned(d);
            // A window laid over this one must not lend it a divider.
            let line = if vertical {
                Rect {
                    left: at - 1,
                    right: at + 1,
                    ..r
                }
            } else {
                Rect {
                    top: at - 1,
                    bottom: at + 1,
                    ..r
                }
            };
            if self.above.iter().any(|o| line.intersect(o).is_some()) {
                continue;
            }
            if d - last <= 3
                && let Some(prev) = cuts.last_mut()
            {
                if score > prev.1 {
                    *prev = (d, score, up > down);
                }
            } else {
                cuts.push((d, score, up > down));
                if cuts.len() > 10 {
                    return (0, 0);
                }
            }
            last = d;
        }
        let mut best = (0, 0);
        for &(d, score, rising) in &cuts {
            // Opposite edges a text line apart usually mark the current row.
            if !vertical
                && cuts.iter().any(|&(other, _, direction)| {
                    direction != rising && (4..=32 * self.scale / 100).contains(&d.abs_diff(other))
                })
            {
                continue;
            }
            if score > best.0 {
                best = (score, start.saturating_add_unsigned(d));
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_geometry::{Point, ZoneScale, ZoneTree};

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn image(bounds: Rect, pixel: impl Fn(i32, i32) -> u8) -> LumaGrid {
        let mut luma = Vec::new();
        for y in bounds.top..bounds.bottom {
            for x in bounds.left..bounds.right {
                luma.push(pixel(x, y));
            }
        }
        LumaGrid {
            size: bounds.size(),
            luma,
        }
    }

    #[test]
    fn editor_with_a_sidebar_tabs_and_terminal_on_a_left_monitor() {
        let screen = rect(-1024, -10, 0, 758);
        let window = rect(-1000, 10, -40, 710);
        let grid = image(screen, |x, y| {
            if y < 58 {
                30
            } else if x < -800 {
                34
            } else if y == 530 {
                56
            } else if y >= 58 && y % 21 < 9 && x % 9 == -4 {
                198
            } else {
                38
            }
        });
        let zones = panels(&grid, screen, window, 150, &[]);
        let tree = ZoneTree::at_scale(window, zones, ZoneScale::new(150));
        let at = |x, y| tree.chain(Point { x, y }).last().unwrap().rect;
        assert_eq!(at(-900, 200), rect(-1000, 58, -800, 710));
        assert_eq!(at(-600, 300), rect(-800, 58, -40, 530));
        assert_eq!(at(-600, 600), rect(-800, 530, -40, 710));
        assert_eq!(at(-600, 40), rect(-1000, 10, -40, 58));
        assert_eq!(tree.chain(Point { x: -600, y: 300 }).len(), 4);
    }

    #[test]
    fn a_highlighted_code_line_does_not_cut_the_editor_in_half() {
        let screen = rect(0, 0, 800, 600);
        let grid = image(screen, |_, y| if (244..272).contains(&y) { 43 } else { 35 });
        assert!(panels(&grid, screen, screen, 150, &[]).is_empty());
    }

    #[test]
    fn ignores_occluders_text_noise_and_repeating_stripes() {
        let screen = rect(0, 0, 800, 600);
        let above = rect(0, 0, 230, 600);
        let grid = image(screen, |x, y| {
            if x < 230 {
                80
            } else if y % 22 < 9 && x % 13 < 5 {
                190
            } else {
                28
            }
        });
        assert!(panels(&grid, screen, screen, 100, &[above]).is_empty());
        for grid in [
            image(screen, |_, _| 40),
            image(screen, |x, y| (((x * 71) ^ (y * 109)) % 256) as u8),
            image(screen, |_, y| if y % 24 == 0 { 44 } else { 36 }),
        ] {
            assert!(panels(&grid, screen, screen, 100, &[]).is_empty());
        }
    }

    #[test]
    fn clips_to_the_picture_and_rejects_mismatched_storage() {
        let screen = rect(10, -200, 610, 200);
        let mut grid = image(screen, |x, _| if x < 250 { 31 } else { 35 });
        let window = rect(-200, -300, 500, 300);
        let zones = panels(&grid, screen, window, 100, &[]);
        assert_eq!(zones.len(), 2);
        assert_eq!(zones[0].rect, rect(10, -200, 250, 200));
        assert_eq!(zones[1].rect, rect(250, -200, 500, 200));
        grid.luma.pop();
        assert!(panels(&grid, screen, window, 100, &[]).is_empty());
    }
}
