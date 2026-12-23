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
    votes: Vec<u8>,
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
            votes: Vec::new(),
        };
        picture.find_cards(region);
        for &rect in &picture.cards {
            out.push(Zone {
                rect,
                kind: ZoneKind::Part,
                depth: 1,
                raw_depth: 0,
                from: i32::MIN,
                control: 50_033,
            });
        }
        picture.split(region, 1, &mut out);
        for i in 0..picture.cards.len() {
            let rect = picture.cards[i];
            picture.split(rect, 2, &mut out);
        }
    }
    out
}

/// The cards a shell surface's window shows (a jump list, Start and the phone panel beside
/// it, the Search panel): its box spans a see-through margin around them, and neither UI
/// Automation nor child windows say where they are, so they are traced in the frozen
/// picture (`grid`, covering `bounds`) inside the box `window`.
///
/// These surfaces open from the taskbar: each card stands on the foot of the box, about a
/// margin above it. The trace starts at the bottom edge under the box's middle column and
/// near its left and right sides (Start beside a left-aligned taskbar, quick settings at
/// the right); of what they find, the card nearest that margin wins. Each follows the edge
/// to the bottom corners, the corners up to the straight sides, the sides up to the top
/// corners, and takes the top edge there. Only the card's outline
/// is read, never what it holds, so rows, separators, a focus ring or a search box inside
/// do not stop it, and nothing about its size is assumed. A second card standing on the
/// same foot across a narrow gap (Start's phone panel) follows the first.
///
/// Empty when no card stands on the foot.
pub(super) fn band_cards(
    grid: &LumaGrid,
    bounds: Rect,
    window: Rect,
    scale: u32,
    monitor_width: u32,
) -> Vec<Rect> {
    let Some(region) = bounds.intersect(&window) else {
        return Vec::new();
    };
    if grid.size != bounds.size()
        || u64::from(grid.size.w) * u64::from(grid.size.h) != grid.luma.len() as u64
    {
        return Vec::new();
    }
    let foot = Foot {
        pixels: &grid.luma,
        bounds,
        r: region,
        monitor_width,
        scale: i32::try_from(scale.clamp(100, 500)).unwrap_or(100),
    };
    if region.width() <= foot.dip(80) as u32 || region.height() <= foot.dip(64) as u32 {
        return Vec::new();
    }
    let middle = region.left + (region.width() / 2) as i32;
    // A window behind can stand near the foot too: of what each start finds, the card
    // whose foot sits nearest the shell's margin (12 DIP above the box's foot) is it.
    let expected = window.bottom - foot.dip(SHELL_MARGIN);
    let margin = |c: &Rect| c.bottom.abs_diff(expected);
    // A background window traced in the middle can extend behind a
    // left-aligned Start or a right-aligned flyout. Only an exact match
    // makes the remaining seeds unnecessary.
    let mut best = None;
    for x in [
        middle,
        region.left + foot.dip(48),
        region.right - foot.dip(48),
    ] {
        if let Some(card) = foot.card(x, None, expected)
            && best.as_ref().is_none_or(|old| margin(&card) < margin(old))
        {
            best = Some(card);
            if margin(&card) == 0 {
                break;
            }
        }
    }
    let Some(first) = best else {
        return Vec::new();
    };
    let mut out = vec![first];
    for d in [1, -1] {
        if let Some(mut other) = foot.neighbour(first, d) {
            foot.check_tops(&mut out[0], &mut other);
            out.push(other);
        }
    }
    out
}

/// The frozen picture of [`band_cards`] and the part `r` of it a surface's box covers, read
/// by desktop coordinates. Every read stays inside `r`.
struct Foot<'a> {
    pixels: &'a [u8],
    bounds: Rect,
    r: Rect,
    monitor_width: u32,
    scale: i32,
}

/// Typical clear space below a shell card, in DIP.
const SHELL_MARGIN: i32 = 12;
/// How much a card's tone may change from one pixel to the next inside it: acrylic is a
/// blur of what lies behind it, with a little noise.
const CARD_DRIFT: i32 = 5;
/// The least step a card's stroke makes against the next column or row, to be taken in.
const STROKE_STEP: i32 = 6;
/// How far a stroke's tone stands from the card's fill: further than an anti-aliased
/// edge pixel or the fill's own drift across a few pixels.
const UNLIKE_FILL: i32 = 3 * STROKE_STEP;
/// How far a card's fill may stand, anywhere up its side, from the tone that side shows at
/// its foot: a band of another shade lies along the foot of some (Start's bottom bar).
const LIKE_FOOT: i32 = 2 * UNLIKE_FILL;

impl Foot<'_> {
    fn dip(&self, n: i32) -> i32 {
        ((n * self.scale + 50) / 100).max(1)
    }

    fn at(&self, x: i32, y: i32) -> i32 {
        let stride = self.bounds.width() as usize;
        let i = (y - self.bounds.top) as usize * stride + (x - self.bounds.left) as usize;
        i32::from(self.pixels[i])
    }

    /// Row `y` of the picture, read by desktop column through [`Foot::px`].
    fn row(&self, y: i32) -> &[u8] {
        let stride = self.bounds.width() as usize;
        let start = (y - self.bounds.top) as usize * stride;
        &self.pixels[start..start + stride]
    }

    fn px(&self, row: &[u8], x: i32) -> i32 {
        i32::from(row[(x - self.bounds.left) as usize])
    }

    fn step(&self, (x0, y0): (i32, i32), (x1, y1): (i32, i32)) -> i32 {
        (self.at(x0, y0) - self.at(x1, y1)).abs()
    }

    /// The card standing on the foot at column `x`: its bottom found among the columns of
    /// `span` when given (a neighbour), else around `x`.
    fn card(&self, x: i32, span: Option<(i32, i32)>, expected: i32) -> Option<Rect> {
        let r = self.r;
        if x <= r.left + 1 || x >= r.right - 2 {
            return None;
        }
        let (xs, mut edges) = self.bottom_edges(x, span);
        // The strongest edge can belong to a page behind the shell. Try it
        // first, then up to three alternatives near the expected margin.
        // Only a complete trace competes, including the stroke at its foot.
        let &(first, strongest) = edges
            .iter()
            .max_by_key(|&&(y, total)| (total, std::cmp::Reverse(y.abs_diff(expected))))?;
        edges.sort_unstable_by_key(|&(y, total)| {
            (y != first, y.abs_diff(expected), std::cmp::Reverse(total))
        });
        let mut best = None;
        for (inner, total) in edges.into_iter().take(4) {
            let outer = self.bottom_stroke(&xs, inner, expected);
            let Some(card) = self.trace(x, inner, outer) else {
                continue;
            };
            // A work-area host must not turn a nearly full-screen backdrop
            // into a zone. A real card can fill a narrow Search or jump-list
            // host. The picture, in turn, can include multiple monitors.
            if u64::from(card.width()) * 10 >= u64::from(self.monitor_width) * 9
                && u64::from(card.height()) * 10 >= u64::from(r.height()) * 9
            {
                continue;
            }
            let rank = (card.bottom.abs_diff(expected), std::cmp::Reverse(total));
            if best.is_none_or(|(old, _)| rank < old) {
                best = Some((rank, card));
            }
            if rank.0 == 0 && total == strongest {
                break;
            }
        }
        best.map(|(_, card)| card)
    }

    fn trace(&self, x: i32, inner: i32, outer: i32) -> Option<Rect> {
        let r = self.r;
        let left = self.bottom_end(inner, x, -1);
        let right = self.bottom_end(inner, x, 1);
        if right - left < self.dip(48) {
            return None;
        }
        let (xl, yl, wl) = self.corner(inner, left, -1)?;
        let (xr, yr, wr) = self.corner(inner, right, 1)?;
        // A corner only widens going up, and a card stands clear of its box's sides: a
        // trace that went inwards or ran out to the box is not a card.
        if xl > left || xr < right || xl <= r.left + 1 || xr >= r.right - 2 {
            return None;
        }
        // Each side is followed up along its outer column and along the fill's last one: a
        // stroke over a busy desktop can match what lies behind it, where the fill's edge
        // against the stroke still shows.
        // A walk can climb on over what lies behind, though (light text on a dark window,
        // in nearly the card's shade and ending on its side, steps against the outside row
        // after row): only a walk that the card's own fill backs on both sides counts, and
        // even that can happen over a page close to the fill's shade. Keep the other
        // endpoints too, so one side cannot move the whole search above the card.
        // Once such a walk has gone up the whole side, the others start a little below
        // where it stopped instead of at the foot. They differ from a walk all the way up
        // only where that one would have broken further down. Never below a walk the fill
        // does not back: started above the card, a walk tells nothing, and with every walk
        // there the card came out as tall as the text behind it ran (2026-12-17).
        let foot = yl.max(yr);
        let sides = self.fill_sides((xl, yl), (xr, yr));
        // Keep the two highest. One can follow a letter, but the two outer
        // walks together still beat two inner walks stopped on a hovered row.
        let (mut straight, mut second) = (i32::MAX, i32::MAX);
        for (x, d, y, skip) in [
            (xl, -1, yl, false),
            (xr, 1, yr, false),
            (wl, -1, yl, wl == xl),
            (wr, 1, yr, wr == xr),
        ] {
            if !skip {
                let from = y.min(straight.saturating_add(self.dip(24)));
                let mut walk = self.side_top(x, d, y, from);
                // A shortcut that found no side may already have started above the card.
                if walk == from && from < y {
                    walk = self.side_top(x, d, y, y);
                }
                if walk < second && self.backs(&sides, walk, 0, foot) {
                    second = straight.max(walk);
                    straight = straight.min(walk);
                }
            }
        }
        // No walk ends on the card's own fill: whatever stands on this foot, its sides
        // cannot be told from what lies behind, and it is no card rather than a tall one.
        if straight == i32::MAX {
            return None;
        }
        let agreed = if second == i32::MAX { straight } else { second };
        let backed = |y: i32| self.backs(&sides, y, self.dip(4), foot);
        let fills = |y: i32| sides.iter().all(|&(x, fill)| self.like(x, y, fill));
        let (fill_top, mut top) = self.top(xl, xr, [straight, agreed], &backed, &fills)?;
        // A card stands clear of its box's top as of its sides.
        if top <= r.top + 1 {
            return None;
        }
        // A stroke laid over what lies behind (Start's, a jump list's border) can match it
        // on one side while another shows it: each side that shows none takes the widest.
        let (sl, sr) = (
            self.side_stroke(xl, wl, -1, yl),
            self.side_stroke(xr, wr, 1, yr),
        );
        let stroke = sl.max(sr).min(self.dip(2));
        let (mut xl, mut xr, mut bottom) = (xl, xr, outer);
        if stroke > 0 {
            if sl == 0 && self.beyond_side(xl, -1, stroke, yl) {
                xl -= stroke;
            }
            if sr == 0 && self.beyond_side(xr, 1, stroke, yr) {
                xr += stroke;
            }
            if top == fill_top && self.beyond_fill(xl, xr, fill_top, -1, stroke) {
                top = fill_top - stroke;
            }
            if outer == inner && self.beyond_fill(xl, xr, inner - 1, 1, stroke) {
                bottom = inner + stroke;
            }
        }
        (inner - top >= self.dip(32)).then_some(Rect {
            left: xl,
            top,
            right: xr + 1,
            bottom,
        })
    }

    /// How many columns of a side's stroke lie inward from its outer column `edge` up to
    /// `walked`, where the walk through the card's fill ended (towards `d` is outside): the
    /// fewest, on the 8 DIP of rows above `y`, that differ clearly from that fill.
    fn side_stroke(&self, edge: i32, walked: i32, d: i32, y: i32) -> i32 {
        let span = (walked - edge).abs();
        (y - self.dip(8)..y)
            .filter(|&y| y > self.r.top)
            .map(|y| {
                let fill = self.at(walked, y);
                (0..span)
                    .take_while(|&k| (self.at(edge - d * k, y) - fill).abs() > UNLIKE_FILL)
                    .count() as i32
            })
            .min()
            .unwrap_or(0)
    }

    /// True when `(x, y)` is the last pixel of the card's fill going `(dx, dy)`: the `n`
    /// pixels past it stand clearly apart from it ([`UNLIKE_FILL`]) and the `n + 2` inward
    /// do not, so a stroke may lie past it (not past an inner rim, as Search's, whose tone
    /// steps back to the fill only further in).
    fn ends_fill(&self, (x, y): (i32, i32), (dx, dy): (i32, i32), n: i32) -> bool {
        let r = self.r;
        let inside =
            |(x, y): (i32, i32)| x > r.left && x < r.right - 1 && y > r.top && y < r.bottom;
        (1..=n).all(|k| {
            let p = (x + dx * k, y + dy * k);
            inside(p) && self.step((x, y), p) > UNLIKE_FILL
        }) && (1..=n + 2).all(|k| {
            let p = (x - dx * k, y - dy * k);
            inside(p) && self.step((x, y), p) <= UNLIKE_FILL
        })
    }

    /// True when the side's fill ends at column `fill` towards `d` ([`Foot::ends_fill`]),
    /// with `n` pixels of room past it, on most of the 8 DIP of rows above `y`.
    fn beyond_side(&self, fill: i32, d: i32, n: i32, y: i32) -> bool {
        let rows: Vec<i32> = (y - self.dip(8)..y).filter(|&y| y > self.r.top).collect();
        let held = rows
            .iter()
            .filter(|&&y| self.ends_fill((fill, y), (d, 0), n))
            .count();
        !rows.is_empty() && held * 4 >= rows.len() * 3
    }

    /// True when the card's fill ends at row `fill` towards `d` ([`Foot::ends_fill`]), with
    /// `n` pixels of room past it, across most of the card's middle, between columns `xl`
    /// and `xr`.
    fn beyond_fill(&self, xl: i32, xr: i32, fill: i32, d: i32, n: i32) -> bool {
        let margin = (xr - xl) * 15 / 100;
        let xs: Vec<i32> = (0..=8)
            .map(|k| xl + margin + (xr - xl - 2 * margin) * k / 8)
            .collect();
        let held = xs
            .iter()
            .filter(|&&x| self.ends_fill((x, fill), (0, d), n))
            .count();
        held * 4 >= xs.len() * 3
    }

    /// Sample columns and the rows within 40 DIP of the foot where most
    /// samples step out of a smooth fill, with each row's total contrast.
    fn bottom_edges(&self, x: i32, span: Option<(i32, i32)>) -> (Vec<i32>, Vec<(i32, i32)>) {
        let r = self.r;
        let gap = self.dip(4);
        let xs: Vec<i32> = match span {
            Some((a, z)) => (a.min(z)..a.max(z)).step_by(gap as usize).collect(),
            None => (-8..=8).map(|k| x + k * gap).collect(),
        };
        let xs: Vec<i32> = xs
            .into_iter()
            .filter(|&x| x >= r.left + self.dip(16) && x < r.right - self.dip(16))
            .collect();
        if xs.len() < 4 {
            return (xs, Vec::new());
        }
        // The fill is read just above the edge: a hovered bottom row's highlight ends 4 DIP
        // above it.
        let inset = self.dip(1);
        let mut edges = Vec::new();
        let lowest = (r.top + self.dip(48)).max(r.bottom - self.dip(40));
        for y in (lowest + 1..r.bottom).rev() {
            let (mut votes, mut total) = (0, 0);
            let (edge, under) = (self.row(y - 1), self.row(y));
            let (fill, over) = (
                self.row(y - 1 - inset),
                self.row(y - 1 - inset - self.dip(1)),
            );
            for &x in &xs {
                let at = self.px(edge, x);
                let step = (at - self.px(under, x)).abs();
                let tone = self.px(fill, x);
                if step >= 2
                    && (at - self.px(edge, x + 1)).abs() <= CARD_DRIFT
                    && (tone - self.px(fill, x + 1)).abs() <= CARD_DRIFT
                    && (tone - self.px(over, x)).abs() <= CARD_DRIFT
                {
                    votes += 1;
                    total += step;
                }
            }
            if votes * 4 >= xs.len() * 3 {
                edges.push((y, total));
            }
        }
        (xs, edges)
    }

    fn bottom_stroke(&self, xs: &[i32], inner: i32, expected: i32) -> i32 {
        // Once the edge reaches the expected foot, do not extend the
        // stroke across the gap to a second edge on the page behind it.
        let mut outer = inner;
        for k in 0..self.dip(3) {
            if inner + k + 1 >= self.r.bottom || outer == expected {
                break;
            }
            let row = inner + k;
            let held = xs
                .iter()
                .filter(|&&x| {
                    self.step((x, row), (x, row + 1)) >= STROKE_STEP
                        && self.step((x, row), (x + 1, row)) <= CARD_DRIFT
                })
                .count();
            if held * 4 >= xs.len() * 3 {
                outer = inner + k + 1;
            }
        }
        outer
    }

    /// The last column of the straight bottom edge (row `bottom - 1`, running on smoothly
    /// in the card's own tone, over row `bottom`) from `x` towards `d`, past stretches of
    /// up to 8 DIP where what lies below matches.
    fn bottom_end(&self, bottom: i32, x: i32, d: i32) -> i32 {
        let need = (self.step((x, bottom - 1), (x, bottom)) / 3).max(2);
        // The fill as last seen on the edge: past the corner the row runs on over what lies
        // behind, which may step against the row below and run smoothly too.
        let mut fill = self.at(x, bottom - 1);
        let (mut x, mut last, mut gap) = (x, x, 0);
        while x + d > self.r.left + 1 && x + d < self.r.right - 1 {
            x += d;
            if self.step((x, bottom - 1), (x, bottom)) >= need
                && self.step((x, bottom - 1), (x - d, bottom - 1)) <= CARD_DRIFT
                && (self.at(x, bottom - 1) - fill).abs() <= 2 * CARD_DRIFT
            {
                fill = self.at(x, bottom - 1);
                (last, gap) = (x, 0);
            } else {
                gap += 1;
                if gap > self.dip(8) {
                    break;
                }
            }
        }
        last
    }

    /// From `x` along row `y` towards `d` while the card's tone runs on.
    fn walk(&self, y: i32, x: i32, d: i32) -> i32 {
        let mut x = x;
        while x + d > self.r.left
            && x + d < self.r.right - 1
            && self.step((x + d, y), (x, y)) <= CARD_DRIFT
        {
            x += d;
        }
        x
    }

    /// Follows a bottom corner up from the end `x` of the straight bottom edge, row by row
    /// from just inside the outline of the row below, until the outline stays put for 8
    /// DIP: the straight side. Gives the side's outer column (past a stroke, read on the 8
    /// DIP of rows above), that row, and the column the walk ended on (inside any stroke).
    fn corner(&self, bottom: i32, x: i32, d: i32) -> Option<(i32, i32, i32)> {
        let r = self.r;
        let still = self.dip(8) as usize;
        let mut seen: Vec<(i32, i32)> = Vec::new();
        let mut x = x;
        let lowest = (r.top + still as i32 + 1).max(bottom - self.dip(40));
        for y in (lowest..bottom).rev() {
            let start = (x - 2 * d).clamp(r.left + 1, r.right - 2);
            x = self.walk(y, start, d);
            seen.push((y, x));
            if seen.len() > still
                && seen[seen.len() - still..]
                    .iter()
                    .all(|&(_, v)| v.abs_diff(x) <= 1)
            {
                // The top of a wide corner already looks straight: its stroke is read on
                // the rows above, where the side is.
                let rows: Vec<i32> = (y - still as i32..y).filter(|&y| y > r.top).collect();
                return Some((self.stroke(&rows, x, d), y, x));
            }
        }
        None
    }

    /// The outermost column within 3 DIP past `x` (towards `d`) that runs on smoothly and
    /// still steps against the next on most of `rows`: a card's stroke, lighter or darker
    /// than its fill. A stroke found runs on up to 6 DIP out, past a hovered row's
    /// highlight (4 DIP in from the sides) where the walk may have stopped. The top and the
    /// bottom take theirs the same way, within 3 DIP.
    fn stroke(&self, rows: &[i32], x: i32, d: i32) -> i32 {
        let mut edge = x;
        for k in 1..=self.dip(6) {
            let c = x + d * k;
            if c <= self.r.left || c >= self.r.right - 1 {
                break;
            }
            let held = rows
                .iter()
                .filter(|&&y| {
                    self.step((c, y), (c + d, y)) >= STROKE_STEP
                        && self.step((c, y), (c, y + 1)) <= CARD_DRIFT
                })
                .count();
            // Past 3 DIP only a stroke already found runs on: a lone step there is a
            // neighbour's edge across a narrow gap (Start's phone panel).
            let reach = k <= self.dip(3) || edge == c - d;
            if held * 4 >= rows.len() * 3 && reach {
                edge = c;
            }
        }
        edge
    }

    /// The highest row of the straight side whose outer column is `x` (outside it,
    /// `x + d`), walking up from row `from` while it steps against what lies outside (as
    /// much as it does on the rows just above `y`, the side's foot) and the card just
    /// inside runs on smoothly in its own tone, past stretches of up to 16 DIP where any
    /// of that fails.
    fn side_top(&self, x: i32, d: i32, y: i32, from: i32) -> i32 {
        let mut steps: Vec<i32> = (y - self.dip(4)..=y)
            .map(|y| self.step((x, y), (x + d, y)))
            .collect();
        steps.sort_unstable();
        let need = (steps[steps.len() / 2] / 3).max(2);
        let inside = (x - d * self.dip(3)).clamp(self.r.left, self.r.right - 1);
        // The card's fill just inside, as the side has shown it: it follows only a slow
        // drift (a row within the fill's own drift of it), so a thin line across the card
        // or a band of another shade (Start's bottom bar) does not move it. Past the top
        // corner the column runs on over what lies behind, which may step and run smoothly
        // too, but stands apart from the fill.
        let mut fill = self.at(inside, from);
        // The column just inside, one row down: the walk goes up a row at a time.
        let mut below = fill;
        // After a break, rows count again only once a few hold in a row: a line of what
        // lies behind can cross the side for a row or two just above the card.
        let run_needed = self.dip(3);
        let (mut y, mut last, mut gap, mut run) = (from, from, 0, run_needed);
        while y - 1 > self.r.top {
            y -= 1;
            let row = self.row(y);
            let tone = self.px(row, inside);
            let smooth = (tone - below).abs() <= CARD_DRIFT;
            below = tone;
            if (self.px(row, x) - self.px(row, x + d)).abs() >= need
                && smooth
                && (tone - fill).abs() <= UNLIKE_FILL
            {
                if (tone - fill).abs() <= CARD_DRIFT {
                    fill = tone;
                }
                run += 1;
                gap = 0;
                if run >= run_needed {
                    last = y;
                }
            } else {
                run = 0;
                gap += 1;
                if gap > self.dip(16) {
                    break;
                }
            }
        }
        last
    }

    /// The columns 3 DIP inside the left side (outer column `xl`, foot `yl`) and the right
    /// one (`xr`, `yr`), each with the tone it holds at that foot, where the side was found
    /// straight: surely the card's fill.
    fn fill_sides(&self, (xl, yl): (i32, i32), (xr, yr): (i32, i32)) -> [(i32, i32); 2] {
        [(xl + self.dip(3), yl), (xr - self.dip(3), yr)].map(|(x, foot)| {
            let x = x.clamp(self.r.left, self.r.right - 1);
            (x, self.at(x, foot))
        })
    }

    /// True when `(x, y)` holds a card's fill, `fill` at its side's foot ([`LIKE_FOOT`]).
    fn like(&self, x: i32, y: i32, fill: i32) -> bool {
        (self.at(x, y) - fill).abs() <= LIKE_FOOT
    }

    /// True when the card's fill backs row `y` on both `sides` ([`Foot::fill_sides`]):
    /// from `skip` rows under it down to 16 DIP under it (and above `foot`), most rows of
    /// both columns hold their tone. What lies behind the card may step like its side or
    /// its top, but not show its fill on both sides. Where it does (a dark card over a
    /// dark window), this tells nothing, and every row is backed.
    fn backs(&self, sides: &[(i32, i32); 2], y: i32, skip: i32, foot: i32) -> bool {
        let rows = (y + skip)..(y + self.dip(16)).min(foot);
        if rows.is_empty() {
            return true;
        }
        sides.iter().all(|&(x, fill)| {
            let held = rows.clone().filter(|&r| self.like(x, r, fill)).count();
            held * 4 >= rows.len() * 3
        })
    }

    fn top_columns(xl: i32, xr: i32) -> [i32; 13] {
        let margin = (xr - xl) * 15 / 100;
        std::array::from_fn(|k| xl + margin + (xr - xl - 2 * margin) * k as i32 / 12)
    }

    /// A step out of a smooth card, and whether it continues either side of the
    /// sampled columns. Text can hit the columns themselves with much stronger
    /// contrast than the border, but rarely across all three pixels of each sample.
    fn top_step(&self, xs: &[i32], y: i32) -> Option<(bool, i32)> {
        let (row, under) = (self.row(y), self.row(y + self.dip(4)));
        let smooth = xs
            .iter()
            .filter(|&&x| (self.px(row, x) - self.px(under, x)).abs() <= 8)
            .count();
        if smooth * 5 < xs.len() * 3 {
            return None;
        }
        let over = self.row(y - 1);
        let step = |x| (self.px(row, x) - self.px(over, x)).abs();
        let (mut total, mut stepped) = (0, 0);
        for &x in xs {
            let contrast = step(x);
            total += contrast;
            stepped += usize::from(contrast >= 2);
        }
        if stepped * 4 < xs.len() * 3 {
            return None;
        }
        let offset = self.dip(3);
        let held = xs
            .iter()
            .filter(|&&x| step(x - offset) >= 2 && step(x) >= 2 && step(x + offset) >= 2)
            .count();
        Some((held * 4 >= xs.len() * 3, total))
    }

    /// Search up to 28 DIP above a side endpoint, but no more than 12 DIP above
    /// where the card's fill ends (rounded corners). With no visible edge, infer
    /// a top 2 DIP above that end. A page matching the fill gives no such bound.
    fn top_limit(&self, straight: i32, fills: &dyn Fn(i32) -> bool) -> (i32, Option<i32>) {
        let highest = (self.r.top + 1).max(straight - self.dip(28));
        let (mut ends, mut gap) = (straight, 0);
        for y in (highest..straight).rev() {
            if fills(y) {
                (ends, gap) = (y, 0);
            } else {
                gap += 1;
                if gap > self.dip(3) {
                    break;
                }
            }
        }
        if ends > highest {
            let limit = highest.max(ends - self.dip(12));
            (limit, Some((ends - self.dip(2)).max(limit)))
        } else {
            (highest, None)
        }
    }

    /// Search around the highest backed walk and, if it strayed, the next
    /// as well. A measured border in either search beats both inferred tops.
    /// Gives the fill's first row and the top past the stroke.
    fn top(
        &self,
        xl: i32,
        xr: i32,
        [straight, agreed]: [i32; 2],
        backed: &dyn Fn(i32) -> bool,
        fills: &dyn Fn(i32) -> bool,
    ) -> Option<(i32, i32)> {
        let xs = Self::top_columns(xl, xr);
        let mut best = None;
        let mut fallback = None;
        let mut last = self.r.top;
        for anchor in [straight, agreed] {
            let end = (anchor + self.dip(8)).min(self.r.bottom - 1 - self.dip(4));
            if end <= last {
                continue;
            }
            let (limit, inferred) = self.top_limit(anchor, fills);
            fallback = inferred.or(fallback);
            for y in limit.max(last + 1)..=end {
                let Some((continuous, total)) = self.top_step(&xs, y) else {
                    continue;
                };
                // A separator or focus ring has the fill again just above it.
                let above = y - self.dip(4);
                let fill_above = above > self.r.top
                    && xs
                        .iter()
                        .filter(|&&x| self.step((x, above), (x, y + 1)) <= CARD_DRIFT)
                        .count()
                        * 4
                        >= xs.len() * 3;
                // Among otherwise equal borders, prefer one near the corners
                // to a stronger rule across the page behind them.
                let near = y >= agreed - self.dip(12);
                let rank = (backed(y), !fill_above, continuous, near, total);
                best = best.max(Some((rank, y)));
            }
            last = end;
        }
        let inner = best.map(|(_, y)| y).or(fallback)?;
        let mut top = inner;
        for k in 1..=self.dip(3) {
            let y = inner - k;
            if y - 1 <= self.r.top {
                break;
            }
            let held = xs
                .iter()
                .filter(|&&x| {
                    self.step((x, y), (x, y - 1)) >= STROKE_STEP
                        && self.step((x, y), (x + 1, y)) <= CARD_DRIFT
                })
                .count();
            if held * 4 >= xs.len() * 3 {
                top = y;
            }
        }
        Some((inner, top))
    }

    /// Both sides of a card can follow text. Before joining the pair, check
    /// for a border across each card at its own top, including any stroke.
    /// A neighbour can guide a missing top only where that border continues.
    fn check_tops(&self, a: &mut Rect, b: &mut Rect) {
        if a.top == b.top {
            return;
        }
        let border = |card: Rect, top: i32| {
            if card.bottom - top < self.dip(32) {
                return false;
            }
            let xs = Self::top_columns(card.left, card.right - 1);
            (top..=top + self.dip(3)).any(|y| {
                self.top_step(&xs, y)
                    .is_some_and(|(continuous, _)| continuous)
            })
        };
        match (border(*a, a.top), border(*b, b.top)) {
            (true, false) if border(*b, a.top) => b.top = a.top,
            (false, true) if border(*a, b.top) => a.top = b.top,
            _ => {}
        }
    }

    /// A card standing on the same foot as `card` beside it, towards `d`, across a gap of
    /// at most 16 DIP: Start's phone panel.
    fn neighbour(&self, card: Rect, d: i32) -> Option<Rect> {
        let row = card.bottom - self.dip(14);
        let edge = if d > 0 { card.right } else { card.left - 1 };
        let mut tries = 3;
        for g in 1..self.dip(16) {
            let x = edge + d * g;
            if x <= self.r.left + 1 || x >= self.r.right - 1 {
                return None;
            }
            // A step in the gap may be what lies behind, not the next card's edge: the
            // search goes on past one that leads to no card, a few times.
            if self.step((x + d, row), (x, row)) >= STROKE_STEP {
                if tries == 0 {
                    return None;
                }
                tries -= 1;
                let start = x + d;
                let Some(found) = self.card(
                    start + d * self.dip(24),
                    Some((start, start + d * self.dip(80))),
                    card.bottom,
                ) else {
                    continue;
                };
                let apart = if d > 0 {
                    found.left - card.right
                } else {
                    card.left - found.right
                };
                if found.bottom.abs_diff(card.bottom) <= 2 && apart > 0 && apart < self.dip(16) {
                    return Some(found);
                }
            }
        }
        None
    }
}

/// Returns a 32-bit mask of columns in `0..32` where `|row_l[i] - row_r[i]| >= 2` and both
/// `row_l[i]` and `row_r[i]` repeat identically on the rows `gap` above and below.
///
/// # Safety
/// Requires AVX2, and each of the six pointers must be valid for 32 readable bytes.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sides_block_mask_avx2(
    row_l: *const u8,
    row_r: *const u8,
    abv_l: *const u8,
    abv_r: *const u8,
    blw_l: *const u8,
    blw_r: *const u8,
) -> u32 {
    use std::arch::x86_64::{
        __m256i, _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_max_epu8,
        _mm256_min_epu8, _mm256_movemask_epi8, _mm256_set1_epi8, _mm256_setzero_si256,
        _mm256_sub_epi8, _mm256_subs_epu8,
    };
    // SAFETY: caller guarantees AVX2 and 32 readable bytes at every pointer.
    unsafe {
        let l = _mm256_loadu_si256(row_l.cast::<__m256i>());
        let r = _mm256_loadu_si256(row_r.cast::<__m256i>());
        let al = _mm256_loadu_si256(abv_l.cast::<__m256i>());
        let ar = _mm256_loadu_si256(abv_r.cast::<__m256i>());
        let bl = _mm256_loadu_si256(blw_l.cast::<__m256i>());
        let br = _mm256_loadu_si256(blw_r.cast::<__m256i>());
        let diff = _mm256_sub_epi8(_mm256_max_epu8(l, r), _mm256_min_epu8(l, r));
        let ge2 = _mm256_cmpeq_epi8(
            _mm256_subs_epu8(_mm256_set1_epi8(2), diff),
            _mm256_setzero_si256(),
        );
        let eq_r = _mm256_and_si256(_mm256_cmpeq_epi8(r, ar), _mm256_cmpeq_epi8(r, br));
        let eq_l = _mm256_and_si256(_mm256_cmpeq_epi8(l, al), _mm256_cmpeq_epi8(l, bl));
        _mm256_movemask_epi8(_mm256_and_si256(ge2, _mm256_and_si256(eq_r, eq_l))) as u32
    }
}

/// Adds one vote per column `k in 0..votes.len()` where `|line[k+1] - line[k+2]| >= 3` and
/// `line[k] == line[k+1] || line[k+3] == line[k+2]`, 32 columns at a time with AVX2.
///
/// # Safety
/// Requires AVX2, and `line.len() >= votes.len() + 3`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn vertical_votes_row_avx2(line: &[u8], votes: &mut [u8]) {
    use std::arch::x86_64::{
        __m256i, _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_max_epu8,
        _mm256_min_epu8, _mm256_or_si256, _mm256_set1_epi8, _mm256_setzero_si256,
        _mm256_storeu_si256, _mm256_sub_epi8, _mm256_subs_epu8,
    };
    let n = votes.len();
    let blocks = n / 32;
    let ptr = line.as_ptr();
    let vptr = votes.as_mut_ptr();
    let zero = _mm256_setzero_si256();
    let three = _mm256_set1_epi8(3);
    for b in 0..blocks {
        let off = b * 32;
        // SAFETY: `off + 35 <= n + 3 <= line.len()` and `off + 32 <= votes.len()`.
        unsafe {
            let w0 = _mm256_loadu_si256(ptr.add(off).cast::<__m256i>());
            let w1 = _mm256_loadu_si256(ptr.add(off + 1).cast::<__m256i>());
            let w2 = _mm256_loadu_si256(ptr.add(off + 2).cast::<__m256i>());
            let w3 = _mm256_loadu_si256(ptr.add(off + 3).cast::<__m256i>());
            let diff = _mm256_sub_epi8(_mm256_max_epu8(w1, w2), _mm256_min_epu8(w1, w2));
            let ge3 = _mm256_cmpeq_epi8(_mm256_subs_epu8(three, diff), zero);
            let rep = _mm256_or_si256(_mm256_cmpeq_epi8(w0, w1), _mm256_cmpeq_epi8(w3, w2));
            // `hit` has `0xFF` (-1) where the predicate holds; subtracting -1 adds 1.
            let hit = _mm256_and_si256(ge3, rep);
            let cur = _mm256_loadu_si256(vptr.add(off).cast::<__m256i>());
            let next = _mm256_sub_epi8(cur, hit);
            _mm256_storeu_si256(vptr.add(off).cast::<__m256i>(), next);
        }
    }
    vertical_votes_row_scalar(&line[blocks * 32..], &mut votes[blocks * 32..]);
}

#[inline]
fn vertical_votes_row_scalar(line: &[u8], votes: &mut [u8]) {
    let n = votes.len();
    let (w0, w1, w2, w3) = (&line[..n], &line[1..=n], &line[2..n + 2], &line[3..]);
    for k in 0..n {
        let (a, b) = (w1[k], w2[k]);
        votes[k] += u8::from((a.abs_diff(b) >= 3) & ((w0[k] == a) | (w3[k] == b)));
    }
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
        #[cfg(target_arch = "x86_64")]
        let avx2 = std::arch::is_x86_feature_detected!("avx2");
        for y in (gap..h.saturating_sub(gap)).step_by(gap) {
            let row = &pixels[y * stride..y * stride + w];
            let above = &pixels[(y - gap) * stride..][..w];
            let below = &pixels[(y + gap) * stride..][..w];
            let mut try_column = |x: usize| -> bool {
                let (a, b) = (row[x - 1], row[x]);
                if a.abs_diff(b) < 2 || y < until[x] {
                    return true;
                }
                let same = |line: usize| {
                    let at = line * stride + x;
                    pixels[at - 1] == a && pixels[at] == b
                };
                if !same(y - gap) || !same(y + gap) {
                    return true;
                }
                let (mut top, mut bottom) = (y, y + 1);
                while top > 0 && same(top - 1) {
                    top -= 1;
                }
                // A short run cannot reach the minimum height if its last
                // required pixel is missing, even when the samples line up.
                let last = top + gap * 2 - 1;
                if last >= h || (last > y && !same(last)) {
                    return true;
                }
                while bottom < h && same(bottom) {
                    bottom += 1;
                }
                until[x] = bottom;
                if top == 0 || bottom == h || bottom - top < gap * 2 {
                    return true;
                }
                if sides.len() == MAX_SIDES {
                    // Repeated patterns are a poor source of individual cards.
                    return false;
                }
                sides.push(Side {
                    x,
                    top,
                    bottom,
                    outside: a,
                    inside: b,
                });
                true
            };

            #[cfg(target_arch = "x86_64")]
            if avx2 {
                let mut start = 1usize;
                while start + 32 <= w {
                    // SAFETY: runtime-checked AVX2 above; `start >= 1` and `start + 32 <= w`
                    // guarantee all 6 pointers have at least 32 readable bytes in their slices.
                    let mut mask = unsafe {
                        sides_block_mask_avx2(
                            row.as_ptr().add(start - 1),
                            row.as_ptr().add(start),
                            above.as_ptr().add(start - 1),
                            above.as_ptr().add(start),
                            below.as_ptr().add(start - 1),
                            below.as_ptr().add(start),
                        )
                    };
                    while mask != 0 {
                        let bit = mask.trailing_zeros() as usize;
                        mask &= mask - 1;
                        if !try_column(start + bit) {
                            return Vec::new();
                        }
                    }
                    start += 32;
                }
                for x in start..w {
                    if !try_column(x) {
                        return Vec::new();
                    }
                }
                continue;
            }

            // Scalar fallback: check 16-column blocks branchlessly so non-AVX2 targets still
            // skip flat spans quickly.
            const BLOCK: usize = 16;
            for start in (1..w).step_by(BLOCK) {
                if start + BLOCK <= w {
                    let left = &row[start - 1..][..BLOCK];
                    let right = &row[start..][..BLOCK];
                    let (abv, blw) = (&above[start..][..BLOCK], &below[start..][..BLOCK]);
                    let mut any = false;
                    for i in 0..BLOCK {
                        any |= (left[i].abs_diff(right[i]) >= 2)
                            & (right[i] == abv[i])
                            & (right[i] == blw[i]);
                    }
                    if !any {
                        continue;
                    }
                }
                for x in start..(start + BLOCK).min(w) {
                    if !try_column(x) {
                        return Vec::new();
                    }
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

    fn split(&mut self, r: Rect, depth: u16, out: &mut Vec<Zone>) {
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
                raw_depth: 0,
                from: i32::MIN,
                control: 50_033,
            });
            self.split(rect, depth + 1, out);
        }
    }

    /// How many of the samples on each vertical candidate line `first..=last`
    /// step across it either way (by at least 3, repeated on its own side): a
    /// line with fewer than its support in total cannot have that many in one
    /// direction. Reuses `self.votes` across recursive splits.
    fn fill_vertical_edge_votes(
        &mut self,
        origin: usize,
        offsets: &[usize; SAMPLES],
        first: u32,
        last: u32,
    ) {
        let n = (last - first + 1) as usize;
        self.votes.clear();
        self.votes.resize(n, 0);
        #[cfg(target_arch = "x86_64")]
        let avx2 = std::arch::is_x86_feature_detected!("avx2");
        for &offset in offsets {
            // Line `first + k` reads the pixels `first + k - 2 ..= first + k + 1`.
            let line = &self.pixels[origin + offset + first as usize - 2..][..n + 3];
            #[cfg(target_arch = "x86_64")]
            if avx2 {
                // SAFETY: runtime-checked AVX2 above; `line.len() == n + 3 == self.votes.len() + 3`.
                unsafe { vertical_votes_row_avx2(line, &mut self.votes) };
                continue;
            }
            vertical_votes_row_scalar(line, &mut self.votes);
        }
    }

    /// Score and desktop coordinate. Leave enough room on each side for a
    /// sidebar or a horizontal toolbar. Ignore densely ruled lists and grids.
    fn best_cut(&mut self, r: Rect, vertical: bool) -> (usize, i32) {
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
        if vertical {
            self.fill_vertical_edge_votes(origin, &offsets, margin, length - margin);
        }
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
            if vertical && (self.votes[(d - margin) as usize] as usize) < support {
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
    use crate::fixtures::rect;
    use snip_geometry::{Point, ZoneScale, ZoneTree};

    fn band_cards(grid: &LumaGrid, bounds: Rect, window: Rect, scale: u32) -> Vec<Rect> {
        super::band_cards(grid, bounds, window, scale, bounds.width())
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

    fn inset(r: Rect, by: i32) -> Rect {
        rect(r.left + by, r.top + by, r.right - by, r.bottom - by)
    }

    // One-pixel border and a little variation in the acrylic.
    fn light_card(c: Rect, radius: i32, stroke: u8, fill: u8, x: i32, y: i32) -> Option<u8> {
        if !rounded(c, radius, x, y) {
            None
        } else if !rounded(inset(c, 1), radius - 1, x, y) {
            Some(stroke)
        } else {
            Some(fill + (x * 7 + y * 13).rem_euclid(2) as u8)
        }
    }

    /// A shell card (rounded, with a one-pixel stroke, a faintly noisy acrylic fill and
    /// content) inside a band window's box, over a busy background that for a stretch
    /// matches its stroke; a flat window behind the margin, larger than the card but
    /// clear of the foot of the box, is not taken for it.
    #[test]
    fn a_shell_card_on_a_busy_background_is_the_band_window_s_card() {
        let screen = rect(0, 0, 1600, 1000);
        let window = rect(100, 40, 1500, 960);
        let card = rect(600, 420, 1000, 940);
        let behind = rect(130, 60, 560, 780);
        let background = |x: i32, y: i32| {
            let mut hash =
                (x as u32).wrapping_mul(0x9e37_79b9) ^ (y as u32).wrapping_mul(0x85eb_ca6b);
            hash ^= hash >> 15;
            hash = hash.wrapping_mul(0x2c1b_3c6d);
            hash ^= hash >> 12;
            if behind.contains(Point { x, y }) {
                200
            } else if (600..620).contains(&y) && x < card.left {
                75
            } else {
                (hash >> 24) as u8
            }
        };
        let inner = inset(card, 1);
        let grid = image(screen, |x, y| {
            if !rounded(card, 18, x, y) {
                background(x, y)
            } else if !rounded(inner, 17, x, y) {
                75
            } else if x > 650 && x < 950 && y > 480 && y < 880 && x % 60 < 36 && y % 60 < 36 {
                210
            } else {
                40 + ((x * 7 + y * 13) % 2) as u8
            }
        });
        assert_eq!(band_cards(&grid, screen, window, 150), vec![card]);
        let bare = image(screen, background);
        assert!(band_cards(&bare, screen, window, 150).is_empty());
    }

    /// Inside `c` with corners of `radius` (the corner circles' centres `radius` in).
    fn rounded(c: Rect, radius: i32, x: i32, y: i32) -> bool {
        let dx = x - x.clamp(c.left + radius, c.right - 1 - radius);
        let dy = y - y.clamp(c.top + radius, c.bottom - 1 - radius);
        c.contains(Point { x, y }) && dx * dx + dy * dy <= radius * radius
    }

    /// A jump list opened from the keyboard: the card holds a full-width separator and a
    /// dark focus ring round its first row, each a stronger edge than the card's own top
    /// and bottom, and its shadow below steps a little on every row. The whole card is
    /// the zone, not the rows under the separator or the ring.
    #[test]
    fn a_jump_list_is_its_whole_card_past_a_separator_and_a_focus_ring() {
        let screen = rect(0, 0, 800, 700);
        let window = rect(100, 100, 577, 600);
        let card = rect(119, 119, 559, 581);
        let ring = rect(125, 173, 553, 213);
        let grid = image(screen, |x, y| {
            if rounded(card, 12, x, y) {
                if (480..482).contains(&y) && (card.left + 1..card.right - 1).contains(&x) {
                    190
                } else if ring.contains(Point { x, y }) && !inset(ring, 3).contains(Point { x, y })
                {
                    24
                } else if (160..400).contains(&x) && y > 230 && y % 48 < 14 {
                    40
                } else {
                    212 + ((x * 7 + y * 13) % 2) as u8
                }
            } else if (581..595).contains(&y) && (card.left..card.right).contains(&x) {
                (100 - (595 - y) * 2) as u8
            } else {
                100
            }
        });
        assert_eq!(band_cards(&grid, screen, window, 150), vec![card]);
    }

    /// Start with its phone panel beside it over the whole work area: the main card has
    /// round corners as wide as Search's and a white search box just above its foot; the
    /// panel stands on the same foot across a narrow gap. Both are found, the main first.
    #[test]
    fn start_and_its_phone_panel_are_two_cards_on_one_foot() {
        let screen = rect(0, 0, 1600, 1000);
        let window = rect(0, 0, 1600, 960);
        let main = rect(300, 300, 900, 942);
        let phone = rect(906, 300, 1100, 942);
        let search = rect(318, 862, 882, 930);
        let background = |x: i32, y: i32| (90 + x / 64 + y / 128) as u8;
        let grid = image(screen, |x, y| {
            if search.contains(Point { x, y }) {
                return if inset(search, 2).contains(Point { x, y }) {
                    255
                } else {
                    200
                };
            }
            light_card(main, 30, 180, 230, x, y)
                .or_else(|| light_card(phone, 12, 180, 230, x, y))
                .unwrap_or_else(|| {
                    let shade = if (942..954).contains(&y) && (300..1100).contains(&x) {
                        (954 - y) * 2
                    } else {
                        0
                    };
                    (i32::from(background(x, y)) - shade) as u8
                })
        });
        assert_eq!(band_cards(&grid, screen, window, 150), vec![main, phone]);
    }

    // A dark lightbox inset slightly from a bright page has a stronger
    // bottom edge than the acrylic panels in front of it.
    #[test]
    fn a_lightbox_behind_start_or_search_is_not_a_shell_card() {
        let screen = rect(0, 0, 1600, 1000);
        let work = rect(0, 0, 1600, 960);
        for (scale, pad, rim, top) in [
            (100, 12, 4, 90),
            (125, 15, 9, 180),
            (150, 18, 15, 72),
            (200, 24, 16, 200),
        ] {
            let backdrop = rect(rim, top, 1600 - rim, 960 - rim);
            let start = rect(300, 300, 900, 960 - pad);
            let phone = rect(912, 300, 1200, 960 - pad);
            let search = rect(400, 240, 1200, 960 - pad);
            for cards in [vec![start, phone], vec![search]] {
                let mut grid = image(screen, |x, y| {
                    cards
                        .iter()
                        .find_map(|&c| light_card(c, 12, 72, 224, x, y))
                        .unwrap_or_else(|| if rounded(backdrop, 12, x, y) { 30 } else { 255 })
                });
                assert_eq!(band_cards(&grid, screen, work, scale), cards, "{scale}%");
                if cards == [search] {
                    let host = inset(search, -pad);
                    assert_eq!(band_cards(&grid, screen, host, scale), cards);
                    let clipped = rect(0, 0, 1600, search.bottom + 3);
                    grid.size = clipped.size();
                    grid.luma.truncate((clipped.bottom * 1600) as usize);
                    assert_eq!(band_cards(&grid, clipped, host, scale), cards);
                }
            }
        }
    }

    #[test]
    fn a_backdrop_filling_the_left_monitor_is_not_a_card_on_a_wide_desktop() {
        let desktop = rect(-1200, 0, 1600, 900);
        let work = rect(-1200, 0, 0, 780);
        let backdrop = rect(-1194, 60, -6, 774);
        let search = rect(-970, 130, -230, 762);
        let background = |x, y| if rounded(backdrop, 12, x, y) { 30 } else { 255 };
        let grid = image(desktop, background);
        assert!(super::band_cards(&grid, desktop, work, 150, 1200).is_empty());
        let grid = image(desktop, |x, y| {
            light_card(search, 12, 72, 224, x, y).unwrap_or_else(|| background(x, y))
        });
        let host = inset(search, -18);
        assert_eq!(super::band_cards(&grid, desktop, host, 150, 1200), [search]);
    }

    #[test]
    fn a_short_margin_keeps_a_card_but_not_a_nearly_full_screen_backdrop() {
        let screen = rect(0, 0, 1200, 820);
        let work = rect(0, 0, 1200, 780);
        let card = rect(240, 160, 960, 774);
        let backdrop = rect(6, 60, 1194, 774);
        for (panel, expected) in [(card, vec![card]), (backdrop, vec![])] {
            let grid = image(screen, |x, y| {
                light_card(panel, 12, 72, 224, x, y).unwrap_or(30)
            });
            assert_eq!(band_cards(&grid, screen, work, 150), expected);
        }
    }

    /// Start beside a taskbar on the left, with a window behind it in the middle of the
    /// work area whose foot is near the box's foot too: Start's card, a margin above the
    /// foot, is the one, not the window traced at the middle column.
    #[test]
    fn start_beside_a_left_taskbar_is_its_card_not_a_window_behind() {
        let screen = rect(0, 0, 1600, 1000);
        let window = rect(0, 0, 1600, 960);
        let start = rect(18, 300, 620, 942);
        for behind in [rect(700, 250, 1500, 930), rect(12, 180, 1588, 948)] {
            let grid = image(screen, |x, y| {
                light_card(start, 18, 170, 232, x, y)
                    .or_else(|| light_card(behind, 18, 170, 210, x, y))
                    .unwrap_or((90 + x / 64 + y / 128) as u8)
            });
            assert_eq!(band_cards(&grid, screen, window, 150), vec![start]);
        }
    }

    /// The hover highlight stands 4 DIP in from the sides. The jump list keeps
    /// its whole width with a visible stroke at 100 % and over black at 150 %.
    #[test]
    fn a_jump_list_with_its_bottom_row_hovered_keeps_its_width() {
        for (scale, screen, window, card, pad, row_top_offset) in [
            (
                100,
                rect(0, 0, 600, 600),
                rect(100, 100, 460, 500),
                rect(112, 112, 448, 488),
                4,
                40,
            ),
            (
                150,
                rect(0, 0, 800, 700),
                rect(100, 100, 577, 600),
                rect(119, 119, 559, 581),
                6,
                66,
            ),
        ] {
            let hover = rect(
                card.left + pad,
                card.bottom - row_top_offset,
                card.right - pad,
                card.bottom - pad,
            );
            let grid = image(screen, |x, y| {
                if !rounded(card, 2 * pad, x, y) {
                    if scale == 100 {
                        (90 + (x * 5 + y * 3) % 7) as u8
                    } else {
                        0
                    }
                } else if scale == 100 && !rounded(inset(card, 1), 7, x, y) {
                    180
                } else if rounded(hover, pad, x, y) {
                    225
                } else {
                    245
                }
            });
            assert_eq!(
                band_cards(&grid, screen, window, scale),
                vec![card],
                "{scale}% {card:?}"
            );
        }
    }

    /// A jump list over a busy desktop where a dark stripe behind runs along its left side
    /// and on above it: the side's walk up stops at the card's corner, where the card's
    /// fill ends, not up the stripe.
    #[test]
    fn a_card_s_side_stops_at_its_corner_beside_a_stripe_behind() {
        let screen = rect(0, 0, 800, 700);
        let window = rect(100, 100, 577, 600);
        let card = rect(119, 160, 559, 581);
        let grid = image(screen, |x, y| {
            if rounded(card, 12, x, y) {
                235
            } else if x < card.left && y >= card.top - 50 {
                40
            } else {
                120
            }
        });
        assert_eq!(band_cards(&grid, screen, window, 150), vec![card]);
    }

    /// Start's 2 px stroke is laid over what lies behind: here it matches the background
    /// above and below the card and shows only on the sides. The card still takes it on
    /// all four sides.
    #[test]
    fn a_stroke_that_shows_only_on_the_sides_is_taken_all_round() {
        let screen = rect(0, 0, 1600, 1000);
        let window = rect(0, 0, 1600, 960);
        let card = rect(400, 300, 1200, 942);
        let grid = image(screen, |x, y| {
            if !rounded(card, 30, x, y) {
                if (card.top..card.bottom).contains(&y) {
                    200
                } else {
                    120
                }
            } else if !rounded(inset(card, 2), 28, x, y) {
                120
            } else {
                232
            }
        });
        assert_eq!(band_cards(&grid, screen, window, 150), vec![card]);
    }

    /// Start over black (its stroke shows lighter than black): its bottom bar is a little
    /// darker than the rest and a 2 px line darker still runs along its top. The sides'
    /// walk up passes both: the card is the whole of Start, not its bottom bar.
    #[test]
    fn start_s_bottom_bar_and_its_line_do_not_end_the_sides() {
        let screen = rect(0, 0, 1600, 1000);
        let window = rect(0, 0, 1600, 960);
        let card = rect(400, 300, 1200, 942);
        let bar = card.bottom - 100;
        let grid = image(screen, |x, y| {
            if !rounded(card, 30, x, y) {
                0
            } else if !rounded(inset(card, 2), 28, x, y) {
                47
            } else if (bar..bar + 2).contains(&y) {
                203
            } else if y >= bar {
                217
            } else {
                227
            }
        });
        assert_eq!(band_cards(&grid, screen, window, 150), vec![card]);
    }

    /// A dark jump list opened from the keyboard: a bright focus ring round its first row
    /// sits just under the card's top, whose edge against what lies behind is faint. The
    /// top is the card's edge, not the ring's.
    #[test]
    fn a_focus_ring_just_under_a_faint_top_does_not_take_its_place() {
        let screen = rect(0, 0, 800, 700);
        let window = rect(100, 100, 577, 600);
        let card = rect(119, 119, 559, 581);
        let ring = rect(card.left + 6, card.top + 8, card.right - 6, card.top + 70);
        for interrupted in [false, true] {
            let grid = image(screen, |x, y| {
                let p = Point { x, y };
                if !rounded(card, 12, x, y) {
                    if y >= card.top {
                        0
                    } else if interrupted && [189, 214, 240, 266].contains(&x) {
                        48
                    } else {
                        56
                    }
                } else if ring.contains(p) && !inset(ring, 4).contains(p) {
                    if inset(ring, 2).contains(p) { 15 } else { 255 }
                } else {
                    48
                }
            });
            assert_eq!(
                band_cards(&grid, screen, window, 150),
                vec![card],
                "interrupted={interrupted}"
            );
        }
    }

    /// A line of what lies behind (a row of dark text) crosses the jump list's side a
    /// little above its top, in nearly the card's shade and ending right at the side's
    /// column, as on a busy desktop: the side's walk up does not take those three rows
    /// for more of the card, and the card does not grow up to the line.
    #[test]
    fn a_line_behind_just_above_the_card_is_not_more_of_its_side() {
        let screen = rect(0, 0, 800, 700);
        let window = rect(100, 100, 577, 600);
        let card = rect(119, 140, 559, 581);
        let grid = image(screen, |x, y| {
            if rounded(card, 8, x, y) {
                50
            } else if (card.top - 14..card.top - 11).contains(&y) {
                if x < card.right { 52 } else { 183 }
            } else {
                169
            }
        });
        assert_eq!(band_cards(&grid, screen, window, 150), vec![card]);
    }

    /// Start (and its phone panel beside it) over a dark chat whose lines of light text, in
    /// nearly Start's shade, run up from just above Start and end right at its right side:
    /// that side's walk up takes line after line for more of the card, but its left side
    /// shows no card there, and the card keeps its own top instead of the chat's.
    #[test]
    fn light_text_above_one_side_does_not_raise_the_card() {
        let screen = rect(0, 0, 1600, 1000);
        let window = rect(0, 0, 1600, 960);
        let main = rect(300, 420, 900, 942);
        let phone = rect(906, 420, 1100, 942);
        let draw_card = |c: Rect, radius: i32, x: i32, y: i32| {
            if !rounded(c, radius, x, y) {
                None
            } else if !rounded(inset(c, 2), radius - 2, x, y) {
                Some(47)
            } else {
                Some(227)
            }
        };
        let grid = image(screen, |x, y| {
            if let Some(v) = draw_card(main, 12, x, y).or_else(|| draw_card(phone, 12, x, y)) {
                return v;
            }
            if (120..main.top - 10).contains(&y)
                && (y - 120) % 24 < 10
                && (main.left + 80..main.right).contains(&x)
            {
                220
            } else if y < 118 {
                22
            } else {
                30
            }
        });
        assert_eq!(band_cards(&grid, screen, window, 150), vec![main, phone]);
    }

    /// Start and its phone panel as they stand on a 4K screen at 150 % (work area 0, 0,
    /// 3840, 2088; the pair 1083, 771 to 2757, 2070), light, over a dark window with a
    /// header: the picture with nothing behind the cards' sides but that window, to which
    /// `behind` adds what lies there (`None`: nothing).
    fn start_at_4k(behind: impl Fn(i32, i32) -> Option<u8>) -> (LumaGrid, Rect, Rect, [Rect; 2]) {
        let screen = rect(0, 0, 3840, 2160);
        let work = rect(0, 0, 3840, 2088);
        let main = rect(1083, 771, 2334, 2070);
        let phone = rect(2346, 771, 2757, 2070);
        let draw_card = |c: Rect, x: i32, y: i32| {
            if !rounded(c, 12, x, y) {
                None
            } else if !rounded(
                rect(c.left + 2, c.top + 2, c.right - 2, c.bottom - 2),
                10,
                x,
                y,
            ) {
                Some(47)
            } else {
                Some(227)
            }
        };
        let grid = image(screen, |x, y| {
            if y >= work.bottom {
                return 238;
            }
            if let Some(v) = draw_card(main, x, y).or_else(|| draw_card(phone, x, y)) {
                return v;
            }
            behind(x, y).unwrap_or(if y < 110 { 22 } else { 30 })
        });
        (grid, screen, work, [main, phone])
    }

    // Start and the 417 px phone panel on the 4K work area. The bright page shows
    // through the gap. A dark part of the post tints the middle of Start's acrylic.
    // Blend the edges of the 12 px corners: the side walk sees them before the
    // very first completely straight row.
    fn headline_scene(phone_top: i32) -> (LumaGrid, Rect, Rect, [Rect; 2]) {
        let bounds = rect(0, 0, 3840, 2160);
        let work = rect(0, 0, 3840, 2088);
        let main = rect(1083, 771, 2334, 2070);
        let phone = rect(2340, phone_top, 2757, 2070);
        let grid = image(bounds, |x, y| {
            if y >= work.bottom {
                return 238;
            }
            let post = (1630..2030).contains(&x);
            for c in [main, phone] {
                if c.contains(Point { x, y }) {
                    let dist = |p: i32, lo: i32, hi: i32| {
                        let p = p as f32 + 0.5;
                        p - p.clamp((lo + 12) as f32, (hi - 12) as f32)
                    };
                    let dx = dist(x, c.left, c.right);
                    let dy = dist(y, c.top, c.bottom);
                    let radius = (dx * dx + dy * dy).sqrt();
                    let fill = if post { 226.0 } else { 241.0 };
                    let stroke = 192.0;
                    return (255.0 - (255.0 - stroke) * (12.5 - radius).clamp(0.0, 1.0)
                        + (fill - stroke) * (10.5 - radius).clamp(0.0, 1.0))
                        as u8;
                }
            }
            if post && y < main.top { 60 } else { 255 }
        });
        (grid, bounds, work, [main, phone])
    }

    fn ink(grid: &mut LumaGrid, r: Rect, tone: u8) {
        for y in r.top..r.bottom {
            let start = y as usize * grid.size.w as usize + r.left as usize;
            grid.luma[start..start + r.width() as usize].fill(tone);
        }
    }

    // Only the strokes near the gap from two lines of text are needed. Neither
    // line reaches even one of the 13 columns sampled for either card's top.
    #[test]
    fn gap_text_cannot_raise_the_phone_panel() {
        let (mut grid, bounds, work, [main, phone]) = headline_scene(771);
        let trace = |g: &LumaGrid| band_cards(g, bounds, work, 150);
        assert_eq!(trace(&grid), [main, phone]);

        // Upper line crosses the fill check at x=2345. The lower stem is one
        // pixel to the right of the phone's side in the control.
        ink(&mut grid, rect(2344, 722, 2347, 732), 28);
        ink(&mut grid, rect(2341, 750, 2344, 756), 28);
        assert_eq!(trace(&grid), [main, phone]);
        ink(&mut grid, rect(2341, 750, 2344, 756), 255);
        ink(&mut grid, rect(2340, 750, 2343, 756), 28);

        let cards = trace(&grid);
        // The side walks must also recover the border without a neighbour.
        let alone = Rect {
            left: main.right,
            ..work
        };
        assert_eq!(band_cards(&grid, bounds, alone, 150), [phone]);
        // Without a stroke there is just one walk on each side.
        ink(&mut grid, phone, 241);
        assert_eq!(band_cards(&grid, bounds, alone, 150), [phone]);
        assert_eq!(
            crate::windows::cards_union(&cards),
            Some(main.union(&phone))
        );
        assert_eq!(cards, [main, phone]);
    }

    #[test]
    fn gap_text_cannot_raise_start() {
        let (mut grid, bounds, work, [main, phone]) = headline_scene(771);
        // The inner walk at x=2331 checks x=2326 for smoothness. The outer
        // side's fill check is at x=2328, under the upper letter's stem.
        ink(&mut grid, rect(2328, 722, 2332, 738), 28);
        ink(&mut grid, rect(2332, 722, 2335, 732), 28);
        assert_eq!(band_cards(&grid, bounds, work, 150), [main, phone]);
        ink(&mut grid, rect(2329, 752, 2332, 764), 28);
        let cards = band_cards(&grid, bounds, work, 150);
        let alone = Rect {
            right: phone.left,
            ..work
        };
        assert_eq!(band_cards(&grid, bounds, alone, 150), [main]);
        assert_eq!(
            crate::windows::cards_union(&cards),
            Some(main.union(&phone))
        );
        assert_eq!(cards, [main, phone]);
    }

    #[test]
    fn gap_text_baseline_cannot_outvote_the_phone_border() {
        let (mut grid, bounds, work, [main, phone]) = headline_scene(771);
        // An independent way to win with no side climb. A broken baseline at
        // the search limit steps in ten sampled columns, away from both sides.
        let mut baseline = |shift| {
            ink(&mut grid, rect(2400, 728, 2675, 737), 255);
            for (x, width) in [
                (2402, 7),
                (2426, 8),
                (2474, 4),
                (2496, 10),
                (2522, 3),
                (2548, 9),
                (2566, 8),
                (2590, 7),
                (2644, 3),
                (2664, 7),
            ] {
                ink(&mut grid, rect(x, 729 + shift, x + width, 737 + shift), 28);
            }
            band_cards(&grid, bounds, work, 150)
        };
        assert_eq!(baseline(-1), [main, phone]);
        let cards = baseline(0);
        assert_eq!(
            crate::windows::cards_union(&cards),
            Some(main.union(&phone))
        );
        assert_eq!(cards, [main, phone]);
        // Even a solid rule has less support from the corners than the real edge.
        ink(&mut grid, rect(2390, 729, 2700, 737), 28);
        assert_eq!(band_cards(&grid, bounds, work, 150), [main, phone]);
    }

    #[test]
    fn gap_text_on_both_phone_edges_leaves_start_as_a_guide() {
        let (mut grid, bounds, work, cards) = headline_scene(771);
        ink(&mut grid, rect(2344, 722, 2347, 732), 28);
        for x in [2340, 2342, 2754, 2756] {
            ink(&mut grid, rect(x, 750, x + 1, 756), 28);
        }
        assert_eq!(band_cards(&grid, bounds, work, 150), cards);
    }

    #[test]
    fn adjacent_cards_keep_their_own_borders_at_different_heights() {
        for top in [729, 813] {
            let (grid, bounds, work, cards) = headline_scene(top);
            assert_eq!(band_cards(&grid, bounds, work, 150), cards);
        }
    }

    /// Lines of light text behind, in nearly Start's shade, run up from just above Start to
    /// the header of the window behind and begin right at Start's left side, the first one
    /// walked: that walk takes line after line for more of the card. The walks after it
    /// then began above the card, where they told nothing, and none was left to say where
    /// the card's own fill ends: the card came out up to that header, or not at all.
    #[test]
    fn light_text_above_the_side_walked_first_does_not_raise_the_card() {
        let (grid, screen, work, [main, phone]) = start_at_4k(|x, y| {
            // Ten rows of every 24, the lowest line ending nine rows above Start.
            ((112..=762).contains(&y) && (y - 753).rem_euclid(24) < 10 && (1083..1583).contains(&x))
                .then_some(220)
        });
        assert_eq!(band_cards(&grid, screen, work, 150), vec![main, phone]);
    }

    /// No shell card is taller than its own fill on both of its sides. Here every walk up
    /// a side of Start is carried on by text behind (lines that begin or end on each of
    /// the columns walked, on both sides), up to the header of the window behind, whose
    /// edge then reads as a top: what is found may be Start as it is or nothing, never a
    /// card that reaches up past Start.
    #[test]
    fn a_shell_card_never_reaches_above_its_own_fill() {
        let (grid, screen, work, [main, _]) = start_at_4k(|x, y| {
            if !(112..=770).contains(&y) {
                return None;
            }
            // Lines that start on the left side's outer column and end on the right
            // side's, then lines that start and end two pixels further in (the columns
            // the fill is walked on), down to just above Start.
            let inset = match (y - 753).rem_euclid(24) {
                0..=6 => 0,
                12..=18 => 2,
                _ => return None,
            };
            ((1083 + inset..1583).contains(&x) || (1834..2334 - inset).contains(&x)).then_some(220)
        });
        let found = band_cards(&grid, screen, work, 150);
        assert!(
            found.iter().all(|c| c.top >= main.top),
            "a card above Start's own top: {found:?}"
        );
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
        let mut picture = Picture {
            pixels: &grid.luma,
            bounds: screen,
            above: &[],
            scale: 100,
            cards: Vec::new(),
            votes: Vec::new(),
        };
        let r = rect(-11, -3, 389, 280);
        let (stride, span) = (screen.width() as usize, r.height() as usize);
        let offsets: [usize; SAMPLES] =
            std::array::from_fn(|i| ((2 * i + 1) * span / (2 * SAMPLES)) * stride);
        let (first, last) = (48, r.width() - 48);
        let origin = picture.origin(r);
        picture.fill_vertical_edge_votes(origin, &offsets, first, last);
        let votes = &picture.votes;
        assert_eq!(votes.len(), (last - first + 1) as usize);
        for (d, &got) in (first..=last).zip(votes) {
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

    #[test]
    fn avx2_panel_helpers_match_scalar_bit_for_bit() {
        // Exercise boundary byte values (0, 1, 2, 3, 127, 128, 253, 254, 255) across all 32
        // lanes for signed/unsigned wrap safety in AVX2 comparisons.
        let mut seed = 0xCAFE_BABEu32;
        let palette = [
            0u8, 1, 2, 3, 4, 30, 32, 33, 127, 128, 129, 252, 253, 254, 255,
        ];
        let mut next_byte = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            palette[(seed >> 24) as usize % palette.len()]
        };

        for n in [0usize, 1, 15, 31, 32, 33, 63, 64, 65, 199] {
            let line: Vec<u8> = (0..n + 3).map(|_| next_byte()).collect();
            let mut want = vec![7u8; n];
            vertical_votes_row_scalar(&line, &mut want);
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") {
                let mut got = vec![7u8; n];
                // SAFETY: runtime-checked AVX2 support above; `line.len() == n + 3`.
                unsafe { vertical_votes_row_avx2(&line, &mut got) };
                assert_eq!(got, want, "vertical_votes_row_avx2 n={n}");
            }
        }

        let row: Vec<u8> = (0..33).map(|_| next_byte()).collect();
        let mut abv = row.clone();
        let mut blw = row.clone();
        for i in (0..33).step_by(5) {
            abv[i] = next_byte();
        }
        for i in (1..33).step_by(7) {
            blw[i] = next_byte();
        }
        let mut want_mask = 0u32;
        for i in 0..32 {
            let (l, r) = (row[i], row[i + 1]);
            if l.abs_diff(r) >= 2
                && abv[i] == l
                && abv[i + 1] == r
                && blw[i] == l
                && blw[i + 1] == r
            {
                want_mask |= 1u32 << i;
            }
        }
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support; all slices have length 33 so +0 and +1 have 32 bytes.
            let got_mask = unsafe {
                sides_block_mask_avx2(
                    row.as_ptr(),
                    row.as_ptr().add(1),
                    abv.as_ptr(),
                    abv.as_ptr().add(1),
                    blw.as_ptr(),
                    blw.as_ptr().add(1),
                )
            };
            assert_eq!(got_mask, want_mask, "sides_block_mask_avx2");
        }
    }
}
