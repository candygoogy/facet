//! Reading a picture file (PNG, JPEG, BMP or WebP) into a premultiplied [`Bitmap`] via
//! Windows Imaging Component (WIC).
//!
//! Format and dimensions are checked from the header before decoding or allocating pixel
//! memory, so a file that pretends to be huge is refused at once. Embedded colour profiles
//! are converted to sRGB, EXIF orientation is applied, transparency is kept as premultiplied
//! BGRA, and every COM handle is dropped before returning so the file is never locked after
//! reading.

use std::fs::File;
use std::io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use snip_geometry::{Bitmap, Size};
use snip_win::Com;
use tracing::warn;
use windows::Win32::Foundation::{E_OUTOFMEMORY, HANDLE};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatBmp, GUID_ContainerFormatJpeg,
    GUID_ContainerFormatPng, GUID_ContainerFormatWebp, GUID_WICPixelFormat32bppBGRA,
    GUID_WICPixelFormat32bppPBGRA, IWICBitmapDecoder, IWICBitmapFrameDecode, IWICBitmapSource,
    IWICColorContext, IWICImagingFactory, WICBitmapCacheOnLoad, WICBitmapTransformFlipHorizontal,
    WICBitmapTransformFlipVertical, WICBitmapTransformOptions, WICBitmapTransformRotate0,
    WICBitmapTransformRotate90, WICBitmapTransformRotate180, WICBitmapTransformRotate270,
    WICColorContextExifColorSpace, WICColorContextProfile, WICConvertBitmapSource,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::FileSystem::{FILE_TYPE_DISK, GetFileType, SECURITY_ANONYMOUS};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance};
use windows::Win32::System::Variant::{VT_I2, VT_I4, VT_UI1, VT_UI2, VT_UI4};
use windows::core::{Interface, w};

use crate::encode::pastable;

pub mod wallpaper;

/// The most pixels an opened picture may have along either side (16 tiles of 4,096 px in
/// `snip-render`'s tiled bitmap renderer, keeping tall panoramas openable while
/// blocking degenerate 1 x 200,000,000 shapes that would allocate tens of thousands of tiles).
#[expect(dead_code, reason = "unused, pending separate removal")]
pub(crate) const MAX_OPEN_SIDE: u32 = 65_536;

/// Maximum header bytes read when looking for a JPEG marker so a huge non-image blob after
/// `FF D8` cannot stall header inspection. A segment's payload is skipped and does not count.
const MAX_JPEG_HEADER_SCAN: u64 = 2 * 1024 * 1024;

/// Maximum metadata chunk size (EXIF / ICCP) read from PNG or WebP chunks.
const MAX_METADATA_BYTES: usize = 4 * 1024 * 1024;

/// Optional fallback metadata parsed from container chunks that Windows' WIC codecs do not
/// always surface (PNG `eXIf`, `Exif\0\0`-prefixed WebP `EXIF`, and WebP `ICCP`).
#[derive(Default)]
struct ExtraMetadata {
    exif_orientation: Option<u16>,
    icc_profile: Option<Vec<u8>>,
}

/// Supported picture container formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureKind {
    /// Portable Network Graphics (`.png`).
    Png,
    /// JPEG (`.jpg`, `.jpeg`).
    Jpg,
    /// Windows Bitmap (`.bmp`).
    Bmp,
    /// WebP (`.webp`).
    Webp,
}

/// Why a picture could not be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    /// Not one of the four supported file types (PNG, JPG, BMP, WebP).
    #[error("unsupported file kind")]
    UnsupportedKind,
    /// Valid WebP file, but Windows' WebP WIC codec is not installed.
    #[error("Windows WebP codec is not installed")]
    MissingWebpCodec,
    /// The file or its folder does not exist.
    #[error("file not found")]
    NotFound,
    /// The file could not be opened for reading.
    #[error("file unavailable")]
    Unavailable,
    /// Damaged, truncated, or mislabelled file.
    #[error("damaged or invalid picture")]
    Broken,
    /// Stated dimensions exceed what the editor can hold.
    #[error("picture is too large ({width} x {height})")]
    TooLarge {
        /// Width reported in the picture header.
        width: u32,
        /// Height reported in the picture header.
        height: u32,
    },
}

/// Whether `w` by `h` fits the [frame size limits](snip_geometry::frame::byte_len).
pub(crate) fn openable_size(w: u32, h: u32) -> bool {
    snip_geometry::frame::byte_len(Size { w, h }).is_some()
}

/// Whether `path` has one of the four picture extensions Facet opens (case-insensitive).
pub fn supported_extension(path: &Path) -> bool {
    snip_win::open_with::media(path) == Some(snip_win::open_with::Media::Picture)
}

/// What header inspection found before decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeaderInfo {
    kind: PictureKind,
    dimensions: (u32, u32),
}

/// Opens a picture file at `path` into a premultiplied BGRA [`Bitmap`].
///
/// Refuses unsupported extensions immediately, checks the file's header magic and stated
/// dimensions before decoding, decodes with WIC (honouring EXIF orientation, transparency
/// and embedded ICC colour profiles), and releases all handles before returning.
pub fn open_picture(path: &Path) -> Result<Bitmap, OpenError> {
    if is_device_or_reserved_path(path) {
        return Err(OpenError::Broken);
    }
    if !supported_extension(path) {
        return Err(OpenError::UnsupportedKind);
    }
    let file = open_real_file(path)?;
    open_picture_handle(file)
}

/// Returns true for Windows device paths (`\\.\...`, non-disk `\\?\...`), reserved DOS
/// device/console names (`CON`, `NUL`, `AUX`, `PRN`, `COM1`..`COM9`, `LPT1`..`LPT9`,
/// `CONIN$`, `CONOUT$`, including superscript port numbers), or paths
/// containing interior NUL bytes. Allows normal local paths,
/// `\\?\<drive>:\...`, and UNC network paths (`\\server\share\...`, `\\?\UNC\...`).
fn is_device_or_reserved_path(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.is_empty() || bytes.contains(&0) {
        return true;
    }
    if bytes.len() >= 4
        && (bytes[0] == b'\\' || bytes[0] == b'/')
        && (bytes[1] == b'\\' || bytes[1] == b'/')
        && (bytes[3] == b'\\' || bytes[3] == b'/')
    {
        if bytes[2] == b'.' {
            return true;
        }
        if bytes[2] == b'?' {
            let rb = &bytes[4..];
            let is_drive = rb.len() >= 3
                && rb[0].is_ascii_alphabetic()
                && rb[1] == b':'
                && (rb[2] == b'\\' || rb[2] == b'/');
            let is_unc = rb.len() >= 4
                && rb[..3].eq_ignore_ascii_case(b"UNC")
                && (rb[3] == b'\\' || rb[3] == b'/');
            if !is_drive && !is_unc {
                return true;
            }
        }
    }
    let Some(file_name) = path.file_name() else {
        return false;
    };
    // Only the stem has to be valid text. Windows can pass unpaired
    // surrogates in the extension and the name still refers to a device.
    let base = file_name
        .as_encoded_bytes()
        .split(|b| *b == b'.')
        .next()
        .unwrap_or_default();
    std::str::from_utf8(base)
        .is_ok_and(|base| snip_win::transfer_file::is_dos_device_name(base.trim_end_matches(' ')))
}

/// Let Rust handle long Windows paths and normal read/write/delete sharing. Setting
/// the security flags also sets SECURITY_SQOS_PRESENT if a reparse point leads to a pipe.
fn open_real_file(path: &Path) -> Result<File, OpenError> {
    File::options()
        .read(true)
        .security_qos_flags(SECURITY_ANONYMOUS.0)
        .open(path)
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => OpenError::NotFound,
            std::io::ErrorKind::PermissionDenied if path.is_dir() => OpenError::UnsupportedKind,
            _ => OpenError::Unavailable,
        })
}

fn verify_disk_file(file: &File) -> Result<(), OpenError> {
    // SAFETY: `file` owns a live OS handle; `GetFileType` queries only its kernel file type.
    if unsafe { GetFileType(HANDLE(file.as_raw_handle())) } != FILE_TYPE_DISK {
        return Err(OpenError::Broken);
    }
    Ok(())
}

/// Inspects and decodes an already-open [`File`] using the same OS handle for both header
/// checks and WIC decoding, closing the handle before returning.
fn open_picture_handle(mut file: File) -> Result<Bitmap, OpenError> {
    verify_disk_file(&file)?;
    let meta = file.metadata().map_err(|_| OpenError::Unavailable)?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(OpenError::Broken);
    }
    let file_len = meta.len();
    let (kind, extra) = {
        let mut reader = BufReader::new(&mut file);
        let header = inspect_header(&mut reader, file_len)?;
        check_size(header.dimensions, openable_size)?;
        let extra = check_stream_completeness(&mut reader, file_len, header.kind)?;
        (header.kind, extra)
    };
    // Keep `file` open across WIC decoding so the exact checked handle is decoded, and drop
    // all WIC objects before `file` is dropped on return.
    decode_open_file_with_wic(&mut file, kind, &extra)
        .map_err(|e| missing_or_broken(e, kind, reads_webp))
}

/// Decodes a PNG, JPEG, BMP or WebP picture from `bytes` into a premultiplied BGRA [`Bitmap`].
///
/// Checks header magic and stated dimensions before passing anything to WIC.
pub fn open_picture_bytes(bytes: &[u8]) -> Result<Bitmap, OpenError> {
    if bytes.is_empty() {
        return Err(OpenError::Broken);
    }
    let mut cursor = Cursor::new(bytes);
    let len = bytes.len() as u64;
    let header = inspect_header(&mut cursor, len)?;
    check_size(header.dimensions, openable_size)?;
    let extra = check_stream_completeness(&mut cursor, len, header.kind)?;
    decode_bytes_with_wic(bytes, header.kind, &extra, openable_size)
        .map_err(|e| missing_or_broken(e, header.kind, reads_webp))
}

/// A pasted PNG that needs turning or mirroring uses the same WIC path as Open.
/// Leave upright pictures to the one-pass PNG decoder, including Facet's own copies.
pub(crate) fn oriented_paste(bytes: &[u8]) -> Result<Option<Bitmap>, OpenError> {
    let (extra, _) = inspect_png_chunks(&mut Cursor::new(bytes), bytes.len() as u64);
    if matches!(extra.exif_orientation, Some(2..=8)) {
        decode_bytes_with_wic(bytes, PictureKind::Png, &extra, pastable).map(Some)
    } else {
        Ok(None)
    }
}

fn check_size((w, h): (u32, u32), fits: fn(u32, u32) -> bool) -> Result<(), OpenError> {
    if w == 0 || h == 0 {
        return Err(OpenError::Broken);
    }
    if !fits(w, h) {
        return Err(OpenError::TooLarge {
            width: w,
            height: h,
        });
    }
    Ok(())
}

/// Reads the first bytes of `r` to verify it starts with a valid PNG, JPEG, BMP or WebP
/// signature and extracts its stated dimensions.
fn inspect_header<R: BufRead + Seek>(r: &mut R, total_len: u64) -> Result<HeaderInfo, OpenError> {
    r.seek(SeekFrom::Start(0)).map_err(|_| OpenError::Broken)?;
    let mut head = Vec::with_capacity(32);
    let n = r
        .take(32)
        .read_to_end(&mut head)
        .map_err(|_| OpenError::Broken)?;
    if n < 2 {
        return Err(OpenError::Broken);
    }
    if n >= 8 && head[..8] == *b"\x89PNG\r\n\x1a\n" {
        return inspect_png(&head);
    }
    if head[0] == 0xFF && head[1] == 0xD8 {
        return inspect_jpeg(r);
    }
    if n >= 2 && head[..2] == *b"BM" {
        return inspect_bmp(&head, total_len);
    }
    if n >= 12 && head[..4] == *b"RIFF" && head[8..12] == *b"WEBP" {
        return inspect_webp(&head, total_len);
    }
    Err(OpenError::Broken)
}

fn inspect_png(head: &[u8]) -> Result<HeaderInfo, OpenError> {
    // 8-byte signature + 4-byte IHDR len + 4-byte "IHDR" + 4-byte width + 4-byte height = 24.
    if head.len() < 24 || &head[12..16] != b"IHDR" {
        return Err(OpenError::Broken);
    }
    let chunk_len = u32::from_be_bytes([head[8], head[9], head[10], head[11]]);
    if chunk_len < 13 {
        return Err(OpenError::Broken);
    }
    let w = u32::from_be_bytes([head[16], head[17], head[18], head[19]]);
    let h = u32::from_be_bytes([head[20], head[21], head[22], head[23]]);
    Ok(HeaderInfo {
        kind: PictureKind::Png,
        dimensions: (w, h),
    })
}

fn inspect_bmp(head: &[u8], total_len: u64) -> Result<HeaderInfo, OpenError> {
    // 14-byte BITMAPFILEHEADER + at least 12-byte BITMAPCOREHEADER.
    if head.len() < 26 {
        return Err(OpenError::Broken);
    }
    let declared_size = u32::from_le_bytes([head[2], head[3], head[4], head[5]]);
    let data_offset = u32::from_le_bytes([head[10], head[11], head[12], head[13]]);
    if u64::from(data_offset) > total_len {
        return Err(OpenError::Broken);
    }
    // Some encoders set bfSize = 0; when set and larger than the file, the BMP is cut off.
    if declared_size > 0 && u64::from(declared_size) > total_len {
        return Err(OpenError::Broken);
    }
    let dib_size = u32::from_le_bytes([head[14], head[15], head[16], head[17]]);
    let (w, h) = if dib_size == 12 {
        let w = u32::from(u16::from_le_bytes([head[18], head[19]]));
        let h = u32::from(u16::from_le_bytes([head[20], head[21]]));
        (w, h)
    } else if dib_size >= 40 {
        let w = i32::from_le_bytes([head[18], head[19], head[20], head[21]]);
        let h = i32::from_le_bytes([head[22], head[23], head[24], head[25]]);
        if w <= 0 || h == 0 {
            return Err(OpenError::Broken);
        }
        (w as u32, h.unsigned_abs())
    } else {
        return Err(OpenError::Broken);
    };
    Ok(HeaderInfo {
        kind: PictureKind::Bmp,
        dimensions: (w, h),
    })
}

fn inspect_webp(head: &[u8], total_len: u64) -> Result<HeaderInfo, OpenError> {
    if head.len() < 20 {
        return Err(OpenError::Broken);
    }
    let riff_size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
    if u64::from(riff_size).saturating_add(8) > total_len {
        return Err(OpenError::Broken);
    }
    let fourcc = &head[12..16];
    let dimensions = match fourcc {
        b"VP8X" if head.len() >= 30 => {
            let w =
                (u32::from(head[24]) | (u32::from(head[25]) << 8) | (u32::from(head[26]) << 16))
                    + 1;
            let h =
                (u32::from(head[27]) | (u32::from(head[28]) << 8) | (u32::from(head[29]) << 16))
                    + 1;
            (w, h)
        }
        b"VP8 " if head.len() >= 30 => {
            // Keyframe start code at chunk payload + 3 (= offset 23).
            if head[23..26] != [0x9D, 0x01, 0x2A] {
                return Err(OpenError::Broken);
            }
            let w = u32::from(u16::from_le_bytes([head[26], head[27]]) & 0x3FFF);
            let h = u32::from(u16::from_le_bytes([head[28], head[29]]) & 0x3FFF);
            (w, h)
        }
        b"VP8L" if head.len() >= 25 => {
            if head[20] != 0x2F {
                return Err(OpenError::Broken);
            }
            let bits = u32::from_le_bytes([head[21], head[22], head[23], head[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            (w, h)
        }
        _ => return Err(OpenError::Broken),
    };
    Ok(HeaderInfo {
        kind: PictureKind::Webp,
        dimensions,
    })
}

/// Reads the next JPEG marker byte after `0xFF` (skipping non-`0xFF` bytes and fill `0xFF`
/// bytes) using `BufRead` slices directly so large non-image blobs scan quickly.
fn next_jpeg_marker<R: BufRead>(r: &mut R, remaining: &mut u64) -> Result<u8, OpenError> {
    let mut in_ff = false;
    while *remaining > 0 {
        let buf = r.fill_buf().map_err(|_| OpenError::Broken)?;
        if buf.is_empty() {
            return Err(OpenError::Broken);
        }
        let max = buf.len().min(*remaining as usize);
        for (i, &b) in buf[..max].iter().enumerate() {
            if !in_ff {
                if b == 0xFF {
                    in_ff = true;
                }
            } else if b != 0xFF {
                let consumed = i + 1;
                r.consume(consumed);
                *remaining -= consumed as u64;
                return Ok(b);
            }
        }
        r.consume(max);
        *remaining -= max as u64;
    }
    Err(OpenError::Broken)
}

/// Stop at the requested segment's payload and return its length.
fn seek_jpeg_segment<R: BufRead + Seek>(
    r: &mut R,
    wanted: impl Fn(u8) -> bool,
) -> Result<u16, OpenError> {
    r.seek(SeekFrom::Start(2)).map_err(|_| OpenError::Broken)?;
    let mut remaining = MAX_JPEG_HEADER_SCAN;
    loop {
        let marker = next_jpeg_marker(r, &mut remaining)?;
        if marker == 0x00 || (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
            continue;
        }
        if marker == 0xD9 || remaining < 2 {
            return Err(OpenError::Broken);
        }
        let mut len_buf = [0u8; 2];
        r.read_exact(&mut len_buf).map_err(|_| OpenError::Broken)?;
        remaining -= 2;
        let payload = u16::from_be_bytes(len_buf)
            .checked_sub(2)
            .ok_or(OpenError::Broken)?;
        if wanted(marker) {
            return Ok(payload);
        }
        if marker == 0xDA {
            return Err(OpenError::Broken);
        }
        r.seek_relative(i64::from(payload))
            .map_err(|_| OpenError::Broken)?;
    }
}

fn inspect_jpeg<R: BufRead + Seek>(r: &mut R) -> Result<HeaderInfo, OpenError> {
    let payload = seek_jpeg_segment(
        r,
        |marker| matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF),
    )?;
    if payload < 5 {
        return Err(OpenError::Broken);
    }
    let mut sof = [0u8; 5];
    r.read_exact(&mut sof).map_err(|_| OpenError::Broken)?;
    let h = u32::from(u16::from_be_bytes([sof[1], sof[2]]));
    let w = u32::from(u16::from_be_bytes([sof[3], sof[4]]));
    Ok(HeaderInfo {
        kind: PictureKind::Jpg,
        dimensions: (w, h),
    })
}

/// Checks basic end-of-stream completeness so WIC's tolerant JPEG/BMP decoders do not
/// silently produce half-grey pictures from truncated files.
fn check_stream_completeness<R: BufRead + Seek>(
    r: &mut R,
    total_len: u64,
    kind: PictureKind,
) -> Result<ExtraMetadata, OpenError> {
    match kind {
        PictureKind::Jpg => {
            check_jpeg_eoi(r, total_len)?;
        }
        PictureKind::Png => {
            let (extra, complete) = inspect_png_chunks(r, total_len);
            return complete.then_some(extra).ok_or(OpenError::Broken);
        }
        PictureKind::Bmp => {
            // For uncompressed BI_RGB (0) / BI_BITFIELDS (3) BMPs, verify pixel rows fit in file.
            if total_len < 54 {
                // Core header (26 bytes) still needs at least 1 pixel byte; WIC checks it.
                return Ok(ExtraMetadata::default());
            }
            r.seek(SeekFrom::Start(0)).map_err(|_| OpenError::Broken)?;
            let mut hdr = [0u8; 54];
            r.read_exact(&mut hdr).map_err(|_| OpenError::Broken)?;
            let data_offset = u64::from(u32::from_le_bytes([hdr[10], hdr[11], hdr[12], hdr[13]]));
            let dib_size = u32::from_le_bytes([hdr[14], hdr[15], hdr[16], hdr[17]]);
            if dib_size >= 40 {
                let w = i32::from_le_bytes([hdr[18], hdr[19], hdr[20], hdr[21]]);
                let h = i32::from_le_bytes([hdr[22], hdr[23], hdr[24], hdr[25]]).unsigned_abs();
                let bpp = u16::from_le_bytes([hdr[28], hdr[29]]);
                let compression = u32::from_le_bytes([hdr[30], hdr[31], hdr[32], hdr[33]]);
                if w > 0 && (compression == 0 || compression == 3) && bpp > 0 {
                    let row_bits = u64::from(w as u32) * u64::from(bpp);
                    let row_stride = row_bits.div_ceil(32) * 4;
                    let needed =
                        data_offset.saturating_add(row_stride.saturating_mul(u64::from(h)));
                    if total_len < needed {
                        return Err(OpenError::Broken);
                    }
                }
            }
        }
        PictureKind::Webp => {
            // RIFF declared length was already verified against total_len in inspect_webp.
            return Ok(inspect_webp_extras(r, total_len));
        }
    }
    Ok(ExtraMetadata::default())
}

/// Verifies that a JPEG has an `EOI` (`FF D9`) marker following its first `SOS` (`FF DA`)
/// header. Padding and motion photo trailers after the marker are allowed.
fn check_jpeg_eoi<R: BufRead + Seek>(r: &mut R, total_len: u64) -> Result<(), OpenError> {
    let payload = seek_jpeg_segment(r, |marker| marker == 0xDA)?;
    let pos = r
        .seek(SeekFrom::Current(i64::from(payload)))
        .map_err(|_| OpenError::Broken)?;
    // A marker at the very end is enough, now that we know it follows SOS.
    // For pictures with a trailer, scan as before from the first byte of image data.
    if total_len.saturating_sub(pos) >= 2 {
        let mut end = [0; 2];
        if r.seek(SeekFrom::Start(total_len - 2))
            .and_then(|_| r.read_exact(&mut end))
            .is_ok()
            && end == [0xFF, 0xD9]
        {
            return Ok(());
        }
        r.seek(SeekFrom::Start(pos))
            .map_err(|_| OpenError::Broken)?;
    }
    let mut prev_ff = false;
    loop {
        let buf = r.fill_buf().map_err(|_| OpenError::Broken)?;
        if buf.is_empty() {
            return Err(OpenError::Broken);
        }
        for &b in buf {
            if prev_ff && b == 0xD9 {
                return Ok(());
            }
            prev_ff = b == 0xFF;
        }
        let n = buf.len();
        r.consume(n);
    }
}

fn read_bounded_chunk<R: Read>(r: &mut R, len: u32) -> Option<Vec<u8>> {
    let len = usize::try_from(len)
        .ok()
        .filter(|&n| n > 0 && n <= MAX_METADATA_BYTES)?;
    let mut buf = try_zeroed_vec(len)?;
    r.read_exact(&mut buf).ok()?;
    Some(buf)
}

/// Collect orientation and check IEND in one walk. Only a chunk boundary can
/// end the image, even if the same bytes appear in pixels or a trailer.
fn inspect_png_chunks<R: Read + Seek>(r: &mut R, total_len: u64) -> (ExtraMetadata, bool) {
    let mut extra = ExtraMetadata::default();
    if r.seek(SeekFrom::Start(8)).is_err() {
        return (extra, false);
    }
    let mut pos: u64 = 8;
    let mut hdr = [0u8; 8];
    // A large PNG can have thousands of IDATs before eXIf and IEND. Every chunk takes at
    // least 12 bytes, so the file's length bounds the walk.
    let mut metadata_left = 512_usize;
    while pos + 12 <= total_len {
        if r.read_exact(&mut hdr).is_err() {
            break;
        }
        let len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let tag = [hdr[4], hdr[5], hdr[6], hdr[7]];
        if tag == *b"IEND" {
            let mut crc = [0; 4];
            let complete =
                len == 0 && r.read_exact(&mut crc).is_ok() && crc == [0xAE, 0x42, 0x60, 0x82];
            return (extra, complete);
        }
        let next = pos + 12 + u64::from(len);
        if next > total_len || !tag.iter().all(u8::is_ascii_alphabetic) {
            break;
        }
        if tag == *b"eXIf" && metadata_left > 0 {
            if let Some(buf) = read_bounded_chunk(r, len) {
                extra.exif_orientation = parse_tiff_orientation(&buf);
                metadata_left = 0;
            }
            if r.seek(SeekFrom::Start(next)).is_err() {
                break;
            }
        } else if r.seek_relative(i64::from(len) + 4).is_err() {
            break;
        }
        if tag != *b"IDAT" {
            metadata_left = metadata_left.saturating_sub(1);
        }
        pos = next;
    }
    (extra, false)
}

fn inspect_webp_extras<R: Read + Seek>(r: &mut R, total_len: u64) -> ExtraMetadata {
    let mut extra = ExtraMetadata::default();
    let mut riff_buf = [0u8; 4];
    if r.seek(SeekFrom::Start(4)).is_err() || r.read_exact(&mut riff_buf).is_err() {
        return extra;
    }
    let riff_end = (u64::from(u32::from_le_bytes(riff_buf)) + 8).min(total_len);
    if r.seek(SeekFrom::Start(12)).is_err() {
        return extra;
    }
    let mut pos: u64 = 12;
    let mut hdr = [0u8; 8];
    for _ in 0..512 {
        let hdr_end = pos + 8;
        if hdr_end > riff_end || r.read_exact(&mut hdr).is_err() {
            break;
        }
        let fourcc = [hdr[0], hdr[1], hdr[2], hdr[3]];
        let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let data_end = hdr_end + u64::from(len);
        let next = data_end + u64::from(len & 1);
        if data_end > riff_end {
            break;
        }
        if fourcc == *b"EXIF" && extra.exif_orientation.is_none() {
            extra.exif_orientation =
                read_bounded_chunk(r, len).and_then(|b| parse_tiff_orientation(&b));
        } else if fourcc == *b"ICCP" && extra.icc_profile.is_none() {
            extra.icc_profile = read_bounded_chunk(r, len);
        }
        if next >= riff_end || r.seek(SeekFrom::Start(next)).is_err() {
            break;
        }
        pos = next;
    }
    extra
}

/// Parses TIFF EXIF orientation tag 274 (`0x0112`), accepting both raw TIFF (`II`/`MM`) and
/// the 6-byte `Exif\0\0` prefix.
fn parse_tiff_orientation(data: &[u8]) -> Option<u16> {
    let tiff = data.strip_prefix(b"Exif\0\0").unwrap_or(data);
    let little = match tiff.get(0..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let b: [u8; 2] = tiff.get(off..off.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let b: [u8; 4] = tiff.get(off..off.checked_add(4)?)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    };
    if read_u16(2)? != 42 {
        return None;
    }
    let ifd = usize::try_from(read_u32(4)?).ok()?;
    let entries_start = ifd.checked_add(2)?;
    let max_entries = tiff.len().checked_sub(entries_start)? / 12;
    let count = usize::from(read_u16(ifd)?).min(max_entries).min(512);
    for i in 0..count {
        let entry = entries_start.checked_add(i.checked_mul(12)?)?;
        if read_u16(entry)? == 0x0112 {
            if read_u32(entry.checked_add(4)?)? != 1 {
                return None;
            }
            let val = match read_u16(entry.checked_add(2)?)? {
                3 => read_u16(entry.checked_add(8)?)?,
                4 => u16::try_from(read_u32(entry.checked_add(8)?)?).ok()?,
                _ => return None,
            };
            return (1..=8).contains(&val).then_some(val);
        }
    }
    None
}

fn decode_open_file_with_wic(
    file: &mut File,
    expected: PictureKind,
    extra: &ExtraMetadata,
) -> Result<Bitmap, OpenError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|_| OpenError::Broken)?;
    let _com = Com::init(COINIT_MULTITHREADED).map_err(|_| OpenError::Broken)?;
    let handle = file.as_raw_handle() as usize;
    // SAFETY: COM is initialised on this thread for the duration of this function; `file`
    // remains open and alive until `decoder` and every derived WIC object are dropped before
    // this function returns (per Microsoft's `CreateDecoderFromFileHandle` contract).
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|_| OpenError::Broken)?;
        let decoder = factory
            .CreateDecoderFromFileHandle(handle, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .map_err(|_| OpenError::Broken)?;
        verify_decoder_container(&decoder, expected)?;
        decode_frame(&factory, &decoder, expected, extra, openable_size)
    }
}

fn decode_bytes_with_wic(
    bytes: &[u8],
    expected: PictureKind,
    extra: &ExtraMetadata,
    fits: fn(u32, u32) -> bool,
) -> Result<Bitmap, OpenError> {
    // IWICStream takes a 32-bit length. The binding panics if it cannot narrow it.
    u32::try_from(bytes.len()).map_err(|_| OpenError::Broken)?;
    let _com = Com::init(COINIT_MULTITHREADED).map_err(|_| OpenError::Broken)?;
    // SAFETY: COM is initialised on this thread; `bytes` outlives `stream` and `decoder`.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|_| OpenError::Broken)?;
        let stream = factory.CreateStream().map_err(|_| OpenError::Broken)?;
        stream
            .InitializeFromMemory(bytes)
            .map_err(|_| OpenError::Broken)?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .map_err(|_| OpenError::Broken)?;
        verify_decoder_container(&decoder, expected)?;
        decode_frame(&factory, &decoder, expected, extra, fits)
    }
}

/// A WebP that does not decode is damaged only if this Windows decodes WebP at all. Without
/// the WebP Image Extension, WIC's error is not the same on every Windows.
fn missing_or_broken(
    error: OpenError,
    kind: PictureKind,
    reads_webp: impl FnOnce() -> bool,
) -> OpenError {
    if error == OpenError::Broken && kind == PictureKind::Webp && !reads_webp() {
        OpenError::MissingWebpCodec
    } else {
        error
    }
}

/// One lossless black pixel.
const SAMPLE_WEBP: &[u8] =
    b"RIFF\x1a\x00\x00\x00WEBPVP8L\x0d\x00\x00\x00/\x00\x00\x00\x00(@\x01\x0a\xd0\xff\x02\x00\x00";

fn reads_webp() -> bool {
    let extra = ExtraMetadata::default();
    decode_bytes_with_wic(SAMPLE_WEBP, PictureKind::Webp, &extra, openable_size).is_ok()
}

/// Verifies that WIC's detected container format matches the format found by header checks.
unsafe fn verify_decoder_container(
    decoder: &IWICBitmapDecoder,
    expected: PictureKind,
) -> Result<(), OpenError> {
    // SAFETY: caller holds COM and valid `decoder`.
    let container = unsafe { decoder.GetContainerFormat() }.map_err(|_| OpenError::Broken)?;
    let allowed = match expected {
        PictureKind::Png => container == GUID_ContainerFormatPng,
        PictureKind::Jpg => container == GUID_ContainerFormatJpeg,
        PictureKind::Bmp => container == GUID_ContainerFormatBmp,
        PictureKind::Webp => container == GUID_ContainerFormatWebp,
    };
    if !allowed {
        return Err(OpenError::Broken);
    }
    Ok(())
}

/// Decodes frame 0 of `decoder`: validates size before pixel allocation, applies embedded
/// ICC colour profile -> sRGB conversion, converts to premultiplied BGRA, then orients it.
unsafe fn decode_frame(
    factory: &IWICImagingFactory,
    decoder: &IWICBitmapDecoder,
    kind: PictureKind,
    extra: &ExtraMetadata,
    fits: fn(u32, u32) -> bool,
) -> Result<Bitmap, OpenError> {
    // SAFETY: caller holds COM and valid `factory` and `decoder`.
    unsafe {
        let frame = decoder.GetFrame(0).map_err(|_| OpenError::Broken)?;
        let (mut w, mut h) = (0u32, 0u32);
        frame
            .GetSize(&mut w, &mut h)
            .map_err(|_| OpenError::Broken)?;
        check_size((w, h), fits)?;

        let mut source: IWICBitmapSource = frame.cast().map_err(|_| OpenError::Broken)?;

        // 1. Embedded ICC colour profile -> sRGB (straight 32bppBGRA before premultiplying).
        if let Some(transformed) =
            apply_color_profile(factory, &frame, &source, extra.icc_profile.as_deref())
        {
            source = transformed;
        }

        // Cache at most four bytes per pixel, even for a 16-bit source.
        source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &source)
            .map_err(|e| map_wic_error(e, w, h))?;

        // 2. EXIF orientation (phone photos, PNG eXIf, WebP EXIF).
        let transform = read_exif_transform(&frame)
            .or_else(|| extra.exif_orientation.map(exif_orientation_to_wic));
        if let Some(transform) = transform
            && transform != WICBitmapTransformRotate0
        {
            // These two orientations need no extra full-size WIC cache.
            // Decode once, forwards, then reverse whole pixels or swap rows.
            // A failed read still has the usual WIC rotator below.
            if (transform == WICBitmapTransformRotate180
                || transform == WICBitmapTransformFlipVertical)
                && let Ok(mut bitmap) = read_pixels(&source, fits, None)
            {
                let pixels = bitmap.bgra.as_chunks_mut::<4>().0;
                if transform == WICBitmapTransformRotate180 {
                    pixels.reverse();
                } else {
                    let width = bitmap.size.w as usize;
                    let half = (bitmap.size.h / 2) as usize * width;
                    let (top, bottom) = pixels.split_at_mut(half);
                    // The middle row of an odd height stays where it is.
                    for (a, b) in top
                        .chunks_exact_mut(width)
                        .zip(bottom.rchunks_exact_mut(width))
                    {
                        a.swap_with_slice(b);
                    }
                }
                return Ok(bitmap);
            }
            // Quarter turns normally cost another full-size WIC cache.
            // Overlap decoding and turning only on large pictures.
            if u64::from(w) * u64::from(h) >= 3840 * 2160
                && fits(h, w)
                && let Some(bitmap) = read_sideways(&source, w, h, transform)
            {
                return Ok(bitmap);
            }
            // Asking a lazy decoder for columns or rows in reverse can restart it
            // for every row. Upright pictures and horizontal flips read forwards.
            if transform != WICBitmapTransformFlipHorizontal {
                source = factory
                    .CreateBitmapFromSource(&source, WICBitmapCacheOnLoad)
                    .map_err(|e| map_wic_error(e, w, h))?
                    .into();
            }
            let rotator = factory
                .CreateBitmapFlipRotator()
                .map_err(|e| map_wic_error(e, w, h))?;
            rotator
                .Initialize(&source, transform)
                .map_err(|e| map_wic_error(e, w, h))?;
            source = rotator.cast().map_err(|_| OpenError::Broken)?;
        }

        let upright = transform.is_none_or(|t| t == WICBitmapTransformRotate0);
        read_pixels(&source, fits, upright.then_some(kind))
    }
}

/// Stride and rows per strip. If a single row exceeds the 4 MiB budget
/// for either buffer, leave the turn to the original WIC path.
fn sideways_strip(w: u32) -> Option<(u32, usize)> {
    let stride = w.checked_mul(4)?;
    let rows = (4_usize * 1024 * 1024)
        .checked_div(stride as usize)?
        .min(64);
    (rows > 0).then_some((stride, rows))
}

/// Read sideways photos in order, while a worker turns the preceding rows.
/// Keep both the decoder and all COM calls on the opening thread. If either
/// side fails, discard the partial picture and use the usual WIC rotator.
fn read_sideways(
    source: &IWICBitmapSource,
    w: u32,
    h: u32,
    transform: WICBitmapTransformOptions,
) -> Option<Bitmap> {
    use std::sync::mpsc::sync_channel;
    use windows::Win32::Graphics::Imaging::WICRect;

    let orientation = (5..=8).find(|n| exif_orientation_to_wic(*n) == transform)?;
    let (stride, rows) = sideways_strip(w)?;
    let len = rows * stride as usize;
    let (free, available) = sync_channel(2);
    let (filled, incoming) = sync_channel::<Vec<u8>>(2);
    for _ in 0..2 {
        free.send(try_zeroed_vec(len)?).ok()?;
    }
    std::thread::scope(|scope| {
        let turn = std::thread::Builder::new()
            .name("snip-turn-picture".into())
            .spawn_scoped(scope, move || {
                let mut out = try_alloc_bitmap(h, w).ok()?;
                let mut y = 0;
                for data in incoming {
                    let n = rows.min(h as usize - y);
                    let strip = &data[..n * stride as usize];
                    turn_rows(&mut out, strip, y, orientation);
                    y += n;
                    free.send(data).ok()?;
                }
                (y == h as usize).then_some(out)
            })
            .ok()?;
        for y in (0..h as usize).step_by(rows) {
            let Ok(mut data) = available.recv() else {
                break;
            };
            let n = rows.min(h as usize - y);
            let area = WICRect {
                X: 0,
                Y: y as i32,
                Width: w as i32,
                Height: n as i32,
            };
            // SAFETY: the source is the converted PBGRA frame on this COM
            // thread. This strip is inside its checked size, with n full rows.
            let read =
                unsafe { source.CopyPixels(&area, stride, &mut data[..n * stride as usize]) };
            if read.is_err() || filled.send(data).is_err() {
                break;
            }
        }
        // At most two buffers can be returned, so the worker can finish
        // even after a failed read. An incomplete result never escapes.
        drop(filled);
        turn.join().ok()?
    })
}

/// Each input row becomes one column. Write eight adjacent pixels at a
/// time so neighbouring input rows and the output stay in cache together.
fn turn_rows(out: &mut Bitmap, strip: &[u8], mut y: usize, orientation: u16) {
    let width = out.size.w as usize;
    let cols = out.size.h as usize;
    let flip_x = matches!(orientation, 6 | 7);
    let flip_y = matches!(orientation, 7 | 8);
    let pixels = out.bgra.as_chunks_mut::<4>().0;
    let mut groups = strip.as_chunks::<4>().0.chunks_exact(8 * cols);
    for block in &mut groups {
        let lines: [&[[u8; 4]]; 8] = std::array::from_fn(|i| &block[i * cols..(i + 1) * cols]);
        let x = if flip_x { width - y - 8 } else { y };
        for (dy, line) in pixels.chunks_exact_mut(width).enumerate() {
            let col = if flip_y { cols - 1 - dy } else { dy };
            let dst = &mut line[x..x + 8];
            for i in 0..8 {
                dst[i] = lines[if flip_x { 7 - i } else { i }][col];
            }
        }
        y += 8;
    }
    for source in groups.remainder().chunks_exact(cols) {
        let x = if flip_x { width - 1 - y } else { y };
        for (dy, line) in pixels.chunks_exact_mut(width).enumerate() {
            line[x] = source[if flip_y { cols - 1 - dy } else { dy }];
        }
        y += 1;
    }
}

/// Read all converted rows in order. The caller holds COM and a
/// valid WIC source with four bytes per pixel.
unsafe fn read_pixels(
    source: &IWICBitmapSource,
    fits: fn(u32, u32) -> bool,
    upright: Option<PictureKind>,
) -> Result<Bitmap, OpenError> {
    // SAFETY: the source is live. Check the dimensions before allocating
    // and supply a whole bitmap with the stride of its premultiplied rows.
    unsafe {
        let (mut out_w, mut out_h) = (0u32, 0u32);
        source
            .GetSize(&mut out_w, &mut out_h)
            .map_err(|_| OpenError::Broken)?;
        check_size((out_w, out_h), fits)?;

        let stride = out_w.checked_mul(4).ok_or(OpenError::Broken)?;
        let bytes = u64::from(stride) * u64::from(out_h);
        let large = match upright {
            Some(PictureKind::Jpg) => bytes >= READ_AHEAD_BYTES,
            Some(PictureKind::Png) => bytes >= 4 * READ_AHEAD_BYTES,
            _ => false,
        };
        if large
            && out_h >= 32
            && let Some(bitmap) = read_ahead(source, out_w, out_h, stride)
        {
            return Ok(bitmap);
        }
        let mut bitmap = try_alloc_bitmap(out_w, out_h)?;
        source
            .CopyPixels(std::ptr::null(), stride, &mut bitmap.bgra)
            .map_err(|e| map_wic_error(e, out_w, out_h))?;
        Ok(bitmap)
    }
}

/// On a tall upright picture, reading these first rows overlaps most of
/// the first writes to the output pages. Small pictures keep a single read.
const READ_AHEAD_BYTES: u64 = 64 * 1024 * 1024;

/// The source is already converted to premultiplied BGRA, with size and
/// stride checked by read_pixels. Only the calling thread uses WIC. On any
/// failure let it try its normal whole-frame read into a fresh buffer.
unsafe fn read_ahead(source: &IWICBitmapSource, w: u32, h: u32, stride: u32) -> Option<Bitmap> {
    use windows::Win32::Graphics::Imaging::WICRect;

    let len = (stride as usize).checked_mul(h as usize)?;
    let mut bgra = Vec::<u8>::new();
    bgra.try_reserve_exact(len).ok()?;
    // Keep the boundary between complete JPEG blocks, including chroma.
    let rows = (h / 16).next_multiple_of(16);
    let at = rows as usize * stride as usize;
    let (front, remaining) = bgra.spare_capacity_mut()[..len].split_at_mut(at);
    let first = zero_pages(front);
    std::thread::scope(|scope| {
        let job = std::thread::Builder::new()
            .name("snip-open-pages".into())
            .spawn_scoped(scope, move || {
                zero_pages(remaining);
            })
            .ok()?;
        let area = WICRect {
            X: 0,
            Y: 0,
            Width: w as i32,
            Height: rows as i32,
        };
        // SAFETY: the initialized prefix covers exactly the first complete
        // rows of the source. Its storage is disjoint from the worker's.
        let result = unsafe { source.CopyPixels(&area, stride, first) };
        job.join().ok()?;
        result.ok()
    })?;
    // SAFETY: zero_pages initialized both disjoint slices covering len
    // bytes and the worker finished. WIC has filled the first rows.
    unsafe { bgra.set_len(len) };
    let area = WICRect {
        X: 0,
        Y: rows as i32,
        Width: w as i32,
        Height: (h - rows) as i32,
    };
    // SAFETY: remaining full rows of the same source, same checked stride.
    unsafe { source.CopyPixels(&area, stride, &mut bgra[at..]) }.ok()?;
    Some(Bitmap {
        size: Size { w, h },
        bgra,
    })
}

/// First touches of a large output picture are expensive on one thread.
/// Finish every page here if a helper fails or leaves any work untaken.
fn zero_pages(pages: &mut [std::mem::MaybeUninit<u8>]) -> &mut [u8] {
    use std::mem::MaybeUninit;
    let chunk = (pages.len() / 12).max(1);
    let count = pages.len().div_ceil(chunk);
    let work = std::sync::Mutex::new(pages.chunks_mut(chunk));
    let done = snip_win::split_background(count, &|_| {
        // Release the lock before touching any pages.
        let part = work
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .next();
        if let Some(part) = part {
            part.fill(MaybeUninit::new(0));
        }
    });
    let all = work
        .into_inner()
        .is_ok_and(|remaining| remaining.len() == 0);
    if !done || !all {
        pages.fill(MaybeUninit::new(0));
    }
    // SAFETY: every disjoint chunk was taken and fully initialized
    // without a panic, or the serial fill covered the entire slice.
    unsafe { pages.assume_init_mut() }
}

/// Keep small pictures and all metadata reads off the helper pool.
const PARALLEL_ZERO_BYTES: usize = 16 * 1024 * 1024;

/// Fallibly allocates a zero-filled `Vec<u8>` of `len` bytes without aborting on OOM.
#[allow(
    clippy::slow_vector_initialization,
    reason = "fallible allocation via try_reserve_exact avoids aborting Core on OOM"
)]
fn try_zeroed_vec(len: usize) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(len).ok()?;
    if len >= PARALLEL_ZERO_BYTES {
        zero_pages(&mut buf.spare_capacity_mut()[..len]);
        // SAFETY: zero_pages initialized exactly len bytes of reserved storage.
        unsafe { buf.set_len(len) };
    } else {
        buf.resize(len, 0);
    }
    Some(buf)
}

/// Allocates a `w x h` BGRA [`Bitmap`] fallibly, returning [`OpenError::TooLarge`] instead
/// of aborting Core when memory is short.
fn try_alloc_bitmap(w: u32, h: u32) -> Result<Bitmap, OpenError> {
    let len = w as usize * h as usize * 4;
    let bgra = try_zeroed_vec(len).ok_or(OpenError::TooLarge {
        width: w,
        height: h,
    })?;
    Ok(Bitmap {
        size: Size { w, h },
        bgra,
    })
}

fn map_wic_error(e: windows::core::Error, width: u32, height: u32) -> OpenError {
    if e.code() == E_OUTOFMEMORY {
        OpenError::TooLarge { width, height }
    } else {
        OpenError::Broken
    }
}

/// Converts `source` from the frame's embedded colour profile (or non-sRGB EXIF colour space)
/// into sRGB `32bppBGRA`. Returns `None` when the image has no embedded profile, is already
/// sRGB, or WIC declines the profile (the caller then decodes without colour transform).
unsafe fn apply_color_profile(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
    source: &IWICBitmapSource,
    fallback_icc: Option<&[u8]>,
) -> Option<IWICBitmapSource> {
    // SAFETY: caller holds COM and valid WIC interfaces.
    unsafe {
        let mut src_ctx: Option<IWICColorContext> = None;
        let mut count = 0u32;
        if frame.GetColorContexts(&mut [], &mut count).is_ok() && count > 0 {
            let mut contexts: Vec<Option<IWICColorContext>> = (0..count)
                .map(|_| factory.CreateColorContext().ok())
                .collect();
            if contexts.iter().all(Option::is_some) {
                let mut actual = 0u32;
                if frame.GetColorContexts(&mut contexts, &mut actual).is_ok() {
                    src_ctx = contexts
                        .into_iter()
                        .take(actual as usize)
                        .flatten()
                        .find(|ctx| match ctx.GetType() {
                            Ok(t) if t == WICColorContextProfile => true,
                            Ok(t) if t == WICColorContextExifColorSpace => {
                                // 1 is sRGB; 2 is Adobe RGB (needs transform).
                                ctx.GetExifColorSpace().is_ok_and(|space| space != 1)
                            }
                            _ => false,
                        });
                }
            }
        }
        if src_ctx.is_none()
            && let Some(icc) = fallback_icc
            && let Ok(ctx) = factory.CreateColorContext()
            && ctx.InitializeFromMemory(icc).is_ok()
        {
            src_ctx = Some(ctx);
        }
        let src_ctx = src_ctx?;

        let dst_ctx = factory.CreateColorContext().ok()?;
        // EXIF colour space 1 = standard sRGB.
        dst_ctx.InitializeFromExifColorSpace(1).ok()?;

        // Convert premultiplied sources to straight 32bppBGRA first so colour transformation
        // operates on straight RGB and preserves alpha cleanly.
        let straight_first = source
            .GetPixelFormat()
            .is_ok_and(|fmt| fmt == GUID_WICPixelFormat32bppPBGRA);
        let initialize = |input: &IWICBitmapSource| {
            let transform = factory.CreateColorTransformer().ok()?;
            let ready = transform
                .Initialize(input, &src_ctx, &dst_ctx, &GUID_WICPixelFormat32bppBGRA)
                .is_ok();
            Some((ready, transform))
        };
        if !straight_first && let (true, transform) = initialize(source)? {
            return transform.cast().ok();
        }
        // Indexed, premultiplied, or unusual pixel formats: convert to straight 32bppBGRA first.
        let straight = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, source).ok()?;
        if let (true, transform) = initialize(&straight)? {
            return transform.cast().ok();
        }
        warn!("open: embedded colour profile could not be applied; using raw pixels");
        None
    }
}

/// Reads EXIF orientation (tag 274) from `frame` and maps it to [`WICBitmapTransformOptions`].
unsafe fn read_exif_transform(frame: &IWICBitmapFrameDecode) -> Option<WICBitmapTransformOptions> {
    // SAFETY: caller holds COM and valid `frame`.
    unsafe {
        let reader = frame.GetMetadataQueryReader().ok()?;
        // JPEG puts EXIF under /app1/ifd; PNG eXIf and WebP expose /ifd or System.Photo.Orientation.
        let queries = [
            w!("/app1/ifd/{ushort=274}"),
            w!("/ifd/{ushort=274}"),
            w!("/exif/{ushort=274}"),
            w!("System.Photo.Orientation"),
        ];
        for query in queries {
            let mut prop = PROPVARIANT::default();
            if reader.GetMetadataByName(query, &mut prop).is_ok() {
                let orientation = propvariant_u16(&prop);
                let _ = PropVariantClear(&mut prop);
                if let Some(code) = orientation {
                    return Some(exif_orientation_to_wic(code));
                }
            }
        }
        None
    }
}

/// Extracts a small unsigned integer from a WIC metadata `PROPVARIANT`.
unsafe fn propvariant_u16(prop: &PROPVARIANT) -> Option<u16> {
    // SAFETY: reads only the union arm matching `vt`.
    unsafe {
        let inner = &prop.Anonymous.Anonymous;
        match inner.vt {
            VT_UI1 => Some(u16::from(inner.Anonymous.bVal)),
            VT_UI2 => Some(inner.Anonymous.uiVal),
            VT_UI4 => u16::try_from(inner.Anonymous.ulVal).ok(),
            VT_I2 => u16::try_from(inner.Anonymous.iVal).ok(),
            VT_I4 => u16::try_from(inner.Anonymous.lVal).ok(),
            _ => None,
        }
    }
}

/// Maps EXIF Orientation values 1..=8 to [`WICBitmapTransformOptions`].
///
/// WIC applies flip before rotation (`IWICBitmapFlipRotator` documentation).
pub(crate) fn exif_orientation_to_wic(orientation: u16) -> WICBitmapTransformOptions {
    match orientation {
        2 => WICBitmapTransformFlipHorizontal,
        3 => WICBitmapTransformRotate180,
        4 => WICBitmapTransformFlipVertical,
        5 => WICBitmapTransformOptions(
            WICBitmapTransformFlipHorizontal.0 | WICBitmapTransformRotate270.0,
        ),
        6 => WICBitmapTransformRotate90,
        7 => WICBitmapTransformOptions(
            WICBitmapTransformFlipHorizontal.0 | WICBitmapTransformRotate90.0,
        ),
        8 => WICBitmapTransformRotate270,
        _ => WICBitmapTransformRotate0,
    }
}

#[cfg(test)]
mod tests;
