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
        s.push(
            &data[actual * 16..(actual + 20) * 16],
            Some(reading(reported)),
        )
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
/// besides its one place in the first view (upper half) or in the last (lower half).
fn generated(scale: usize, bits: usize, steps: &[usize]) -> usize {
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
    let mut left = 0;
    for (y, (row, own)) in rows.iter().zip(truth.chunks_exact(stride)).enumerate() {
        for (a, b) in row.as_chunks::<4>().0.iter().zip(own.as_chunks::<4>().0) {
            if a == b || (b[0] == 9 && a[1..] == b[1..]) {
                continue;
            }
            let stands = fixed.iter().any(|p| p.id as u8 == a[0]) || *a == [91; 4];
            let floats = a[0] == 8 || (228..240).contains(&a[0]);
            assert!(
                stands || floats,
                "scale {scale}/4 layout {bits} steps {steps:?} row {y}: {a:?}, not {b:?}"
            );
            left += 1;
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
                // A step of a third of the view, as Facet's own, shows every place clear.
                if i == 0 {
                    assert_eq!(left, 0, "scale {scale}/4 layout {bits}");
                }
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
            s.push(&new.view(off), Some(reading(off))),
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
        assert_eq!(s.push(&sheet.view(off), Some(g)), Step::Accepted(off));
    }
    assert!(s.finish().concat() == sheet.body);
}

#[test]
fn a_window_late_with_its_picture_is_waited_for() {
    let sheet = Sheet::new(800, 240);
    let mut s = Stitcher::new(W, 240, 5000).expect("a stitcher");
    for (shows, said, late) in [
        (0, 0, false),
        (80, 80, false),
        // It stands still while the page has gone on.
        (82, 160, true),
        (82, 160, true),
        (160, 160, false),
        (240, 240, false),
    ] {
        assert_eq!(
            s.push(&sheet.view(shows), Some(reading(said))),
            Step::Accepted(shows)
        );
        assert_eq!(s.late(), late, "{shows} at {said}");
    }
    assert!(s.finish().concat() == sheet.body[..480 * W * 4]);
}

#[test]
fn a_flat_stretch_taller_than_the_view_goes_by_the_report() {
    let mut sheet = Sheet::new(900, 200);
    fill(&mut sheet.body, 0..W, 250..650, 60);
    let picture = sheet.run(
        &[0, 70, 140, 210, 280, 350, 420, 490, 560, 630, 700],
        |_, _, _| {},
    );
    assert!(picture == sheet.body);
}

#[test]
fn text_over_a_background_that_stands_still_goes_by_the_report() {
    let sheet = Sheet::new(700, 240);
    let mix = |off: usize| {
        let mut f = sheet.view(off);
        for (i, px) in f.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            // Rows of blocks for text, over a pattern of the view's own.
            let (x, y) = (i % W, i / W);
            let ink = ((x / 8 + (y + off) / 12 * 31) as u32).wrapping_mul(2_654_435_761) >> 28 < 6;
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
    assert_eq!(s.push(&sheet.view(0), Some(reading(80))), Step::Lost);
    assert_eq!(
        s.push(&sheet.view(80), Some(reading(80))),
        Step::Accepted(80)
    );
    assert!(s.finish().concat() == sheet.body[..320 * W * 4]);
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
