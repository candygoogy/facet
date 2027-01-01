use super::*;
use proptest::prelude::*;

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

fn covered_by(parts: &[Rect], p: Point) -> bool {
    parts.iter().any(|r| r.contains(p))
}

fn pt(x: i32, y: i32) -> Point {
    Point { x, y }
}

#[test]
fn partial_line_repaint_keeps_joins_and_dash_offsets() {
    let mut line: Vec<_> = (0..20).map(|i| pt(i * 10, 100)).collect();
    let mut end = line[..10].to_vec();
    end.push(pt(95, 60));
    line.extend((0..20).rev().map(|i| pt(i * 10, 160)));
    line.push(pt(5, 40));
    for (case, points, area, expected) in [
        (
            "new end",
            &end[..],
            rect(90, 55, 100, 70),
            vec![(8..11, 80.0)],
        ),
        (
            "return",
            &line,
            rect(0, 40, 12, 110),
            vec![(0..4, 0.0), (38..41, 430.0)],
        ),
        ("distant", &line, rect(500, 500, 510, 510), vec![]),
        ("point", &line[..1], rect(0, 0, 1000, 1000), vec![]),
    ] {
        assert_eq!(drawing_runs(points, area, 3.0), expected, "{case}");
    }
}

fn any_rect() -> impl Strategy<Value = Rect> {
    (0..400i32, 0..400i32, 1..200i32, 1..200i32).prop_map(|(x, y, w, h)| rect(x, y, x + w, y + h))
}

#[test]
fn a_label_in_the_corner_does_not_join_the_edge_bands() {
    // A selection from (300, 40) to (3500, 1950) whose top edge moved down by 3: the
    // bands along its edges, and the size label inside its top-left corner, touching
    // the top and left bands.
    let mut parts = Vec::new();
    rect_change(
        rect(300, 40, 3500, 1950),
        rect(300, 43, 3500, 1950),
        14,
        &mut parts,
    );
    parts.extend([rect(296, 48, 447, 92), rect(296, 51, 447, 95)]);
    let merged = merge(parts);
    let covered: u64 = merged.iter().map(area).sum();
    assert!(covered < 3200 * 1910 / 10, "{merged:?}");
    // The two labels, nearly the same, become one.
    assert_eq!(merged.len(), 5, "{merged:?}");
}

/// The pixels of `monitor` the bands cover, each at most once.
fn band_cover(bands: &[Rect; 4], monitor: Rect) -> Vec<Vec<u8>> {
    let (w, h) = (monitor.width() as usize, monitor.height() as usize);
    let mut cover = vec![vec![0u8; w]; h];
    for b in bands {
        assert!(b.is_empty() || b.intersect(&monitor) == Some(*b), "{b:?}");
        for y in b.top..b.bottom {
            for x in b.left..b.right {
                cover[(y - monitor.top) as usize][(x - monitor.left) as usize] += 1;
            }
        }
    }
    cover
}

#[test]
fn the_bands_cover_the_monitor_outside_the_hole_exactly() {
    // Monitors at the origin and away from it (left of and above the primary).
    for monitor in [
        rect(0, 0, 64, 48),
        rect(-64, -20, 0, 28),
        rect(1920, 300, 1984, 348),
    ] {
        let (l, t, r, b) = (monitor.left, monitor.top, monitor.right, monitor.bottom);
        let holes = [
            // Inside, touching each edge, at a corner, over all of it and past it.
            rect(l + 10, t + 5, l + 30, t + 20),
            rect(l, t + 5, l + 30, t + 20),
            rect(l + 10, t, l + 30, t + 20),
            rect(l + 10, t + 5, r, t + 20),
            rect(l + 10, t + 5, l + 30, b),
            rect(l, t, l + 1, t + 1),
            rect(r - 1, b - 1, r, b),
            monitor,
            rect(l - 100, t - 100, r + 100, b + 100),
            rect(l - 5, t + 3, l + 7, b + 9),
        ];
        for hole in holes {
            let bands = monitor.bands_around(Some(hole));
            let cover = band_cover(&bands, monitor);
            for y in t..b {
                for x in l..r {
                    let n = cover[(y - t) as usize][(x - l) as usize];
                    let inside = hole.contains(Point { x, y });
                    assert_eq!(
                        n,
                        u8::from(!inside),
                        "({x}, {y}) for {hole:?} on {monitor:?}"
                    );
                }
            }
        }
        // No hole, or one on another monitor: the first band is the whole monitor.
        let other = rect(r + 10, t, r + 50, b);
        for hole in [None, Some(other), Some(rect(l, t, l, b))] {
            let bands = monitor.bands_around(hole);
            assert_eq!(bands[0], monitor);
            assert!(bands[1..].iter().all(Rect::is_empty), "{bands:?}");
        }
    }
}

#[test]
fn zone_landing_dirties_bar_only_where_acrylic_panel_actually_changes() {
    let monitor = Monitor {
        id: MonitorId(1),
        bounds: rect(0, 0, 1920, 1080),
        scale_percent: 150,
        hdr: false,
    };
    let layout = Layout::new(vec![monitor.clone()]).unwrap();
    let bar = crate::controls::capture_bar(&monitor, Mode::Rectangle, true, true, false, true);
    let backdrop = Backdrop::new(0.48);
    let fp = |zone| {
        let mut selection = Selection::new(Mode::Rectangle, layout.clone(), Vec::new(), 8);
        selection.set_zone(Some(zone));
        let view = OverlayView {
            selection: &selection,
            bar: &bar,
            strip: None,
            focus: None,
            monitor: monitor.bounds,
            dim: 0.48,
            size_label: None,
            dark: true,
            accent: [0xd4, 0x78, 0x00, 0xff],
            motion: &Motion::SETTLED,
            backdrop: &backdrop,
            transparency: true,
            exiting: false,
            markup: MarkupView::default(),
        };
        footprint(&view)
    };

    let far_below = rect(200, 400, 900, 700);
    let crossing = rect(
        bar.rect.left - 40,
        bar.rect.top + 10,
        bar.rect.right + 40,
        600,
    );
    let expected_slice = crossing.intersect(&bar.rect).unwrap();
    assert_eq!(
        changed_parts(Some(&fp(far_below)), &fp(crossing)),
        Changed::Parts(vec![expected_slice]),
        "zone crossing bar acrylic must dirty only the intersected acrylic slice"
    );
}

#[test]
fn a_ring_is_the_pixels_near_an_edge() {
    let r = rect(100, 100, 300, 200);
    let bands = ring_bands(r, 10, 10);
    assert_eq!(bands.iter().filter(|r| !r.is_empty()).count(), 4);
    let covered = |x, y| bands.iter().any(|b| b.contains(Point { x, y }));
    for (x, y) in [
        (90, 90),
        (309, 209),
        (200, 95),
        (105, 150),
        (295, 150),
        (200, 205),
    ] {
        assert!(covered(x, y), "({x}, {y})");
    }
    for (x, y) in [(200, 150), (89, 150), (200, 211), (111, 111)] {
        assert!(!covered(x, y), "({x}, {y})");
    }
    // Too small for an inside: all of it, grown.
    let small = ring_bands(rect(0, 0, 15, 15), 8, 8);
    assert!(
        small
            .into_iter()
            .filter(|r| !r.is_empty())
            .eq([rect(-8, -8, 23, 23)])
    );
}

fn stroke(points: &[Point], closed: bool) -> Stroke {
    Stroke::new(points, bounds(points).unwrap(), closed)
}

fn line(n: i32) -> Vec<Point> {
    (0..n)
        .map(|i| Point {
            x: i * 10,
            y: i % 7,
        })
        .collect()
}

#[test]
fn a_shape_being_drawn_changes_at_its_new_end_only() {
    let (a, b) = (line(100), line(103));
    let grown = stroke(&b, false);
    let new = grew(&stroke(&a, false), &grown).unwrap();
    // Its last segment before, and the points added.
    assert_eq!(new, &b[98..]);
    // Selected, or another shape: not grown.
    assert!(grew(&stroke(&a, false), &stroke(&b, true)).is_none());
    let other: Vec<Point> = b.iter().map(|p| Point { y: p.y + 1, ..*p }).collect();
    assert!(grew(&stroke(&a, false), &stroke(&other, false)).is_none());
    // More added than the footprint keeps: the whole shape counts as changed.
    let far = line(100 + TAIL as i32);
    assert!(grew(&stroke(&a, false), &stroke(&far, false)).is_none());
    let mut parts = Vec::new();
    mark_parts_bands(
        &Mark::Points(stroke(&a, false)),
        &Mark::Points(stroke(&far, false)),
        2,
        2,
        &[None, None, None],
        &mut parts,
    );
    assert!(parts.iter().any(|r| r.contains(Point { x: 0, y: 0 })));
}

proptest! {
    #[test]
    fn merged_parts_cover_every_part(
        parts in prop::collection::vec(any_rect(), 0..14)
    ) {
        let merged = merge(parts.clone());
        prop_assert!(merged.len() <= MAX_PARTS);
        for p in &parts {
            prop_assert!(
                merged.iter().any(|m| m.union(p) == *m),
                "{p:?} not inside one of {merged:?}"
            );
        }
    }

    #[test]
    fn a_selection_change_covers_every_pixel_of_the_marks_that_can_change(
        a in any_rect(),
        b in any_rect(),
        bar in any_rect(),
        reach in 1..12i32,
        x in -20..620i32,
        y in -20..620i32,
    ) {
        let mut parts = Vec::new();
        mark_parts_bands(&Mark::Rect(a), &Mark::Rect(b), reach, reach, &[Some(bar), None, None], &mut parts);
        let p = Point { x, y };
        // On the marks layer, a rectangular selection's outline, shadow and handles live
        // in the compositor's selection line, so only pixels under the bar where the hole
        // changed (acrylic dimmed vs undimmed) change on `marks`.
        let under_bar = bar.contains(p) && a.contains(p) != b.contains(p);
        if under_bar {
            prop_assert!(covered_by(&parts, p), "{p:?} for {a:?} -> {b:?}, parts {parts:?}");
        }
        if !bar.contains(p) {
            prop_assert!(!covered_by(&parts, p), "{p:?} for {a:?} -> {b:?}, parts {parts:?}");
        }
    }

    #[test]
    fn a_rectangle_change_covers_every_pixel_that_can_change(
        a in any_rect(),
        b in any_rect(),
        reach in 1..12i32,
        x in -20..620i32,
        y in -20..620i32,
    ) {
        let mut parts = Vec::new();
        rect_change(a, b, reach, &mut parts);
        let p = Point { x, y };
        // A pixel changes when it is inside one and not the other (the dim), or within
        // `reach` of either's edge (the marks).
        let near_edge = |r: Rect| grow_px(r, reach).contains(p) && !grow_px(r, -reach).contains(p);
        let may_change = a.contains(p) != b.contains(p) || near_edge(a) || near_edge(b);
        if may_change {
            prop_assert!(covered_by(&parts, p), "{p:?} for {a:?} -> {b:?}, parts {parts:?}");
        }
    }
}
