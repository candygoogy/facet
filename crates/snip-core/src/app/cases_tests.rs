//! Focused headless edge-case tests for Frame and Spotlight in `app`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use snip_draw::frame::{Background, Frame};
use snip_geometry::frame::Shape as FrameShape;
use snip_geometry::{Point, PointF, Rect, Size};
use snip_output::ClipError;
use snip_render::ControlId;
use std::time::Duration;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
};

fn solid(w: u32, h: u32, bgra: [u8; 4]) -> Arc<Bitmap> {
    let mut b = Bitmap::new(Size { w, h });
    b.bgra.as_chunks_mut::<4>().0.fill(bgra);
    Arc::new(b)
}

fn lparam(p: Point) -> LPARAM {
    LPARAM((((p.y as u16 as u32) << 16) | (p.x as u16 as u32)) as isize)
}

fn send(e: &Editor, msg: u32, wp: usize, p: Point) {
    // SAFETY: sending mouse input directly to our own hidden test window on its thread.
    unsafe {
        SendMessageW(
            HWND(e.hwnd() as *mut core::ffi::c_void),
            msg,
            Some(WPARAM(wp)),
            Some(lparam(p)),
        )
    };
}

fn click(e: &Editor, id: ControlId) {
    let r = e.control_rect(id).unwrap();
    let p = Point {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    };
    send(e, WM_LBUTTONDOWN, 1, p);
    send(e, WM_LBUTTONUP, 0, p);
}

#[derive(Default)]
struct MemStore(std::collections::HashMap<(String, String), String>);

impl snip_win::Store for MemStore {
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

fn headless_app(dir: &Path) -> App {
    let options = Options::headless(Box::new(MemStore::default()));
    App::start_with(dir.join("settings.toml"), dir.join("data"), options).unwrap()
}

#[test]
fn busy_clipboard_png_file_copy_cleans_up_temp_file_for_framed_output() {
    let dir = crate::fixtures::test_dir("frame-busy-png-copy");
    let base = solid(80, 60, [100, 140, 180, 255]);
    let mut doc = snip_draw::Document::new(base.size);
    assert!(doc.set_frame(Some(Frame {
        shape: FrameShape::default(),
        background: Background::Colour([30, 60, 90]),
    })));
    let out = snip_render::frame::compose(
        base.as_ref().clone(),
        &doc,
        Rect {
            left: 0,
            top: 0,
            right: 80,
            bottom: 60,
        },
        doc.frame(),
    )
    .unwrap();
    let input = SaveInput::Ready(Arc::new(out));

    let seen = Arc::new(std::sync::Mutex::new(Vec::<PathBuf>::new()));
    let seen_in = Arc::clone(&seen);
    let busy_fn = move |paths: &[PathBuf], _: snip_output::ClipTicket| {
        seen_in.lock().unwrap().extend_from_slice(paths);
        Err(ClipError::Busy)
    };
    let res = place_png(
        &dir,
        Some("framed-photo.jpg"),
        input,
        snip_output::ClipTicket::now(),
        &busy_fn,
    );
    assert!(matches!(res, Err(ClipError::Busy)));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].file_name().and_then(|n| n.to_str()),
        Some("framed-photo.png"),
        "PNG file copy must carry the picture's own stem with .png extension"
    );
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "busy clipboard must not leave temp PNG files behind"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn pin_from_editor_with_frame_creates_framed_pin() {
    let dir = crate::fixtures::test_dir("pin-frame-editor");
    let mut app = headless_app(&dir);
    app.renderer = Some(Rc::new(
        Renderer::new(snip_render::Backend::Software).unwrap(),
    ));
    app.pins = PinManager::new(PinOptions {
        show: false,
        animate: Some(false),
    });
    app.settings.screenshots.pins = true;
    app.settings.screenshots.copied_toast = false;
    app.settings.screenshots.auto_copy_edits = false;

    app.open_editor(solid(120, 80, [100, 150, 200, 255]), None, None)
        .unwrap();
    click(&app.editors[0], ControlId::Frame);
    assert!(app.editors[0].document().frame().is_some());

    app.pin_from_editor(0);
    while app.pins.ids().is_empty() {
        let event = app.events.recv_timeout(Duration::from_secs(5)).unwrap();
        app.handle_event(event);
    }
    assert_eq!(app.pins.ids().len(), 1);
    drop(app);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn pin_from_editor_with_spotlight_only_creates_pin() {
    let dir = crate::fixtures::test_dir("pin-spotlight-only-editor");
    let mut app = headless_app(&dir);
    app.renderer = Some(Rc::new(
        Renderer::new(snip_render::Backend::Software).unwrap(),
    ));
    app.pins = PinManager::new(PinOptions {
        show: false,
        animate: Some(false),
    });
    app.settings.screenshots.pins = true;
    app.settings.screenshots.copied_toast = false;
    app.settings.screenshots.auto_copy_edits = false;

    app.open_editor(solid(200, 120, [100, 150, 200, 255]), None, None)
        .unwrap();
    click(&app.editors[0], ControlId::Spotlight);
    let a = app.editors[0]
        .window_point(PointF { x: 20.0, y: 20.0 })
        .unwrap();
    let b = app.editors[0]
        .window_point(PointF { x: 100.0, y: 80.0 })
        .unwrap();
    send(&app.editors[0], WM_LBUTTONDOWN, 1, a);
    send(&app.editors[0], WM_MOUSEMOVE, 1, b);
    send(&app.editors[0], WM_LBUTTONUP, 0, b);
    assert!(
        app.editors[0].document().spotlight().is_some(),
        "Spotlight light must be active"
    );
    assert!(app.editors[0].document().frame().is_none());
    assert!(
        app.editors[0].pin_source().unwrap().framed.is_some(),
        "Spotlight-only editor exports flattened pixels via PinSource::framed"
    );

    app.pin_from_editor(0);
    while app.pins.ids().is_empty() {
        let event = app.events.recv_timeout(Duration::from_secs(5)).unwrap();
        app.handle_event(event);
    }
    assert_eq!(
        app.pins.ids().len(),
        1,
        "Pin to screen with Spotlight (and no Frame) must create a pin"
    );
    drop(app);
    let _ = std::fs::remove_dir_all(dir);
}
