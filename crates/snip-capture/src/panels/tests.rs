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
        let mut hash = (x as u32).wrapping_mul(0x9e37_79b9) ^ (y as u32).wrapping_mul(0x85eb_ca6b);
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
            } else if ring.contains(Point { x, y }) && !inset(ring, 3).contains(Point { x, y }) {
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

#[test]
fn a_lightbox_behind_start_or_search_is_not_a_shell_card() {
    let screen = rect(0, 0, 1600, 1000);
    let work = rect(0, 0, 1600, 960);
    for (scale, pad, rim, top) in [(100, 12, 4, 90), (150, 18, 15, 72)] {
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

#[test]
fn a_stripe_beside_or_above_a_card_does_not_extend_its_sides() {
    let screen = rect(0, 0, 800, 700);
    let window = rect(100, 100, 577, 600);
    for (top, radius, fill, beside) in [(160, 12, 235, true), (140, 8, 50, false)] {
        let card = rect(119, top, 559, 581);
        let grid = image(screen, |x, y| {
            if rounded(card, radius, x, y) {
                fill
            } else if beside {
                if x < card.left && y >= card.top - 50 {
                    40
                } else {
                    120
                }
            } else if (card.top - 14..card.top - 11).contains(&y) {
                if x < card.right { 52 } else { 183 }
            } else {
                169
            }
        });
        assert_eq!(band_cards(&grid, screen, window, 150), [card], "top={top}");
    }
}

#[test]
fn faint_top_strokes_and_bottom_bars_preserve_the_whole_start_card() {
    let screen = rect(0, 0, 1600, 1000);
    let window = rect(0, 0, 1600, 960);
    let card = rect(400, 300, 1200, 942);
    let bar = card.bottom - 100;
    for sides_only in [true, false] {
        let grid = image(screen, |x, y| {
            if !rounded(card, 30, x, y) {
                if !sides_only {
                    0
                } else if (card.top..card.bottom).contains(&y) {
                    200
                } else {
                    120
                }
            } else if !rounded(inset(card, 2), 28, x, y) {
                if sides_only { 120 } else { 47 }
            } else if sides_only {
                232
            } else if (bar..bar + 2).contains(&y) {
                203
            } else if y >= bar {
                217
            } else {
                227
            }
        });
        assert_eq!(
            band_cards(&grid, screen, window, 150),
            [card],
            "sides only={sides_only}"
        );
    }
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

#[test]
fn text_above_either_side_does_not_raise_a_shell_card() {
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
    let (grid, screen, work, [main, phone]) = start_at_4k(|x, y| {
        // Ten rows of every 24, the lowest line ending nine rows above Start.
        ((112..=762).contains(&y) && (y - 753).rem_euclid(24) < 10 && (1083..1583).contains(&x))
            .then_some(220)
    });
    assert_eq!(band_cards(&grid, screen, work, 150), vec![main, phone]);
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
    assert_eq!(cards, [main, phone]);
    let (mut grid, bounds, work, cards) = headline_scene(771);
    ink(&mut grid, rect(2344, 722, 2347, 732), 28);
    for x in [2340, 2342, 2754, 2756] {
        ink(&mut grid, rect(x, 750, x + 1, 756), 28);
    }
    assert_eq!(
        band_cards(&grid, bounds, work, 150),
        cards,
        "ink on both sides"
    );
    for top in [729, 813] {
        let (grid, bounds, work, cards) = headline_scene(top);
        assert_eq!(band_cards(&grid, bounds, work, 150), cards, "top {top}");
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
            && (x == inner.left || x == inner.right - 1 || y == inner.top || y == inner.bottom - 1)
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
fn covered_pixels_neither_erase_nor_supply_a_divider() {
    let screen = rect(0, 0, 1000, 700);
    let small = rect(200, 20, 400, 130);
    let large = rect(300, 385, 400, 560);
    for (cover, covered, until, covers, expected) in [
        (small, 128, 700, &[small, small][..], 2),
        (large, 40, 385, &[large], 0),
    ] {
        let grid = image(screen, |x, y| {
            if cover.contains(Point { x, y }) {
                covered
            } else if x >= 300 && y < until {
                40
            } else {
                30
            }
        });
        assert_eq!(
            panels(&grid, screen, screen, 100, covers).len(),
            expected,
            "{cover:?}"
        );
    }
}

#[test]
fn highlights_occluders_noise_and_stripes_do_not_split_the_editor() {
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
    for (case, scale, grid) in [
        (
            "highlight",
            150,
            image(screen, |_, y| if (244..272).contains(&y) { 43 } else { 35 }),
        ),
        ("flat", 100, image(screen, |_, _| 40)),
        (
            "noise",
            100,
            image(screen, |x, y| (((x * 71) ^ (y * 109)) % 256) as u8),
        ),
        (
            "stripes",
            100,
            image(screen, |_, y| if y % 24 == 0 { 44 } else { 36 }),
        ),
    ] {
        assert!(
            panels(&grid, screen, screen, scale, &[]).is_empty(),
            "{case}"
        );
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
        if l.abs_diff(r) >= 2 && abv[i] == l && abv[i + 1] == r && blw[i] == l && blw[i + 1] == r {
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
