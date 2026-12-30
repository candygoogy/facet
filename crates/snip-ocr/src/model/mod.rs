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
    fn options() -> ModelOptions {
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
        options
    }

    #[cfg(test)]
    fn load(folder: &Path) -> Option<Self> {
        Self::start(folder, || None).map(|(engine, _)| engine)
    }

    /// The two models are independent. While the larger one is loading,
    /// receive the first picture and find its lines with the smaller one.
    /// Both loads must succeed before we can report anything.
    pub fn start(
        folder: &Path,
        receive: impl FnOnce() -> Option<(u64, Bitmap)>,
    ) -> Option<(Self, Option<(u64, Recognised)>)> {
        // PP-OCRv6_small_rec's character_dict, with the CTC blank and
        // the additional space at opposite ends.
        let alphabet = std::iter::once('\0')
            .chain(include_str!("alphabet.txt").chars())
            .chain([' '])
            .collect();
        let (finder, reader, first) = std::thread::scope(|scope| {
            let loading = if std::thread::available_parallelism().is_ok_and(|n| n.get() > 1) {
                std::thread::Builder::new()
                    .name("snip-ocr-model".into())
                    .spawn_scoped(scope, || files::READER.load(folder, &Self::options()))
                    .ok()
            } else {
                None
            };
            let options = Self::options();
            let finder = files::FINDER.load(folder, &options)?;
            let prepare = |(id, picture)| {
                let found = Self::locate(&finder, &picture);
                (id, picture, found)
            };
            let (reader, first) = match loading {
                Some(task) => {
                    let first = receive().map(prepare);
                    (task.join().ok()??, first)
                }
                // A single processor or no spare thread. Load the two models
                // before waiting for a picture, including on a speculative start.
                None => (
                    files::READER.load(folder, &options)?,
                    receive().map(prepare),
                ),
            };
            Some((finder, reader, first))
        })?;
        let engine = Self {
            finder,
            reader,
            alphabet,
        };
        let reply = first.map(|(id, picture, found)| {
            let words =
                found.and_then(|(strips, pixels)| read::lines(&engine, &picture, strips, pixels));
            (id, words.unwrap_or_default())
        });
        Some((engine, reply))
    }

    fn locate(finder: &Model, b: &Bitmap) -> Option<(Vec<Strip>, usize)> {
        if !eligible(b.size) || !crate::recognise::valid_pixels(b) {
            return None;
        }
        find::find(finder, b)
    }

    pub fn recognise(&self, b: &Bitmap) -> Option<Recognised> {
        let (strips, pixels) = Self::locate(&self.finder, b)?;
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

/// Adjacent samples and the interpolation weight, replicating edges.
#[derive(Clone, Copy)]
struct Axis {
    lo: usize,
    hi: usize,
    weight: f32,
}

impl Axis {
    fn new(pos: f32, len: usize) -> Self {
        let pos = pos.clamp(0., (len - 1) as f32);
        let lo = pos as usize;
        Self {
            lo,
            hi: (lo + 1).min(len - 1),
            weight: pos - lo as f32,
        }
    }
}

#[inline]
fn interpolate(pixels: &[[u8; 4]], stride: usize, x: Axis, y: Axis) -> [f32; 3] {
    let row = |r: usize| {
        let a = pixels[r * stride + x.lo];
        let b = pixels[r * stride + x.hi];
        std::array::from_fn::<_, 3, _>(|k| a[k] as f32 + x.weight * (b[k] as f32 - a[k] as f32))
    };
    let top = row(y.lo);
    let bottom = row(y.hi);
    std::array::from_fn(|k| top[k] + y.weight * (bottom[k] - top[k]))
}

/// Bilinear BGR sampling for a sloping line.
#[inline]
fn sample(b: &Bitmap, x: f32, y: f32) -> [f32; 3] {
    let (w, h) = (b.size.w as usize, b.size.h as usize);
    interpolate(
        b.bgra.as_chunks::<4>().0,
        w,
        Axis::new(x, w),
        Axis::new(y, h),
    )
}

// Leave small grids on the caller to avoid waking the pool for a few strips.
const PARALLEL_SAMPLES: usize = 96 * 1024;

/// Divide the output into disjoint slices. Only claiming a slice takes the
/// lock. The worker's own background pool finishes before the picture goes.
fn sample_parts<I>(parts: I, parallel: bool, draw: impl Fn(I::Item) + Sync) -> Option<()>
where
    I: ExactSizeIterator + Send,
{
    let count = parts.len();
    if count < 2 || !parallel {
        parts.for_each(draw);
        return Some(());
    }
    let parts = std::sync::Mutex::new(parts);
    snip_win::split_background(count, &|_| {
        let next = parts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .next();
        if let Some(part) = next {
            draw(part);
        }
    })
    .then_some(())
}

/// For a rectangular grid the source columns and their weights are the
/// same on every row. Keep the interpolation order used for sloping lines.
fn sample_grid(
    b: &Bitmap,
    xs: impl Iterator<Item = f32>,
    ys: impl Iterator<Item = f32>,
    stride: usize,
    mut put: impl FnMut(usize, [f32; 3]),
) {
    let (w, h) = (b.size.w as usize, b.size.h as usize);
    let pixels = b.bgra.as_chunks::<4>().0;
    let cols: Vec<_> = xs.map(|x| Axis::new(x, w)).collect();
    for (row, y) in ys.enumerate() {
        let v = Axis::new(y, h);
        for (i, &u) in cols.iter().enumerate() {
            put(row * stride + i, interpolate(pixels, w, u, v));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangular_sampling_repeats_the_edges_and_leaves_padding_alone() {
        let image = Bitmap {
            size: Size { w: 2, h: 2 },
            bgra: vec![
                0, 4, 8, 255, 40, 44, 48, 0, 80, 84, 88, 0, 120, 124, 128, 255,
            ],
        };
        let xs = [-0.5, 0.25, 3.];
        let ys = [-1., 0.75, 2.];
        let mut rows = [[-1.; 3]; 12];
        sample_grid(&image, xs.into_iter(), ys.into_iter(), 4, |i, bgr| {
            rows[i] = bgr
        });
        for (row, y) in ys.into_iter().enumerate() {
            for (col, x) in xs.into_iter().enumerate() {
                assert_eq!(rows[4 * row + col], sample(&image, x, y));
            }
            assert_eq!(rows[4 * row + 3], [-1.; 3]);
        }
        assert_eq!(rows[5], [70., 74., 78.]);
    }

    #[test]
    fn the_first_picture_keeps_its_request_id_and_the_usual_pixel_checks() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("models");
        let truncated = Bitmap {
            size: Size { w: 200, h: 60 },
            bgra: vec![0; 31],
        };
        let (engine, first) = Engine::start(&folder, || Some((73, truncated.clone()))).unwrap();
        assert_eq!(first, Some((73, Recognised::default())));
        assert!(engine.recognise(&truncated).is_none());
    }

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
