//! Reading a picture file (PNG, JPEG, BMP or WebP) into a premultiplied [`Bitmap`] via
//! Windows Imaging Component (WIC).
//!
//! Format and dimensions are checked from the header before decoding or allocating pixel
//! memory, so a file that pretends to be huge is refused at once. Embedded colour profiles
//! are converted to sRGB, EXIF orientation is applied, transparency is kept as premultiplied
//! BGRA, and every COM handle is dropped before returning so the file is never locked after
//! reading.

use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;

use snip_geometry::{Bitmap, Size};
use tracing::warn;
use windows::Win32::Foundation::{
    E_OUTOFMEMORY, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, GENERIC_READ, HANDLE,
    WINCODEC_ERR_COMPONENTNOTFOUND,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatBmp, GUID_ContainerFormatJpeg,
    GUID_ContainerFormatPng, GUID_ContainerFormatWebp, GUID_WICPixelFormat32bppBGRA,
    GUID_WICPixelFormat32bppPBGRA, IWICBitmapDecoder, IWICBitmapFrameDecode, IWICBitmapSource,
    IWICColorContext, IWICImagingFactory, WICBitmapTransformFlipHorizontal,
    WICBitmapTransformFlipVertical, WICBitmapTransformOptions, WICBitmapTransformRotate0,
    WICBitmapTransformRotate90, WICBitmapTransformRotate180, WICBitmapTransformRotate270,
    WICColorContextExifColorSpace, WICColorContextProfile, WICConvertBitmapSource,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_TYPE_DISK, GetFileType, OPEN_EXISTING, SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance};
use windows::Win32::System::Variant::{VT_I2, VT_I4, VT_UI1, VT_UI2, VT_UI4};
use windows::core::{Interface, PCWSTR, w};

use crate::com::Com;
use crate::encode::MAX_DECODED_BYTES;

/// The most bytes a decoded picture may take (1 GiB of BGRA pixels = 268,435,456 pixels),
/// matching [`crate::encode::MAX_DECODED_BYTES`] and the editor's tiled renderer.
pub const MAX_OPEN_BYTES: u64 = MAX_DECODED_BYTES;

/// The most pixels an opened picture may have along either side (16 tiles of 4,096 px in
/// `snip-render`'s tiled bitmap renderer, keeping tall scrolling panoramas openable while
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
    /// Unreadable, damaged, truncated, or mislabelled file.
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
    dimensions: Option<(u32, u32)>,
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
/// `CONIN$`, `CONOUT$`), or paths containing interior NUL bytes. Allows normal local paths,
/// `\\?\<drive>:\...`, and UNC network paths (`\\server\share\...`, `\\?\UNC\...`).
fn is_device_or_reserved_path(path: &Path) -> bool {
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.is_empty() || wide.contains(&0) {
        return true;
    }
    let s = path.to_string_lossy();
    let bytes = s.as_bytes();
    if bytes.len() >= 4
        && (bytes[0] == b'\\' || bytes[0] == b'/')
        && (bytes[1] == b'\\' || bytes[1] == b'/')
        && (bytes[3] == b'\\' || bytes[3] == b'/')
    {
        if bytes[2] == b'.' {
            return true;
        }
        if bytes[2] == b'?' {
            let rest = &s[4..];
            let rb = rest.as_bytes();
            let is_drive = rb.len() >= 3
                && rb[0].is_ascii_alphabetic()
                && rb[1] == b':'
                && (rb[2] == b'\\' || rb[2] == b'/');
            let is_unc = rest.len() >= 4
                && rest[..3].eq_ignore_ascii_case("UNC")
                && (rb[3] == b'\\' || rb[3] == b'/');
            if !is_drive && !is_unc {
                return true;
            }
        }
    }
    if let Some(file_name) = path.file_name().and_then(|n| n.to_str()) {
        let base = file_name
            .split('.')
            .next()
            .unwrap_or(file_name)
            .trim_end_matches(' ');
        if is_dos_device_name(base) {
            return true;
        }
    }
    false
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
    if name.len() == 4 {
        let prefix = &name[..3];
        let last = name.as_bytes()[3];
        if (prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT"))
            && (b'1'..=b'9').contains(&last)
        {
            return true;
        }
    }
    false
}

/// Opens `path` as an existing disk file only, rejecting pipes, consoles and character
/// devices immediately before any read occurs.
fn open_real_file(path: &Path) -> Result<File, OpenError> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.is_empty() || wide.contains(&0) {
        return Err(OpenError::Broken);
    }
    wide.push(0);
    // SAFETY: `wide` is NUL-terminated and outlives `CreateFileW`. `SECURITY_SQOS_PRESENT |
    // SECURITY_ANONYMOUS` prevents impersonation if a reparse point ever targets a pipe.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
            None,
        )
    }
    .map_err(|e| {
        if e.code() == ERROR_FILE_NOT_FOUND.to_hresult()
            || e.code() == ERROR_PATH_NOT_FOUND.to_hresult()
        {
            OpenError::NotFound
        } else {
            OpenError::Broken
        }
    })?;
    // SAFETY: `CreateFileW` succeeded and returned an owned OS file handle.
    let file = unsafe { File::from_raw_handle(handle.0) };
    verify_disk_file(&file)?;
    Ok(file)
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
    let meta = file.metadata().map_err(|_| OpenError::Broken)?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(OpenError::Broken);
    }
    let file_len = meta.len();
    let (kind, extra) = {
        let mut reader = BufReader::new(&mut file);
        let header = inspect_header(&mut reader, file_len)?;
        check_header_size(header.dimensions)?;
        check_stream_completeness(&mut reader, file_len, header.kind)?;
        let extra = inspect_extra_metadata(&mut reader, file_len, header.kind);
        (header.kind, extra)
    };
    // Keep `file` open across WIC decoding so the exact checked handle is decoded, and drop
    // all WIC objects before `file` is dropped on return.
    decode_open_file_with_wic(&mut file, kind, &extra)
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
    check_header_size(header.dimensions)?;
    check_stream_completeness(&mut cursor, len, header.kind)?;
    let extra = inspect_extra_metadata(&mut cursor, len, header.kind);
    decode_bytes_with_wic(bytes, header.kind, &extra)
}

fn check_header_size(dimensions: Option<(u32, u32)>) -> Result<(), OpenError> {
    let Some((w, h)) = dimensions else {
        return Ok(());
    };
    if w == 0 || h == 0 {
        return Err(OpenError::Broken);
    }
    if !openable_size(w, h) {
        return Err(OpenError::TooLarge {
            width: w,
            height: h,
        });
    }
    Ok(())
}

/// Reads the first bytes of `r` to verify it starts with a valid PNG, JPEG, BMP or WebP
/// signature and extracts its stated `(width, height)` when present in the header.
fn inspect_header<R: Read + Seek>(r: &mut R, total_len: u64) -> Result<HeaderInfo, OpenError> {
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
        dimensions: Some((w, h)),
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
        dimensions: Some((w, h)),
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
            Some((w, h))
        }
        b"VP8 " if head.len() >= 30 => {
            // Keyframe start code at chunk payload + 3 (= offset 23).
            if head[23..26] != [0x9D, 0x01, 0x2A] {
                return Err(OpenError::Broken);
            }
            let w = u32::from(u16::from_le_bytes([head[26], head[27]]) & 0x3FFF);
            let h = u32::from(u16::from_le_bytes([head[28], head[29]]) & 0x3FFF);
            Some((w, h))
        }
        b"VP8L" if head.len() >= 25 => {
            if head[20] != 0x2F {
                return Err(OpenError::Broken);
            }
            let bits = u32::from_le_bytes([head[21], head[22], head[23], head[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            Some((w, h))
        }
        _ => return Err(OpenError::Broken),
    };
    Ok(HeaderInfo {
        kind: PictureKind::Webp,
        dimensions,
    })
}

fn inspect_jpeg<R: Read + Seek>(r: &mut R) -> Result<HeaderInfo, OpenError> {
    r.seek(SeekFrom::Start(2)).map_err(|_| OpenError::Broken)?;
    let mut pos: u64 = 2;
    let mut byte = [0u8; 1];
    while pos < MAX_JPEG_HEADER_SCAN {
        // Skip until 0xFF marker prefix.
        loop {
            if r.read(&mut byte).map_err(|_| OpenError::Broken)? == 0 {
                return Err(OpenError::Broken);
            }
            pos += 1;
            if byte[0] == 0xFF {
                break;
            }
            if pos >= MAX_JPEG_HEADER_SCAN {
                return Err(OpenError::Broken);
            }
        }
        // Skip fill 0xFF bytes.
        let marker = loop {
            if r.read(&mut byte).map_err(|_| OpenError::Broken)? == 0 {
                return Err(OpenError::Broken);
            }
            pos += 1;
            if byte[0] != 0xFF {
                break byte[0];
            }
            if pos >= MAX_JPEG_HEADER_SCAN {
                return Err(OpenError::Broken);
            }
        };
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
                dimensions: Some((w, h)),
            });
        }
        r.seek(SeekFrom::Current(payload as i64))
            .map_err(|_| OpenError::Broken)?;
        pos = pos.saturating_add(2 + payload);
    }
    Err(OpenError::Broken)
}

/// Checks basic end-of-stream completeness so WIC's tolerant JPEG/BMP decoders do not
/// silently produce half-grey pictures from truncated files.
fn check_stream_completeness<R: Read + Seek>(
    r: &mut R,
    total_len: u64,
    kind: PictureKind,
) -> Result<(), OpenError> {
    match kind {
        PictureKind::Jpg => {
            verify_jpeg_stream(r)?;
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

/// Canonical JPEG Huffman decode table (ITU-T T.81 Annex F.2.2.3).
#[derive(Clone)]
struct HuffmanTable {
    mincode: [i32; 17],
    maxcode: [i32; 17],
    valptr: [i32; 17],
    symbols: Vec<u8>,
}

impl HuffmanTable {
    fn build(counts: &[u8; 16], symbols: Vec<u8>) -> Result<Self, OpenError> {
        let mut mincode = [0i32; 17];
        let mut maxcode = [-1i32; 17];
        let mut valptr = [0i32; 17];
        let mut code: i32 = 0;
        let mut idx: i32 = 0;
        for len in 1..=16usize {
            let count = i32::from(counts[len - 1]);
            if count > 0 {
                mincode[len] = code;
                valptr[len] = idx;
                maxcode[len] = code + count - 1;
                idx += count;
                code += count;
            }
            code <<= 1;
        }
        if idx as usize != symbols.len() {
            return Err(OpenError::Broken);
        }
        Ok(Self {
            mincode,
            maxcode,
            valptr,
            symbols,
        })
    }

    fn decode<R: Read>(&self, bits: &mut JpegBitReader<'_, R>) -> Result<u8, OpenError> {
        let mut code: i32 = 0;
        for len in 1..=16usize {
            code = (code << 1) | i32::from(bits.read_bit()?);
            if code <= self.maxcode[len] {
                let pos = (self.valptr[len] + (code - self.mincode[len])) as usize;
                return self.symbols.get(pos).copied().ok_or(OpenError::Broken);
            }
        }
        Err(OpenError::Broken)
    }
}

/// Buffered bit reader for JPEG entropy-coded scans that never reads past the final bit of
/// the last MCU, so an immediately following `FF D9` EOI never causes a false error.
struct JpegBitReader<'a, R: Read> {
    inner: &'a mut R,
    buf: [u8; 4096],
    pos: usize,
    cap: usize,
    cur_byte: u8,
    bits_left: u8,
    pending_marker: Option<u8>,
}

impl<'a, R: Read> JpegBitReader<'a, R> {
    fn new(inner: &'a mut R) -> Self {
        Self {
            inner,
            buf: [0u8; 4096],
            pos: 0,
            cap: 0,
            cur_byte: 0,
            bits_left: 0,
            pending_marker: None,
        }
    }

    fn next_raw_byte(&mut self) -> Result<u8, OpenError> {
        if self.pos == self.cap {
            loop {
                match self.inner.read(&mut self.buf) {
                    Ok(0) => return Err(OpenError::Broken),
                    Ok(n) => {
                        self.pos = 0;
                        self.cap = n;
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return Err(OpenError::Broken),
                }
            }
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(b)
    }

    fn read_exact_bytes(&mut self, out: &mut [u8]) -> Result<(), OpenError> {
        for slot in out.iter_mut() {
            *slot = self.next_raw_byte()?;
        }
        Ok(())
    }

    fn skip_bytes(&mut self, mut n: usize) -> Result<(), OpenError> {
        while n > 0 {
            let avail = self.cap - self.pos;
            if avail > 0 {
                let take = avail.min(n);
                self.pos += take;
                n -= take;
            } else {
                let _ = self.next_raw_byte()?;
                n -= 1;
            }
        }
        Ok(())
    }

    fn read_bit(&mut self) -> Result<u8, OpenError> {
        if self.bits_left == 0 {
            if self.pending_marker.is_some() {
                return Err(OpenError::Broken);
            }
            let b = self.next_raw_byte()?;
            if b == 0xFF {
                let mut next = self.next_raw_byte()?;
                if next != 0x00 {
                    while next == 0xFF {
                        next = self.next_raw_byte()?;
                    }
                    self.pending_marker = Some(next);
                    return Err(OpenError::Broken);
                }
            }
            self.cur_byte = b;
            self.bits_left = 8;
        }
        self.bits_left -= 1;
        Ok((self.cur_byte >> self.bits_left) & 1)
    }

    fn skip_bits(&mut self, mut n: u8) -> Result<(), OpenError> {
        while n > 0 {
            if self.bits_left >= n {
                self.bits_left -= n;
                return Ok(());
            }
            if self.bits_left > 0 {
                n -= self.bits_left;
                self.bits_left = 0;
            }
            let _ = self.read_bit()?;
            n -= 1;
        }
        Ok(())
    }

    fn consume_restart_marker(&mut self) -> Result<(), OpenError> {
        self.bits_left = 0;
        let marker = if let Some(m) = self.pending_marker.take() {
            m
        } else {
            let b = self.next_raw_byte()?;
            if b != 0xFF {
                return Err(OpenError::Broken);
            }
            let mut m = self.next_raw_byte()?;
            while m == 0xFF {
                m = self.next_raw_byte()?;
            }
            m
        };
        if (0xD0..=0xD7).contains(&marker) {
            Ok(())
        } else {
            Err(OpenError::Broken)
        }
    }

    fn next_marker_after_scan(&mut self) -> Result<u8, OpenError> {
        self.bits_left = 0;
        if let Some(m) = self.pending_marker.take()
            && m != 0x00
            && !(0xD0..=0xD7).contains(&m)
        {
            return Ok(m);
        }
        loop {
            let b = self.next_raw_byte()?;
            if b != 0xFF {
                continue;
            }
            let mut m = self.next_raw_byte()?;
            while m == 0xFF {
                m = self.next_raw_byte()?;
            }
            if m == 0x00 || (0xD0..=0xD7).contains(&m) {
                continue;
            }
            return Ok(m);
        }
    }

    fn next_marker_outside_scan(&mut self) -> Result<u8, OpenError> {
        loop {
            let b = self.next_raw_byte()?;
            if b != 0xFF {
                continue;
            }
            let mut m = self.next_raw_byte()?;
            while m == 0xFF {
                m = self.next_raw_byte()?;
            }
            if m == 0x00 || m == 0x01 || (0xD0..=0xD8).contains(&m) {
                continue;
            }
            return Ok(m);
        }
    }
}

struct BaselineFrame {
    w: u32,
    h: u32,
    max_h: u32,
    max_v: u32,
    components: Vec<(u8, u32, u32)>,
}

/// Verifies that a JPEG stream has a complete scan and reaches `EOI` (`FF D9`), including
/// checking that baseline sequential (`SOF0`) scans contain all expected MCUs so a file cut
/// off in the middle is always refused as [`OpenError::Broken`] even if `FF D9` was appended,
/// while valid JPEGs with trailing padding after `FF D9` still open cleanly.
fn verify_jpeg_stream<R: Read + Seek>(r: &mut R) -> Result<(), OpenError> {
    r.seek(SeekFrom::Start(2)).map_err(|_| OpenError::Broken)?;
    let mut reader = JpegBitReader::new(r);
    let mut dc_tables: [Option<HuffmanTable>; 4] = [None, None, None, None];
    let mut ac_tables: [Option<HuffmanTable>; 4] = [None, None, None, None];
    let mut baseline: Option<BaselineFrame> = None;
    let mut restart_interval: u32 = 0;
    let mut saw_sos = false;

    let mut marker = reader.next_marker_outside_scan()?;
    loop {
        if marker == 0xD9 {
            return if saw_sos {
                Ok(())
            } else {
                Err(OpenError::Broken)
            };
        }
        let mut len_buf = [0u8; 2];
        reader.read_exact_bytes(&mut len_buf)?;
        let seg_len = u16::from_be_bytes(len_buf) as usize;
        if seg_len < 2 {
            return Err(OpenError::Broken);
        }
        let payload = seg_len - 2;
        match marker {
            0xC0 => {
                let mut buf = vec![0u8; payload];
                reader.read_exact_bytes(&mut buf)?;
                if buf.len() < 6 || buf[0] != 8 {
                    return Err(OpenError::Broken);
                }
                let h = u32::from(u16::from_be_bytes([buf[1], buf[2]]));
                let w = u32::from(u16::from_be_bytes([buf[3], buf[4]]));
                let nf = buf[5] as usize;
                if nf == 0 || buf.len() < 6 + nf * 3 {
                    return Err(OpenError::Broken);
                }
                let mut components = Vec::with_capacity(nf);
                let mut max_h = 0u32;
                let mut max_v = 0u32;
                for i in 0..nf {
                    let id = buf[6 + i * 3];
                    let samp = buf[7 + i * 3];
                    let hs = u32::from(samp >> 4);
                    let vs = u32::from(samp & 0x0F);
                    if hs == 0 || vs == 0 {
                        return Err(OpenError::Broken);
                    }
                    max_h = max_h.max(hs);
                    max_v = max_v.max(vs);
                    components.push((id, hs, vs));
                }
                baseline = Some(BaselineFrame {
                    w,
                    h,
                    max_h,
                    max_v,
                    components,
                });
                marker = reader.next_marker_outside_scan()?;
            }
            0xC1..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                baseline = None;
                reader.skip_bytes(payload)?;
                marker = reader.next_marker_outside_scan()?;
            }
            0xC4 => {
                let mut buf = vec![0u8; payload];
                reader.read_exact_bytes(&mut buf)?;
                let mut off = 0usize;
                while off < buf.len() {
                    if off + 17 > buf.len() {
                        return Err(OpenError::Broken);
                    }
                    let tc_th = buf[off];
                    let class = tc_th >> 4;
                    let id = (tc_th & 0x0F) as usize;
                    if class > 1 || id >= 4 {
                        return Err(OpenError::Broken);
                    }
                    let mut counts = [0u8; 16];
                    counts.copy_from_slice(&buf[off + 1..off + 17]);
                    let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
                    if off + 17 + total > buf.len() {
                        return Err(OpenError::Broken);
                    }
                    let symbols = buf[off + 17..off + 17 + total].to_vec();
                    let table = HuffmanTable::build(&counts, symbols)?;
                    if class == 0 {
                        dc_tables[id] = Some(table);
                    } else {
                        ac_tables[id] = Some(table);
                    }
                    off += 17 + total;
                }
                marker = reader.next_marker_outside_scan()?;
            }
            0xDD => {
                if payload != 2 {
                    return Err(OpenError::Broken);
                }
                let mut dri = [0u8; 2];
                reader.read_exact_bytes(&mut dri)?;
                restart_interval = u32::from(u16::from_be_bytes(dri));
                marker = reader.next_marker_outside_scan()?;
            }
            0xDA => {
                let mut buf = vec![0u8; payload];
                reader.read_exact_bytes(&mut buf)?;
                if buf.is_empty() {
                    return Err(OpenError::Broken);
                }
                let ns = buf[0] as usize;
                if ns == 0 || buf.len() != 1 + ns * 2 + 3 {
                    return Err(OpenError::Broken);
                }
                saw_sos = true;
                if let Some(frame) = &baseline {
                    verify_baseline_sos(
                        &mut reader,
                        frame,
                        &buf[1..1 + ns * 2],
                        &dc_tables,
                        &ac_tables,
                        restart_interval,
                    )?;
                }
                marker = reader.next_marker_after_scan()?;
            }
            _ => {
                reader.skip_bytes(payload)?;
                marker = reader.next_marker_outside_scan()?;
            }
        }
    }
}

fn verify_baseline_sos<R: Read>(
    reader: &mut JpegBitReader<'_, R>,
    frame: &BaselineFrame,
    spec: &[u8],
    dc_tables: &[Option<HuffmanTable>; 4],
    ac_tables: &[Option<HuffmanTable>; 4],
    restart_interval: u32,
) -> Result<(), OpenError> {
    let ns = spec.len() / 2;
    let mut mcu_blocks: Vec<(&HuffmanTable, &HuffmanTable)> = Vec::new();
    let expected_mcus: u64 = if ns == 1 {
        let comp_id = spec[0];
        let td = (spec[1] >> 4) as usize;
        let ta = (spec[1] & 0x0F) as usize;
        let Some(&(_, hs, vs)) = frame.components.iter().find(|&&(id, _, _)| id == comp_id) else {
            return Err(OpenError::Broken);
        };
        let (Some(dc), Some(ac)) = (
            dc_tables.get(td).and_then(Option::as_ref),
            ac_tables.get(ta).and_then(Option::as_ref),
        ) else {
            // Abbreviated JPEG without DHT: let WIC decode.
            return Ok(());
        };
        mcu_blocks.push((dc, ac));
        let comp_w = u64::from(frame.w) * u64::from(hs);
        let comp_h = u64::from(frame.h) * u64::from(vs);
        let cw = comp_w.div_ceil(u64::from(frame.max_h));
        let ch = comp_h.div_ceil(u64::from(frame.max_v));
        cw.div_ceil(8) * ch.div_ceil(8)
    } else {
        for i in 0..ns {
            let comp_id = spec[i * 2];
            let td = (spec[i * 2 + 1] >> 4) as usize;
            let ta = (spec[i * 2 + 1] & 0x0F) as usize;
            let Some(&(_, hs, vs)) = frame.components.iter().find(|&&(id, _, _)| id == comp_id)
            else {
                return Err(OpenError::Broken);
            };
            let (Some(dc), Some(ac)) = (
                dc_tables.get(td).and_then(Option::as_ref),
                ac_tables.get(ta).and_then(Option::as_ref),
            ) else {
                return Ok(());
            };
            let blocks = (hs * vs) as usize;
            if mcu_blocks.len().saturating_add(blocks) > 10 {
                return Err(OpenError::Broken);
            }
            for _ in 0..blocks {
                mcu_blocks.push((dc, ac));
            }
        }
        let mcu_w = u64::from(frame.max_h) * 8;
        let mcu_h = u64::from(frame.max_v) * 8;
        u64::from(frame.w).div_ceil(mcu_w) * u64::from(frame.h).div_ceil(mcu_h)
    };

    for mcu in 0..expected_mcus {
        for &(dc, ac) in &mcu_blocks {
            let dc_cat = dc.decode(reader)?;
            if dc_cat > 15 {
                return Err(OpenError::Broken);
            }
            reader.skip_bits(dc_cat)?;
            let mut k = 1usize;
            while k < 64 {
                let rs = ac.decode(reader)?;
                if rs == 0x00 {
                    break;
                }
                if rs == 0xF0 {
                    k += 16;
                    if k > 64 {
                        return Err(OpenError::Broken);
                    }
                    continue;
                }
                let run = usize::from(rs >> 4);
                let size = rs & 0x0F;
                k += run + 1;
                if k > 64 {
                    return Err(OpenError::Broken);
                }
                reader.skip_bits(size)?;
            }
        }
        if restart_interval > 0
            && (mcu + 1).is_multiple_of(u64::from(restart_interval))
            && mcu + 1 < expected_mcus
        {
            reader.consume_restart_marker()?;
        }
    }
    Ok(())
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

fn inspect_png_extras<R: Read + Seek>(r: &mut R, total_len: u64) -> ExtraMetadata {
    let mut extra = ExtraMetadata::default();
    if r.seek(SeekFrom::Start(8)).is_err() {
        return extra;
    }
    let mut pos: u64 = 8;
    let mut hdr = [0u8; 8];
    for _ in 0..512 {
        if pos.saturating_add(12) > total_len || r.read_exact(&mut hdr).is_err() {
            break;
        }
        let len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let tag = [hdr[4], hdr[5], hdr[6], hdr[7]];
        if tag == *b"IEND" {
            break;
        }
        let next = pos
            .saturating_add(8)
            .saturating_add(u64::from(len))
            .saturating_add(4);
        if next > total_len {
            break;
        }
        if tag == *b"eXIf"
            && (len as usize) <= MAX_METADATA_BYTES
            && let Some(mut buf) = try_zeroed_vec(len as usize)
            && r.read_exact(&mut buf).is_ok()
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
    if r.seek(SeekFrom::Start(4)).is_err() {
        return extra;
    }
    let mut riff_buf = [0u8; 4];
    if r.read_exact(&mut riff_buf).is_err() {
        return extra;
    }
    let riff_end = u64::from(u32::from_le_bytes(riff_buf))
        .saturating_add(8)
        .min(total_len);
    if r.seek(SeekFrom::Start(12)).is_err() {
        return extra;
    }
    let mut pos: u64 = 12;
    let mut hdr = [0u8; 8];
    for _ in 0..512 {
        if pos.saturating_add(8) > riff_end || r.read_exact(&mut hdr).is_err() {
            break;
        }
        let fourcc = [hdr[0], hdr[1], hdr[2], hdr[3]];
        let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let padded = u64::from(len).saturating_add(u64::from(len & 1));
        let data_end = pos.saturating_add(8).saturating_add(u64::from(len));
        let next = pos.saturating_add(8).saturating_add(padded);
        if data_end > riff_end {
            break;
        }
        if fourcc == *b"EXIF"
            && extra.exif_orientation.is_none()
            && (len as usize) <= MAX_METADATA_BYTES
        {
            if let Some(mut buf) = try_zeroed_vec(len as usize)
                && r.read_exact(&mut buf).is_ok()
            {
                extra.exif_orientation = parse_tiff_orientation(&buf);
            }
        } else if fourcc == *b"ICCP"
            && extra.icc_profile.is_none()
            && (len as usize) <= MAX_METADATA_BYTES
            && let Some(mut buf) = try_zeroed_vec(len as usize)
            && r.read_exact(&mut buf).is_ok()
        {
            extra.icc_profile = Some(buf);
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
    if tiff.len() < 8 {
        return None;
    }
    let little = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let slice = tiff.get(off..off + 2)?;
        let bytes = [slice[0], slice[1]];
        Some(if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let slice = tiff.get(off..off + 4)?;
        let bytes = [slice[0], slice[1], slice[2], slice[3]];
        Some(if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    };
    if read_u16(2)? != 42 {
        return None;
    }
    let ifd = read_u32(4)? as usize;
    let count = usize::from(read_u16(ifd)?).min(512);
    for i in 0..count {
        let entry = ifd.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
        if read_u16(entry)? == 0x0112 {
            let ty = read_u16(entry + 2)?;
            let cnt = read_u32(entry + 4)?;
            if cnt != 1 {
                return None;
            }
            let val = match ty {
                3 => read_u16(entry + 8)?,
                4 => u16::try_from(read_u32(entry + 8)?).ok()?,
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
            .map_err(|e| map_decoder_error(e, expected))?;
        verify_decoder_container(&decoder, expected)?;
        decode_frame(&factory, &decoder, extra)
    }
}

fn decode_bytes_with_wic(
    bytes: &[u8],
    expected: PictureKind,
    extra: &ExtraMetadata,
) -> Result<Bitmap, OpenError> {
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
            .map_err(|e| map_decoder_error(e, expected))?;
        verify_decoder_container(&decoder, expected)?;
        decode_frame(&factory, &decoder, extra)
    }
}

fn map_decoder_error(e: windows::core::Error, expected: PictureKind) -> OpenError {
    if expected == PictureKind::Webp && e.code() == WINCODEC_ERR_COMPONENTNOTFOUND {
        OpenError::MissingWebpCodec
    } else {
        OpenError::Broken
    }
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
/// ICC colour profile -> sRGB conversion, applies EXIF orientation, and converts to
/// premultiplied 32bpp BGRA.
unsafe fn decode_frame(
    factory: &IWICImagingFactory,
    decoder: &IWICBitmapDecoder,
    extra: &ExtraMetadata,
) -> Result<Bitmap, OpenError> {
    // SAFETY: caller holds COM and valid `factory` and `decoder`.
    unsafe {
        let frame = decoder.GetFrame(0).map_err(|_| OpenError::Broken)?;
        let (mut w, mut h) = (0u32, 0u32);
        frame
            .GetSize(&mut w, &mut h)
            .map_err(|_| OpenError::Broken)?;
        check_header_size(Some((w, h)))?;

        let mut source: IWICBitmapSource = frame.cast().map_err(|_| OpenError::Broken)?;

        // 1. Embedded ICC colour profile -> sRGB (straight 32bppBGRA before premultiplying).
        if let Some(transformed) =
            apply_color_profile(factory, &frame, &source, extra.icc_profile.as_deref())
        {
            source = transformed;
        }

        // 2. EXIF orientation (phone photos, PNG eXIf, WebP EXIF).
        let transform = read_exif_transform(&frame)
            .or_else(|| extra.exif_orientation.map(exif_orientation_to_wic));
        if let Some(transform) = transform
            && transform != WICBitmapTransformRotate0
        {
            let rotator = factory
                .CreateBitmapFlipRotator()
                .map_err(|e| map_wic_error(e, w, h))?;
            rotator
                .Initialize(&source, transform)
                .map_err(|e| map_wic_error(e, w, h))?;
            source = rotator.cast().map_err(|_| OpenError::Broken)?;
        }

        // 3. Convert to premultiplied BGRA (keeping transparency, handling grey and 16-bit).
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &source)
            .map_err(|e| map_wic_error(e, w, h))?;

        let (mut out_w, mut out_h) = (0u32, 0u32);
        source
            .GetSize(&mut out_w, &mut out_h)
            .map_err(|_| OpenError::Broken)?;
        check_header_size(Some((out_w, out_h)))?;

        let stride = out_w.checked_mul(4).ok_or(OpenError::Broken)?;
        let mut bitmap = try_alloc_bitmap(out_w, out_h)?;
        source
            .CopyPixels(std::ptr::null(), stride, &mut bitmap.bgra)
            .map_err(|e| map_wic_error(e, out_w, out_h))?;
        Ok(bitmap)
    }
}

/// Fallibly allocates a zero-filled `Vec<u8>` of `len` bytes without aborting on OOM.
#[allow(
    clippy::slow_vector_initialization,
    reason = "fallible allocation via try_reserve_exact avoids aborting Core on OOM"
)]
fn try_zeroed_vec(len: usize) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(len).ok()?;
    buf.resize(len, 0);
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
        let dir =
            std::env::temp_dir().join(format!("snip-output-open-{}-{tag}", std::process::id()));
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
        // VP8L bitstream writer (LSB-first).
        struct Bits {
            out: Vec<u8>,
            cur: u64,
            nbits: u32,
        }
        impl Bits {
            fn new() -> Self {
                Self {
                    out: Vec::new(),
                    cur: 0,
                    nbits: 0,
                }
            }
            fn push(&mut self, val: u64, n: u32) {
                self.cur |= (val & ((1u64 << n) - 1)) << self.nbits;
                self.nbits += n;
                while self.nbits >= 8 {
                    self.out.push((self.cur & 0xFF) as u8);
                    self.cur >>= 8;
                    self.nbits -= 8;
                }
            }
            fn finish(mut self) -> Vec<u8> {
                if self.nbits > 0 {
                    self.out.push((self.cur & 0xFF) as u8);
                }
                self.out
            }
        }
        let mut bs = Bits::new();
        // 14-bit (width-1)=0, 14-bit (height-1)=0, 1-bit alpha_is_used=1, 3-bit version=0.
        bs.push(0, 14);
        bs.push(0, 14);
        bs.push(1, 1);
        bs.push(0, 3);
        // No transforms (1 bit = 0).
        bs.push(0, 1);
        // No color cache (1 bit = 0).
        bs.push(0, 1);
        // No meta-prefix codes (1 bit = 0).
        bs.push(0, 1);
        // 5 prefix code groups: Green, Red, Blue, Alpha, Distance.
        // Each is a 1-symbol simple code: is_simple=1, num_symbols_minus_1=0, is_first_8bits=1, symbol(8).
        for sym in [u64::from(g), u64::from(r), u64::from(b), u64::from(a), 0] {
            bs.push(1, 1); // simple code
            bs.push(0, 1); // 1 symbol
            bs.push(1, 1); // 8-bit symbol
            bs.push(sym, 8);
        }
        // Image data: 0 bits needed because every Huffman tree has 1 symbol (0-bit code)!
        let mut payload = Vec::new();
        payload.push(0x2F);
        payload.extend_from_slice(&bs.finish());
        let chunk_len = payload.len() as u32;
        let pad = payload.len() % 2;
        let riff_len = 4 + 8 + chunk_len + pad as u32;
        let mut webp = Vec::new();
        webp.extend_from_slice(b"RIFF");
        webp.extend_from_slice(&riff_len.to_le_bytes());
        webp.extend_from_slice(b"WEBP");
        webp.extend_from_slice(b"VP8L");
        webp.extend_from_slice(&chunk_len.to_le_bytes());
        webp.extend_from_slice(&payload);
        if pad == 1 {
            webp.push(0);
        }
        webp
    }

    /// Inserts an EXIF APP1 segment with Orientation = `orientation` right after JPEG SOI.
    fn with_exif_orientation(jpg: &[u8], orientation: u16) -> Vec<u8> {
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        // Little-endian TIFF header + 1 IFD entry (tag 0x0112, SHORT=3, count=1, value=orientation).
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"Exif\0\0");
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes()); // offset to IFD0
        tiff.extend_from_slice(&1u16.to_le_bytes()); // 1 entry
        tiff.extend_from_slice(&0x0112u16.to_le_bytes()); // Orientation
        tiff.extend_from_slice(&3u16.to_le_bytes()); // SHORT
        tiff.extend_from_slice(&1u32.to_le_bytes()); // count
        tiff.extend_from_slice(&orientation.to_le_bytes());
        tiff.extend_from_slice(&0u16.to_le_bytes()); // padding
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0

        let mut out = Vec::with_capacity(jpg.len() + tiff.len() + 4);
        out.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xE1]);
        out.extend_from_slice(&((tiff.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(&tiff);
        out.extend_from_slice(&jpg[2..]);
        out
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

        // 5. Cut-off JPEG with EOI appended mid-scan is consistently refused as Broken, while
        // a valid JPEG with 128 trailing zero bytes opens cleanly.
        let mut big = Bitmap::new(Size { w: 48, h: 32 });
        for (i, px) in big.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = [(i * 3) as u8, (i * 7) as u8, (i * 31) as u8, 255];
        }
        let jpg = encode_jpg(&big, 95);
        let mut cut_with_eoi = jpg[..jpg.len() * 2 / 3].to_vec();
        cut_with_eoi.extend_from_slice(&[0xFF, 0xD9]);
        assert_eq!(
            open_picture_bytes(&cut_with_eoi),
            Err(OpenError::Broken),
            "JPEG cut off mid-scan with EOI appended must be refused as Broken"
        );
        let mut padded = jpg.clone();
        padded.extend_from_slice(&[0u8; 128]);
        assert_eq!(
            open_picture_bytes(&padded).unwrap().size,
            Size { w: 48, h: 32 }
        );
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
