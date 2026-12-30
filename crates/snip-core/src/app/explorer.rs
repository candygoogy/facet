//! Explicit Explorer requests. These are menu actions, so pausing the
//! keyboard shortcuts does not pause them.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Instant;

use snip_geometry::Rect;
use snip_ipc::OpenFailure;
use snip_render::{ToastKind, ToastSays};
use snip_win::open_with::{Media, media};
use snip_win::share::Clip;
use snip_win::taskbar::Task;
use snip_win::transfer_file::document_path;

use super::{App, Start, UiWindow};
use crate::open_picture::{OPEN_BUSY, OpenedPicture, finish_cold_open, read_picture_file};

struct Document {
    path: PathBuf,
    near: Rect,
}

enum Opened {
    Picture(Result<OpenedPicture, OpenFailure>),
    Problem(&'static str),
}

// Explorer starts one process per selection. Never race those decodes
// against each other or queue more than one decoded bitmap in the mailbox.
#[derive(Default)]
struct Queue<T> {
    active: bool,
    waiting: VecDeque<T>,
}

impl<T> Queue<T> {
    fn push(&mut self, item: T) -> Result<Option<T>, &'static str> {
        if !self.active {
            self.active = true;
            return Ok(Some(item));
        }
        if self.waiting.len() >= 32 {
            return Err(OPEN_BUSY);
        }
        self.waiting.push_back(item);
        Ok(None)
    }

    fn next(&mut self) -> Option<T> {
        let next = self.waiting.pop_front();
        self.active = next.is_some();
        next
    }
}

thread_local! {
    static FILES: RefCell<Queue<Document>> = const {
        RefCell::new(Queue { active: false, waiting: VecDeque::new() })
    };
}

fn prepare(path: &Path) -> Opened {
    if !document_path(path) {
        return Opened::Problem("Choose a picture and check the drive is connected");
    }
    match media(path) {
        Some(Media::Picture) => Opened::Picture(read_picture_file(path)),
        Some(Media::Clip) | None => Opened::Problem("Facet can’t open this kind of file"),
    }
}

impl App {
    pub(super) fn accepting_shell(&self) -> Result<(), &'static str> {
        if self.quit || self.unsaved_round.as_ref().is_some_and(|round| round.quit) {
            Err("Facet is closing. Try again in a moment")
        } else {
            Ok(())
        }
    }

    /// Accept one explicit Open with request, on Core's UI thread. Report a
    /// refusal to the launching process, which still owns foreground rights.
    pub fn open_from_shell(
        &mut self,
        path: PathBuf,
        external: fn(&mut App, PathBuf) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        self.accepting_shell()?;
        // External clips go to the helper's read-only entry point. They
        // never queue behind picture decodes or use the recording command.
        if media(&path) == Some(Media::Clip) {
            return external(self, path);
        }
        let near = snip_win::active_window_area().unwrap_or_else(|| self.toast_area());
        if let Some(first) = FILES.with_borrow_mut(|q| q.push(Document { path, near }))? {
            self.start_document(first);
        }
        Ok(())
    }

    fn start_document(&mut self, item: Document) {
        let Document { path, near } = item;
        self.show_toast(near, ToastSays::Say(ToastKind::Note, "Opening picture…"));
        let result = self.spawn_picture(
            "facet-open-document",
            move || snip_win::catch_panic(|| prepare(&path)).unwrap_or(Opened::Problem(OPEN_BUSY)),
            move |app, result| app.finish_document(near, result),
        );
        if result.is_err() {
            self.finish_document(near, Opened::Problem(OPEN_BUSY));
        }
    }

    fn finish_document(&mut self, near: Rect, opened: Opened) {
        let result = self.accepting_shell().and_then(|()| match opened {
            Opened::Picture(decoded) => finish_cold_open(decoded, |(pixels, source)| {
                self.open_editor_while(pixels, None, Some(near), source, &|| true)
            }),
            Opened::Problem(line) => Err(line),
        });
        if let Err(line) = result {
            self.show_toast(near, ToastSays::Say(ToastKind::Problem, line));
        }
        let next = FILES.with_borrow_mut(|queue| {
            if self.accepting_shell().is_err() {
                queue.waiting.clear();
            }
            queue.next()
        });
        if let Some(item) = next {
            self.start_document(item);
        }
    }

    /// The launch waits for the taskbar to settle before calling or forwarding this.
    pub fn task_from_shell(&mut self, task: Task) -> Result<(), &'static str> {
        self.accepting_shell()?;
        if task == Task::Settings {
            return (self.ui)(UiWindow::Settings).map_err(|_| "Couldn’t open Settings");
        }
        if self.busy() {
            return Err("Finish the current capture first");
        }
        match task {
            Task::Screenshot => self.request_screenshot(None, None),
            Task::Recording => self.record_request(None)?,
            Task::Colour => {
                self.trigger_at = Some(Instant::now());
                self.hook_ms = None;
                self.capture(Start::ColorPicker);
            }
            Task::Settings => {}
        }
        Ok(())
    }
}

impl App {
    fn current_card(&self, id: u64, clip: bool) -> bool {
        if clip {
            matches!(&self.clip_card, Some((shown, snip_render::PreviewNote::ClipSaved { .. })) if *shown == id)
        } else {
            self.clip_card.is_none()
                && self
                    .last
                    .as_ref()
                    .is_some_and(|last| last.id == id && last.preview_open)
        }
    }

    pub(super) fn begin_card_share(&mut self, id: u64, clip: bool) {
        use snip_win::share::{FAILED, PREPARING};
        let Some(card) = self
            .preview
            .as_ref()
            .filter(|_| self.current_card(id, clip))
        else {
            return;
        };
        let area = card.share_area();
        let handle = self.handle();
        let wake = std::sync::Arc::new(move || {
            handle.post(move |app| {
                let Some(card) = app.preview.as_ref().filter(|_| app.current_card(id, clip)) else {
                    return;
                };
                if app.accepting_shell().is_err() {
                    card.set_share(None);
                    return;
                }
                // A save can start or fail before the worker hands its
                // result back. Never fall back to an earlier file.
                if !clip
                    && let Some(last) = &app.last
                    && let Err(why) =
                        crate::sharing::can_share(last.saving, last.save_failed.is_some())
                {
                    card.set_share(None);
                    app.show_toast(area, ToastSays::Say(ToastKind::Problem, why));
                } else if card.poll_share().is_err() {
                    app.show_toast(area, ToastSays::Say(ToastKind::Problem, FAILED));
                }
            });
        });
        let (job, says) = match self.share_preview(id, clip, wake) {
            Ok(job) => (Some(job), ToastSays::Say(ToastKind::Note, PREPARING)),
            Err(why) => (None, ToastSays::Say(ToastKind::Problem, why)),
        };
        card.set_share(job);
        self.show_toast(area, says);
    }

    /// A preview Share is non-terminal. Keep the card alive while the
    /// request is in flight and never use a different capture's pixels.
    fn share_preview(
        &self,
        id: u64,
        clip: bool,
        wake: std::sync::Arc<dyn Fn() + Send + Sync>,
    ) -> Result<snip_win::share::Job, &'static str> {
        use snip_win::share::{FAILED, Job, Prepared};
        self.accepting_shell()?;
        if clip {
            let (_, path) = self.clips.iter().find(|(i, _)| *i == id).ok_or(FAILED)?;
            let expected = self.offer_identity(id);
            let temp = snip_ipc::temporary_recordings_folder(&self.data_dir);
            let folder = self.settings.recording.folder.clone();
            let path = path.clone();
            let temporary = snip_ipc::is_temporary_clip(&path, &self.data_dir);
            let work = super::CountedWork::picture();
            return Job::start(wake, move |cancelled| {
                let _work = work;
                let allowed = temporary
                    || snip_win::recordings_path(&folder)
                        .is_ok_and(|root| snip_ipc::clip_path_allowed(&path, &root));
                share_clip(path, allowed, expected.as_deref(), |state| {
                    Prepared::clip(&temp, state, cancelled)
                })
            })
            .map_err(|_| FAILED);
        }
        let last = self.last.as_ref().ok_or(FAILED)?;
        crate::sharing::can_share(last.saving, last.save_failed.is_some())?;
        crate::sharing::picture(
            &self.data_dir,
            super::SaveInput::Ready(last.bitmap.clone()),
            wake,
        )
    }
}

fn share_clip<T>(
    path: PathBuf,
    allowed: bool,
    expected: Option<&str>,
    prepare: impl FnOnce(Clip) -> T,
) -> T {
    // Keep the verified source at its name until Share has taken its
    // own read lock and copied the file. The picker only sees that copy.
    let held = expected
        .filter(|_| allowed)
        .and_then(|id| crate::record_flow::hold_offer(&path, id, false));
    let state = if allowed && (expected.is_none() || held.is_some()) {
        Clip::Ready(path)
    } else {
        Clip::Failed
    };
    prepare(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_quit_card_shares_only_the_offered_file() -> std::io::Result<()> {
        use snip_win::transfer_file::{Snapshot, identity};
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join("target/tmp")
            .join(format!("share-offer-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let path = dir.join("Screen Recording 2026-12-30 131342.mp4");
        let old = dir.join("original.mp4");
        let bytes = b"\0\0\0\x0cftypisom\0\0\0\x0cmoovhead\0\0\0\x0cmdatdata";
        fs::write(&path, bytes)?;
        let id = identity::recording_id(&fs::File::open(&path)?)?.unwrap();
        fs::rename(&path, &old)?;
        fs::copy(&old, &path)?;
        let offered = |state| matches!(state, Clip::Ready(_));
        assert!(!share_clip(path.clone(), true, Some(&id), offered));
        assert!(!share_clip(path.clone(), false, None, offered));
        assert!(share_clip(path.clone(), true, None, offered));
        fs::remove_file(&path)?;
        fs::rename(&old, &path)?;
        let copy = share_clip(path.clone(), true, Some(&id), |state| {
            let Clip::Ready(source) = state else {
                panic!("original refused")
            };
            assert!(fs::rename(&source, &old).is_err());
            Snapshot::clip(&dir, &source, &|| false)
        })?;
        fs::rename(&path, &old)?;
        assert_eq!(fs::read(copy.path())?, bytes);
        drop(copy);
        assert_eq!(fs::read(old)?, bytes);
        fs::remove_dir_all(dir)
    }

    #[test]
    fn a_multi_selection_starts_one_at_a_time_and_recovers_after_a_failure() {
        let mut queue = Queue::default();
        assert_eq!(queue.push(0), Ok(Some(0)));
        for i in 1..=32 {
            assert_eq!(queue.push(i), Ok(None));
        }
        assert!(queue.push(33).is_err());
        for i in 1..=32 {
            assert_eq!(queue.next(), Some(i));
        }
        assert_eq!(queue.next(), None);
        assert_eq!(queue.push(34), Ok(Some(34)));
    }

    #[test]
    fn open_from_shell_uses_the_decoder_and_keeps_bad_inputs_out_of_the_player()
    -> std::io::Result<()> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("open-doc-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let dir = dir.canonicalize()?;
        let png = dir.join("Città 画像.PNG");
        let mut image = snip_geometry::Bitmap::new(snip_geometry::Size { w: 2, h: 2 });
        image.bgra.fill(255);
        fs::write(&png, snip_output::encode_png(&image))?;
        assert!(matches!(prepare(&png), Opened::Picture(Ok((b, _))) if *b == image));
        fs::write(&png, b"broken")?;
        assert!(matches!(prepare(&png), Opened::Picture(Err(_))));
        fs::remove_file(&png)?;
        assert!(matches!(
            prepare(&png),
            Opened::Picture(Err(OpenFailure::NotFound))
        ));
        let mp4 = dir.join("clip.mp4");
        fs::write(&mp4, b"not a clip")?;
        assert!(matches!(prepare(&mp4), Opened::Problem(_)));
        fs::remove_file(mp4)?;
        fs::remove_dir(dir)
    }
}
