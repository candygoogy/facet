//! The editor owns the job. A cancellation guard in State can revoke its
//! pixels even when Windows dispatches an edit inside the picker call.

use super::*;
use snip_win::share::{self, CancelOnDrop, Job};

pub(super) struct Watch {
    revision: u64,
    _cancel: CancelOnDrop,
    restartable: bool,
}

#[cfg(test)]
pub(super) struct StandIn {
    files: std::sync::mpsc::Sender<snip_win::transfer_file::Snapshot>,
    woke: Option<std::sync::mpsc::Sender<()>>,
    gate: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
}

enum Source {
    Ready(SaveInput),
    Paint {
        backend: Backend,
        picture: Arc<Bitmap>,
        doc: snip_draw::Document,
        crop: Rect,
    },
}

impl Source {
    // All blocking read-back, frame composition and encoding belong on
    // the worker. Never send the window's renderer across threads.
    fn bitmap(self, cancelled: &dyn Fn() -> bool) -> Option<Arc<Bitmap>> {
        match self {
            Self::Ready(input) => input.bitmap(),
            Self::Paint {
                backend,
                picture,
                doc,
                crop,
            } => {
                let renderer = Renderer::new(backend).ok()?;
                if cancelled() || renderer.backend() != backend {
                    return None;
                }
                let image = renderer.image_of(&picture).ok()?;
                let flat = flatten_image(
                    &renderer,
                    &picture,
                    &image,
                    &doc,
                    Point::default(),
                    &Region::Rect(crop),
                )
                .ok()?;
                if cancelled() {
                    return None;
                }
                snip_render::frame::compose(flat, &doc, crop, doc.frame()).map(Arc::new)
            }
        }
    }
}

impl State {
    pub(super) fn request_share(&mut self) {
        self.markup.close_flyout();
        if self.share_watch.as_ref().is_some_and(|w| !w.restartable)
            || self.requests.contains(&EditorRequest::Share)
        {
            return;
        }
        self.finish_drag();
        self.requests.push(EditorRequest::Share);
    }

    fn shareable(&self) -> Result<(), &'static str> {
        if self.closed || self.closing || self.asking() || self.crop.is_some() {
            return Err(share::FAILED);
        }
        crate::sharing::can_share(self.saves_out != 0, self.failed_save)
    }

    fn share_current(&self, revision: u64) -> bool {
        self.shareable().is_ok()
            && self.markup.doc.revision() == revision
            && !self.markup.holds_tool()
            && !self.markup.label_modified()
            && !self.dragging_light()
    }

    // Undo may restore the old revision before a worker wakes. Revoke
    // permanently on the first change, even inside a nested message loop.
    pub(super) fn invalidate_share(&mut self) {
        if let Some(watch) = &self.share_watch
            && !self.share_current(watch.revision)
        {
            self.stop_share();
        }
    }

    pub(super) fn stop_share(&mut self) {
        if self.share_watch.is_some() {
            self.clear_share();
            self.requests.push(EditorRequest::PollShare);
        }
    }

    fn clear_share(&mut self) {
        if self.share_watch.take().is_some()
            && self
                .toast
                .as_ref()
                .is_some_and(|t| t.text == share::PREPARING)
        {
            self.dismiss_toast();
        }
    }

    // Reuse Save's immutable inputs when ready. Save can also wait for
    // painted rows or a pending automatic copy, which Share must never do.
    fn share_source(&mut self) -> Option<Source> {
        #[cfg(test)]
        if self.fail_flatten {
            return None;
        }
        let doc = &self.markup.doc;
        let revision = doc.revision();
        let ready = if doc.frame().is_some() {
            self.frame_input(RowRead::Ready, None)
        } else if uses_original_pixels(doc) {
            Some(SaveInput::Ready(self.picture.clone()))
        } else if doc.picture_change() == snip_draw::PictureChange::Crop {
            let rows = snip_output::save::EditedPicture::new(
                self.picture.clone(),
                doc.crop()?,
                Vec::new(),
            )?;
            Some(SaveInput::Rows(Arc::new(rows)))
        } else {
            self.shared_output.for_save(revision).or_else(|| {
                self.painted_rows(revision, RowRead::Ready)
                    .map(SaveInput::Rows)
            })
        };
        Some(ready.map(Source::Ready).unwrap_or_else(|| Source::Paint {
            backend: self.renderer.backend(),
            picture: self.picture.clone(),
            doc: self.markup.doc.copy_for_painting(),
            crop: self.markup.doc.crop().unwrap_or_else(|| self.full()),
        }))
    }

    fn start_share(&mut self, data: &Path) -> Result<(u64, Job), &'static str> {
        self.shareable()?;
        self.end_press();
        let source = self.share_source().ok_or(share::FAILED)?;
        let name = self.transfer_name();
        let revision = self.markup.doc.revision();
        let answers = self.answers.clone();
        let owner = self.hwnd.0 as isize;
        let wake = Arc::new(move || answers.wake(owner));
        let bitmap = move |cancelled: &dyn Fn() -> bool| source.bitmap(cancelled);
        #[cfg(test)]
        if let Some(receiver) = &mut self.share_receiver {
            let files = receiver.files.clone();
            let gate = receiver.gate.take();
            let woke = receiver.woke.take();
            let job = crate::sharing::picture_with(
                data,
                name,
                move |cancelled| {
                    if let Some((entered, gate)) = gate {
                        entered.send(()).ok()?;
                        gate.recv_timeout(Duration::from_secs(5)).ok()?;
                    }
                    if cancelled() {
                        return None;
                    }
                    bitmap(cancelled)
                },
                Arc::new(move || {
                    wake();
                    if let Some(woke) = &woke {
                        let _ = woke.send(());
                    }
                }),
                move |copy| {
                    let _ = files.send(copy);
                    Err(WinError::new(
                        share::FAILED,
                        windows::Win32::Foundation::E_FAIL.0,
                    ))
                },
            )?;
            return Ok((revision, job));
        }
        let job =
            crate::sharing::picture_with(data, name, bitmap, wake, share::Prepared::from_snapshot)?;
        Ok((revision, job))
    }
}

impl Editor {
    pub(crate) fn cancel_share(&mut self) {
        if self.share.is_some() {
            self.state.borrow_mut().clear_share();
            // Unregister outside the State borrow. COM may pump messages.
            self.share = None;
        }
    }

    pub(crate) fn share_failed(&self, why: &'static str) {
        let mut state = self.state.borrow_mut();
        if !state.closed && !state.closing {
            state.show_toast(ToastKind::Problem, why.into());
            state.schedule();
        }
    }

    pub(crate) fn share_picture(&mut self, data: &Path) {
        if let Some((revision, job)) = self.share.as_deref()
            && self.share_is_current(*revision)
            && !job.can_restart()
        {
            return;
        }
        self.cancel_share();
        let mut state = self.state.borrow_mut();
        match state.start_share(data) {
            Ok((revision, job)) => {
                state.share_watch = Some(Watch {
                    revision,
                    _cancel: job.cancel_on_drop(),
                    restartable: false,
                });
                self.share = Some(Box::new((revision, job)));
                state.show_toast(ToastKind::Note, share::PREPARING.into());
                state.schedule();
            }
            Err(why) => {
                drop(state);
                self.share_failed(why);
            }
        }
    }

    fn share_is_current(&self, drawing: u64) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|state| state.share_watch.is_some() && state.share_current(drawing))
    }

    pub(crate) fn poll_share(&mut self) {
        let Some(mut pending) = self.share.take() else {
            return;
        };
        let (revision, job) = &mut *pending;
        if !self.share_is_current(*revision) {
            self.state.borrow_mut().clear_share();
            return;
        }
        let result = job.poll(self.hwnd());
        // A nested edit or close has priority over the picker's reply.
        if !self.share_is_current(*revision) || job.finished() {
            self.state.borrow_mut().clear_share();
        } else if result.is_err() {
            self.state.borrow_mut().clear_share();
            self.share_failed(share::FAILED);
        } else {
            if let Some(watch) = &mut self.state.borrow_mut().share_watch {
                watch.restartable = job.can_restart();
            }
            self.share = Some(pending);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uia::{self, Group, Key, Role};
    use snip_draw::{
        Object, Redaction,
        frame::{Background, Frame},
        spotlight::{Light, Spotlight},
    };
    use snip_geometry::frame::Shape;
    use snip_win::transfer_file::Snapshot;
    use std::fs;
    use std::sync::mpsc::{self, Receiver};
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT, VK_SPACE, VK_TAB};

    fn editor() -> (Editor, Receiver<Snapshot>) {
        let mut picture = Bitmap::new(Size { w: 144, h: 100 });
        picture.bgra.fill(255);
        let editor = Editor::open_with(
            Arc::new(picture),
            None,
            EditorOptions {
                show: false,
                auto_copy: false,
                acrylic: Some(false),
                animations: Some(false),
                renderer: Some(Rc::new(Renderer::new(Backend::Software).unwrap())),
                ..EditorOptions::default()
            },
        )
        .unwrap();
        let (send, received) = mpsc::channel();
        editor.state.borrow_mut().share_receiver = Some(StandIn {
            files: send,
            woke: None,
            gate: None,
        });
        (editor, received)
    }

    fn pause_share(e: &mut Editor, data: &Path) -> mpsc::Sender<()> {
        let (entered, ready) = mpsc::channel();
        let (resume, gate) = mpsc::channel();
        e.state.borrow_mut().share_receiver.as_mut().unwrap().gate = Some((entered, gate));
        e.share_picture(data);
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        resume
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn frame(space: u8) -> Frame {
        Frame {
            shape: Shape {
                space,
                corners: 0,
                shadow: 0,
                ..Shape::default()
            },
            background: Background::Colour([10, 20, 30]),
        }
    }

    fn spot(dim: u8) -> Spotlight {
        Spotlight {
            lights: vec![Light {
                rect: rect(32, 20, 104, 80),
                part: None,
            }],
            dim,
            blur: 0,
        }
    }

    fn redact(doc: &mut snip_draw::Document) {
        doc.add(Object::Redaction(Redaction {
            rect: rect(56, 38, 88, 62).into(),
        }));
    }

    #[test]
    fn receiver_gets_only_the_saved_framed_spotlit_redacted_crop_once() {
        let (mut e, received) = editor();
        let data = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("editor-share-{}", std::process::id()));
        fs::create_dir_all(&data).unwrap();
        let saved = data.join("saved.png");
        {
            let mut s = e.state.borrow_mut();
            s.framing = Some(Default::default());
            let doc = &mut s.markup.doc;
            assert!(doc.set_crop(Some(rect(8, 6, 136, 94))));
            assert!(doc.set_frame(Some(frame(8))));
            assert!(doc.set_spotlight(spot(60), false));
            redact(doc);
            assert!(s.save_to(saved.clone(), ImageFormat::Png, Saving::Wait));
            s.click_toolbar(ControlId::Share, false);
            s.click_toolbar(ControlId::Share, false);
        }
        assert_eq!(e.take_requests(), [EditorRequest::Share]);
        let (woke, wake) = mpsc::channel();
        e.state.borrow_mut().share_receiver.as_mut().unwrap().woke = Some(woke);
        let resume = pause_share(&mut e, &data);
        assert_eq!(e.toast().as_deref(), Some(share::PREPARING));
        e.state.borrow_mut().click_toolbar(ControlId::Share, false);
        assert!(e.take_requests().is_empty());
        e.share_picture(&data);
        resume.send(()).unwrap();
        wake.recv_timeout(Duration::from_secs(5)).unwrap();
        let _ = e
            .state
            .borrow_mut()
            .handle(WM_EDITOR_WAKE, WPARAM(0), LPARAM(0));
        assert_eq!(e.take_requests(), [EditorRequest::PollShare]);
        e.poll_share();
        assert!(e.share.is_none());
        // The stand-in receives the real file, then reports a picker failure.
        assert_eq!(e.toast().as_deref(), Some(share::FAILED));
        let copy = received.try_recv().unwrap();
        assert!(received.try_recv().is_err());
        let decode =
            |path: &Path| snip_output::encode::decode_png(&fs::read(path).unwrap()).unwrap();
        assert_eq!(copy.path().file_name(), saved.file_name());
        let got = decode(copy.path());
        assert_eq!(got, decode(&saved));
        assert_eq!(got.size, Size { w: 144, h: 104 });
        assert_eq!(got.pixel(1, 1), Some([30, 20, 10, 255]));
        assert_eq!(got.pixel(40, 42), Some([255; 4]));
        assert_eq!(got.pixel(20, 16), Some([102, 102, 102, 255]));
        assert_eq!(got.pixel(65, 52), Some([0, 0, 0, 255]));
        drop(copy);
        fs::remove_file(saved).unwrap();
        fs::remove_dir(snip_ipc::temporary_recordings_folder(&data)).unwrap();
        fs::remove_dir(data).unwrap();
    }

    #[test]
    fn an_edit_during_preparation_cancels_even_if_undo_restores_the_revision() {
        let (mut e, received) = editor();
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
        e.state.borrow_mut().framing = Some(Default::default());
        let mut edit = |change: fn(&mut snip_draw::Document)| {
            let revision = e.state.borrow().markup.doc.revision();
            let resume = pause_share(&mut e, &data);
            {
                let mut s = e.state.borrow_mut();
                change(&mut s.markup.doc);
                assert_ne!(s.markup.doc.revision(), revision);
                s.after_message();
                assert!(s.share_watch.is_none());
            }
            assert!(!e.share_is_current(revision));
            e.poll_share();
            resume.send(()).unwrap();
            assert!(e.share.is_none());
            assert!(received.try_recv().is_err());
        };
        edit(redact);
        edit(|d| assert!(d.set_crop(Some(rect(8, 6, 136, 94)))));
        edit(|d| assert!(d.set_frame(Some(frame(8)))));
        edit(|d| assert!(d.set_frame(Some(frame(12)))));
        edit(|d| assert!(d.set_spotlight(spot(60), false)));
        edit(|d| assert!(d.set_spotlight(spot(70), true)));
        edit(|d| assert!(d.set_spotlight(Spotlight::default(), false)));
        edit(|d| assert!(d.set_frame(None)));
        edit(|d| assert!(d.undo()));
        edit(|d| assert!(d.redo()));
        edit(|d| assert!(d.set_crop(None)));

        let resume = pause_share(&mut e, &data);
        let revision = e.state.borrow().markup.doc.revision();
        {
            let mut s = e.state.borrow_mut();
            assert!(s.markup.doc.set_frame(Some(frame(8))));
            s.after_message();
            assert!(s.markup.doc.undo());
            assert_eq!(s.markup.doc.revision(), revision);
        }
        assert!(!e.share_is_current(revision));
        e.poll_share();
        assert!(e.share.is_none());
        resume.send(()).unwrap();
        e.state.borrow_mut().share_receiver = None;
        assert!(matches!(
            received.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn a_failed_flatten_never_substitutes_the_original() {
        let (mut e, received) = editor();
        {
            let mut s = e.state.borrow_mut();
            redact(&mut s.markup.doc);
            s.fail_flatten = true;
        }
        e.share_picture(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp"));
        assert!(e.share.is_none());
        assert_eq!(e.toast().as_deref(), Some(share::FAILED));
        assert!(received.try_recv().is_err());
    }

    #[test]
    fn closing_or_replacing_the_editor_revokes_a_worker_in_flight() {
        for close in [true, false] {
            let (mut e, received) = editor();
            let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
            let resume = pause_share(&mut e, &data);
            if close {
                e.state.borrow_mut().close_now();
                assert_eq!(e.take_requests(), [EditorRequest::PollShare]);
                e.poll_share();
                assert!(e.share.is_none());
            }
            drop(e);
            resume.send(()).unwrap();
            assert!(matches!(
                received.recv_timeout(Duration::from_secs(5)),
                Err(mpsc::RecvTimeoutError::Disconnected)
            ));
        }
    }

    #[test]
    fn keyboard_and_uia_invoke_the_same_share_button() {
        let (e, _received) = editor();
        let mut s = e.state.borrow_mut();
        let press = |s: &mut State, vk| assert!(s.focus_key(vk, ArrowMods::default(), false));
        s.row_focus = Some(ControlId::Copy);
        press(&mut s, VK_TAB.0);
        assert_eq!(s.row_focus, Some(ControlId::Share));
        press(&mut s, VK_RIGHT.0);
        assert_eq!(s.row_focus, Some(ControlId::More));
        press(&mut s, VK_LEFT.0);
        assert_eq!(s.row_focus, Some(ControlId::Share));
        for vk in [VK_RETURN.0, VK_SPACE.0] {
            press(&mut s, vk);
            assert_eq!(std::mem::take(&mut s.requests), [EditorRequest::Share]);
        }
        let bar = s.markup.shown_toolbar().unwrap();
        let mut tree = uia::tree(&uia::Inputs {
            bar: None,
            toolbar: Some(bar),
            video: false,
            focus: s.row_focus,
            window: None,
        });
        tree.editor(bar, None, None, Point::default());
        let id = tree
            .find(Key::Control(Group::Toolbar, ControlId::Share))
            .unwrap();
        let element = &tree.elements[id];
        assert_eq!(element.role, Role::Button);
        assert_eq!(element.name, share::LABEL);
        assert!(element.enabled);
        assert_eq!(tree.focus, Some(id));
        let uid = element.uid;
        s.automation = Some(Default::default());
        s.automation.as_mut().unwrap().update(
            uia::View {
                tree,
                windows: Vec::new(),
                size: None,
                keyboard: false,
                video: None,
            },
            Instant::now(),
            false,
        );
        s.row_focus = None;
        s.automation_act(0, uid);
        assert_eq!(s.row_focus, Some(ControlId::Share));
        assert_eq!(s.requests, [EditorRequest::Share]);
    }
}
