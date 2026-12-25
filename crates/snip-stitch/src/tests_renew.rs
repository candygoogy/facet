//! Tests for [`Stitcher::renew`]: refreshing the matching reference for in-place loads and
//! scroll anchoring without ever overwriting confirmed output rows or accepting shifted frames.

use super::*;

const W: usize = 320;
const H: usize = 300;

fn paint(buf: &mut [u8], w: usize, x: Range<usize>, y: Range<usize>, seed: usize) {
    for r in y {
        for c in x.clone() {
            let n = (r * 31 + c * 17 + seed * 97).wrapping_mul(0x9E37_79B1) >> 7;
            let at = (r * w + c) * 4;
            buf[at..at + 4].copy_from_slice(&[n as u8, (n >> 8) as u8, (n >> 16) as u8, 255]);
        }
    }
}

fn fill_box(buf: &mut [u8], w: usize, x: Range<usize>, y: Range<usize>, rgba: [u8; 4]) {
    for r in y {
        for c in x.clone() {
            let at = (r * w + c) * 4;
            buf[at..at + 4].copy_from_slice(&rgba);
        }
    }
}

fn unique_page(total: usize) -> Vec<u8> {
    let mut p = vec![240u8; W * total * 4];
    for px in p.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    for row_band in (0..total).step_by(20) {
        let end = (row_band + 16).min(total);
        paint(&mut p, W, 16..W - 16, row_band..end, row_band + 7);
    }
    p
}

fn guide(pos: usize, extent: usize, parts: Vec<Part>) -> Guide {
    Guide {
        position: pos as f64,
        extent: extent as f64,
        parts,
    }
}

/// Renewing an in-place picture load updates `last` so the next view joins, while NEVER
/// overwriting already-confirmed rows in `self.rows`.
#[test]
fn renew_updates_reference_without_overwriting_confirmed_rows() {
    let page = unique_page(900);
    let mut f0_grey = page[0..H * W * 4].to_vec();
    // Large thumbnail (rows 110..290) still grey when view 0 is joined.
    fill_box(
        &mut f0_grey,
        W,
        20..W - 20,
        110..290,
        [0x27, 0x27, 0x27, 255],
    );
    let f0_loaded = page[0..H * W * 4].to_vec();
    let f1 = page[140 * W * 4..(140 + H) * W * 4].to_vec();

    // Without renew: f1 (overlap 140..300 is almost all loaded) fails against grey f0.
    let mut without = Stitcher::new(W, H, 2000).unwrap();
    assert_eq!(
        without.push(&f0_grey, Some(guide(0, 600, vec![]))),
        Step::Accepted(0)
    );
    without.stood(Stood::Long);
    assert_eq!(without.push(&f1, Some(guide(140, 600, vec![]))), Step::Lost);

    // With renew: reference updates, confirmed rows stay untouched, and f1 joins cleanly.
    let mut with_only_renew = Stitcher::new(W, H, 2000).unwrap();
    assert_eq!(
        with_only_renew.push(&f0_grey, Some(guide(0, 600, vec![]))),
        Step::Accepted(0)
    );
    assert!(with_only_renew.renew(&f0_loaded, &guide(0, 600, vec![])));
    // Even if we also check confirmed rows after a join before f1, renew never overwrote f0_grey.
    let mut with_renew = Stitcher::new(W, H, 2000).unwrap();
    assert_eq!(
        with_renew.push(&f0_grey, Some(guide(0, 600, vec![]))),
        Step::Accepted(0)
    );
    assert!(with_renew.renew(&f0_loaded, &guide(0, 600, vec![])));
    assert_eq!(
        with_renew.push(&f1, Some(guide(140, 600, vec![]))),
        Step::Accepted(140)
    );
    let out = with_renew.finish();
    assert_eq!(out.len(), 440);
    // Confirmed rows above the new view (0..140) kept f0_grey intact (never overwritten by renew).
    assert_eq!(out[120].as_ref(), &f0_grey[120 * W * 4..121 * W * 4]);
    // Newly appended rows (300..440) match the page.
    for y in 300..440 {
        assert_eq!(
            out[y].as_ref(),
            &page[y * W * 4..(y + 1) * W * 4],
            "row {y}"
        );
    }
}

/// Renewing a view with a sticky header NEVER paints the header over confirmed rows.
#[test]
fn renew_never_paints_a_header_over_confirmed_rows() {
    let page = unique_page(900);
    let with_header = |pos: usize, header_rgba: [u8; 4], grey_thumb: bool| {
        let mut f = page[pos * W * 4..(pos + H) * W * 4].to_vec();
        if grey_thumb {
            fill_box(&mut f, W, 20..W - 20, 140..280, [0x27, 0x27, 0x27, 255]);
        }
        fill_box(&mut f, W, 0..W, 0..48, header_rgba);
        paint(&mut f, W, 16..160, 10..34, 999);
        f
    };
    let header_part = || {
        vec![Part {
            id: 1,
            x: 0..W as i32,
            y: 0..48,
            media: false,
        }]
    };
    let mut s = Stitcher::new(W, H, 2000).unwrap();
    assert_eq!(
        s.push(
            &with_header(0, [200, 200, 200, 255], false),
            Some(guide(0, 600, header_part()))
        ),
        Step::Accepted(0)
    );
    assert_eq!(
        s.push(
            &with_header(120, [200, 200, 200, 255], true),
            Some(guide(120, 600, header_part()))
        ),
        Step::Accepted(120)
    );
    // Renew view at 120 with a loud magenta header and loaded thumbnail: rows 120..168 must
    // STILL be the page's own rows from view 0, NEVER overwritten with magenta!
    assert!(s.renew(
        &with_header(120, [255, 0, 255, 255], false),
        &guide(120, 600, header_part()),
    ));
    let out = s.finish();
    for y in 120..168 {
        assert_eq!(
            out[y].as_ref(),
            &page[y * W * 4..(y + 1) * W * 4],
            "row {y} was overwritten by header"
        );
    }
}

/// A report stall (frame shifted by even 1 or 2 px, or more, while reporting position 0) is
/// ALWAYS rejected by `renew`.
#[test]
fn renew_rejects_shifted_frames_even_by_one_pixel() {
    let page = unique_page(900);
    let f0 = page[100 * W * 4..(100 + H) * W * 4].to_vec();
    let mut s = Stitcher::new(W, H, 2000).unwrap();
    assert_eq!(
        s.push(&f0, Some(guide(100, 600, vec![]))),
        Step::Accepted(0)
    );
    for shift in [-60i32, -10, -2, -1, 1, 2, 10, 60] {
        let pos = (100 + shift) as usize;
        let shifted = page[pos * W * 4..(pos + H) * W * 4].to_vec();
        assert!(
            !s.renew(&shifted, &guide(100, 600, vec![])),
            "renew accepted frame shifted by {shift} px"
        );
    }
}

/// Reproduces the `late2.rs` trap that broke the reviewer's `fix2`: identical cards over a
/// fixed backdrop with holes, shifted during a report stall. `renew` MUST reject it.
#[test]
fn renew_rejects_identical_cards_over_fixed_backdrop_when_shifted() {
    let card_h = 50usize;
    let hole_h = 8usize;
    let total = 600usize;
    let mut sheet = vec![240u8; W * total * 4];
    for i in 0..total / (card_h + hole_h) {
        let top = i * (card_h + hole_h);
        paint(&mut sheet, W, 16..W - 16, top + 6..top + card_h - 6, 42);
    }
    let render = |pos: usize| {
        let mut f = sheet[pos * W * 4..(pos + H) * W * 4].to_vec();
        for y in 0..H {
            if (pos + y) % (card_h + hole_h) >= card_h {
                // Expose unique non-repeating fixed backdrop through the hole.
                paint(&mut f, W, 0..W, y..y + 1, 5000 + y);
            }
        }
        f
    };
    let mut s = Stitcher::new(W, H, 2000).unwrap();
    assert_eq!(
        s.push(&render(0), Some(guide(0, 300, vec![]))),
        Step::Accepted(0)
    );
    for shift in [2usize, 3, 5, card_h + hole_h] {
        assert!(
            !s.renew(&render(shift), &guide(0, 300, vec![])),
            "renew accepted shifted backdrop+cards at shift={shift}"
        );
    }
}

/// Reproduces Finding 2 (`sfr-slowfeed`): an unreserved photo expands inside the view, growing
/// `extent` and pushing lower posts down. `renew` MUST reject it so posts are never doubled.
#[test]
fn renew_rejects_unreserved_insertion_inside_view() {
    let page = unique_page(900);
    let f0 = page[0..H * W * 4].to_vec();
    let mut s = Stitcher::new(W, H, 2000).unwrap();
    assert_eq!(s.push(&f0, Some(guide(0, 600, vec![]))), Step::Accepted(0));
    // Insert a 100 px photo at y = 100, pushing rows 100..200 down to 200..300.
    let mut grown_frame = vec![240u8; H * W * 4];
    grown_frame[..100 * W * 4].copy_from_slice(&f0[..100 * W * 4]);
    paint(&mut grown_frame, W, 20..W - 20, 100..200, 7777);
    grown_frame[200 * W * 4..300 * W * 4].copy_from_slice(&f0[100 * W * 4..200 * W * 4]);
    assert!(!s.renew(&grown_frame, &guide(0, 700, vec![])));
    // Even if the length change were somehow masked (grown == 0), the shifted rows below the
    // insertion (at e = -100) still cause `renew` to reject.
    assert!(!s.renew(&grown_frame, &guide(0, 600, vec![])));
}

/// Reproduces `sfr-reddit`: an advert loads above the view and the browser scroll-anchors
/// `position` and `extent` by +150 px while keeping the viewport pixels identical.
#[test]
fn renew_accepts_identical_frame_scroll_anchoring_and_updates_base() {
    let page = unique_page(900);
    let f0 = page[0..H * W * 4].to_vec();
    let f1 = page[120 * W * 4..(120 + H) * W * 4].to_vec();
    let f2 = page[240 * W * 4..(240 + H) * W * 4].to_vec();

    let mut s = Stitcher::new(W, H, 2000).unwrap();
    assert_eq!(s.push(&f0, Some(guide(0, 600, vec![]))), Step::Accepted(0));
    assert_eq!(
        s.push(&f1, Some(guide(120, 600, vec![]))),
        Step::Accepted(120)
    );
    // Advert of 150 px loaded above the view -> position jumps 120 -> 270, extent 600 -> 750,
    // pixels are identical to f1.
    assert!(s.renew(&f1, &guide(270, 750, vec![])));
    // Next scroll +120 px to position 390 (extent 750) joins cleanly at offset 240.
    assert_eq!(
        s.push(&f2, Some(guide(390, 750, vec![]))),
        Step::Accepted(240)
    );
    let out = s.finish();
    assert_eq!(out.len(), 240 + H);
    for y in 0..240 + H {
        assert_eq!(
            out[y].as_ref(),
            &page[y * W * 4..(y + 1) * W * 4],
            "row {y}"
        );
    }
}

/// Reproduces `sfr-reddit` when an advert loads above the view while an in-view `<canvas>` or
/// vote counter animates in place: `reported ≈ grown`, non-moving text proves `d == 0` with no
/// shifted changed cells, so `renew` updates `base`, `extent`, and `last`.
#[test]
fn renew_accepts_scroll_anchoring_with_animating_canvas_in_view() {
    let page = unique_page(900);
    let f0 = page[0..H * W * 4].to_vec();
    let f1 = page[120 * W * 4..(120 + H) * W * 4].to_vec();
    let mut f1_anim = f1.clone();
    // Animating canvas region (rows 80..140) changed in place while an advert (+150 px) loaded
    // above the view.
    paint(&mut f1_anim, W, 24..W - 24, 80..140, 8888);
    let f2 = page[240 * W * 4..(240 + H) * W * 4].to_vec();

    let mut s = Stitcher::new(W, H, 2000).unwrap();
    assert_eq!(s.push(&f0, Some(guide(0, 600, vec![]))), Step::Accepted(0));
    assert_eq!(
        s.push(&f1, Some(guide(120, 600, vec![]))),
        Step::Accepted(120)
    );
    assert!(s.renew(&f1_anim, &guide(270, 750, vec![])));
    assert_eq!(
        s.push(&f2, Some(guide(390, 750, vec![]))),
        Step::Accepted(240)
    );
    let out = s.finish();
    assert_eq!(out.len(), 240 + H);
    // Confirmed rows above the new view (120..240) kept f1 intact (never overwritten by renew).
    assert_eq!(out[200].as_ref(), &f1[80 * W * 4..81 * W * 4]);
}

/// Reproduces the `sfr-slowfeed` trap: the user scrolls by 1 notch (+267 px) at the same time
/// an unreserved photo expands (+266 px) while a busy compositor still returns the stale frame.
/// Because `guide.parts` already moved up by 267 px relative to `old.parts`, `renew` MUST
/// reject even though `reported ≈ grown` and the pixels match `old`.
#[test]
fn renew_rejects_stale_frame_during_scroll_and_growth_when_parts_moved() {
    let page = unique_page(900);
    let f0 = page[0..H * W * 4].to_vec();
    let old_parts = vec![
        Part {
            id: 10,
            x: 20..300,
            y: 80..140,
            media: false,
        },
        Part {
            id: 11,
            x: 20..300,
            y: 160..240,
            media: false,
        },
    ];
    let mut s = Stitcher::new(W, H, 2000).unwrap();
    assert_eq!(
        s.push(&f0, Some(guide(0, 600, old_parts))),
        Step::Accepted(0)
    );
    // UIA already reports position +267 and extent +266 (within 2 px of each other!), while
    // `PrintWindow` still returns stale `f0`. The DOM parts moved up by 267 px -> must reject!
    let moved_parts = vec![Part {
        id: 11,
        x: 20..300,
        y: -107..-27,
        media: false,
    }];
    assert!(!s.renew(&f0, &guide(267, 866, moved_parts)));
    // And an unreserved image resizing inside the view even if `extent` lagged (`grown == 0`)
    // also moves/resizes `parts` -> must reject!
    let mut f0_grown = f0.clone();
    paint(&mut f0_grown, W, 20..300, 160..280, 9999);
    let resized_parts = vec![
        Part {
            id: 10,
            x: 20..300,
            y: 80..140,
            media: false,
        },
        Part {
            id: 11,
            x: 20..300,
            y: 160..280,
            media: true,
        },
    ];
    assert!(!s.renew(&f0_grown, &guide(0, 600, resized_parts)));
}
