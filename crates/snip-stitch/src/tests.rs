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
        assert_eq!(s.finish().concat(), data[..count * 16]);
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
fn newly_reported_clipped_or_displaced_media_invalidates_the_tail_on_growth() {
    let data = page(4, 64);
    let Some(mut s) = Stitcher::new(4, 20, 64) else {
        unreachable!()
    };
    s.push(&data[..320], Some(reading(0)));
    let mut dirty = data[128..448].to_vec();
    dirty[16 * 16..18 * 16].fill(42);
    s.push(&dirty, Some(reading(8)));
    let mut g = reading(16);
    g.extent += 10.;
    g.parts.push(Part {
        id: 1,
        x: 0..4,
        y: 8..10,
        media: true,
    });
    assert_eq!(s.push(&data[256..576], Some(g)), Step::Invalid);
    let rows = s.finish();
    assert!(rows.len() <= 24);
    assert_eq!(rows.concat(), data[..rows.len() * 16]);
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
