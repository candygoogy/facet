//! Panel boundaries in the frozen picture of a window with little native detail.

use crate::LumaGrid;
use snip_geometry::{Rect, Zone, ZoneKind};

/// Sample across a cut at full resolution so even a one-pixel divider survives.
const SAMPLES: usize = 32;
const SUPPORT: usize = 23;
const MAX_DEPTH: u16 = 5;
const MAX_CARDS: usize = 16;
const MAX_SIDES: usize = 128;

struct Picture<'a> {
    pixels: &'a [u8],
    bounds: Rect,
    above: &'a [Rect],
    scale: u32,
    cards: Vec<Rect>,
}

/// A vertical edge at x, covering [top, bottom), relative to the client.
#[derive(Clone, Copy)]
struct Side {
    x: usize,
    top: usize,
    bottom: usize,
    outside: u8,
    inside: u8,
}

/// Find inset rectangles first so their borders cannot split the entire
/// window. Then look for dividers inside the client and each card.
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
        let mut picture = Picture {
            pixels: &grid.luma,
            bounds,
            above,
            scale: scale.clamp(100, 500),
            cards: Vec::new(),
        };
        picture.find_cards(region);
        for &rect in &picture.cards {
            out.push(Zone {
                rect,
                kind: ZoneKind::Part,
                depth: 1,
                control: 50_033,
            });
        }
        picture.split(region, 1, &mut out);
        for &rect in &picture.cards {
            picture.split(rect, 2, &mut out);
        }
    }
    out
}

impl Picture<'_> {
    fn origin(&self, r: Rect) -> usize {
        r.top.abs_diff(self.bounds.top) as usize * self.bounds.width() as usize
            + r.left.abs_diff(self.bounds.left) as usize
    }

    /// Sample every 16 DIP down the picture but visit every column on those
    /// rows. A stable step on three rows is worth following to its exact ends.
    /// A one-pixel border gives two such edges, the outer one first.
    fn sides(&self, r: Rect) -> Vec<Side> {
        let stride = self.bounds.width() as usize;
        let pixels = &self.pixels[self.origin(r)..];
        let (w, h) = (r.width() as usize, r.height() as usize);
        let gap = 16 * self.scale as usize / 100;
        let mut sides = Vec::new();
        let mut until = vec![0; w];
        for y in (gap..h.saturating_sub(gap)).step_by(gap) {
            let row = &pixels[y * stride..y * stride + w];
            let above = &pixels[(y - gap) * stride..][..w];
            let below = &pixels[(y + gap) * stride..][..w];
            // The right pixel of any side must repeat on all three sample
            // rows. Check blocks without branching so the compiler can
            // compare 16 columns at once. Scan a short tail as usual.
            const BLOCK: usize = 16;
            for start in (1..w).step_by(BLOCK) {
                if start + BLOCK <= w {
                    let left = &row[start - 1..][..BLOCK];
                    let right = &row[start..][..BLOCK];
                    let (above, below) = (&above[start..][..BLOCK], &below[start..][..BLOCK]);
                    let mut any = false;
                    for i in 0..BLOCK {
                        any |= (left[i].abs_diff(right[i]) >= 2)
                            & (right[i] == above[i])
                            & (right[i] == below[i]);
                    }
                    if !any {
                        continue;
                    }
                }
                for x in start..(start + BLOCK).min(w) {
                    let (a, b) = (row[x - 1], row[x]);
                    if a.abs_diff(b) < 2 || y < until[x] {
                        continue;
                    }
                    let same = |line: usize| {
                        let at = line * stride + x;
                        pixels[at - 1] == a && pixels[at] == b
                    };
                    if !same(y - gap) || !same(y + gap) {
                        continue;
                    }
                    let (mut top, mut bottom) = (y, y + 1);
                    while top > 0 && same(top - 1) {
                        top -= 1;
                    }
                    // A short run cannot reach the minimum height if its last
                    // required pixel is missing, even when the samples line up.
                    let last = top + gap * 2 - 1;
                    if last >= h || (last > y && !same(last)) {
                        continue;
                    }
                    while bottom < h && same(bottom) {
                        bottom += 1;
                    }
                    until[x] = bottom;
                    if top == 0 || bottom == h || bottom - top < gap * 2 {
                        continue;
                    }
                    if sides.len() == MAX_SIDES {
                        // Repeated patterns are a poor source of individual cards.
                        return Vec::new();
                    }
                    sides.push(Side {
                        x,
                        top,
                        bottom,
                        outside: a,
                        inside: b,
                    });
                }
            }
        }
        sides.sort_unstable_by_key(|s| s.x);
        sides
    }

    fn find_cards(&mut self, r: Rect) {
        let dip = |n: usize| n * self.scale as usize / 100;
        if r.width() as usize <= dip(80) || r.height() as usize <= dip(48) {
            return;
        }
        let sides = self.sides(r);
        for (i, &left) in sides.iter().enumerate() {
            for &right in &sides[i + 1..] {
                if right.x - left.x < dip(80) {
                    continue;
                }
                if left.outside != right.inside
                    || left.inside != right.outside
                    || left.top.abs_diff(right.top) > dip(8)
                    || left.bottom.abs_diff(right.bottom) > dip(8)
                {
                    continue;
                }
                let Some(card) = self.closed_card(r, left, right) else {
                    continue;
                };
                if card.height() as usize >= dip(48)
                    && !self.above.iter().any(|o| o.intersect(&card).is_some())
                    && !self.cards.iter().any(|c| {
                        c.intersect(&card).is_some_and(|overlap| {
                            overlap != card || c.left.abs_diff(card.left) <= 3
                        })
                    })
                {
                    self.cards.push(card);
                    if self.cards.len() == MAX_CARDS {
                        return;
                    }
                }
                break;
            }
        }
    }

    /// Follow rounded corners outward. Both horizontal edges must repeat
    /// the side's colour transition across the middle of the card.
    fn closed_card(&self, r: Rect, left: Side, right: Side) -> Option<Rect> {
        let stride = self.bounds.width() as usize;
        let pixels = &self.pixels[self.origin(r)..];
        let radius = 24 * self.scale as usize / 100;
        let edge = |y: usize, a: u8, b: u8| {
            let mut votes = 0;
            for i in 2..14 {
                let at = y * stride + left.x + (right.x - left.x) * i / 16;
                if pixels[at - stride] == a && pixels[at] == b {
                    votes += 1;
                }
            }
            votes >= 9
        };
        let top = left.top.min(right.top);
        let bottom = left.bottom.max(right.bottom);
        let y0 = (top.saturating_sub(radius).max(1)..=top)
            .rev()
            .find(|&y| edge(y, left.outside, left.inside))?;
        let y1 = (bottom..=(bottom + radius).min(r.height() as usize - 1))
            .find(|&y| edge(y, left.inside, left.outside))?;
        Some(Rect {
            left: r.left.saturating_add_unsigned(left.x as u32),
            right: r.left.saturating_add_unsigned(right.x as u32),
            top: r.top.saturating_add_unsigned(y0 as u32),
            bottom: r.top.saturating_add_unsigned(y1 as u32),
        })
    }

    fn split(&self, r: Rect, depth: u16, out: &mut Vec<Zone>) {
        if depth > MAX_DEPTH || out.len() >= 96 {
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

    /// How many of the samples on each vertical candidate line `first..=last`
    /// step across it either way (by at least 3, repeated on its own side): a
    /// line with fewer than its support in total cannot have that many in one
    /// direction. The samples are rows, so all lines are counted at once along
    /// each sampled row, in a loop the compiler turns into vector code.
    fn vertical_edge_votes(
        &self,
        origin: usize,
        offsets: &[usize; SAMPLES],
        first: u32,
        last: u32,
    ) -> Vec<u8> {
        let n = (last - first + 1) as usize;
        let mut votes = vec![0u8; n];
        for offset in offsets {
            // Line `first + k` reads the pixels `first + k - 2 ..= first + k + 1`.
            let line = &self.pixels[origin + offset + first as usize - 2..][..n + 3];
            let (w0, w1, w2, w3) = (&line[..n], &line[1..=n], &line[2..n + 2], &line[3..]);
            for k in 0..n {
                let (a, b) = (w1[k], w2[k]);
                votes[k] += u8::from((a.abs_diff(b) >= 3) & ((w0[k] == a) | (w3[k] == b)));
            }
        }
        votes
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
        let origin = self.origin(r);
        let offsets: [usize; SAMPLES] =
            std::array::from_fn(|i| ((2 * i + 1) * span as usize / (2 * SAMPLES)) * along);
        let votes =
            vertical.then(|| self.vertical_edge_votes(origin, &offsets, margin, length - margin));
        // Keep only the strongest edge of each narrow divider.
        let mut cuts: Vec<(u32, usize, bool)> = Vec::new();
        let mut last = 0;
        'candidate: for d in margin..=length - margin {
            let base = origin + d as usize * step;
            // Tabs interrupt the bottom edge of their strip. Allow more
            // gaps here than in the body, where text often lines up.
            let support = if !vertical && d <= 56 * self.scale / 100 {
                19
            } else {
                SUPPORT
            };
            // Most lines are flat. Reject them before reading every sample:
            // by the votes, or once too many samples have missed.
            if votes
                .as_ref()
                .is_some_and(|v| (v[(d - margin) as usize] as usize) < support)
            {
                continue;
            }
            let mut up = 0u32;
            let mut down = 0u32;
            let mut misses = 0;
            for (i, offset) in offsets.iter().enumerate() {
                let at = base + offset;
                let a = self.pixels[at - step];
                let b = self.pixels[at];
                if a.abs_diff(b) >= 3
                    && (self.pixels[at - 2 * step] == a || self.pixels[at + step] == b)
                {
                    if a < b {
                        up |= 1 << i;
                    } else {
                        down |= 1 << i;
                    }
                } else {
                    misses += 1;
                    if misses > SAMPLES - support {
                        continue 'candidate;
                    }
                }
            }
            if (up.count_ones().max(down.count_ones()) as usize) < support {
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
            if self
                .cards
                .iter()
                .any(|c| *c != r && c.intersect(&r) == Some(*c) && line.intersect(c).is_some())
            {
                continue;
            }
            // A covered sample cannot vote for a divider, but a small
            // floating window need not erase the entire remaining line.
            for part in self.above.iter().filter_map(|o| line.intersect(o)) {
                let covered = if vertical {
                    part.top..part.bottom
                } else {
                    part.left..part.right
                };
                let start = if vertical { r.top } else { r.left };
                for (i, offset) in offsets.iter().enumerate() {
                    if covered.contains(&start.saturating_add_unsigned((offset / along) as u32)) {
                        up &= !(1 << i);
                        down &= !(1 << i);
                    }
                }
            }
            let (up, down) = (up.count_ones(), down.count_ones());
            let score = up.max(down) as usize;
            if score < support {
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
            // A highlighted row returns to the same background on both
            // sides. A tab strip can instead separate two different tones.
            if !vertical
                && cuts.iter().any(|&(other, _, direction)| {
                    direction != rising
                        && (4..=32 * self.scale / 100).contains(&d.abs_diff(other))
                        && offsets
                            .iter()
                            .filter(|&&offset| {
                                let before = origin + (d.min(other) as usize - 1) * step + offset;
                                let after = origin + d.max(other) as usize * step + offset;
                                self.pixels[before].abs_diff(self.pixels[after]) <= 1
                            })
                            .count()
                            >= SAMPLES / 2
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
    fn rounded_tonal_panel_and_nested_one_pixel_border_keep_their_visual_bounds() {
        let screen = rect(-800, -100, 400, 700);
        let outer = rect(-740, -40, 320, 640);
        let inner = rect(-620, 120, -180, 470);
        let grid = image(screen, |x, y| {
            let p = Point { x, y };
            let dx = x - x.clamp(outer.left + 14, outer.right - 15);
            let dy = y - y.clamp(outer.top + 14, outer.bottom - 15);
            if dx * dx + dy * dy > 14 * 14 {
                30
            } else if inner.contains(p)
                && (x == inner.left
                    || x == inner.right - 1
                    || y == inner.top
                    || y == inner.bottom - 1)
            {
                80
            } else if inner.contains(p) && y % 21 < 9 && x % 11 == -1 && x > inner.left + 10 {
                190
            } else {
                32
            }
        });
        let tree = ZoneTree::new(screen, panels(&grid, screen, screen, 100, &[]));
        let chain = tree.chain(Point { x: -400, y: 260 });
        assert_eq!(
            chain.iter().map(|z| z.rect).collect::<Vec<_>>(),
            [screen, outer, inner]
        );
        assert_eq!(
            tree.chain(Point { x: -760, y: 260 }).len(),
            1,
            "no invented margin pane"
        );
    }

    #[test]
    fn vertical_votes_count_every_sample_that_steps_across_its_column() {
        // Tones 1, 2 or 3 apart, so steps on both sides of the threshold, repeats and
        // ties all occur, in a rectangle inset in the picture, as for a card.
        let screen = rect(-30, -20, 410, 300);
        let grid = image(screen, |x, y| {
            let hash = (x as u32).wrapping_mul(0x9e37_79b9) ^ (y as u32).wrapping_mul(0x85eb_ca6b);
            [30, 32, 33, 36][(hash.wrapping_mul(0xc2b2_ae35) >> 30) as usize]
        });
        let picture = Picture {
            pixels: &grid.luma,
            bounds: screen,
            above: &[],
            scale: 100,
            cards: Vec::new(),
        };
        let r = rect(-11, -3, 389, 280);
        let (stride, span) = (screen.width() as usize, r.height() as usize);
        let offsets: [usize; SAMPLES] =
            std::array::from_fn(|i| ((2 * i + 1) * span / (2 * SAMPLES)) * stride);
        let (first, last) = (48, r.width() - 48);
        let origin = picture.origin(r);
        let votes = picture.vertical_edge_votes(origin, &offsets, first, last);
        assert_eq!(votes.len(), (last - first + 1) as usize);
        for (d, &got) in (first..=last).zip(&votes) {
            let want = offsets
                .iter()
                .filter(|&&offset| {
                    let at = origin + d as usize + offset;
                    let (a, b) = (grid.luma[at - 1], grid.luma[at]);
                    a.abs_diff(b) >= 3 && (grid.luma[at - 2] == a || grid.luma[at + 1] == b)
                })
                .count();
            assert_eq!(usize::from(got), want, "column {d}");
        }
        assert!(votes.iter().any(|&v| v > 0));
    }

    #[test]
    fn card_edges_survive_every_block_offset_and_short_tail() {
        for left in 1..=16 {
            for tail in 0..16 {
                let screen = rect(0, 0, 129 + tail, 128);
                let card = rect(left, 16, screen.right - 1, 96);
                let grid = image(screen, |x, y| {
                    if card.contains(Point { x, y }) {
                        32
                    } else {
                        30
                    }
                });
                let zones = panels(&grid, screen, screen, 100, &[]);
                assert_eq!(zones.first().map(|z| z.rect), Some(card));
            }
        }
    }

    #[test]
    fn separate_cards_do_not_split_the_gutter_or_turn_decorations_into_panes() {
        let screen = rect(0, 0, 1000, 700);
        let first = rect(50, 150, 430, 480);
        let second = rect(530, 150, 910, 480);
        let badge = rect(70, 170, 120, 195);
        let grid = image(screen, |x, y| {
            let p = Point { x, y };
            if badge.contains(p) {
                180
            } else if first.contains(p) || second.contains(p) {
                45
            } else {
                30
            }
        });
        let tree = ZoneTree::new(screen, panels(&grid, screen, screen, 100, &[]));
        assert_eq!(tree.len(), 3);
        assert_eq!(tree.chain(Point { x: 80, y: 180 })[1].rect, first);
        assert_eq!(tree.chain(Point { x: 600, y: 340 })[1].rect, second);
        let masked = panels(&grid, screen, screen, 100, &[first]);
        assert_eq!(masked.iter().map(|z| z.rect).collect::<Vec<_>>(), [second]);
    }

    #[test]
    fn title_and_tab_strips_survive_opposite_contrast_and_a_broken_edge() {
        let screen = rect(0, 0, 1000, 700);
        let grid = image(screen, |x, y| {
            if y < 48 {
                38
            } else if y < 93 || (y < 96 && x < 340) {
                30
            } else {
                44
            }
        });
        let tree = ZoneTree::new(screen, panels(&grid, screen, screen, 150, &[]));
        let at = |y| tree.chain(Point { x: 800, y }).last().unwrap().rect;
        assert_eq!(at(10), rect(0, 0, 1000, 48));
        assert_eq!(at(60), rect(0, 48, 1000, 93));
        assert_eq!(at(500), rect(0, 93, 1000, 700));
    }

    #[test]
    fn a_small_cover_does_not_erase_a_long_divider() {
        let screen = rect(0, 0, 1000, 700);
        let cover = rect(200, 20, 400, 130);
        let grid = image(screen, |x, y| {
            if cover.contains(Point { x, y }) {
                128
            } else if x < 300 {
                30
            } else {
                40
            }
        });
        assert_eq!(panels(&grid, screen, screen, 100, &[cover, cover]).len(), 2);
    }

    #[test]
    fn a_cover_cannot_supply_the_missing_votes_for_a_divider() {
        let screen = rect(0, 0, 1000, 700);
        let cover = rect(300, 385, 400, 560);
        let grid = image(screen, |x, y| {
            if cover.contains(Point { x, y }) || (x >= 300 && y < 385) {
                40
            } else {
                30
            }
        });
        assert!(panels(&grid, screen, screen, 100, &[cover]).is_empty());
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
