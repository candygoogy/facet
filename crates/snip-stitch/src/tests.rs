use super::*;

fn reading(position: usize) -> Guide {
    Guide {
        position: position as f64,
        extent: 4096.,
        parts: Vec::new(),
    }
}

#[test]
fn viewport_and_offset_units_can_differ() {
    for dpi in [1.0, 1.25, 1.5, 2.0] {
        let height = 720.0;
        let range = 3150.0 * dpi;
        let view = 100.0 * height / (height + range);
        for offset in [0.0, 300.0 * dpi, range] {
            let percent = 100.0 * offset / range;
            let Some(g) = Guide::from_percent(percent, view, height, 1.0, vec![]) else {
                unreachable!()
            };
            assert!((g.position - offset).abs() < 1e-8);
            assert!((g.extent - range).abs() < 1e-8);
        }
    }
}

/// Offers a frame, and again when the stitcher waits: the report has stood by then.
fn offer(s: &mut Stitcher, pixels: &[u8], g: Guide) -> Step {
    match s.push(pixels, Some(g.clone())) {
        Step::Wait => {
            s.stood(Stood::Long);
            s.push(pixels, Some(g))
        }
        step => step,
    }
}

fn page(w: usize, h: usize) -> Vec<u8> {
    (0..w * h)
        .flat_map(|i| (i as u32 * 37).to_le_bytes())
        .collect()
}

#[test]
fn exact_prefix_for_every_step_and_rounding_error() {
    for w in [1, 9, 65] {
        let data = page(w, 96);
        let frame = |y: usize| &data[y * w * 4..(y + 32) * w * 4];
        for step in 1..31 {
            for error in -2..=2 {
                let Some(mut s) = Stitcher::new(w, 32, 96) else {
                    unreachable!()
                };
                s.push(frame(0), Some(reading(0)));
                let reported = (step as i32 + error).max(1) as usize;
                assert_eq!(
                    s.push(frame(step), Some(reading(reported))),
                    Step::Accepted(step)
                );
                assert_eq!(s.finish().concat(), data[..(step + 32) * w * 4]);
            }
        }
    }
}

#[test]
fn lost_frames_do_not_move_the_anchor() {
    let data = page(4, 100);
    let Some(mut s) = Stitcher::new(4, 20, 45) else {
        unreachable!()
    };
    let mut offer = |actual: usize, reported: usize| {
        let frame = &data[actual * 16..(actual + 20) * 16];
        offer(&mut s, frame, reading(reported))
    };
    assert_eq!(offer(0, 0), Step::Accepted(0));
    assert_eq!(offer(9, 9), Step::Accepted(9));
    assert_eq!(offer(15, 9), Step::Lost);
    assert_eq!(
        offer(3, 3),
        Step::Accepted(3),
        "above the last view: nothing to add"
    );
    assert_eq!(offer(67, 67), Step::Lost);
    assert_eq!(offer(20, 20), Step::Accepted(20));
    assert_eq!(offer(35, 35), Step::Limit);
    assert_eq!(s.finish().concat(), data[..45 * 16]);
}

#[test]
fn flat_frames_and_malformed_inputs_give_no_picture() {
    assert!(Stitcher::new(usize::MAX, 1, 1).is_none());
    assert!(Stitcher::new(1, 0, 1).is_none());
    for x in [f64::NAN, f64::INFINITY, -1., 101.] {
        assert!(Guide::from_percent(x, 50., 100., 1., vec![]).is_none());
        assert!(Guide::from_percent(50., x, 100., 1., vec![]).is_none());
    }
    let Some(mut s) = Stitcher::new(1, 4, 8) else {
        unreachable!()
    };
    assert_eq!(s.push(&[0; 12], None), Step::Invalid);
    s.push(&[0; 16], None);
    assert_eq!(s.push(&[0; 16], None), Step::Lost);
    assert!(s.finish().is_empty());
}

#[test]
fn hostile_dimensions_and_part_coordinates_never_index_outside_a_frame() {
    let max = i32::MAX as usize;
    assert!(Stitcher::new(max, max, max).is_none());
    assert!(Stitcher::new(1, 1, usize::MAX).is_none());
    let data = page(4, 30);
    for media in [true, false] {
        for bounds in [
            i32::MIN..i32::MAX,
            i32::MIN..i32::MIN + 1,
            i32::MAX - 1..i32::MAX,
            -1..1,
            0..1,
        ] {
            let Some(mut s) = Stitcher::new(4, 12, 30) else {
                unreachable!()
            };
            for y in [0, 5, 2, 6, 12, 18] {
                let mut g = reading(y);
                g.parts.push(Part {
                    id: u64::MAX,
                    x: i32::MIN..i32::MAX,
                    y: bounds.clone(),
                    media,
                });
                s.push(&data[y * 16..(y + 12) * 16], Some(g));
            }
            let rows = s.finish();
            assert_eq!(rows.concat(), data[..rows.len() * 16]);
        }
    }
}

#[test]
fn blind_matching_requires_unique_majority_overlap() {
    let data = page(4, 40);
    for d in 1..=15 {
        let Some(mut s) = Stitcher::new(4, 20, 40) else {
            unreachable!()
        };
        s.push(&data[..320], None);
        let verdict = s.push(&data[d * 16..(d + 20) * 16], None);
        if d < 10 {
            assert_eq!(verdict, Step::Accepted(d));
            s.push(&data[d * 16..(d + 20) * 16], None);
            assert_eq!(s.finish().concat(), data[..(20 + d) * 16]);
        } else {
            assert_eq!(verdict, Step::Lost);
            assert!(s.finish().is_empty());
        }
    }
    let period = data[..64].repeat(10);
    let Some(mut s) = Stitcher::new(4, 20, 40) else {
        unreachable!()
    };
    s.push(&period[..320], None);
    assert_eq!(s.push(&period[16..336], None), Step::Lost);
}

#[test]
fn blind_conflict_withholds_an_unfinished_movie_or_placeholder() {
    let data = page(4, 64);
    for changed_at in [12, 22] {
        let Some(mut s) = Stitcher::new(4, 20, 64) else {
            unreachable!()
        };
        for y in [0, 5, 10] {
            let mut f = data[y * 16..(y + 20) * 16].to_vec();
            for r in changed_at..(y + 20).min(28) {
                f[(r - y) * 16..(r - y) * 16 + 8].fill(42);
            }
            assert_eq!(s.push(&f, None), Step::Accepted(y));
        }
        assert_eq!(s.push(&data[15 * 16..35 * 16], None), Step::Lost);
        assert_eq!(s.finish().concat(), data[..10 * 16]);
    }
}

#[test]
fn a_stationary_edge_is_replaced_by_the_next_exposure_not_cropped() {
    let data = page(5, 48);
    for edge in [false, true] {
        let Some(mut st) = Stitcher::new(5, 24, 64) else {
            unreachable!()
        };
        for y in [0, 8, 16, 24] {
            let mut f = data[y * 20..(y + 24) * 20].to_vec();
            if edge {
                f[23 * 20..].copy_from_slice(&data[47 * 20..]);
            }
            let mut g = reading(y);
            g.parts.push(Part {
                id: 1,
                x: 0..5,
                y: 20 - y as i32..24 - y as i32,
                media: false,
            });
            assert_eq!(st.push(&f, Some(g)), Step::Accepted(y));
        }
        assert_eq!(st.finish().concat(), data);
    }
}

#[test]
fn an_edge_that_stops_being_stationary_cannot_cover_a_conflict() {
    let data = page(5, 48);
    let Some(mut st) = Stitcher::new(5, 24, 64) else {
        unreachable!()
    };
    for y in [0, 8, 16] {
        let mut f = data[y * 20..(y + 24) * 20].to_vec();
        if y != 16 {
            f[23 * 20..].copy_from_slice(&data[47 * 20..]);
        }
        let mut g = reading(y);
        g.parts.push(Part {
            id: 1,
            x: 0..5,
            y: 20 - y as i32..24 - y as i32,
            media: false,
        });
        st.push(&f, Some(g));
    }
    let rows = st.finish();
    assert_eq!(rows.concat(), data[..rows.len() * 20]);
}

#[test]
fn an_unstuck_report_requires_the_exact_header_pixels() {
    let mut data = page(5, 48);
    data.copy_within(3 * 20..8 * 20, 33 * 20);
    for sticky in [false, true] {
        let Some(mut st) = Stitcher::new(5, 24, 64) else {
            unreachable!()
        };
        for y in [0, 8, 16, 24] {
            let mut g = reading(y);
            g.parts.push(Part {
                id: 1,
                x: 0..5,
                y: 3 - y as i32..8 - y as i32,
                media: false,
            });
            let mut f = data[y * 20..(y + 24) * 20].to_vec();
            if sticky && y > 0 {
                f[20..80].copy_from_slice(&data[4 * 20..7 * 20]);
            }
            assert_eq!(st.push(&f, Some(g)), Step::Accepted(y));
        }
        assert_eq!(st.finish().concat(), data);
    }
}

#[test]
fn unreported_bands_can_pin_late_and_release() {
    let data = page(8, 72);
    for top in [false, true] {
        let Some(mut st) = Stitcher::new(8, 24, 80) else {
            unreachable!()
        };
        for y in (0..=48).step_by(8) {
            let mut f = data[y * 32..(y + 24) * 32].to_vec();
            if top && (16..40).contains(&y) {
                f[..96].copy_from_slice(&data[8 * 32..11 * 32]);
            } else if !top {
                f[21 * 32..].copy_from_slice(&data[69 * 32..]);
            }
            assert_eq!(st.push(&f, Some(reading(y))), Step::Accepted(y));
        }
        assert_eq!(st.finish().concat(), data);
    }
}

/// 40 px wide, a 10 px fixed left panel (blank but for a logo and menu marks), text right.
/// `panel`: the panel itself is reported. The logo is always reported as an image.
/// `header`: instead of a panel, a full-width sticky header 12 rows tall holds the logo.
fn rv_run(panel: bool, header: bool, step: usize) -> (Vec<Step>, usize, Vec<usize>) {
    let (w, h, total) = (40usize, 90usize, 400usize);
    let st = w * 4;
    let mut data = page(w, total);
    if !header {
        for row in data.chunks_mut(st) {
            row[..40].fill(200);
        }
    }
    let fixed = |f: &mut Vec<u8>| {
        if header {
            for r in 0..12 {
                f[r * st..(r + 1) * st].fill(90 + r as u8);
            }
        } else {
            for r in 0..h {
                f[r * st..r * st + 40].fill(200);
            }
            // Menu marks further down the panel.
            for r in if panel {
                [40, 44, 48, 52, 56].as_slice()
            } else {
                &[]
            } {
                f[r * st + 4..r * st + 24].fill(20 + *r as u8);
            }
        }
        for r in 3..9 {
            for x in 2..8 {
                let at = r * st + x * 4;
                f[at..at + 4].copy_from_slice(&[(r * 31) as u8, (x * 17) as u8, 5, 255]);
            }
        }
    };
    let mut truth = data[..h * st].to_vec();
    fixed(&mut truth);
    truth.extend_from_slice(&data[h * st..]);
    let Some(mut s) = Stitcher::new(w, h, 1000) else {
        unreachable!()
    };
    let mut steps = Vec::new();
    for off in (0..=total - h).step_by(step) {
        let mut f = data[off * st..(off + h) * st].to_vec();
        fixed(&mut f);
        let mut g = reading(off);
        if header {
            g.parts.push(Part {
                id: 1,
                x: 0..40,
                y: 0..12,
                media: false,
            });
        } else if panel {
            g.parts.push(Part {
                id: 1,
                x: 0..10,
                y: 0..90,
                media: false,
            });
        }
        g.parts.push(Part {
            id: 2,
            x: 2..8,
            y: 3..9,
            media: true,
        });
        // A paragraph every 20 rows, which scrolls.
        for k in 0..total / 20 {
            let y = (k * 20) as i32 - off as i32;
            if y + 15 > 0 && y < h as i32 {
                g.parts.push(Part {
                    id: 100 + k as u64,
                    x: 12..40,
                    y: y..y + 15,
                    media: false,
                });
            }
        }
        steps.push(s.push(&f, Some(g)));
    }
    let rows = s.finish();
    let wrong = rows
        .iter()
        .enumerate()
        .filter(|(y, r)| r.as_ref() != &truth[y * st..(y + 1) * st])
        .map(|(y, _)| y)
        .collect();
    (steps, rows.len(), wrong)
}

#[test]
fn rv_fixed_logo() {
    let mut bad = false;
    for (name, panel, header) in [
        ("fixed panel with logo", true, false),
        ("bare fixed logo", false, false),
        ("sticky header with logo", false, true),
    ] {
        for step in [30, 10] {
            let (steps, rows, wrong) = rv_run(panel, header, step);
            println!(
                "RV {name}, step {step}: rows {rows}, wrong rows {} {:?}, steps {:?}",
                wrong.len(),
                &wrong[..wrong.len().min(24)],
                &steps[..steps.len().min(6)]
            );
            bad |= !wrong.is_empty() || rows != 90 + 310 / step * step;
        }
    }
    assert!(!bad, "missing or incorrect rows");
}

// The oracle renders in page coordinates. The input independently paints
// the same decorations in viewport coordinates on every exposure.
/// Scrolls a made-up page to its end. Every row must be there once and in its place. What
/// stands over the page may show in it only as itself; returns how many pixels it covers
/// besides its one place in the first view (upper half) or in the last (lower half), though
/// some view showed them clear, and how many no view did.
fn generated(scale: usize, bits: usize, steps: &[usize]) -> (usize, usize) {
    let px = |n: usize| n * scale / 4;
    let (w, h) = (px(48), px(80));
    let total = 3 * h + px(17);
    let stride = w * 4;
    let mut body = page(w, total);
    let mut fixed = Vec::new();
    let mut moving = Vec::new();
    let part = |id, x: Range<usize>, y: Range<usize>, media| Part {
        id,
        x: px(x.start) as i32..px(x.end) as i32,
        y: px(y.start) as i32..px(y.end) as i32,
        media,
    };
    let side = bits & 1 != 0;
    let header = bits & 2 != 0;
    let footer = bits & 4 != 0;
    if side {
        for row in body.chunks_exact_mut(stride) {
            row[..px(10) * 4].fill(200);
        }
        fixed.push(part(1, 0..10, 0..80, false));
        fixed.push(part(2, 1..8, 22..26, false));
    }
    if header {
        fixed.push(part(3, 0..48, 0..12, false));
    }
    if footer {
        fixed.push(part(4, 0..48, 68..80, false));
        fixed.push(part(5, 20..27, 70..76, true));
    }
    if bits & 8 != 0 {
        fixed.push(part(6, 1..8, 2..9, true));
    }
    if bits & 16 != 0 {
        for i in 0..6 {
            let y = 17 + i * 39;
            moving.push(part(30 + i as u64, 14..20, y..y + 9, true));
        }
    }
    if bits & 32 != 0 {
        fixed.push(part(7, 24..30, 29..37, true));
    }
    let bubble = part(8, 39..45, 72..78, true);
    let floating = |off| bits & 128 != 0 || (bits & 256 != 0 && off >= px(60));
    if bits & 512 != 0 {
        moving.push(part(9, 12..46, 105..140, false));
    }
    if bits & 1024 != 0 {
        // The panel starts below the header. Its bottom rounds one
        // physical pixel past the crop at fractional scale.
        fixed[0].y = px(13) as i32..h as i32 + i32::from(scale == 6);
        fixed.push(part(10, 2..8, 14..20, true));
    }
    let shadow = bits & 2048 != 0;
    let icons = bits & 4096 != 0;
    if icons {
        moving.push(part(11, 5..14, 244..255, true));
    }
    for i in 0..13 {
        let y = 4 + i * 20;
        moving.push(part(100 + i as u64, 21..48, y..y + 15, false));
    }
    let paint = |buf: &mut [u8], p: &Part| {
        for y in p.y.start..p.y.end.min(total as i32) {
            let row = y as usize * stride;
            for x in p.x.clone() {
                let at = row + x as usize * 4;
                let color = if p.id == 4 && bits & 64 != 0 {
                    [91; 4]
                } else {
                    [p.id as u8, x as u8, y as u8, 255]
                };
                buf[at..at + 4].copy_from_slice(&color);
            }
        }
    };
    for p in &moving {
        paint(&mut body, p);
    }
    if shadow {
        for row in body.chunks_exact_mut(stride) {
            row[px(32) * 4..].fill(240);
        }
    }
    let paint_bubble = |buf: &mut [u8]| {
        if shadow {
            for y in px(68)..px(72) {
                let radius = y - px(68) + 1;
                let x = px(42) - radius..px(42) + radius;
                buf[y * stride + x.start * 4..y * stride + x.end * 4].fill(240 - radius as u8);
            }
        }
        paint(buf, &bubble);
    };
    let decorate = |buf: &mut [u8]| {
        for p in &fixed {
            if p.id != 1 {
                paint(buf, p);
            }
        }
    };
    let mut truth = body.clone();
    for p in fixed
        .iter()
        .filter(|p| p.id != 1 && p.y.start * 2 < h as i32)
    {
        paint(&mut truth, p);
    }
    let Some(mut stitch) = Stitcher::new(w, h, total + 1) else {
        unreachable!()
    };
    let mut clear = vec![false; w * total];
    let mut off = 0;
    let mut i = 0;
    loop {
        let mut frame = body[off * stride..(off + h) * stride].to_vec();
        decorate(&mut frame);
        let mut g = reading(off);
        g.extent = (total - h) as f64;
        g.parts = fixed.clone();
        if floating(off) {
            paint_bubble(&mut frame);
            g.parts.push(bubble.clone());
        }
        for p in &moving {
            let mut y = p.y.start - off as i32..p.y.end - off as i32;
            if y.start < h as i32 && y.end > 0 {
                if p.id == 9 && y.start < 0 {
                    // Clipping repaints the end of the inner scrollbar.
                    // The complete exposure has the original thumb.
                    if y.end > px(15) as i32 {
                        frame[(y.end as usize - px(15)) * stride + px(45) * 4] ^= 1;
                    }
                    if steps.len() == 1 {
                        y.start = 0;
                    }
                }
                g.parts.push(Part { y, ..p.clone() });
            }
        }
        let step = stitch.push(&frame, Some(g));
        assert_eq!(step, Step::Accepted(off), "layout {bits} steps {steps:?}");
        for (i, (a, b)) in frame
            .chunks(4)
            .zip(body[off * stride..].chunks(4))
            .enumerate()
        {
            clear[off * w + i] |= a == b;
        }
        if off + h == total {
            break;
        }
        off = (off + px(steps[i % steps.len()])).min(total - h);
        i += 1;
    }
    let rows = stitch.finish();
    assert_eq!(rows.len(), total);
    for p in fixed.iter().filter(|p| p.y.start * 2 >= h as i32) {
        paint(&mut truth[off * stride..], p);
    }
    if floating(off) {
        paint_bubble(&mut truth[off * stride..]);
    }
    let mut left = (0, 0);
    for (y, (row, own)) in rows.iter().zip(truth.chunks_exact(stride)).enumerate() {
        let pixels = row.as_chunks::<4>().0.iter().zip(own.as_chunks::<4>().0);
        for (x, (a, b)) in pixels.enumerate() {
            if a == b || (b[0] == 9 && a[1..] == b[1..]) {
                continue;
            }
            let stands = fixed.iter().any(|p| p.id as u8 == a[0]) || *a == [91; 4];
            let floats = a[0] == 8 || (228..240).contains(&a[0]);
            assert!(
                stands || floats,
                "scale {scale}/4 layout {bits} steps {steps:?} row {y}: {a:?}, not {b:?}"
            );
            if clear[y * w + x] {
                left.0 += 1;
            } else {
                left.1 += 1;
            }
        }
    }
    left
}

#[test]
fn generated_layouts_keep_every_row_once() {
    let steps = [&[23][..], &[9, 30, 17, 27], &[37, 11, 26], &[48, 35]];
    let layouts = (0..64).chain([128, 256, 512, 1024 | 1 | 2 | 8, 2048 | 128, 4096 | 128]);
    for bits in layouts {
        for scale in [4, 5, 6, 8] {
            for (i, steps) in steps.iter().enumerate() {
                let left = generated(scale, bits, steps);
                // What some view showed clear is clear, but for the icon that floats in the
                // middle (layout 32): of that the longer steps may leave two. A step of a third
                // of the view, as Facet's own, shows every place clear and leaves nothing.
                let icon = (6 * scale / 4) * (8 * scale / 4);
                let most = if bits & 32 != 0 { 2 * icon } else { 0 };
                let at = format!("scale {scale}/4 layout {bits} steps {steps:?}");
                assert!(left.0 <= most, "{at}: {left:?}");
                if i == 0 {
                    assert_eq!(left, (0, 0), "{at}");
                }
            }
        }
    }
}

#[test]
fn a_short_move_must_not_extend_the_footer_into_the_side_panel() {
    for scale in [4, 5, 6, 8] {
        assert_eq!(generated(scale, 1 | 4 | 64, &[9, 30, 17, 27]), (0, 0));
    }
}

#[test]
fn generated_floating_and_clipped_parts() {
    for scale in [4, 5, 6, 8] {
        for bits in [128, 256, 512, 1024 | 1 | 2 | 8] {
            for steps in [&[23][..], &[9, 30, 17, 27], &[27], &[28, 21, 12]] {
                let left = generated(scale, bits, steps);
                assert_eq!(
                    left,
                    (0, 0),
                    "scale {scale}/4 layout {bits} steps {steps:?}"
                );
            }
        }
    }
}

#[test]
fn generated_shadows_and_footer_icons() {
    for scale in [4, 5, 6, 8] {
        for bits in [2048, 4096, 2048 | 4096] {
            for steps in [&[23][..], &[9, 30, 17, 27], &[27], &[28, 21, 12]] {
                let left = generated(scale, bits | 128, steps);
                assert_eq!(
                    left,
                    (0, 0),
                    "scale {scale}/4 layout {bits} steps {steps:?}"
                );
            }
        }
    }
}

#[test]
fn failed_tail_allocation_keeps_the_last_join_intact() {
    let source = page(8, 50);
    for budget in 0..8 {
        let Some(mut s) = Stitcher::new(8, 24, 80) else {
            unreachable!()
        };
        for y in [0, 8] {
            assert_eq!(
                s.push(&source[y * 32..(y + 24) * 32], Some(reading(y))),
                Step::Accepted(y)
            );
        }
        let mut available = budget;
        assert!(!s.append_with(&source[32 * 32..40 * 32], |bytes| {
            if available == 0 {
                return None;
            }
            available -= 1;
            Some(bytes.into())
        }));
        assert!(s.allocation_failed());
        assert_eq!(
            s.push(&source[16 * 32..40 * 32], Some(reading(16))),
            Step::Limit
        );
        let (rows, cut) = s.finish_with_cut();
        assert_eq!(cut, 0);
        assert_eq!(rows.concat(), source[..32 * 32]);
    }
}

#[test]
fn swapped_or_dropped_picture_still_reaches_the_bottom() {
    let data = page(48, 200);
    // Page swaps media id 10 -> 11 with updated pixels at page y=50..68,
    // and later drops media id 12 while keeping its pixels painted.
    let mut swap_truth = data.clone();
    for y in 50..68 {
        for x in 10..26 {
            swap_truth[(y * 48 + x) * 4..(y * 48 + x) * 4 + 4]
                .copy_from_slice(&[111, x as u8, y as u8, 255]);
        }
    }
    let Some(mut stitch) = Stitcher::new(48, 80, 1000) else {
        unreachable!()
    };
    for off in [0usize, 25, 50, 75, 100, 120] {
        let src = if off == 0 { &data } else { &swap_truth };
        let frame = src[off * 192..(off + 80) * 192].to_vec();
        let mut g = Guide {
            position: off as f64,
            extent: 120.0,
            parts: Vec::new(),
        };
        if off == 0 {
            g.parts.push(Part {
                id: 10,
                x: 10..26,
                y: 50..68,
                media: true,
            });
        } else if off <= 50 {
            g.parts.push(Part {
                id: 11,
                x: 10..26,
                y: 50 - off as i32..68 - off as i32,
                media: true,
            });
        }
        if off == 50 {
            g.parts.push(Part {
                id: 12,
                x: 20..36,
                y: 60..74,
                media: true,
            });
        }
        assert_eq!(stitch.push(&frame, Some(g)), Step::Accepted(off));
    }
    let (rows, cut) = stitch.finish_with_cut();
    assert_eq!(cut, 0);
    assert_eq!(rows.concat(), swap_truth);
}

#[test]
fn vanished_picture_inside_pending_media_completes_cleanly() {
    // A one-view button overlaps a bottom-clipped moving image that stays
    // pending until a later view exposes it whole and overwrites it cleanly.
    let data = page(48, 200);
    let Some(mut stitch) = Stitcher::new(48, 80, 1000) else {
        unreachable!()
    };
    for off in [0usize, 40, 73, 93, 108, 120] {
        let mut frame = data[off * 192..(off + 80) * 192].to_vec();
        let mut g = Guide {
            position: off as f64,
            extent: 120.0,
            parts: Vec::new(),
        };
        let pic_y = 111 - off as i32..184 - off as i32;
        if pic_y.end > 0 && pic_y.start < 80 {
            g.parts.push(Part {
                id: 20,
                x: 7..28,
                y: pic_y,
                media: true,
            });
        }
        if off == 73 {
            g.parts.push(Part {
                id: 1,
                x: 7..15,
                y: 64..74,
                media: true,
            });
            for y in 64..74 {
                for x in 7..15 {
                    frame[(y * 48 + x) * 4..(y * 48 + x) * 4 + 4]
                        .copy_from_slice(&[201, x as u8, y as u8, 255]);
                }
            }
        }
        assert_eq!(stitch.push(&frame, Some(g)), Step::Accepted(off));
    }
    let (rows, cut) = stitch.finish_with_cut();
    assert_eq!(cut, 0);
    assert_eq!(rows.concat(), data);
}

/// A page of rows, each of its own, 200 pixels wide.
struct Sheet {
    body: Vec<u8>,
    h: usize,
}

const W: usize = 200;

impl Sheet {
    fn new(rows: usize, h: usize) -> Self {
        Self {
            body: page(W, rows),
            h,
        }
    }

    fn view(&self, off: usize) -> Vec<u8> {
        self.body[off * W * 4..(off + self.h) * W * 4].to_vec()
    }

    /// Scrolls to each place, with what `over` paints there, and gives the picture.
    fn run(&self, stops: &[usize], over: impl Fn(usize, &mut [u8], &mut Guide)) -> Vec<u8> {
        let mut s = Stitcher::new(W, self.h, 5000).expect("a stitcher");
        for &off in stops {
            let (mut frame, mut g) = (self.view(off), reading(off));
            over(off, &mut frame, &mut g);
            assert_eq!(s.push(&frame, Some(g)), Step::Accepted(off));
        }
        s.finish().concat()
    }
}

fn fill(frame: &mut [u8], x: Range<usize>, y: Range<usize>, with: u8) {
    for r in y {
        frame[(r * W + x.start) * 4..(r * W + x.end) * 4].fill(with);
    }
}

#[test]
fn bars_and_hints_that_no_report_names_leave_nothing_behind() {
    let sheet = Sheet::new(700, 240);
    let stops = [0, 80, 160, 240, 320, 400, 460];
    let picture = sheet.run(&stops, |off, f, _| {
        // A header that shrinks, a hint in the first view, a message for one view.
        fill(f, 0..W, 0..if off == 0 { 30 } else { 16 }, 7);
        if off == 0 {
            fill(f, 80..120, 200..220, 8);
        }
        if off == 240 {
            fill(f, 120..190, 10..40, 9);
        }
        // A bubble at the foot, to the last.
        fill(f, 170..190, 210..230, 10);
    });
    let mut want = sheet.body.clone();
    fill(&mut want, 0..W, 0..30, 7);
    fill(&mut want, 170..190, 670..690, 10);
    assert!(picture == want);
}

#[test]
fn a_column_beside_the_page_that_no_report_names_shows_once() {
    let mut sheet = Sheet::new(700, 240);
    fill(&mut sheet.body, 144..W, 0..700, 250);
    let boxes = |f: &mut [u8]| {
        for i in 0..5 {
            fill(f, 150 + i * 8..190, 20 + i * 30..40 + i * 30, i as u8);
        }
    };
    let stops = [0, 80, 160, 240, 320, 400, 460];
    let picture = sheet.run(&stops, |_, f, _| boxes(f));
    let mut want = sheet.body.clone();
    boxes(&mut want);
    assert!(picture == want);
}

#[test]
fn loading_a_photo_at_rest_does_not_repeat_the_fixed_column() {
    let mut sheet = Sheet::new(320, 240);
    fill(&mut sheet.body, 144..W, 0..320, 250);
    let boxes = |f: &mut [u8]| {
        for i in 0..6 {
            fill(f, 150 + i * 6..190, 50 + i * 30..70 + i * 30, i as u8);
        }
    };
    let mut s = Stitcher::new(W, 240, 5000).expect("a stitcher");
    for (off, loaded) in [(0, false), (80, false), (80, true)] {
        let (mut frame, mut g) = (sheet.view(off), reading(off));
        boxes(&mut frame);
        if off == 80 {
            g.parts.push(Part {
                id: 1,
                x: 16..96,
                y: 160..224,
                media: true,
            });
            if !loaded {
                fill(&mut frame, 16..96, 160..224, 8);
            }
        }
        assert_eq!(s.push(&frame, Some(g)), Step::Accepted(off));
        assert_eq!(!s.pending_media().is_empty(), off == 80 && !loaded);
    }
    let mut want = sheet.body;
    boxes(&mut want);
    let picture = s.finish().concat();
    assert!(picture == want);
}

#[test]
fn a_row_that_slips_under_an_unnamed_bar_is_not_taken_for_a_floating_one() {
    let sheet = Sheet::new(700, 240);
    let picture = sheet.run(&[0, 80, 160, 240], |off, f, g| {
        // The bar sticks from the second view on. The report leaves out what lies under it.
        if off > 0 {
            fill(f, 0..W, 0..24, 7);
        }
        for i in 0..20 {
            let y = i * 30 + 4 - off as i32..i * 30 + 26 - off as i32;
            if y.start > 20 - off as i32 && y.end > 24 && y.start < 240 {
                g.parts.push(Part {
                    id: i as u64,
                    x: 20..90,
                    y,
                    media: false,
                });
            }
        }
    });
    assert!(picture == sheet.body[..480 * W * 4]);
}

#[test]
fn rv_blank_image_is_kept_once_the_wait_expires() {
    for top in [1000, 1800] {
        let mut data = page(60, 2000);
        for row in data.as_chunks_mut::<240>().0.iter_mut().skip(top).take(50) {
            row[4..204].fill(42);
        }
        let Some(mut s) = Stitcher::new(60, 300, 3000) else {
            unreachable!()
        };
        let mut waited = 0;
        for off in (0..=1700).step_by(100) {
            let mut g = reading(off);
            let y = top as i32 - off as i32;
            if y < 300 && y + 50 > 0 {
                g.parts.push(Part {
                    id: 1,
                    x: 1..51,
                    y: y..y + 50,
                    media: true,
                });
            }
            assert_eq!(
                s.push(&data[off * 240..(off + 300) * 240], Some(g)),
                Step::Accepted(off)
            );
            if !s.pending_media().is_empty() {
                waited += 1;
                s.accept_pending();
            }
        }
        assert_eq!(waited, 1);
        let (rows, cut) = s.finish_with_cut();
        assert_eq!(cut, 0);
        assert_eq!(rows.concat(), data);
    }
}

#[test]
fn sections_as_tall_as_the_step_keep_their_edges() {
    let mut sheet = Sheet::new(900, 240);
    // The edges of the same cards in every section of 220 rows.
    fill(&mut sheet.body, 144..W, 0..900, 250);
    for y in (0..900).step_by(20).filter(|y| y % 220 < 180) {
        fill(&mut sheet.body, 150..152, y..y + 14, 9);
    }
    let picture = sheet.run(&[0, 220, 440, 660], |_, _, _| {});
    assert!(picture == sheet.body);
}

#[test]
fn a_page_that_grows_in_the_middle_keeps_its_rows_in_order() {
    // From the second view on, a picture at rows 150 to 160 is 60 rows taller.
    let (old, more) = (Sheet::new(400, 200), page(W, 800));
    let mut body = old.body[..160 * W * 4].to_vec();
    body.extend_from_slice(&more[600 * W * 4..660 * W * 4]);
    body.extend_from_slice(&old.body[160 * W * 4..]);
    let new = Sheet { body, h: 200 };
    let mut s = Stitcher::new(W, 200, 5000).expect("a stitcher");
    assert_eq!(s.push(&old.view(0), Some(reading(0))), Step::Accepted(0));
    for off in [60, 120, 180, 240, 260] {
        assert_eq!(
            offer(&mut s, &new.view(off), reading(off)),
            Step::Accepted(off)
        );
    }
    assert!(s.finish().concat() == new.body);
}

#[test]
fn a_report_from_another_moment_does_not_blank_the_page() {
    // The third report is a step behind its frame, and its boxes with it.
    let sheet = Sheet::new(800, 240);
    let mut s = Stitcher::new(W, 240, 5000).expect("a stitcher");
    for (off, said) in [
        (0, 0),
        (80, 80),
        (240, 160),
        (320, 320),
        (400, 400),
        (560, 560),
    ] {
        let mut g = reading(said);
        for id in 0..20 {
            let y = id * 40 - said as i32;
            g.parts.push(Part {
                id: id as u64,
                x: 10..150,
                y: y..y + 30,
                media: false,
            });
        }
        g.parts.retain(|p| p.y.end > 0 && p.y.start < 240);
        assert_eq!(offer(&mut s, &sheet.view(off), g), Step::Accepted(off));
    }
    assert!(s.finish().concat() == sheet.body);
}

#[test]
fn a_window_late_with_its_picture_is_waited_for() {
    // Its cards all look alike; the last one is followed by something else.
    let mut alike = Sheet::new(800, 240);
    for row in 0..620 {
        let of = alike.body[row % 40 * W * 4..][..W * 4].to_vec();
        alike.body[row * W * 4..][..W * 4].copy_from_slice(&of);
    }
    for (sheet, unique) in [(Sheet::new(800, 240), true), (alike, false)] {
        let mut s = Stitcher::new(W, 240, 5000).expect("a stitcher");
        for (shows, said) in [
            (0, 0),
            (80, 80),
            // It stands still, or stops on its way, while the page has gone on.
            (80, 160),
            (120, 160),
            (160, 160),
            (240, 240),
            (320, 320),
            (360, 400),
            (400, 400),
            (440, 480),
            (480, 480),
        ] {
            if shows == said {
                assert_eq!(
                    offer(&mut s, &sheet.view(shows), reading(said)),
                    Step::Accepted(said)
                );
            } else {
                // Rows that repeat may come in from a late frame: the next one shows them again.
                let step = s.push(&sheet.view(shows), Some(reading(said)));
                assert!(
                    step == Step::Wait || !unique,
                    "{shows} for {said}: {step:?}"
                );
            }
        }
        assert!(s.finish().concat() == sheet.body[..720 * W * 4]);
    }
}

#[test]
fn a_flat_stretch_taller_than_the_view_goes_by_the_report() {
    let mut sheet = Sheet::new(900, 200);
    fill(&mut sheet.body, 0..W, 250..650, 60);
    let mut s = Stitcher::new(W, 200, 5000).expect("a stitcher");
    let mut waits = 0;
    for off in (0..=700).step_by(70) {
        let mut step = s.push(&sheet.view(off), Some(reading(off)));
        if step == Step::Wait {
            // More than a view with nothing to go by: only while the window may be behind.
            waits += 1;
            step = offer(&mut s, &sheet.view(off), reading(off));
        }
        assert_eq!(step, Step::Accepted(off));
    }
    assert!(waits <= 3, "{waits}");
    assert!(s.finish().concat() == sheet.body);
}

/// By hand nobody rests for long on a plain band of colour. What the views on it add stays
/// in doubt until the page goes on below it as far as the report says.
#[test]
fn a_plain_band_taller_than_the_view_takes_a_rest() {
    let mut sheet = Sheet::new(1400, 240);
    fill(&mut sheet.body, 0..W, 250..890, 60);
    let mut s = Stitcher::new(W, 240, 5000).expect("a stitcher");
    let mut rests = 0;
    for off in (0..=1120).step_by(80) {
        let mut step = s.push(&sheet.view(off), Some(reading(off)));
        if step == Step::Wait {
            // Half a second does not tell a window that is held up from a plain page.
            s.stood(Stood::Moment);
            assert_ne!(
                s.push(&sheet.view(off), Some(reading(off))),
                Step::Accepted(off)
            );
            s.stood(Stood::Long);
            step = s.push(&sheet.view(off), Some(reading(off)));
            rests += 1;
        }
        assert_eq!(step, Step::Accepted(off));
    }
    assert!((1..=4).contains(&rests), "{rests}");
    assert!(!s.in_doubt());
    assert!(s.finish().concat() == sheet.body[..1360 * W * 4]);
}

#[test]
fn text_over_a_background_that_stands_still_goes_by_the_report() {
    let sheet = Sheet::new(700, 240);
    let mix = |off: usize| {
        let mut f = sheet.view(off);
        for (i, px) in f.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            // Rows of blocks for text, over a pattern of the view's own.
            let (x, y) = (i % W, i / W);
            let block = ((x / 8 + (y + off) / 12 * 31) as u32 + 1).wrapping_mul(2_654_435_761);
            let ink = (block ^ block >> 15).wrapping_mul(0x85EB_CA6B) >> 28 < 6;
            let back = (x * 3 + y * 5) % 160 / 8;
            *px = [if ink { 30 } else { 200 } + back as u8; 4];
        }
        f
    };
    let mut s = Stitcher::new(W, 240, 5000).expect("a stitcher");
    for off in [0, 80, 160, 240] {
        assert_eq!(s.push(&mix(off), Some(reading(off))), Step::Accepted(off));
    }
}

#[test]
fn a_frame_from_before_the_move_is_not_joined() {
    let sheet = Sheet::new(700, 240);
    let mut s = Stitcher::new(W, 240, 5000).expect("a stitcher");
    s.push(&sheet.view(0), Some(reading(0)));
    assert_eq!(s.push(&sheet.view(0), Some(reading(80))), Step::Wait);
    assert_eq!(offer(&mut s, &sheet.view(0), reading(80)), Step::Lost);
    assert_eq!(
        s.push(&sheet.view(80), Some(reading(80))),
        Step::Accepted(80)
    );
    assert!(s.finish().concat() == sheet.body[..320 * W * 4]);
}

/// Nothing in the overlap but a video that has gone on. The frame has its pictures where its
/// report says, or it is behind the report.
#[test]
fn a_video_that_fills_the_overlap_goes_by_the_frames_own_report() {
    let mut sheet = Sheet::new(900, 240);
    fill(&mut sheet.body, 0..W, 0..900, 250);
    let pictures = [(1, 60..230), (2, 270..330)];
    let view = |shows: usize, plays: u32| {
        let mut f = sheet.view(shows);
        for (id, y) in &pictures {
            for y in (y.start.max(shows)..y.end.min(shows + 240)).map(|y| y - shows) {
                for x in 10..190 {
                    let shade = ((x / 9 + (y + shows) / 7 * 31) as u32 + plays + id)
                        .wrapping_mul(2_654_435_761)
                        >> 25;
                    f[(y * W + x) * 4..][..4].fill(shade as u8);
                }
            }
        }
        f
    };
    let guide = |off: usize| {
        let mut g = reading(off);
        for (id, y) in &pictures {
            let y = y.start as i32 - off as i32..y.end as i32 - off as i32;
            if y.end > 0 && y.start < 240 {
                g.parts.push(Part {
                    id: u64::from(*id),
                    x: 10..190,
                    y,
                    media: true,
                });
            }
        }
        g
    };
    let mut s = Stitcher::new(W, 240, 5000).expect("a stitcher");
    assert_eq!(s.push(&view(0, 0), Some(guide(0))), Step::Accepted(0));
    assert_eq!(s.push(&view(120, 7), Some(guide(170))), Step::Wait);
    assert_eq!(s.push(&view(170, 7), Some(guide(170))), Step::Accepted(170));
}

#[test]
fn a_playing_picture_comes_whole_from_one_view() {
    let sheet = Sheet::new(700, 240);
    let stops = [0, 80, 160, 240, 320, 400, 460];
    let picture = sheet.run(&stops, |off, f, g| {
        let y = 180 - off as i32..320 - off as i32;
        if y.end > 0 && y.start < 240 {
            let shows = y.start.max(0) as usize..y.end.min(240) as usize;
            fill(f, 20..90, shows, 100 + (off / 80) as u8);
            g.parts.push(Part {
                id: 1,
                x: 20..90,
                y,
                media: true,
            });
        }
    });
    let shades: std::collections::HashSet<u8> = (180..320)
        .flat_map(|y| (20..90).map(move |x| (y * W + x) * 4))
        .map(|at| picture[at])
        .collect();
    assert_eq!(shades.len(), 1, "{shades:?}");
}

/// Pseudorandom colours, the same for the same place of the same picture.
fn speckle(picture: usize, x: usize, y: usize) -> [u8; 4] {
    let mut h = (picture as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ ((y * 4096 + x) as u64);
    h = (h ^ (h >> 31)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let c = (h ^ (h >> 29)).to_le_bytes();
    [c[0], c[1], c[2], 255]
}

fn draw(data: &mut [u8], w: usize, x: Range<usize>, y: Range<usize>, picture: usize) {
    for (r, y) in y.clone().enumerate() {
        for (q, x) in x.clone().enumerate() {
            if let Some(px) = data.get_mut((y * w + x) * 4..(y * w + x) * 4 + 4) {
                px.copy_from_slice(&speckle(picture, q, r));
            }
        }
    }
}

fn assert_page(rows: &[Box<[u8]>], page: &[u8]) {
    let stride = rows[0].len();
    let wrong: Vec<usize> = (0..rows.len())
        .filter(|&y| rows[y][..] != page[y * stride..(y + 1) * stride])
        .collect();
    assert!(
        wrong.is_empty(),
        "{} rows are not the page's, from {:?} to {:?}",
        wrong.len(),
        wrong.first(),
        wrong.last()
    );
}

/// An advert without a reserved height loads between two views and pushes what is below it
/// down. The cards below did not stick to the view: they are the page's own. Their frames look
/// alike and fit at every card's distance: what is above the advert is not outvoted by them.
#[test]
fn an_advert_that_loads_in_view_leaves_the_cards_below_whole() {
    const W: usize = 320;
    const H: usize = 400;
    // Cards of 80 rows with a photo at the left and a line at the right; from `at` on they
    // lie `slot` rows lower.
    let page = |slot: usize| {
        let mut data = vec![250; W * 4 * 1300];
        let mut photos = Vec::new();
        for card in 0..14 {
            let y = card * 80 + if card >= 5 { slot } else { 0 };
            draw(&mut data, W, 10..90, y + 10..y + 70, card);
            draw(&mut data, W, 110..300, y + 20..y + 30, 100 + card);
            draw(&mut data, W, 0..320, y..y + 4, 77);
            draw(&mut data, W, 0..320, y + 73..y + 77, 78);
            photos.push((card as u64, y as i32 + 10..y as i32 + 70));
        }
        if slot > 0 {
            draw(&mut data, W, 10..310, 402..398 + slot, 99);
        }
        (data, photos)
    };
    let (before, after) = (page(0), page(50));
    let Some(mut s) = Stitcher::new(W, H, 1300) else {
        unreachable!()
    };
    for (n, at) in [0, 133, 266, 399].into_iter().enumerate() {
        let (data, photos) = if n < 2 { &before } else { &after };
        let mut g = reading(at);
        g.extent = if n < 2 { 720. } else { 770. };
        let shown = photos
            .iter()
            .filter(|(_, y)| y.end > at as i32 && y.start < (at + H) as i32);
        g.parts = shown
            .map(|(id, y)| Part {
                id: *id,
                x: 10..90,
                y: y.start - at as i32..y.end - at as i32,
                media: true,
            })
            .collect();
        let step = s.push(&data[at * W * 4..(at + H) * W * 4], Some(g));
        assert_eq!(step, Step::Accepted(at));
    }
    assert_page(&s.finish(), &after.0);
}

/// A jump of nearly a whole view while two pictures load, one above it and one below. Where the
/// report has the page, the 16 rows that both views show are the foot of a card, which every
/// card has. The two cards that both show tell the place. A step back the cards rose by less
/// than the report says: that alone does not make them stick to the view.
#[test]
fn a_card_border_names_no_place_on_a_page_that_grew() {
    const W: usize = 320;
    const H: usize = 400;
    let page = |above: usize| {
        let mut data = vec![250; W * 4 * 1500];
        for card in 0..14 {
            let y = card * 80 + if card >= 1 { above } else { 0 };
            draw(&mut data, W, 10..90, y + 10..y + 60, card);
            draw(&mut data, W, 0..320, y + 72..y + 76, 78);
        }
        data
    };
    let (before, after) = (page(0), page(160));
    let Some(mut s) = Stitcher::new(W, H, 1500) else {
        unreachable!()
    };
    let shown = |data: &[u8], at: usize| data[at * W * 4..(at + H) * W * 4].to_vec();
    let report = |at: usize, above: usize| {
        let mut g = reading(at);
        g.extent += if above > 0 { 260. } else { 0. };
        let top = |card: usize| card * 80 + if card >= 1 { above } else { 0 };
        let shown = (0..14).filter(|c| top(*c) + 76 > at && top(*c) < at + H);
        g.parts = shown
            .map(|card| Part {
                id: card as u64,
                x: 0..320,
                y: top(card) as i32 - at as i32..top(card) as i32 + 76 - at as i32,
                media: false,
            })
            .collect();
        g
    };
    let grown = |at: usize| report(at, 160);
    assert_eq!(
        s.push(&shown(&before, 0), Some(report(0, 0))),
        Step::Accepted(0)
    );
    assert_eq!(
        offer(&mut s, &shown(&after, 384), grown(384)),
        Step::Accepted(224),
        "a card's foot fits anywhere"
    );
    // A step back shows two cards of the picture's again.
    for (at, joined) in [(300, 140), (384, 224)] {
        assert_eq!(
            offer(&mut s, &shown(&after, at), grown(at)),
            Step::Accepted(joined)
        );
    }
    assert_page(&s.finish(), &before);
}

/// A picture without a size loads within a card while the user scrolls on to it: the card's
/// top moved as the report says, and what is below it is further down now. The cards that the
/// picture had there already show again below, and must not stay as well.
#[test]
fn a_picture_that_loads_at_the_views_top_doubles_no_card() {
    const W: usize = 960;
    const H: usize = 600;
    // The fourth card's picture comes under its text.
    let top = |card: usize, loaded: usize| card * 80 + if card > 3 { loaded } else { 0 };
    let page = |loaded: usize| {
        let mut data = vec![250; W * 4 * 1500];
        for card in 0..12 {
            let y = top(card, loaded);
            // The ones below get theirs as well: only their edges look like before.
            let look = if card > 3 { card + loaded } else { card };
            draw(&mut data, W, 10..900, y + 10..y + 50, look);
            draw(
                &mut data,
                W,
                0..960,
                top(card + 1, loaded) - 8..top(card + 1, loaded) - 4,
                78,
            );
        }
        draw(&mut data, W, 10..500, 300..300 + loaded, 90);
        data
    };
    let (before, after) = (page(0), page(160));
    let report = |at: usize, loaded: usize| {
        let mut g = reading(at);
        g.extent += if loaded > 0 { 260. } else { 0. };
        let shown = (0..12).filter(|c| top(*c + 1, loaded) - 4 > at && top(*c, loaded) < at + H);
        g.parts = shown
            .map(|card| Part {
                id: card as u64,
                x: 0..960,
                y: top(card, loaded) as i32 - at as i32
                    ..top(card + 1, loaded) as i32 - 4 - at as i32,
                media: false,
            })
            .collect();
        g
    };
    let view = |data: &[u8], at: usize| data[at * W * 4..(at + H) * W * 4].to_vec();
    // At the view's top, and half above it: no view has shown that half yet.
    for next in [290, 380] {
        let Some(mut s) = Stitcher::new(W, H, 1500) else {
            unreachable!()
        };
        s.push(&view(&before, 0), Some(report(0, 0)));
        let mut stops = vec![next];
        if offer(&mut s, &view(&after, next), report(next, 160)) == Step::Lost {
            // Not known there: a step back shows it.
            stops = vec![150, next];
        }
        for at in stops {
            let step = offer(&mut s, &view(&after, at), report(at, 160));
            assert_eq!(step, Step::Accepted(at));
        }
        let rows = s.finish();
        for (y, row) in rows.iter().enumerate() {
            assert!(
                row[..] == after[y * W * 4..(y + 1) * W * 4],
                "row {y}, {next}"
            );
        }
    }
}

/// A panel beside the page rises with it and sticks on its way. Its own shadow is not what it
/// rose with.
#[test]
fn a_panel_with_a_shadow_that_sticks_on_its_way_hides_no_place() {
    const W: usize = 640;
    const H: usize = 400;
    let mut page = vec![250; W * 4 * 1200];
    for row in 0..14 {
        let y = row * 80 + 10;
        draw(&mut page, W, 208..620, y..y + 50, row);
    }
    let view = |at: usize| {
        let mut data = page[at * W * 4..(at + H) * W * 4].to_vec();
        let top = 200usize.saturating_sub(at).max(20);
        draw(&mut data, W, 0..144, top..top + 140, 90);
        for (y, row) in data.chunks_mut(W * 4).enumerate().skip(top + 140).take(8) {
            row[..144 * 4].fill(240 + (y - top - 140) as u8);
        }
        let mut g = reading(at);
        g.parts = vec![Part {
            id: 1,
            x: 0..144,
            y: top as i32..top as i32 + 140,
            media: false,
        }];
        (data, g)
    };
    let Some(mut s) = Stitcher::new(W, H, 1200) else {
        unreachable!()
    };
    for at in [0, 250, 500, 750] {
        let (data, g) = view(at);
        assert_eq!(s.push(&data, Some(g)), Step::Accepted(at));
    }
    let rows = s.finish();
    for (y, row) in rows.iter().enumerate() {
        let own = &page[y * W * 4..(y + 1) * W * 4];
        assert!(row[208 * 4..] == own[208 * 4..], "row {y}");
    }
}

/// Rows that differ in a small mark only, and a message that lies over some of them in one view
/// and is gone in the next: what it hid is no sign for the place one row further on.
#[test]
fn a_message_over_rows_that_look_alike_hides_no_place() {
    const W: usize = 960;
    const H: usize = 600;
    let mut page = vec![250; W * 4 * 2400];
    for row in 0..21 {
        let y = row * 110 + 12;
        draw(&mut page, W, 16..32, y..y + 28, 100 + row);
        draw(&mut page, W, 48..900, y..y + 40, 7);
    }
    let Some(mut s) = Stitcher::new(W, H, 2400) else {
        unreachable!()
    };
    for (i, at) in (0..=1600).step_by(200).enumerate() {
        let mut view = page[at * W * 4..(at + H) * W * 4].to_vec();
        if i % 2 == 0 {
            draw(&mut view, W, 600..900, 330..390, 500 + i);
        }
        let step = offer(&mut s, &view, reading(at));
        assert_eq!(step, Step::Accepted(at));
    }
    let rows = s.finish();
    for (y, row) in rows.iter().enumerate() {
        let own = &page[y * W * 4..(y + 1) * W * 4];
        assert!(row[..600 * 4] == own[..600 * 4], "row {y}");
    }
}

/// A large photo loads between two views, below a few narrow lines of text. The text alone says
/// where the page is, however little it is next to the photo.
#[test]
fn a_large_photo_that_loads_does_not_outweigh_the_text_above_it() {
    const W: usize = 960;
    const H: usize = 600;
    let page = |photo: u8| {
        let mut data = vec![250; W * 4 * 1400];
        for line in 0..21 {
            draw(&mut data, W, 20..220, line * 20..line * 20 + 12, line);
        }
        if photo == 0 {
            data[430 * W * 4..1000 * W * 4].fill(230);
        } else {
            for y in 43..100 {
                draw(&mut data, W, 0..W, y * 10..y * 10 + 10, 100 + y);
            }
        }
        data
    };
    let (before, after) = (page(0), page(1));
    let Some(mut s) = Stitcher::new(W, H, 1400) else {
        unreachable!()
    };
    let view = |data: &[u8], at: usize| data[at * W * 4..(at + H) * W * 4].to_vec();
    s.push(&view(&before, 0), Some(reading(0)));
    for at in [200, 400] {
        let step = offer(&mut s, &view(&after, at), reading(at));
        assert_eq!(step, Step::Accepted(at));
    }
    for (y, row) in s.finish().iter().enumerate().take(430) {
        assert!(row[..] == after[y * W * 4..(y + 1) * W * 4], "row {y}");
    }
}

/// A page that snaps from section to section: all that two views share is a heading, which
/// stands at the same height in both and differs in its number.
#[test]
fn a_heading_at_the_same_height_in_two_sections_speaks_for_the_report() {
    const W: usize = 320;
    const H: usize = 400;
    let mut data = vec![250; W * 4 * 1600];
    for section in 0..4 {
        let y = section * 372;
        draw(&mut data, W, 10..90, y + 8..y + 20, 500);
        draw(&mut data, W, 90..98, y + 8..y + 20, 501 + section);
        for card in 0..5 {
            let y = y + 40 + card * 60;
            draw(&mut data, W, 10..310, y..y + 10, 600);
            draw(&mut data, W, 10..200, y + 15..y + 50, section * 5 + card);
        }
    }
    let Some(mut s) = Stitcher::new(W, H, 1600) else {
        unreachable!()
    };
    for at in [0, 372, 744, 1116] {
        let frame = &data[at * W * 4..(at + H) * W * 4];
        assert_eq!(s.push(frame, Some(reading(at))), Step::Accepted(at));
    }
    assert_page(&s.finish(), &data);
}

/// A picture comes in while the user scrolls nearly a view on. The few rows that the report
/// leaves in common are the lower edge of a card, and every card has that.
#[test]
fn a_few_rows_that_fit_are_no_match_for_many_that_do() {
    const W: usize = 320;
    const H: usize = 400;
    let mut data = vec![250; W * 4 * 1200];
    for card in 0..15 {
        let y = card * 80;
        draw(&mut data, W, 10..310, y + 10..y + 60, card);
        draw(&mut data, W, 0..W, y + 68..y + 72, 500);
    }
    let Some(mut s) = Stitcher::new(W, H, 1200) else {
        unreachable!()
    };
    assert_eq!(
        offer(&mut s, &data[..H * W * 4], reading(0)),
        Step::Accepted(0)
    );
    let mut late = reading(384);
    late.extent += 80.;
    let step = offer(&mut s, &data[304 * W * 4..(304 + H) * W * 4], late);
    assert_eq!(step, Step::Accepted(304));
    assert_page(&s.finish(), &data);
}

/// A live list: rows that differ in a number only, and one more comes in at the top between
/// two views. The browser moves the page on with it, so the report says one row too much.
#[test]
fn a_new_entry_at_the_top_doubles_no_row_of_the_list() {
    const W: usize = 640;
    const H: usize = 816;
    let mut data = vec![250; W * 4 * 1600];
    for row in 0..1600 / 64 {
        let y = row * 64;
        draw(&mut data, W, 0..W, y..y + 1, 500);
        // Two digits of a number, then words that every row has.
        draw(&mut data, W, 40..48, y + 26..y + 36, 200 + row / 10);
        draw(&mut data, W, 48..56, y + 26..y + 36, 200 + row % 10);
        draw(&mut data, W, 160..600, y + 26..y + 36, 300);
    }
    let Some(mut s) = Stitcher::new(W, H, 1600) else {
        unreachable!()
    };
    for (at, came) in [(0, 0), (267, 0), (533, 64)] {
        let mut g = reading(at + came);
        g.extent += came as f64;
        s.push(&data[at * W * 4..(at + H) * W * 4], Some(g));
    }
    assert_page(&s.finish(), &data);
}

/// Code repeats its lines, so little of it is there only once. A message that pops up over
/// it covers a twentieth of the view: the report is exact and the rest agrees.
#[test]
fn code_with_a_message_over_it_is_not_lost() {
    const W: usize = 640;
    const H: usize = 816;
    let mut data = vec![250; W * 4 * 1600];
    for line in 0..1600 / 20 {
        let which = speckle(700, line, 0)[0] as usize % 5;
        let y = line * 20;
        draw(
            &mut data,
            W,
            40..100 + which * 60,
            y + 5..y + 15,
            800 + which,
        );
    }
    let Some(mut s) = Stitcher::new(W, H, 1700) else {
        unreachable!()
    };
    let mut lost = Vec::new();
    for (n, at) in [0, 267, 533, 784].into_iter().enumerate() {
        let mut view = data[at * W * 4..(at + H) * W * 4].to_vec();
        if n % 2 == 1 {
            draw(&mut view, W, 300..600, 200..260, 900);
        }
        if s.push(&view, Some(reading(at))) != Step::Accepted(at) {
            lost.push(at);
        }
    }
    assert!(lost.is_empty(), "not joined at {lost:?}");
}

/// A page under a header that stays, scrolled by nearly a view: what lay under the header
/// was in no view. That is a lost place, never a picture with those rows wiped.
#[test]
fn rows_that_only_ever_lay_under_a_header_are_not_joined_over() {
    const W: usize = 320;
    const H: usize = 400;
    let mut data = vec![250; W * 4 * 1200];
    for line in 0..1200 / 20 {
        draw(&mut data, W, 20..300, line * 20 + 4..line * 20 + 16, line);
    }
    let Some(mut s) = Stitcher::new(W, H, 1200) else {
        unreachable!()
    };
    // 10 rows of overlap under a header of 56.
    for at in [0, 390] {
        let mut view = data[at * W * 4..(at + H) * W * 4].to_vec();
        view[..56 * W * 4].fill(200);
        draw(&mut view, W, 20..120, 20..36, 900);
        let mut g = reading(at);
        g.parts = vec![Part {
            id: 1,
            x: 0..W as i32,
            y: 0..56,
            media: false,
        }];
        if at > 0 {
            assert_eq!(s.push(&view, Some(g)), Step::Lost);
        } else {
            assert_eq!(s.push(&view, Some(g)), Step::Accepted(0));
        }
    }
}

/// Sections of the same height that differ in their words only, under headings that
/// stick, scrolled by nearly a view. The next section fits the last one, but the report says
/// the page moved by a section more.
#[test]
fn sections_that_look_alike_are_not_left_out() {
    const W: usize = 640;
    const H: usize = 400;
    let mut data = vec![250; W * 4 * 1600];
    for section in 0..5 {
        let top = section * 360;
        draw(&mut data, W, 20..600, top..top + 40, 900);
        for card in 0..4 {
            let y = top + 40 + card * 80;
            draw(&mut data, W, 20..600, y + 6..y + 8, 910 + card);
            draw(&mut data, W, 60..260, y + 30..y + 40, section * 4 + card);
        }
    }
    let Some(mut s) = Stitcher::new(W, H, 1600) else {
        unreachable!()
    };
    for at in [0, 392] {
        let mut view = data[at * W * 4..(at + H) * W * 4].to_vec();
        draw(&mut view, W, 20..600, 0..40, 900);
        let step = offer(&mut s, &view, reading(at));
        assert!(
            matches!(step, Step::Lost) || step == Step::Accepted(at),
            "{at}: {step:?}"
        );
    }
}

/// Text, a wide gap, text, under a header, in two steps that make one view: the second text
/// lies under the header in the last view. That header is not the page.
#[test]
fn a_header_is_never_laid_over_rows_that_only_looked_right() {
    let (w, h) = (640, 1000);
    let mut page = vec![250u8; w * 4 * 3000];
    let rows = [120, 200, 300, 1020, 1040, 1600, 1700];
    for (n, y) in rows.into_iter().enumerate() {
        draw(&mut page, w, 60..500, y..y + 12, n + 1);
    }
    let frame = |at: usize| {
        let mut f = page[at * w * 4..(at + h) * w * 4].to_vec();
        f[..96 * w * 4].fill(200);
        draw(&mut f, w, 20..200, 40..60, 90);
        f
    };
    let guide = |at: usize| Guide {
        position: at as f64,
        extent: 2000.0,
        parts: vec![Part {
            id: 1,
            x: 0..640,
            y: 0..96,
            media: false,
        }],
    };
    let mut s = Stitcher::new(w, h, 3000).unwrap();
    for at in [0, 500, 1000] {
        assert_eq!(offer(&mut s, &frame(at), guide(at)), Step::Accepted(at));
    }
    let rows = s.finish();
    assert!(rows.len() >= 1100);
    for y in 96..1100 {
        let own = &page[y * w * 4..(y + 1) * w * 4];
        assert!(rows[y][..] == *own, "row {y} is not the page's");
    }
}

/// A bubble stood close below where the head is one step later. The new view shows the page
/// there, but over the rim, where a bubble may have its shadow, it has its own head.
#[test]
fn the_head_is_not_put_where_a_bubble_was() {
    let (w, h) = (640, 400);
    let mut page = vec![250u8; w * 4 * 1200];
    for line in 0..60 {
        draw(&mut page, w, 40..620, line * 20..line * 20 + 12, line + 1);
    }
    let part = |id, x, y| Part {
        id,
        x,
        y,
        media: false,
    };
    let mut s = Stitcher::new(w, h, 1200).unwrap();
    for at in [0, 258, 516] {
        let mut frame = page[at * w * 4..(at + h) * w * 4].to_vec();
        frame[..48 * w * 4].fill(200);
        for y in 310..370 {
            frame[(y * w + 540) * 4..(y * w + 600) * 4].fill(30);
        }
        let guide = Guide {
            position: at as f64,
            extent: 800.0,
            parts: vec![part(1, 0..640, 0..48), part(2, 540..600, 310..370)],
        };
        assert_eq!(offer(&mut s, &frame, guide), Step::Accepted(at));
    }
    let rows = s.finish();
    for (y, row) in rows.iter().enumerate().skip(48).take(770) {
        let own = page[y * w * 4..(y + 1) * w * 4].as_chunks::<4>().0;
        for (x, (a, b)) in row.as_chunks::<4>().0.iter().zip(own).enumerate() {
            assert!(a == b, "row {y}, column {x}: {a:?}");
        }
    }
}

/// A feed under a fixed head: posts of three lines, and pictures that take 20 rows until they
/// load.
struct Feed {
    /// Behind which post, and how tall once loaded.
    pictures: [(usize, usize); 2],
    /// How bright the head, the page and an empty picture are.
    paper: [u8; 3],
    /// How many posts differ: those from there on look alike.
    kinds: usize,
}

impl Feed {
    const GREY: [u8; 3] = [200, 250, 240];
    const WHITE: [u8; 3] = [255; 3];
    const W: usize = 640;
    const H: usize = 400;
    const HEAD: usize = 40;
    const POST: usize = 50;

    /// The page with the pictures that have loaded, and where they are.
    fn page(&self, loaded: [bool; 2]) -> (Vec<u8>, Vec<Range<usize>>) {
        let (w, mut data, mut at) = (Self::W, Vec::new(), Vec::new());
        for post in 0..40 {
            let top = data.len() / w / 4;
            data.resize(data.len() + w * 4 * Self::POST, self.paper[1]);
            for line in 0..3 {
                let y = top + 8 + line * 14;
                draw(
                    &mut data,
                    w,
                    60..400,
                    y..y + 9,
                    1 + post.min(self.kinds) * 3 + line,
                );
            }
            for (i, (behind, tall)) in self.pictures.into_iter().enumerate() {
                if behind == post {
                    let top = data.len() / w / 4;
                    let rows = top..top + if loaded[i] { tall } else { 20 };
                    data.resize(rows.end * w * 4, self.paper[2]);
                    if loaded[i] {
                        draw(&mut data, w, 60..500, rows.clone(), 500 + i);
                    }
                    at.push(rows);
                }
            }
        }
        (data, at)
    }

    fn view(&self, loaded: [bool; 2], at: usize) -> (Vec<u8>, Guide) {
        let (page, pictures) = self.page(loaded);
        let stride = Self::W * 4;
        let mut frame = page[at * stride..(at + Self::H) * stride].to_vec();
        frame[..Self::HEAD * stride].fill(self.paper[0]);
        frame[(Self::HEAD - 1) * stride..Self::HEAD * stride].fill(self.paper[0] - 30);
        draw(&mut frame, Self::W, 20..200, 10..30, 900);
        let part = |id, x, y: Range<i32>, media| Part { id, x, y, media };
        let mut parts = vec![part(1, 0..Self::W as i32, 0..Self::HEAD as i32, false)];
        for (i, rows) in pictures.iter().enumerate() {
            let y = rows.start as i32 - at as i32..rows.end as i32 - at as i32;
            if y.end > 0 && y.start < Self::H as i32 {
                parts.push(part(10 + i as u64, 60..500, y, true));
            }
        }
        let guide = Guide {
            position: at as f64,
            extent: (page.len() / stride - Self::H) as f64,
            parts,
        };
        (frame, guide)
    }

    /// The posts of a picture from its second one on, in order; the first is under the head.
    fn posts(rows: &[Box<[u8]>]) -> Vec<usize> {
        let line = |post: usize| {
            let own = (0..340).flat_map(|x| speckle(1 + post * 3, x, 0));
            own.collect::<Vec<u8>>()
        };
        let lines: Vec<Vec<u8>> = (0..40).map(line).collect();
        let post = |row: &[u8]| lines.iter().position(|l| row[60 * 4..400 * 4] == l[..]);
        rows.iter().filter_map(|row| post(row)).collect()
    }

    fn joined(&self, views: &[([bool; 2], usize)]) -> Vec<usize> {
        let mut s = Stitcher::new(Self::W, Self::H, 4000).unwrap();
        for (loaded, at) in views {
            let (frame, guide) = self.view(*loaded, *at);
            let step = offer(&mut s, &frame, guide);
            assert!(matches!(step, Step::Accepted(_)), "{at}: {step:?}");
        }
        let rows = s.finish();
        let head = |row: &[u8]| row[..20 * 4].iter().all(|b| *b == 200);
        let head = rows.iter().rposition(|row| head(row)).unwrap();
        assert!(head < Self::HEAD, "the head is in row {head}");
        Self::posts(&rows)
    }
}

/// A picture loads between two views, and the second begins inside it. The report is right for
/// the page as it is, but the posts below the picture are in the output already, where they were.
#[test]
fn a_view_that_begins_in_a_picture_that_came_doubles_no_post() {
    let feed = Feed {
        pictures: [(4, 220), (20, 320)],
        paper: Feed::GREY,
        kinds: 40,
    };
    // Post 5 was at 270, and is at 470 now.
    let posts = feed.joined(&[([false; 2], 0), ([true; 2], 300), ([true; 2], 430)]);
    assert_eq!(posts, (1..=posts.len()).collect::<Vec<_>>());
    assert!(posts.len() >= 10, "{posts:?}");
}

/// The second view still shows a post above the picture: the cut is above the picture, and the
/// output has it.
#[test]
fn a_picture_that_came_below_a_post_shows_whole() {
    let feed = Feed {
        pictures: [(4, 220), (20, 320)],
        paper: Feed::GREY,
        kinds: 40,
    };
    let views = [([false; 2], 0), ([true; 2], 140), ([true; 2], 300)];
    let posts = feed.joined(&views);
    assert_eq!(posts, (1..=posts.len()).collect::<Vec<_>>());
    let mut s = Stitcher::new(Feed::W, Feed::H, 4000).unwrap();
    for (loaded, at) in views {
        let (frame, guide) = feed.view(loaded, at);
        offer(&mut s, &frame, guide);
    }
    let picture = (60..500)
        .flat_map(|x| speckle(500, x - 60, 100))
        .collect::<Vec<u8>>();
    let rows = s.finish();
    assert!(rows.iter().any(|row| row[60 * 4..500 * 4] == picture[..]));
}

/// A picture loads above the view while the user scrolls on. The browser counts it into the
/// position: by the report alone, the rows that both views show lie under the head.
#[test]
fn a_picture_that_came_above_the_view_is_no_gap() {
    let feed = Feed {
        pictures: [(1, 220), (20, 320)],
        paper: Feed::GREY,
        kinds: 40,
    };
    let mut s = Stitcher::new(Feed::W, Feed::H, 4000).unwrap();
    let (one, two) = ([false; 2], [true, false]);
    for (loaded, at, joined) in [(one, 0, 0), (one, 200, 200), (two, 570, 370)] {
        let (frame, guide) = feed.view(loaded, at);
        assert_eq!(offer(&mut s, &frame, guide), Step::Accepted(joined));
    }
    let posts = Feed::posts(&s.finish());
    assert_eq!(posts, (1..=posts.len()).collect::<Vec<_>>());
}

/// One picture loads above the view, and one in it that pushes all below it out: what is
/// above that one stands where it stood, though the report says that the page moved.
#[test]
fn pictures_that_came_above_and_within_leave_the_view_in_its_place() {
    let feed = Feed {
        pictures: [(1, 220), (8, 320)],
        paper: Feed::GREY,
        kinds: 40,
    };
    let mut s = Stitcher::new(Feed::W, Feed::H, 4000).unwrap();
    let (none, both) = ([false; 2], [true; 2]);
    let views = [
        (none, 0, 0),
        (none, 250, 250),
        (both, 450, 250),
        (both, 600, 400),
    ];
    for (loaded, at, joined) in views {
        let (frame, guide) = feed.view(loaded, at);
        assert_eq!(offer(&mut s, &frame, guide), Step::Accepted(joined));
    }
    let posts = Feed::posts(&s.finish());
    assert_eq!(posts, (1..=posts.len()).collect::<Vec<_>>());
}

/// The page grows by just as much as the user scrolls: what is below the picture shows where
/// it did before. That makes it no bar, and the picture is not cut into its place.
#[test]
fn a_post_pushed_back_to_where_it_was_is_no_bar() {
    let feed = Feed {
        pictures: [(8, 170), (20, 320)],
        paper: Feed::GREY,
        kinds: 40,
    };
    let mut s = Stitcher::new(Feed::W, Feed::H, 4000).unwrap();
    for (loaded, at, joined) in [(false, 150, 0), (true, 300, 150), (true, 420, 270)] {
        let (frame, mut guide) = feed.view([loaded, false], at);
        let top = |post: usize| {
            let above = if post > 8 && loaded { 170 } else { 20 };
            post as i32 * 50 + if post > 8 { above } else { 0 } - at as i32
        };
        let posts = (0..40).filter(|p| top(*p) + 45 > 0 && top(*p) < Feed::H as i32);
        guide.parts.extend(posts.map(|post| Part {
            id: 100 + post as u64,
            x: 20..620,
            y: top(post) + 3..top(post) + 45,
            media: false,
        }));
        assert_eq!(offer(&mut s, &frame, guide), Step::Accepted(joined));
    }
    let posts = Feed::posts(&s.finish());
    assert!(posts.iter().copied().eq(4..4 + posts.len()), "{posts:?}");
}

/// The page grew, and the window shows the place before the one it reports. Its rows join where
/// they fit, but where the next view lies nobody knows by that report: a picture that begins
/// there and text that was there are no agreement.
#[test]
fn a_view_that_was_behind_names_no_place_for_the_next() {
    for paper in [Feed::GREY, Feed::WHITE] {
        let feed = Feed {
            pictures: [(12, 320), (20, 320)],
            paper,
            kinds: 40,
        };
        let mut s = Stitcher::new(Feed::W, Feed::H, 4000).unwrap();
        let (frame, guide) = feed.view([false; 2], 0);
        assert_eq!(offer(&mut s, &frame, guide), Step::Accepted(0));
        let ((late, _), (_, ahead)) = (feed.view([true; 2], 150), feed.view([true; 2], 280));
        assert_eq!(offer(&mut s, &late, ahead), Step::Accepted(150));
        let (frame, guide) = feed.view([true; 2], 610);
        assert_eq!(offer(&mut s, &frame, guide), Step::Lost);
        for at in [430, 610, 800] {
            let (frame, guide) = feed.view([true; 2], at);
            assert_eq!(offer(&mut s, &frame, guide), Step::Accepted(at));
        }
        let posts = Feed::posts(&s.finish());
        assert!(posts.iter().copied().eq(1..=posts.len()), "{posts:?}");
    }
}

/// Between the first view and the second a picture came, and the second adds no row: the output is
/// from before the picture. By the third the page moved out of what the first shows. Its growth
/// counted twice names a place where posts that look alike fit.
#[test]
fn a_view_that_adds_no_row_leaves_the_growth_to_the_next() {
    let feed = Feed {
        pictures: [(2, 220), (20, 320)],
        paper: Feed::GREY,
        kinds: 5,
    };
    let (none, one) = ([false; 2], [true, false]);
    let mut s = Stitcher::new(Feed::W, Feed::H, 4000).unwrap();
    for (loaded, at, step) in [
        (none, 0, Step::Accepted(0)),
        (one, 100, Step::Accepted(0)),
        (one, 600, Step::Lost),
    ] {
        let (frame, guide) = feed.view(loaded, at);
        assert_eq!(offer(&mut s, &frame, guide), step, "at {at}");
    }
}

/// The lines of a table stand where they stood when a step is as long as some rows, and beside
/// the text there is nothing but them and a bubble that the report names. That is no panel: it
/// would show once, and the lines would end at the text from then on.
#[test]
fn a_bubble_over_the_lines_of_a_table_is_no_panel() {
    const W: usize = 640;
    const H: usize = 400;
    let mut page = vec![250; W * 4 * 1200];
    for row in 0..30 {
        draw(&mut page, W, 60..420, row * 40 + 10..row * 40 + 22, row);
        page[(row * 40 + 39) * W * 4..][60 * 4..600 * 4].fill(120);
    }
    let mut s = Stitcher::new(W, H, 4000).unwrap();
    for at in (0..=720).step_by(120) {
        let mut frame = page[at * W * 4..(at + H) * W * 4].to_vec();
        draw(&mut frame, W, 560..620, 300..370, 500);
        let mut guide = reading(at);
        guide.parts.push(Part {
            id: 1,
            x: 560..620,
            y: 300..370,
            media: false,
        });
        assert_eq!(offer(&mut s, &frame, guide), Step::Accepted(at));
    }
    // The bubble stays where the last view has it.
    let rows = s.finish();
    assert_page(&rows[..720 + 280], &page);
}

/// The report had the picture before the window did: that view still has posts there. The next
/// one shows the picture, and that is not the same picture at a later moment.
#[test]
fn posts_where_only_the_report_had_a_picture_speak_against_it() {
    for paper in [Feed::GREY, Feed::WHITE] {
        let feed = Feed {
            pictures: [(8, 380), (20, 320)],
            paper,
            kinds: 40,
        };
        let mut s = Stitcher::new(Feed::W, Feed::H, 4000).unwrap();
        let (none, both) = ([false; 2], [true; 2]);
        let (frame, guide) = feed.view(none, 0);
        assert_eq!(offer(&mut s, &frame, guide), Step::Accepted(0));
        let ((late, _), (_, ahead)) = (feed.view(none, 150), feed.view(both, 150));
        s.stood(Stood::Moment);
        assert_eq!(s.push(&late, Some(ahead)), Step::Accepted(150));
        let (frame, guide) = feed.view(both, 420);
        assert_eq!(offer(&mut s, &frame, guide), Step::Lost);
        for at in [300, 420, 700] {
            let (frame, guide) = feed.view(both, at);
            assert_eq!(offer(&mut s, &frame, guide), Step::Accepted(at));
        }
        let posts = Feed::posts(&s.finish());
        assert!(posts.iter().copied().eq(1..=posts.len()), "{posts:?}");
    }
}

/// The report is behind the window, and the view shows nothing but blank paper where the last
/// one had text. Blank paper is no agreement, and text that is gone speaks against the report,
/// though the paper of the head stands still.
#[test]
fn blank_paper_where_text_was_is_no_agreement() {
    let feed = Feed {
        pictures: [(7, 900), (20, 320)],
        paper: Feed::WHITE,
        kinds: 40,
    };
    let (frame, guide) = feed.view([true, false], 0);
    // The picture has its height, and nothing in it.
    let bare = |at: usize| {
        let (mut frame, mut guide) = feed.view([true, false], at);
        let stride = Feed::W * 4;
        let from = 400_usize.saturating_sub(at).max(Feed::HEAD);
        frame[from.min(Feed::H) * stride..].fill(255);
        guide.parts.truncate(1);
        (frame, guide)
    };
    let mut s = Stitcher::new(Feed::W, Feed::H, 4000).unwrap();
    assert_eq!(offer(&mut s, &frame, guide), Step::Accepted(0));
    let ((ahead, _), (_, report)) = (bare(400), bare(200));
    assert_eq!(offer(&mut s, &ahead, report), Step::Lost);
}

/// Any hand on any such feed: pictures load whenever they like, the user scrolls on and back.
#[test]
fn pictures_that_load_between_views_double_no_post() {
    let set = std::env::var("FEEDS").ok().and_then(|n| n.parse().ok());
    let (mut joined, mut lost, mut short, mut behind) = (0, 0, 0, 0);
    for seed in 0..set.unwrap_or(40_u64) {
        let mut state = (seed + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut below = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 20) as usize % n
        };
        let feed = Feed {
            pictures: [
                (2 + below(8), 60 + below(400)),
                (11 + below(9), 60 + below(400)),
            ],
            paper: [Feed::GREY, Feed::WHITE][below(2)],
            kinds: 40,
        };
        let (mut loaded, mut at) = ([false; 2], 0);
        let mut shown = (loaded, at);
        let mut s = Stitcher::new(Feed::W, Feed::H, 6000).unwrap();
        let mut reach = 0;
        for step in 0..12 {
            let (before, pictures) = feed.page(loaded);
            for i in 0..2 {
                let near = pictures[i].start < at + Feed::H + 100;
                if !loaded[i] && near && below(3) == 0 {
                    loaded[i] = true;
                    // The browser holds the view in its place when something above it loads.
                    if pictures[i].start < at && below(2) == 0 {
                        at += feed.pictures[i].1 - 20;
                    }
                }
            }
            let most = before.len() / Feed::W / 4 - Feed::H;
            let (frame, guide) = feed.view(loaded, at.min(most));
            // A slow window still shows where it was, with what has loaded or without.
            if step > 0 && below(4) == 0 {
                let late = [loaded, shown.0][below(2)];
                let (late, _) = feed.view(late, shown.1);
                if below(2) == 0 {
                    s.stood(Stood::Moment);
                }
                if let Step::Accepted(off) = s.push(&late, Some(guide.clone())) {
                    (behind, reach) = (behind + 1, reach.max(off));
                }
            }
            shown = (loaded, at.min(most));
            match offer(&mut s, &frame, guide) {
                Step::Accepted(off) => (joined, reach) = (joined + 1, reach.max(off)),
                Step::Lost => lost += 1,
                other => panic!("feed {seed} at {at}: {other:?}"),
            }
            at = if below(4) == 0 {
                at.saturating_sub(40 + below(260))
            } else {
                (at + 30 + below(320)).min(most)
            };
        }
        let posts = Feed::posts(&s.finish());
        let whole = posts.iter().copied().eq(1..=posts.len());
        assert!(whole, "feed {seed}: {posts:?}");
        short += usize::from(posts.len() * Feed::POST + 200 < reach);
    }
    println!("{joined} views joined and {behind} late ones, {lost} lost, {short} short");
    assert!(joined > lost);
}

/// A column of cards that stands still beside the page, as X shows one: a list at its top,
/// and a clipped box under it whose last row the report gives past the column's end. That row
/// begins in the lower half, but it is no bar at the foot of the view, and the box above it
/// no header: nothing of the page lies under either.
#[test]
fn cards_in_a_column_that_stands_still_hide_nothing_of_the_page() {
    let (w, h, total, step) = (160usize, 90usize, 390usize, 15usize);
    let st = w * 4;
    let mut data = page(w, total);
    for row in data.chunks_mut(st) {
        row[96 * 4..].fill(255);
    }
    let cards = page(w, 60);
    let fixed = |f: &mut [u8]| {
        for r in 0..60 {
            f[r * st + 96 * 4..(r + 1) * st].copy_from_slice(&cards[r * st..r * st + 64 * 4]);
        }
    };
    let mut truth = data.clone();
    fixed(&mut truth);
    let mut s = Stitcher::new(w, h, 1000).expect("a stitcher");
    for off in (0..=total - h).step_by(step) {
        let mut f = data[off * st..(off + h) * st].to_vec();
        fixed(&mut f);
        let mut g = reading(off);
        let part = |id, y| Part {
            id,
            x: 96..160,
            y,
            media: false,
        };
        g.parts.extend([
            part(1, 0..60),
            part(2, 2..30),
            part(3, 32..60),
            part(4, 48..66),
        ]);
        assert_eq!(s.push(&f, Some(g)), Step::Accepted(off), "at {off}");
    }
    let rows = s.finish();
    assert_eq!(rows.len(), total);
    for (y, row) in rows.iter().enumerate() {
        assert_eq!(row.as_ref(), &truth[y * st..(y + 1) * st], "row {y}");
    }
}
