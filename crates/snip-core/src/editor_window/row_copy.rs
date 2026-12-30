//! The clipboard owner can read a large crop and its replacement rows
//! directly. If it would retain a large original for a small cutout,
//! assemble just that cutout on the copy thread.
use std::sync::{Arc, LazyLock, OnceLock, Weak};

use snip_geometry::Bitmap;
use snip_output::save::EditedPicture;
use snip_win::{CopyJob, Taken, background_off_thread};

use super::SaveInput;

pub(super) type Picture = LazyLock<Arc<Bitmap>, Box<dyn FnOnce() -> Arc<Bitmap> + Send>>;

pub(super) enum Source {
    Framed(Arc<super::frame::Output>),
    Ready(Arc<Bitmap>),
    Direct(Arc<EditedPicture>),
    Pending(Arc<Picture>),
}

/// Pending requests share a single build. After submission, keep only a
/// weak reference so the clipboard owner decides how long the pixels live.
#[derive(Default)]
pub(super) struct Building {
    pending: Weak<Picture>,
    ready: Option<Arc<OnceLock<Weak<Bitmap>>>>,
}

impl Building {
    pub(super) fn ready(&self) -> Option<Arc<Bitmap>> {
        self.ready.as_ref()?.get()?.upgrade()
    }

    pub(super) fn prepare(&mut self, rows: Arc<EditedPicture>) -> Option<Source> {
        if rows.can_copy_rows() {
            return Some(Source::Direct(rows));
        }
        if let Some(pending) = self.pending.upgrade() {
            return Some(Source::Pending(pending));
        }
        // A copy can finish after this request found the saved rows
        // but before it looked for a pending build.
        if let Some(pixels) = self.ready() {
            return Some(Source::Ready(pixels));
        }
        let fill = Arc::clone(&rows).prepare_bitmap()?;
        let ready = Arc::new(OnceLock::new());
        let share = Arc::clone(&ready);
        let prepare: Arc<Picture> = Arc::new(LazyLock::new(Box::new(move || {
            let pixels = Arc::new(fill());
            let _ = share.set(Arc::downgrade(&pixels));
            // Keep the rows available to another request until it can see the result.
            drop(rows);
            pixels
        })));
        self.pending = Arc::downgrade(&prepare);
        self.ready = Some(ready);
        Some(Source::Pending(prepare))
    }
}

/// Dropping a copy job can cancel it. Wait for requested copies on close.
#[derive(Default)]
pub(super) struct Copies(Vec<CopyJob<()>>);

impl Copies {
    pub(super) fn submit(
        &mut self,
        source: Source,
        place: impl FnOnce(SaveInput) + Send + 'static,
    ) {
        self.reap();
        let picture = match source {
            Source::Ready(bitmap) => return place(SaveInput::Ready(bitmap)),
            Source::Direct(rows) => return place(SaveInput::Rows(rows)),
            Source::Pending(picture) => picture,
            Source::Framed(output) => {
                let work = crate::app::CountedWork::picture();
                self.0.push(background_off_thread(
                    move |_| {
                        let _work = work;
                        place(SaveInput::Framed(output));
                    },
                    None,
                ));
                return;
            }
        };
        let work = crate::app::CountedWork::picture();
        self.0.push(background_off_thread(
            move |_| {
                let _work = work;
                place(SaveInput::Ready(Arc::clone(LazyLock::force(&picture))));
            },
            None,
        ));
    }

    pub(super) fn reap(&mut self) {
        self.0
            .retain_mut(|job| matches!(job.try_take(), Taken::Running));
    }

    pub(super) fn finish(&mut self) {
        for job in self.0.drain(..) {
            let _ = job.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use snip_geometry::{Rect, Size};
    use std::{sync::mpsc, thread};

    #[test]
    fn copies_share_the_saved_crop_and_release_it_after_placement() {
        let crop = Rect {
            left: 1,
            top: 0,
            right: 4,
            bottom: 3,
        };
        let band = Rect {
            top: 1,
            bottom: 2,
            ..crop
        };
        let mut base = Bitmap::new(Size { w: 5, h: 4 });
        base.bgra.fill(255);
        let mut mask = Bitmap::new(band.size());
        mask.bgra.as_chunks_mut::<4>().0.fill([0, 0, 0, 255]);
        let rows = Arc::new(EditedPicture::new(Arc::new(base), crop, vec![(band, mask)]).unwrap());
        let mut building = Building::default();
        let first = building.prepare(Arc::clone(&rows)).unwrap();
        let late = Arc::clone(&rows);
        let second = building.prepare(rows).unwrap();
        assert!(building.ready().is_none());

        let mut copies = Copies::default();
        let (send, receive) = mpsc::channel();
        for source in [first, second] {
            let tx = send.clone();
            copies.submit(source, move |input| {
                let SaveInput::Ready(pixels) = input else {
                    panic!("the tiny crop kept its whole source");
                };
                tx.send((thread::current().id(), pixels)).unwrap();
            });
        }
        copies.finish();
        let (worker, a) = receive.try_recv().unwrap();
        let (_, b) = receive.try_recv().unwrap();
        assert_ne!(worker, thread::current().id());
        assert!(Arc::ptr_eq(&a, &b));
        assert!(Arc::ptr_eq(&b, &building.ready().unwrap()));
        assert_eq!(a.size, crop.size());
        assert_eq!(a.pixel(0, 0), Some([255; 4]));
        assert_eq!(a.pixel(2, 1), Some([0, 0, 0, 255]));
        assert_eq!(a.pixel(0, 2), Some([255; 4]));
        let Some(Source::Ready(c)) = building.prepare(late) else {
            panic!("a request holding the same rows must reuse the finished picture");
        };
        assert!(Arc::ptr_eq(&a, &c));
        drop((a, b, c));
        assert!(building.ready().is_none());
    }
}
