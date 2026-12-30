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

use crate::com::Com;
use crate::encode::{MAX_DECODED_BYTES, pastable};

pub mod wallpaper;

/// The most bytes a decoded picture may take (1 GiB of BGRA pixels = 268,435,456 pixels),
/// matching [`crate::encode::MAX_DECODED_BYTES`] and the editor's tiled renderer.
pub const MAX_OPEN_BYTES: u64 = MAX_DECODED_BYTES;

/// The most pixels an opened picture may have along either side (16 tiles of 4,096 px in
/// `snip-render`'s tiled bitmap renderer, keeping tall panoramas openable while
/// blocking degenerate 1 x 200,000,000 shapes that would allocate tens of thousands of tiles).
pub const MAX_OPEN_SIDE: u32 = 65_536;

/// Maximum header bytes scanned when looking for a JPEG SOF marker so a huge non-image
/// blob after `FF D8` cannot stall header inspection.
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

/// Whether `w` by `h` fits within [`MAX_OPEN_BYTES`] and [`MAX_OPEN_SIDE`].
pub fn openable_size(w: u32, h: u32) -> bool {
    if w == 0 || h == 0 || w > MAX_OPEN_SIDE || h > MAX_OPEN_SIDE {
        return false;
    }
    (u64::from(w) * u64::from(h))
        .checked_mul(4)
        .is_some_and(|bytes| bytes <= MAX_OPEN_BYTES)
}

/// Whether `path` has one of the four picture extensions Facet opens (case-insensitive).
pub fn supported_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    ext.eq_ignore_ascii_case("png")
        || ext.eq_ignore_ascii_case("jpg")
        || ext.eq_ignore_ascii_case("jpeg")
        || ext.eq_ignore_ascii_case("bmp")
        || ext.eq_ignore_ascii_case("webp")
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
    std::str::from_utf8(base).is_ok_and(|base| is_dos_device_name(base.trim_end_matches(' ')))
}

fn is_dos_device_name(name: &str) -> bool {
    if name.eq_ignore_ascii_case("CON")
        || name.eq_ignore_ascii_case("PRN")
        || name.eq_ignore_ascii_case("AUX")
        || name.eq_ignore_ascii_case("NUL")
        || name.eq_ignore_ascii_case("CONIN$")
        || name.eq_ignore_ascii_case("CONOUT$")
    {
        return true;
    }
    let Some((port, number)) = name.split_at_checked(3) else {
        return false;
    };
    (port.eq_ignore_ascii_case("COM") || port.eq_ignore_ascii_case("LPT"))
        && (matches!(number.as_bytes(), [b'1'..=b'9']) || matches!(number, "¹" | "²" | "³"))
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
        check_stream_completeness(&mut reader, file_len, header.kind)?;
        let extra = inspect_extra_metadata(&mut reader, file_len, header.kind);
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
    check_stream_completeness(&mut cursor, len, header.kind)?;
    let extra = inspect_extra_metadata(&mut cursor, len, header.kind);
    decode_bytes_with_wic(bytes, header.kind, &extra, openable_size)
        .map_err(|e| missing_or_broken(e, header.kind, reads_webp))
}

/// A pasted PNG that needs turning or mirroring uses the same WIC path as Open.
/// Leave upright pictures to the one-pass PNG decoder, including Facet's own copies.
pub(crate) fn oriented_paste(bytes: &[u8]) -> Result<Option<Bitmap>, OpenError> {
    let extra = inspect_png_extras(&mut Cursor::new(bytes), bytes.len() as u64);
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
    let mut head = [0u8; 32];
    let n = read_up_to(r, &mut head)?;
    if n < 2 {
        return Err(OpenError::Broken);
    }
    if n >= 8 && head[..8] == *b"\x89PNG\r\n\x1a\n" {
        return inspect_png(&head[..n]);
    }
    if head[0] == 0xFF && head[1] == 0xD8 {
        return inspect_jpeg(r);
    }
    if n >= 2 && head[..2] == *b"BM" {
        return inspect_bmp(&head[..n], total_len);
    }
    if n >= 12 && head[..4] == *b"RIFF" && head[8..12] == *b"WEBP" {
        return inspect_webp(&head[..n], total_len);
    }
    Err(OpenError::Broken)
}

fn read_up_to<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<usize, OpenError> {
    let mut total = 0;
    while total < buf.len() {
        match r.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(OpenError::Broken),
        }
    }
    Ok(total)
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
fn next_jpeg_marker<R: BufRead>(r: &mut R, pos: &mut u64, limit: u64) -> Result<u8, OpenError> {
    let mut in_ff = false;
    while *pos < limit {
        let buf = r.fill_buf().map_err(|_| OpenError::Broken)?;
        if buf.is_empty() {
            return Err(OpenError::Broken);
        }
        let max = usize::try_from((limit - *pos).min(buf.len() as u64)).unwrap_or(buf.len());
        for (i, &b) in buf[..max].iter().enumerate() {
            if !in_ff {
                if b == 0xFF {
                    in_ff = true;
                }
            } else if b != 0xFF {
                let consumed = i + 1;
                r.consume(consumed);
                *pos = pos.saturating_add(consumed as u64);
                return Ok(b);
            }
        }
        r.consume(max);
        *pos = pos.saturating_add(max as u64);
    }
    Err(OpenError::Broken)
}

fn inspect_jpeg<R: BufRead + Seek>(r: &mut R) -> Result<HeaderInfo, OpenError> {
    r.seek(SeekFrom::Start(2)).map_err(|_| OpenError::Broken)?;
    let mut pos: u64 = 2;
    while pos < MAX_JPEG_HEADER_SCAN {
        let marker = next_jpeg_marker(r, &mut pos, MAX_JPEG_HEADER_SCAN)?;
        if marker == 0x00 || (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
            continue;
        }
        // EOI or SOS before any SOF -> broken or no frame header.
        if marker == 0xD9 || marker == 0xDA {
            return Err(OpenError::Broken);
        }
        let mut len_buf = [0u8; 2];
        r.read_exact(&mut len_buf).map_err(|_| OpenError::Broken)?;
        let seg_len = u16::from_be_bytes(len_buf);
        if seg_len < 2 {
            return Err(OpenError::Broken);
        }
        let payload = u64::from(seg_len - 2);
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof {
            if payload < 5 {
                return Err(OpenError::Broken);
            }
            let mut sof = [0u8; 5];
            r.read_exact(&mut sof).map_err(|_| OpenError::Broken)?;
            let h = u32::from(u16::from_be_bytes([sof[1], sof[2]]));
            let w = u32::from(u16::from_be_bytes([sof[3], sof[4]]));
            return Ok(HeaderInfo {
                kind: PictureKind::Jpg,
                dimensions: (w, h),
            });
        }
        r.seek_relative(payload as i64)
            .map_err(|_| OpenError::Broken)?;
        pos = pos.saturating_add(2 + payload);
    }
    Err(OpenError::Broken)
}

/// Checks basic end-of-stream completeness so WIC's tolerant JPEG/BMP decoders do not
/// silently produce half-grey pictures from truncated files.
fn check_stream_completeness<R: BufRead + Seek>(
    r: &mut R,
    total_len: u64,
    kind: PictureKind,
) -> Result<(), OpenError> {
    match kind {
        PictureKind::Jpg => {
            check_jpeg_eoi(r, total_len)?;
        }
        PictureKind::Png => {
            // A complete PNG ends with the exact 12-byte IEND chunk (length 0, "IEND", CRC).
            const IEND_CHUNK: [u8; 12] =
                [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82];
            let tail_len = total_len.min(32) as usize;
            r.seek(SeekFrom::Start(total_len - tail_len as u64))
                .map_err(|_| OpenError::Broken)?;
            let mut tail = [0u8; 32];
            r.read_exact(&mut tail[..tail_len])
                .map_err(|_| OpenError::Broken)?;
            if !tail[..tail_len].windows(12).any(|w| w == IEND_CHUNK) {
                return Err(OpenError::Broken);
            }
        }
        PictureKind::Bmp => {
            // For uncompressed BI_RGB (0) / BI_BITFIELDS (3) BMPs, verify pixel rows fit in file.
            if total_len < 54 {
                // Core header (26 bytes) still needs at least 1 pixel byte; WIC checks it.
                return Ok(());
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
        }
    }
    Ok(())
}

/// Verifies that a JPEG has an `EOI` (`FF D9`) marker following its first `SOS` (`FF DA`)
/// header. Padding and motion photo trailers after the marker are allowed.
fn check_jpeg_eoi<R: BufRead + Seek>(r: &mut R, total_len: u64) -> Result<(), OpenError> {
    r.seek(SeekFrom::Start(2)).map_err(|_| OpenError::Broken)?;
    let mut pos: u64 = 2;
    loop {
        let marker = next_jpeg_marker(r, &mut pos, MAX_JPEG_HEADER_SCAN)?;
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if marker == 0xD9 {
            return Err(OpenError::Broken);
        }
        let mut len_buf = [0u8; 2];
        r.read_exact(&mut len_buf).map_err(|_| OpenError::Broken)?;
        let seg_len = u16::from_be_bytes(len_buf);
        if seg_len < 2 {
            return Err(OpenError::Broken);
        }
        let payload = u64::from(seg_len - 2);
        r.seek_relative(payload as i64)
            .map_err(|_| OpenError::Broken)?;
        pos = pos.saturating_add(2 + payload);
        if marker == 0xDA {
            break;
        }
    }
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

/// Extracts EXIF orientation and ICC profile chunks from PNG and WebP containers so we still
/// honour them when Windows' WIC codecs ignore those chunks.
fn inspect_extra_metadata<R: Read + Seek>(
    r: &mut R,
    total_len: u64,
    kind: PictureKind,
) -> ExtraMetadata {
    match kind {
        PictureKind::Png => inspect_png_extras(r, total_len),
        PictureKind::Webp => inspect_webp_extras(r, total_len),
        PictureKind::Jpg | PictureKind::Bmp => ExtraMetadata::default(),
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

fn inspect_png_extras<R: Read + Seek>(r: &mut R, total_len: u64) -> ExtraMetadata {
    let mut extra = ExtraMetadata::default();
    if r.seek(SeekFrom::Start(8)).is_err() {
        return extra;
    }
    let mut pos: u64 = 8;
    let mut hdr = [0u8; 8];
    // A large PNG can have thousands of IDATs before eXIf. Bound even empty IDATs
    // while allowing a full 1 GiB picture split into typical 8 KiB chunks.
    let mut metadata = 0;
    for _ in 0..(MAX_OPEN_BYTES / 8192 + 512) {
        let Some(min_end) = pos.checked_add(12) else {
            break;
        };
        if min_end > total_len || r.read_exact(&mut hdr).is_err() {
            break;
        }
        let len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let tag = [hdr[4], hdr[5], hdr[6], hdr[7]];
        if tag != *b"IDAT" {
            metadata += 1;
        }
        if tag == *b"IEND" || metadata > 512 {
            break;
        }
        let Some(next) = min_end.checked_add(u64::from(len)) else {
            break;
        };
        if next > total_len {
            break;
        }
        if tag == *b"eXIf"
            && let Some(buf) = read_bounded_chunk(r, len)
        {
            extra.exif_orientation = parse_tiff_orientation(&buf);
            break;
        }
        if r.seek(SeekFrom::Start(next)).is_err() {
            break;
        }
        pos = next;
    }
    extra
}

fn inspect_webp_extras<R: Read + Seek>(r: &mut R, total_len: u64) -> ExtraMetadata {
    let mut extra = ExtraMetadata::default();
    let mut riff_buf = [0u8; 4];
    if r.seek(SeekFrom::Start(4)).is_err() || r.read_exact(&mut riff_buf).is_err() {
        return extra;
    }
    let Some(riff_end) = u64::from(u32::from_le_bytes(riff_buf))
        .checked_add(8)
        .map(|n| n.min(total_len))
    else {
        return extra;
    };
    if r.seek(SeekFrom::Start(12)).is_err() {
        return extra;
    }
    let mut pos: u64 = 12;
    let mut hdr = [0u8; 8];
    for _ in 0..512 {
        let Some(hdr_end) = pos.checked_add(8) else {
            break;
        };
        if hdr_end > riff_end || r.read_exact(&mut hdr).is_err() {
            break;
        }
        let fourcc = [hdr[0], hdr[1], hdr[2], hdr[3]];
        let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let Some(data_end) = hdr_end.checked_add(u64::from(len)) else {
            break;
        };
        let Some(next) = data_end.checked_add(u64::from(len & 1)) else {
            break;
        };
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
                #[cfg(test)]
                assert!(
                    source
                        .cast::<windows::Win32::Graphics::Imaging::IWICBitmap>()
                        .is_ok(),
                    "backward and column reads need cached pixels"
                );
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
    let len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or(OpenError::TooLarge {
            width: w,
            height: h,
        })?;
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
            && !icc.is_empty()
            && icc.len() <= u32::MAX as usize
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
        if !straight_first {
            let transform = factory.CreateColorTransformer().ok()?;
            if transform
                .Initialize(source, &src_ctx, &dst_ctx, &GUID_WICPixelFormat32bppBGRA)
                .is_ok()
            {
                return transform.cast().ok();
            }
        }
        // Indexed, premultiplied, or unusual pixel formats: convert to straight 32bppBGRA first.
        let straight = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, source).ok()?;
        let transform = factory.CreateColorTransformer().ok()?;
        if transform
            .Initialize(&straight, &src_ctx, &dst_ctx, &GUID_WICPixelFormat32bppBGRA)
            .is_ok()
        {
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
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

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
                    .CreateDecoderFromStream(
                        &stream,
                        std::ptr::null(),
                        WICDecodeMetadataCacheOnDemand,
                    )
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
    fn initializing_uneven_page_groups_stops_at_each_end() {
        use std::mem::MaybeUninit;
        for len in [0, 1, 11, 12, 13, 4095, 65_543] {
            let mut storage = vec![MaybeUninit::new(42u8); len + 2];
            assert!(zero_pages(&mut storage[1..len + 1]).iter().all(|v| *v == 0));
            // SAFETY: every byte was initialized before the call.
            let all = unsafe { storage.assume_init_ref() };
            assert_eq!((all[0], all[len + 1]), (42, 42));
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
    fn keeps_transparency_grey_and_16_bit_pngs() {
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

        // 2. 8-bit greyscale PNG.
        let mut grey_png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut grey_png, 2, 1);
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[64, 192]).unwrap();
        }
        let got = open_picture_bytes(&grey_png).unwrap();
        assert_eq!(px_at(&got, 0, 0), [64, 64, 64, 255]);
        assert_eq!(px_at(&got, 1, 0), [192, 192, 192, 255]);

        // 3. 16-bit RGBA PNG.
        let mut rgb16_png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut rgb16_png, 2, 1);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Sixteen);
            let mut w = enc.write_header().unwrap();
            let mut data = Vec::new();
            for v in [
                0xFFFFu16, 0x0000, 0x0000, 0xFFFF, // opaque red
                0x0000, 0xFFFF, 0x0000, 0x8000, // half-alpha green
            ] {
                data.extend_from_slice(&v.to_be_bytes());
            }
            w.write_image_data(&data).unwrap();
        }
        let got = open_picture_bytes(&rgb16_png).unwrap();
        assert_eq!(px_at(&got, 0, 0), [0, 0, 255, 255]);
        let p1 = px_at(&got, 1, 0);
        assert!((i16::from(p1[3]) - 128).abs() <= 1, "16-bit alpha {p1:?}");
        assert!((i16::from(p1[1]) - 128).abs() <= 2, "16-bit green {p1:?}");
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(24))]

        #[test]
        fn upside_down_and_flipped_pngs_preserve_every_pixel(
            w in 1u32..97, h in 1u32..103, bias in 0u8..=255
        ) {
            let rgba: Vec<u8> = (0..w * h).flat_map(|i| [
                (i * 37) as u8, bias, (i * 67) as u8, (i * 11) as u8,
            ]).collect();
            let decode = |angle| {
                let mut png = Vec::new();
                {
                    let mut e = png::Encoder::new(&mut png, w, h);
                    e.set_color(png::ColorType::Rgba);
                    let mut enc = e.write_header().unwrap();
                    enc.write_chunk(
                        png::chunk::ChunkType(*b"eXIf"),
                        &tiff_orientation_bytes(angle),
                    ).unwrap();
                    enc.write_image_data(&rgba).unwrap();
                }
                open_picture_bytes(&png).unwrap()
            };
            let original = decode(1);
            for orientation in [3, 4] {
                let turned = decode(orientation);
                proptest::prop_assert_eq!(turned.size, original.size);
                for y in 0..h {
                    for x in 0..w {
                        let col = if orientation == 3 { w - 1 - x } else { x };
                        proptest::prop_assert_eq!(turned.pixel(x, y), original.pixel(col, h - 1 - y));
                    }
                }
            }
        }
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
    fn sideways_strips_stay_bounded_for_very_wide_pasted_pictures() {
        // Paste limits the pixel count but, unlike Open, has no side limit.
        let width = 1024 * 1024;
        assert!(pastable(width + 1, 8));
        assert_eq!(sideways_strip(width), Some((4 * width, 1)));
        assert_eq!(sideways_strip(width + 1), None);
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
                            let i =
                                (((sy * tile + dy) * (gw * tile) + (sx * tile + dx)) * 4) as usize;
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
    fn applies_embedded_icc_profile_to_srgb() {
        // Use Windows' built-in AdobeRGB1998.icc if present; pure Adobe RGB green (0, 255, 0)
        // has a wider gamut than sRGB and shifts measurably when converted to sRGB (or mid-red
        // (180, 40, 40) shifts noticeably brighter/warmer in sRGB because Adobe RGB's red
        // primary and gamma 2.2 differ from sRGB).
        let icc_path = Path::new(r"C:\Windows\System32\spool\drivers\color\AdobeRGB1998.icc");
        let Ok(icc) = std::fs::read(icc_path) else {
            return;
        };
        // Compress ICC payload for PNG iCCP chunk.
        let mut compressed = Vec::new();
        {
            let mut enc =
                flate2::write::ZlibEncoder::new(&mut compressed, flate2::Compression::default());
            enc.write_all(&icc).unwrap();
            enc.finish().unwrap();
        }
        let mut iccp = Vec::new();
        iccp.extend_from_slice(b"AdobeRGB\0");
        iccp.push(0); // deflate compression method
        iccp.extend_from_slice(&compressed);

        let mut plain = Vec::new();
        let mut profiled = Vec::new();
        for (buf, embed) in [(&mut plain, false), (&mut profiled, true)] {
            let mut enc = png::Encoder::new(buf, 2, 2);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            if embed {
                w.write_chunk(png::chunk::ChunkType(*b"iCCP"), &iccp)
                    .unwrap();
            }
            // Saturated green-teal that clearly differs between Adobe RGB and sRGB.
            w.write_image_data(&[40, 180, 100, 40, 180, 100, 40, 180, 100, 40, 180, 100])
                .unwrap();
        }
        let raw_px = px_at(&open_picture_bytes(&plain).unwrap(), 0, 0);
        let cm_px = px_at(&open_picture_bytes(&profiled).unwrap(), 0, 0);
        assert_ne!(
            raw_px, cm_px,
            "embedded Adobe RGB ICC profile must change pixels when converted to sRGB"
        );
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
    fn refuses_mislabelled_and_unsupported_files() {
        let dir = scratch_dir("mislabelled");
        let fake_png = dir.join("fake.png");
        std::fs::write(&fake_png, b"Hello, this is plain text, not a PNG!").unwrap();
        assert_eq!(open_picture(&fake_png), Err(OpenError::Broken));

        let txt = dir.join("notes.txt");
        std::fs::write(&txt, b"notes").unwrap();
        assert_eq!(open_picture(&txt), Err(OpenError::UnsupportedKind));

        // Even a valid PNG named .txt is refused as unsupported kind.
        let disguised = dir.join("disguised.txt");
        std::fs::write(&disguised, encode_png(&asymmetric_3x2())).unwrap();
        assert_eq!(open_picture(&disguised), Err(OpenError::UnsupportedKind));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decodes_from_the_same_open_handle_even_if_path_is_replaced() {
        let dir = scratch_dir("same-handle");
        let target = dir.join("pic.png");
        let replacement = dir.join("other.png");
        let first = asymmetric_3x2();
        let second = Bitmap::new(Size { w: 10, h: 10 });
        std::fs::write(&target, encode_png(&first)).unwrap();
        std::fs::write(&replacement, encode_png(&second)).unwrap();

        let file = File::open(&target).unwrap();
        // Move a different picture into `target`'s path while `file` is open.
        let parked = dir.join("parked.png");
        std::fs::rename(&target, &parked).unwrap();
        std::fs::rename(&replacement, &target).unwrap();

        let decoded = open_picture_handle(file).unwrap();
        assert_eq!(
            decoded, first,
            "WIC must decode the checked open handle, not the replaced path"
        );
        // Handle was released before return: removing the original file succeeds immediately.
        std::fs::remove_file(&parked).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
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
    fn large_pixel_buffers_are_zero_including_the_last_partial_chunk() {
        for len in [
            MAX_METADATA_BYTES,
            PARALLEL_ZERO_BYTES,
            PARALLEL_ZERO_BYTES + 71,
        ] {
            let b = try_zeroed_vec(len).unwrap();
            assert_eq!(b.len(), len);
            assert!(b.iter().all(|v| *v == 0));
        }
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
    fn honours_png_and_webp_exif_orientation_icc_with_alpha_animation_and_cutoff_jpeg() {
        // 1. PNG eXIf orientation (6 and 8 swap 3x2 -> 2x3).
        let src = asymmetric_3x2();
        let mut png_exif6 = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_exif6, 3, 2);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_chunk(png::chunk::ChunkType(*b"eXIf"), &tiff_orientation_bytes(6))
                .unwrap();
            let mut rgba = Vec::with_capacity(24);
            for p in src.bgra.as_chunks::<4>().0 {
                rgba.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
            }
            w.write_image_data(&rgba).unwrap();
        }
        let got_png_rot = open_picture_bytes(&png_exif6).unwrap();
        assert_eq!(got_png_rot.size, Size { w: 2, h: 3 });

        // 2. WebP EXIF orientation (both raw TIFF and Exif\0\0-prefixed) swaps 6x4 -> 4x6.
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

        // 3. Embedded AdobeRGB ICC profile with alpha=128 shifts colour on both PNG and WebP
        // while keeping premultiplied alpha=128.
        let icc_path = Path::new(r"C:\Windows\System32\spool\drivers\color\AdobeRGB1998.icc");
        if let Ok(icc) = std::fs::read(icc_path) {
            let mut compressed = Vec::new();
            {
                let mut enc = flate2::write::ZlibEncoder::new(
                    &mut compressed,
                    flate2::Compression::default(),
                );
                enc.write_all(&icc).unwrap();
                enc.finish().unwrap();
            }
            let mut iccp = b"AdobeRGB\0\0".to_vec();
            iccp.extend_from_slice(&compressed);

            let mut png_plain = Vec::new();
            let mut png_icc = Vec::new();
            for (buf, embed) in [(&mut png_plain, false), (&mut png_icc, true)] {
                let mut enc = png::Encoder::new(buf, 2, 2);
                enc.set_color(png::ColorType::Rgba);
                enc.set_depth(png::BitDepth::Eight);
                let mut w = enc.write_header().unwrap();
                if embed {
                    w.write_chunk(png::chunk::ChunkType(*b"iCCP"), &iccp)
                        .unwrap();
                }
                w.write_image_data(&[200, 100, 50, 128].repeat(4)).unwrap();
            }
            let plain_px = px_at(&open_picture_bytes(&png_plain).unwrap(), 0, 0);
            let icc_px = px_at(&open_picture_bytes(&png_icc).unwrap(), 0, 0);
            assert_eq!(icc_px[3], 128);
            assert_ne!(plain_px, icc_px);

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

        // 4. First frame of animated PNG (frame 0 red, frame 1 green) and animated WebP.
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

        // 5. Cut-off JPEG without EOI is refused; a valid JPEG with trailing padding (e.g.
        // zeros or a motion photo trailer) opens cleanly; a 2 MiB non-image blob after FF D8
        // is refused quickly.
        let mut big = Bitmap::new(Size { w: 48, h: 32 });
        for (i, px) in big.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = [(i * 3) as u8, (i * 7) as u8, (i * 31) as u8, 255];
        }
        let jpg = encode_jpg(&big, 95);
        assert_eq!(
            open_picture_bytes(&jpg[..jpg.len() * 2 / 3]),
            Err(OpenError::Broken),
            "JPEG cut off without EOI must be refused as Broken"
        );
        let mut padded = jpg.clone();
        padded.extend_from_slice(&[0u8; 128]);
        assert_eq!(
            open_picture_bytes(&padded).unwrap().size,
            Size { w: 48, h: 32 }
        );
        let mut blob = vec![0u8; 2 * 1024 * 1024 + 2];
        blob[0] = 0xFF;
        blob[1] = 0xD8;
        let started = std::time::Instant::now();
        assert_eq!(open_picture_bytes(&blob), Err(OpenError::Broken));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(200),
            "2 MiB zero blob after FF D8 took {:?}",
            started.elapsed()
        );

        // Also check the byte limit directly, independent of how fast this PC scans.
        blob.resize(MAX_JPEG_HEADER_SCAN as usize + 65_536, 0);
        let mut cursor = std::io::Cursor::new(blob.as_slice());
        assert_eq!(inspect_jpeg(&mut cursor), Err(OpenError::Broken));
        assert!(cursor.position() <= MAX_JPEG_HEADER_SCAN + 2);
    }

    #[test]
    fn port_names_are_reserved_even_with_a_superscript_digit() {
        for port in ["COM", "lPt"] {
            for digit in ['1', '9', '¹', '²', '³'] {
                for suffix in [".png", ".photo.jpg", " .webp"] {
                    let path = format!(r"C:\Pictures\{port}{digit}{suffix}");
                    assert!(is_device_or_reserved_path(Path::new(&path)), "{path}");
                }
            }
        }
        for name in ["com¹0.jpg", "LPT⁴.png", "com1x.png", "LPT１.png", "a¹.png"] {
            assert!(!is_device_or_reserved_path(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn an_unpaired_surrogate_after_the_dot_cannot_hide_a_device_stem() {
        use std::os::windows::ffi::OsStringExt;
        for (name, device) in [("NUL", true), ("lpt5", true), ("più", false)] {
            let units = format!("{name}.")
                .encode_utf16()
                .chain([0xd800])
                .chain(".png".encode_utf16())
                .collect::<Vec<_>>();
            let path = std::ffi::OsString::from_wide(&units);
            assert_eq!(
                is_device_or_reserved_path(Path::new(&path)),
                device,
                "{name}"
            );
        }
    }

    #[test]
    fn unicode_names_are_not_dos_devices() {
        for name in ["più.png", "a猫.png", "olé.v1.jpg", "🧁.bmp", "àè.webp"] {
            assert!(!is_device_or_reserved_path(Path::new(name)), "{name}");
        }
        assert!(is_device_or_reserved_path(Path::new(r"\\?\più\photo.png")));
        assert!(is_device_or_reserved_path(Path::new("lpt9.png")));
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
    fn pasting_a_png_orients_its_pixels_as_opening_it_does() {
        for orientation in 1..=8 {
            let mut png = Vec::new();
            {
                let mut w = png::Encoder::new(&mut png, 3, 2).write_header().unwrap();
                w.write_chunk(
                    png::chunk::ChunkType(*b"eXIf"),
                    &tiff_orientation_bytes(orientation),
                )
                .unwrap();
                w.write_image_data(&[10, 20, 30, 40, 50, 60]).unwrap();
            }
            let opened = open_picture_bytes(&png).unwrap();
            let pasted = crate::encode::decode_pasted_png(&png).unwrap();
            assert_eq!(pasted, opened, "orientation {orientation}");
        }
    }

    #[test]
    fn trailing_png_orientation_survives_many_image_chunks() {
        let mut png = Vec::new();
        {
            let mut w = png::Encoder::new(&mut png, 2, 1).write_header().unwrap();
            for _ in 0..511 {
                w.write_chunk(png::chunk::ChunkType(*b"IDAT"), &[]).unwrap();
            }
            w.write_image_data(&[0, 255]).unwrap();
            w.write_chunk(png::chunk::ChunkType(*b"eXIf"), &tiff_orientation_bytes(6))
                .unwrap();
        }
        assert_eq!(open_picture_bytes(&png).unwrap().size, Size { w: 1, h: 2 });
    }

    #[test]
    fn missing_file_reports_not_found() {
        let dir = scratch_dir("missing");
        assert_eq!(
            open_picture(&dir.join("gone.png")),
            Err(OpenError::NotFound)
        );
        assert_eq!(
            open_picture(&dir.join("no-such-dir").join("gone.png")),
            Err(OpenError::NotFound)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
