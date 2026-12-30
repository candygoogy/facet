//! Share a flattened edit or the bitmap retained for a specific preview.
//! No path to an earlier save, clipboard or thumbnail is accepted here.

use std::path::Path;
use std::sync::Arc;

use snip_geometry::Bitmap;
use snip_win::share::{self, Job, Prepared};
use snip_win::transfer_file::Snapshot;

pub(crate) fn can_share(saving: bool, failed: bool) -> Result<(), &'static str> {
    if saving {
        Err("Wait for the file to finish saving")
    } else if failed {
        Err("Save the file before sharing it")
    } else {
        Ok(())
    }
}

fn snapshot(folder: &Path, pixels: &Bitmap) -> std::io::Result<Snapshot> {
    let png = snip_output::encode_png(pixels);
    Snapshot::picture(folder, &png)
}

pub(crate) fn picture(
    data: &Path,
    input: crate::editor_window::SaveInput,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> Result<Job, &'static str> {
    picture_with(data, move |_| input.bitmap(), wake, Prepared::from_snapshot)
}

pub(crate) fn picture_with(
    data: &Path,
    bitmap: impl FnOnce(&dyn Fn() -> bool) -> Option<Arc<Bitmap>> + Send + 'static,
    wake: snip_win::Wake,
    prepare: impl FnOnce(Snapshot) -> Result<Prepared, snip_win::WinError> + Send + 'static,
) -> Result<Job, &'static str> {
    let folder = snip_ipc::temporary_recordings_folder(data);
    let work = crate::app::CountedWork::picture();
    Job::start(wake, move |cancelled| {
        let _work = work;
        if cancelled() {
            return Err(snip_win::WinError::new(
                share::FAILED,
                windows::Win32::Foundation::E_ABORT.0,
            ));
        }
        let pixels = bitmap(cancelled).filter(|_| !cancelled()).ok_or_else(|| {
            snip_win::WinError::new(share::FAILED, windows::Win32::Foundation::E_FAIL.0)
        })?;
        let copy = snapshot(&folder, &pixels).map_err(|_| {
            snip_win::WinError::new(share::FAILED, windows::Win32::Foundation::E_FAIL.0)
        })?;
        if cancelled() {
            return Err(snip_win::WinError::new(
                share::FAILED,
                windows::Win32::Foundation::E_ABORT.0,
            ));
        }
        prepare(copy)
    })
    .map_err(|_| share::FAILED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_geometry::Size;
    use std::fs;

    #[test]
    fn only_a_finished_success_is_shareable() {
        for saving in [false, true] {
            for failed in [false, true] {
                assert_eq!(can_share(saving, failed).is_ok(), !saving && !failed);
            }
        }
    }

    #[test]
    fn receiver_gets_only_the_flattened_pixels_and_no_failed_write()
    -> Result<(), Box<dyn std::error::Error>> {
        use snip_draw::{Document, Object, Redaction};
        use snip_geometry::{Point, Rect, RectF, Region};
        use snip_render::{Backend, Renderer, flatten};
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("share-{}", std::process::id()));
        let mut base = Bitmap::new(Size { w: 48, h: 16 });
        base.bgra.fill(255);
        let mut doc = Document::new(base.size);
        doc.add(Object::Redaction(Redaction {
            rect: RectF {
                left: 16.,
                top: 0.,
                right: 32.,
                bottom: 16.,
            },
        }));
        let renderer = Renderer::new(Backend::Software)?;
        let area = Region::Rect(Rect {
            left: 0,
            top: 0,
            right: 48,
            bottom: 16,
        });
        let pixels = flatten(&renderer, &base, &doc, Point { x: 0, y: 0 }, &area)?;
        let centre = (8 * 48 + 24) * 4;
        assert_eq!(&pixels.bgra[centre..centre + 4], &[0, 0, 0, 255]);
        assert_eq!(&pixels.bgra[..4], &[255; 4]);
        assert_ne!(pixels, base);
        let copy = snapshot(&dir, &pixels)?;
        let bytes = fs::read(copy.path())?;
        assert_eq!(
            snip_output::encode::decode_png(&bytes),
            Some(pixels.clone())
        );
        assert!(snapshot(copy.path(), &pixels).is_err());
        assert!(snapshot(&dir, &Bitmap::new(Size { w: 0, h: 0 })).is_err());
        drop(copy);
        assert_eq!(fs::read_dir(&dir)?.count(), 0);
        fs::remove_dir(dir)?;
        Ok(())
    }
}
