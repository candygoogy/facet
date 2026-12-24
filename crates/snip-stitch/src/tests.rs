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
fn contradictory_pixel_anywhere_blocks_even_a_reported_step() {
    let data = page(5, 32);
    for i in 0..5 * 8 * 4 {
        let Some(mut s) = Stitcher::new(5, 16, 32) else {
            unreachable!()
        };
        s.push(&data[..320], Some(reading(0)));
        let mut bad = data[160..480].to_vec();
        bad[i] ^= 1;
        assert_eq!(s.push(&bad, Some(reading(8))), Step::Lost);
        assert!(s.finish().is_empty());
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
    assert_eq!(offer(3, 3), Step::Lost);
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
fn partial_video_is_replaced_as_a_unit_or_withheld() {
    let data = page(4, 60);
    for finish_early in [false, true] {
        let Some(mut s) = Stitcher::new(4, 24, 60) else {
            unreachable!()
        };
        for y in [0, 8, 16] {
            let mut g = reading(y);
            let mut frame = data[y * 16..(y + 24) * 16].to_vec();
            if y > 0 {
                g.parts.push(Part {
                    id: 1,
                    x: 1..3,
                    y: 26 - y as i32..38 - y as i32,
                    media: true,
                });
                if y == 8 {
                    for r in 18..24 {
                        frame[r * 16 + 4..r * 16 + 12].fill(42);
                    }
                }
            }
            assert_eq!(s.push(&frame, Some(g)), Step::Accepted(y));
            if y == 8 {
                assert_eq!(s.pending_media(), &[(1, 26)]);
            } else {
                assert!(s.pending_media().is_empty());
            }
            if finish_early && y == 8 {
                break;
            }
        }
        let count = if finish_early { 26 } else { 40 };
        s.accept_pending();
        let (rows, cut) = s.finish_with_cut();
        assert_eq!(cut, if finish_early { 6 } else { 0 });
        assert_eq!(rows.concat(), data[..count * 16]);
    }
}

#[test]
fn newly_reported_clipped_media_cannot_hide_a_placeholder() {
    let data = page(4, 64);
    let Some(mut s) = Stitcher::new(4, 20, 64) else {
        unreachable!()
    };
    for y in [0, 8, 16, 24, 32, 40] {
        let mut g = reading(y);
        let mut frame = data[y * 16..(y + 20) * 16].to_vec();
        if y < 24 {
            for r in 21..(y + 20).min(30) {
                frame[(r - y) * 16..(r - y) * 16 + 8].fill(42);
            }
        } else if y == 24 {
            g.parts.push(Part {
                id: 1,
                x: 0..2,
                y: -3..6,
                media: true,
            });
        }
        s.push(&frame, Some(g));
    }
    assert_eq!(s.finish().len(), 21);
}

#[test]
fn newly_reported_clipped_video_between_two_bars_cannot_be_spliced() {
    let data = page(4, 64);
    let Some(mut s) = Stitcher::new(4, 20, 64) else {
        unreachable!()
    };
    for y in [0, 8, 18, 28] {
        let mut frame = data[y * 16..(y + 20) * 16].to_vec();
        let mut g = reading(y);
        for (id, rows) in [(1, 0..3), (2, 16..20)] {
            g.parts.push(Part {
                id,
                x: 0..4,
                y: rows.clone(),
                media: false,
            });
            frame[rows.start as usize * 16..rows.end as usize * 16].fill(7);
        }
        if y == 8 || y == 18 {
            g.parts.push(Part {
                id: 3,
                x: 0..2,
                y: 20 - y as i32..27 - y as i32,
                media: true,
            });
            for r in 20.max(y + 3)..27.min(y + 16) {
                frame[(r - y) * 16..(r - y) * 16 + 8].fill(y as u8);
            }
        }
        s.push(&frame, Some(g));
    }
    assert_eq!(s.finish().len(), 20);
}

#[test]
fn sticky_side_and_header_appear_once() {
    let mut data = page(8, 64);
    for row in data.as_chunks_mut::<32>().0.iter_mut().skip(2) {
        row[..8].fill(0);
    }
    let mut first = data[..32 * 24].to_vec();
    for row in first.as_chunks_mut::<32>().0.iter_mut().skip(2).take(18) {
        row[..8].fill(222);
    }
    let Some(mut s) = Stitcher::new(8, 24, 64) else {
        unreachable!()
    };
    for off in [0, 10, 20, 30, 40] {
        let mut frame = data[off * 32..(off + 24) * 32].to_vec();
        frame[..64].copy_from_slice(&first[..64]);
        for r in 2..24 {
            frame[r * 32..r * 32 + 8].copy_from_slice(&first[r * 32..r * 32 + 8]);
        }
        let mut g = reading(off);
        let y = 40 - off as i32;
        g.parts = vec![
            Part {
                id: 1,
                x: 0..8,
                y: 0..2,
                media: false,
            },
            Part {
                id: 2,
                x: 0..2,
                y: 2..20,
                media: false,
            },
            Part {
                id: 3,
                x: 2..8,
                y: y - 40..y + 24,
                media: false,
            },
        ];
        let expected = if off + 24 == 64 {
            Step::Limit
        } else {
            Step::Accepted(off)
        };
        assert_eq!(s.push(&frame, Some(g)), expected);
    }
    data[..first.len()].copy_from_slice(&first);
    assert_eq!(s.finish().concat(), data);
}

#[test]
fn growth_and_a_change_of_source_are_terminal() {
    let data = page(4, 40);
    let Some(mut s) = Stitcher::new(4, 20, 40) else {
        unreachable!()
    };
    s.push(&data[..320], Some(reading(0)));
    s.push(&data[160..480], Some(reading(10)));
    let mut grown = reading(20);
    grown.extent += 10.;
    assert_eq!(s.push(&data[320..], Some(grown)), Step::Invalid);
    assert_eq!(s.push(&data[320..], None), Step::Invalid);
    assert_eq!(s.finish().concat(), data[..480]);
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
fn a_shorter_overlap_cannot_hide_a_contradicted_row() {
    let data = page(4, 64);
    let Some(mut s) = Stitcher::new(4, 20, 64) else {
        unreachable!()
    };
    s.push(&data[..320], Some(reading(0)));
    let mut dirty = data[8 * 16..28 * 16].to_vec();
    dirty[16 * 16 + 3] ^= 1;
    assert_eq!(s.push(&dirty, Some(reading(8))), Step::Accepted(8));
    for y in [16, 20, 25] {
        assert_eq!(
            s.push(&data[y * 16..(y + 20) * 16], Some(reading(y))),
            Step::Lost
        );
    }
    assert_eq!(s.finish().concat(), data[..24 * 16]);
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
fn a_side_border_may_round_outward_but_must_be_stationary() {
    for change in [false, true] {
        let mut data = page(8, 48);
        for row in data.as_chunks_mut::<32>().0 {
            row[..12].fill(0);
        }
        let Some(mut st) = Stitcher::new(8, 24, 64) else {
            unreachable!()
        };
        for y in [0, 8, 16, 24] {
            let mut g = reading(y);
            g.parts.push(Part {
                id: 1,
                x: 0..2,
                y: 0..10,
                media: false,
            });
            g.parts.push(Part {
                id: 2,
                x: 3..8,
                y: 20 - y as i32..24 - y as i32,
                media: false,
            });
            let mut f = data[y * 32..(y + 24) * 32].to_vec();
            for r in 0..10 {
                f[r * 32..r * 32 + 12].fill(30 + r as u8);
            }
            if y == 0 {
                data[..24 * 32].copy_from_slice(&f);
            }
            if y == 8 && change {
                f[8] ^= 1;
            }
            let step = st.push(&f, Some(g));
            if y == 8 && change {
                assert_eq!(step, Step::Lost);
                break;
            }
            assert_eq!(step, Step::Accepted(y));
        }
        if !change {
            assert_eq!(st.finish().concat(), data);
        }
    }
}

#[test]
fn motion_must_stay_inside_the_reported_media_or_discarded_header() {
    let a = page(8, 24);
    let Some(mut st) = Stitcher::new(8, 24, 64) else {
        unreachable!()
    };
    let mut g = reading(0);
    g.parts = vec![
        Part {
            id: 1,
            x: 0..8,
            y: 0..5,
            media: false,
        },
        Part {
            id: 2,
            x: 2..6,
            y: 10..22,
            media: true,
        },
    ];
    let mut b = a.clone();
    b[4] ^= 1;
    assert!(!st.same_content(&a, &b, &g));
    st.push(&a, Some(g.clone()));
    g.position = 8.;
    g.parts[1].y = 2..14;
    b[9 * 32 + 12] ^= 1;
    assert!(st.same_content(&a, &b, &g));
    b[14 * 32 + 12] ^= 1;
    assert!(!st.same_content(&a, &b, &g));
    b[14 * 32 + 12] ^= 1;
    g.parts[0].id = 3;
    assert!(!st.same_content(&a, &b, &g));
}

#[test]
fn dropping_a_panel_must_not_repeat_an_icon_below_the_overlap() {
    // At 16 the old icon still contradicts row 19. At 24 it is gone
    // and only the missing panel tells us not to append a second icon.
    for (last, kept) in [(16, 19), (24, 32)] {
        let mut data = page(8, 48);
        for row in data.as_chunks_mut::<32>().0 {
            row[..8].fill(0);
        }
        let Some(mut st) = Stitcher::new(8, 24, 64) else {
            unreachable!()
        };
        for y in [0, 8, last] {
            let mut g = reading(y);
            if y != last {
                g.parts.push(Part {
                    id: 1,
                    x: 0..2,
                    y: 0..24,
                    media: false,
                });
            }
            g.parts.push(Part {
                id: 2,
                x: 3..8,
                y: 20 - y as i32..28 - y as i32,
                media: false,
            });
            let mut f = data[y * 32..(y + 24) * 32].to_vec();
            f[19 * 32] = 9;
            let step = st.push(&f, Some(g));
            assert_eq!(
                step,
                if y == last {
                    Step::Lost
                } else {
                    Step::Accepted(y)
                }
            );
        }
        data[19 * 32] = 9;
        assert_eq!(st.finish().concat(), data[..kept * 32]);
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

#[test]
fn a_single_top_row_can_be_a_conflict_not_a_bar() {
    let data = page(8, 40);
    let Some(mut st) = Stitcher::new(8, 24, 64) else {
        unreachable!()
    };
    st.push(&data[..24 * 32], Some(reading(0)));
    let mut f = data[8 * 32..32 * 32].to_vec();
    f[..32].copy_from_slice(&data[..32]);
    assert_eq!(st.push(&f, Some(reading(8))), Step::Lost);
    assert!(st.finish().is_empty());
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

#[test]
fn rv_blank_image_is_kept_once_the_wait_expires() {
    for top in [1000, 1800] {
        let mut data = page(10, 2000);
        for row in data.as_chunks_mut::<40>().0.iter_mut().skip(top).take(50) {
            row[4..12].fill(42);
        }
        let Some(mut s) = Stitcher::new(10, 300, 3000) else {
            unreachable!()
        };
        let mut waited = 0;
        for off in (0..=1700).step_by(100) {
            let mut g = reading(off);
            let y = top as i32 - off as i32;
            if y < 300 && y + 50 > 0 {
                g.parts.push(Part {
                    id: 1,
                    x: 1..3,
                    y: y..y + 50,
                    media: true,
                });
            }
            assert_eq!(
                s.push(&data[off * 40..(off + 300) * 40], Some(g)),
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
fn a_fixed_image_must_keep_its_pixels_identity_and_bounds() {
    for change in 0..6 {
        let data = page(8, 50);
        let mut truth = data.clone();
        let Some(mut s) = Stitcher::new(8, 24, 80) else {
            unreachable!()
        };
        for off in [0, 6, 12] {
            let mut g = reading(off);
            let mut f = data[off * 32..(off + 24) * 32].to_vec();
            let y = if off == 12 && change == 1 { 2 } else { 8 };
            if off != 12 || change != 3 {
                g.parts.push(Part {
                    id: if (off == 12 && change == 2) || (off == 6 && change == 5) {
                        2
                    } else {
                        1
                    },
                    x: 1..4,
                    y: y..y + 3,
                    media: true,
                });
                for r in y..y + 3 {
                    let i = r as usize * 32 + 4;
                    f[i..i + 12].fill(42);
                    f[i] = if off == 12 && change == 0 { 31 } else { 30 };
                }
            }
            if off == 12 && change == 4 {
                g.parts[0].x = 2..5;
            }
            let step = s.push(&f, Some(g));
            if off == 6 && change == 5 {
                assert_eq!(step, Step::Lost);
                break;
            }
            if off == 0 {
                truth[..f.len()].copy_from_slice(&f);
            }
            if off == 12 {
                assert_eq!(step, Step::Lost);
            } else {
                assert_eq!(step, Step::Accepted(off));
            }
        }
        let kept = if change == 5 { 0 } else { 30 };
        assert_eq!(s.finish().concat(), truth[..kept * 32]);
    }
}

// The oracle renders in page coordinates. The input independently paints
// the same decorations in viewport coordinates on every exposure.
fn generated(scale: usize, bits: usize, steps: &[usize]) -> (bool, usize) {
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
    decorate(&mut truth);
    let Some(mut stitch) = Stitcher::new(w, h, total + 1) else {
        unreachable!()
    };
    let mut off = 0;
    let mut i = 0;
    let complete = loop {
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
        if step == Step::Lost {
            break false;
        }
        assert_eq!(step, Step::Accepted(off));
        if off + h == total {
            break true;
        }
        off = (off + px(steps[i % steps.len()])).min(total - h);
        i += 1;
    };
    let (rows, cut) = stitch.finish_with_cut();
    if !rows.is_empty() && floating(rows.len() + cut - h) {
        paint_bubble(&mut truth[(rows.len() + cut - h) * stride..]);
    }
    let expected = total - if footer { px(12) } else { 0 };
    for (y, r) in rows.iter().enumerate() {
        assert!(
            y < expected && r.as_ref() == &truth[y * stride..(y + 1) * stride],
            "scale {scale}/4 layout {bits} steps {steps:?} row {y}"
        );
    }
    if complete {
        assert_eq!(
            rows.len(),
            expected,
            "scale {scale}/4 layout {bits} steps {steps:?}"
        );
        assert_eq!(cut, total - expected);
    }
    (complete, rows.len())
}

#[test]
fn a_short_move_must_not_extend_the_footer_into_the_side_panel() {
    for scale in [4, 5, 6, 8] {
        let (complete, _) = generated(scale, 1 | 4 | 64, &[9, 30, 17, 27]);
        assert!(complete);
    }
}

#[test]
fn generated_layouts_keep_only_oracle_rows() {
    let mut count = 0;
    let mut refused = 0;
    let mut rows = 0;
    for scale in [4, 5, 6, 8] {
        for bits in 0..64 {
            for steps in [&[23][..], &[9, 30, 17, 27], &[37, 11, 26], &[48, 35]] {
                let (complete, n) = generated(scale, bits, steps);
                count += 1;
                refused += usize::from(!complete);
                rows += n;
                if bits & 32 == 0 && bits & 4 == 0 && steps[0] == 23 {
                    assert!(complete);
                }
            }
        }
    }
    println!("{count} layouts, {refused} refusals, {rows} rows verified");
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
fn generated_floating_and_clipped_parts() {
    let mut counts = [0; 4];
    let mut verified = 0;
    for scale in [4, 5, 6, 8] {
        for (case, bits) in [128, 256, 512, 1024 | 1 | 2 | 8].into_iter().enumerate() {
            for steps in [&[23][..], &[9, 30, 17, 27], &[27], &[28, 21, 12]] {
                let (complete, n) = generated(scale, bits, steps);
                counts[case] += usize::from(complete);
                verified += n;
            }
        }
    }
    println!("bottoms per 16 layouts {counts:?}, {verified} rows verified");
    assert_eq!(counts, [16; 4]);
}

#[test]
fn the_last_bubble_survives_short_steps_and_a_refused_frame() {
    let source = page(10, 64);
    for limit in [34, 64] {
        let Some(mut stitch) = Stitcher::new(10, 24, limit) else {
            unreachable!()
        };
        let mut truth = Vec::new();
        for off in [0, 7, 8, 12] {
            let mut frame = source[off * 40..(off + 24) * 40].to_vec();
            for y in 17..22 {
                frame[y * 40 + 24..y * 40 + 36].fill(y as u8);
            }
            let mut g = reading(off);
            g.parts.push(Part {
                id: 1,
                x: 6..9,
                y: 17..22,
                media: true,
            });
            if off == 12 && limit == 64 {
                frame[18 * 40 + 24] ^= 1;
            }
            let step = stitch.push(&frame, Some(g));
            if off == 12 {
                assert_eq!(step, if limit == 64 { Step::Lost } else { Step::Limit });
            } else {
                assert_eq!(step, Step::Accepted(off));
                truth = source[..off * 40].to_vec();
                truth.extend_from_slice(&frame);
            }
        }
        assert_eq!(stitch.finish().concat(), truth);
    }
}

#[test]
fn clipping_never_hides_a_conflict_beside_or_below_the_box() {
    let data = page(8, 40);
    for (x, y) in [(0, 1), (7, 2), (3, 5), (4, 6)] {
        let Some(mut stitch) = Stitcher::new(8, 24, 64) else {
            unreachable!()
        };
        for off in [0, 8] {
            let mut g = reading(off);
            g.parts.push(Part {
                id: 1,
                x: 1..7,
                y: 4 - off as i32..14 - off as i32,
                media: false,
            });
            let mut f = data[off * 32..(off + 24) * 32].to_vec();
            if off != 0 {
                f[(y * 8 + x) * 4] ^= 1;
                assert_eq!(stitch.push(&f, Some(g)), Step::Lost);
            } else {
                assert_eq!(stitch.push(&f, Some(g)), Step::Accepted(0));
            }
        }
        assert!(stitch.finish().is_empty());
    }
}

#[test]
fn generated_shadows_and_footer_icons() {
    let mut counts = [0; 3];
    let mut verified = 0;
    for scale in [4, 5, 6, 8] {
        for (case, bits) in [2048, 4096, 2048 | 4096].into_iter().enumerate() {
            for steps in [&[23][..], &[9, 30, 17, 27], &[27], &[28, 21, 12]] {
                let (complete, n) = generated(scale, bits | 128, steps);
                counts[case] += usize::from(complete);
                verified += n;
            }
        }
    }
    println!("shadow, icons, both per 16 layouts {counts:?}, {verified} rows verified");
    assert_eq!(counts, [16; 3]);
}

fn bubble_frame(off: usize) -> (Vec<u8>, Guide) {
    let mut f = page(48, 240)[off * 192..(off + 80) * 192].to_vec();
    let mut g = reading(off);
    for row in &mut f.as_chunks_mut::<192>().0[60..70] {
        row[38 * 4..46 * 4].fill(9);
    }
    g.parts.push(Part {
        id: 1,
        x: 38..46,
        y: 60..70,
        media: true,
    });
    (f, g)
}

#[test]
fn an_icon_beside_a_bubble_may_load_but_a_covered_one_must_wait() {
    for (left, solid) in [(4, false), (4, true), (36, false)] {
        let Some(mut stitch) = Stitcher::new(48, 80, 240) else {
            unreachable!()
        };
        let mut expected = Vec::new();
        for off in [0, 27] {
            let (mut f, mut g) = bubble_frame(off);
            // The first exposure is incomplete. Only the second has the loaded picture.
            let y = 45 + 27 - off..72 + 27 - off;
            for r in y.start..y.end.min(80) {
                if left == 4 {
                    f[r * 192 + 16..r * 192 + 48].fill(if solid { 42 } else { r as u8 });
                }
            }
            g.parts.push(Part {
                id: 2,
                x: left..left + 8,
                y: y.start as i32..y.end as i32,
                media: true,
            });
            assert_eq!(stitch.push(&f, Some(g)), Step::Accepted(off));
            if off != 0 {
                assert_eq!(stitch.pending_media().is_empty(), left == 4 && !solid);
                expected = page(48, off);
                expected.extend_from_slice(&f);
            }
        }
        stitch.accept_pending();
        assert_eq!(stitch.pending_media().is_empty(), left == 4);
        let (rows, cut) = stitch.finish_with_cut();
        assert_eq!(cut, if left == 4 { 0 } else { 35 });
        assert!(rows.concat() == expected[..rows.len() * 192]);
    }
}

#[test]
fn a_new_bubble_cannot_split_a_box_leaving_the_top() {
    let Some(mut stitch) = Stitcher::new(48, 80, 240) else {
        unreachable!()
    };
    for off in [0, 24] {
        let (mut f, mut g) = bubble_frame(off);
        for y in 4_usize.saturating_sub(off)..75 - off {
            f[y * 192 + 8..y * 192 + 136].fill(100 + off as u8);
        }
        g.parts.push(Part {
            id: 5,
            x: 2..34,
            y: 4 - off as i32..76 - off as i32,
            media: false,
        });
        assert_eq!(
            stitch.push(&f, Some(g)),
            if off == 0 {
                Step::Accepted(0)
            } else {
                Step::Lost
            }
        );
    }
    assert!(stitch.finish().is_empty());
}

#[test]
fn a_shadow_cannot_hide_a_contradiction() {
    for x in [1, 31, 40] {
        let Some(mut stitch) = Stitcher::new(48, 80, 240) else {
            unreachable!()
        };
        for off in [0, 24] {
            let (mut f, g) = bubble_frame(off);
            for (r, row) in f.as_chunks_mut::<192>().0.iter_mut().enumerate() {
                if r < 60 {
                    row[28 * 4..].fill(250);
                }
                if (54..60).contains(&r) {
                    row[36 * 4..47 * 4].fill(180);
                }
            }
            if off != 0 {
                f[(56 - off) * 192 + x * 4] ^= 1;
            }
            assert_eq!(
                stitch.push(&f, Some(g)),
                if off == 0 {
                    Step::Accepted(0)
                } else {
                    Step::Lost
                }
            );
        }
        assert!(stitch.finish().is_empty());
    }
}

#[test]
fn neither_a_long_step_nor_an_image_can_repaint_a_clipped_box() {
    let mut accepted = Vec::new();
    for bottom in [70, 90] {
        let Some(mut stitch) = Stitcher::new(48, 80, 240) else {
            unreachable!()
        };
        for off in [0, 40] {
            let mut f = page(48, 240)[off * 192..(off + 80) * 192].to_vec();
            let mut g = reading(off);
            g.parts.push(Part {
                id: 1,
                x: 2..30,
                y: 30 - off as i32..bottom - off as i32,
                media: false,
            });
            if bottom == 70 {
                g.parts.push(Part {
                    id: 2,
                    x: 3..16,
                    y: 55 - off as i32..75 - off as i32,
                    media: true,
                });
            }
            if off != 0 {
                f[(bottom as usize - off - 3) * 192 + 16] ^= 1;
                accepted.push(stitch.push(&f, Some(g)));
            } else {
                assert_eq!(stitch.push(&f, Some(g)), Step::Accepted(0));
            }
        }
    }
    assert_eq!(accepted, [Step::Lost; 2]);
}

#[test]
fn vanished_floating_picture_behind_clipped_media_leaves_no_stale_pixels() {
    // Rebuilds the short T6 reproducer (offsets 0, 39, 67) at both viewport heights.
    let mut data = page(48, 147);
    for px in data.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let moving = [
        (20u64, 14..37, 80..123, true),
        (21, 4..27, 58..115, true),
        (22, 1..19, 82..147, false),
    ];
    for trim in 0..=1 {
        let h = 80 - trim;
        let Some(mut stitch) = Stitcher::new(48, h, 1000) else {
            unreachable!()
        };
        for off in [0usize, 39, 67] {
            let mut frame = data[off * 192..(off + h) * 192].to_vec();
            let mut g = Guide {
                position: off as f64,
                extent: 67.0,
                parts: Vec::new(),
            };
            for (id, x, y, media) in &moving {
                if y.start < (off + h) as i32 {
                    g.parts.push(Part {
                        id: *id,
                        x: x.clone(),
                        y: y.start - off as i32..y.end - off as i32,
                        media: *media,
                    });
                }
            }
            if off == 39 {
                g.parts.push(Part {
                    id: 1,
                    x: 8..16,
                    y: 40..47,
                    media: true,
                });
                for y in 40..47 {
                    for x in 8..16 {
                        frame[(y * 48 + x) * 4..(y * 48 + x) * 4 + 4].copy_from_slice(&[
                            201,
                            x as u8,
                            (y - 40) as u8,
                            255,
                        ]);
                    }
                }
            }
            if !matches!(stitch.push(&frame, Some(g)), Step::Accepted(_)) {
                break;
            }
        }
        let rows = stitch.finish();
        assert_eq!(rows.len(), 79);
        assert_eq!(rows.concat(), data[..rows.len() * 192]);
    }
}

#[test]
fn vanished_floating_picture_behind_clipped_box_or_top_edge_leaves_no_stale_pixels() {
    // Behind a clipped non-media box (band.outgoing) and partially scrolled off the top.
    let data = page(48, 220);
    for (step, by) in [(36usize, 40i32..46i32), (46, 44..49)] {
        let Some(mut stitch) = Stitcher::new(48, 80, 1000) else {
            unreachable!()
        };
        let offsets = [0usize, 20, 20 + step];
        for &off in &offsets {
            let mut frame = data[off * 192..(off + 80) * 192].to_vec();
            let mut g = Guide {
                position: off as f64,
                extent: 140.0,
                parts: Vec::new(),
            };
            let box_y = 41 - off as i32..95 - off as i32;
            if box_y.end > 0 && box_y.start < 80 {
                g.parts.push(Part {
                    id: 24,
                    x: 2..20,
                    y: box_y,
                    media: false,
                });
            }
            if off == 20 {
                g.parts.push(Part {
                    id: 1,
                    x: 4..12,
                    y: by.clone(),
                    media: true,
                });
                for y in by.start as usize..by.end as usize {
                    for x in 4..12 {
                        frame[(y * 48 + x) * 4..(y * 48 + x) * 4 + 4]
                            .copy_from_slice(&[205, x as u8, y as u8, 255]);
                    }
                }
            }
            let verdict = stitch.push(&frame, Some(g));
            if off == 20 + step {
                assert_eq!(verdict, Step::Lost);
                break;
            }
            assert_eq!(verdict, Step::Accepted(off));
        }
        let rows = stitch.finish();
        assert_eq!(rows.len(), 20 + by.start as usize);
        assert_eq!(rows.concat(), data[..rows.len() * 192]);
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

#[test]
fn dropped_media_id_keeps_detail_and_refuses_unload_shadow_and_refresh_erase() {
    let paint = |buf: &mut [u8], x: Range<usize>, y: Range<usize>, v: u8| {
        for r in y.clone() {
            for c in x.clone() {
                let px = if v == 0 || v == 52 {
                    [v, v, v, 255]
                } else {
                    [(r - y.start) as u8, (c - x.start) as u8, v, 255]
                };
                buf[(r * 48 + c) * 4..(r * 48 + c) * 4 + 4].copy_from_slice(&px);
            }
        }
    };
    let part = |id, x: Range<i32>, y: Range<i32>, media| Part { id, x, y, media };
    let guide = |pos: usize, ext: usize, parts| {
        Some(Guide {
            position: pos as f64,
            extent: ext as f64,
            parts,
        })
    };

    let stitch = |h| {
        let Some(s) = Stitcher::new(48, h, 500) else {
            unreachable!()
        };
        s
    };

    for trim in 0..=1 {
        let h = 80 - trim;

        // 1. detail: unchanged photo whose ID is dropped stays proof of the shift.
        let mut flat = vec![0u8; 100 * 192];
        paint(&mut flat, 10..22, 40..50, 170);
        let mut s = stitch(h);
        assert_eq!(
            s.push(
                &flat[..h * 192],
                guide(0, 20, vec![part(5, 10..22, 40..50, true)])
            ),
            Step::Accepted(0)
        );
        assert_eq!(
            s.push(&flat[20 * 192..(20 + h) * 192], guide(20, 20, vec![])),
            Step::Accepted(20)
        );
        assert_eq!(s.finish().concat(), flat[..(100 - trim) * 192]);

        // 2. unload: loaded photo seen twice, then blanked without its ID -> clean stop at 55.
        let mut body = page(48, 120);
        paint(&mut body, 10..22, 55..65, 170);
        let mut s = stitch(h);
        assert_eq!(
            s.push(
                &body[..h * 192],
                guide(0, 40, vec![part(5, 10..22, 55..65, true)])
            ),
            Step::Accepted(0)
        );
        assert_eq!(
            s.push(
                &body[20 * 192..(20 + h) * 192],
                guide(20, 40, vec![part(5, 10..22, 35..45, true)])
            ),
            Step::Accepted(20)
        );
        let mut unloaded = body[40 * 192..(40 + h) * 192].to_vec();
        paint(&mut unloaded, 10..22, 15..25, 0);
        assert_eq!(s.push(&unloaded, guide(40, 40, vec![])), Step::Lost);
        let rows = s.finish();
        assert_eq!(rows.len(), 55);
        assert_eq!(rows.concat(), body[..55 * 192]);

        // 3. zero: in-place refresh loads id 9 while blanking id 5 without its ID -> clean stop at 70.
        let mut s = stitch(h);
        assert_eq!(
            s.push(
                &body[..h * 192],
                guide(0, 20, vec![part(5, 10..22, 55..65, true)])
            ),
            Step::Accepted(0)
        );
        let mut f1 = body[20 * 192..(20 + h) * 192].to_vec();
        paint(&mut f1, 30..38, 50..58, 0);
        assert_eq!(
            s.push(
                &f1,
                guide(
                    20,
                    20,
                    vec![part(5, 10..22, 35..45, true), part(9, 30..38, 50..58, true)]
                )
            ),
            Step::Accepted(20)
        );
        let mut f2 = body[20 * 192..(20 + h) * 192].to_vec();
        paint(&mut f2, 10..22, 35..45, 0);
        assert_eq!(
            s.push(&f2, guide(20, 20, vec![part(9, 30..38, 50..58, true)])),
            Step::Lost
        );
        let rows = s.finish();
        assert_eq!(rows.len(), 70);
        assert_eq!(rows.concat(), body[..70 * 192]);

        // 4. back: backtrack fills pending id 9 while id 5 drops its ID with unchanged pixels -> exact.
        let mut s = stitch(h);
        assert_eq!(
            s.push(
                &body[..h * 192],
                guide(0, 20, vec![part(5, 10..22, 55..65, true)])
            ),
            Step::Accepted(0)
        );
        assert_eq!(
            s.push(
                &f1,
                guide(
                    20,
                    20,
                    vec![part(5, 10..22, 35..45, true), part(9, 30..38, 50..58, true)]
                )
            ),
            Step::Accepted(20)
        );
        assert_eq!(
            s.push(
                &body[10 * 192..(10 + h) * 192],
                guide(10, 20, vec![part(9, 30..38, 60..68, true)])
            ),
            Step::Accepted(10)
        );
        assert_eq!(s.finish().concat(), body[..(100 - trim) * 192]);

        // 5. shadow: fixed logo shadow outside its bounds must not be copied when photo loses ID.
        let mut sbody = page(48, 100);
        paint(&mut sbody, 14..28, 30..38, 170);
        let mut sf0 = sbody[..h * 192].to_vec();
        let mut sf1 = sbody[20 * 192..(20 + h) * 192].to_vec();
        for f in [&mut sf0, &mut sf1] {
            paint(f, 4..14, 10..18, 90);
            paint(f, 14..16, 10..18, 52);
        }
        let mut s = stitch(h);
        assert_eq!(
            s.push(
                &sf0,
                guide(
                    0,
                    20,
                    vec![part(9, 4..14, 10..18, true), part(5, 14..28, 30..38, true)]
                )
            ),
            Step::Accepted(0)
        );
        assert_eq!(
            s.push(&sf1, guide(20, 20, vec![part(9, 4..14, 10..18, true)])),
            Step::Lost
        );
        assert!(s.finish().is_empty());

        // 6. header: one-view button scrolling wholly behind a pinned header (existing limitation).
        let hbody = page(48, 138);
        let mut s = stitch(h);
        for off in [0usize, 20, 58] {
            let mut f = hbody[off * 192..(off + h) * 192].to_vec();
            paint(&mut f, 0..48, 0..16, 30);
            let mut parts = vec![part(9, 0..48, 0..16, false)];
            if off == 20 {
                paint(&mut f, 30..38, 42..50, 190);
                parts.push(part(5, 30..38, 42..50, true));
            }
            assert_eq!(s.push(&f, guide(off, 58, parts)), Step::Accepted(off));
        }
        assert_eq!(s.finish().len(), 138 - trim);
    }
}

#[test]
fn confirmed_moving_media_keeps_clipped_box_and_media_protections() {
    let paint = |buf: &mut [u8], x: Range<usize>, y: Range<usize>, v: u8| {
        for r in y.clone() {
            for c in x.clone() {
                let px = if v == 0 {
                    [0, 0, 0, 255]
                } else {
                    [(r - y.start) as u8, (c - x.start) as u8, v, 255]
                };
                buf[(r * 48 + c) * 4..(r * 48 + c) * 4 + 4].copy_from_slice(&px);
            }
        }
    };
    let part = |id, x: Range<i32>, y: Range<i32>, media| Part { id, x, y, media };
    let guide = |pos: usize, parts| {
        Some(Guide {
            position: pos as f64,
            extent: 40.0,
            parts,
        })
    };
    let stitch = |h| {
        let Some(s) = Stitcher::new(48, h, 500) else {
            unreachable!()
        };
        s
    };

    // Five cases from the second review (video, bar, poster, refresh, stable) at both heights.
    for trim in 0..=1 {
        let h = 80 - trim;
        for case in ["video", "bar", "poster", "refresh", "stable"] {
            let video = matches!(case, "video" | "bar" | "stable");
            let parent_media = case == "poster";
            let top = if case == "bar" { 34usize } else { 24 };
            let child = if video { top + 1 } else { 48 };
            let mut truth = page(48, 120);
            if case == "bar" {
                paint(&mut truth, 0..48, 0..8, 90);
            }
            if parent_media {
                paint(&mut truth, 5..34, top..70, 142);
            }
            paint(&mut truth, 10..26, child..63, 170);

            let steps: &[usize] = if case == "refresh" {
                &[0, 20, 40, 40]
            } else {
                &[0, 20, 40]
            };
            let mut s = stitch(h);
            for (i, &off) in steps.iter().enumerate() {
                let mut f = truth[off * 192..(off + h) * 192].to_vec();
                let mut parts = Vec::new();
                if case == "bar" {
                    paint(&mut f, 0..48, 0..8, 90);
                    parts.push(part(8, 0..48, 0..8, false));
                }
                parts.push(part(
                    1,
                    5..34,
                    top as i32 - off as i32..70 - off as i32,
                    parent_media,
                ));
                if i + 1 < steps.len() {
                    parts.push(part(
                        2,
                        10..26,
                        child as i32 - off as i32..63 - off as i32,
                        true,
                    ));
                    if video && i == 0 {
                        paint(&mut f, 10..26, child..63, 150);
                    }
                } else if parent_media {
                    paint(&mut f, 5..34, 0..70 - off, 190);
                } else if case != "stable" {
                    let begin = (usize::from(case == "bar") * 8).max(child.saturating_sub(off));
                    paint(&mut f, 10..26, begin..63 - off, 199);
                }
                if case == "refresh" && i >= 2 {
                    parts.push(part(3, 36..44, 103 - off as i32..111 - off as i32, true));
                    if i == 2 {
                        paint(&mut f, 36..44, 103 - off..111 - off, 0);
                    }
                }
                assert_eq!(s.push(&f, guide(off, parts)), Step::Accepted(off));
            }
            let (rows, cut) = s.finish_with_cut();
            assert_eq!(cut, 0, "{case} trim {trim}");
            assert_eq!(
                rows.concat(),
                truth[..(120 - trim) * 192],
                "{case} trim {trim}"
            );
        }

        // A picture seen twice at the same offset during an in-place refresh is
        // still unconfirmed: vanishing over a clipped box on the next scroll stops cleanly.
        let body = page(48, 120);
        let mut s = stitch(h);
        let mut f0 = body[..h * 192].to_vec();
        paint(&mut f0, 36..44, 60..68, 0);
        paint(&mut f0, 36..44, 50..58, 0);
        assert_eq!(
            s.push(
                &f0,
                guide(
                    0,
                    vec![
                        part(1, 5..34, 10..70, false),
                        part(3, 36..44, 60..68, true),
                        part(4, 36..44, 50..58, true),
                    ]
                )
            ),
            Step::Accepted(0)
        );
        // Refresh at offset 0: id 3 loads, id 4 stays pending, one-view overlay id 2 appears.
        let mut f1 = body[..h * 192].to_vec();
        paint(&mut f1, 36..44, 50..58, 0);
        paint(&mut f1, 10..20, 40..48, 205);
        assert_eq!(
            s.push(
                &f1,
                guide(
                    0,
                    vec![
                        part(1, 5..34, 10..70, false),
                        part(2, 10..20, 40..48, true),
                        part(3, 36..44, 60..68, true),
                        part(4, 36..44, 50..58, true),
                    ]
                )
            ),
            Step::Accepted(0)
        );
        // Second refresh at offset 0: id 4 loads, id 2 stays at the same offset (not moved).
        let mut f2 = body[..h * 192].to_vec();
        paint(&mut f2, 10..20, 40..48, 205);
        assert_eq!(
            s.push(
                &f2,
                guide(
                    0,
                    vec![
                        part(1, 5..34, 10..70, false),
                        part(2, 10..20, 40..48, true),
                        part(3, 36..44, 60..68, true),
                        part(4, 36..44, 50..58, true),
                    ]
                )
            ),
            Step::Accepted(0)
        );
        // Scroll by 20: box 1 is clipped, id 2 vanishes -> must still be caught, not masked.
        assert_eq!(
            s.push(
                &body[20 * 192..(20 + h) * 192],
                guide(
                    20,
                    vec![
                        part(1, 5..34, -10..50, false),
                        part(3, 36..44, 40..48, true),
                        part(4, 36..44, 30..38, true),
                    ]
                )
            ),
            Step::Lost
        );
        assert!(s.finish().is_empty());
    }
}
