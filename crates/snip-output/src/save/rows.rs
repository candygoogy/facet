//! Encoding the rows of an edited picture without making another whole picture.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use snip_geometry::{Bitmap, Rect, Size};
use snip_settings::ImageFormat;

use super::{JPG_QUALITY, encode_for_file};
use crate::encode::{Halt, is_valid};

/// A rectangular crop of an immutable picture and the final rows of the
/// drawing that changed. All rectangles are in picture coordinates.
pub struct EditedPicture {
    base: Arc<Bitmap>,
    crop: Rect,
    bands: Vec<(Rect, Bitmap)>,
}

impl EditedPicture {
    /// Each band replaces whole rows of the crop. Require disjoint bands in
    /// order, from top to bottom. Never silently omit a malformed edit.
    pub fn new(base: Arc<Bitmap>, crop: Rect, bands: Vec<(Rect, Bitmap)>) -> Option<Self> {
        if !is_valid(&base)
            || crop.is_empty()
            || crop.left < 0
            || crop.top < 0
            || crop.right as u32 > base.size.w
            || crop.bottom as u32 > base.size.h
        {
            return None;
        }
        let mut next = crop.top;
        for (area, pixels) in &bands {
            if area.is_empty()
                || area.left != crop.left
                || area.right != crop.right
                || area.top < next
                || area.bottom > crop.bottom
                || area.size() != pixels.size
                || !is_valid(pixels)
            {
                return None;
            }
            next = area.bottom;
        }
        Some(Self { base, crop, bands })
    }

    /// The complete picture, for a copy requested while this save is in flight.
    pub fn bitmap(&self) -> Option<Bitmap> {
        Some(self.fill_bitmap(self.reserve_bitmap()?))
    }

    /// Reserve storage before handing a copy to a worker. If allocation
    /// fails the caller can still fall back to its normal read-back.
    pub fn prepare_bitmap(self: Arc<Self>) -> Option<impl FnOnce() -> Bitmap + Send + 'static> {
        let bgra = self.reserve_bitmap()?;
        Some(move || self.fill_bitmap(bgra))
    }

    fn reserve_bitmap(&self) -> Option<Vec<u8>> {
        let size = self.size();
        // The crop is inside a validated bitmap, so this product fits.
        let mut bgra = Vec::new();
        bgra.try_reserve_exact(size.w as usize * size.h as usize * 4)
            .ok()?;
        Some(bgra)
    }

    fn fill_bitmap(&self, mut bgra: Vec<u8>) -> Bitmap {
        let size = self.size();
        let stride = size.w as usize * 4;
        let height = size.h as usize;
        let len = stride * height;
        // When another request needs the entire picture during Save, split
        // the first writes to a large buffer among the copy helpers.
        if len >= 96 * 1024 * 1024 {
            let rows = height.div_ceil(16);
            let chunk = stride * rows;
            let work = std::sync::Mutex::new(
                bgra.spare_capacity_mut()[..len]
                    .chunks_mut(chunk)
                    .enumerate(),
            );
            let done = snip_win::split(len.div_ceil(chunk), &|_| {
                let part = work
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .next();
                if let Some((i, dst)) = part {
                    let start = i * rows;
                    let end = start + dst.len() / stride;
                    if let Some(band) = self.original_band(start, end) {
                        dst.write_copy_of_slice(band);
                    } else {
                        for (j, row) in dst.chunks_exact_mut(stride).enumerate() {
                            row.write_copy_of_slice(self.row(start + j));
                        }
                    }
                }
            });
            if done && work.into_inner().is_ok_and(|left| left.len() == 0) {
                // SAFETY: all disjoint chunks of len reserved bytes were taken
                // and all tasks completed. Every chunk consists of whole rows
                // and each write initialized its entire destination.
                unsafe { bgra.set_len(len) };
                return Bitmap { size, bgra };
            }
        }
        for y in 0..height {
            bgra.extend_from_slice(self.row(y));
        }
        Bitmap { size, bgra }
    }

    fn can_encode_rows(&self) -> bool {
        crate::png_parallel::parallel_size(self.size())
            && crate::encode::valid_png_geometry(self.base.size, self.base.bgra.len())
    }

    /// The delayed clipboard PNG can borrow these rows too. For a small
    /// cutout, keep just the cutout alive instead of the whole original.
    pub fn can_copy_rows(&self) -> bool {
        let size = self.size();
        let pixels = size.w as usize * size.h as usize;
        self.can_encode_rows() && pixels >= (self.base.bgra.len() / 4).div_ceil(2)
    }

    /// Copy as PNG with the same filtering and cancellation as
    /// [`crate::encode::encode_png_fast`], reading a large crop in place.
    pub fn encode_png_fast(&self, stop: impl Fn() -> bool) -> Option<Vec<u8>> {
        self.png_for_copy(stop, None)
    }

    pub(crate) fn encode_png_fast_atomic(&self, stop: &AtomicBool) -> Option<Vec<u8>> {
        self.png_for_copy(|| stop.load(Ordering::Relaxed), Some(stop))
    }

    fn png_for_copy(&self, stop: impl Fn() -> bool, flag: Option<&AtomicBool>) -> Option<Vec<u8>> {
        if !self.can_encode_rows() {
            if stop() {
                return None;
            }
            let pixels = self.bitmap()?;
            return match flag {
                Some(cancel) => crate::encode::encode_png_fast_atomic(&pixels, cancel),
                None => crate::encode::encode_png_fast(&pixels, stop),
            };
        }
        crate::encode::png_from_rows(
            self.size(),
            |y| self.row(y),
            flag,
            |colour| {
                crate::png_parallel::encode_with_rows(
                    &self.base,
                    true,
                    colour,
                    &stop,
                    flag,
                    Some(self),
                )
            },
        )
        .ok()
    }

    /// The same bytes as [encode_for_file], borrowing the unchanged rows
    /// from the source instead of making a second full-size picture.
    pub fn encode(&self, format: ImageFormat) -> Vec<u8> {
        match format {
            ImageFormat::Jpg => crate::encode::jpg_with_rows(&self.base, JPG_QUALITY, Some(self))
                .unwrap_or_default(),
            ImageFormat::Png if crate::png_parallel::parallel_size(self.size()) => self
                .png(|colour| {
                    crate::png_parallel::encode_with_rows(
                        &self.base,
                        false,
                        colour,
                        &|| false,
                        None,
                        Some(self),
                    )
                })
                .unwrap_or_default(),
            ImageFormat::Png => self
                .bitmap()
                .map_or_else(Vec::new, |b| encode_for_file(&b, format)),
        }
    }

    pub(crate) fn size(&self) -> Size {
        self.crop.size()
    }

    /// Row y of the crop, with all marks included.
    pub(crate) fn row(&self, y: usize) -> &[u8] {
        let width = self.crop.width() as usize * 4;
        let y = self.crop.top as usize + y;
        let index = self.bands.partition_point(|(r, _)| r.bottom as usize <= y);
        if let Some((r, b)) = self.bands.get(index)
            && r.top as usize <= y
        {
            let start = (y - r.top as usize) * width;
            &b.bgra[start..start + width]
        } else {
            let start = (y * self.base.size.w as usize + self.crop.left as usize) * 4;
            &self.base.bgra[start..start + width]
        }
    }

    /// An unchanged run of whole rows can still go to the JPEG encoder together.
    pub(crate) fn original_band(&self, start: usize, end: usize) -> Option<&[u8]> {
        if self.crop.width() != self.base.size.w {
            return None;
        }
        let start = start + self.crop.top as usize;
        let end = end + self.crop.top as usize;
        if self
            .bands
            .iter()
            .any(|(r, _)| r.bottom as usize > start && (r.top as usize) < end)
        {
            return None;
        }
        let stride = self.base.size.w as usize * 4;
        Some(&self.base.bgra[start * stride..end * stride])
    }

    /// Save a large PNG straight from its compressed stripes. The file is
    /// still placed by the same ordered replacement as any other Save as.
    pub fn write(&self, request: &super::Replacement, format: ImageFormat) -> super::SaveOutcome {
        let size = self.size();
        if format == ImageFormat::Png
            && size.w as usize * size.h as usize >= 8_000_000
            && crate::png_parallel::parallel_size(size)
        {
            let png =
                self.png(|colour| crate::png_parallel::FilePng::encode(&self.base, self, colour));
            return match png {
                Ok(png) => request.place_encoded(super::Contents::Png(png), format),
                Err(_) => request.write(&[], format),
            };
        }
        request.write(&self.encode(format), format)
    }

    fn png<T>(&self, encode: impl Fn(png::ColorType) -> Result<T, Halt>) -> Result<T, Halt> {
        let size = self.size();
        crate::encode::png_from_rows(size, |y| self.row(y), None, encode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(size: Size, seed: u8, alpha: bool) -> Bitmap {
        let mut b = Bitmap::new(size);
        for (i, p) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = seed.wrapping_add(i as u8);
            let a = if alpha && i % 5 == 1 { v } else { 255 };
            p.copy_from_slice(&[v.min(a), seed.min(a), (v / 2).min(a), a]);
        }
        b
    }

    fn compare(crop: Rect, first: i32, last: i32, seed: u8, alpha: bool, margins: u32) {
        let size = Size {
            w: crop.right as u32 + margins,
            h: crop.bottom as u32 + 3,
        };
        let base = Arc::new(sample(size, 42, false));
        let mut full = base.as_ref().clone();
        let mut changes = Vec::new();
        for (lo, hi) in [(first, first + 1), (last, crop.bottom)] {
            let rect = Rect {
                top: lo,
                bottom: hi,
                ..crop
            };
            let changed = sample(rect.size(), seed, alpha);
            for (row, src) in changed
                .bgra
                .chunks_exact(crop.width() as usize * 4)
                .enumerate()
            {
                let at = ((lo as usize + row) * size.w as usize + crop.left as usize) * 4;
                full.bgra[at..at + src.len()].copy_from_slice(src);
            }
            changes.push((rect, changed));
        }
        let expected = full.crop(crop).unwrap();
        let edited = EditedPicture::new(base, crop, changes).unwrap();
        assert_eq!(edited.bitmap().unwrap(), expected);
        let fast = crate::encode::encode_png_fast(&expected, || false).unwrap();
        assert!(edited.encode_png_fast(|| false).unwrap() == fast);
        assert!(edited.encode_png_fast(|| true).is_none());
        for f in [ImageFormat::Png, ImageFormat::Jpg] {
            let bytes = encode_for_file(&expected, f);
            assert!(!bytes.is_empty());
            assert!(edited.encode(f) == bytes, "{crop:?} {f:?} alpha {alpha}");
            if f == ImageFormat::Png && crate::png_parallel::parallel_size(crop.size()) {
                let mut disk = Vec::new();
                edited
                    .png(|colour| {
                        crate::png_parallel::FilePng::encode(&edited.base, &edited, colour)
                    })
                    .ok()
                    .unwrap()
                    .write(&mut disk)
                    .unwrap();
                assert!(disk == bytes, "{crop:?} saved PNG alpha {alpha}");
            }
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(24))]

        #[test]
        fn crops_and_replacement_rows_encode_like_the_complete_picture(
            width in 1i32..257, height in 5i32..173, x in 0i32..16, y in 0i32..8,
            row in 0i32..256, seed in 0u8..=255, alpha in proptest::bool::ANY
        ) {
            let crop=Rect{left:x, top:y, right:x+width,bottom:y+height};
            compare(crop,y+row%(height-2),crop.bottom-2,seed,alpha,3);
        }
    }

    #[test]
    fn parallel_png_filters_across_changed_rows_and_jpeg_bands() {
        for left in [0, 5] {
            let crop = Rect {
                left,
                top: 7,
                right: 701 + left,
                bottom: 7 + 413,
            };
            assert!(crate::png_parallel::parallel_size(crop.size()));
            for alpha in [false, true] {
                // Both the row before a stripe and its first row can be edited.
                for row in [102, 103] {
                    compare(crop, crop.top + row, crop.bottom - 3, 51, alpha, 0);
                }
            }
        }
    }

    #[test]
    fn png_write_and_flush_failures_preserve_the_system_error() {
        struct FailAfter(usize);
        impl std::io::Write for FailAfter {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                if self.0 == 0 {
                    return Err(std::io::Error::from_raw_os_error(112));
                }
                let n = data.len().min(self.0);
                self.0 -= n;
                Ok(n)
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::Error::from_raw_os_error(5))
            }
        }

        let crop = Rect {
            left: 0,
            top: 0,
            right: 701,
            bottom: 413,
        };
        let src = Arc::new(sample(crop.size(), 73, false));
        let edited = EditedPicture::new(src, crop, Vec::new()).unwrap();
        for (limit, expected) in [(0, 112), (88, 112), (usize::MAX, 5)] {
            let png =
                crate::png_parallel::FilePng::encode(&edited.base, &edited, png::ColorType::Rgb)
                    .ok()
                    .unwrap();
            let error = png.write(FailAfter(limit)).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(expected));
        }
    }

    #[test]
    fn retain_a_large_source_only_when_the_copy_uses_most_of_it() {
        let base = Arc::new(sample(Size { w: 1024, h: 1024 }, 69, true));
        for (w, h, borrow) in [
            (511, 1024, false),
            (512, 1024, true),
            (1024, 1024, true),
            (1024, 63, false),
            (7, 9, false),
        ] {
            let crop = Rect {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            let rows = EditedPicture::new(Arc::clone(&base), crop, vec![]).unwrap();
            assert_eq!(rows.can_copy_rows(), borrow);
        }
    }

    #[test]
    fn a_late_transparent_pixel_selects_rgba_only_when_visible() {
        use png::ColorType::{Rgb, Rgba};

        let crop = Rect {
            left: 3,
            top: 5,
            right: 260,
            bottom: 4102,
        };
        let row = Rect {
            top: crop.bottom - 13,
            bottom: crop.bottom - 12,
            ..crop
        };
        let mut base = sample(Size { w: 263, h: 4105 }, 57, false);
        let at = (row.top as usize * base.size.w as usize + crop.left as usize) * 4;
        // Outside the crop, then in a row of paint.
        base.bgra[at - 4..at].fill(0);
        let first = |b: &Bitmap, bands| {
            let picture = EditedPicture::new(Arc::new(b.clone()), crop, bands).unwrap();
            picture.png(Ok).ok()
        };
        assert_eq!(first(&base, vec![]), Some(Rgb));
        let mut edit = sample(row.size(), 97, false);
        edit.bgra[36..40].copy_from_slice(&[11, 0, 0, 127]);
        assert_eq!(first(&base, vec![(row, edit)]), Some(Rgba));

        // The inverse. An opaque edit covers the only transparent pixel.
        base.bgra[at + 36..at + 40].fill(0);
        assert_eq!(first(&base, vec![]), Some(Rgba));
        let cover = sample(row.size(), 97, false);
        assert_eq!(first(&base, vec![(row, cover)]), Some(Rgb));
    }

    #[test]
    fn copying_a_large_save_keeps_the_first_and_last_edited_rows() {
        let base = Arc::new(sample(Size { w: 1539, h: 16_413 }, 29, true));
        for left in [0, 3] {
            let crop = Rect {
                left,
                top: 7,
                right: 1539,
                bottom: 16_408,
            };
            let mut bands = Vec::new();
            for y in [crop.top, crop.top + 1025, crop.bottom - 2] {
                let rect = Rect {
                    top: y,
                    bottom: y + 2,
                    ..crop
                };
                bands.push((rect, sample(rect.size(), 73, false)));
            }
            let edited = EditedPicture::new(Arc::clone(&base), crop, bands).unwrap();
            let got = edited.bitmap().unwrap();
            assert_eq!(got.size, crop.size());
            let stride = crop.width() as usize * 4;
            assert_eq!(got.bgra.len(), stride * crop.height() as usize);
            for (i, row) in got.bgra.chunks_exact(stride).enumerate() {
                assert!(row == edited.row(i), "crop {crop:?}, row {i}");
            }
        }
    }

    #[test]
    fn invalid_rows_never_turn_into_a_save_with_missing_marks() {
        let crop = Rect {
            left: 4,
            top: 8,
            right: 31,
            bottom: 19,
        };
        let src = Arc::new(Bitmap::new(Size { w: 32, h: 20 }));
        let band = Rect {
            top: 10,
            bottom: 14,
            ..crop
        };
        let valid = || (band, Bitmap::new(band.size()));
        for bad in [
            Rect { left: 3, ..band },
            Rect { right: 30, ..band },
            Rect { top: 7, ..band },
            Rect { bottom: 20, ..band },
            Rect { bottom: 10, ..band },
        ] {
            assert!(
                EditedPicture::new(Arc::clone(&src), crop, vec![(bad, Bitmap::new(bad.size()))])
                    .is_none()
            );
        }
        assert!(EditedPicture::new(Arc::clone(&src), crop, vec![valid(), valid()]).is_none());
        let (_, mut pixels) = valid();
        pixels.bgra.pop();
        assert!(EditedPicture::new(Arc::clone(&src), crop, vec![(band, pixels)]).is_none());
        assert!(EditedPicture::new(src, Rect { left: -1, ..crop }, vec![]).is_none());
    }
}
