use super::*;

fn luma_ref(&[b, g, r, a]: &[u8; 4]) -> u8 {
    let under = 255 - u32::from(a);
    let [b, g, r] = [b, g, r].map(|c| (u32::from(c) + under).min(255));
    ((r * 77 + g * 150 + b * 29 + 128) >> 8) as u8
}

#[test]
fn simd_luma_matches_scalar_for_opaque_transparent_and_all_tail_lengths() {
    for len in [
        0usize,
        1,
        3,
        7,
        8,
        9,
        15,
        16,
        17,
        31,
        32,
        33,
        257,
        PARALLEL_PIXELS + 17,
    ] {
        let mut seed = 0x9E37_79B9u32 ^ (len as u32);
        let mut bgra = vec![0u8; len * 4];
        for px in bgra.as_chunks_mut::<4>().0 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let a = match seed & 3 {
                0 => 255,
                1 => 0,
                _ => (seed >> 24) as u8,
            };
            *px = [(seed >> 2) as u8, (seed >> 10) as u8, (seed >> 18) as u8, a];
        }
        let expected: Vec<u8> = bgra.as_chunks::<4>().0.iter().map(luma_ref).collect();
        assert_eq!(bgra_to_luma(&bgra), expected, "dispatch len={len}");

        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("ssse3") {
                let mut out = vec![std::mem::MaybeUninit::uninit(); len];
                // SAFETY: runtime-checked SSSE3 support above.
                unsafe { fill_luma_ssse3(&bgra, &mut out) };
                let got: Vec<u8> = out
                    .into_iter()
                    // SAFETY: `fill_luma_ssse3` initialized all `len` entries.
                    .map(|m| unsafe { m.assume_init() })
                    .collect();
                assert_eq!(got, expected, "ssse3 len={len}");
            }
            if std::arch::is_x86_feature_detected!("avx2") {
                let mut out = vec![std::mem::MaybeUninit::uninit(); len];
                // SAFETY: runtime-checked AVX2 support above.
                unsafe { fill_luma_avx2(&bgra, &mut out) };
                let got: Vec<u8> = out
                    .into_iter()
                    // SAFETY: `fill_luma_avx2` initialized all `len` entries.
                    .map(|m| unsafe { m.assume_init() })
                    .collect();
                assert_eq!(got, expected, "avx2 len={len}");
            }
        }
    }
}

#[test]
fn adaptive_threshold_matches_rqrr_prepare_bit_for_bit() {
    for (w, h) in [
        (7, 5),
        (16, 8),
        (21, 21),
        (37, 29),
        (257, 64),
        (640, 48),
        (32767, 4),
        (32768, 4),
        (32769, 4),
    ] {
        let mut seed = 0x1234_5678u32 ^ (w as u32 * 31) ^ (h as u32);
        let luma: Vec<u8> = (0..w * h)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed >> 11) as u8
            })
            .collect();
        for flip in [0u8, 255u8] {
            let reference =
                PreparedImage::prepare_from_greyscale(w, h, |x, y| luma[y * w + x] ^ flip);
            let mut thresh = AdaptiveThreshold::new(w);
            let fast = PreparedImage::prepare_from_bitmap(w, h, |x, y| {
                if x == 0 {
                    thresh.threshold_row(&luma[y * w..(y + 1) * w], y, flip);
                }
                thresh.row_black[x] != 0
            });
            for y in 0..h {
                for x in 0..w {
                    assert_eq!(
                        fast.get_pixel_at(x, y),
                        reference.get_pixel_at(x, y),
                        "mismatch at ({x},{y}) for {w}x{h} flip={flip}"
                    );
                }
            }
        }
    }
}

/// A white picture tiled with finder patterns of `module` pixels a module, two
/// modules apart.
fn finder_field(w: u32, h: u32, module: i32) -> Bitmap {
    let mut b = Bitmap {
        size: snip_geometry::Size { w, h },
        bgra: vec![255; w as usize * h as usize * 4],
    };
    let pitch = 9 * module;
    let mut square = |x0: i32, y0: i32, side: i32, grey: u8| {
        for y in y0..(y0 + side).min(h as i32) {
            for x in x0..(x0 + side).min(w as i32) {
                let i = (y as usize * w as usize + x as usize) * 4;
                b.bgra[i..i + 3].fill(grey);
            }
        }
    };
    for y in (0..h as i32).step_by(pitch as usize) {
        for x in (0..w as i32).step_by(pitch as usize) {
            square(x, y, 7 * module, 0);
            square(x + module, y + module, 5 * module, 255);
            square(x + 2 * module, y + 2 * module, 3 * module, 0);
        }
    }
    b
}

/// `text`'s code drawn dark on `b` at (`left`, `top`), `module` pixels a module.
fn draw_code(b: &mut Bitmap, text: &str, left: usize, top: usize, module: usize) {
    let code = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).unwrap();
    let n = code.size() as usize;
    for y in 0..n * module {
        for x in 0..n * module {
            if code.get_module((x / module) as i32, (y / module) as i32) {
                let i = ((top + y) * b.size.w as usize + left + x) * 4;
                b.bgra[i..i + 3].fill(0);
            }
        }
    }
}

/// The binarised picture the fused path would hand `rqrr`, normal polarity.
fn bits_of(b: &Bitmap) -> BitImage {
    let (w, h) = (b.size.w as usize, b.size.h as usize);
    let luma = bgra_to_luma(&b.bgra);
    binarise(&luma, w, h, 0)
}

/// The pictures handed to `rqrr` in this process: their sizes, and how many of their rows
/// cross the middle of a finder pattern, counted once for each it crosses.
static HANDED_OVER: Mutex<Vec<((usize, usize), usize)>> = Mutex::new(Vec::new());

/// Notes that `bits` (`w`×`h`) goes to `rqrr`. Counted here from the pixels alone, by
/// nothing the limits under test use.
pub(super) fn handed_over(bits: &BitImage, w: usize, h: usize) {
    let mut runs = Vec::new();
    let crossed = |y: usize| {
        runs.clear();
        runs.push(0usize);
        for x in 0..w {
            if x > 0 && bits.get(x, y) != bits.get(x - 1, y) {
                runs.push(0);
            }
            *runs.last_mut().unwrap() += 1;
        }
        let dark = usize::from(!bits.get(0, y));
        let finders = runs.windows(5).skip(dark).step_by(2);
        finders
            .filter(|r| [r[1], r[2], r[3], r[4]] == [r[0], 3 * r[0], r[0], r[0]])
            .count()
    };
    let crossed = (0..h).map(crossed).sum();
    HANDED_OVER.lock().unwrap().push(((w, h), crossed));
}

/// The codes in `b`, and how many pictures its search handed to `rqrr`; an error as soon
/// as there are more than `most`, or one shows a field of finder patterns, as `rqrr` may
/// take minutes over it. No clock decides, so a busy machine changes nothing.
fn read_counted(b: Bitmap, most: usize) -> Result<(Vec<QrHit>, usize), Vec<usize>> {
    /// Three rows through each of the sixty finders of twenty codes.
    const ROWS: usize = 180;
    let size = (b.size.w as usize, b.size.h as usize);
    let handed = || -> Vec<usize> {
        let all = HANDED_OVER.lock().unwrap();
        all.iter().filter(|p| p.0 == size).map(|p| p.1).collect()
    };
    let bad = |handed: &[usize]| handed.len() > most || handed.iter().any(|&r| r > ROWS);
    assert!(handed().is_empty(), "{size:?} is another test's size too");
    let read = std::thread::spawn(move || read_qr(&b));
    while !read.is_finished() && !bad(&handed()) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let handed = handed();
    if bad(&handed) {
        return Err(handed);
    }
    Ok((read.join().unwrap(), handed.len()))
}

/// A picture tiled with finder patterns is not handed to `rqrr`, whose time grows
/// faster than the square of their number: the read ends at once with nothing, on the
/// small path and the fused one, up to a whole 4K screen of them, in either polarity (the
/// gaps between them look like finders too when inverted, each part of one huge region).
/// The odd sizes are this test's own.
#[test]
fn a_field_of_finder_patterns_is_not_read() {
    // The last number: how many polarities still go to `rqrr`. It is the inverted one, where
    // that is quick; with pixels this small on a 4K screen it is not.
    for (w, h, module, most) in [
        (320u32, 241u32, 1i32, 1),
        (320, 243, 3, 1),
        (640, 481, 2, 1),
        (960, 541, 3, 1),
        (3840, 2161, 1, 0),
        (3840, 2167, 5, 1),
    ] {
        let read = read_counted(finder_field(w, h, module), most);
        assert!(
            matches!(&read, Ok((hits, _)) if hits.is_empty()),
            "{w} x {h}, {module} px: {read:?}"
        );
    }
    // The count is taken on both paths: a picture of one code does go to `rqrr`.
    for (w, h) in [(320u32, 247u32), (960, 547)] {
        let mut b = Bitmap {
            size: snip_geometry::Size { w, h },
            bgra: vec![255; w as usize * h as usize * 4],
        };
        draw_code(&mut b, "https://example.com", 40, 40, 4);
        let (hits, handed) = read_counted(b, 2).unwrap();
        assert!(
            hits.len() == 1 && handed > 0,
            "{w} x {h}: {hits:?}, {handed}"
        );
    }
}

/// Real layouts are still read whole: a screen above `PARALLEL_PIXELS` with twelve codes
/// of several sizes in rows and columns (36 finders), and finders are counted one per
/// corner mark.
#[test]
fn a_screen_of_many_codes_is_still_read() {
    // What `rqrr` alone finds on the binarised picture, as Facet read it before the cap.
    let rqrr_alone = |bits: &BitImage, w: usize, h: usize| -> Vec<String> {
        let mut img = PreparedImage::prepare_from_bitmap(w, h, |x, y| bits.get(x, y));
        let mut t: Vec<String> = img
            .detect_grids()
            .into_iter()
            .filter_map(|g| g.decode().ok().map(|(_, t)| t))
            .collect();
        t.sort();
        t
    };
    let texts_of = |hits: Vec<QrHit>| -> Vec<String> {
        let mut t: Vec<String> = hits.into_iter().map(|q| q.text).collect();
        t.sort();
        t
    };
    // A screen with three codes of different sizes, as a page shows them; then a screen
    // well above `PARALLEL_PIXELS` (1.23 MP) with twelve, staggered.
    type Layout = (u32, u32, Vec<(usize, usize, usize)>);
    let layouts: [Layout; 2] = [
        (960, 540, vec![(70, 80, 4), (430, 150, 6), (740, 310, 3)]),
        (
            1280,
            960,
            (0..12)
                .map(|i| {
                    let (row, col) = (i / 4, i % 4);
                    (
                        40 + col * 300 + row * 17,
                        40 + row * 300 + col * 23,
                        [3, 4, 5, 6][col],
                    )
                })
                .collect(),
        ),
    ];
    for (w, h, codes) in layouts {
        let mut b = Bitmap {
            size: snip_geometry::Size { w, h },
            bgra: vec![255; w as usize * h as usize * 4],
        };
        let mut texts = Vec::new();
        for (i, &(x, y, module)) in codes.iter().enumerate() {
            let text = format!("https://example.com/sheet/{i}");
            draw_code(&mut b, &text, x, y, module);
            texts.push(text);
        }
        texts.sort();
        let bits = bits_of(&b);
        let most = Work {
            finders: usize::MAX,
            painted: u64::MAX,
        };
        let counted = Regions::of(&bits, w as usize, h as usize)
            .work(most)
            .finders;
        // Three finders a code; a pattern in a code's data that looks like one may count
        // too, but no more than one a code, so these stay well under the cap.
        let n = codes.len();
        assert!(
            (3 * n..=4 * n).contains(&counted) && counted < MAX_FINDERS,
            "{w}x{h}: {counted} finders counted for {n} codes"
        );
        // The cap takes nothing away: the read finds what `rqrr` alone finds.
        let alone = rqrr_alone(&bits, w as usize, h as usize);
        let ours = texts_of(detect_full(&bits, w as usize, h as usize));
        assert_eq!(ours, alone, "{w}x{h}");
        let read = texts_of(read_qr(&b));
        assert!(alone.iter().all(|t| read.contains(t)), "{w}x{h}: {read:?}");
        if n <= 3 {
            assert_eq!(read, texts, "{w}x{h}");
        }
    }
}

#[test]
fn reads_light_and_dark_codes_together() {
    for (w, h) in [(400, 180), (800, 480)] {
        let mut b = Bitmap {
            size: snip_geometry::Size { w, h },
            bgra: vec![255; w as usize * h as usize * 4],
        };
        draw_code(&mut b, "https://example.com", 40, 40, 3);
        draw_code(&mut b, "tel:+390905550142", 260, 40, 3);
        for row in b.bgra.chunks_exact_mut(w as usize * 4) {
            for pixel in row[200 * 4..].as_chunks_mut::<4>().0 {
                for c in &mut pixel[..3] {
                    *c = 255 - *c;
                }
            }
        }
        let hits = read_qr(&b);
        assert_eq!(hits.len(), 2, "{w}x{h}: {hits:?}");
        assert_eq!(hits[0].text, "https://example.com");
        assert!(hits[0].rect.right < 200);
        assert_eq!(hits[1].text, "tel:+390905550142");
        assert!(hits[1].rect.left > 200);
    }

    // Wide fallback (s == 4096) reads a code through the u64 threshold path.
    let mut wide = Bitmap {
        size: snip_geometry::Size { w: 32768, h: 48 },
        bgra: vec![255; 32768 * 48 * 4],
    };
    draw_code(&mut wide, "https://example.com/wide", 100, 2, 1);
    let hits = read_qr(&wide);
    assert_eq!(hits.len(), 1, "wide: {hits:?}");
    assert_eq!(hits[0].text, "https://example.com/wide");
}

#[test]
fn parallel_threshold_and_word_scanner_match_reference_bit_for_bit() {
    // Test non-multiple-of-64 widths, odd/even widths, and a bright-to-constant-grey step
    // that forces stripe-boundary fixup to reconcile upper vs lower fixed points.
    for (w, h) in [(63usize, 40usize), (64, 41), (65, 48), (129, 64), (257, 72)] {
        let mut bgra = vec![0u8; w * h * 4];
        let mut seed = 0x517C_C1B7u32 ^ (w as u32 * 17) ^ (h as u32);
        for y in 0..h {
            for x in 0..w {
                let v = if y < h / 3 {
                    250u8
                } else if y < (2 * h) / 3 {
                    240u8
                } else {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    (seed >> 9) as u8
                };
                let i = (y * w + x) * 4;
                bgra[i..i + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let luma = bgra_to_luma(&bgra);
        let (bits0, hits0, bits1, hits1) = threshold_both_parallel(&bgra, w, h).unwrap();

        for (flip, bits, hits) in [(0u8, &bits0, hits0), (255u8, &bits1, hits1)] {
            let reference =
                PreparedImage::prepare_from_greyscale(w, h, |x, y| luma[y * w + x] ^ flip);
            let mut ref_hits = 0usize;
            for y in 0..h {
                let mut lb = [0usize; 5];
                let mut last = reference.get_pixel_at(0, y) != 0;
                let mut run = 1usize;
                let mut changes = 0usize;
                for x in 0..w {
                    let want = reference.get_pixel_at(x, y) != 0;
                    assert_eq!(
                        bits.get(x, y),
                        want,
                        "bit mismatch ({x},{y}) {w}x{h} flip={flip}"
                    );
                    if x > 0 {
                        if want == last {
                            run += 1;
                        } else {
                            last = want;
                            lb.rotate_left(1);
                            lb[4] = run;
                            run = 1;
                            changes += 1;
                            if !last && changes >= 5 && test_11311(&lb) {
                                ref_hits += 1;
                            }
                        }
                    }
                }
                if last {
                    lb.rotate_left(1);
                    lb[4] = run;
                    changes += 1;
                    if changes >= 5 && test_11311(&lb) {
                        ref_hits += 1;
                    }
                }
            }
            assert_eq!(
                hits, ref_hits,
                "candidate count mismatch {w}x{h} flip={flip}"
            );
        }
    }

    // Also check word scanner explicitly on patterns starting at 0, crossing word 64, and
    // ending flush at `w` (virtual trailing white pixel).
    for w in [7usize, 63, 64, 65, 76, 128, 131] {
        let mut row = vec![0u8; w];
        for (i, b) in [1u8, 0, 1, 1, 1, 0, 1].into_iter().enumerate() {
            if i < w {
                row[i] = b;
            }
            if w >= 7 {
                row[w - 7 + i] = b;
            }
            if w >= 76 {
                row[61 + i] = b;
            }
        }
        let row_words = w.div_ceil(64);
        let mut scalar_words = vec![MaybeUninit::uninit(); row_words];
        pack_row_scalar(&row, &mut scalar_words);
        let scalar_words: Vec<u64> = scalar_words
            .into_iter()
            // SAFETY: `pack_row_scalar` initialized all `row_words` entries.
            .map(|m| unsafe { m.assume_init() })
            .collect();

        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            let mut avx_words = vec![MaybeUninit::uninit(); row_words];
            // SAFETY: runtime-checked AVX2 support above.
            unsafe { pack_row_avx2(&row, &mut avx_words) };
            let avx_words: Vec<u64> = avx_words
                .into_iter()
                // SAFETY: `pack_row_avx2` initialized all `row_words` entries.
                .map(|m| unsafe { m.assume_init() })
                .collect();
            assert_eq!(avx_words, scalar_words, "pack_row_avx2 w={w}");
        }

        let got = scan_row_words(&scalar_words, w);
        let want = if w >= 76 {
            3
        } else if w >= 14 {
            2
        } else {
            1
        };
        assert_eq!(got, want, "expected {want} 1:1:3:1:1 hits for w={w}");
    }
}

#[test]
fn parallel_qr_matches_full_frame_on_marginal_rotated_codes() {
    use qrcodegen::{QrCode, QrCodeEcc};
    use snip_geometry::Size;

    for (text, (w, h), (cx, cy), angle, module, flip, quiet) in [
        (
            "facet test",
            (1024, 512),
            (516, 248),
            6.0_f64,
            2.94,
            0_u8,
            0.0,
        ),
        ("facet test", (1024, 512), (745, 225), 55.0, 4.05, 255, 0.0),
        ("facet test", (1024, 512), (537, 281), 57.0, 4.53, 255, 0.0),
        (
            "https://example.com/rot45",
            (700, 500),
            (480, 270),
            45.0,
            4.0,
            0,
            4.0,
        ),
    ] {
        let code = QrCode::encode_text(text, QrCodeEcc::Medium).unwrap();
        let n = code.size() as f64;
        let bg = 240 ^ flip;
        let fg = 15 ^ flip;
        let mut b = Bitmap {
            size: Size {
                w: w as u32,
                h: h as u32,
            },
            bgra: [bg, bg, bg, 255].repeat(w * h),
        };
        let (sin, cos) = angle.to_radians().sin_cos();
        for y in (cy - 150)..(cy + 150) {
            for x in (cx - 150)..(cx + 150) {
                let dx = (x - cx) as f64;
                let dy = (y - cy) as f64;
                let u = (dx * cos + dy * sin) / module + n * 0.5;
                let v = (-dx * sin + dy * cos) / module + n * 0.5;
                let colour = if u >= 0.0
                    && v >= 0.0
                    && u < n
                    && v < n
                    && code.get_module(u as i32, v as i32)
                {
                    fg
                } else if quiet > 0.0
                    && u >= -quiet
                    && v >= -quiet
                    && u < n + quiet
                    && v < n + quiet
                {
                    250
                } else {
                    continue;
                };
                let j = (y as usize * w + x as usize) * 4;
                b.bgra[j..j + 3].fill(colour);
            }
        }
        let par_hits = read_qr(&b);
        let luma = bgra_to_luma(&b.bgra);
        let mut seq_hits = read_pass(&luma, w, h, 0);
        if seq_hits.is_empty() {
            seq_hits = read_pass(&luma, w, h, 255);
        }
        assert_eq!(seq_hits.len(), 1, "{angle} degrees: expected reference hit");
        assert_eq!(
            par_hits, seq_hits,
            "{angle} degrees: parallel diverged from full-frame"
        );
    }
}
