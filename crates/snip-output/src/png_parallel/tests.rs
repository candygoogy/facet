use super::*;
use crate::encode::tests::{check_paeth, check_png, inflate_idat};
use crate::encode::{decode_png, encode_png, encode_png_fast};
use snip_geometry::Size;

fn paeth_rfc(a: u8, b: u8, c: u8) -> u8 {
    let p = i16::from(a) + i16::from(b) - i16::from(c);
    let pa = (p - i16::from(a)).abs();
    let pb = (p - i16::from(b)).abs();
    let pc = (p - i16::from(c)).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

#[test]
fn avx2_and_scalar_filters_and_adler32_match_reference() {
    // Check every pair of Paeth inputs a and b for each sampled value of c.
    for c in [0u8, 1, 64, 127, 128, 191, 254, 255] {
        for a in 0u8..=255 {
            for b in 0u8..=255 {
                assert_eq!(paeth_scalar(a, b, c), paeth_rfc(a, b, c), "{a} {b} {c}");
            }
        }
    }

    // Verify filter_paeth, filter_adaptive, and adler32 across odd lengths and > 5552 bytes.
    for (bpp, len) in [(3, 3), (3, 99), (3, 1923), (4, 4), (4, 132), (4, 6000)] {
        let prev: Vec<u8> = (0..len).map(|i| ((i * 37) ^ (i >> 2)) as u8).collect();
        let cur: Vec<u8> = (0..len).map(|i| (i * 53 + 17) as u8).collect();

        let mut want_p = vec![0u8; len];
        let mut got_p = vec![0u8; len];
        filter_paeth_scalar(bpp, &prev, &cur, &mut want_p);
        filter_paeth(bpp, &prev, &cur, &mut got_p);
        assert_eq!(got_p, want_p, "paeth bpp={bpp} len={len}");

        let mut scratch_s = vec![0u8; len * 4];
        let mut scratch_d = vec![0u8; len * 4];
        let (ts, os) = filter_adaptive_scalar(bpp, &prev, &cur, &mut scratch_s);
        let (td, od) = filter_adaptive(bpp, &prev, &cur, &mut scratch_d);
        assert_eq!((td, od), (ts, os), "adaptive winner bpp={bpp} len={len}");
        assert_eq!(
            &scratch_d[od..od + len],
            &scratch_s[os..os + len],
            "adaptive bytes bpp={bpp} len={len}"
        );

        assert_eq!(adler32(1, &cur), adler32_scalar(1, &cur), "adler len={len}");
        let split = len / 3;
        let a1 = adler32(1, &cur[..split]);
        let a2 = adler32(1, &cur[split..]);
        assert_eq!(
            adler32_combine(a1, a2, len - split),
            adler32_scalar(1, &cur),
            "adler combine len={len}"
        );
    }
}

#[test]
fn parallel_png_falls_back_to_rgba_for_late_transparency_and_honours_stop() {
    use std::cell::Cell;

    let (w, h) = (701u32, 413u32); // Odd dimensions > PARALLEL_PIXELS.
    let mut opaque = Bitmap::new(Size { w, h });
    opaque.bgra.fill(255);
    let mut transparent = opaque.clone();
    let mid_last = (((h - 2) * w + w / 2) * 4) as usize;
    transparent.bgra[mid_last..mid_last + 4].copy_from_slice(&[20, 40, 60, 128]);
    check_png(&transparent, png::ColorType::Rgba);

    // `stop` returning true on the second check cancels mid-encode after wave 0.
    let calls = Cell::new(0);
    let cancelled = encode_png_fast(&opaque, || {
        calls.set(calls.get() + 1);
        calls.get() >= 2
    });
    assert_eq!(cancelled, None);
    assert_eq!(calls.get(), 2);
    // Atomic stop path round-trips when false and cancels immediately when true.
    let stop = AtomicBool::new(false);
    let p_atomic = crate::encode::encode_png_fast_atomic(&opaque, &stop).unwrap();
    assert_eq!(decode_png(&p_atomic).as_ref(), Some(&opaque));
    stop.store(true, Ordering::Release);
    assert_eq!(crate::encode::encode_png_fast_atomic(&opaque, &stop), None);
}

#[test]
fn fast_deflate_round_trips_zero_runs_across_word_boundaries() {
    use std::io::Read;

    let tables = fast_huff_tables();

    // Exhaustive zero-run lengths 0..=1024 (covering 1..=4, 256..=262, 514..=520, etc.)
    // interleaved with 1..=8 non-zero prefix bytes across all 8-byte word alignments.
    let mut raw = Vec::new();
    for zeros in 0..=1024usize {
        for prefix in 1..=8u8 {
            raw.extend(std::iter::repeat_n(prefix, prefix as usize));
            raw.resize(raw.len() + zeros, 0);
        }
    }
    let mut zlib = vec![0x78u8, 0x01];
    let mut bw = FastBitWriter::start(&mut zlib, &tables.header_final);
    bw.write_data(&raw, tables);
    bw.finish(true, tables);
    zlib.extend_from_slice(&adler32(1, &raw).to_be_bytes());
    let mut decoded = Vec::with_capacity(raw.len());
    flate2::read::ZlibDecoder::new(&zlib[..])
        .read_to_end(&mut decoded)
        .unwrap();
    assert_eq!(decoded, raw);
}

fn noisy_picture(w: u32, h: u32, semi: bool, seed: &mut u32) -> Bitmap {
    let mut rng = *seed;
    let mut b = Bitmap::new(Size { w, h });
    for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        let a = if semi {
            (rng as u8).max(1)
        } else if i + 2 == (w * h) as usize {
            17 // late non-corner transparent pixel forces RGB -> RGBA retry
        } else {
            255
        };
        let pre = |v: u8| ((u32::from(v) * u32::from(a) + 127) / 255) as u8;
        *px = [
            pre((rng >> 8) as u8),
            pre((rng >> 16) as u8),
            pre((rng >> 24) as u8),
            a,
        ];
    }
    *seed = rng;
    b
}

#[test]
fn parallel_png_recovers_straight_samples_across_idat_chunks() {
    use std::io::Cursor;
    let un = |c: u8, a: u8| -> u8 {
        if a == 0 {
            0
        } else {
            ((u32::from(c.min(a)) * 255 + u32::from(a) / 2) / u32::from(a)) as u8
        }
    };
    let mut rng = 0x1735_9ABDu32;
    let mut max_idat_chunks = 0usize;
    for (w, h, semi) in [
        (512u32, 512u32, false),
        (513, 512, false),
        (4097, 64, false),
        (701, 413, true),  // fast parallel multi-IDAT
        (1025, 513, true), // both default (4-stripe) and fast parallel multi-IDAT
    ] {
        let b = noisy_picture(w, h, semi, &mut rng);

        for fast in [false, true] {
            let bytes = if fast {
                encode_png_fast(&b, || false).unwrap()
            } else {
                encode_png(&b)
            };

            let (_, idat_chunks) = inflate_idat(&bytes);
            max_idat_chunks = max_idat_chunks.max(idat_chunks);

            // Decode with `png` directly and compare every straight RGB(A) sample to oracle.
            let mut rdr = png::Decoder::new(Cursor::new(&bytes)).read_info().unwrap();
            let mut out = vec![0u8; rdr.output_buffer_size().unwrap()];
            let info = rdr.next_frame(&mut out).unwrap();
            let n = info.color_type.samples();
            assert_eq!((info.width, info.height), (w, h));
            for (p, q) in b.bgra.as_chunks::<4>().0.iter().zip(out.chunks_exact(n)) {
                let a = p[3];
                let want = [un(p[2], a), un(p[1], a), un(p[0], a), a];
                assert_eq!(q, &want[..n], "oracle mismatch {w}x{h} fast={fast}");
            }
        }
    }
    assert!(
        max_idat_chunks >= 3,
        "expected multi-IDAT PNG (>= 3 chunks), got {max_idat_chunks}"
    );
}

#[test]
fn parallel_png_save_completes_under_continuous_overlapping_copies() {
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    snip_win::with_overlapping_copies(|| {
        let mut flat = Bitmap::new(Size { w: 512, h: 512 });
        flat.bgra.fill(255);
        assert!(parallel_size(flat.size));

        // Start the limit in the worker. A late receiver must still catch a
        // slow job, and starting the thread isn't part of the job.
        const LIMIT: Duration = Duration::from_millis(250);
        let (ready, started) = channel();
        let (done_tx, done_rx) = channel();
        let save_handle = std::thread::spawn(move || {
            let start = Instant::now();
            ready.send(()).unwrap();
            let png = encode_png(&flat);
            let _ = done_tx.send((png.len(), start.elapsed()));
        });
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        let flat_len = done_rx.recv_timeout(LIMIT);
        assert!(
            matches!(flat_len, Ok((len, took)) if len > 0 && took <= LIMIT),
            "flat 512x512 save starved under continuous overlapping copies: {flat_len:?}"
        );
        assert!(save_handle.join().is_ok());
    });
}

#[test]
fn fast_png_identical_rows_match_reference_adler_and_paeth() {
    for start in [1u32, 0x0001_fffd, 0xfff0_ffef, 0x1234_5678] {
        for row_bytes in [1usize, 3, 4, 7, 15, 16, 100, 65520, 65521, 65522] {
            let mut row = vec![0u8; row_bytes + 1];
            row[0] = 4;
            assert_eq!(
                adler32_paeth_zero_row(start, row_bytes),
                adler32(start, &row),
                "adler mismatch for start={start:#x} row_bytes={row_bytes}"
            );
        }
    }
    // Opaque + semi-transparent bitmaps with runs of identical rows crossing stripe boundaries.
    for alpha in [255u8, 128u8] {
        let mut bmp = Bitmap::new(Size { w: 512, h: 520 });
        for y in 0..520usize {
            let band = y / 13;
            let row = &mut bmp.bgra[y * 512 * 4..(y + 1) * 512 * 4];
            for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let v = ((x * 5 + band * 29) & 0xff) as u8;
                let a = if y == 400 && x == 17 { alpha } else { 255 };
                let premul = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
                *px = [
                    premul(v),
                    premul(v.wrapping_add(40)),
                    premul(v.wrapping_add(80)),
                    a,
                ];
            }
        }
        let png = encode_png_fast(&bmp, || false).unwrap();
        let dec = decode_png(&png).unwrap();
        assert_eq!(dec.bgra, bmp.bgra, "alpha={alpha} decoded mismatch");
        check_paeth(&png, bmp.size, if alpha == 255 { 3 } else { 4 });
    }
}
