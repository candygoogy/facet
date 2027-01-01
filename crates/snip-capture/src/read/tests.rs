use super::*;
use crate::fixtures::rect;
use snip_geometry::{FreeformPath, Point};

/// Rows for `r`, `pad` bytes apart past each row's pixels (a mapped texture's pitch),
/// each pixel holding its own desktop x and y, alpha 0 as a desktop frame may have it.
fn frame(r: Rect, pad: usize) -> (Vec<u8>, usize) {
    let mut v = Vec::new();
    for y in r.top..r.bottom {
        for x in r.left..r.right {
            v.extend_from_slice(&[x as u8, y as u8, 7, 0]);
        }
        v.extend(std::iter::repeat_n(0xAB, pad));
    }
    (v, r.width() as usize * 4 + pad)
}

#[test]
fn gap_check_matches_pixel_coverage_for_two_monitors() {
    // The 4x2 case includes two 2x2 monitors overlapping by a column. Their areas
    // add up to eight pixels, yet the last column is uncovered.
    let data = [0u8; 16];
    for (bounds, pixels, bytes_per_pixel) in [
        (rect(-2, -1, 2, 2), &[][..], 0),
        (rect(0, 0, 4, 2), &data[..], 4),
    ] {
        // Gap detection only looks at geometry. Exercise parts with and without a pitch.
        let part = |r: Rect| (r, pixels, bytes_per_pixel * r.width() as usize);
        let mut pieces = Vec::new();
        for x in bounds.left..bounds.right {
            for y in bounds.top..bounds.bottom {
                for right in x + 1..=bounds.right {
                    for bottom in y + 1..=bounds.bottom {
                        pieces.push(rect(x, y, right, bottom));
                    }
                }
            }
        }
        let gap = |a: Rect, b: Rect| {
            (bounds.top..bounds.bottom).any(|y| {
                (bounds.left..bounds.right).any(|x| {
                    let p = Point { x, y };
                    !a.contains(p) && !b.contains(p)
                })
            })
        };
        for &a in &pieces {
            // A single part uses a separate fast path.
            assert_eq!(
                leaves_gaps(bounds, &[part(a)]),
                gap(a, a),
                "single part {a:?} in {bounds:?}"
            );
            for &b in &pieces {
                let uncovered = gap(a, b);
                let clear = leaves_gaps(bounds, &[part(a), part(b)]);
                // Overlap can conservatively clear even if all pixels are covered.
                if uncovered || a.intersect(&b).is_none() {
                    assert_eq!(clear, uncovered, "{a:?} {b:?} in {bounds:?}");
                }
            }
        }
    }
}

#[test]
fn packed_bands_keep_row_order_opacity_and_the_black_flag() {
    let bounds = rect(-17, -100, 19, 40);
    let row = bounds.width() as usize * 4;
    let ys = BAND..2 * BAND;
    let mut pixels = vec![0; byte_len(bounds)];
    for px in pixels.as_chunks_mut::<4>().0 {
        px[3] = 77;
    }
    for colour in [None, Some(ys.end - 1), Some(ys.start + 3), Some(ys.start)] {
        if let Some(y) = colour {
            pixels[(y + 1) * row - 2] = 1;
        }
        let parts = [(bounds, pixels.as_slice(), row)];
        for bottom_up in [true, false] {
            let mut out = vec![84; pixels.len()];
            let mut expected = out.clone();
            for y in ys.clone() {
                let at = if bottom_up {
                    bounds.height() as usize - 1 - y
                } else {
                    y
                } * row;
                expected[at..at + row].copy_from_slice(&pixels[y * row..(y + 1) * row]);
                for px in expected[at..at + row].as_chunks_mut::<4>().0 {
                    px[3] = 255;
                }
            }
            // SAFETY: out holds the whole image. Only this call accesses these rows.
            let lit = unsafe {
                write_rows(
                    bounds,
                    &parts,
                    Rows(out.as_mut_ptr()),
                    ys.clone(),
                    bottom_up,
                    false,
                )
            };
            assert_eq!(out, expected);
            assert_eq!(lit, colour.is_some() && !bottom_up);
        }
    }
}

#[test]
fn split_copy_detects_colour_in_either_band_and_keeps_writing_after_it() {
    let bounds = rect(-3, 0, 5, BAND as i32 + 1);
    let left = Rect { right: 0, ..bounds };
    let right = Rect { left: 0, ..bounds };
    let mut a = vec![0; left.height() as usize * 16];
    let mut b = vec![0; right.height() as usize * 20];
    for p in b.as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
    for n in 0..3 {
        if n == 1 {
            b[BAND * 20 + 18] = 1;
        } else if n == 2 {
            a[0] = 2;
        }
        let parts: [Part<'_>; 2] = [(left, &a, 16), (right, &b, 20)];
        let got = assemble_split(
            bounds,
            &Region::Rect(bounds),
            &parts,
            PendingTap::default(),
            &never,
        )
        .unwrap();
        let mut expected = Bitmap::new(bounds.size());
        for (part, data, pitch) in parts {
            paste(&mut expected, bounds, part, data, pitch);
        }
        assert_eq!(got.bitmap, expected);
        assert_eq!(got.all_black, n == 0);
    }
}

#[track_caller]
fn closed_path(points: &[(i32, i32)]) -> ClosedPath {
    let mut path = FreeformPath::new();
    for &(x, y) in points {
        path.push(Point { x, y });
    }
    path.close().unwrap()
}

/// A tap that keeps its block and hands it over when told.
struct Block {
    rows: Vec<u8>,
    out: std::sync::mpsc::Sender<(Vec<u8>, bool)>,
}

impl Tap for Block {
    fn rows(&mut self, size: Size) -> Option<&mut [u8]> {
        self.rows = vec![0xEE; size.w as usize * size.h as usize * 4];
        Some(&mut self.rows)
    }

    fn done(self: Box<Self>, written: bool) {
        let _ = self.out.send((self.rows, written));
    }
}

#[test]
fn replacing_or_abandoning_a_readback_completes_each_tap_once() {
    let bounds = Rect {
        left: 0,
        top: 0,
        right: 2,
        bottom: 1,
    };
    let empty = || Readback {
        bounds,
        region: Region::Rect(bounds),
        parts: Vec::new(),
        mapped: Vec::new(),
        copy: None,
        tap: Default::default(),
        wake: None,
        out: None,
        lit: false,
    };
    let (out, received) = std::sync::mpsc::channel();
    let block = |id| {
        Box::new(Block {
            rows: vec![id],
            out: out.clone(),
        })
    };
    let mut read = empty();
    read.tap(block(1));
    read.tap(block(2));
    drop(read);
    let mut completed = empty();
    completed.tap(block(3));
    completed.wait().unwrap();
    drop(completed);
    assert_eq!(
        received.try_iter().collect::<Vec<_>>(),
        [(vec![1], false), (vec![2], false), (vec![3], false)]
    );
}

#[test]
fn a_freeform_s_tap_gets_the_cut_picture_bottom_up() {
    // A star that crosses itself, over more than one band of rows: rows without any
    // pixel inside, rows with two runs, the middle left out.
    let path = closed_path(&[(50, 0), (79, 190), (2, 75), (98, 75), (21, 190)]);
    let b = path.bounds();
    assert!(b.height() as usize > 2 * BAND);
    let (pixels, pitch) = frame(b, 8);
    let parts: [Part<'_>; 1] = [(b, &pixels, pitch)];
    let (out, taken) = std::sync::mpsc::channel();
    let tap = Box::new(Block {
        rows: Vec::new(),
        out,
    });
    let region = Region::Path(path.clone());
    let got = assemble_split(b, &region, &parts, PendingTap(Some(tap)), &never).unwrap();
    let (rows, written) = taken.recv().unwrap();
    assert!(written);
    // The picture, cut to the shape, with its rows the other way up.
    let row = b.width() as usize * 4;
    let expected: Vec<u8> = got
        .bitmap
        .bgra
        .chunks_exact(row)
        .rev()
        .flatten()
        .copied()
        .collect();
    assert!(rows == expected);
    assert_eq!(got.bitmap.pixel(48, 20), Some([50, 20, 7, 255]), "inside");
    assert_eq!(got.bitmap.pixel(48, 100), Some([0, 0, 0, 0]), "the middle");
    assert_eq!(got.bitmap.pixel(0, 0), Some([0, 0, 0, 0]), "outside");
}

/// What `keep_inside` did before it walked the path's runs: the mask, pixel by pixel.
fn keep_inside_by_mask(b: &mut Bitmap, mask: &Bitmap) -> bool {
    let mut colour = 0u32;
    for (px, m) in b
        .bgra
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(mask.bgra.as_chunks::<4>().0)
    {
        if m[3] == 0 {
            *px = [0; 4];
        } else {
            colour |= u32::from_le_bytes(*px);
        }
    }
    colour & 0x00ff_ffff != 0
}

#[test]
fn keeping_inside_by_runs_gives_the_masks_pixels() {
    // A triangle, a star that crosses itself (its middle is outside), a shape with a
    // notch and flat edges, and one drawn at negative coordinates.
    let shapes: [&[(i32, i32)]; 4] = [
        &[(0, 0), (20, 0), (0, 20)],
        &[(50, 0), (79, 90), (2, 35), (98, 35), (21, 90)],
        &[
            (0, 0),
            (30, 0),
            (30, 9),
            (12, 9),
            (12, 17),
            (30, 17),
            (30, 26),
            (0, 26),
        ],
        &[(-40, -7), (-3, -30), (11, 4), (-20, -12), (-33, 9)],
    ];
    for points in shapes {
        let path = closed_path(points);
        let size = path.bounds().size();
        let mut mask = Bitmap::new(size);
        mask.bgra.fill(255);
        path.clear_outside(&mut mask.bgra);
        let len = size.w as usize * size.h as usize * 4;
        // Every pixel coloured; only the first inside one; only the last inside one;
        // colour outside the shape only; alpha alone inside.
        let inside: Vec<usize> = (0..len / 4).filter(|i| mask.bgra[i * 4 + 3] != 0).collect();
        let outside = (0..len / 4).find(|i| mask.bgra[i * 4 + 3] == 0).unwrap();
        let (first, last) = (inside[0], inside[inside.len() - 1]);
        let mut pictures = vec![Bitmap {
            size,
            bgra: (0..len).map(|i| (i * 7 + 1) as u8 | 1).collect(),
        }];
        for (at, px) in [
            (first, [0, 0, 9, 255]),
            (last, [3, 0, 0, 255]),
            (outside, [50, 60, 70, 255]),
            (first, [0, 0, 0, 255]),
        ] {
            let mut b = Bitmap::new(size);
            b.bgra[at * 4..at * 4 + 4].copy_from_slice(&px);
            pictures.push(b);
        }
        for (n, picture) in pictures.into_iter().enumerate() {
            let (mut by_runs, mut by_mask) = (picture.clone(), picture);
            let lit = keep_inside(&mut by_runs, &path);
            assert_eq!(
                lit,
                keep_inside_by_mask(&mut by_mask, &mask),
                "{points:?} #{n}"
            );
            assert_eq!(lit, n < 3, "{points:?} #{n}");
            assert_eq!(by_runs, by_mask, "{points:?} #{n}");
        }
    }
}

#[test]
fn luma_paste_matches_snip_geometry_luma_bgra() {
    let bounds = rect(10, 20, 16, 23);
    let size = bounds.size();
    let mut out = vec![0u8; (size.w * size.h) as usize];
    for (part, pad) in [(rect(10, 20, 13, 23), 0), (rect(13, 20, 16, 23), 12)] {
        let (pixels, pitch) = frame(part, pad);
        paste_luma(&mut out, size, bounds, part, &pixels, pitch, &never);
    }
    let grid = LumaGrid { size, luma: out };
    for y in 0..size.h as i32 {
        for x in 0..size.w as i32 {
            let expected = luma_bgra([(10 + x) as u8, (20 + y) as u8, 7, 0]);
            assert_eq!(grid.sample(x, y), Some(expected));
        }
    }
    assert_eq!(grid.sample(-1, 0), None);
    assert_eq!(grid.sample(size.w as i32, 0), None);
}

#[test]
fn packed_and_padded_black_frames_stay_unlit_and_turn_opaque() {
    // A transparent black frame stays unlit and turns opaque in either copy path.
    for (w, h, pitch) in [(3, 2, 12), (7, 3, 7 * 4 + 8)] {
        let bounds = rect(0, 0, w, h);
        let zeros = vec![0u8; pitch * h as usize];
        let mut out = Bitmap::new(bounds.size());
        assert!(!paste(&mut out, bounds, bounds, &zeros, pitch));
        let (direct, lit) = paste_direct(bounds, &zeros, pitch);
        assert!(!lit);
        assert_eq!(direct, out);
        assert!(is_all_black(&out));
        assert_eq!(out.bgra, [0u8, 0, 0, 255].repeat((w * h) as usize));
    }
}

fn random_row(len: usize, seed: u32) -> Vec<u8> {
    let mut seed = seed ^ (len as u32);
    let mut src = vec![0u8; len * 4];
    for px in src.as_chunks_mut::<4>().0 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        *px = [
            (seed >> 1) as u8,
            (seed >> 9) as u8,
            (seed >> 17) as u8,
            (seed >> 25) as u8,
        ];
    }
    src
}

#[test]
fn simd_luma_matches_luma_bgra_across_patterns_and_tails() {
    for len in [0usize, 1, 3, 7, 8, 9, 15, 16, 17, 31, 32, 33, 257] {
        let src = random_row(len, 0x517C_C1B7);
        let expected: Vec<u8> = src
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&p| luma_bgra(p))
            .collect();
        let mut got = vec![0xAAu8; len];
        luma_slice(&mut got, &src);
        assert_eq!(got, expected, "dispatch len={len}");

        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("ssse3") {
                got.fill(0xAA);
                // SAFETY: runtime-checked SSSE3 support above.
                unsafe { luma_slice_ssse3(&mut got, &src) };
                assert_eq!(got, expected, "ssse3 len={len}");
            }
            if std::arch::is_x86_feature_detected!("avx2") {
                got.fill(0xAA);
                // SAFETY: runtime-checked AVX2 support above.
                unsafe { luma_slice_avx2(&mut got, &src) };
                assert_eq!(got, expected, "avx2 len={len}");
            }
        }
    }
}

fn check_black_channels(mut image: Bitmap) {
    let len = image.size.w as usize;
    let check = |image: &Bitmap, lit_byte: Option<usize>| {
        let expected = lit_byte.is_none();
        let bgra = &image.bgra;
        assert_eq!(
            is_all_black(image),
            expected,
            "dispatch len={len} lit={lit_byte:?}"
        );
        assert_eq!(
            is_all_black_scalar(bgra),
            expected,
            "scalar len={len} lit={lit_byte:?}"
        );
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("sse2") {
                // SAFETY: runtime-checked SSE2 support above.
                let black = unsafe { is_all_black_sse2(bgra) };
                assert_eq!(black, expected, "sse2 len={len} lit={lit_byte:?}");
            }
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: runtime-checked AVX2 support above.
                let black = unsafe { is_all_black_avx2(bgra) };
                assert_eq!(black, expected, "avx2 len={len} lit={lit_byte:?}");
            }
        }
    };
    check(&image, None);
    // First, middle and last pixel, without repeating positions on short rows.
    for pos in [0, len / 2, len.saturating_sub(1)].into_iter().take(len) {
        for byte in pos * 4..pos * 4 + 3 {
            image.bgra[byte] = 1;
            check(&image, Some(byte));
            image.bgra[byte] = 0;
        }
    }
}

#[test]
fn simd_is_all_black_matches_scalar_across_positions_and_tails() {
    // Changing only alpha leaves black pixels black, even at full opacity.
    let mut pair = Bitmap::new(Size { w: 2, h: 1 });
    assert!(is_all_black(&pair));
    pair.bgra[3] = 255;
    check_black_channels(pair);

    for w in [0, 1, 3, 7, 8, 9, 15, 16, 17, 31, 32, 33, 65] {
        let mut image = Bitmap::new(Size { w, h: 1 });
        for (i, px) in image.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[3] = ((i * 37) & 0xff) as u8;
        }
        check_black_channels(image);
    }
}

#[test]
fn simd_copy_opaque_row_matches_scalar_across_lengths_and_check_modes() {
    for len in [0usize, 1, 3, 4, 7, 8, 15, 16, 17, 31, 32, 33, 65] {
        let src = random_row(len, 0xDEAD_BEEF);
        let run = |f: fn(&mut [MaybeUninit<u8>], &[u8]) -> u32| -> (Vec<u8>, u32) {
            let mut out = vec![MaybeUninit::new(0x55u8); src.len()];
            let or = f(&mut out, &src);
            // SAFETY: `f` initialized all `src.len()` bytes.
            let bytes = out
                .into_iter()
                .map(|m| unsafe { m.assume_init() })
                .collect();
            (bytes, or)
        };
        let checked = run(copy_opaque_row_scalar::<true>);
        let unchecked = run(copy_opaque_row_scalar::<false>);
        assert_eq!(checked.0, unchecked.0, "scalar pixels len={len}");
        assert_eq!(unchecked.1, 0, "scalar CHECK=false len={len}");

        assert_eq!(
            run(copy_opaque_row::<true>),
            checked,
            "dispatch CHECK=true len={len}"
        );
        assert_eq!(
            run(copy_opaque_row::<false>),
            unchecked,
            "dispatch CHECK=false len={len}"
        );

        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: both callbacks run immediately after the AVX2 check above.
            let got_c = run(|out, src| unsafe { copy_opaque_row_avx2::<true>(out, src) });
            // SAFETY: same AVX2 check as above.
            let got_n = run(|out, src| unsafe { copy_opaque_row_avx2::<false>(out, src) });
            assert_eq!(got_c, checked, "avx2 CHECK=true len={len}");
            assert_eq!(got_n, unchecked, "avx2 CHECK=false len={len}");
        }
    }
}
