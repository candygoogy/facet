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
    pixels: Arc<Bitmap>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> Result<Job, &'static str> {
    let folder = snip_ipc::temporary_recordings_folder(data);
    let work = crate::app::CountedWork::picture();
    Job::start(wake, move |cancelled| {
        let _work = work;
        let copy = snapshot(&folder, &pixels).map_err(|_| {
            snip_win::WinError::new(share::FAILED, windows::Win32::Foundation::E_FAIL.0)
        })?;
        if cancelled() {
            return Err(snip_win::WinError::new(
                share::FAILED,
                windows::Win32::Foundation::E_ABORT.0,
            ));
        }
        Prepared::from_snapshot(copy)
    })
    .map_err(|_| share::FAILED)
}

/// Place Share on the existing action row. The outside edges, height,
/// status, artwork, close and folder positions are unchanged. Supply the
/// dedicated Share action so focus, names, clicks and motion use one layout.
pub fn place_preview(
    layout: &mut snip_render::PreviewLayout,
    note: &snip_render::PreviewNote,
    action: snip_render::PreviewAction,
) {
    use snip_render::{PreviewAction, PreviewButton, PreviewNote};
    if matches!(
        note,
        PreviewNote::SaveFailed { .. } | PreviewNote::ClipMessage(_)
    ) || layout.buttons.iter().any(|b| b.action == action)
    {
        return;
    }
    let buttons = &mut layout.buttons;
    let gap = snip_geometry::dip_to_px(8., layout.scale_percent);
    let clip = matches!(note, PreviewNote::ClipSaved { .. });
    let mut rect;
    let at;
    if clip {
        let [open, copy, ..] = &mut buttons[..] else {
            return;
        };
        if open.action != PreviewAction::Open || copy.action != PreviewAction::Copy {
            return;
        }
        rect = copy.rect;
        rect.left = rect.right - (rect.bottom - rect.top);
        copy.rect.right = rect.left - gap;
        open.rect.right = (open.rect.left + copy.rect.right - gap) / 2;
        copy.rect.left = open.rect.right + gap;
        at = 2;
    } else {
        let [open] = &mut buttons[..] else { return };
        rect = open.rect;
        open.rect.right = (rect.left + rect.right - gap) / 2;
        rect.left = open.rect.right + gap;
        at = 1;
    }
    buttons.insert(
        at,
        PreviewButton {
            action,
            rect,
            accent: false,
            label: share::LABEL,
            glyph: Some(share::GLYPH),
            icon_only: clip,
        },
    );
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
