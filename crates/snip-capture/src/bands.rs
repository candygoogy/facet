//! Whole bands of controls in the worker's window snapshot.

use snip_geometry::{Rect, Zone, ZoneKind};

/// Join a title or tab strip to the wide command row just below it. Work on
/// the worker's clipped snapshot only. A page already delivered has priority
/// over anything the later browser snapshot reports.
///
/// A classic window's own bars count as Windows gives them: the title bar starts a sizing
/// frame below the window's top edge (8 px at 100 %, 11 px at 150 %), and the menu bar is
/// one pixel under 20 DIP tall (`SM_CYMENU` less its bottom line).
pub(super) fn top(window: Rect, zones: &mut Vec<Zone>, scale: u32, page: Option<i32>) {
    let px = |dip: u32| (dip * scale).div_ceil(100);
    let (seam, lead) = (px(4), px(12));
    let row = |r: Rect| (px(20)..=px(64)).contains(&r.height());
    let wide = |r: Rect| r.width() >= window.width() - window.width() / 8;
    let command = |z: &Zone| {
        matches!(z.control, 50_010 | 50_021)
            && (px(16)..=px(64)).contains(&z.rect.height())
            && wide(z.rect)
    };
    let Some(bar) = zones
        .iter()
        .filter(|z| command(z) && (px(20)..=px(64)).contains(&z.rect.top.abs_diff(window.top)))
        .min_by_key(|z| z.rect.top)
        .copied()
    else {
        return title_row(window, zones, scale, page);
    };
    let Some(title) = zones
        .iter()
        .filter(|z| {
            (z.control == 50_019
                || (matches!(z.control, 50_018 | 50_037) && z.rect.width() >= window.width() / 2))
                && z.rect.top.abs_diff(window.top) <= lead
                && z.rect.bottom.abs_diff(bar.rect.top) <= seam
        })
        .max_by_key(|z| (z.control == 50_018, z.rect.width()))
        .copied()
    else {
        return title_row(window, zones, scale, page);
    };
    let document = page.or_else(|| {
        zones
            .iter()
            .filter(|z| z.control == 50_030)
            .map(|z| z.rect.top)
            .min()
    });
    let limit = document.unwrap_or(window.bottom);
    if bar.rect.bottom > limit {
        return;
    }
    let strip = Rect {
        bottom: bar.rect.top,
        ..window
    };
    let tools = Rect {
        top: strip.bottom,
        bottom: bar.rect.bottom,
        ..window
    };
    // A third row may be a favourites bar. Require a real wide toolbar or
    // controls in a single row of space above the document. Never fill an
    // arbitrary gap from a toolbar to the rest of the window.
    let gap = Rect {
        top: tools.bottom,
        bottom: limit,
        ..window
    };
    // At a flush page edge even the shortest row (20 DIP) would extend
    // past the limit, since it can overlap the toolbar by only 4 DIP.
    let extra = if gap.is_empty() {
        None
    } else {
        zones
            .iter()
            .find(|z| {
                command(z) && z.rect.top.abs_diff(tools.bottom) <= seam && z.rect.bottom <= limit
            })
            .map(|z| z.rect.bottom)
            .or_else(|| {
                (document.is_some()
                    && title.control != 50_037
                    && row(gap)
                    && zones.iter().any(|z| {
                        matches!(z.control, 50_000 | 50_005 | 50_011)
                            && z.rect.intersect(&gap) == Some(z.rect)
                    }))
                .then_some(limit)
            })
    };
    let band = Rect {
        bottom: extra.unwrap_or(tools.bottom),
        ..window
    };
    let same_row = |r: Rect, other: Rect| {
        r.top.abs_diff(other.top) <= seam && r.bottom.abs_diff(other.bottom) <= seam
    };
    let third = extra.map(|bottom| Rect {
        top: tools.bottom,
        bottom,
        ..window
    });
    zones.retain_mut(|z| {
        let r = z.rect;
        if r.top >= band.bottom {
            return true;
        }
        // Replace the partial rows and enclosing layout panes. Edge's blank
        // drag surface is itself a pane spanning the rest of the tab strip.
        let is_row = same_row(r, tools) || third.is_some_and(|t| same_row(r, t));
        if command(z) && is_row {
            return false;
        }
        if matches!(z.control, 0 | 50_033 | 50_026 | 50_040)
            && r.left.abs_diff(window.left) <= seam
            && r.right.abs_diff(window.right) <= seam
            && (is_row
                || same_row(r, band)
                || same_row(r, strip)
                || third.is_some_and(|t| {
                    same_row(r, strip.union(&tools)) || same_row(r, tools.union(&t))
                }))
        {
            return false;
        }
        // The strip's own pieces may start a sizing frame below its top edge.
        if r.top.abs_diff(strip.top) <= lead && r.bottom.abs_diff(strip.bottom) <= seam {
            if matches!(z.control, 50_018 | 50_037)
                || (z.control == 50_033 && r.right == title.rect.right && r.left > title.rect.left)
            {
                return false;
            }
            // Even a one-pixel overlap would leave the tab or caption
            // outside the strip in the containment tree.
            z.rect.bottom = r.bottom.min(strip.bottom);
        }
        true
    });
    let mut add = |rect, control| {
        zones.push(Zone {
            rect,
            control,
            kind: ZoneKind::Part,
            depth: 1,
            raw_depth: 0,
        })
    };
    add(band, 50_040);
    add(
        strip,
        if title.control == 50_037 {
            50_037
        } else {
            50_018
        },
    );
    add(tools, bar.control);
    if let Some(row) = third {
        add(row, 50_021);
    }
}

/// A title row in pieces becomes one strip across the window. With tabs in the title bar
/// and no command row under it (Windows Terminal), the tab strip ends where an empty drag
/// pane begins, and nothing spans the row. Only when a tab strip or title bar at the
/// window's top and the zones that end at its bottom edge fill the row between them: a
/// tab strip beside content of another height is left alone. The partial bar and empty
/// panes of the row go, what they held stays.
///
/// A classic window's title bar spans the row but leaves out the sizing frame above it
/// and a pixel at each side: it grows to the window's edges, where its buttons already
/// are.
fn title_row(window: Rect, zones: &mut Vec<Zone>, scale: u32, page: Option<i32>) {
    let px = |dip: u32| (dip * scale).div_ceil(100);
    // A resize border may sit between the window's top edge and its title's pieces.
    let (seam, lead) = (px(4), px(12));
    let wide = |r: Rect| r.width() >= window.width() - window.width() / 8;
    let in_row = |r: Rect, bottom: i32| {
        r.top >= window.top
            && r.top.abs_diff(window.top) <= lead
            && r.bottom.abs_diff(bottom) <= seam
    };
    let Some(title) = zones
        .iter()
        .filter(|z| {
            matches!(z.control, 50_018 | 50_037)
                && (px(20)..=px(64)).contains(&z.rect.bottom.abs_diff(window.top))
                && in_row(z.rect, z.rect.bottom)
        })
        .max_by_key(|z| z.rect.width())
        .copied()
    else {
        return;
    };
    let bottom = title.rect.bottom;
    let strip = Rect { bottom, ..window };
    let limit = page.or_else(|| {
        zones
            .iter()
            .filter(|z| z.control == 50_030)
            .map(|z| z.rect.top)
            .min()
    });
    // A row inside a document is the page's.
    if limit.is_some_and(|limit| bottom > limit) {
        return;
    }
    if wide(title.rect) {
        if title.control == 50_037 {
            for z in zones.iter_mut().filter(|z| **z == title) {
                z.rect = strip;
            }
        }
        return;
    }
    // A row some other zone already spans is whole.
    if zones.iter().any(|z| in_row(z.rect, bottom) && wide(z.rect)) {
        return;
    }
    // How much of the window's width the row's pieces cover, left to right.
    let mut pieces: Vec<(i32, i32)> = zones
        .iter()
        .filter(|z| in_row(z.rect, bottom))
        .map(|z| (z.rect.left, z.rect.right))
        .collect();
    pieces.sort_unstable();
    let (mut covered, mut reach) = (0u32, window.left);
    for (left, right) in pieces {
        if right > reach {
            covered += right.abs_diff(left.max(reach));
            reach = right;
        }
    }
    if covered < window.width() - window.width() / 8 {
        return;
    }
    // Panes of the row that hold nothing: the drag surface beside the tabs.
    let empty: Vec<Rect> = zones
        .iter()
        .filter(|z| matches!(z.control, 0 | 50_033) && in_row(z.rect, bottom))
        .map(|z| z.rect)
        .filter(|r| {
            !zones
                .iter()
                .any(|inner| inner.rect != *r && inner.rect.intersect(r) == Some(inner.rect))
        })
        .collect();
    // A real control can exactly fill its host pane: keep it. A bare group
    // there holds nothing either, so it goes with the host.
    zones.retain(|z| match z.control {
        50_018 | 50_037 => !in_row(z.rect, bottom),
        0 | 50_026 | 50_033 => !empty.contains(&z.rect),
        _ => true,
    });
    zones.push(Zone {
        rect: strip,
        control: title.control,
        kind: ZoneKind::Part,
        depth: 1,
        raw_depth: 0,
    });
}

/// The shell still exposes a native pane over just some of the pinned apps,
/// sometimes ending one pixel inside a button. Prefer the XAML group spanning
/// the actual row. The notification area and individual buttons stay intact.
pub(super) fn taskbar(window: Rect, zones: &mut Vec<Zone>) {
    let full_height = |r: Rect| r.top == window.top && r.bottom == window.bottom;
    let Some(group) = zones
        .iter()
        .filter(|z| z.control == 50_026 && full_height(z.rect) && z.rect != window)
        .map(|z| z.rect)
        .max_by_key(Rect::width)
    else {
        return;
    };
    zones.retain(|z| {
        !(matches!(z.control, 0 | 50_033)
            && full_height(z.rect)
            && z.rect.intersect(&group) == Some(z.rect))
    });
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

    fn part(control: u16, rect: Rect) -> Zone {
        Zone {
            rect,
            control,
            depth: 1,
            raw_depth: 0,
            kind: ZoneKind::Part,
        }
    }

    /// The control type and rectangle of each level of `chain`.
    fn levels(chain: &[Zone]) -> Vec<(u16, Rect)> {
        chain.iter().map(|z| (z.control, z.rect)).collect()
    }

    #[test]
    fn edge_tab_strip_includes_the_caption_and_drops_the_empty_drag_pane() {
        // Restored Edge at 150%. The tabs overlap the toolbar by two pixels.
        let w = rect(129, 120, 2031, 1641);
        let mut zones = vec![
            part(50_033, rect(1823, 122, 2030, 181)),
            part(50_000, rect(1961, 122, 2030, 181)),
            part(50_033, rect(131, 120, 2030, 240)),
            part(50_021, rect(131, 180, 2030, 240)),
            part(50_000, rect(137, 186, 185, 234)),
            part(50_030, rect(137, 240, 2024, 1634)),
            part(50_018, rect(134, 120, 1823, 182)),
            part(50_019, rect(179, 120, 563, 182)),
            part(50_033, rect(605, 120, 1823, 182)),
        ];
        top(w, &mut zones, 150, None);
        let tree = ZoneTree::at_scale(w, zones, ZoneScale::new(150));
        let blank = tree.chain(Point { x: 1000, y: 145 });
        assert_eq!(
            blank.iter().map(|z| z.rect).collect::<Vec<_>>(),
            [w, rect(129, 120, 2031, 240), rect(129, 120, 2031, 180)]
        );
        for (x, expected) in [(300, 50_019), (2000, 50_000)] {
            let chain = tree.chain(Point { x, y: 145 });
            assert_eq!(chain[2], blank[2]);
            assert_eq!(chain.last().unwrap().control, expected);
        }
        let back = tree.chain(Point { x: 150, y: 205 });
        assert_eq!(back[1], blank[1]);
        assert_eq!(back[2].rect, rect(129, 180, 2031, 240));
        assert_eq!(back[3].control, 50_000);
    }

    #[test]
    fn title_and_toolbar_make_one_band_without_eating_the_sidebar_or_status_bar() {
        let w = rect(-1200, 0, 0, 800);
        let sidebar = part(50_033, rect(-1200, 88, -940, 774));
        let status = part(50_017, rect(-1200, 774, 0, 800));
        let mut zones = vec![
            part(50_037, rect(-1200, 0, 0, 40)),
            part(50_021, rect(-1200, 40, 0, 88)),
            sidebar,
            status,
        ];
        top(w, &mut zones, 100, None);
        let tree = ZoneTree::new(w, zones);
        for y in [20, 60] {
            assert_eq!(
                tree.chain(Point { x: -600, y })[1].rect,
                rect(-1200, 0, 0, 88)
            );
        }
        assert_eq!(
            tree.chain(Point { x: -1100, y: 200 }),
            [tree.window(), sidebar]
        );
        assert_eq!(
            tree.chain(Point { x: -1100, y: 790 }),
            [tree.window(), status]
        );
    }

    #[test]
    fn a_wide_address_group_survives_inside_a_maximized_toolbar() {
        let w = rect(0, 0, 3840, 2088);
        let address = part(50_026, rect(116, 66, 3670, 114));
        let mut zones = vec![
            part(50_018, rect(4, 0, 3630, 62)),
            part(50_021, rect(0, 60, 3840, 120)),
            address,
        ];
        top(w, &mut zones, 150, None);
        let tree = ZoneTree::at_scale(w, zones, ZoneScale::new(150));
        assert_eq!(
            tree.chain(Point { x: 170, y: 90 }).last().unwrap().rect,
            address.rect
        );
    }

    #[test]
    fn a_documents_own_tab_and_toolbar_are_left_alone() {
        let w = rect(0, 0, 800, 600);
        let mut zones = vec![
            part(50_030, w),
            part(50_018, rect(0, 0, 700, 40)),
            part(50_021, rect(0, 40, 800, 80)),
        ];
        let before = zones.clone();
        top(w, &mut zones, 100, None);
        assert_eq!(zones, before);
    }

    #[test]
    fn a_title_row_in_pieces_becomes_one_strip_across_the_window() {
        // Windows Terminal at 150 %, as recorded on 2026-12-12: the tab control ends
        // where the drag pane begins, and nothing spans the title row.
        let w = rect(1674, 316, 3392, 1254);
        let child = |r| Zone {
            kind: ZoneKind::Child,
            ..part(0, r)
        };
        let body = part(50_025, rect(1675, 377, 3391, 1253));
        let mut zones = vec![
            child(rect(1675, 317, 3391, 1253)),
            child(rect(2155, 317, 3391, 377)),
            part(50_033, rect(2155, 317, 3391, 377)),
            part(50_033, rect(1675, 317, 3391, 1253)),
            part(50_018, rect(1675, 329, 2155, 377)),
            part(50_008, rect(1679, 329, 2059, 377)),
            part(50_019, rect(1683, 329, 2055, 377)),
            part(50_031, rect(2059, 335, 2155, 371)),
            body,
        ];
        top(w, &mut zones, 150, None);
        let tree = ZoneTree::at_scale(w, zones, ZoneScale::new(150));
        let strip = part(50_018, rect(1674, 316, 3392, 377));
        // The empty title area, a tab and the new-tab button share the whole row.
        assert_eq!(
            tree.chain(Point { x: 2600, y: 345 }),
            [tree.window(), strip]
        );
        for (x, control) in [(1800, 50_019), (2100, 50_031)] {
            let chain = tree.chain(Point { x, y: 345 });
            assert_eq!(chain[1].rect, strip.rect);
            assert_eq!(chain.last().unwrap().control, control);
        }
        assert_eq!(tree.chain(Point { x: 2600, y: 600 }), [tree.window(), body]);
    }

    #[test]
    fn a_title_row_keeps_a_button_that_fills_its_native_pane() {
        let w = rect(0, 0, 1200, 800);
        let button = part(50_000, rect(1152, 0, 1200, 40));
        let mut zones = vec![
            part(50_018, rect(0, 0, 600, 40)),
            part(50_033, rect(600, 0, 1152, 40)),
            Zone {
                kind: ZoneKind::Child,
                ..part(0, button.rect)
            },
            button,
        ];
        top(w, &mut zones, 100, None);
        let tree = ZoneTree::new(w, zones);
        let strip = (50_018, rect(0, 0, 1200, 40));
        assert_eq!(
            levels(&tree.chain(Point { x: 1180, y: 20 })),
            [(0, w), strip, (button.control, button.rect)]
        );
        assert_eq!(
            levels(&tree.chain(Point { x: 850, y: 20 })),
            [(0, w), strip]
        );
    }

    #[test]
    fn a_title_row_drops_a_bare_group_that_fills_an_empty_native_pane() {
        // A wrapper with nothing inside is the same drag surface as its host.
        let w = rect(0, 0, 1200, 800);
        let host = rect(600, 0, 1200, 40);
        let mut zones = vec![
            part(50_018, rect(0, 0, 600, 40)),
            Zone {
                kind: ZoneKind::Child,
                ..part(0, host)
            },
            part(50_026, host),
        ];
        top(w, &mut zones, 100, None);
        let tree = ZoneTree::new(w, zones);
        let strip = (50_018, rect(0, 0, 1200, 40));
        assert_eq!(
            levels(&tree.chain(Point { x: 850, y: 20 })),
            [(0, w), strip]
        );
    }

    #[test]
    fn a_classic_title_bar_and_menu_bar_make_one_band_from_the_windows_edges() {
        // A classic window as Windows' own proxies give it: the title bar starts a
        // sizing frame below the window's top (8 px at 100 %, 11 px at 150 %) and one
        // pixel inside its sides, `SM_CYCAPTION` tall; the menu bar under it is
        // `SM_CYMENU` less its bottom line. The client area's parts come first.
        for (scale, frame, caption, menu) in [(100, 8, 23, 19), (150, 11, 34, 29)] {
            let w = rect(100, 100, 1300, 1000);
            let title = rect(101, 100 + frame, 1299, 100 + frame + caption);
            let bar = rect(101, title.bottom, 1299, title.bottom + menu);
            let close = part(50_000, rect(1230, 101, 1299, title.bottom));
            let file = part(50_011, rect(101, bar.top, 160, bar.bottom));
            let document = part(50_030, rect(101, bar.bottom, 1299, 970));
            let status = part(50_017, rect(101, 970, 1299, 999));
            let mut zones = vec![
                document,
                status,
                part(50_037, title),
                close,
                part(50_010, bar),
                file,
            ];
            top(w, &mut zones, scale as u32, None);
            let rules = ZoneScale::new(scale as u32);
            let tree = ZoneTree::at_scale(w, zones, rules);
            let window = (0, w);
            let band = (50_040, rect(100, 100, 1300, bar.bottom));
            let strip = (50_037, rect(100, 100, 1300, title.bottom));
            let tools = (50_010, rect(100, title.bottom, 1300, bar.bottom));
            let at = |x, y| levels(&tree.chain(Point { x, y }));
            let own = |z: Zone| (z.control, z.rect);
            // The sizing frame above the caption and the caption itself are one row.
            for y in [102, title.top + 5] {
                assert_eq!(at(600, y), [window, band, strip], "{scale}");
            }
            assert_eq!(at(1260, 110), [window, band, strip, own(close)]);
            assert_eq!(at(120, bar.top + 5), [window, band, tools, own(file)]);
            assert_eq!(at(600, 500), [window, own(document)]);
            assert_eq!(at(600, 980), [window, own(status)]);
            // Resting on either row lights the band; each row is one step down.
            for y in [title.top + 5, bar.top + 5] {
                let mut chain = tree.chain(Point { x: 600, y });
                let pick = snip_geometry::ZoneLevel::default().build(&mut chain, rules);
                assert_eq!(pick.map(|z| z.rect), Some(band.1), "{scale}");
            }
        }
    }

    #[test]
    fn a_classic_title_bar_alone_reaches_the_windows_edges() {
        // A console or a dialog: no menu bar. The proxy's title bar leaves out the
        // sizing frame above it, where the caption buttons already are.
        let w = rect(100, 100, 900, 700);
        let close = part(50_000, rect(853, 101, 899, 131));
        let client = part(50_033, rect(101, 131, 899, 699));
        let mut zones = vec![client, part(50_037, rect(101, 108, 899, 131)), close];
        top(w, &mut zones, 100, None);
        let tree = ZoneTree::new(w, zones);
        let strip = (50_037, rect(100, 100, 900, 131));
        let at = |x, y| levels(&tree.chain(Point { x, y }));
        for y in [103, 120] {
            assert_eq!(at(500, y), [(0, w), strip]);
        }
        assert_eq!(at(870, 104), [(0, w), strip, (50_000, close.rect)]);
        assert_eq!(at(500, 400), [(0, w), (50_033, client.rect)]);
    }

    #[test]
    fn a_tab_strip_beside_content_of_its_height_is_left_alone() {
        // A narrow tab strip over a sidebar, with a tall pane beside it: no title row.
        let w = rect(0, 0, 1200, 800);
        let mut zones = vec![
            part(50_018, rect(0, 0, 300, 40)),
            part(50_033, rect(300, 0, 1200, 800)),
            part(50_033, rect(0, 40, 300, 800)),
        ];
        let before = zones.clone();
        top(w, &mut zones, 100, None);
        assert_eq!(zones, before);
        // Pieces that leave most of the row open make no strip either.
        let mut zones = vec![
            part(50_018, rect(0, 0, 300, 40)),
            part(50_033, rect(1000, 0, 1200, 40)),
        ];
        let before = zones.clone();
        top(w, &mut zones, 100, None);
        assert_eq!(zones, before);
    }

    #[test]
    fn taskbar_buttons_share_the_whole_group_even_across_a_short_native_pane() {
        let row = |left, right| rect(left, 2088, right, 2160);
        let w = row(0, 3840);
        let group = part(50_026, row(1534, 2307));
        let tray = part(50_033, row(3489, 3840));
        let partial = part(50_033, row(1601, 2108));
        let mut zones = vec![
            Zone {
                kind: ZoneKind::Child,
                control: 0,
                ..partial
            },
            group,
            part(50_000, row(1534, 1602)),
            part(50_000, row(1845, 1911)),
            part(50_000, row(2043, 2109)),
            part(50_000, row(3489, 3537)),
            tray,
            partial,
        ];
        taskbar(w, &mut zones);
        let tree = ZoneTree::at_scale(w, zones, ZoneScale::new(150));
        for x in [1550, 1870, 2107, 2108, 3500] {
            let chain = tree.chain(Point { x, y: 2120 });
            assert_eq!(chain[1], if x < 3489 { group } else { tray });
            assert_eq!(chain.len(), 3);
            assert_eq!(chain[2].control, 50_000);
        }
        assert_eq!(tree.chain(Point { x: 900, y: 2120 }), [tree.window()]);
    }
}
