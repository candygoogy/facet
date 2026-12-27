//! PP-OCRv6 text-line detection and recognition. This runs only inside the
//! disposable worker, with validated dimensions and authenticated weights.

mod files;
mod find;
mod read;

use rten::{Model, ModelOptions};
use snip_geometry::{Bitmap, Size};
use snip_text::Recognised;
use std::path::Path;

pub(super) const MAX_LINES: usize = 96;
/// Keep the original finder resolution and reader padding on small crops.
const NATIVE_PIXELS: usize = 210_000;

/// Bound the bitmap sent through the pipes before starting a child. The
/// reader makes a second decision once it knows how much text there is.
pub(super) fn eligible(Size { w, h }: Size) -> bool {
    (4..=2560).contains(&w) && (4..=2560).contains(&h) && w * h <= 2560 * 1440
}

pub(super) struct Engine {
    finder: Model,
    reader: Model,
    alphabet: Vec<char>,
}

impl Engine {
    pub fn load(folder: &Path) -> Option<Self> {
        // PP-OCRv6_small_rec's character_dict, with the CTC blank and
        // the additional space at opposite ends.
        let alphabet = std::iter::once('\0')
            .chain(include_str!("alphabet.txt").chars())
            .chain([' '])
            .collect();
        // Only the operators in the two pinned ONNX graphs. Registering
        // every RTen operator also links them into ordinary Core launches.
        let mut options = ModelOptions::with_ops(rten::op_registry!(
            Add,
            AveragePool,
            BatchNormalization,
            Cast,
            Concat,
            Conv,
            ConvTranspose,
            Div,
            Erf,
            GlobalAveragePool,
            HardSigmoid,
            Identity,
            MatMul,
            MaxPool,
            Mul,
            Pow,
            ReduceMean,
            Relu,
            Reshape,
            Resize,
            Shape,
            Sigmoid,
            Slice,
            Softmax,
            Sqrt,
            Squeeze,
            Sub,
            Transpose,
            Unsqueeze
        ));
        // Pack constant matrices once in the worker, not once per batch.
        options.prepack_weights(true);
        Some(Self {
            finder: files::FINDER.load(folder, &options)?,
            reader: files::READER.load(folder, &options)?,
            alphabet,
        })
    }

    pub fn recognise(&self, b: &Bitmap) -> Option<Recognised> {
        if !eligible(b.size) || !crate::recognise::valid_pixels(b) {
            return None;
        }
        let (strips, pixels) = find::find(&self.finder, b)?;
        read::lines(self, b, strips, pixels)
    }
}

/// Centre, extent and clockwise turn of a detected line in picture pixels.
#[derive(Clone, Copy, Debug)]
struct Strip {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    sin: f32,
    cos: f32,
}

impl Strip {
    /// Offset from the centre of the deskewed strip to a picture position.
    fn project(&self, u: f32, v: f32) -> (f32, f32) {
        (
            self.x + u * self.cos - v * self.sin,
            self.y + u * self.sin + v * self.cos,
        )
    }
}

/// Bilinear BGR sampling, replicating the nearest edge for a margin.
#[inline]
fn sample(b: &Bitmap, x: f32, y: f32) -> [f32; 3] {
    let (w, h) = (b.size.w as usize, b.size.h as usize);
    let (x, y) = (x.clamp(0., (w - 1) as f32), y.clamp(0., (h - 1) as f32));
    let (i, j) = (x as usize, y as usize);
    let (u, v) = (x - i as f32, y - j as f32);
    let pixels = b.bgra.as_chunks::<4>().0;
    let row = |r: usize| {
        let a = pixels[r * w + i];
        let b = pixels[r * w + (i + 1).min(w - 1)];
        std::array::from_fn::<_, 3, _>(|k| a[k] as f32 + u * (b[k] as f32 - a[k] as f32))
    };
    let top = row(j);
    let bottom = row((j + 1).min(h - 1));
    std::array::from_fn(|k| top[k] + v * (bottom[k] - top[k]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_files_read_two_selectable_words() {
        use snip_geometry::RectF;
        use snip_render::{Backend, Renderer, TextAlign, TextStyle, UI_FONT};

        let engine = Engine::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("models")).unwrap();
        let renderer = Renderer::new(Backend::Software).unwrap();
        // The larger picture places the line across the join between tiles. It
        // must be returned once, with boxes in the original coordinates.
        for size in [Size { w: 200, h: 60 }, Size { w: 2400, h: 1280 }] {
            let x = (size.w - 200) as f32 / 2.;
            let y = (size.h - 60) as f32 / 2.;
            let mut target = renderer.offscreen(size).unwrap();
            let mut painter = target.begin().unwrap();
            painter.clear([255; 4]);
            let style = TextStyle {
                family: UI_FONT,
                size: 24.,
                weight: 400,
                align: TextAlign::Start,
            };
            painter.text(
                "Quiet maple",
                RectF {
                    left: x + 12.,
                    top: y + 5.,
                    right: x + 195.,
                    bottom: y + 55.,
                },
                &style,
                [0, 0, 0, 255],
            );
            painter.finish().unwrap();
            let found = engine.recognise(&target.read_back().unwrap()).unwrap();
            assert_eq!(found.lines.len(), 1);
            let words = &found.lines[0].words;
            assert_eq!(words.len(), 2);
            assert_eq!(words[0].text, "Quiet");
            assert_eq!(words[1].text, "maple");
            assert!(words[0].rect.left < x + 20. && words[0].rect.right < words[1].rect.left);
            assert!(words[1].rect.right > x + 120. && words[1].rect.right < x + 180.);
            assert!(
                words
                    .iter()
                    .all(|word| word.rect.top >= y && word.rect.bottom <= y + 60.)
            );
        }
    }

    #[test]
    fn finder_accepts_larger_selections_but_skips_4k() {
        for (w, h, accepted) in [
            (3, 40, false),
            (4, 40, true),
            (90, 22, true),
            (1120, 400, true),
            (2048, 80, true),
            (2049, 80, true),
            (80, 2048, true),
            (80, 2049, true),
            (1000, 599, true),
            (1000, 600, true),
            (1000, 601, true),
            (1920, 1080, true),
            (2560, 1440, true),
            (1440, 2560, true),
            (2560, 1441, false),
            (2561, 80, false),
            (80, 2561, false),
            (3840, 2160, false),
            (u32::MAX, u32::MAX, false),
        ] {
            assert_eq!(eligible(Size { w, h }), accepted, "{w} by {h}");
        }
    }
}
