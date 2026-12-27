//! Dragging a picture out of Facet as a file (a pin's Ctrl+drag, as CleanShot X and Shottr
//! do): an OLE drag offering a PNG file (CF_HDROP, with "Preferred DropEffect" set to copy)
//! and the picture itself (the registered "PNG" format), so it drops into Explorer, chat
//! apps, browsers and mail. The data object is the Shell's ([`SHCreateDataObject`]), which
//! takes any format and carries the drag image; the drop source is the Shell's too
//! ([`SHDoDragDrop`]).

use std::path::{Path, PathBuf};

use snip_geometry::{Bitmap, Size};
use snip_win::{WinError, sum_rows_u16};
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
fn drag_recip(n: u64) -> Option<u64> {
    (1..=MAX_DRAG_RECIP_COUNT)
        .contains(&n)
        .then(|| (1u64 << 54).div_ceil(n))
}

#[inline]
fn drag_div_channel(sum: u64, n: u64, recip: Option<u64>) -> u8 {
    match recip {
        Some(r) => ((sum * r) >> 54) as u8,
        None => (sum / n.max(1)) as u8,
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
    if stride == 0 || h == 0 {
        return out;
    }
    // The pixels of the picture that pixel `i` of `n` covers along a side of `of` pixels.
    let span = |i: u32, n: u32, of: u32| {
        let from = (u64::from(i) * u64::from(of) / u64::from(n)) as u32;
        let to = ((u64::from(i + 1) * u64::from(of)).div_ceil(u64::from(n)) as u32).max(from + 1);
        from as usize..to.min(of) as usize
    };
    let cols: Vec<std::ops::Range<usize>> = (0..size.w).map(|x| span(x, size.w, w)).collect();
    let base_cw = (w / size.w) as usize;
    let out_stride = cols.len() * 4;
    // Each span covers ceil(h / size.h) rows, possibly one more at a partial
    // edge. Allow for that row within the space a short span would grow to.
    let short = (h.div_ceil(size.h) as usize).max(4);
    let row_slots = (short + 1).min(short.next_power_of_two());

    let render_band = |band: &mut [u8], first_y: usize| {
        let mut columns_u16 = vec![0u16; stride];
        let mut columns_u32 = Vec::new();
        let mut row_ptrs: Vec<&[u8]> = Vec::with_capacity(row_slots);

        for (dy, out_row) in band.chunks_exact_mut(out_stride).enumerate() {
            let y = (first_y + dy) as u32;
            let rows = span(y, size.h, h);
            let ry = rows.len();
            row_ptrs.clear();
            row_ptrs
                .extend(picture.bgra[rows.start * stride..rows.end * stride].chunks_exact(stride));
            // `span` widths along a row lie in `base_cw..=base_cw + 2`: precompute up to 3
            // reciprocals per row instead of dividing 4 times per output pixel.
            let n0 = ((ry * base_cw) as u64).max(1);
            let n1 = ((ry * (base_cw + 1)) as u64).max(1);
            let n2 = ((ry * (base_cw + 2)) as u64).max(1);
            let r0 = drag_recip(n0);
            let r1 = drag_recip(n1);
            let r2 = drag_recip(n2);
            let row_div = |cw: usize| -> (u64, Option<u64>) {
                if cw == base_cw {
                    (n0, r0)
                } else if cw == base_cw + 1 {
                    (n1, r1)
                } else if cw == base_cw + 2 {
                    (n2, r2)
                } else {
                    let n = ((ry * cw) as u64).max(1);
                    (n, drag_recip(n))
                }
            };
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
                    let (n, recip) = row_div(col.len());
                    *d = sum.map(|s| drag_div_channel(u64::from(s), n, recip));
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
                    let (n, recip) = row_div(col.len());
                    *d = sum.map(|s| drag_div_channel(s, n, recip));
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
            (7, 1281),
            (7, 1729),
            (3, 61_441),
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
}
