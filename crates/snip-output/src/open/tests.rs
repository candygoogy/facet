use std::io::Write;
use std::path::PathBuf;

use super::*;
use crate::encode::{encode_jpg, encode_png};

fn scratch_dir(tag: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .join("target")
        .join("tmp")
        .join(format!("snip-output-open-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 3 x 2 asymmetric picture where every pixel has a distinct colour.
fn asymmetric_3x2() -> Bitmap {
    let pixels: [[u8; 4]; 6] = [
        [10, 20, 240, 255],  // (0,0) red
        [20, 230, 30, 255],  // (1,0) green
        [240, 40, 20, 255],  // (2,0) blue
        [30, 220, 230, 255], // (0,1) yellow
        [220, 30, 230, 255], // (1,1) magenta
        [230, 220, 30, 255], // (2,1) cyan
    ];
    let mut b = Bitmap::new(Size { w: 3, h: 2 });
    for (i, px) in pixels.iter().enumerate() {
        b.bgra[i * 4..i * 4 + 4].copy_from_slice(px);
    }
    b
}

fn px_at(b: &Bitmap, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * b.size.w + x) * 4) as usize;
    [b.bgra[i], b.bgra[i + 1], b.bgra[i + 2], b.bgra[i + 3]]
}

/// Builds a 24-bit uncompressed bottom-up BMP for `b` (opaque pixels).
fn make_bmp_24(b: &Bitmap) -> Vec<u8> {
    let w = b.size.w as usize;
    let h = b.size.h as usize;
    let stride = (w * 3).div_ceil(4) * 4;
    let pixel_bytes = stride * h;
    let file_size = 54 + pixel_bytes;
    let mut out = Vec::with_capacity(file_size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    for y in (0..h).rev() {
        let row_start = out.len();
        for x in 0..w {
            let p = px_at(b, x as u32, y as u32);
            out.extend_from_slice(&[p[0], p[1], p[2]]);
        }
        out.resize(row_start + stride, 0);
    }
    out
}

/// Builds a minimal valid 1x1 lossless WebP (VP8L) containing one RGBA pixel.
fn make_webp_1x1_rgba(r: u8, g: u8, b: u8, a: u8) -> Vec<u8> {
    webp_riff(&webp_vp8l_chunk(1, 1, r, g, b, a))
}

/// Inserts an EXIF APP1 segment with Orientation = `orientation` right after JPEG SOI.
fn with_exif_orientation(jpg: &[u8], orientation: u16) -> Vec<u8> {
    assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
    let mut tiff = b"Exif\0\0".to_vec();
    tiff.extend_from_slice(&tiff_orientation_bytes(orientation));

    let mut out = Vec::with_capacity(jpg.len() + tiff.len() + 4);
    out.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xE1]);
    out.extend_from_slice(&((tiff.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(&tiff);
    out.extend_from_slice(&jpg[2..]);
    out
}

#[test]
fn two_reads_keep_the_boundary_and_the_last_partial_row_group() {
    let size = Size { w: 137, h: 739 };
    let mut picture = Bitmap::new(size);
    for (i, p) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let a = if i % 23 == 0 { 53 } else { 255 };
        *p = [(i as u8).min(a), (i >> 7) as u8 % a, a, a];
    }
    let _com = Com::init(COINIT_MULTITHREADED).unwrap();
    for bytes in [encode_png(&picture), encode_jpg(&picture, 90)] {
        // The input is below the threshold so this is a single read.
        let expected = open_picture_bytes(&bytes).unwrap();
        assert_eq!(expected.size, size);
        // SAFETY: COM is initialized and the stream's buffer outlives
        // the decoder. The input determines the checked size and stride.
        let actual = unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
            let stream = factory.CreateStream().unwrap();
            stream.InitializeFromMemory(&bytes).unwrap();
            let decoder = factory
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
                .unwrap();
            let frame = decoder.GetFrame(0).unwrap();
            let source: IWICBitmapSource = frame.cast().unwrap();
            let converted =
                WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &source).unwrap();
            read_ahead(&converted, size.w, size.h, size.w * 4).unwrap()
        };
        assert!(actual == expected);
    }
}

#[test]
fn opens_png_jpg_bmp_and_webp_and_unlocks_file() {
    let dir = scratch_dir("formats");
    let src = asymmetric_3x2();

    // PNG
    let png_path = dir.join("test.png");
    std::fs::write(&png_path, encode_png(&src)).unwrap();
    let got_png = open_picture(&png_path).unwrap();
    assert_eq!(got_png, src);
    // Must not stay locked after reading: immediate remove succeeds.
    std::fs::remove_file(&png_path).unwrap();

    // JPG
    let jpg_path = dir.join("test.jpg");
    std::fs::write(&jpg_path, encode_jpg(&src, 100)).unwrap();
    let got_jpg = open_picture(&jpg_path).unwrap();
    assert_eq!(got_jpg.size, src.size);
    std::fs::remove_file(&jpg_path).unwrap();

    // BMP
    let bmp_path = dir.join("test.bmp");
    std::fs::write(&bmp_path, make_bmp_24(&src)).unwrap();
    let got_bmp = open_picture(&bmp_path).unwrap();
    assert_eq!(got_bmp, src);
    std::fs::remove_file(&bmp_path).unwrap();

    // WebP (with transparency!)
    let webp_path = dir.join("test.webp");
    std::fs::write(&webp_path, make_webp_1x1_rgba(200, 100, 50, 128)).unwrap();
    match open_picture(&webp_path) {
        Ok(got) => {
            assert_eq!(got.size, Size { w: 1, h: 1 });
            // Premultiplied BGRA at alpha 128: (~25, ~50, ~100, 128).
            let p = px_at(&got, 0, 0);
            assert_eq!(p[3], 128);
            assert!((i16::from(p[2]) - 100).abs() <= 1, "red {p:?}");
            assert!((i16::from(p[1]) - 50).abs() <= 1, "green {p:?}");
            assert!((i16::from(p[0]) - 25).abs() <= 1, "blue {p:?}");
        }
        // If this machine does not have Windows' WebP Image Extension, we report MissingWebpCodec.
        Err(OpenError::MissingWebpCodec) => {}
        Err(other) => panic!("unexpected WebP error: {other:?}"),
    }
    std::fs::remove_file(&webp_path).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn opening_rgba_png_premultiplies_translucent_pixels() {
    // 1. Transparency (straight RGBA -> premultiplied BGRA).
    let mut trans_png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut trans_png, 2, 1);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        // Pixel 0: transparent; Pixel 1: half-alpha red (200, 100, 0, 128) -> premul (100, 50, 0, 128).
        w.write_image_data(&[10, 20, 30, 0, 200, 100, 0, 128])
            .unwrap();
    }
    let got = open_picture_bytes(&trans_png).unwrap();
    assert_eq!(px_at(&got, 0, 0), [0, 0, 0, 0]);
    let p1 = px_at(&got, 1, 0);
    assert_eq!(p1[3], 128);
    assert!((i16::from(p1[2]) - 100).abs() <= 1);
    assert!((i16::from(p1[1]) - 50).abs() <= 1);
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(24))]
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(24))]

    #[test]
    fn sideways_strips_keep_every_pixel(
        w in 1u32..93, h in 1u32..147, rows in 1usize..69
    ) {
        let mut original = Bitmap::new(Size { w, h });
        for (i, p) in original.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = (i as u32).to_le_bytes();
        }
        for orientation in 5..=8 {
            let mut out = Bitmap::new(Size { w: h, h: w });
            for (i, strip) in original.bgra.chunks(w as usize * 4 * rows).enumerate() {
                turn_rows(&mut out, strip, i * rows, orientation);
            }
            for y in 0..h {
                for x in 0..w {
                    let (col, row) = match orientation {
                        5 => (y, x),
                        6 => (h - 1 - y, x),
                        7 => (h - 1 - y, w - 1 - x),
                        _ => (y, w - 1 - x),
                    };
                    proptest::prop_assert_eq!(out.pixel(col, row), original.pixel(x, y));
                }
            }
        }
    }
}

#[test]
fn a_large_sideways_png_keeps_its_last_partial_strip() {
    let (w, h) = (3841, 2161);
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, w, h);
        encoder.set_color(png::ColorType::Grayscale);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_chunk(png::chunk::ChunkType(*b"eXIf"), &tiff_orientation_bytes(6))
            .unwrap();
        let mut pixels = vec![255; (w * h) as usize];
        for y in [0, 7, 8, 63, 64, h - 2, h - 1] {
            pixels[(y * w) as usize] = 18;
            pixels[((y + 1) * w - 1) as usize] = 39;
        }
        writer.write_image_data(&pixels).unwrap();
    }
    let picture = open_picture_bytes(&bytes).unwrap();
    assert_eq!(picture.size, Size { w: h, h: w });
    for y in [0, 7, 8, 63, 64, h - 2, h - 1] {
        assert_eq!(px_at(&picture, h - 1 - y, 0), [18, 18, 18, 255]);
        assert_eq!(px_at(&picture, h - 1 - y, w - 1), [39, 39, 39, 255]);
    }
}

#[test]
fn follows_exif_orientation_for_all_eight_cases() {
    // Use solid 16x16 blocks (3x2 grid -> 48x32) so JPEG compression preserves corner colours.
    let tile = 16u32;
    let corners: [[u8; 4]; 6] = [
        [10, 10, 240, 255],  // (0,0) red
        [10, 240, 10, 255],  // (1,0) green
        [240, 10, 10, 255],  // (2,0) blue
        [10, 240, 240, 255], // (0,1) yellow
        [240, 10, 240, 255], // (1,1) magenta
        [240, 240, 10, 255], // (2,1) cyan
    ];
    // Build stored image as it would appear on disk for each EXIF orientation 1..=8.
    let stored_for = |orientation: u16| -> Bitmap {
        let (gw, gh) = if orientation >= 5 {
            (2u32, 3u32)
        } else {
            (3u32, 2u32)
        };
        let mut b = Bitmap::new(Size {
            w: gw * tile,
            h: gh * tile,
        });
        for vy in 0..2u32 {
            for vx in 0..3u32 {
                let (sx, sy) = match orientation {
                    1 => (vx, vy),
                    2 => (2 - vx, vy),
                    3 => (2 - vx, 1 - vy),
                    4 => (vx, 1 - vy),
                    5 => (vy, vx),
                    6 => (vy, 2 - vx),
                    7 => (1 - vy, 2 - vx),
                    8 => (1 - vy, vx),
                    _ => unreachable!(),
                };
                let color = corners[(vy * 3 + vx) as usize];
                for dy in 0..tile {
                    for dx in 0..tile {
                        let i = (((sy * tile + dy) * (gw * tile) + (sx * tile + dx)) * 4) as usize;
                        b.bgra[i..i + 4].copy_from_slice(&color);
                    }
                }
            }
        }
        b
    };
    for orientation in 1..=8u16 {
        let stored = stored_for(orientation);
        let jpg = with_exif_orientation(&encode_jpg(&stored, 100), orientation);
        let got = open_picture_bytes(&jpg).unwrap();
        assert_eq!(
            got.size,
            Size {
                w: 3 * tile,
                h: 2 * tile
            },
            "orientation {orientation}"
        );
        for vy in 0..2u32 {
            for vx in 0..3u32 {
                let sample = px_at(&got, vx * tile + tile / 2, vy * tile + tile / 2);
                let want = corners[(vy * 3 + vx) as usize];
                for ch in 0..3 {
                    assert!(
                        (i16::from(sample[ch]) - i16::from(want[ch])).abs() <= 20,
                        "orientation {orientation} cell ({vx},{vy}): got {sample:?}, want {want:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_webp_is_damaged_only_where_windows_reads_webp() {
    use OpenError::{Broken, MissingWebpCodec, NotFound};
    use PictureKind::{Png, Webp};
    assert_eq!(missing_or_broken(Broken, Webp, || false), MissingWebpCodec);
    assert_eq!(missing_or_broken(Broken, Webp, || true), Broken);
    assert_eq!(missing_or_broken(Broken, Png, || false), Broken);
    assert_eq!(missing_or_broken(NotFound, Webp, || false), NotFound);
    assert_eq!(SAMPLE_WEBP, make_webp_1x1_rgba(0, 0, 0, 255));
}

#[test]
fn jpeg_skips_large_metadata_before_the_frame_and_scan() {
    let jpg = encode_jpg(&asymmetric_3x2(), 90);
    let mut bytes = jpg[..2].to_vec();
    for _ in 0..33 {
        bytes.extend_from_slice(&[0xff, 0xe1, 0xff, 0xff]);
        bytes.resize(bytes.len() + 65_533, 0);
    }
    bytes.extend_from_slice(&jpg[2..]);
    let mut reader = Cursor::new(&bytes);
    assert_eq!(inspect_jpeg(&mut reader).map(|h| h.dimensions), Ok((3, 2)));
    assert_eq!(check_jpeg_eoi(&mut reader, bytes.len() as u64), Ok(()));
}

#[test]
fn jpeg_end_marker_must_follow_the_scan_header() {
    // Both metadata and the scan header can contain FF D9. Neither counts.
    let header = [
        0xff, 0xd8, 0xff, 0xe1, 0, 4, 0xff, 0xd9, 0xff, 0xff, 0xda, 0, 4, 0xff, 0xd9,
    ];
    for gap in [0, 1, 7, 8192] {
        for tail in [
            &[][..],
            &[0xff],
            &[0xd9],
            &[0xff, 0, 0xd9],
            &[0xff, 0xd9],
            &[0xff, 0xff, 0xd9, 0, 0],
        ] {
            let mut jpeg = header.to_vec();
            jpeg.resize(header.len() + gap, 0);
            jpeg.extend_from_slice(tail);
            let expected = tail.windows(2).any(|w| w == [0xff, 0xd9]);
            for capacity in [1, 2, 7, 8192] {
                let mut r = BufReader::with_capacity(capacity, Cursor::new(&jpeg));
                assert_eq!(
                    check_jpeg_eoi(&mut r, jpeg.len() as u64).is_ok(),
                    expected,
                    "gap={gap}, tail={tail:?}, capacity={capacity}"
                );
            }
        }
    }
}

#[test]
fn refuses_truncated_files_at_several_cut_points() {
    let mut big = Bitmap::new(Size { w: 32, h: 32 });
    for (i, px) in big.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *px = [(i * 7) as u8, (i * 13) as u8, (i * 29) as u8, 255];
    }
    let png = encode_png(&big);
    let jpg = encode_jpg(&big, 90);
    let bmp = make_bmp_24(&big);
    let webp = make_webp_1x1_rgba(10, 20, 30, 255);

    for (label, data) in [("png", &png), ("jpg", &jpg), ("bmp", &bmp), ("webp", &webp)] {
        for cut in [0, 1, 8, 16, data.len() / 2, data.len() - 4, data.len() - 1] {
            assert_eq!(
                open_picture_bytes(&data[..cut]),
                Err(OpenError::Broken),
                "{label} truncated at {cut}/{}",
                data.len()
            );
        }
    }
}

#[test]
fn refuses_huge_header_before_decoding() {
    // PNG header claiming 60,000 x 60,000 pixels (3.6 billion pixels, ~14.4 GB decoded).
    let mut huge_png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut huge_png, 60_000, 60_000);
        enc.set_color(png::ColorType::Rgba);
        let mut w = enc.write_header().unwrap();
        w.write_chunk(png::chunk::IDAT, &[0x78, 0x9c, 0x03, 0x00])
            .unwrap();
    }
    assert_eq!(
        open_picture_bytes(&huge_png),
        Err(OpenError::TooLarge {
            width: 60_000,
            height: 60_000
        })
    );

    // WebP VP8X header claiming 30,000 x 20,000.
    let mut huge_webp = Vec::new();
    huge_webp.extend_from_slice(b"RIFF");
    huge_webp.extend_from_slice(&22u32.to_le_bytes()); // 4 + 8 + 10
    huge_webp.extend_from_slice(b"WEBP");
    huge_webp.extend_from_slice(b"VP8X");
    huge_webp.extend_from_slice(&10u32.to_le_bytes());
    huge_webp.extend_from_slice(&[0u8; 4]); // flags
    let wm1 = 30_000u32 - 1;
    let hm1 = 20_000u32 - 1;
    huge_webp.extend_from_slice(&wm1.to_le_bytes()[..3]);
    huge_webp.extend_from_slice(&hm1.to_le_bytes()[..3]);
    assert_eq!(
        open_picture_bytes(&huge_webp),
        Err(OpenError::TooLarge {
            width: 30_000,
            height: 20_000
        })
    );

    // Degenerate ultra-tall 1 x 100,000 rejected by MAX_OPEN_SIDE.
    assert!(!openable_size(1, 100_000));
    assert!(openable_size(16_384, 16_384));
    assert!(!openable_size(16_385, 16_384));
    assert!(openable_size(3_840, 30_000));
}

#[test]
fn refuses_pipes_devices_and_console_names_at_once() {
    for bad in [
        r"\\.\NUL.png",
        r"D:\NUL.png",
        "CON.png",
        r"D:\CON.png",
        "CONIN$.png",
        "COM1.jpg",
        "LPT1.webp",
        r"\\.\pipe\snip-test-nonexistent.png",
        r"\\?\pipe\snip-test-nonexistent.png",
        r"\\?\GLOBALROOT\Device\Null.png",
        "a\0.png",
    ] {
        assert!(
            is_device_or_reserved_path(Path::new(bad)),
            "{bad} must be rejected before opening"
        );
        let started = std::time::Instant::now();
        assert_eq!(
            open_picture(Path::new(bad)),
            Err(OpenError::Broken),
            "{bad}"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "{bad} stalled for {:?}",
            started.elapsed()
        );
    }
    for name in ["più.png", "a猫.png", "olé.v1.jpg", "🧁.bmp", "àè.webp"] {
        assert!(!is_device_or_reserved_path(Path::new(name)), "{name}");
    }
    assert!(is_device_or_reserved_path(Path::new(r"\\?\più\photo.png")));
    assert!(is_device_or_reserved_path(Path::new("lpt9.png")));

    // Even if a non-disk handle (like NUL) reached handle validation, GetFileType rejects it.
    let nul = File::open("NUL").unwrap();
    assert_eq!(verify_disk_file(&nul), Err(OpenError::Broken));

    // Normal verbatim drive paths (`\\?\...`) and UNC paths stay allowed by the path check.
    assert!(!is_device_or_reserved_path(Path::new(
        r"\\server\share\photo.png"
    )));
    assert!(!is_device_or_reserved_path(Path::new(
        r"\\?\UNC\server\share\photo.png"
    )));
    let dir = scratch_dir("verbatim-disk");
    let real = dir.join("ok.png");
    std::fs::write(&real, encode_png(&asymmetric_3x2())).unwrap();
    let verbatim = PathBuf::from(format!(r"\\?\{}", real.display()));
    assert_eq!(open_picture(&verbatim).unwrap(), asymmetric_3x2());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fallible_allocation_and_oom_report_too_large_instead_of_aborting() {
    // 4 TiB fits in 64-bit usize so try_reserve_exact actually asks the allocator and
    // must fail cleanly with OpenError::TooLarge instead of aborting the process.
    let huge = 1u32 << 20;
    assert_eq!(
        try_alloc_bitmap(huge, huge),
        Err(OpenError::TooLarge {
            width: huge,
            height: huge
        })
    );
    assert_eq!(
        map_wic_error(windows::core::Error::from(E_OUTOFMEMORY), 16_000, 16_000),
        OpenError::TooLarge {
            width: 16_000,
            height: 16_000
        }
    );
}

fn tiff_orientation_bytes(orientation: u16) -> Vec<u8> {
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&orientation.to_le_bytes());
    tiff.extend_from_slice(&0u16.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff
}

fn webp_chunk(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len() + 1);
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if !payload.len().is_multiple_of(2) {
        out.push(0);
    }
    out
}

fn webp_riff(chunks: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + chunks.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((4 + chunks.len()) as u32).to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(chunks);
    out
}

fn webp_vp8l_chunk(w: u32, h: u32, r: u8, g: u8, b: u8, a: u8) -> Vec<u8> {
    let mut bits: u128 = 0;
    let mut cnt: u32 = 0;
    let mut push = |val: u128, n: u32| {
        bits |= (val & ((1u128 << n) - 1)) << cnt;
        cnt += n;
    };
    push(u128::from(w - 1), 14);
    push(u128::from(h - 1), 14);
    push(u128::from(a != 255), 1);
    push(0, 6);
    for sym in [g, r, b, a, 0] {
        push(5, 3);
        push(u128::from(sym), 8);
    }
    let mut payload = vec![0x2F];
    let byte_len = (cnt as usize).div_ceil(8);
    payload.extend_from_slice(&bits.to_le_bytes()[..byte_len]);
    webp_chunk(b"VP8L", &payload)
}

fn webp_vp8x_chunk(flags: u8, w: u32, h: u32) -> Vec<u8> {
    let mut body = vec![flags, 0, 0, 0];
    body.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
    body.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
    webp_chunk(b"VP8X", &body)
}

#[test]
fn checks_webp_orientation_colour_profiles_animation_and_jpeg_headers() {
    // WebP EXIF orientation (both raw TIFF and Exif\0\0-prefixed) swaps 6x4 -> 4x6.
    let vp8l = webp_vp8l_chunk(6, 4, 200, 100, 50, 128);
    for prefixed in [false, true] {
        let mut exif = Vec::new();
        if prefixed {
            exif.extend_from_slice(b"Exif\0\0");
        }
        exif.extend_from_slice(&tiff_orientation_bytes(6));
        let mut body = Vec::new();
        body.extend_from_slice(&webp_vp8x_chunk(0x18, 6, 4));
        body.extend_from_slice(&vp8l);
        body.extend_from_slice(&webp_chunk(b"EXIF", &exif));
        let webp = webp_riff(&body);
        match open_picture_bytes(&webp) {
            Ok(got) => assert_eq!(got.size, Size { w: 4, h: 6 }, "prefixed={prefixed}"),
            Err(OpenError::MissingWebpCodec) => {}
            Err(e) => panic!("webp exif prefixed={prefixed}: {e:?}"),
        }
    }

    // An embedded Adobe RGB profile changes colour while preserving alpha.
    let icc_path = Path::new(r"C:\Windows\System32\spool\drivers\color\AdobeRGB1998.icc");
    if let Ok(icc) = std::fs::read(icc_path) {
        let mut compressed = Vec::new();
        {
            let mut enc =
                flate2::write::ZlibEncoder::new(&mut compressed, flate2::Compression::default());
            enc.write_all(&icc).unwrap();
            enc.finish().unwrap();
        }
        let mut iccp = b"AdobeRGB\0\0".to_vec();
        iccp.extend_from_slice(&compressed);

        for (colour, pixel, alpha) in [
            (png::ColorType::Rgb, &[40, 180, 100][..], 255),
            (png::ColorType::Rgba, &[200, 100, 50, 128][..], 128),
        ] {
            let mut png_plain = Vec::new();
            let mut png_icc = Vec::new();
            for (buf, embed) in [(&mut png_plain, false), (&mut png_icc, true)] {
                let mut enc = png::Encoder::new(buf, 2, 2);
                enc.set_color(colour);
                enc.set_depth(png::BitDepth::Eight);
                let mut w = enc.write_header().unwrap();
                if embed {
                    w.write_chunk(png::chunk::ChunkType(*b"iCCP"), &iccp)
                        .unwrap();
                }
                w.write_image_data(&pixel.repeat(4)).unwrap();
            }
            let plain_px = px_at(&open_picture_bytes(&png_plain).unwrap(), 0, 0);
            let icc_px = px_at(&open_picture_bytes(&png_icc).unwrap(), 0, 0);
            assert_eq!(plain_px[3], alpha);
            assert_eq!(icc_px[3], alpha);
            assert_ne!(plain_px[..3], icc_px[..3]);
            if alpha == 255 {
                continue;
            }

            let mut webp_body = Vec::new();
            webp_body.extend_from_slice(&webp_vp8x_chunk(0x30, 6, 4));
            webp_body.extend_from_slice(&webp_chunk(b"ICCP", &icc));
            webp_body.extend_from_slice(&vp8l);
            if let Ok(got_webp) = open_picture_bytes(&webp_riff(&webp_body)) {
                let webp_px = px_at(&got_webp, 0, 0);
                assert_eq!(webp_px[3], 128);
                assert_eq!(
                    webp_px, icc_px,
                    "WebP ICCP + alpha must match PNG iCCP + alpha"
                );
            }
        }
    }

    // First frame of animated PNG (frame 0 red, frame 1 green) and animated WebP.
    let mut apng = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut apng, 4, 4);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_chunk(png::chunk::ChunkType(*b"acTL"), &[0, 0, 0, 2, 0, 0, 0, 0])
            .unwrap();
        let mut fctl = Vec::new();
        fctl.extend_from_slice(&0u32.to_be_bytes());
        fctl.extend_from_slice(&4u32.to_be_bytes());
        fctl.extend_from_slice(&4u32.to_be_bytes());
        fctl.extend_from_slice(&[0u8; 8]);
        fctl.extend_from_slice(&1u16.to_be_bytes());
        fctl.extend_from_slice(&2u16.to_be_bytes());
        fctl.extend_from_slice(&[0u8, 0u8]);
        w.write_chunk(png::chunk::ChunkType(*b"fcTL"), &fctl)
            .unwrap();
        w.write_image_data(&[255, 0, 0, 255].repeat(16)).unwrap();
    }
    assert_eq!(
        px_at(&open_picture_bytes(&apng).unwrap(), 0, 0),
        [0, 0, 255, 255]
    );

    let mut anim_webp_body = Vec::new();
    anim_webp_body.extend_from_slice(&webp_vp8x_chunk(0x02, 4, 4));
    anim_webp_body.extend_from_slice(&webp_chunk(b"ANIM", &[0u8; 6]));
    for (r, g) in [(255u8, 0u8), (0u8, 255u8)] {
        let mut anmf = vec![0u8; 6];
        anmf.extend_from_slice(&3u32.to_le_bytes()[..3]);
        anmf.extend_from_slice(&3u32.to_le_bytes()[..3]);
        anmf.extend_from_slice(&250u32.to_le_bytes());
        anmf.extend_from_slice(&webp_vp8l_chunk(4, 4, r, g, 0, 255));
        anim_webp_body.extend_from_slice(&webp_chunk(b"ANMF", &anmf));
    }
    if let Ok(got_anim) = open_picture_bytes(&webp_riff(&anim_webp_body)) {
        assert_eq!(px_at(&got_anim, 0, 0), [0, 0, 255, 255]);
    }

    // Trailing padding is allowed, but a JPEG signature alone is not enough.
    let mut big = Bitmap::new(Size { w: 48, h: 32 });
    for (i, px) in big.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *px = [(i * 3) as u8, (i * 7) as u8, (i * 31) as u8, 255];
    }
    let mut padded = encode_jpg(&big, 95);
    padded.extend_from_slice(&[0u8; 128]);
    assert_eq!(
        open_picture_bytes(&padded).unwrap().size,
        Size { w: 48, h: 32 }
    );
    let mut blob = vec![0u8; 2 * 1024 * 1024 + 2];
    blob[0] = 0xFF;
    blob[1] = 0xD8;
    assert_eq!(open_picture_bytes(&blob), Err(OpenError::Broken));

    // The header scan must stop at its byte limit even on a larger input.
    blob.resize(MAX_JPEG_HEADER_SCAN as usize + 65_536, 0);
    let mut cursor = std::io::Cursor::new(blob.as_slice());
    assert_eq!(inspect_jpeg(&mut cursor), Err(OpenError::Broken));
    assert!(cursor.position() <= MAX_JPEG_HEADER_SCAN + 2);
}

#[test]
fn opens_ordinary_paths_longer_than_max_path() {
    let dir = scratch_dir("long");
    let nested = dir.join("a".repeat(120)).join("b".repeat(120));
    std::fs::create_dir_all(&nested).unwrap();
    let path = nested.join("image.png");
    let src = asymmetric_3x2();
    std::fs::write(&path, encode_png(&src)).unwrap();
    let got = open_picture(&path);
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(got.unwrap(), src);
}

#[test]
fn an_exclusive_writer_does_not_mean_damaged_bytes() {
    let dir = scratch_dir("locked");
    let path = dir.join("picture.png");
    std::fs::write(&path, encode_png(&asymmetric_3x2())).unwrap();
    let writer = File::options()
        .write(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    let got = open_picture(&path);
    drop(writer);
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(got, Err(OpenError::Unavailable));
}

#[test]
fn a_png_turns_the_same_way_opened_or_pasted() {
    // `orientation` before or, as some programs write it, after the picture.
    let png = |orientation, before: bool, empty: usize| {
        let mut png = Vec::new();
        let mut w = png::Encoder::new(&mut png, 3, 2).write_header().unwrap();
        let (exif, turn) = (
            png::chunk::ChunkType(*b"eXIf"),
            tiff_orientation_bytes(orientation),
        );
        if before {
            w.write_chunk(exif, &turn).unwrap();
        }
        for _ in 0..empty {
            w.write_chunk(png::chunk::ChunkType(*b"IDAT"), &[]).unwrap();
        }
        w.write_image_data(&[10, 20, 30, 40, 50, 60]).unwrap();
        if !before {
            w.write_chunk(exif, &turn).unwrap();
        }
        drop(w);
        png
    };
    for orientation in 1..=8 {
        let png = png(orientation, true, 0);
        let opened = open_picture_bytes(&png).unwrap();
        let pasted = crate::encode::decode_pasted_png(&png).unwrap();
        assert_eq!(pasted, opened, "orientation {orientation}");
    }
    // However many pieces the picture is in.
    let sideways = open_picture_bytes(&png(6, false, 511)).unwrap();
    assert_eq!(sideways.size, Size { w: 2, h: 3 });
}

#[test]
fn png_end_is_a_chunk_boundary_even_with_a_trailer() {
    let picture = asymmetric_3x2();
    let mut bytes = encode_png(&picture);
    let end = bytes.len() - 12;
    bytes.extend_from_slice(&[0; 21]);
    assert_eq!(open_picture_bytes(&bytes), Ok(picture));

    let iend = bytes[end..end + 12].to_vec();
    bytes.truncate(end);
    for prefix in [b"trailer!", b"\0\0\0\x0cIDAT"] {
        let mut cut = bytes.clone();
        cut.extend_from_slice(prefix);
        cut.extend_from_slice(&iend);
        cut.extend_from_slice(&[0; 4]);
        let mut reader = Cursor::new(&cut);
        let result = check_stream_completeness(&mut reader, cut.len() as u64, PictureKind::Png);
        assert!(matches!(result, Err(OpenError::Broken)));
    }
}
