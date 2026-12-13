//! Whole bands of controls in the worker's window snapshot.

use snip_geometry::{Rect, Zone, ZoneKind};

/// Join a title or tab strip to the wide command row just below it. Work on
/// the worker's clipped snapshot only. A page already delivered has priority
/// over anything the later browser snapshot reports.
pub(super) fn top(window: Rect, zones: &mut Vec<Zone>, scale: u32, page: Option<i32>) {
    let px = |dip: u32| (dip * scale).div_ceil(100);
    let seam = px(4);
    let row = |r: Rect| (px(20)..=px(64)).contains(&r.height());
    let wide = |r: Rect| r.width() >= window.width() - window.width() / 8;
    let command = |z: &Zone| matches!(z.control, 50_010 | 50_021) && row(z.rect) && wide(z.rect);
    let Some(bar) = zones
        .iter()
        .filter(|z| command(z) && (px(20)..=px(64)).contains(&z.rect.top.abs_diff(window.top)))
        .min_by_key(|z| z.rect.top)
        .copied()
    else {
        return;
    };
    let Some(title) = zones
        .iter()
        .filter(|z| {
            (z.control == 50_019
                || (matches!(z.control, 50_018 | 50_037) && z.rect.width() >= window.width() / 2))
                && z.rect.top.abs_diff(window.top) <= seam
                && z.rect.bottom.abs_diff(bar.rect.top) <= seam
        })
        .max_by_key(|z| (z.control == 50_018, z.rect.width()))
        .copied()
    else {
        return;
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
        if same_row(r, strip) {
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
            kind: ZoneKind::Part,
        }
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
