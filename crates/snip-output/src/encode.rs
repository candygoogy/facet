//! PNG and JPEG encoding.
//!
//! A [`Bitmap`] holds premultiplied BGRA. Files and the clipboard want straight alpha, so the
//! encoders convert on the way out; the decoders here (used to read back what was written)
//! convert on the way in.

use std::io::{Cursor, Write};

use snip_geometry::{Bitmap, Size};
use windows::Win32::Foundation::{E_FAIL, HGLOBAL};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR,
    IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, GetHGlobalFromStream, PROPBAG2,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, IStream, STREAM_SEEK_END,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_R4};
use windows::core::{Error, PWSTR, Result as WinResult};

use crate::com::Com;

/// True if `b` has pixels and its buffer is exactly `w * h * 4` bytes.
pub(crate) fn is_valid(b: &Bitmap) -> bool {
    let expected = (b.size.w as usize)
        .checked_mul(b.size.h as usize)
        .and_then(|n| n.checked_mul(4));
    b.size.w > 0 && b.size.h > 0 && expected == Some(b.bgra.len())
}

/// One premultiplied BGRA pixel with straight alpha. Fully transparent pixels become all zero.
pub(crate) fn unpremultiply([b, g, r, a]: [u8; 4]) -> [u8; 4] {
    match a {
        0 => [0, 0, 0, 0],
        255 => [b, g, r, 255],
        _ => {
            let a32 = u32::from(a);
            // Rounded to the nearest value; a colour above alpha (invalid input) is capped.
            let f = |c: u8| ((u32::from(c.min(a)) * 255 + a32 / 2) / a32) as u8;
            [f(b), f(g), f(r), a]
        }
    }
}

/// One straight-alpha BGRA pixel premultiplied. `premultiply(unpremultiply(p)) == p` for every
/// valid premultiplied pixel (no colour above alpha).
pub(crate) fn premultiply([b, g, r, a]: [u8; 4]) -> [u8; 4] {
    let a32 = u32::from(a);
    let f = |c: u8| ((u32::from(c) * a32 + 127) / 255) as u8;
    [f(b), f(g), f(r), a]
}

/// `b` as a PNG: 8-bit RGB when every pixel is opaque (a quarter fewer bytes to filter and
/// compress), else 8-bit RGBA with straight alpha; no chunks beyond the image itself.
///
/// Empty if `b` is not valid (no pixels, or a buffer of the wrong length).
pub fn encode_png(b: &Bitmap) -> Vec<u8> {
    png_bytes(b).unwrap_or_default()
}

fn png_bytes(b: &Bitmap) -> Option<Vec<u8>> {
    if !is_valid(b) {
        return None;
    }
    let w = b.size.w as usize;
    // Converted as RGB a row at a time until a row has a pixel that is not opaque; a freeform
    // cut's transparent corners end it in the first row.
    let mut px = vec![0; b.bgra.len() / 4 * 3];
    let opaque = b
        .bgra
        .chunks(w * 4)
        .zip(px.chunks_mut(w * 3))
        .all(|(row, rgb)| to_rgb(row, rgb));
    let colour = if opaque {
        png::ColorType::Rgb
    } else {
        px = Vec::with_capacity(b.bgra.len());
        to_rgba(&b.bgra, &mut px);
        png::ColorType::Rgba
    };
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, b.size.w, b.size.h);
    encoder.set_color(colour);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&px).ok()?;
    writer.finish().ok()?;
    Some(out)
}

/// Writes the premultiplied BGRA pixels of `bgra` into `rgb`, three bytes each, and tells
/// whether every one was opaque. When one was not, `rgb` holds wrong colours for it.
fn to_rgb(bgra: &[u8], rgb: &mut [u8]) -> bool {
    // Alpha is ANDed rather than tested per pixel, so the loop has no branch.
    let mut alpha = 255;
    for (to, &[b, g, r, a]) in rgb
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(bgra.as_chunks::<4>().0)
    {
        alpha &= a;
        *to = [r, g, b];
    }
    alpha == 255
}

/// Appends the premultiplied BGRA pixels of `bgra` to `rgba` with straight alpha.
fn to_rgba(bgra: &[u8], rgba: &mut Vec<u8>) {
    for px in bgra.as_chunks::<4>().0 {
        let [b, g, r, a] = unpremultiply(*px);
        rgba.extend_from_slice(&[r, g, b, a]);
    }
}

/// Rows converted and handed to the encoder at a time by [`encode_png_fast`]; between two
/// bands it asks whether to stop.
const BAND_ROWS: usize = 16;
/// Bytes of compressed data per IDAT chunk in [`encode_png_fast`].
const CHUNK_BYTES: usize = 256 * 1024;

/// `b` as a PNG for the clipboard (and for the captures Core keeps for older notifications):
/// as [`encode_png`] but with the png crate's fast compression, several times quicker for a
/// somewhat larger file. Converts and encodes a band of rows at a time (no full-size copy of
/// the picture) and asks `stop` before each band: `None` as soon as it returns true, and
/// when `b` is not valid.
///
/// It starts as RGB, since the colour type goes in the header before any pixel; at the first
/// band with a pixel that is not opaque it starts again as RGBA. A freeform cut's transparent
/// corners are in the first band, so little is thrown away.
pub fn encode_png_fast(b: &Bitmap, stop: impl Fn() -> bool) -> Option<Vec<u8>> {
    if !is_valid(b) {
        return None;
    }
    match fast_png(b, png::ColorType::Rgb, &stop) {
        Ok(out) => Some(out),
        Err(Halt::NotOpaque) => fast_png(b, png::ColorType::Rgba, &stop).ok(),
        Err(Halt::Nothing) => None,
    }
}

/// Why [`fast_png`] gave no PNG.
enum Halt {
    /// Asked for RGB, and a pixel was not opaque.
    NotOpaque,
    /// Stopped, or the encoder failed.
    Nothing,
}

impl From<png::EncodingError> for Halt {
    fn from(_: png::EncodingError) -> Halt {
        Halt::Nothing
    }
}

impl From<std::io::Error> for Halt {
    fn from(_: std::io::Error) -> Halt {
        Halt::Nothing
    }
}

/// [`encode_png_fast`] with the colour type chosen: `Rgb` or `Rgba`.
fn fast_png(b: &Bitmap, colour: png::ColorType, stop: &impl Fn() -> bool) -> Result<Vec<u8>, Halt> {
    let band_bytes = b.size.w as usize * 4 * BAND_ROWS;
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, b.size.w, b.size.h);
    encoder.set_color(colour);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header()?;
    let mut stream = writer.stream_writer_with_size(CHUNK_BYTES)?;
    let mut px = Vec::with_capacity(band_bytes);
    for band in b.bgra.chunks(band_bytes) {
        if stop() {
            return Err(Halt::Nothing);
        }
        px.clear();
        if colour == png::ColorType::Rgb {
            px.resize(band.len() / 4 * 3, 0);
            if !to_rgb(band, &mut px) {
                return Err(Halt::NotOpaque);
            }
        } else {
            to_rgba(band, &mut px);
        }
        stream.write_all(&px)?;
    }
    stream.finish()?;
    writer.finish()?;
    // Kept until a program asks for it, maybe for hours: no spare capacity.
    out.shrink_to_fit();
    Ok(out)
}

/// A PNG of any colour type, as a premultiplied bitmap. `None` if it does not decode.
pub fn decode_png(bytes: &[u8]) -> Option<Bitmap> {
    // The default limit (64 MiB) is below a picture spanning several 4K monitors.
    let limits = png::Limits { bytes: 1 << 30 };
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(bytes), limits);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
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

/// `b` as a baseline JPEG with `quality` from 0 to 100 (higher is better; above 100 counts as
/// 100). Transparent and partly transparent pixels are put on white. Uses Windows Imaging
/// Component and works on any thread.
///
/// Empty if `b` is not valid or Windows Imaging Component fails.
pub fn encode_jpg(b: &Bitmap, quality: u8) -> Vec<u8> {
    if !is_valid(b) {
        return Vec::new();
    }
    jpg_bytes(b, quality).unwrap_or_default()
}

/// A failure with no Windows code of its own.
fn failed() -> Error {
    E_FAIL.into()
}

fn jpg_bytes(b: &Bitmap, quality: u8) -> WinResult<Vec<u8>> {
    let (w, h) = (b.size.w, b.size.h);
    let stride = w.checked_mul(3).ok_or_else(failed)?;
    // Premultiplied colour over white: c + (255 - a).
    let mut bgr = Vec::with_capacity(w as usize * h as usize * 3);
    for &[pb, pg, pr, pa] in b.bgra.as_chunks::<4>().0 {
        let white = 255 - pa;
        bgr.extend_from_slice(&[
            pb.saturating_add(white),
            pg.saturating_add(white),
            pr.saturating_add(white),
        ]);
    }
    // `WritePixels` takes the length as a `u32`.
    if u32::try_from(bgr.len()).is_err() {
        return Err(failed());
    }

    let _com = Com::init(COINIT_MULTITHREADED)?;
    // SAFETY: COM is initialised on this thread for the whole function (`_com`). Every
    // pointer passed below points at a live local of the right type, and every interface is
    // used only while the value holding it is alive.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        let mut options = None;
        encoder.CreateNewFrame(&mut frame, &mut options)?;
        let frame = frame.ok_or_else(failed)?;
        if let Some(options) = &options {
            let mut name: Vec<u16> = "ImageQuality".encode_utf16().chain([0]).collect();
            let property = PROPBAG2 {
                pstrName: PWSTR(name.as_mut_ptr()),
                ..Default::default()
            };
            let value = VARIANT {
                Anonymous: VARIANT_0 {
                    Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                        vt: VT_R4,
                        wReserved1: 0,
                        wReserved2: 0,
                        wReserved3: 0,
                        Anonymous: VARIANT_0_0_0 {
                            fltVal: f32::from(quality.min(100)) / 100.0,
                        },
                    }),
                },
            };
            options.Write(1, &property, &value)?;
        }
        frame.Initialize(options.as_ref())?;
        frame.SetSize(w, h)?;
        let mut format = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut format)?;
        if format != GUID_WICPixelFormat24bppBGR {
            return Err(failed());
        }
        frame.WritePixels(h, stride, &bgr)?;
        frame.Commit()?;
        encoder.Commit()?;
        stream_bytes(&stream)
    }
}

/// The bytes written to a stream made by `CreateStreamOnHGlobal`.
///
/// # Safety
/// COM must be initialised on this thread, and `stream` must be backed by an HGLOBAL.
unsafe fn stream_bytes(stream: &IStream) -> WinResult<Vec<u8>> {
    let mut end = 0u64;
    // SAFETY: `end` is a live local; the stream is valid while `stream` is borrowed.
    unsafe { stream.Seek(0, STREAM_SEEK_END, Some(&mut end))? };
    let len = usize::try_from(end).map_err(|_| failed())?;
    // SAFETY: the stream was made on an HGLOBAL, which it keeps while it lives.
    let memory = unsafe { GetHGlobalFromStream(stream)? };
    // SAFETY: `memory` is the stream's live HGLOBAL; it is unlocked again below.
    let data = unsafe { GlobalLock(memory) }.cast::<u8>().cast_const();
    if data.is_null() {
        return Err(Error::from_thread());
    }
    // SAFETY: the locked block holds `GlobalSize` bytes, of which the first `len` were
    // written by the encoder; the slice is copied before the block is unlocked.
    let bytes = unsafe {
        let len = len.min(GlobalSize(memory));
        std::slice::from_raw_parts(data, len).to_vec()
    };
    // SAFETY: matches the `GlobalLock` above. It reports a "failure" with no error code when
    // the lock count reaches zero, which is the expected case, so the result is ignored.
    let _ = unsafe { GlobalUnlock(memory) };
    Ok(bytes)
}

/// A JPEG decoded with Windows Imaging Component, as BGRA (alpha 255).
#[cfg(test)]
pub(crate) fn decode_with_wic(bytes: &[u8]) -> WinResult<Bitmap> {
    use windows::Win32::Graphics::Imaging::{
        GUID_WICPixelFormat32bppBGRA, WICConvertBitmapSource, WICDecodeMetadataCacheOnDemand,
    };
    let _com = Com::init(COINIT_MULTITHREADED)?;
    // SAFETY: COM is initialised on this thread; `bytes` outlives the stream reading it.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let decoder = factory.CreateDecoderFromStream(
            &stream,
            std::ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        let frame = decoder.GetFrame(0)?;
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &frame)?;
        let (mut w, mut h) = (0, 0);
        source.GetSize(&mut w, &mut h)?;
        let mut b = Bitmap::new(Size { w, h });
        source.CopyPixels(std::ptr::null(), w * 4, &mut b.bgra)?;
        Ok(b)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use snip_geometry::{Bitmap, Size};
    use std::cell::Cell;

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

    #[test]
    fn png_round_trips() {
        let b = pattern(64, 64);
        let bytes = encode_png(&b);
        let mut reader = png::Decoder::new(std::io::Cursor::new(&bytes))
            .read_info()
            .unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (64, 64));
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        for y in 0..64 {
            for x in 0..64 {
                let [sb, sg, sr, a] = straight(x, y);
                let at = ((y * 64 + x) * 4) as usize;
                assert_eq!(buf[at..at + 4], [sr, sg, sb, a], "pixel {x},{y}");
            }
        }
    }

    #[test]
    fn a_fast_png_round_trips() {
        let b = pattern(64, 40);
        let bytes = encode_png_fast(&b, || false).unwrap();
        assert_eq!(decode_png(&bytes), decode_png(&encode_png(&b)));
        assert_eq!(decode_png(&bytes).map(|d| d.size), Some(b.size));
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

    #[test]
    fn an_opaque_picture_is_an_rgb_png() {
        let b = opaque(64, BAND_ROWS as u32 * 3);
        for bytes in [encode_png(&b), encode_png_fast(&b, || false).unwrap()] {
            assert_eq!(colour_of(&bytes), png::ColorType::Rgb);
            assert_eq!(decode_png(&bytes).as_ref(), Some(&b));
        }
    }

    #[test]
    fn one_transparent_pixel_keeps_rgba() {
        // The last pixel, so the fast encoder meets it in its last band and starts again.
        let mut b = opaque(64, BAND_ROWS as u32 * 3);
        let end = b.bgra.len();
        b.bgra[end - 4..].fill(0);
        for bytes in [encode_png(&b), encode_png_fast(&b, || false).unwrap()] {
            assert_eq!(colour_of(&bytes), png::ColorType::Rgba);
            assert_eq!(decode_png(&bytes).as_ref(), Some(&b));
        }
    }

    /// Provisional timing of a 4K picture, opaque (RGB) and with one transparent pixel
    /// (RGBA). In release, as the conversion is not optimised in debug: `cargo nextest run
    /// -p snip-output --cargo-profile release --run-ignored only --no-capture png_4k`
    #[test]
    #[ignore = "timing, run by hand"]
    fn png_4k_timing() {
        use std::time::Instant;
        let (w, h) = (3840u32, 2160u32);
        let mut b = Bitmap::new(Size { w, h });
        // Gradients, a fine xor texture and a band of hashed noise: neither flat nor random.
        for y in 0..h {
            for x in 0..w {
                let at = ((y * w + x) * 4) as usize;
                let noise = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)) >> 24;
                let px = if (y / 270) % 3 == 1 {
                    [noise as u8, (x ^ y) as u8, (y * 255 / h) as u8, 255]
                } else {
                    [
                        (x * 255 / w) as u8,
                        (y * 255 / h) as u8,
                        ((x ^ y) & 0x3F) as u8,
                        255,
                    ]
                };
                b.bgra[at..at + 4].copy_from_slice(&px);
            }
        }
        let mut cut = b.clone();
        cut.bgra[..4].fill(0);
        let best = |f: &dyn Fn() -> Vec<u8>| {
            let mut times = Vec::new();
            let mut len = 0;
            for _ in 0..3 {
                let t = Instant::now();
                len = f().len();
                times.push(t.elapsed().as_secs_f64() * 1000.0);
            }
            (times.into_iter().fold(f64::MAX, f64::min), len)
        };
        for (name, pic) in [("opaque, RGB", &b), ("one transparent pixel, RGBA", &cut)] {
            let (ms, len) = best(&|| encode_png(pic));
            println!("encode_png      {name}: {ms:.1} ms, {len} bytes");
            let (ms, len) = best(&|| encode_png_fast(pic, || false).unwrap());
            println!("encode_png_fast {name}: {ms:.1} ms, {len} bytes");
        }
    }

    #[test]
    fn a_stopped_encode_gives_no_png_and_ends_at_once() {
        // Several bands of rows; told to stop when it asks the second time.
        let b = pattern(8, BAND_ROWS as u32 * 4);
        let asked = Cell::new(0);
        let stop = || {
            asked.set(asked.get() + 1);
            asked.get() >= 2
        };
        assert_eq!(encode_png_fast(&b, stop), None);
        assert_eq!(asked.get(), 2, "went on after being told to stop");
    }

    #[test]
    fn jpg_puts_transparent_pixels_on_white() {
        // Left half transparent, right half opaque black.
        let mut b = Bitmap::new(Size { w: 32, h: 16 });
        for y in 0..16 {
            for x in 16..32 {
                b.bgra[((y * 32 + x) * 4 + 3) as usize] = 255;
            }
        }
        let bytes = encode_jpg(&b, 95);
        assert_eq!(bytes.get(..2), Some(&[0xFF, 0xD8][..]), "not a JPEG");
        let decoded = crate::encode::decode_with_wic(&bytes).unwrap();
        assert_eq!(decoded.size, b.size);
        let white = decoded.pixel(4, 8).unwrap();
        let black = decoded.pixel(27, 8).unwrap();
        assert!(white[..3].iter().all(|c| *c >= 245), "left half {white:?}");
        assert!(black[..3].iter().all(|c| *c <= 10), "right half {black:?}");
    }
}
