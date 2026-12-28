//! Encoding the rows of an edited picture without making another whole picture.

use std::sync::Arc;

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
        let size = self.size();
        let mut bgra = Vec::new();
        // The crop is inside a validated bitmap, so this product fits.
        bgra.try_reserve_exact(size.w as usize * size.h as usize * 4)
            .ok()?;
        for y in 0..size.h as usize {
            bgra.extend_from_slice(self.row(y));
        }
        Some(Bitmap { size, bgra })
    }

    /// The same bytes as [encode_for_file], borrowing the unchanged rows
    /// from the source instead of making a second full-size picture.
    pub fn encode(&self, format: ImageFormat) -> Vec<u8> {
        match format {
            ImageFormat::Jpg => crate::encode::jpg_with_rows(&self.base, JPG_QUALITY, Some(self))
                .unwrap_or_default(),
            ImageFormat::Png if crate::png_parallel::parallel_size(self.size()) => {
                self.png().unwrap_or_default()
            }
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

    fn png(&self) -> Result<Vec<u8>, Halt> {
        let encode = |colour| {
            crate::png_parallel::encode_with_rows(
                &self.base,
                false,
                colour,
                &|| false,
                None,
                Some(self),
            )
        };
        let last = self.size().h as usize - 1;
        if [self.row(0), self.row(last)]
            .iter()
            .all(|row| row[3] == 255 && row[row.len() - 1] == 255)
        {
            match encode(png::ColorType::Rgb) {
                Err(Halt::NotOpaque) => {}
                result => return result,
            }
        }
        encode(png::ColorType::Rgba)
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
        for f in [ImageFormat::Png, ImageFormat::Jpg] {
            let bytes = encode_for_file(&expected, f);
            assert!(!bytes.is_empty());
            assert!(edited.encode(f) == bytes, "{crop:?} {f:?} alpha {alpha}");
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
