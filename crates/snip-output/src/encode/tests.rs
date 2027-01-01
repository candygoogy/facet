use super::*;
use snip_geometry::{Bitmap, Size};

/// Straight-alpha BGRA of the test picture at `x`, `y`. The partly transparent pixels use
/// alpha 51 and colours that are multiples of 5, so premultiplying them is exact.
fn straight(x: u32, y: u32) -> [u8; 4] {
    match (x * 7 + y * 3) % 4 {
        0 => [0, 0, 0, 0],
        1 => [((x * 5) % 255) as u8, ((y * 5) % 255) as u8, 200, 51],
        _ => [(x % 256) as u8, (y % 256) as u8, ((x ^ y) % 256) as u8, 255],
    }
}

/// The test picture, premultiplied as `Bitmap` holds it.
pub(crate) fn pattern(w: u32, h: u32) -> Bitmap {
    let mut b = Bitmap::new(Size { w, h });
    for y in 0..h {
        for x in 0..w {
            let [sb, sg, sr, a] = straight(x, y);
            let pre = |c: u8| (u32::from(c) * u32::from(a) / 255) as u8;
            let at = ((y * w + x) * 4) as usize;
            b.bgra[at..at + 4].copy_from_slice(&[pre(sb), pre(sg), pre(sr), a]);
        }
    }
    b
}

/// Check a complete PNG stream and return the still-filtered rows and IDAT chunk count.
#[track_caller]
pub(crate) fn inflate_idat(bytes: &[u8]) -> (Vec<u8>, usize) {
    use std::io::Read;

    let mut pos = 8;
    let mut idat = Vec::new();
    let mut chunks = 0;
    while pos < bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let end = pos + 8 + len;
        if &bytes[pos + 4..pos + 8] == b"IDAT" {
            assert!(len <= CHUNK_BYTES, "IDAT len {len} > {CHUNK_BYTES}");
            idat.extend_from_slice(&bytes[pos + 8..end]);
            chunks += 1;
        }
        pos = end + 4;
    }
    assert_eq!(pos, bytes.len());
    assert_eq!(&bytes[pos - 8..pos - 4], b"IEND");
    let mut z = flate2::read::ZlibDecoder::new(&idat[..]);
    let mut raw = Vec::new();
    z.read_to_end(&mut raw).unwrap();
    assert_eq!(z.total_in(), idat.len() as u64);
    (raw, chunks)
}

#[track_caller]
pub(crate) fn check_paeth(bytes: &[u8], size: Size, channels: usize) {
    let (raw, _) = inflate_idat(bytes);
    let row = 1 + size.w as usize * channels;
    assert_eq!(raw.len(), row * size.h as usize);
    assert!(
        raw.chunks(row).all(|r| r[0] == 4),
        "a row not filtered with Paeth"
    );
}

#[test]
fn png_round_trips_across_band_boundaries() {
    let b = pattern(64, BAND_ROWS as u32 * 2 + 3);
    let png = encode_png_fast(&b, || false).unwrap();
    assert_eq!(decode_png(&png).as_ref(), Some(&b));
    assert_eq!(decode_png(&encode_png(&b)).as_ref(), Some(&b));
}

/// The colour type in the header of `bytes`.
fn colour_of(bytes: &[u8]) -> png::ColorType {
    let reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .unwrap();
    reader.info().color_type
}

/// The test picture with every pixel made opaque.
fn opaque(w: u32, h: u32) -> Bitmap {
    let mut b = pattern(w, h);
    for px in b.bgra.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    b
}

#[track_caller]
pub(crate) fn check_png(b: &Bitmap, colour: png::ColorType) {
    for bytes in [encode_png(b), encode_png_fast(b, || false).unwrap()] {
        assert_eq!(colour_of(&bytes), colour);
        assert_eq!(decode_png(&bytes).as_ref(), Some(b));
    }
}

#[test]
fn one_transparent_pixel_keeps_rgba() {
    let mut b = opaque(64, BAND_ROWS as u32 * 3);
    check_png(&b, png::ColorType::Rgb);
    // A non-corner pixel in the last band still forces a restart.
    let end = b.bgra.len();
    b.bgra[end - 8..end - 4].fill(0);
    check_png(&b, png::ColorType::Rgba);
}

/// Reference for [`decode_png`], converting a full decoded buffer to BGRA pixel by pixel.
fn decode_png_two_pass(bytes: &[u8]) -> Option<Bitmap> {
    // The default limit (64 MiB) is below a picture spanning several 4K monitors.
    let limits = png::Limits { bytes: 1 << 30 };
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(bytes), limits);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    // png's limits leave out the output buffer, sized from the header alone.
    let (w, h) = (reader.info().width, reader.info().height);
    let len = reader.output_buffer_size()?;
    if !decodable(w, h) || len as u64 > MAX_DECODED_BYTES {
        return None;
    }
    let mut buf = vec![0; len];
    let info = reader.next_frame(&mut buf).ok()?;
    let samples = info.color_type.samples();
    let size = Size {
        w: info.width,
        h: info.height,
    };
    let mut bgra = Vec::with_capacity(size.w as usize * size.h as usize * 4);
    for y in 0..info.height as usize {
        let row = buf
            .get(y * info.line_size..)?
            .get(..info.width as usize * samples)?;
        for s in row.chunks_exact(samples) {
            let (r, g, b, a) = match *s {
                [v] => (v, v, v, 255),
                [v, a] => (v, v, v, a),
                [r, g, b] => (r, g, b, 255),
                [r, g, b, a] => (r, g, b, a),
                _ => return None,
            };
            bgra.extend_from_slice(&premultiply([b, g, r, a]));
        }
    }
    Some(Bitmap { size, bgra })
}

/// Every colour type and bit depth, widths not a multiple of 4: the
/// one-pass decoder gives what the two-pass one gave.
#[test]
fn decode_matches_the_two_pass_decoder_for_every_colour_type() {
    use png::{BitDepth, ColorType};
    let (w, h) = (13u32, 7u32);
    let kinds = [
        (ColorType::Grayscale, BitDepth::Eight, 1),
        (ColorType::Grayscale, BitDepth::Sixteen, 2),
        (ColorType::GrayscaleAlpha, BitDepth::Eight, 2),
        (ColorType::Rgb, BitDepth::Eight, 3),
        (ColorType::Rgb, BitDepth::Sixteen, 6),
        (ColorType::Rgba, BitDepth::Eight, 4),
        (ColorType::Rgba, BitDepth::Sixteen, 8),
    ];
    for (colour, depth, bytes_pp) in kinds {
        let data: Vec<u8> = (0..w * h * bytes_pp)
            .map(|i| (i.wrapping_mul(37) ^ (i >> 3)) as u8)
            .collect();
        let mut png_bytes = Vec::new();
        {
            let mut e = png::Encoder::new(&mut png_bytes, w, h);
            e.set_color(colour);
            e.set_depth(depth);
            let mut wr = e.write_header().unwrap();
            wr.write_image_data(&data).unwrap();
        }
        let want = decode_png_two_pass(&png_bytes);
        assert!(want.is_some(), "{colour:?} {depth:?}");
        assert_eq!(decode_png(&png_bytes), want, "{colour:?} {depth:?}");
    }
    // Opaque and partly transparent pictures of odd widths, through the encoders.
    for w in [1, 3, 5, 6, 7, 9] {
        for b in [opaque(w, 5), pattern(w, 5)] {
            let bytes = encode_png(&b);
            assert_eq!(decode_png(&bytes), decode_png_two_pass(&bytes));
            assert_eq!(decode_png(&bytes).as_ref(), Some(&b));
        }
    }
}

#[test]
fn multi_band_jpg_round_trips() {
    // Taller than BAND_ROWS so WIC receives several WritePixels bands.
    let (w, h) = (64u32, BAND_ROWS as u32 * 3 + 5);
    let mut b = Bitmap::new(Size { w, h });
    for y in 0..h {
        for x in 0..w {
            let at = ((y * w + x) * 4) as usize;
            let px = if y < BAND_ROWS as u32 {
                if x < 16 {
                    [0, 0, 128, 128]
                } else {
                    [0, 0, 0, 0]
                }
            } else if y < BAND_ROWS as u32 * 2 {
                [20, 40, 220, 255] // opaque red
            } else {
                [220, 40, 20, 255] // opaque blue
            };
            b.bgra[at..at + 4].copy_from_slice(&px);
        }
    }
    let bytes = encode_jpg(&b, 95);
    let decoded = crate::open_picture_bytes(&bytes).unwrap();
    assert_eq!(decoded.size, b.size);
    let top = decoded.pixel(32, 4).unwrap();
    let mid = decoded.pixel(32, BAND_ROWS as u32 + 8).unwrap();
    let bot = decoded.pixel(32, BAND_ROWS as u32 * 2 + 8).unwrap();
    assert!(top[..3].iter().all(|&c| c >= 245), "top {top:?}");
    assert!(mid[2] >= 200 && mid[0] <= 40, "mid {mid:?}");
    assert!(bot[0] >= 200 && bot[2] <= 40, "bot {bot:?}");
    let jpg = crate::open_picture_bytes(&encode_jpg(&b, 100)).unwrap();
    for (x, want) in [(8, [127, 127, 255, 255]), (32, [255; 4])] {
        let got = jpg.pixel(x, 8).unwrap();
        assert!(
            got.into_iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 3),
            "{got:?}"
        );
    }
}

/// The reciprocal table in `unpremultiply` matches exact integer division for every
/// `(c, a)` pair in `0..=255 x 0..=255`, including invalid out-of-range `c > a`.
#[test]
fn unpremultiply_matches_division_for_every_channel_and_alpha() {
    for a in 0u8..=255 {
        for c in 0u8..=255 {
            let want = match a {
                0 => 0,
                255 => c,
                _ => {
                    let a32 = u32::from(a);
                    ((u32::from(c.min(a)) * 255 + a32 / 2) / a32) as u8
                }
            };
            assert_eq!(
                unpremultiply([c, c, c, a]),
                [want, want, want, a],
                "c={c}, a={a}"
            );
        }
    }
}

/// Every `(c, a)` pair once (colours above alpha included), with runs of 1 to 40 opaque
/// or fully transparent pixels (the transparent ones with colour left in them) in
/// between, so that every kind of SIMD block (all opaque, all clear, mixed) turns up at
/// every alignment.
pub(crate) fn alpha_corpus() -> Vec<u8> {
    let mut seed = 0x2545_F491u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let mut out = Vec::new();
    for a in 0u8..=255 {
        for c in 0u8..=255 {
            out.extend_from_slice(&[c, c.wrapping_mul(7), c ^ 0x5A, a]);
            if c % 32 == 31 {
                let n = next();
                let alpha = if n & 0x100 == 0 { 255 } else { 0 };
                for _ in 0..n % 40 + 1 {
                    let v = next();
                    out.extend_from_slice(&[v as u8, (v >> 8) as u8, (v >> 16) as u8, alpha]);
                }
            }
        }
    }
    out
}

/// Runs `f` (one row of BGRA in, one of the same length out) on all of `corpus` and on
/// slices of it of many lengths and alignments, and checks every pixel against `want`.
pub(crate) fn check_rows(
    name: &str,
    corpus: &[u8],
    f: &dyn Fn(&[u8], &mut [u8]),
    want: &dyn Fn([u8; 4]) -> [u8; 4],
) {
    let pixels = corpus.len() / 4;
    let mut slices = vec![(0, pixels)];
    let lens = (0..=40).chain([63, 64, 65, 127, 128, 129]);
    for start in (0..pixels.saturating_sub(200)).step_by(16_381) {
        for off in 0..8 {
            slices.extend(lens.clone().map(|len| (start + off, len)));
        }
    }
    let mut got = Vec::with_capacity(corpus.len());
    for (start, len) in slices {
        let src = &corpus[start * 4..(start + len) * 4];
        got.clear();
        got.resize(src.len(), 0xA5);
        f(src, &mut got);
        for (i, (g, s)) in got
            .as_chunks::<4>()
            .0
            .iter()
            .zip(src.as_chunks::<4>().0)
            .enumerate()
        {
            assert_eq!(
                *g,
                want(*s),
                "{name}: start {start} len {len} pixel {i} of {s:?}"
            );
        }
    }
}

/// Each SIMD level of each converter, called directly (so a PC without AVX2 or SSSE3
/// runs code these tests have run too), gives what the per-pixel definition gives.
#[test]
fn every_simd_level_of_every_converter_matches_the_per_pixel_definition() {
    let corpus = alpha_corpus();
    let straight_rgba = |p: [u8; 4]| {
        let [b, g, r, a] = unpremultiply(p);
        [r, g, b, a]
    };
    let premul_bgra = |p: [u8; 4]| premultiply([p[2], p[1], p[0], p[3]]);
    let in_place = |g: fn(&mut [u8])| {
        move |src: &[u8], dst: &mut [u8]| {
            dst.copy_from_slice(src);
            g(dst);
        }
    };
    check_rows("to_rgba scalar", &corpus, &to_rgba_scalar, &straight_rgba);
    check_rows("to_rgba", &corpus, &to_rgba, &straight_rgba);
    let rgba_scalar = in_place(rgba_to_bgra_in_place_scalar);
    check_rows("rgba_to_bgra scalar", &corpus, &rgba_scalar, &premul_bgra);
    let rgba_any = in_place(rgba_to_bgra_in_place);
    check_rows("rgba_to_bgra", &corpus, &rgba_any, &premul_bgra);
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("ssse3") {
            // SAFETY: SSSE3 is there (checked above).
            let f = |s: &[u8], d: &mut [u8]| unsafe { straight_ssse3::<true>(s, d) };
            check_rows("to_rgba ssse3", &corpus, &f, &straight_rgba);
            // SAFETY: as above.
            let f = in_place(|p| unsafe {
                let ptr = p.as_mut_ptr();
                premultiply_ssse3::<true>(ptr, ptr, p.len())
            });
            check_rows("rgba_to_bgra ssse3", &corpus, &f, &premul_bgra);
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 is there (checked above).
            let f = |s: &[u8], d: &mut [u8]| unsafe { straight_avx2::<true>(s, d) };
            check_rows("to_rgba avx2", &corpus, &f, &straight_rgba);
            // SAFETY: as above.
            let f = in_place(|p| unsafe {
                let ptr = p.as_mut_ptr();
                premultiply_avx2::<true>(ptr, ptr, p.len())
            });
            check_rows("rgba_to_bgra avx2", &corpus, &f, &premul_bgra);
        }
    }

    // Over white, 4 bytes in and 3 out; RGB to BGRA in place, 3 in and 4 out.
    let over = |[b, g, r, a]: [u8; 4]| [b, g, r].map(|c| c.saturating_add(255 - a));
    type Row = fn(&[u8], &mut [u8]);
    type InPlace = fn(&mut [u8]);
    let mut levels: Vec<(&str, Row, InPlace)> = vec![(
        "scalar",
        bgra_to_bgr_over_white_scalar,
        rgb_to_bgra_in_place_scalar,
    )];
    levels.push(("dispatch", bgra_to_bgr_over_white, rgb_to_bgra_in_place));
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("ssse3") {
        fn over_ssse3(s: &[u8], d: &mut [u8]) {
            // SAFETY: the caller checked for SSSE3.
            unsafe { bgra_to_bgr_over_white_ssse3(s, d) }
        }
        fn rgb_ssse3(p: &mut [u8]) {
            // SAFETY: the caller checked for SSSE3.
            unsafe { rgb_to_bgra_in_place_ssse3(p) }
        }
        levels.push(("ssse3", over_ssse3, rgb_ssse3));
    }
    let pixels = corpus.len() / 4;
    for (name, to_bgr, rgb_to_bgra) in levels {
        for (start, len) in (0..=70).map(|l| (l * 13, l)).chain([(0, pixels)]) {
            let src = &corpus[start * 4..(start + len) * 4];
            let mut bgr = vec![0xA5; len * 3];
            to_bgr(src, &mut bgr);
            let want: Vec<u8> = src
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|&p| over(p))
                .collect();
            assert_eq!(bgr, want, "over white {name}: len {len}");

            let mut px = vec![0xA5; len * 4];
            px[..len * 3].copy_from_slice(&src[..len * 3]);
            rgb_to_bgra(&mut px);
            let want: Vec<u8> = src[..len * 3]
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|&[r, g, b]| [b, g, r, 255])
                .collect();
            assert_eq!(px, want, "rgb to bgra {name}: len {len}");
        }
    }
}
