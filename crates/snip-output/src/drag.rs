//! Dragging a picture out of Facet as a file (a pin's Ctrl+drag, as CleanShot X and Shottr
//! do): an OLE drag offering a PNG file (CF_HDROP, with "Preferred DropEffect" set to copy)
//! and the picture itself (the registered "PNG" format), so it drops into Explorer, chat
//! apps, browsers and mail. The data object is the Shell's ([`SHCreateDataObject`]), which
//! takes any format and carries the drag image; the drop source is the Shell's too
//! ([`SHDoDragDrop`]).

use std::path::{Path, PathBuf};

use snip_geometry::{Bitmap, Size};
use snip_win::WinError;
use windows::Win32::Foundation::{COLORREF, HGLOBAL, POINT, SIZE};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, DeleteObject, HGDIOBJ,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM,
    STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_NONE, OleInitialize};
use windows::Win32::UI::Shell::{
    CLSID_DragDropHelper, IDragSourceHelper, SHCreateDataObject, SHDRAGIMAGE, SHDoDragDrop,
};

use crate::clipboard::{
    OwnedGlobal, drop_effect_format, drop_files_block, global_with, png_format,
};
use crate::encode::unpremultiply;

/// The longest side of a drag image, in pixels: about the size Explorer drags a thumbnail.
pub const DRAG_IMAGE_SIDE: u32 = 240;

/// Maximum pixel count per drag thumbnail pixel for which the 54-bit ceiling reciprocal
/// `(s * ceil(2^54 / n)) >> 54` is exact for all `0 <= s <= 255 * n`.
const MAX_DRAG_RECIP_COUNT: u64 = 8_000_000;

/// Minimum source pixel area (`w * h`) before [`drag_thumbnail`] fans output bands across
/// worker threads via [`snip_win::split`].
const DRAG_SPLIT_MIN_PIXELS: u64 = 512 * 1024;

#[inline]
fn drag_div_channel(sum: u64, n: u64) -> u8 {
    if (1..=MAX_DRAG_RECIP_COUNT).contains(&n) {
        let recip = (1u64 << 54).div_ceil(n);
        ((sum * recip) >> 54) as u8
    } else {
        (sum / n.max(1)) as u8
    }
}

/// Sums `rows` (1..=255 slices of equal length `dst.len()`) vertically into `dst`,
/// overwriting `dst` directly without requiring a prior zero-fill.
fn sum_rows_u16(rows: &[&[u8]], dst: &mut [u16]) {
    if rows.is_empty() {
        dst.fill(0);
        return;
    }
    // The SIMD levels read `dst.len()` bytes of every row unchecked: a shorter row must stop
    // here, in release too, rather than be read past its end.
    assert!(
        rows.len() <= 255 && rows.iter().all(|r| r.len() >= dst.len()),
        "sum_rows_u16: at most 255 rows, each at least as long as the sums"
    );
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support above.
            unsafe { sum_rows_u16_avx2(rows, dst) };
            return;
        }
        if std::arch::is_x86_feature_detected!("sse2") {
            // SAFETY: runtime-checked SSE2 support above.
            unsafe { sum_rows_u16_sse2(rows, dst) };
            return;
        }
    }
    sum_rows_u16_scalar(rows, dst);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sum_rows_u16_avx2(rows: &[&[u8]], dst: &mut [u16]) {
    use std::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm256_add_epi16, _mm256_cvtepu8_epi16,
        _mm256_loadu_si256, _mm256_storeu_si256,
    };

    let len = dst.len();
    let blocks = len / 16;
    let dst_ptr = dst.as_mut_ptr();
    let mut first = true;
    let (quads, rem) = rows.as_chunks::<4>();

    for &[r0, r1, r2, r3] in quads {
        debug_assert!(r0.len() >= len && r1.len() >= len && r2.len() >= len && r3.len() >= len);
        let (p0, p1, p2, p3) = (r0.as_ptr(), r1.as_ptr(), r2.as_ptr(), r3.as_ptr());
        if first {
            for k in 0..blocks {
                let off = k * 16;
                // SAFETY: `off + 16 <= len <= r*.len()` and `dst.len()`.
                unsafe {
                    let s01 = _mm256_add_epi16(
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p0.add(off).cast::<__m128i>())),
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p1.add(off).cast::<__m128i>())),
                    );
                    let s23 = _mm256_add_epi16(
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p2.add(off).cast::<__m128i>())),
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p3.add(off).cast::<__m128i>())),
                    );
                    _mm256_storeu_si256(
                        dst_ptr.add(off).cast::<__m256i>(),
                        _mm256_add_epi16(s01, s23),
                    );
                }
            }
            for i in blocks * 16..len {
                dst[i] = u16::from(r0[i]) + u16::from(r1[i]) + u16::from(r2[i]) + u16::from(r3[i]);
            }
            first = false;
        } else {
            for k in 0..blocks {
                let off = k * 16;
                // SAFETY: `off + 16 <= len <= r*.len()` and `dst.len()`.
                unsafe {
                    let s01 = _mm256_add_epi16(
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p0.add(off).cast::<__m128i>())),
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p1.add(off).cast::<__m128i>())),
                    );
                    let s23 = _mm256_add_epi16(
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p2.add(off).cast::<__m128i>())),
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p3.add(off).cast::<__m128i>())),
                    );
                    let cur = _mm256_loadu_si256(dst_ptr.add(off).cast::<__m256i>());
                    _mm256_storeu_si256(
                        dst_ptr.add(off).cast::<__m256i>(),
                        _mm256_add_epi16(cur, _mm256_add_epi16(s01, s23)),
                    );
                }
            }
            for i in blocks * 16..len {
                dst[i] += u16::from(r0[i]) + u16::from(r1[i]) + u16::from(r2[i]) + u16::from(r3[i]);
            }
        }
    }

    for &r in rem {
        debug_assert!(r.len() >= len);
        let p = r.as_ptr();
        if first {
            for k in 0..blocks {
                let off = k * 16;
                // SAFETY: `off + 16 <= len <= r.len()` and `dst.len()`.
                unsafe {
                    let v = _mm256_cvtepu8_epi16(_mm_loadu_si128(p.add(off).cast::<__m128i>()));
                    _mm256_storeu_si256(dst_ptr.add(off).cast::<__m256i>(), v);
                }
            }
            for i in blocks * 16..len {
                dst[i] = u16::from(r[i]);
            }
            first = false;
        } else {
            for k in 0..blocks {
                let off = k * 16;
                // SAFETY: `off + 16 <= len <= r.len()` and `dst.len()`.
                unsafe {
                    let v = _mm256_cvtepu8_epi16(_mm_loadu_si128(p.add(off).cast::<__m128i>()));
                    let cur = _mm256_loadu_si256(dst_ptr.add(off).cast::<__m256i>());
                    _mm256_storeu_si256(
                        dst_ptr.add(off).cast::<__m256i>(),
                        _mm256_add_epi16(cur, v),
                    );
                }
            }
            for i in blocks * 16..len {
                dst[i] += u16::from(r[i]);
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn sum_rows_u16_sse2(rows: &[&[u8]], dst: &mut [u16]) {
    use std::arch::x86_64::{
        __m128i, _mm_add_epi16, _mm_loadu_si128, _mm_setzero_si128, _mm_storeu_si128,
        _mm_unpackhi_epi8, _mm_unpacklo_epi8,
    };

    let len = dst.len();
    let blocks = len / 16;
    let dst_ptr = dst.as_mut_ptr();
    let zero = _mm_setzero_si128();
    let mut first = true;

    for &r in rows {
        debug_assert!(r.len() >= len);
        let p = r.as_ptr();
        if first {
            for k in 0..blocks {
                let off = k * 16;
                // SAFETY: `off + 16 <= len <= r.len()` and `dst.len()`.
                unsafe {
                    let v = _mm_loadu_si128(p.add(off).cast::<__m128i>());
                    _mm_storeu_si128(
                        dst_ptr.add(off).cast::<__m128i>(),
                        _mm_unpacklo_epi8(v, zero),
                    );
                    _mm_storeu_si128(
                        dst_ptr.add(off + 8).cast::<__m128i>(),
                        _mm_unpackhi_epi8(v, zero),
                    );
                }
            }
            for i in blocks * 16..len {
                dst[i] = u16::from(r[i]);
            }
            first = false;
        } else {
            for k in 0..blocks {
                let off = k * 16;
                // SAFETY: `off + 16 <= len <= r.len()` and `dst.len()`.
                unsafe {
                    let v = _mm_loadu_si128(p.add(off).cast::<__m128i>());
                    let lo = _mm_add_epi16(
                        _mm_loadu_si128(dst_ptr.add(off).cast::<__m128i>()),
                        _mm_unpacklo_epi8(v, zero),
                    );
                    let hi = _mm_add_epi16(
                        _mm_loadu_si128(dst_ptr.add(off + 8).cast::<__m128i>()),
                        _mm_unpackhi_epi8(v, zero),
                    );
                    _mm_storeu_si128(dst_ptr.add(off).cast::<__m128i>(), lo);
                    _mm_storeu_si128(dst_ptr.add(off + 8).cast::<__m128i>(), hi);
                }
            }
            for i in blocks * 16..len {
                dst[i] += u16::from(r[i]);
            }
        }
    }
}

fn sum_rows_u16_scalar(rows: &[&[u8]], dst: &mut [u16]) {
    let Some((&first, rest)) = rows.split_first() else {
        dst.fill(0);
        return;
    };
    for (c, &v) in dst.iter_mut().zip(first) {
        *c = u16::from(v);
    }
    for &r in rest {
        for (c, &v) in dst.iter_mut().zip(r) {
            *c += u16::from(v);
        }
    }
}

/// `picture` (premultiplied BGRA) scaled down to fit [`DRAG_IMAGE_SIDE`] (each pixel the
/// mean of the ones it covers), or as it is when it already fits: the drag image of a pin.
pub fn drag_thumbnail(picture: &Bitmap) -> Bitmap {
    let Size { w, h } = picture.size;
    let long = w.max(h).max(1);
    if long <= DRAG_IMAGE_SIDE {
        return picture.clone();
    }
    let scale = |v: u32| ((u64::from(v) * u64::from(DRAG_IMAGE_SIDE)) / u64::from(long)).max(1);
    let size = Size {
        w: scale(w) as u32,
        h: scale(h) as u32,
    };
    let mut out = Bitmap::new(size);
    let stride = w as usize * 4;
    if stride == 0 {
        return out;
    }
    // The pixels of the picture that pixel `i` of `n` covers along a side of `of` pixels.
    let span = |i: u32, n: u32, of: u32| {
        let from = (u64::from(i) * u64::from(of) / u64::from(n)) as u32;
        let to = ((u64::from(i + 1) * u64::from(of)).div_ceil(u64::from(n)) as u32).max(from + 1);
        from as usize..to.min(of) as usize
    };
    let cols: Vec<std::ops::Range<usize>> = (0..size.w).map(|x| span(x, size.w, w)).collect();
    let out_stride = cols.len() * 4;

    let render_band = |band: &mut [u8], first_y: usize| {
        let mut columns_u16 = vec![0u16; stride];
        let mut columns_u32 = Vec::new();
        let mut row_ptrs: Vec<&[u8]> = Vec::new();

        for (dy, out_row) in band.chunks_exact_mut(out_stride).enumerate() {
            let y = (first_y + dy) as u32;
            let rows = span(y, size.h, h);
            let ry = rows.len();
            row_ptrs.clear();
            for row in picture.bgra[rows.start * stride..rows.end * stride].chunks_exact(stride) {
                row_ptrs.push(row);
            }
            if row_ptrs.len() <= 255 {
                sum_rows_u16(&row_ptrs, &mut columns_u16);
                for (d, col) in out_row.as_chunks_mut::<4>().0.iter_mut().zip(&cols) {
                    let mut sum = [0u32; 4];
                    for px in columns_u16[col.start * 4..col.end * 4].as_chunks::<4>().0 {
                        sum[0] += u32::from(px[0]);
                        sum[1] += u32::from(px[1]);
                        sum[2] += u32::from(px[2]);
                        sum[3] += u32::from(px[3]);
                    }
                    let n = ((ry * col.len()) as u64).max(1);
                    *d = sum.map(|s| drag_div_channel(u64::from(s), n));
                }
            } else {
                columns_u32.resize(stride, 0);
                columns_u32.fill(0);
                for chunk in row_ptrs.chunks(255) {
                    sum_rows_u16(chunk, &mut columns_u16);
                    for (acc, &v) in columns_u32.iter_mut().zip(&columns_u16) {
                        *acc += u32::from(v);
                    }
                }
                for (d, col) in out_row.as_chunks_mut::<4>().0.iter_mut().zip(&cols) {
                    let mut sum = [0u64; 4];
                    for px in columns_u32[col.start * 4..col.end * 4].as_chunks::<4>().0 {
                        sum[0] += u64::from(px[0]);
                        sum[1] += u64::from(px[1]);
                        sum[2] += u64::from(px[2]);
                        sum[3] += u64::from(px[3]);
                    }
                    let n = ((ry * col.len()) as u64).max(1);
                    *d = sum.map(|s| drag_div_channel(s, n));
                }
            }
        }
    };

    if u64::from(w) * u64::from(h) < DRAG_SPLIT_MIN_PIXELS || size.h < 16 {
        render_band(&mut out.bgra, 0);
    } else {
        let band_rows = (size.h as usize).div_ceil(16).max(4);
        let bands: Vec<std::sync::Mutex<&mut [u8]>> = out
            .bgra
            .chunks_mut(out_stride * band_rows)
            .map(std::sync::Mutex::new)
            .collect();
        let whole = snip_win::split(bands.len(), &|i| {
            if let Ok(mut band) = bands[i].lock() {
                render_band(&mut band, i * band_rows);
            }
        });
        drop(bands);
        if !whole {
            // A task panicked and may have left its band unwritten: do all of it here, as before
            // the work was split, so the result is whole or the panic surfaces as it did.
            render_band(&mut out.bgra, 0);
        }
    }
    out
}

/// The data a drag of the PNG file `file` (holding `png`) offers: the file (CF_HDROP, and
/// "Preferred DropEffect" copy) and the picture ("PNG"). COM must be set up on the thread.
pub fn drag_data(file: &Path, png: &[u8]) -> Result<IDataObject, WinError> {
    // SAFETY: no folder and no items: an empty Shell data object that takes any format.
    let data: IDataObject = unsafe { SHCreateDataObject(None, None, None::<&IDataObject>) }
        .map_err(|e| WinError::new("drag: SHCreateDataObject", e.code().0))?;
    let files = drop_files_block(&[PathBuf::from(file)]);
    let effect = DROPEFFECT_COPY.0.to_le_bytes();
    for (format, bytes) in [
        (u32::from(CF_HDROP.0), files.as_slice()),
        (png_format(), png),
        (drop_effect_format(), effect.as_slice()),
    ] {
        let memory = global_with(bytes.len(), |b| b.copy_from_slice(bytes))?;
        set(&data, format, memory)?;
    }
    Ok(data)
}

/// Hands `memory` to `data` as `format` on global memory; the data object owns it after.
fn set(data: &IDataObject, format: u32, memory: OwnedGlobal) -> Result<(), WinError> {
    let etc = formatetc(format);
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 {
            hGlobal: HGLOBAL(memory.raw().0),
        },
        pUnkForRelease: core::mem::ManuallyDrop::new(None),
    };
    // SAFETY: `etc` and `medium` are live locals describing an unlocked movable block; with
    // `fRelease` the object owns it on success, and on failure `memory` frees it.
    unsafe { data.SetData(&etc, &medium, true) }
        .map_err(|e| WinError::new("drag: IDataObject::SetData", e.code().0))?;
    let _ = memory.into_raw();
    Ok(())
}

/// The format `format` on global memory, for the whole of the content.
pub(crate) fn formatetc(format: u32) -> FORMATETC {
    FORMATETC {
        cfFormat: format as u16,
        ptd: core::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// Drags the PNG file `file` (holding `png`) out: an OLE drag that copies, never moves, with
/// `image` (premultiplied BGRA, [`drag_thumbnail`]) under the pointer `offset` pixels from
/// its top-left corner, or the Shell's own image without one. Returns once the drag ends
/// (the call runs the drag's own message loop): true when it was dropped somewhere. Call it
/// on the UI thread while the main mouse button is down.
pub fn drag_out(
    file: &Path,
    png: &[u8],
    image: Option<&Bitmap>,
    offset: (i32, i32),
) -> Result<bool, WinError> {
    // OLE on this thread (a thread that has it already only gets S_FALSE).
    // SAFETY: no reserved pointer; OLE stays for the thread's life, as the UI thread's.
    unsafe { OleInitialize(None) }.map_err(|e| WinError::new("drag: OleInitialize", e.code().0))?;
    let data = drag_data(file, png)?;
    if let Some(image) = image {
        // Without it the Shell shows its own image: the drag goes on all the same.
        let _ = set_image(&data, image, offset);
    }
    // SAFETY: a live data object; no window and no drop source: the Shell's own.
    let effect = unsafe { SHDoDragDrop(None, &data, None, DROPEFFECT_COPY) }
        .map_err(|e| WinError::new("drag: SHDoDragDrop", e.code().0))?;
    Ok(effect != DROPEFFECT_NONE)
}

/// Gives `data` the drag image `image` with the pointer at `offset` in it.
fn set_image(data: &IDataObject, image: &Bitmap, offset: (i32, i32)) -> Result<(), WinError> {
    let Size { w, h } = image.size;
    // SAFETY: a plain COM creation on a thread with OLE.
    let helper: IDragSourceHelper =
        unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| WinError::new("drag: DragDropHelper", e.code().0))?;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            // Top-down rows, as the bitmap holds them.
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = core::ptr::null_mut();
    // SAFETY: `info` describes a 32-bit top-down DIB; `bits` receives its pixels.
    let bitmap = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) }
        .map_err(|e| WinError::new("drag: CreateDIBSection", e.code().0))?;
    if bits.is_null() {
        // SAFETY: the bitmap made just above, not selected anywhere.
        let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
        return Err(WinError::new("drag: no pixels", 0));
    }
    let len = (w as usize) * (h as usize) * 4;
    // SAFETY: the section holds `w * h` 32-bit pixels and nothing else refers to it yet.
    let out = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), len) };
    // Straight alpha: the helper multiplies by it itself.
    for (d, s) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(image.bgra.as_chunks::<4>().0)
    {
        *d = unpremultiply(*s);
    }
    let shdi = SHDRAGIMAGE {
        sizeDragImage: SIZE {
            cx: w as i32,
            cy: h as i32,
        },
        ptOffset: POINT {
            x: offset.0.clamp(0, w as i32),
            y: offset.1.clamp(0, h as i32),
        },
        hbmpDragImage: bitmap,
        // CLR_NONE: no colour key, the alpha says what shows.
        crColorKey: COLORREF(0xffff_ffff),
    };
    // SAFETY: `shdi` is a live local naming our bitmap; the helper keeps it on success.
    let set = unsafe { helper.InitializeFromBitmap(&shdi, data) };
    if let Err(e) = set {
        // SAFETY: the bitmap made above, which the helper did not take.
        let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
        return Err(WinError::new("drag: InitializeFromBitmap", e.code().0));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::parse_drop_files;
    use crate::com::Com;
    use windows::Win32::System::Com::COINIT_APARTMENTTHREADED;
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::System::Ole::ReleaseStgMedium;

    /// The bytes of `format` in `data`.
    fn bytes_of(data: &IDataObject, format: u32) -> Vec<u8> {
        let etc = formatetc(format);
        // SAFETY: a live data object and a filled-in format; the medium is released below,
        // and its memory read only while locked.
        unsafe {
            assert!(data.QueryGetData(&etc).is_ok(), "format {format} offered");
            let mut medium = data.GetData(&etc).unwrap();
            let memory = medium.u.hGlobal;
            let len = GlobalSize(memory);
            let p = GlobalLock(memory).cast::<u8>();
            let out = std::slice::from_raw_parts(p, len).to_vec();
            let _ = GlobalUnlock(memory);
            ReleaseStgMedium(&mut medium);
            out
        }
    }

    /// A pin dragged out offers its PNG as a file to copy and as the picture itself.
    #[test]
    fn a_drag_out_offers_the_png_as_a_file_and_as_a_picture() {
        let _com = Com::init(COINIT_APARTMENTTHREADED).unwrap();
        let file = Path::new(r"D:\Facet\Recordings (temporary)\Screenshot 2026-12-10 101500.png");
        let png = [0x89, b'P', b'N', b'G', 1, 2, 3];
        let data = drag_data(file, &png).unwrap();
        let files = parse_drop_files(&bytes_of(&data, u32::from(CF_HDROP.0))).unwrap();
        assert_eq!(files, [file.to_path_buf()]);
        assert!(bytes_of(&data, png_format()).starts_with(&png));
        let effect = bytes_of(&data, drop_effect_format());
        assert_eq!(effect[..4], DROPEFFECT_COPY.0.to_le_bytes());
    }

    /// The drag image fits 240 px, keeping the picture's shape; a small one stays as it is.
    #[test]
    fn a_drag_image_fits_240_pixels() {
        let big = Bitmap {
            size: Size { w: 960, h: 480 },
            bgra: vec![0x80; 960 * 480 * 4],
        };
        let t = drag_thumbnail(&big);
        assert_eq!(t.size, Size { w: 240, h: 120 });
        assert!(t.bgra.iter().all(|&v| v == 0x80));
        let small = Bitmap {
            size: Size { w: 100, h: 50 },
            bgra: vec![7; 100 * 50 * 4],
        };
        assert!(drag_thumbnail(&small) == small);
    }

    /// The drag image as it was made before the picture was walked row by row: for each of
    /// its pixels, the mean of the block of the picture it covers.
    fn thumbnail_by_blocks(picture: &Bitmap) -> Bitmap {
        let Size { w, h } = picture.size;
        let long = w.max(h).max(1);
        let scale = |v: u32| ((u64::from(v) * u64::from(DRAG_IMAGE_SIDE)) / u64::from(long)).max(1);
        let size = Size {
            w: scale(w) as u32,
            h: scale(h) as u32,
        };
        let mut out = Bitmap::new(size);
        let span = |i: u32, n: u32, of: u32| {
            let from = (u64::from(i) * u64::from(of) / u64::from(n)) as u32;
            let to =
                ((u64::from(i + 1) * u64::from(of)).div_ceil(u64::from(n)) as u32).max(from + 1);
            from..to.min(of)
        };
        for y in 0..size.h {
            for x in 0..size.w {
                let (mut sum, mut n) = ([0u64; 4], 0u64);
                for sy in span(y, size.h, h) {
                    for sx in span(x, size.w, w) {
                        let at = ((sy as usize) * (w as usize) + sx as usize) * 4;
                        for (s, &v) in sum.iter_mut().zip(&picture.bgra[at..at + 4]) {
                            *s += u64::from(v);
                        }
                        n += 1;
                    }
                }
                let at = ((y as usize) * (size.w as usize) + x as usize) * 4;
                for (d, s) in out.bgra[at..at + 4].iter_mut().zip(sum) {
                    *d = (s / n.max(1)) as u8;
                }
            }
        }
        out
    }

    /// Sizes that do not divide evenly (the blocks then overlap by a pixel), a wide and a
    /// tall strip, and a side of one pixel: the same drag image as block by block.
    #[test]
    fn a_drag_image_is_the_mean_of_each_block_of_the_picture() {
        for (w, h) in [
            (701, 333),
            (241, 241),
            (1000, 250),
            (250, 1000),
            (3000, 1),
            (1, 777),
            (1201, 701),
            (33, 600),
        ] {
            let mut seed = 0x2545_F491u32;
            let bgra = (0..w as usize * h as usize * 4)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    (seed >> 11) as u8
                })
                .collect();
            let picture = Bitmap {
                size: Size { w, h },
                bgra,
            };
            assert!(
                drag_thumbnail(&picture) == thumbnail_by_blocks(&picture),
                "{w} x {h}"
            );
        }
    }

    /// Each SIMD level of `sum_rows_u16`, called directly (so a PC without AVX2 runs code
    /// these tests have run too), gives the plain column sums, for 1 to 9 rows and for 255
    /// rows of 255 (the most a `u16` holds), at lengths around every vector width.
    #[test]
    fn every_simd_level_of_sum_rows_u16_gives_the_column_sums() {
        type Sum = fn(&[&[u8]], &mut [u16]);
        let mut levels: Vec<(&str, Sum)> =
            vec![("scalar", sum_rows_u16_scalar), ("dispatch", sum_rows_u16)];
        #[cfg(target_arch = "x86_64")]
        {
            fn sse2(rows: &[&[u8]], dst: &mut [u16]) {
                // SAFETY: SSE2 is part of x86_64.
                unsafe { sum_rows_u16_sse2(rows, dst) }
            }
            levels.push(("sse2", sse2));
            if std::arch::is_x86_feature_detected!("avx2") {
                fn avx2(rows: &[&[u8]], dst: &mut [u16]) {
                    // SAFETY: the caller checked for AVX2.
                    unsafe { sum_rows_u16_avx2(rows, dst) }
                }
                levels.push(("avx2", avx2));
            }
        }
        let mut seed = 0x2545_F491u32;
        let data: Vec<u8> = (0..255 * 300)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed >> 24) as u8
            })
            .collect();
        let full = vec![255u8; 300];
        for (name, f) in levels {
            for len in (0..=40).chain([47, 48, 49, 63, 64, 65, 300]) {
                let mut cases: Vec<Vec<&[u8]>> = (1..=9)
                    .map(|n| (0..n).map(|r| &data[r * 300..r * 300 + len]).collect())
                    .collect();
                cases.push(vec![&full[..len]; 255]);
                cases.push((0..255).map(|r| &data[r * 300..r * 300 + len]).collect());
                for rows in cases {
                    let want: Vec<u16> = (0..len)
                        .map(|i| rows.iter().map(|r| u16::from(r[i])).sum())
                        .collect();
                    let mut got = vec![0xA5A5; len];
                    f(&rows, &mut got);
                    assert_eq!(got, want, "{name}: len {len}, {} rows", rows.len());
                }
            }
        }
    }

    /// More rows than a `u16` sum holds, or a row shorter than the sums, is refused (the
    /// SIMD levels would wrap silently or read past the row), in release too.
    #[test]
    #[should_panic(expected = "sum_rows_u16")]
    fn sum_rows_u16_refuses_more_than_255_rows() {
        let row = [255u8; 16];
        let mut sums = [0u16; 16];
        sum_rows_u16(&[&row[..]; 256], &mut sums);
    }
}
