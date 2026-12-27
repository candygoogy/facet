//! PP-OCRv6 text-line detection and recognition. This runs only inside the
//! disposable worker, with validated dimensions and authenticated weights.

mod files;
mod find;
mod read;

use rten::Model;
use snip_geometry::{Bitmap, Size};
use snip_text::Recognised;
use std::path::Path;

pub(super) const MAX_LINES: usize = 96;

/// Windows already splits large pictures at 600,000 pixels. A long but
/// shallow selection can stay on the model path, up to 2048 pixels wide.
pub(super) fn eligible(Size { w, h }: Size) -> bool {
    (4..=2048).contains(&w) && (4..=2048).contains(&h) && w * h < 600_000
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
        Some(Self {
            finder: files::FINDER.load(folder)?,
            reader: files::READER.load(folder)?,
            alphabet,
        })
    }

    pub fn recognise(&self, b: &Bitmap) -> Option<Recognised> {
        if !eligible(b.size) || !crate::recognise::valid_pixels(b) {
            return None;
        }
        let strips = find::find(&self.finder, b)?;
        read::lines(self, b, strips)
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
        let mut target = renderer.offscreen(Size { w: 200, h: 60 }).unwrap();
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
                left: 12.,
                top: 5.,
                right: 195.,
                bottom: 55.,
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
        assert!(words[0].rect.left < 20. && words[0].rect.right < words[1].rect.left);
        assert!(words[1].rect.right > 120. && words[1].rect.right < 180.);
    }

    #[test]
    fn small_selections_only() {
        for (w, h, small) in [
            (3, 40, false),
            (4, 40, true),
            (90, 22, true),
            (1120, 400, true),
            (2048, 80, true),
            (2049, 80, false),
            (80, 2048, true),
            (80, 2049, false),
            (1000, 599, true),
            (1000, 600, false),
            (1000, 601, false),
            (3840, 2160, false),
            (u32::MAX, u32::MAX, false),
        ] {
            assert_eq!(eligible(Size { w, h }), small);
        }
    }
}
