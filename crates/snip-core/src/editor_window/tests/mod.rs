/// `status` as the toast says it: without its full stop.
fn as_toast(status: &str) -> String {
    status.strip_suffix('.').unwrap_or(status).to_owned()
}

use super::*;
use crate::win_input::hold_keys_for_tests;
use snip_ocr::QrHit;
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

/// What kind of message the toast showing is.
fn toast_kind(e: &Editor) -> Option<ToastKind> {
    e.state.borrow().toast.as_ref().map(|t| t.kind)
}

/// A hidden editor on a blank picture, saved as `file`, with the automatic copy `auto`.
fn plain_editor(file: Option<PathBuf>, auto: bool) -> Editor {
    snip_win::set_dpi_awareness().unwrap();
    let picture = Arc::new(Bitmap::new(Size { w: 200, h: 100 }));
    let options = EditorOptions {
        show: false,
        auto_copy: auto,
        ..EditorOptions::default()
    };
    Editor::open_with(picture, file, options).unwrap()
}

// Scan text in the editor. The recogniser is a stand-in that keeps
// each job with the callback its result goes back through; the clipboard and Windows
// are stand-ins too, so nothing is copied or opened.

type Reply = snip_ocr::Deliver;

thread_local! {
    /// The jobs the stand-in recogniser was given, on this test's thread.
    static JOBS: RefCell<Vec<(snip_ocr::Job, Reply)>> = const { RefCell::new(Vec::new()) };
    /// The text the stand-in clipboard was given.
    static COPIED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// What the stand-in for Windows was asked to open.
    static OPENED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// How many pictures the stand-in clipboard was given.
    static IMAGES: Cell<usize> = const { Cell::new(0) };
}

fn keep_job(job: snip_ocr::Job, _: bool, _: std::sync::Weak<()>, done: Reply) -> bool {
    JOBS.with(|j| j.borrow_mut().push((job, done)));
    true
}

fn record_text(text: &str, answer: crate::win_input::TextAnswer) {
    COPIED.with(|c| c.borrow_mut().push(text.to_owned()));
    answer(CopyEnd::Copied);
}

fn record_open(address: &str) -> bool {
    OPENED.with(|o| o.borrow_mut().push(address.to_owned()));
    true
}

fn record_image(_: SaveInput, _: ClipTicket, _: crate::app::CopyDone) {
    IMAGES.with(|n| n.set(n.get() + 1));
}

fn copied() -> Vec<String> {
    COPIED.with(|c| std::mem::take(&mut *c.borrow_mut()))
}

fn opened() -> Vec<String> {
    OPENED.with(|o| std::mem::take(&mut *o.borrow_mut()))
}

// The automatic copy, read back without waiting. The
// stand-in clipboard keeps the pictures it is given.

thread_local! {
    static PICTURES: RefCell<Vec<Arc<Bitmap>>> = const { RefCell::new(Vec::new()) };
}

fn copy_pixels(input: SaveInput) -> Arc<Bitmap> {
    match input {
        SaveInput::Ready(b) => b,
        SaveInput::Rows(rows) => Arc::new(rows.bitmap().unwrap()),
        SaveInput::Framed(output) => output.pixels().unwrap(),
    }
}

fn keep_image(input: SaveInput, _: ClipTicket, _: crate::app::CopyDone) {
    PICTURES.with(|p| p.borrow_mut().push(copy_pixels(input)));
}

fn pictures() -> Vec<Arc<Bitmap>> {
    PICTURES.with(|p| std::mem::take(&mut *p.borrow_mut()))
}

/// A hidden editor on a pattern with the automatic copy on, its pictures kept.
fn auto_copying() -> Editor {
    snip_win::set_dpi_awareness().unwrap();
    let e = Editor::open_with(
        pattern(300, 200),
        None,
        EditorOptions {
            show: false,
            auto_copy: true,
            ..EditorOptions::default()
        },
    )
    .unwrap();
    {
        let mut s = e.state.borrow_mut();
        s.copy_image = keep_image;
        // Each step copies at once here; `held_auto_copying` keeps the hold.
        s.copy_hold = Duration::ZERO;
    }
    pictures();
    e
}

/// [`auto_copying`] with the window's own hold after each step.
fn held_auto_copying() -> Editor {
    let e = auto_copying();
    e.state.borrow_mut().copy_hold = AUTO_COPY_HOLD;
    e
}

/// A finished step: a redaction over `rect`, then the end of its message.
fn redact_step(s: &mut State, rect: RectF) {
    s.markup
        .doc
        .add(snip_draw::Object::Redaction(snip_draw::Redaction { rect }));
    s.auto.note(Effect::Changed);
    s.after_message();
}

fn redaction(left: f32) -> RectF {
    RectF {
        left,
        top: 30.0,
        right: left + 40.0,
        bottom: 70.0,
    }
}

/// A picture with a different colour in every pixel.
fn pattern(w: u32, h: u32) -> Arc<Bitmap> {
    let mut b = Bitmap::new(Size { w, h });
    for y in 0..h {
        for x in 0..w {
            let at = ((y * w + x) * 4) as usize;
            b.bgra[at..at + 4].copy_from_slice(&[(x % 256) as u8, (y % 256) as u8, 0x60, 0xff]);
        }
    }
    Arc::new(b)
}

/// A hidden editor on `picture` with text on and the stand-ins.
fn editor_with_text(picture: Arc<Bitmap>) -> Editor {
    snip_win::set_dpi_awareness().unwrap();
    let e = Editor::open_with(
        picture,
        None,
        EditorOptions {
            show: false,
            auto_copy: false,
            text: true,
            ..EditorOptions::default()
        },
    )
    .unwrap();
    {
        let mut s = e.state.borrow_mut();
        s.text = TextActions::with_submit(true, keep_job);
        s.copy_text = record_text;
        s.open_address = record_open;
        s.copy_image = record_image;
    }
    JOBS.with(|j| j.borrow_mut().clear());
    e
}

fn send(e: &Editor, msg: u32, wp: usize, p: Point) {
    let hwnd = e.state.borrow().hwnd;
    let lp = LPARAM((((p.y as u16 as u32) << 16) | (p.x as u16 as u32)) as isize);
    // SAFETY: our own window, on its thread.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp)), Some(lp)) };
}

fn click_at(e: &Editor, p: Point) {
    send(e, WM_LBUTTONDOWN, MK_LBUTTON, p);
    send(e, WM_LBUTTONUP, 0, p);
}

fn centre(r: Rect) -> Point {
    Point {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    }
}

fn click(e: &Editor, id: ControlId) {
    click_at(e, centre(e.control_rect(id).unwrap()));
}

/// The window point over picture point `x`, `y`.
fn over(e: &Editor, x: f32, y: f32) -> Point {
    e.window_point(PointF { x, y }).unwrap()
}

fn key(e: &Editor, k: EditorKey) {
    e.state.borrow_mut().key(k);
}

/// Runs the messages waiting for this thread's windows.
fn pump() {
    let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
    // SAFETY: `msg` is a live local; messages of this thread only.
    unsafe {
        while windows::Win32::UI::WindowsAndMessaging::PeekMessageW(
            &mut msg,
            None,
            0,
            0,
            windows::Win32::UI::WindowsAndMessaging::PM_REMOVE,
        )
        .as_bool()
        {
            windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&msg);
        }
    }
}

/// The recogniser answers `job` with `words` and `qr`, from its thread as the real one
/// does; the window takes it at its next message.
fn answer(job: &snip_ocr::Job, reply: Reply, words: snip_text::Recognised, qr: Vec<QrHit>) {
    let token = job.token;
    std::thread::spawn(move || {
        reply(Done {
            token,
            text: Ok(words),
            qr,
        });
    })
    .join()
    .unwrap();
    pump();
}

/// The drawing's redactions, in picture pixels.
fn redactions(e: &Editor) -> Vec<RectF> {
    crate::text_actions::redacted_rects(&e.state.borrow().markup.doc, Point { x: 0, y: 0 })
}

/// A pen stroke from `a` to `b`, window pixels.
fn stroke(e: &Editor, a: Point, b: Point) {
    send(e, WM_LBUTTONDOWN, MK_LBUTTON, a);
    send(e, WM_MOUSEMOVE, MK_LBUTTON, b);
    send(e, WM_LBUTTONUP, 0, b);
}

/// With the caption tool active, click `at` and type `text`.
fn write_at(e: &Editor, at: Point, text: &str) {
    click_at(e, at);
    for c in text.bytes() {
        send(e, WM_CHAR, usize::from(c), Point { x: 1, y: 0 });
    }
    assert!(e.state.borrow().markup.editing_label());
}

// The colour picker: the overlay's own bar under the command row,
// not a flyout; choosing it starts picking.

/// [`editor_with_text`] with the picker's "Copy on click" as `on`, in `format`.
fn picker_editor(on: bool, format: PickerCopyFormat) -> Editor {
    let e = editor_with_text(pattern(400, 300));
    e.set_picker_options(on, format);
    copied();
    e
}

/// The colour of picture pixel `x`, `y` of [`pattern`].
fn pattern_colour(x: u32, y: u32) -> [u8; 4] {
    [(x % 256) as u8, (y % 256) as u8, 0x60, 0xff]
}

fn picker_bar(e: &Editor) -> Bar {
    e.picker_bar().expect("the picker's bar shows")
}

/// A key, as Windows sends it, with no key held ([`hold_keys_for_tests`]): the window
/// reads Shift and Ctrl with [`key_down`], which under test never reads the real
/// keyboard, so a key the user holds while the tests run cannot turn a Tab into
/// Shift+Tab.
fn press_key(e: &Editor, vk: u16) {
    hold_keys_for_tests(&[]);
    send(e, WM_KEYDOWN, usize::from(vk), Point { x: 0, y: 0 });
}

/// [`editor_with_text`] at 150 %, 600 x 400 DIPs, with Windows' "Animation effects" as
/// `on` and acrylic.
fn animated_editor_with_text(on: bool) -> Editor {
    snip_win::set_dpi_awareness().unwrap();
    let e = Editor::open_with(
        pattern(1200, 800),
        None,
        EditorOptions {
            show: false,
            auto_copy: false,
            text: true,
            animations: Some(on),
            acrylic: Some(true),
            ..EditorOptions::default()
        },
    )
    .unwrap();
    {
        let mut s = e.state.borrow_mut();
        s.text = TextActions::with_submit(true, keep_job);
        s.copy_text = record_text;
        s.open_address = record_open;
        s.copy_image = record_image;
    }
    JOBS.with(|j| j.borrow_mut().clear());
    e
}

use windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY;

mod copying;
mod pacing;
mod saving;
mod scan;
mod tools;

/// A key as Windows sends it, with `held` down as [`key_down`] reads them (and nothing
/// else): with Alt as a system key, its context code set; `repeat` as a key held down.
fn press_with(e: &Editor, vk: VIRTUAL_KEY, held: &[VIRTUAL_KEY], alt: bool, repeat: bool) {
    hold_keys_for_tests(&held.iter().map(|k| k.0).collect::<Vec<_>>());
    let lp = 1 | if alt { 1 << 29 } else { 0 } | if repeat { 1 << 30 } else { 0 };
    let msg = if alt { WM_SYSKEYDOWN } else { WM_KEYDOWN };
    let hwnd = e.state.borrow().hwnd;
    // SAFETY: our own window, on its thread.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(usize::from(vk.0))), Some(LPARAM(lp))) };
    hold_keys_for_tests(&[]);
}
