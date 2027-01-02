mod administrator_keys;
mod full_screen;
mod recovery;

use super::*;
use windows::Win32::UI::WindowsAndMessaging::{
    PBT_APMSUSPEND, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK,
};

mod captures;
mod closing;
mod files;
mod keys;
mod recordings;
mod settings;

fn mic(value: bool) -> AudioChanges {
    AudioChanges {
        microphone: Some(AudioChoice::now(value)),
        system_sound: None,
    }
}

fn closed(id: u64, saving: bool) -> ClosedCapture {
    ClosedCapture {
        saving,
        ..ClosedCapture::new(id, Rect::default())
    }
}

/// A stand-in for a hook's two switches.
#[derive(Default)]
pub(super) struct FakeRouting {
    keys: Cell<bool>,
    escape: Cell<bool>,
}

impl RouteKeys for FakeRouting {
    fn set(&self, on: bool) {
        self.keys.set(on);
    }

    fn set_escape_only(&self, on: bool) {
        self.escape.set(on);
    }
}

fn screenshots(preview: bool, preview_errors: bool) -> Screenshots {
    Screenshots {
        preview,
        preview_errors,
        ..Screenshots::default()
    }
}

fn monitor(id: u32, left: i32, right: i32, bottom: i32) -> snip_geometry::Monitor {
    snip_geometry::Monitor {
        id: snip_geometry::MonitorId(id),
        bounds: Rect {
            left,
            top: 0,
            right,
            bottom,
        },
        scale_percent: 100,
        hdr: false,
    }
}

fn single_monitor_layout() -> (Rect, Layout) {
    let display = monitor(1, 0, 640, 360);
    (display.bounds, Layout::new(vec![display]).unwrap())
}

fn blur_doc(rect: snip_geometry::RectF) -> Document {
    let mut d = Document::new(snip_geometry::Size { w: 4000, h: 3000 });
    d.add(snip_draw::Object::Blur(snip_draw::Blur {
        rect,
        look: snip_draw::BlurLook::Blur,
        strength: 5,
    }));
    d
}

fn rf(left: f32, top: f32, right: f32, bottom: f32) -> snip_geometry::RectF {
    snip_geometry::RectF {
        left,
        top,
        right,
        bottom,
    }
}

fn filled(w: u32, h: u32, px: [u8; 4]) -> Bitmap {
    let mut b = Bitmap::new(snip_geometry::Size { w, h });
    for c in b.bgra.as_chunks_mut::<4>().0 {
        *c = px;
    }
    b
}

fn check(
    state: snip_win::NotificationState,
    covers: bool,
    hidden: bool,
    clipped: bool,
) -> FullScreenCheck {
    FullScreenCheck {
        state,
        covers_monitor: covers,
        pointer_hidden: hidden,
        pointer_clipped: clipped,
        non_game_app: false,
        foreground: Some(0x1234),
        monitor: Some(Rect {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        }),
    }
}

/// Only a path. Each test decides if Core starts with a missing or populated folder.
fn app_test_path(tag: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("snip-core-{tag}-{}", std::process::id()))
}

fn headless_app(dir: &Path) -> App {
    let options = Options::headless(Box::new(Values::default()));
    App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap()
}

/// The window tests supply their own pictures and stand-ins for system services.
fn overlay_options() -> Options {
    Options {
        keys: false,
        windows: true,
        store: Box::new(Values::default()),
        system_changes: false,
        freeze: Box::new(|_, _, _, _| Err(CaptureError::Unsupported)),
        tray: Box::new(|_, _| Err(WinError::new("tray: none in this test", 1))),
        ran_before: false,
        first_run_page: false,
        ui: Box::new(|_| Ok(())),
        notifier: no_notifier(),
        video: Box::new(|_| Err(WinError::new("facet-video: none in this test", 1))),
        core_pipe: String::new(),
        reveal: Box::new(|_| {}),
        copy_file: Box::new(|_, done| done(Ok(()))),
        display_hold: Box::new(|_| {}),
        full_screen_check: no_full_screen,
        session_locked: || Some(false),
        session_notices: snip_win::register_session_notices,
    }
}

fn app_with_hidden_overlay(dir: &Path) -> App {
    let mut app = headless_app(dir);
    let layout = Layout::new(vec![monitor(1, 0, 800, 600)]).unwrap();
    let mut overlay = Overlay::prepare(&layout).unwrap();
    overlay.hide_for_tests();
    app.overlay = Some(overlay);
    app
}

/// The last capture as `on_read` makes it, auto-saved or not.
fn capture(auto_save: bool) -> LastCapture {
    LastCapture::new(
        1,
        Arc::new(Bitmap::new(snip_geometry::Size { w: 1, h: 1 })),
        false,
        auto_save,
        true,
    )
}

/// Windows settings kept in memory.
#[derive(Default)]
struct Values(std::collections::HashMap<(String, String), String>);

impl Store for Values {
    fn read(&self, key: &str, value: &str) -> Option<String> {
        self.0.get(&(key.to_owned(), value.to_owned())).cloned()
    }
    fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
        let k = (key.to_owned(), value.to_owned());
        match data {
            Some(d) => self.0.insert(k, d.to_owned()),
            None => self.0.remove(&k),
        };
    }
}

fn hidden_editor(edited: bool) -> Editor {
    let editor = Editor::open_with(
        Arc::new(Bitmap::new(snip_geometry::Size { w: 200, h: 100 })),
        None,
        EditorOptions {
            show: false,
            auto_copy: false,
            ..EditorOptions::default()
        },
    )
    .unwrap();
    if edited {
        editor.mark_modified_for_tests();
    }
    editor
}

fn disk_full() -> SaveOutcome {
    SaveOutcome::NeedsOtherFolder {
        kind: SaveFailure::DiskFull,
        reason: "disk full".into(),
        stage: snip_output::SaveStage::Write,
        code: None,
    }
}

/// Drive real readback, copy replies and card delivery. The test takes each save
/// job off the queue and decides when the worker or Windows answers.
struct SaveProbe {
    app: App,
    renderer: Renderer,
    jobs: Receiver<(SaveJob, CountedWork)>,
    notices: Receiver<Notice>,
    withdrawn: Receiver<u64>,
    toasts: Receiver<ToastSays>,
    cards: Receiver<(u64, PreviewNote)>,
    dir: PathBuf,
}

impl SaveProbe {
    fn new() -> Self {
        struct Inbox(Sender<Notice>, Sender<u64>);
        impl Notifier for Inbox {
            fn available(&self) -> bool {
                true
            }
            fn show(&mut self, n: Notice) {
                self.0.send(n).unwrap();
            }
            fn withdraw(&mut self, id: u64) {
                self.1.send(id).unwrap();
            }
        }
        let dir = scratch_dir("save-probe");
        let mut app = headless_app(&dir);
        app.settings.screenshots = Screenshots {
            auto_save: true,
            folder: dir.to_string_lossy().into_owned(),
            sound: false,
            notification: Notification::Windows,
            ..screenshots(false, true)
        };
        app.copy_image = Box::new(|_, _, reply| {
            reply.send(Ok(()), Default::default());
            Default::default()
        });
        let (send, jobs) = mpsc::channel();
        app.saver = Some(SaveWorker {
            under_way: Arc::default(),
            jobs: Some(send),
            thread: None,
        });
        let (send, notices) = mpsc::channel();
        let (withdraw, withdrawn) = mpsc::channel();
        app.notifier = Some(Box::new(Inbox(send, withdraw)));
        let (send, cards) = mpsc::channel();
        app.test_cards = Some(send);
        let (send, toasts) = mpsc::channel();
        app.test_toast = Some(send);
        app.test_save_elsewhere = Some(dir.join("elsewhere.png"));
        Self {
            app,
            renderer: Renderer::new(snip_render::Backend::Software).unwrap(),
            jobs,
            notices,
            withdrawn,
            toasts,
            cards,
            dir,
        }
    }

    fn copy(&mut self, id: u64) -> std::sync::Weak<Bitmap> {
        self.deliver(id, CaptureOutput::Image, false)
    }

    fn deliver(&mut self, id: u64, output: CaptureOutput, pin: bool) -> std::sync::Weak<Bitmap> {
        if pin {
            self.app.pin_delivery = Some(PinId(id));
        } else if output == CaptureOutput::Image {
            self.app.instant_delivery = Some(InstantRequest::new(Some(23), id as u32));
        }
        self.start_copy(id, output);
        assert_eq!(
            self.app.stage,
            if pin {
                Stage::Idle
            } else {
                Stage::Answered(id, true)
            }
        );
        let job = self.jobs.try_recv().unwrap().0;
        assert_eq!(job.capture, id);
        let SavePicture::Encode(bitmap, _) = job.picture else {
            panic!("expected an automatic bitmap save");
        };
        self.app.show_waiting();
        self.app.show_waiting();
        Arc::downgrade(&bitmap)
    }

    fn start_copy(&mut self, id: u64, output: CaptureOutput) {
        self.start_drawn_copy(id, output, None);
    }

    fn start_drawn_copy(&mut self, id: u64, output: CaptureOutput, drawing: Option<Document>) {
        let layout = Layout::new(vec![monitor(1, 0, 32, 24)]).unwrap();
        let picture = filled(32, 24, [id as u8, 20, 30, 255]);
        let frozen = Frozen::from_pictures(&self.renderer.device(), &layout, &[picture]).unwrap();
        self.app.deliver(
            Region::Rect(layout.virtual_bounds()),
            drawing,
            output,
            CaptureSource {
                parts: None,
                frozen,
                read: None,
                attempt: Some(id),
            },
            true,
            true,
        );
        self.app.poll_reading(true);
        self.app.run_pending();
    }

    fn expect_first_error(&mut self) {
        self.app.show_waiting();
        self.app.show_waiting();
        assert!(
            matches!(
                self.cards.try_recv(),
                Ok((
                    1,
                    PreviewNote::SaveFailed {
                        kind: SaveFailure::DiskFull,
                        ..
                    }
                ))
            ),
            "capture 1 needs its own Save elsewhere card"
        );
        self.expect_no_more();
    }

    fn expect_no_more(&mut self) {
        self.app.show_waiting();
        assert!(self.cards.try_recv().is_err());
        assert!(self.notices.try_recv().is_err());
        assert!(self.app.toasts_said.is_empty());
    }
}

impl Drop for SaveProbe {
    fn drop(&mut self) {
        self.app.shutdown();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A fresh data folder for one test. It never has a `..` part: the recording job's
/// path checks refuse those, as they must for a real data folder.
fn scratch_dir(tag: &str) -> PathBuf {
    let base = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .ancestors()
                .nth(2)
                .expect("the crate sits two folders below the workspace")
                .join("target")
        });
    let dir = base.join("tmp").join(format!(
        "snip-core-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
