//! A frame is the last operation on a finished, cropped picture. Never let
//! its source rows reach a clipboard, file or pin as the finished picture.
//! Workers can share one immutable revision without keeping an editor alive.
use super::*;
use snip_render::frame::{Picture, Prepared};

enum Input {
    Strips {
        base: Arc<Bitmap>,
        rows: Vec<(Rect, Bitmap)>,
    },
    Flat(Arc<Bitmap>),
}

pub(crate) struct Output {
    doc: snip_draw::Document,
    input: Input,
    complete: OnceLock<Option<Arc<Bitmap>>>,
    published: Arc<OnceLock<Weak<Bitmap>>>,
}

impl Output {
    fn prepared(&self) -> Option<Prepared<'_>> {
        let crop = self.doc.frame_layout()?.source();
        let picture = match &self.input {
            Input::Strips { base, rows } => Picture::Rows { base, strips: rows },
            Input::Flat(b) => Picture::Finished(b),
        };
        Prepared::new(self.doc.frame()?, &self.doc, crop, picture)
    }

    pub(crate) fn pixels(&self) -> Option<Arc<Bitmap>> {
        self.complete
            .get_or_init(|| {
                let pixels = Arc::new(self.prepared()?.render()?);
                let _ = self.published.set(Arc::downgrade(&pixels));
                Some(pixels)
            })
            .clone()
    }

    /// Downsample *after* applying the frame at native resolution. Large
    /// pictures stream through the area filter without a full-size allocation.
    pub(crate) fn pin(&self, max_side: u32) -> Option<Arc<Bitmap>> {
        let s = self.doc.frame_layout()?.size();
        if s.w.max(s.h) <= max_side {
            return self.pixels();
        }
        let limit = Size {
            w: max_side,
            h: max_side,
        };
        Some(Arc::new(self.prepared()?.preview(limit)?))
    }
}

#[derive(Default)]
pub(super) struct Exports {
    revision: u64,
    pending: Weak<Output>,
    pixels: Option<Arc<OnceLock<Weak<Bitmap>>>>,
    saves: std::collections::VecDeque<u64>,
    destination: Option<PathBuf>,
}

impl Exports {
    fn cached(&self, revision: u64) -> Option<SaveInput> {
        if self.revision != revision {
            return None;
        }
        self.pending
            .upgrade()
            .map(SaveInput::Framed)
            .or_else(|| self.pixels.as_ref()?.get()?.upgrade().map(SaveInput::Ready))
    }

    fn snapshot(&mut self, doc: &snip_draw::Document, input: Input) -> SaveInput {
        let published = Arc::new(OnceLock::new());
        let next = Arc::new(Output {
            doc: doc.copy_for_painting(),
            input,
            complete: OnceLock::new(),
            published: published.clone(),
        });
        self.revision = doc.revision();
        self.pending = Arc::downgrade(&next);
        self.pixels = Some(published);
        SaveInput::Framed(next)
    }

    fn answer(&mut self, revision: u64, outcome: &SaveOutcome) {
        if self.saves.front() != Some(&revision) {
            return;
        }
        self.saves.pop_front();
        if let SaveOutcome::Saved(path) = outcome {
            self.destination = Some(path.clone());
        }
    }
}

impl State {
    pub(in crate::editor_window) fn frame_input(
        &mut self,
        timing: RowRead,
        flat: Option<Arc<Bitmap>>,
    ) -> Option<SaveInput> {
        let doc = &self.markup.doc;
        let bounds = doc.frame_layout()?.source();
        #[cfg(test)]
        if self.fail_flatten {
            return None;
        }
        if let Some(input) = self.framing.as_ref()?.exports.cached(doc.revision()) {
            return Some(input);
        }
        let source = if let Some(flat) = flat {
            Input::Flat(flat)
        } else {
            let image = self.image.as_ref()?;
            let paint = match timing {
                RowRead::Ready => snip_render::ready_rows,
                RowRead::Wait => snip_render::painted_rows,
            };
            let painted = if doc.spotlight().is_some() {
                None
            } else if doc.objects().next().is_none() {
                Some(Vec::new())
            } else {
                paint(&self.renderer, &self.picture, image, doc, bounds)
            };
            match painted {
                Some(rows) => Input::Strips {
                    base: self.picture.clone(),
                    rows,
                },
                None if matches!(timing, RowRead::Ready) => return None,
                None => Input::Flat(self.flattened()?),
            }
        };
        Some(self.framing.as_mut()?.exports.snapshot(doc, source))
    }

    pub(in crate::editor_window) fn frame_source(
        &mut self,
        timing: RowRead,
        flat: Option<Arc<Bitmap>>,
    ) -> Option<row_copy::Source> {
        let input = self.frame_input(timing, flat)?;
        self.source_for_copy(input)
    }

    pub(in crate::editor_window) fn frame_destination(&self) -> Option<&Path> {
        self.framing.as_ref()?.exports.destination.as_deref()
    }

    pub(in crate::editor_window) fn frame_write(&mut self, revision: u64) {
        if self.markup.doc.frame().is_some() {
            self.active_frame().exports.saves.push_back(revision);
            self.markup.doc.finish_frame();
        }
    }

    pub(in crate::editor_window) fn frame_written(&mut self, revision: u64, outcome: &SaveOutcome) {
        if let Some(active) = &mut self.framing {
            active.exports.answer(revision, outcome)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_geometry::frame::wallpaper::Position;

    fn sample() -> (snip_draw::Document, Arc<Bitmap>) {
        let size = Size { w: 102, h: 60 };
        let mut b = Bitmap::new(size);
        for (i, p) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = [i as u8, 47, 19, 255];
        }
        let mut doc = snip_draw::Document::new(size);
        doc.set_crop(Some(Rect {
            left: 10,
            top: 5,
            right: 90,
            bottom: 55,
        }));
        let s = Choices {
            space: 12,
            shadow: 0,
            ..Choices::default()
        };
        assert!(doc.set_frame(make(s, None)));
        (doc, Arc::new(b))
    }

    fn capture(doc: &snip_draw::Document, base: Arc<Bitmap>) -> Arc<Output> {
        let mut exports = Exports::default();
        let SaveInput::Framed(out) = exports.snapshot(
            doc,
            Input::Strips {
                base,
                rows: Vec::new(),
            },
        ) else {
            unreachable!()
        };
        assert!(exports.cached(doc.revision()).is_some());
        assert!(exports.cached(doc.revision() + 1).is_none());
        out
    }

    #[test]
    fn native_and_fitted_pin_include_the_frame_when_the_editor_changes() {
        let (mut doc, base) = sample();
        let output = capture(&doc, base);
        doc.set_frame(None);
        assert_eq!(output.pin(4096).unwrap().size, Size { w: 104, h: 74 });
        assert_eq!(output.pin(52).unwrap().size, Size { w: 52, h: 37 });
        assert!(Arc::ptr_eq(
            &output.pin(4096).unwrap(),
            &output.pixels().unwrap()
        ));
    }

    #[test]
    fn save_and_copy_share_one_immutable_wallpaper_result() {
        let (mut doc, base) = sample();
        let area = Rect {
            left: -480,
            top: 0,
            right: 0,
            bottom: 300,
        };
        let image = Wallpaper::new(area, area, Position::Fill, [70, 40, 10], None).unwrap();
        let style = Choices {
            look: Look::Wallpaper,
            blur: 0,
            shadow: 0,
            ..Choices::default()
        };
        doc.set_frame(make(style, Some(Arc::new(image))));
        let output = capture(&doc, base);
        let other = output.clone();
        let t = std::thread::spawn(move || other.pixels().unwrap());
        let saved = output.pixels().unwrap();
        assert_eq!(saved.pixel(1, 1), Some([10, 40, 70, 255]));
        assert!(Arc::ptr_eq(&t.join().unwrap(), &saved));
    }

    #[test]
    fn first_frame_destination_belongs_only_to_a_successful_framed_save() {
        let mut out = Exports::default();
        out.saves.extend([9, 13]);
        out.answer(7, &SaveOutcome::Saved("original.png".into()));
        assert!(out.destination.is_none());
        out.answer(9, &SaveOutcome::Saved("framed.png".into()));
        out.answer(11, &SaveOutcome::Saved("late.png".into()));
        assert_eq!(out.destination.as_deref(), Some(Path::new("framed.png")));
        out.answer(13, &SaveOutcome::Saved("next.png".into()));
        assert_eq!(out.destination.as_deref(), Some(Path::new("next.png")));
    }
}
